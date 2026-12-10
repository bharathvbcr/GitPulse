//! In-process launch admission queue paired with [`super::governor`].
//!
//! When the Host-Load Governor refuses a new agent launch under `Tier::Severe`
//! or the session cap, callers in this process can enqueue a typed ticket here
//! rather than failing immediately. No git worktree, `post_create` hook, or
//! PTY is allocated while a ticket waits.
//!
//! # Ordering & pacing
//!
//! Tickets are serviced in priority order — [`LaunchPriority::Interactive`]
//! (human-triggered task handoffs) before [`LaunchPriority::Orchestrated`]
//! (subagent child spawns) — and FIFO by enqueue time within each priority,
//! matching the fairness model in [`super::lease`].
//!
//! At most one waiting ticket is woken per [`MIN_WAKE_PACING`] (one sampler
//! cadence, [`super::CADENCE_MS`]) so multiple waiting agents do not spike
//! memory at once.
//!
//! # Safety rule
//!
//! A pressure refusal never silently becomes an allow: a ticket is woken only
//! when [`super::governor::admit`] returns `Ok(Admitted)` — either because
//! host load exited `Tier::Severe` after [`super::EXIT_SAMPLES`] or because a
//! human confirmed "Admit anyway" ([`super::OVERRIDE_WINDOW`] / session
//! override).

use super::governor::{self, Admitted, Binding, Reason, Refused, Site};
use super::CADENCE_MS;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Maximum number of launches that may wait in the in-process queue at once.
pub const MAX_QUEUE_DEPTH: usize = 32;

/// Default maximum time a queued launch waits before timing out and cleaning up.
pub const DEFAULT_WAIT_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Minimum spacing between consecutive queued-launch wakeups (one sampler tick).
pub const MIN_WAKE_PACING: Duration = Duration::from_millis(CADENCE_MS);

/// Error code surfaced when a queued launch is cancelled before admission.
pub const CANCELLED_CODE: &str = "launch_cancelled";

/// Service priority for a queued launch. Lower discriminant is served first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LaunchPriority {
    /// Interactive user-triggered task handoff or direct agent launch.
    Interactive = 0,
    /// Orchestrated subagent child spawn.
    Orchestrated = 1,
}

/// Metadata describing a launch waiting for governor admission.
#[derive(Debug, Clone)]
pub struct LaunchQueueRequest {
    /// Unique identifier for this ticket (e.g. attempt/run id or generated id).
    pub ticket_id: String,
    pub priority: LaunchPriority,
    pub site: Site,
    pub repo_path: String,
    /// Short human-readable label for Health and status UI (e.g. `"Claude Code · waylode"`).
    pub label: String,
    /// Optional task id when launched from a workbench task handoff.
    pub task_id: Option<String>,
    /// Optional run/attempt id when launched from a workbench task handoff.
    pub run_id: Option<String>,
    /// Binding resource from the refusal that caused queuing.
    pub binding: Option<Binding>,
    /// Governor refusal reason (`Pressure` or `SessionCap`).
    pub reason: Reason,
    /// Refusal explanation from the governor.
    pub message: String,
}

impl LaunchQueueRequest {
    /// Generates a unique ticket id when the caller does not already have one.
    pub fn next_ticket_id(prefix: &str) -> String {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let n = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        format!("{prefix}-{n}")
    }
}

/// Public snapshot of one queued launch, exposed in `HostLoadPulse` and `HostLoadStatus`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueuedLaunch {
    pub ticket_id: String,
    /// 1-based ordinal position in current service order.
    pub position: usize,
    pub priority: LaunchPriority,
    pub site: String,
    pub repo_path: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub binding: Option<Binding>,
    pub reason: String,
    pub message: String,
    /// Wall-clock milliseconds when the ticket entered the queue.
    pub enqueued_wall_ms: u64,
    /// Whole seconds elapsed since enqueue.
    pub waited_s: u64,
}

/// Outcome returned to a caller waiting in [`LaunchQueue`].
#[derive(Debug, Clone, PartialEq)]
pub enum LaunchQueueOutcome {
    /// The governor admitted the launch (pressure cleared or human override).
    Admitted(Admitted),
    /// Cancelled via IPC or [`CancellationToken`] before any worktree or PTY was created.
    Cancelled,
    /// Exceeded [`WaitOptions::timeout`] without being admitted.
    TimedOut { waited: Duration, message: String },
    /// Queue was already at [`MAX_QUEUE_DEPTH`].
    QueueFull { message: String },
}

/// Cooperative cancellation handle for a queued launch.
#[derive(Debug, Clone, Default)]
pub struct CancellationToken {
    inner: Arc<CancelInner>,
}

#[derive(Debug, Default)]
struct CancelInner {
    cancelled: AtomicBool,
    waiter: Mutex<Option<Arc<Waiter>>>,
}

impl CancellationToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::Acquire)
    }

    /// Marks the token cancelled and wakes the associated waiter immediately.
    pub fn cancel(&self) {
        self.inner.cancelled.store(true, Ordering::Release);
        let waiter = self
            .inner
            .waiter
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(waiter) = waiter {
            waiter.resolve(TicketResolution::Cancelled);
        }
    }

    fn bind_waiter(&self, waiter: Arc<Waiter>) {
        let mut slot = self
            .inner
            .waiter
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *slot = Some(waiter.clone());
        drop(slot);
        if self.is_cancelled() {
            waiter.resolve(TicketResolution::Cancelled);
        }
    }
}

/// Wait parameters for [`LaunchQueue::enqueue_and_wait`] and [`admit_or_queue`].
#[derive(Debug, Clone)]
pub struct WaitOptions {
    pub timeout: Duration,
    pub cancel: Option<CancellationToken>,
}

impl Default for WaitOptions {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_WAIT_TIMEOUT,
            cancel: None,
        }
    }
}

#[derive(Debug, Clone)]
enum TicketResolution {
    Admitted(Admitted),
    Cancelled,
    TimedOut,
}

#[derive(Debug, Default)]
struct Waiter {
    result: Mutex<Option<TicketResolution>>,
    cvar: Condvar,
}

impl Waiter {
    fn resolve(&self, resolution: TicketResolution) -> bool {
        let mut slot = self.result.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.is_some() {
            return false;
        }
        *slot = Some(resolution);
        self.cvar.notify_all();
        true
    }

    fn wait_until(&self, deadline: Instant) -> Option<TicketResolution> {
        let mut slot = self.result.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(res) = slot.clone() {
                return Some(res);
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let remaining = deadline.saturating_duration_since(now);
            let (guard, _) = self
                .cvar
                .wait_timeout(slot, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            slot = guard;
        }
    }
}

struct QueueEntry {
    seq: u64,
    req: LaunchQueueRequest,
    enqueued_at: Instant,
    enqueued_wall_ms: u64,
    deadline: Instant,
    waiter: Arc<Waiter>,
}

struct QueueInner {
    next_seq: u64,
    entries: Vec<QueueEntry>,
    last_wake: Option<Instant>,
}

/// Bounded, priority-ordered FIFO queue for deferred agent launches.
pub struct LaunchQueue {
    inner: Mutex<QueueInner>,
    max_depth: usize,
    min_wake_pacing: Duration,
    on_change: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl LaunchQueue {
    pub fn new(max_depth: usize, min_wake_pacing: Duration) -> Self {
        Self {
            inner: Mutex::new(QueueInner {
                next_seq: 1,
                entries: Vec::new(),
                last_wake: None,
            }),
            max_depth: max_depth.max(1),
            min_wake_pacing,
            on_change: Mutex::new(None),
        }
    }

    /// Registers a callback invoked (outside any queue lock) whenever queue
    /// membership changes (enqueue, cancel, timeout, or wakeup).
    pub fn set_on_change(&self, cb: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self
            .on_change
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = cb;
    }

    fn notify_change(&self) {
        let cb = self
            .on_change
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(cb) = cb {
            cb();
        }
    }

    fn sort_entries(entries: &mut [QueueEntry]) {
        entries.sort_by_key(|e| (e.req.priority, e.enqueued_at, e.seq));
    }

    /// Number of currently queued tickets.
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entries
            .len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns an ordered snapshot of all waiting tickets with 1-based positions.
    pub fn snapshot(&self, now: Instant) -> Vec<QueuedLaunch> {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        Self::sort_entries(&mut inner.entries);
        inner
            .entries
            .iter()
            .enumerate()
            .map(|(idx, entry)| QueuedLaunch {
                ticket_id: entry.req.ticket_id.clone(),
                position: idx + 1,
                priority: entry.req.priority,
                site: entry.req.site.name().to_string(),
                repo_path: entry.req.repo_path.clone(),
                label: entry.req.label.clone(),
                task_id: entry.req.task_id.clone(),
                run_id: entry.req.run_id.clone(),
                binding: entry.req.binding,
                reason: reason_name(entry.req.reason).to_string(),
                message: entry.req.message.clone(),
                enqueued_wall_ms: entry.enqueued_wall_ms,
                waited_s: now.saturating_duration_since(entry.enqueued_at).as_secs(),
            })
            .collect()
    }

    /// Removes and cancels a queued ticket immediately. Returns `true` if found.
    pub fn cancel(&self, ticket_id: &str) -> bool {
        let removed = {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(pos) = inner
                .entries
                .iter()
                .position(|e| e.req.ticket_id == ticket_id)
            {
                Some(inner.entries.remove(pos))
            } else {
                None
            }
        };
        if let Some(entry) = removed {
            entry.waiter.resolve(TicketResolution::Cancelled);
            self.notify_change();
            true
        } else {
            false
        }
    }

    /// Removes any tickets whose deadlines have passed. Returns the number expired.
    pub fn expire_timed_out(&self, now: Instant) -> usize {
        let expired: Vec<Arc<Waiter>> = {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let mut expired = Vec::new();
            let mut kept = Vec::with_capacity(inner.entries.len());
            for entry in inner.entries.drain(..) {
                if now >= entry.deadline {
                    expired.push(entry.waiter);
                } else {
                    kept.push(entry);
                }
            }
            inner.entries = kept;
            expired
        };
        let count = expired.len();
        for waiter in expired {
            waiter.resolve(TicketResolution::TimedOut);
        }
        if count > 0 {
            self.notify_change();
        }
        count
    }

    /// Advances the queue on a sampler tick or override event.
    ///
    /// First expires any timed-out tickets. Then, if at least `min_wake_pacing`
    /// has elapsed since the previous wakeup (or `bypass_pacing_if_first` is true
    /// and no wake occurred within `min_wake_pacing`), peeks the highest-priority
    /// FIFO ticket, calls `check_admit` **outside the queue lock**, and wakes that
    /// single ticket if admitted.
    ///
    /// Returns the `ticket_id` of the woken ticket, if any.
    pub fn try_wake_one<F>(&self, now: Instant, mut check_admit: F) -> Option<String>
    where
        F: FnMut(Site, &str) -> Result<Admitted, Refused>,
    {
        self.expire_timed_out(now);

        let candidate = {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if inner.entries.is_empty() {
                return None;
            }
            if let Some(last) = inner.last_wake {
                if now.saturating_duration_since(last) < self.min_wake_pacing {
                    return None;
                }
            }
            Self::sort_entries(&mut inner.entries);
            let head = &inner.entries[0];
            (
                head.req.ticket_id.clone(),
                head.req.site,
                head.req.repo_path.clone(),
            )
        };

        let (ticket_id, site, repo_path) = candidate;
        // Never hold the queue lock while asking the governor (avoids lock-order inversion).
        let admitted = match check_admit(site, &repo_path) {
            Ok(admitted) => admitted,
            Err(_) => return None,
        };

        let woken = {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            // Re-check pacing in case another caller raced us while unlocked.
            if let Some(last) = inner.last_wake {
                if now.saturating_duration_since(last) < self.min_wake_pacing {
                    return None;
                }
            }
            let pos = inner
                .entries
                .iter()
                .position(|e| e.req.ticket_id == ticket_id)?;
            let entry = inner.entries.remove(pos);
            inner.last_wake = Some(now);
            entry
        };

        woken.waiter.resolve(TicketResolution::Admitted(admitted));
        self.notify_change();
        Some(ticket_id)
    }

    /// Enqueues `req` and blocks the current thread until the ticket is admitted,
    /// cancelled, or times out.
    ///
    /// A RAII guard ensures the ticket is removed from the queue even if the
    /// waiting thread exits unexpectedly.
    pub fn enqueue_and_wait(
        &self,
        req: LaunchQueueRequest,
        opts: WaitOptions,
    ) -> LaunchQueueOutcome {
        if opts
            .cancel
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return LaunchQueueOutcome::Cancelled;
        }

        let now = Instant::now();
        let deadline = now + opts.timeout;
        let waiter = Arc::new(Waiter::default());
        if let Some(token) = &opts.cancel {
            token.bind_waiter(waiter.clone());
        }

        let ticket_id = req.ticket_id.clone();
        let refusal_message = req.message.clone();

        {
            let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if inner.entries.len() >= self.max_depth {
                return LaunchQueueOutcome::QueueFull {
                    message: format!(
                        "{refusal_message} (launch queue is full: {} launches waiting)",
                        self.max_depth
                    ),
                };
            }
            let seq = inner.next_seq;
            inner.next_seq = inner.next_seq.wrapping_add(1);
            inner.entries.push(QueueEntry {
                seq,
                req,
                enqueued_at: now,
                enqueued_wall_ms: wall_ms_now(),
                deadline,
                waiter: waiter.clone(),
            });
            Self::sort_entries(&mut inner.entries);
        }

        // RAII cleanup guard: removes the ticket if we exit via timeout, cancel, or unwind.
        struct CleanupGuard<'a> {
            queue: &'a LaunchQueue,
            ticket_id: String,
        }
        impl Drop for CleanupGuard<'_> {
            fn drop(&mut self) {
                let removed = {
                    let mut inner = self
                        .queue
                        .inner
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    if let Some(pos) = inner
                        .entries
                        .iter()
                        .position(|e| e.req.ticket_id == self.ticket_id)
                    {
                        inner.entries.remove(pos);
                        true
                    } else {
                        false
                    }
                };
                if removed {
                    self.queue.notify_change();
                }
            }
        }
        let _guard = CleanupGuard {
            queue: self,
            ticket_id,
        };

        self.notify_change();

        match waiter.wait_until(deadline) {
            Some(TicketResolution::Admitted(admitted)) => LaunchQueueOutcome::Admitted(admitted),
            Some(TicketResolution::Cancelled) => LaunchQueueOutcome::Cancelled,
            Some(TicketResolution::TimedOut) | None => LaunchQueueOutcome::TimedOut {
                waited: now.elapsed(),
                message: format!(
                    "Queued launch timed out waiting for host load to clear ({refusal_message})."
                ),
            },
        }
    }
}

fn wall_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn reason_name(reason: Reason) -> &'static str {
    match reason {
        Reason::Healthy => "healthy",
        Reason::Elevated => "elevated",
        Reason::Pressure => "pressure",
        Reason::LaunchGateOff => "launch_gate_off",
        Reason::SensorUnavailable => "sensor_unavailable",
        Reason::SwitchedOff => "switched_off",
        Reason::NotGoverned => "not_governed",
        Reason::SessionCap => "session_cap",
    }
}

// ---------------------------------------------------------------------------
// Process-wide singleton used by the app's Host-Load Governor & sampler
// ---------------------------------------------------------------------------

static APP_LAUNCH_QUEUE: OnceLock<LaunchQueue> = OnceLock::new();

pub fn app_queue() -> &'static LaunchQueue {
    APP_LAUNCH_QUEUE.get_or_init(|| LaunchQueue::new(MAX_QUEUE_DEPTH, MIN_WAKE_PACING))
}

/// Registers the process-wide change hook (called by the sampler so enqueue,
/// cancel, and wakeup immediately emit a `host-load-pulse`).
pub fn set_on_change(cb: Option<Arc<dyn Fn() + Send + Sync>>) {
    app_queue().set_on_change(cb);
}

/// Current ordered snapshot of queued launches in this process.
pub fn snapshot() -> Vec<QueuedLaunch> {
    app_queue().snapshot(Instant::now())
}

/// Cancels a queued launch ticket by id. Returns `true` if the ticket was
/// waiting and has been removed.
pub fn cancel_ticket(ticket_id: &str) -> bool {
    app_queue().cancel(ticket_id)
}

/// Called by the sampler on every tick after updating the governor.
pub fn on_governor_tick(now: Instant) -> Option<String> {
    app_queue().try_wake_one(now, governor::admit)
}

/// Called immediately after a human confirms "Admit anyway" (`grant_override`
/// or `grant_session_override`).
pub fn on_override_granted() -> Option<String> {
    app_queue().try_wake_one(Instant::now(), governor::admit)
}

/// Checks governor admission; if refused and the in-process governor is
/// running, enqueues the launch and waits until admitted, cancelled, or timed
/// out.
///
/// When no in-process governor is running (e.g. CLI, MCP, or unit tests using
/// thread-local `inject_governor` without a sampler), refuses immediately so
/// cross-process callers and non-sampler tests never block.
pub fn admit_or_queue(
    req: LaunchQueueRequest,
    opts: WaitOptions,
) -> Result<Admitted, AdmitOrQueueError> {
    match governor::admit(req.site, &req.repo_path) {
        Ok(admitted) => Ok(admitted),
        Err(refused) => {
            if !governor::in_process_running() {
                return Err(AdmitOrQueueError::Refused(refused));
            }
            let mut req = req;
            req.binding = refused.verdict.binding;
            req.reason = refused.verdict.reason;
            req.message = refused.message();
            match app_queue().enqueue_and_wait(req, opts) {
                LaunchQueueOutcome::Admitted(admitted) => Ok(admitted),
                LaunchQueueOutcome::Cancelled => Err(AdmitOrQueueError::Cancelled),
                LaunchQueueOutcome::TimedOut { message, .. } => {
                    Err(AdmitOrQueueError::TimedOut(message))
                }
                LaunchQueueOutcome::QueueFull { message } => {
                    Err(AdmitOrQueueError::QueueFull(message))
                }
            }
        }
    }
}

/// Error returned by [`admit_or_queue`].
#[derive(Debug, Clone)]
pub enum AdmitOrQueueError {
    /// Refused immediately (no in-process sampler/governor to wake a queue).
    Refused(Refused),
    /// User cancelled the queued launch before admission.
    Cancelled,
    /// Timed out waiting in the queue.
    TimedOut(String),
    /// Queue depth cap reached.
    QueueFull(String),
}

impl AdmitOrQueueError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Cancelled => CANCELLED_CODE,
            Self::Refused(_) | Self::TimedOut(_) | Self::QueueFull(_) => governor::REFUSAL_CODE,
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Refused(r) => r.message(),
            Self::Cancelled => "Queued launch was cancelled before starting.".to_string(),
            Self::TimedOut(m) | Self::QueueFull(m) => m.clone(),
        }
    }
}

/// Unused helper kept private for future batch diagnostics.
#[allow(dead_code)]
fn _assert_send_sync() {
    fn assert_ss<T: Send + Sync>() {}
    assert_ss::<LaunchQueue>();
    assert_ss::<CancellationToken>();
    assert_ss::<VecDeque<QueuedLaunch>>();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Barrier;
    use std::thread;

    fn make_req(id: &str, priority: LaunchPriority) -> LaunchQueueRequest {
        LaunchQueueRequest {
            ticket_id: id.to_string(),
            priority,
            site: Site::EnsureRoom,
            repo_path: "/tmp/repo".to_string(),
            label: format!("Agent · {id}"),
            task_id: Some(format!("task-{id}")),
            run_id: Some(id.to_string()),
            binding: Some(Binding::MemoryPressure),
            reason: Reason::Pressure,
            message: "memory pressure critical".to_string(),
        }
    }

    fn ok_admit(_site: Site, _repo: &str) -> Result<Admitted, Refused> {
        Ok(Admitted {
            warning: None,
            overridden: false,
        })
    }

    fn refuse_admit(site: Site, _repo: &str) -> Result<Admitted, Refused> {
        Err(Refused {
            site,
            verdict: governor::GovernorVerdict {
                admit: false,
                shed: governor::Shed::default(),
                reason: Reason::Pressure,
                tier: governor::Tier::Severe,
                binding: Some(Binding::MemoryPressure),
                sensor: super::super::SensorState::Fresh,
                age_ms: Some(0),
                message: "memory pressure critical".to_string(),
                warnings: Vec::new(),
            },
        })
    }

    #[test]
    fn priority_orders_interactive_before_orchestrated_and_fifo_within_priority() {
        let queue = Arc::new(LaunchQueue::new(8, Duration::from_millis(1)));

        // Enqueue orchestrated first, then two interactive tickets.
        let mut handles = Vec::new();
        for (id, prio) in [
            ("child-1", LaunchPriority::Orchestrated),
            ("user-1", LaunchPriority::Interactive),
            ("user-2", LaunchPriority::Interactive),
            ("child-2", LaunchPriority::Orchestrated),
        ] {
            let q = queue.clone();
            let req = make_req(id, prio);
            let h = thread::spawn(move || {
                (
                    id,
                    q.enqueue_and_wait(
                        req,
                        WaitOptions {
                            timeout: Duration::from_secs(5),
                            cancel: None,
                        },
                    ),
                )
            });
            handles.push(h);
            // Wait until this ticket is visible in the queue so enqueue order is deterministic.
            while !queue
                .snapshot(Instant::now())
                .iter()
                .any(|e| e.ticket_id == id)
            {
                thread::sleep(Duration::from_millis(2));
            }
        }

        let snap = queue.snapshot(Instant::now());
        let ids: Vec<&str> = snap.iter().map(|e| e.ticket_id.as_str()).collect();
        assert_eq!(ids, vec!["user-1", "user-2", "child-1", "child-2"]);
        let positions: Vec<usize> = snap.iter().map(|e| e.position).collect();
        assert_eq!(positions, vec![1, 2, 3, 4]);

        // Wake them one by one with pacing satisfied.
        let mut woken_order = Vec::new();
        let mut t = Instant::now();
        for _ in 0..4 {
            t += Duration::from_millis(5);
            let woken = queue.try_wake_one(t, ok_admit);
            woken_order.push(woken.expect("expected a ticket to wake"));
        }
        assert_eq!(woken_order, vec!["user-1", "user-2", "child-1", "child-2"]);

        for h in handles {
            let (_id, outcome) = h.join().unwrap();
            assert!(matches!(outcome, LaunchQueueOutcome::Admitted(_)));
        }
        assert!(queue.is_empty());
    }

    #[test]
    fn paced_multi_ticket_wakeup_respects_cadence() {
        let pacing = Duration::from_millis(2_000);
        let queue = Arc::new(LaunchQueue::new(8, pacing));

        let mut handles = Vec::new();
        for id in ["t1", "t2"] {
            let q = queue.clone();
            handles.push(thread::spawn(move || {
                q.enqueue_and_wait(
                    make_req(id, LaunchPriority::Interactive),
                    WaitOptions {
                        timeout: Duration::from_secs(5),
                        cancel: None,
                    },
                )
            }));
            while !queue
                .snapshot(Instant::now())
                .iter()
                .any(|e| e.ticket_id == id)
            {
                thread::sleep(Duration::from_millis(2));
            }
        }

        let t0 = Instant::now();
        // Still refused -> nobody wakes.
        assert_eq!(queue.try_wake_one(t0, refuse_admit), None);
        assert_eq!(queue.len(), 2);

        // First ticket wakes immediately once admitted.
        assert_eq!(queue.try_wake_one(t0, ok_admit).as_deref(), Some("t1"));
        assert_eq!(queue.len(), 1);

        // Calling again before pacing window expires must NOT wake t2.
        assert_eq!(
            queue.try_wake_one(t0 + Duration::from_millis(1_999), ok_admit),
            None
        );
        assert_eq!(queue.len(), 1);

        // Once pacing window elapses, t2 wakes.
        assert_eq!(
            queue.try_wake_one(t0 + pacing, ok_admit).as_deref(),
            Some("t2")
        );
        assert!(queue.is_empty());

        for h in handles {
            assert!(matches!(h.join().unwrap(), LaunchQueueOutcome::Admitted(_)));
        }
    }

    #[test]
    fn cancel_removes_ticket_immediately_via_id_and_via_token() {
        let queue = Arc::new(LaunchQueue::new(8, Duration::from_millis(10)));
        let token = CancellationToken::new();

        let q1 = queue.clone();
        let h1 = thread::spawn(move || {
            q1.enqueue_and_wait(
                make_req("cancel-by-id", LaunchPriority::Interactive),
                WaitOptions {
                    timeout: Duration::from_secs(10),
                    cancel: None,
                },
            )
        });

        let q2 = queue.clone();
        let tok2 = token.clone();
        let h2 = thread::spawn(move || {
            q2.enqueue_and_wait(
                make_req("cancel-by-token", LaunchPriority::Orchestrated),
                WaitOptions {
                    timeout: Duration::from_secs(10),
                    cancel: Some(tok2),
                },
            )
        });

        while queue.len() < 2 {
            thread::sleep(Duration::from_millis(2));
        }

        assert!(queue.cancel("cancel-by-id"));
        assert!(!queue.cancel("nonexistent"));
        assert_eq!(h1.join().unwrap(), LaunchQueueOutcome::Cancelled);

        token.cancel();
        assert_eq!(h2.join().unwrap(), LaunchQueueOutcome::Cancelled);
        assert!(queue.is_empty());
    }

    #[test]
    fn timeout_cleans_up_ticket_and_bounded_depth_rejects_overflow() {
        let queue = Arc::new(LaunchQueue::new(2, Duration::from_millis(10)));

        let barrier = Arc::new(Barrier::new(3));
        let mut handles = Vec::new();
        for id in ["slot-1", "slot-2"] {
            let q = queue.clone();
            let b = barrier.clone();
            handles.push(thread::spawn(move || {
                b.wait();
                q.enqueue_and_wait(
                    make_req(id, LaunchPriority::Orchestrated),
                    WaitOptions {
                        timeout: Duration::from_millis(80),
                        cancel: None,
                    },
                )
            }));
        }
        barrier.wait();
        while queue.len() < 2 {
            thread::sleep(Duration::from_millis(2));
        }

        // Third ticket hits MAX_QUEUE_DEPTH = 2 immediately.
        let overflow = queue.enqueue_and_wait(
            make_req("slot-3", LaunchPriority::Interactive),
            WaitOptions {
                timeout: Duration::from_secs(1),
                cancel: None,
            },
        );
        assert!(matches!(overflow, LaunchQueueOutcome::QueueFull { .. }));

        // Waiting tickets time out and are cleaned up.
        for h in handles {
            assert!(matches!(
                h.join().unwrap(),
                LaunchQueueOutcome::TimedOut { .. }
            ));
        }
        assert!(queue.is_empty());
    }
}
