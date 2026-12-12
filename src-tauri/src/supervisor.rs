//! Long-lived background threads that report their own panics.
//!
//! The panic hook only logs, so a panic in a thread that nothing joins ended
//! its work silently: the cleaner's clock thread dying meant scheduled cleanup
//! stopped until the app restarted, with nothing in the UI to say so. A thread
//! started here runs its tick under `catch_unwind`, records a panic as a
//! *degraded subsystem* (what the diagnostics view lists), keeps ticking, and
//! clears the record at the next tick that completes.

use serde::Serialize;
use std::io;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Most subsystems recorded at once, and the longest reason kept: a panic
/// payload is arbitrary text and is never trusted to be short.
const MAX_RECORDS: usize = 64;
const MAX_REASON_CHARS: usize = 300;

/// A subsystem whose last tick panicked and has not since completed one.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Degraded {
    pub subsystem: String,
    pub reason: String,
    pub since_unix: u64,
    /// Ticks that have panicked since the record was made, this one included.
    pub panics: u64,
    /// The thread is gone: its policy is not to restart it, or it panicked
    /// too often too fast to keep restarting. Nothing is retrying it.
    pub stopped: bool,
}

static DEGRADED: Mutex<Vec<Degraded>> = Mutex::new(Vec::new());

fn records() -> std::sync::MutexGuard<'static, Vec<Degraded>> {
    DEGRADED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Locks `mutex`, taking the data as it was left if a holder panicked.
///
/// The one poison policy for state whose writers insert or replace whole
/// values (handles, caches, registries): a panic under the lock cannot leave
/// it half-updated, and refusing it afterwards would disable the subsystem
/// until restart. State with a multi-step invariant keeps its own check, and a
/// security decision (repository trust) fails closed instead of using this.
pub fn lock_or_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Every subsystem currently degraded, oldest first.
pub fn degraded() -> Vec<Degraded> {
    records().clone()
}

pub(crate) fn payload_text(payload: &(dyn std::any::Any + Send)) -> String {
    let text = payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "panic with a non-text payload".into());
    text.chars()
        .filter(|c| !c.is_control())
        .take(MAX_REASON_CHARS)
        .collect()
}

fn record(subsystem: &str, payload: &(dyn std::any::Any + Send)) {
    record_with(subsystem, payload, false);
}

fn record_with(subsystem: &str, payload: &(dyn std::any::Any + Send), stopped: bool) {
    let reason = payload_text(payload);
    if stopped {
        log::error!(target: "supervisor", "{subsystem} panicked and has stopped: {reason}");
    } else {
        log::error!(target: "supervisor", "{subsystem} panicked and will be retried: {reason}");
    }
    let mut all = records();
    if let Some(existing) = all.iter_mut().find(|d| d.subsystem == subsystem) {
        existing.reason = reason;
        existing.panics += 1;
        existing.stopped = stopped;
        return;
    }
    if all.len() >= MAX_RECORDS {
        all.remove(0);
    }
    all.push(Degraded {
        subsystem: subsystem.to_owned(),
        reason,
        since_unix: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
        panics: 1,
        stopped,
    });
}

fn recover(subsystem: &str) {
    let mut all = records();
    if let Some(at) = all.iter().position(|d| d.subsystem == subsystem) {
        all.remove(at);
        log::info!(target: "supervisor", "{subsystem} recovered");
    }
}

/// Runs `tick` forever on a named thread, `interval` apart. A panicking tick
/// is recorded as degraded and the loop carries on; the next tick that returns
/// clears the record.
pub fn spawn_loop(
    name: &'static str,
    interval: Duration,
    mut tick: impl FnMut() + Send + 'static,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name(name.into())
        .spawn(move || loop {
            match catch_unwind(AssertUnwindSafe(&mut tick)) {
                Ok(()) => recover(name),
                Err(payload) => record(name, payload.as_ref()),
            }
            thread::sleep(interval);
        })
}

/// What a supervised thread does after its body panics.
#[derive(Debug, Clone, Copy)]
pub struct Policy {
    /// First wait before running the body again; doubles per consecutive fast
    /// failure up to `cap`.
    pub base: Duration,
    pub cap: Duration,
    /// A body that ran at least this long before panicking counts as having
    /// been healthy: its failure streak and wait start over.
    pub healthy_after: Duration,
    /// Consecutive fast failures after which the thread stops for good, and
    /// says so (`Degraded::stopped`). Zero means never restart.
    pub max_fast_failures: u32,
}

impl Policy {
    /// Restart with 1 s doubling to 60 s; give up after 8 failures in a row
    /// that each came within a minute of the last start.
    pub const RESTART: Policy = Policy {
        base: Duration::from_secs(1),
        cap: Duration::from_secs(60),
        healthy_after: Duration::from_secs(60),
        max_fast_failures: 8,
    };
    /// A panic ends the thread, visibly. For bodies that own what they read
    /// from (a receiver, a listener) and cannot be run twice.
    pub const NEVER: Policy = Policy {
        base: Duration::ZERO,
        cap: Duration::ZERO,
        healthy_after: Duration::ZERO,
        max_fast_failures: 0,
    };
}

/// Runs `body` to completion under `policy`. A normal return ends the thread
/// and clears any record; a panic is recorded, and the body is run again after
/// the policy's wait or, when the policy says so, never.
pub fn run_supervised(subsystem: &str, policy: Policy, mut body: impl FnMut()) {
    let mut streak = 0u32;
    let mut wait = policy.base;
    loop {
        let started = std::time::Instant::now();
        match catch_unwind(AssertUnwindSafe(&mut body)) {
            Ok(()) => {
                recover(subsystem);
                return;
            }
            Err(payload) => {
                if started.elapsed() >= policy.healthy_after {
                    streak = 0;
                    wait = policy.base;
                }
                streak += 1;
                if streak > policy.max_fast_failures {
                    record_with(subsystem, payload.as_ref(), true);
                    return;
                }
                record_with(subsystem, payload.as_ref(), false);
                thread::sleep(wait);
                wait = (wait * 2).min(policy.cap);
            }
        }
    }
}

/// Records a subsystem as degraded for a failure that is not a panic (an
/// upgrade that could not be backed up, a profile that cannot be read), so
/// Diagnostics lists it beside the panicked threads. Cleared by
/// [`note_recovered`].
pub fn note_degraded(subsystem: &str, reason: &str) {
    record_with(subsystem, &reason.to_owned(), false);
}

/// Clears a record made by [`note_degraded`] once the subsystem works again.
pub fn note_recovered(subsystem: &str) {
    recover(subsystem);
}

/// Records that a supervised-in-spirit thread caught its own panic and ended,
/// for a body that has its own cleanup and so handles the unwind itself.
pub fn note_stopped(subsystem: &str, payload: &(dyn std::any::Any + Send)) {
    record_with(subsystem, payload, true);
}

/// Starts a long-lived thread that restarts after a panic with backoff
/// ([`Policy::RESTART`]). `body` must be safe to run again: it rebuilds what
/// it needs from what it captured by clone.
pub fn spawn_service(
    name: &'static str,
    body: impl FnMut() + Send + 'static,
) -> io::Result<JoinHandle<()>> {
    spawn_service_with(name, Policy::RESTART, body)
}

pub fn spawn_service_with(
    name: &'static str,
    policy: Policy,
    body: impl FnMut() + Send + 'static,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new()
        .name(name.into())
        .spawn(move || run_supervised(name, policy, body))
}

/// Starts a thread that runs `body` once. A panic is recorded under
/// `subsystem` as stopped, never silently lost; `name` is the thread's own
/// (it may carry a session id, which `subsystem` must not).
pub fn spawn_once(
    name: impl Into<String>,
    subsystem: &'static str,
    body: impl FnOnce() + Send + 'static,
) -> io::Result<JoinHandle<()>> {
    spawn_once_recovering(name, subsystem, true, body)
}

/// [`spawn_once`] for a subsystem that has several instances alive at once
/// (the output writers, one per stream). A record is by subsystem
/// name, not by thread, so a clean exit of one instance would clear the
/// `stopped` record another instance's panic had just made: the failure was
/// erased from Diagnostics by an unrelated thread finishing. This variant
/// records a panic and never clears on a clean exit.
pub fn spawn_one_of_many(
    name: impl Into<String>,
    subsystem: &'static str,
    body: impl FnOnce() + Send + 'static,
) -> io::Result<JoinHandle<()>> {
    spawn_once_recovering(name, subsystem, false, body)
}

fn spawn_once_recovering(
    name: impl Into<String>,
    subsystem: &'static str,
    clean_exit_recovers: bool,
    body: impl FnOnce() + Send + 'static,
) -> io::Result<JoinHandle<()>> {
    thread::Builder::new().name(name.into()).spawn(move || {
        match catch_unwind(AssertUnwindSafe(body)) {
            Ok(()) if clean_exit_recovers => recover(subsystem),
            Ok(()) => {}
            Err(payload) => record_with(subsystem, payload.as_ref(), true),
        }
    })
}

/// The Tauri command the diagnostics view reads.
#[cfg_attr(feature = "gui", tauri::command)]
pub fn cmd_degraded_subsystems() -> Vec<Degraded> {
    degraded()
}

/// Bounded wait when joining a stopping optional worker so `cmd_features_save`
/// never blocks the UI thread indefinitely.
const STOP_JOIN_TIMEOUT: Duration = Duration::from_millis(500);

/// Lifecycle state of an optional supervised worker.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
pub enum WorkerState {
    Running,
    TurnedOff,
    Degraded,
}

/// Unified status for an optional supervised worker, read by Diagnostics and MCP.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct WorkerStatus {
    pub name: String,
    pub state: WorkerState,
    pub reason: Option<String>,
}

type StopHook = Box<dyn Fn() + Send + Sync>;

struct StopInner {
    stopped: AtomicBool,
    gate: Mutex<bool>,
    notify: Condvar,
    hooks: Mutex<Vec<StopHook>>,
}

/// Cooperative cancellation token passed to optional supervised workers.
///
/// Workers check [`Self::is_stopped`], sleep via [`Self::wait_timeout`] (which
/// returns immediately on stop), or register an instant wake/cleanup callback
/// via [`Self::on_stop`] (for example waking a beacon or dropping a file watcher).
#[derive(Clone)]
pub struct StopToken {
    inner: Arc<StopInner>,
}

impl StopToken {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(StopInner {
                stopped: AtomicBool::new(false),
                gate: Mutex::new(false),
                notify: Condvar::new(),
                hooks: Mutex::new(Vec::new()),
            }),
        }
    }

    pub fn is_stopped(&self) -> bool {
        self.inner.stopped.load(Ordering::Acquire)
    }

    /// Signals cancellation, wakes any thread waiting in [`Self::wait_timeout`],
    /// and invokes every registered stop hook once. Idempotent.
    pub fn stop(&self) {
        let already = self.inner.stopped.swap(true, Ordering::AcqRel);
        {
            let mut gate = lock_or_recover(&self.inner.gate);
            *gate = true;
            self.inner.notify.notify_all();
        }
        if already {
            return;
        }
        let hooks: Vec<StopHook> = {
            let mut guard = lock_or_recover(&self.inner.hooks);
            std::mem::take(&mut *guard)
        };
        for hook in hooks {
            hook();
        }
    }

    /// Registers a hook invoked when [`Self::stop`] is called. If this token is
    /// already stopped, the hook runs immediately.
    pub fn on_stop(&self, hook: impl Fn() + Send + Sync + 'static) {
        let immediate = {
            let mut guard = lock_or_recover(&self.inner.hooks);
            if self.is_stopped() {
                Some(hook)
            } else {
                guard.push(Box::new(hook));
                None
            }
        };
        if let Some(hook) = immediate {
            hook();
        }
    }

    /// Sleeps for at most `duration`, returning `true` immediately if stopped.
    pub fn wait_timeout(&self, duration: Duration) -> bool {
        if self.is_stopped() {
            return true;
        }
        let deadline = Instant::now().checked_add(duration);
        let mut gate = lock_or_recover(&self.inner.gate);
        loop {
            if *gate || self.is_stopped() {
                return true;
            }
            let left = deadline.map_or(duration, |at| at.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                return false;
            }
            gate = self
                .inner
                .notify
                .wait_timeout(gate, left)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }
}

impl Default for StopToken {
    fn default() -> Self {
        Self::new()
    }
}

struct FinishSignal {
    done: Mutex<bool>,
    notify: Condvar,
}

impl FinishSignal {
    fn new() -> Self {
        Self {
            done: Mutex::new(false),
            notify: Condvar::new(),
        }
    }

    fn mark_done(&self) {
        let mut done = lock_or_recover(&self.done);
        *done = true;
        self.notify.notify_all();
    }

    fn wait_timeout(&self, timeout: Duration) -> bool {
        let deadline = Instant::now().checked_add(timeout);
        let mut done = lock_or_recover(&self.done);
        loop {
            if *done {
                return true;
            }
            let left = deadline.map_or(timeout, |at| at.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                return false;
            }
            done = self
                .notify
                .wait_timeout(done, left)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }
}

struct FinishGuard(Arc<FinishSignal>);

impl Drop for FinishGuard {
    fn drop(&mut self) {
        self.0.mark_done();
    }
}

struct RunningWorker {
    stop: StopToken,
    finish: Arc<FinishSignal>,
    handle: Option<JoinHandle<()>>,
}

impl RunningWorker {
    fn stop_and_join(mut self, name: &str, timeout: Duration) {
        self.stop.stop();
        if self.finish.wait_timeout(timeout) {
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        } else {
            log::warn!(
                target: "supervisor",
                "optional worker {name} did not exit within {}ms; detaching handle",
                timeout.as_millis()
            );
        }
    }
}

type FeaturePredicate = Arc<dyn Fn() -> bool + Send + Sync>;
type OptionalWorkerRunner = Arc<dyn Fn(StopToken) + Send + Sync>;

struct OptionalWorkerEntry {
    name: &'static str,
    degraded_subsystem: &'static str,
    off_reason: &'static str,
    policy: Policy,
    predicate: FeaturePredicate,
    runner: OptionalWorkerRunner,
    runtime: Option<RunningWorker>,
    spawn_error: Option<String>,
}

static OPTIONAL_WORKERS: Mutex<Vec<OptionalWorkerEntry>> = Mutex::new(Vec::new());
/// Serializes start/stop transitions without holding `OPTIONAL_WORKERS` across
/// predicate evaluation, thread spawns, stop hooks, or bounded joins.
static RECONCILE_LOCK: Mutex<()> = Mutex::new(());

fn run_supervised_stoppable(
    subsystem: &str,
    degraded_subsystem: &str,
    policy: Policy,
    stop: StopToken,
    runner: OptionalWorkerRunner,
) {
    let mut streak = 0u32;
    let mut wait = policy.base;
    loop {
        if stop.is_stopped() {
            recover(subsystem);
            if degraded_subsystem != subsystem {
                recover(degraded_subsystem);
            }
            return;
        }
        let started = Instant::now();
        match catch_unwind(AssertUnwindSafe(|| runner(stop.clone()))) {
            Ok(()) => {
                recover(subsystem);
                if stop.is_stopped() && degraded_subsystem != subsystem {
                    recover(degraded_subsystem);
                }
                return;
            }
            Err(payload) => {
                if stop.is_stopped() {
                    recover(subsystem);
                    if degraded_subsystem != subsystem {
                        recover(degraded_subsystem);
                    }
                    return;
                }
                if started.elapsed() >= policy.healthy_after {
                    streak = 0;
                    wait = policy.base;
                }
                streak += 1;
                if streak > policy.max_fast_failures {
                    record_with(subsystem, payload.as_ref(), true);
                    return;
                }
                record_with(subsystem, payload.as_ref(), false);
                if stop.wait_timeout(wait) {
                    recover(subsystem);
                    if degraded_subsystem != subsystem {
                        recover(degraded_subsystem);
                    }
                    return;
                }
                wait = (wait * 2).min(policy.cap);
            }
        }
    }
}

fn spawn_optional_worker(
    name: &'static str,
    degraded_subsystem: &'static str,
    policy: Policy,
    runner: OptionalWorkerRunner,
) -> io::Result<RunningWorker> {
    let stop = StopToken::new();
    let finish = Arc::new(FinishSignal::new());
    let worker_stop = stop.clone();
    let worker_finish = Arc::clone(&finish);
    let handle = spawn_one_of_many(name, name, move || {
        let _guard = FinishGuard(worker_finish);
        run_supervised_stoppable(name, degraded_subsystem, policy, worker_stop, runner);
    })?;
    Ok(RunningWorker {
        stop,
        finish,
        handle: Some(handle),
    })
}

/// Registers an optional background worker with a declarative feature predicate
/// and immediately reconciles its lifecycle (starting it only if enabled).
pub fn register_optional_worker(
    name: &'static str,
    degraded_subsystem: &'static str,
    off_reason: &'static str,
    predicate: impl Fn() -> bool + Send + Sync + 'static,
    runner: impl Fn(StopToken) + Send + Sync + 'static,
) {
    register_optional_worker_with_policy(
        name,
        degraded_subsystem,
        off_reason,
        Policy::RESTART,
        predicate,
        runner,
    );
}

/// Registers an optional background worker with an explicit restart [`Policy`].
pub fn register_optional_worker_with_policy(
    name: &'static str,
    degraded_subsystem: &'static str,
    off_reason: &'static str,
    policy: Policy,
    predicate: impl Fn() -> bool + Send + Sync + 'static,
    runner: impl Fn(StopToken) + Send + Sync + 'static,
) {
    let _reconcile = lock_or_recover(&RECONCILE_LOCK);
    let previous = {
        let mut workers = lock_or_recover(&OPTIONAL_WORKERS);
        let entry = OptionalWorkerEntry {
            name,
            degraded_subsystem,
            off_reason,
            policy,
            predicate: Arc::new(predicate),
            runner: Arc::new(runner),
            runtime: None,
            spawn_error: None,
        };
        if let Some(existing) = workers.iter_mut().find(|w| w.name == name) {
            let old = std::mem::replace(existing, entry);
            old.runtime
        } else {
            workers.push(entry);
            None
        }
    };
    if let Some(running) = previous {
        running.stop_and_join(name, STOP_JOIN_TIMEOUT);
    }
    reconcile_locked();
}

#[cfg(test)]
pub(crate) fn unregister_optional_worker(name: &str) {
    let _reconcile = lock_or_recover(&RECONCILE_LOCK);
    let removed = {
        let mut workers = lock_or_recover(&OPTIONAL_WORKERS);
        workers
            .iter()
            .position(|w| w.name == name)
            .map(|idx| workers.remove(idx))
    };
    if let Some(entry) = removed {
        if let Some(running) = entry.runtime {
            running.stop_and_join(entry.name, STOP_JOIN_TIMEOUT);
        }
        recover(entry.name);
        if entry.degraded_subsystem != entry.name {
            recover(entry.degraded_subsystem);
        }
    }
}

/// Re-evaluates every registered optional worker's feature predicate and starts
/// or stops workers to match. Safe to call from any thread; idempotent and
/// deadlock-free.
pub fn reconcile_optional_workers() {
    let _reconcile = lock_or_recover(&RECONCILE_LOCK);
    reconcile_locked();
}

fn reconcile_locked() {
    let snapshot: Vec<(
        &'static str,
        &'static str,
        Policy,
        FeaturePredicate,
        OptionalWorkerRunner,
    )> = {
        let workers = lock_or_recover(&OPTIONAL_WORKERS);
        workers
            .iter()
            .map(|w| {
                (
                    w.name,
                    w.degraded_subsystem,
                    w.policy,
                    Arc::clone(&w.predicate),
                    Arc::clone(&w.runner),
                )
            })
            .collect()
    };

    for (name, degraded_subsystem, policy, predicate, runner) in snapshot {
        let want_running = predicate();
        if want_running {
            let already_running = {
                let workers = lock_or_recover(&OPTIONAL_WORKERS);
                workers
                    .iter()
                    .find(|w| w.name == name)
                    .is_some_and(|w| w.runtime.is_some())
            };
            if already_running {
                continue;
            }
            match spawn_optional_worker(name, degraded_subsystem, policy, runner) {
                Ok(running) => {
                    let mut workers = lock_or_recover(&OPTIONAL_WORKERS);
                    if let Some(entry) = workers.iter_mut().find(|w| w.name == name) {
                        entry.runtime = Some(running);
                        entry.spawn_error = None;
                    } else {
                        drop(workers);
                        running.stop_and_join(name, STOP_JOIN_TIMEOUT);
                    }
                }
                Err(error) => {
                    let msg = format!("could not start {name}: {error}");
                    log::warn!(target: "supervisor", "{msg}");
                    let mut workers = lock_or_recover(&OPTIONAL_WORKERS);
                    if let Some(entry) = workers.iter_mut().find(|w| w.name == name) {
                        entry.spawn_error = Some(msg);
                    }
                }
            }
        } else {
            let to_stop = {
                let mut workers = lock_or_recover(&OPTIONAL_WORKERS);
                workers.iter_mut().find(|w| w.name == name).and_then(|w| {
                    w.spawn_error = None;
                    w.runtime.take()
                })
            };
            if let Some(running) = to_stop {
                running.stop_and_join(name, STOP_JOIN_TIMEOUT);
            }
            recover(name);
            if degraded_subsystem != name {
                recover(degraded_subsystem);
            }
        }
    }
}

/// Snapshot of every registered optional worker's current lifecycle state.
pub fn optional_worker_statuses() -> Vec<WorkerStatus> {
    struct WorkerSnapshot {
        name: &'static str,
        degraded_subsystem: &'static str,
        off_reason: &'static str,
        predicate: FeaturePredicate,
        is_running: bool,
        spawn_error: Option<String>,
    }

    let entries: Vec<WorkerSnapshot> = {
        let workers = lock_or_recover(&OPTIONAL_WORKERS);
        workers
            .iter()
            .map(|w| WorkerSnapshot {
                name: w.name,
                degraded_subsystem: w.degraded_subsystem,
                off_reason: w.off_reason,
                predicate: Arc::clone(&w.predicate),
                is_running: w.runtime.is_some(),
                spawn_error: w.spawn_error.clone(),
            })
            .collect()
    };
    let degraded_list = degraded();
    entries
        .into_iter()
        .map(|entry| {
            let WorkerSnapshot {
                name,
                degraded_subsystem,
                off_reason,
                predicate,
                is_running,
                spawn_error,
            } = entry;
            if !predicate() {
                return WorkerStatus {
                    name: name.to_owned(),
                    state: WorkerState::TurnedOff,
                    reason: Some(off_reason.to_owned()),
                };
            }
            if let Some(err) = spawn_error {
                return WorkerStatus {
                    name: name.to_owned(),
                    state: WorkerState::Degraded,
                    reason: Some(err),
                };
            }
            if let Some(fault) = degraded_list
                .iter()
                .find(|d| d.subsystem == name || d.subsystem == degraded_subsystem)
            {
                return WorkerStatus {
                    name: name.to_owned(),
                    state: WorkerState::Degraded,
                    reason: Some(fault.reason.clone()),
                };
            }
            if is_running {
                WorkerStatus {
                    name: name.to_owned(),
                    state: WorkerState::Running,
                    reason: None,
                }
            } else {
                WorkerStatus {
                    name: name.to_owned(),
                    state: WorkerState::TurnedOff,
                    reason: Some(off_reason.to_owned()),
                }
            }
        })
        .collect()
}

/// The Tauri command Diagnostics and frontend stores read for optional worker states.
#[cfg_attr(feature = "gui", tauri::command)]
pub fn cmd_supervisor_workers() -> Vec<WorkerStatus> {
    optional_worker_statuses()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Instant;

    fn wait(within: Duration, done: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + within;
        while !done() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        done()
    }

    /// The defect: a panic in a clock thread ended scheduled work with nothing
    /// to say so. A tick that panics is listed, the thread keeps ticking, and
    /// the listing clears when a tick completes again.
    #[test]
    fn a_panicking_tick_is_listed_then_recovers_and_the_loop_survives() {
        const NAME: &str = "supervisor-test-clock";
        // The listing is cleared by the next successful tick. Two panics and
        // then a recovery is a window of about ten milliseconds; on a loaded
        // runner the test thread misses it and the assertion fails even though
        // the panic was recorded. Hold the panic until this test has seen the
        // listing, then let a tick complete.
        let panicking = Arc::new(AtomicBool::new(true));
        let flag = panicking.clone();
        let ticks = Arc::new(AtomicUsize::new(0));
        let seen = ticks.clone();
        spawn_loop(NAME, Duration::from_millis(5), move || {
            if flag.load(Ordering::SeqCst) {
                panic!("injected panic");
            }
            seen.fetch_add(1, Ordering::SeqCst);
        })
        .unwrap();
        let listed = || degraded().into_iter().find(|d| d.subsystem == NAME);
        assert!(wait(Duration::from_secs(5), || listed().is_some()));
        let first = listed().unwrap();
        assert!(first.reason.contains("injected panic"), "{first:?}");
        panicking.store(false, Ordering::SeqCst);
        assert!(
            wait(Duration::from_secs(5), || {
                ticks.load(Ordering::SeqCst) >= 1 && listed().is_none()
            }),
            "the loop did not survive the panic and recover"
        );
    }

    fn fast(max: u32) -> Policy {
        Policy {
            base: Duration::from_millis(2),
            cap: Duration::from_millis(8),
            healthy_after: Duration::from_secs(60),
            max_fast_failures: max,
        }
    }

    #[test]
    fn a_service_that_panics_is_restarted_with_backoff_then_recovers() {
        const NAME: &str = "supervisor-test-service";
        let runs = Arc::new(AtomicUsize::new(0));
        let seen = runs.clone();
        let handle = spawn_service_with(NAME, fast(8), move || {
            if seen.fetch_add(1, Ordering::SeqCst) < 2 {
                panic!("injected service panic");
            }
        })
        .unwrap();
        handle.join().unwrap();
        assert_eq!(
            runs.load(Ordering::SeqCst),
            3,
            "restarted twice, then returned"
        );
        assert!(
            degraded().iter().all(|d| d.subsystem != NAME),
            "a finished service stays listed"
        );
    }

    #[test]
    fn a_service_that_keeps_panicking_stops_visibly() {
        const NAME: &str = "supervisor-test-flapping";
        let handle = spawn_service_with(NAME, fast(3), || panic!("always")).unwrap();
        handle.join().unwrap();
        let entry = degraded()
            .into_iter()
            .find(|d| d.subsystem == NAME)
            .unwrap();
        assert!(entry.stopped && entry.panics == 4, "{entry:?}");
        recover(NAME);
    }

    #[test]
    fn spawn_once_records_a_panic_as_stopped_and_never_reruns() {
        const NAME: &str = "supervisor-test-once";
        let runs = Arc::new(AtomicUsize::new(0));
        let seen = runs.clone();
        spawn_once("supervisor-once-7", NAME, move || {
            seen.fetch_add(1, Ordering::SeqCst);
            panic!("injected once panic");
        })
        .unwrap()
        .join()
        .unwrap();
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        let entry = degraded()
            .into_iter()
            .find(|d| d.subsystem == NAME)
            .unwrap();
        assert!(entry.stopped && entry.reason.contains("injected once panic"));
        // A later clean run of the same subsystem clears it.
        spawn_once("supervisor-once-8", NAME, || {})
            .unwrap()
            .join()
            .unwrap();
        assert!(degraded().iter().all(|d| d.subsystem != NAME));
    }

    #[test]
    fn a_clean_exit_of_one_of_many_instances_keeps_anothers_stopped_record() {
        const NAME: &str = "supervisor-test-one-of-many";
        spawn_one_of_many("supervisor-many-1", NAME, || panic!("instance one"))
            .unwrap()
            .join()
            .unwrap();
        spawn_one_of_many("supervisor-many-2", NAME, || {})
            .unwrap()
            .join()
            .unwrap();
        let entry = degraded()
            .into_iter()
            .find(|d| d.subsystem == NAME)
            .expect("a sibling's clean exit cleared the stopped record");
        assert!(entry.stopped && entry.reason.contains("instance one"));
        recover(NAME);
    }

    #[test]
    fn a_panic_reason_is_one_bounded_line() {
        let payload: Box<dyn std::any::Any + Send> =
            Box::new(format!("bad\nnews\u{1b}[31m{}", "x".repeat(10_000)));
        record("supervisor-test-bounded", payload.as_ref());
        let entry = degraded()
            .into_iter()
            .find(|d| d.subsystem == "supervisor-test-bounded")
            .unwrap();
        assert!(entry.reason.chars().count() <= MAX_REASON_CHARS);
        assert!(!entry.reason.chars().any(char::is_control));
        recover("supervisor-test-bounded");
    }

    #[test]
    fn disabled_optional_worker_is_never_spawned_and_reports_turned_off() {
        const NAME: &str = "supervisor-test-opt-off";
        let starts = Arc::new(AtomicUsize::new(0));
        let starts_clone = Arc::clone(&starts);
        register_optional_worker(
            NAME,
            NAME,
            "Turned off in Settings -> Features",
            || false,
            move |_stop| {
                starts_clone.fetch_add(1, Ordering::SeqCst);
            },
        );
        let status = optional_worker_statuses()
            .into_iter()
            .find(|w| w.name == NAME)
            .expect("registered worker should be listed");
        assert_eq!(status.state, WorkerState::TurnedOff);
        assert_eq!(starts.load(Ordering::SeqCst), 0);
        assert!(
            degraded().iter().all(|d| d.subsystem != NAME),
            "turned-off worker must not appear in degraded()"
        );
        unregister_optional_worker(NAME);
    }

    #[test]
    fn optional_worker_starts_stops_and_restarts_cleanly_on_predicate_toggle() {
        const NAME: &str = "supervisor-test-opt-toggle";
        let enabled = Arc::new(AtomicBool::new(false));
        let starts = Arc::new(AtomicUsize::new(0));
        let active = Arc::new(AtomicUsize::new(0));
        let hook_calls = Arc::new(AtomicUsize::new(0));

        let enabled_p = Arc::clone(&enabled);
        let starts_r = Arc::clone(&starts);
        let active_r = Arc::clone(&active);
        let hooks_r = Arc::clone(&hook_calls);

        register_optional_worker(
            NAME,
            NAME,
            "Turned off",
            move || enabled_p.load(Ordering::SeqCst),
            move |stop| {
                starts_r.fetch_add(1, Ordering::SeqCst);
                active_r.fetch_add(1, Ordering::SeqCst);
                let hooks_cb = Arc::clone(&hooks_r);
                stop.on_stop(move || {
                    hooks_cb.fetch_add(1, Ordering::SeqCst);
                });
                while !stop.is_stopped() {
                    if stop.wait_timeout(Duration::from_secs(10)) {
                        break;
                    }
                }
                active_r.fetch_sub(1, Ordering::SeqCst);
            },
        );

        let status = || {
            optional_worker_statuses()
                .into_iter()
                .find(|w| w.name == NAME)
                .unwrap()
        };

        assert_eq!(status().state, WorkerState::TurnedOff);
        assert_eq!(starts.load(Ordering::SeqCst), 0);

        // Enable -> starts worker.
        enabled.store(true, Ordering::SeqCst);
        reconcile_optional_workers();
        assert!(wait(Duration::from_secs(2), || active
            .load(Ordering::SeqCst)
            == 1));
        assert_eq!(status().state, WorkerState::Running);
        assert_eq!(starts.load(Ordering::SeqCst), 1);

        // Disable -> stops immediately via StopToken and runs stop hook.
        enabled.store(false, Ordering::SeqCst);
        reconcile_optional_workers();
        assert_eq!(active.load(Ordering::SeqCst), 0);
        assert_eq!(hook_calls.load(Ordering::SeqCst), 1);
        assert_eq!(status().state, WorkerState::TurnedOff);

        // Re-enable -> starts a fresh instance.
        enabled.store(true, Ordering::SeqCst);
        reconcile_optional_workers();
        assert!(wait(Duration::from_secs(2), || active
            .load(Ordering::SeqCst)
            == 1));
        assert_eq!(starts.load(Ordering::SeqCst), 2);
        assert_eq!(status().state, WorkerState::Running);

        unregister_optional_worker(NAME);
        assert_eq!(active.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn rapid_repeated_toggles_never_duplicate_or_panic() {
        const NAME: &str = "supervisor-test-opt-stress";
        let enabled = Arc::new(AtomicBool::new(false));
        let active = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));

        let enabled_p = Arc::clone(&enabled);
        let active_r = Arc::clone(&active);
        let max_r = Arc::clone(&max_concurrent);

        register_optional_worker(
            NAME,
            NAME,
            "Turned off",
            move || enabled_p.load(Ordering::SeqCst),
            move |stop| {
                let now = active_r.fetch_add(1, Ordering::SeqCst) + 1;
                max_r.fetch_max(now, Ordering::SeqCst);
                while !stop.is_stopped() {
                    if stop.wait_timeout(Duration::from_secs(10)) {
                        break;
                    }
                }
                active_r.fetch_sub(1, Ordering::SeqCst);
            },
        );

        for i in 0..40 {
            enabled.store(i % 2 == 0, Ordering::SeqCst);
            reconcile_optional_workers();
        }
        enabled.store(false, Ordering::SeqCst);
        reconcile_optional_workers();

        assert_eq!(active.load(Ordering::SeqCst), 0);
        assert!(
            max_concurrent.load(Ordering::SeqCst) <= 1,
            "duplicate worker instances ran concurrently: {}",
            max_concurrent.load(Ordering::SeqCst)
        );
        unregister_optional_worker(NAME);
    }

    #[test]
    fn panicking_optional_worker_reports_degraded_distinct_from_turned_off() {
        const NAME: &str = "supervisor-test-opt-panic";
        let enabled = Arc::new(AtomicBool::new(true));
        let enabled_p = Arc::clone(&enabled);

        register_optional_worker_with_policy(
            NAME,
            NAME,
            "Turned off",
            fast(1),
            move || enabled_p.load(Ordering::SeqCst),
            move |_stop| {
                panic!("boom optional worker");
            },
        );

        assert!(wait(Duration::from_secs(2), || {
            optional_worker_statuses()
                .into_iter()
                .any(|w| w.name == NAME && w.state == WorkerState::Degraded)
        }));
        let st = optional_worker_statuses()
            .into_iter()
            .find(|w| w.name == NAME)
            .unwrap();
        assert_eq!(st.state, WorkerState::Degraded);
        assert!(
            st.reason
                .as_deref()
                .is_some_and(|r| r.contains("boom optional worker")),
            "{st:?}"
        );

        // Turning it off clears degraded and reports TurnedOff.
        enabled.store(false, Ordering::SeqCst);
        reconcile_optional_workers();
        let st = optional_worker_statuses()
            .into_iter()
            .find(|w| w.name == NAME)
            .unwrap();
        assert_eq!(st.state, WorkerState::TurnedOff);
        assert!(degraded().iter().all(|d| d.subsystem != NAME));

        unregister_optional_worker(NAME);
    }
}
