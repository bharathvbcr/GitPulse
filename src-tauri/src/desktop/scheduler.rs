//! Central idle-aware background scheduler for desktop services.
//!
//! Consolidates periodic and event-driven desktop background tasks
//! (`workbench-verification`, `workbench-ci-watch`, `relief-surfaces`, and
//! `waylode-awake-monitor` idle auto-agents checks) under one hibernation
//! contract connected to [`super::hibernate::complete_hibernated_transition`]
//! and [`super::hibernate::main_ready`].
//!
//! # Fault isolation
//!
//! The scheduler coordinator thread never executes task bodies directly. Every
//! due or woken task is dispatched onto a bounded helper worker pool under
//! [`std::panic::catch_unwind`], so a slow blocking call (`gh`, Manvi sidecar)
//! or a panicking task never delays or terminates sibling tasks.

use std::collections::VecDeque;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Maximum helper worker threads spawned concurrently for scheduler tasks.
const MAX_HELPER_WORKERS: usize = 8;

/// How long an idle helper worker waits for more work before retiring.
const HELPER_IDLE_TIMEOUT: Duration = Duration::from_secs(15);

/// Named wake triggers that can wake subscribed tasks even while hibernated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WakeEvent {
    /// A workbench task, run, or event was written (in-process or external MCP).
    WorkbenchWrite,
    /// `host-relief.v1.json` changed on disk.
    ReliefStatusChanged,
    /// The main window returned from hibernation (`main_ready`).
    MainReady,
    /// Keep Awake configuration or session state changed.
    AwakeChanged,
}

/// How a registered task behaves while the main window is hibernated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HibernationPolicy {
    /// Produce zero scheduled timer wakeups while hibernated; only an explicit
    /// subscribed [`WakeEvent`] or [`DesktopScheduler::wake_task`] can run it.
    Park,
    /// Relax periodic wakes to the given interval while hibernated.
    Backoff(Duration),
}

/// Registration parameters for a managed background task.
pub struct TaskSpec {
    pub id: &'static str,
    /// Periodic interval while active (not hibernated). `None` means purely
    /// event-driven (zero periodic timer wakeups even while active).
    pub active_interval: Option<Duration>,
    pub hibernation_policy: HibernationPolicy,
    /// Events that wake this task immediately (even while parked in hibernation).
    pub wake_events: Vec<WakeEvent>,
    /// Whether exiting hibernation (`set_hibernated(false)`) triggers an
    /// immediate run.
    pub wake_on_resume: bool,
    /// Whether the task should run once immediately after registration (when
    /// not hibernated).
    pub run_immediately: bool,
}

/// Read-only status snapshot of a registered task, for diagnostics and tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSnapshot {
    pub id: &'static str,
    pub parked: bool,
    pub in_flight: bool,
    pub run_count: u64,
    pub panic_count: u64,
    pub active_interval: Option<Duration>,
    pub hibernation_policy: HibernationPolicy,
}

type TaskRunner = Arc<Mutex<Box<dyn FnMut() + Send + 'static>>>;

struct RegisteredTask {
    id: &'static str,
    active_interval: Option<Duration>,
    hibernation_policy: HibernationPolicy,
    wake_events: Vec<WakeEvent>,
    wake_on_resume: bool,
    runner: TaskRunner,
    next_due: Option<Instant>,
    pending_wake: bool,
    in_flight: bool,
    run_count: u64,
    panic_count: u64,
}

impl RegisteredTask {
    fn is_parked(&self, hibernated: bool) -> bool {
        hibernated && self.hibernation_policy == HibernationPolicy::Park && !self.pending_wake
    }

    fn compute_next_due(&self, now: Instant, hibernated: bool) -> Option<Instant> {
        if hibernated {
            match self.hibernation_policy {
                HibernationPolicy::Park => None,
                HibernationPolicy::Backoff(interval) => Some(now + interval),
            }
        } else {
            self.active_interval.map(|interval| now + interval)
        }
    }
}

#[derive(Default)]
struct SchedulerState {
    hibernated: bool,
    shutdown: bool,
    coordinator_started: bool,
    tasks: Vec<RegisteredTask>,
}

struct HelperPoolState {
    queue: VecDeque<Box<dyn FnOnce() + Send>>,
    total_workers: usize,
    idle_workers: usize,
    shutdown: bool,
}

struct HelperPool {
    max_workers: usize,
    idle_timeout: Duration,
    inner: Arc<(Mutex<HelperPoolState>, Condvar)>,
}

impl HelperPool {
    fn new(max_workers: usize, idle_timeout: Duration) -> Self {
        Self {
            max_workers: max_workers.max(1),
            idle_timeout,
            inner: Arc::new((
                Mutex::new(HelperPoolState {
                    queue: VecDeque::new(),
                    total_workers: 0,
                    idle_workers: 0,
                    shutdown: false,
                }),
                Condvar::new(),
            )),
        }
    }

    fn submit(&self, job: Box<dyn FnOnce() + Send>) -> bool {
        let (lock, cvar) = &*self.inner;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        if state.shutdown {
            return false;
        }
        state.queue.push_back(job);
        if state.idle_workers > 0 {
            cvar.notify_one();
            return true;
        }
        if state.total_workers < self.max_workers {
            state.total_workers += 1;
            let shared = Arc::clone(&self.inner);
            let idle_timeout = self.idle_timeout;
            drop(state);
            if let Err(err) = crate::supervisor::spawn_once(
                "desktop-scheduler-worker",
                "desktop scheduler helper worker",
                move || helper_worker_loop(shared, idle_timeout),
            ) {
                log::warn!(target: "desktop", "scheduler helper worker did not start: {err}");
                let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
                state.total_workers = state.total_workers.saturating_sub(1);
                if state.total_workers == 0 {
                    // No live workers to pick up the queued job; drop it so
                    // caller can clear `in_flight`.
                    let _ = state.queue.pop_back();
                    return false;
                }
            }
            return true;
        }
        cvar.notify_one();
        true
    }

    fn shutdown(&self) {
        let (lock, cvar) = &*self.inner;
        let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
        state.shutdown = true;
        state.queue.clear();
        cvar.notify_all();
    }
}

fn helper_worker_loop(shared: Arc<(Mutex<HelperPoolState>, Condvar)>, idle_timeout: Duration) {
    let (lock, cvar) = &*shared;
    loop {
        let job = {
            let mut state = lock.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if let Some(job) = state.queue.pop_front() {
                    break Some(job);
                }
                if state.shutdown {
                    state.total_workers = state.total_workers.saturating_sub(1);
                    return;
                }
                state.idle_workers += 1;
                let (next_state, wait_res) = cvar
                    .wait_timeout(state, idle_timeout)
                    .unwrap_or_else(PoisonError::into_inner);
                state = next_state;
                state.idle_workers = state.idle_workers.saturating_sub(1);
                if let Some(job) = state.queue.pop_front() {
                    break Some(job);
                }
                if state.shutdown || wait_res.timed_out() {
                    state.total_workers = state.total_workers.saturating_sub(1);
                    return;
                }
            }
        };

        if let Some(job) = job {
            let _ = std::panic::catch_unwind(AssertUnwindSafe(job));
        }
    }
}

struct SchedulerInner {
    state: Mutex<SchedulerState>,
    cvar: Condvar,
    helpers: HelperPool,
}

/// Clonable handle to the central idle-aware background scheduler.
#[derive(Clone)]
pub struct DesktopScheduler {
    inner: Arc<SchedulerInner>,
}

impl Default for DesktopScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl DesktopScheduler {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(SchedulerInner {
                state: Mutex::new(SchedulerState::default()),
                cvar: Condvar::new(),
                helpers: HelperPool::new(MAX_HELPER_WORKERS, HELPER_IDLE_TIMEOUT),
            }),
        }
    }

    /// Registers a background task with explicit wake triggers and hibernation
    /// policy. Replacing an existing task with the same `spec.id` updates it
    /// in place.
    pub fn register<F>(&self, spec: TaskSpec, run: F) -> bool
    where
        F: FnMut() + Send + 'static,
    {
        let now = Instant::now();
        let should_spawn = {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if state.shutdown {
                return false;
            }
            let hibernated = state.hibernated;
            let next_due = if hibernated {
                match spec.hibernation_policy {
                    HibernationPolicy::Park => None,
                    HibernationPolicy::Backoff(interval) => Some(now + interval),
                }
            } else if spec.run_immediately {
                Some(now)
            } else {
                spec.active_interval.map(|interval| now + interval)
            };

            let task = RegisteredTask {
                id: spec.id,
                active_interval: spec.active_interval,
                hibernation_policy: spec.hibernation_policy,
                wake_events: spec.wake_events,
                wake_on_resume: spec.wake_on_resume,
                runner: Arc::new(Mutex::new(Box::new(run))),
                next_due,
                pending_wake: !hibernated && spec.run_immediately,
                in_flight: false,
                run_count: 0,
                panic_count: 0,
            };

            if let Some(existing) = state.tasks.iter_mut().find(|t| t.id == spec.id) {
                *existing = task;
            } else {
                state.tasks.push(task);
            }

            if !state.coordinator_started {
                state.coordinator_started = true;
                true
            } else {
                false
            }
        };

        if should_spawn {
            let inner = Arc::clone(&self.inner);
            if let Err(err) = crate::supervisor::spawn_once(
                "desktop-scheduler",
                "desktop idle-aware scheduler",
                move || coordinator_loop(inner),
            ) {
                log::warn!(target: "desktop", "desktop scheduler did not start: {err}");
                let mut state = self
                    .inner
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                state.coordinator_started = false;
                return false;
            }
        }

        self.inner.cvar.notify_all();
        true
    }

    /// Removes a registered task by ID.
    pub fn unregister(&self, id: &str) {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.tasks.retain(|t| t.id != id);
        self.inner.cvar.notify_all();
    }

    /// Transitions the scheduler into or out of hibernation.
    ///
    /// Entering hibernation (`true`) parks every [`HibernationPolicy::Park`]
    /// task immediately so zero scheduled timer wakeups occur. Leaving
    /// hibernation (`false`) resumes periodic tasks and immediately wakes any
    /// task with `wake_on_resume: true`.
    pub fn set_hibernated(&self, hibernated: bool) {
        let now = Instant::now();
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if state.hibernated == hibernated {
            return;
        }
        state.hibernated = hibernated;
        for task in &mut state.tasks {
            if hibernated {
                match task.hibernation_policy {
                    HibernationPolicy::Park => {
                        task.next_due = None;
                        task.pending_wake = false;
                    }
                    HibernationPolicy::Backoff(interval) => {
                        task.next_due = Some(now + interval);
                    }
                }
            } else if task.wake_on_resume {
                task.pending_wake = true;
                task.next_due = Some(now);
            } else {
                task.next_due = task.active_interval.map(|interval| now + interval);
            }
        }
        self.inner.cvar.notify_all();
    }

    /// Returns whether the scheduler is currently in hibernated state.
    pub fn is_hibernated(&self) -> bool {
        self.inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .hibernated
    }

    /// Wakes only the tasks subscribed to `event`. Other parked tasks remain
    /// asleep.
    pub fn notify_event(&self, event: WakeEvent) {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut woke_any = false;
        for task in &mut state.tasks {
            if task.wake_events.contains(&event) {
                task.pending_wake = true;
                woke_any = true;
            }
        }
        if woke_any {
            self.inner.cvar.notify_all();
        }
    }

    /// Explicitly wakes a single task by ID.
    pub fn wake_task(&self, id: &str) {
        let mut state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(task) = state.tasks.iter_mut().find(|t| t.id == id) {
            task.pending_wake = true;
            self.inner.cvar.notify_all();
        }
    }

    /// Returns a snapshot of all registered tasks and their current state.
    pub fn task_snapshots(&self) -> Vec<TaskSnapshot> {
        let state = self
            .inner
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let hibernated = state.hibernated;
        state
            .tasks
            .iter()
            .map(|t| TaskSnapshot {
                id: t.id,
                parked: t.is_parked(hibernated),
                in_flight: t.in_flight,
                run_count: t.run_count,
                panic_count: t.panic_count,
                active_interval: t.active_interval,
                hibernation_policy: t.hibernation_policy,
            })
            .collect()
    }

    /// Stops the coordinator loop and all helper workers.
    pub fn shutdown(&self) {
        {
            let mut state = self
                .inner
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            state.shutdown = true;
            state.tasks.clear();
        }
        self.inner.cvar.notify_all();
        self.inner.helpers.shutdown();
    }
}

fn coordinator_loop(inner: Arc<SchedulerInner>) {
    loop {
        let to_dispatch: Vec<(&'static str, TaskRunner)> = {
            let mut state = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if state.shutdown {
                    state.coordinator_started = false;
                    return;
                }
                let now = Instant::now();
                let hibernated = state.hibernated;
                let mut ready = Vec::new();
                let mut earliest_due: Option<Instant> = None;

                for task in &mut state.tasks {
                    if task.in_flight {
                        continue;
                    }
                    let wake_now = task.pending_wake
                        || task.next_due.is_some_and(|due| {
                            due <= now
                                && (!hibernated
                                    || matches!(
                                        task.hibernation_policy,
                                        HibernationPolicy::Backoff(_)
                                    ))
                        });
                    if wake_now {
                        task.in_flight = true;
                        task.pending_wake = false;
                        task.next_due = None;
                        ready.push((task.id, Arc::clone(&task.runner)));
                    } else if let Some(due) = task.next_due {
                        if !hibernated
                            || matches!(task.hibernation_policy, HibernationPolicy::Backoff(_))
                        {
                            earliest_due = Some(match earliest_due {
                                Some(cur) => cur.min(due),
                                None => due,
                            });
                        }
                    }
                }

                if !ready.is_empty() {
                    break ready;
                }

                // When all tasks are parked or purely event-driven with no
                // pending wake, block indefinitely on the condvar (zero timer
                // wakeups).
                state = match earliest_due {
                    None => inner
                        .cvar
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner),
                    Some(due) => {
                        let wait = due.saturating_duration_since(Instant::now());
                        if wait.is_zero() {
                            continue;
                        }
                        inner
                            .cvar
                            .wait_timeout(state, wait)
                            .unwrap_or_else(PoisonError::into_inner)
                            .0
                    }
                };
            }
        };

        for (task_id, runner) in to_dispatch {
            let done_inner = Arc::clone(&inner);
            let submitted = inner.helpers.submit(Box::new(move || {
                let outcome = std::panic::catch_unwind(AssertUnwindSafe(|| {
                    let mut guard = runner.lock().unwrap_or_else(PoisonError::into_inner);
                    (guard)();
                }));

                let panicked = outcome.is_err();
                if panicked {
                    log::error!(
                        target: "desktop",
                        "scheduled task `{task_id}` panicked; isolating failure from sibling tasks"
                    );
                    crate::supervisor::note_degraded(task_id, "scheduled task panicked");
                }

                let now = Instant::now();
                let mut state = done_inner
                    .state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                let hibernated = state.hibernated;
                if let Some(task) = state.tasks.iter_mut().find(|t| t.id == task_id) {
                    task.in_flight = false;
                    if panicked {
                        task.panic_count = task.panic_count.saturating_add(1);
                    } else {
                        task.run_count = task.run_count.saturating_add(1);
                    }
                    if !task.pending_wake {
                        task.next_due = task.compute_next_due(now, hibernated);
                    }
                }
                done_inner.cvar.notify_all();
            }));

            if !submitted {
                let now = Instant::now();
                let mut state = inner.state.lock().unwrap_or_else(PoisonError::into_inner);
                let hibernated = state.hibernated;
                if let Some(task) = state.tasks.iter_mut().find(|t| t.id == task_id) {
                    task.in_flight = false;
                    task.next_due = task.compute_next_due(now, hibernated);
                }
                inner.cvar.notify_all();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if pred() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        pred()
    }

    #[test]
    fn hibernation_parks_all_tasks_and_targeted_event_wakes_only_subscriber() {
        let scheduler = DesktopScheduler::new();
        let verif_runs = Arc::new(AtomicUsize::new(0));
        let ci_runs = Arc::new(AtomicUsize::new(0));
        let relief_runs = Arc::new(AtomicUsize::new(0));
        let awake_runs = Arc::new(AtomicUsize::new(0));

        for (id, counter, events, interval) in [
            (
                "workbench-verification",
                Arc::clone(&verif_runs),
                vec![WakeEvent::WorkbenchWrite, WakeEvent::MainReady],
                Some(Duration::from_millis(30)),
            ),
            (
                "workbench-ci-watch",
                Arc::clone(&ci_runs),
                vec![WakeEvent::WorkbenchWrite, WakeEvent::MainReady],
                Some(Duration::from_millis(30)),
            ),
            (
                "relief-surfaces",
                Arc::clone(&relief_runs),
                vec![WakeEvent::ReliefStatusChanged, WakeEvent::MainReady],
                None,
            ),
            (
                "waylode-awake-monitor",
                Arc::clone(&awake_runs),
                vec![WakeEvent::WorkbenchWrite, WakeEvent::MainReady],
                Some(Duration::from_millis(30)),
            ),
        ] {
            assert!(scheduler.register(
                TaskSpec {
                    id,
                    active_interval: interval,
                    hibernation_policy: HibernationPolicy::Park,
                    wake_events: events,
                    wake_on_resume: true,
                    run_immediately: true,
                },
                move || {
                    counter.fetch_add(1, Ordering::AcqRel);
                },
            ));
        }

        // Wait for initial runs while active.
        assert!(wait_until(Duration::from_secs(2), || {
            verif_runs.load(Ordering::Acquire) >= 1
                && ci_runs.load(Ordering::Acquire) >= 1
                && relief_runs.load(Ordering::Acquire) >= 1
                && awake_runs.load(Ordering::Acquire) >= 1
        }));

        // Enter hibernation: all four tasks must park with zero scheduled wakeups.
        scheduler.set_hibernated(true);
        assert!(wait_until(Duration::from_secs(1), || {
            let snaps = scheduler.task_snapshots();
            snaps.len() == 4 && snaps.iter().all(|s| s.parked && !s.in_flight)
        }));

        let v_before = verif_runs.load(Ordering::Acquire);
        let c_before = ci_runs.load(Ordering::Acquire);
        let r_before = relief_runs.load(Ordering::Acquire);
        let a_before = awake_runs.load(Ordering::Acquire);

        std::thread::sleep(Duration::from_millis(120));
        assert_eq!(verif_runs.load(Ordering::Acquire), v_before);
        assert_eq!(ci_runs.load(Ordering::Acquire), c_before);
        assert_eq!(relief_runs.load(Ordering::Acquire), r_before);
        assert_eq!(awake_runs.load(Ordering::Acquire), a_before);

        // Targeted ReliefStatusChanged event wakes ONLY relief-surfaces.
        scheduler.notify_event(WakeEvent::ReliefStatusChanged);
        assert!(wait_until(Duration::from_secs(1), || {
            relief_runs.load(Ordering::Acquire) == r_before + 1
        }));
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(verif_runs.load(Ordering::Acquire), v_before);
        assert_eq!(ci_runs.load(Ordering::Acquire), c_before);
        assert_eq!(awake_runs.load(Ordering::Acquire), a_before);

        // Resume from hibernation: all four tasks wake and resume.
        scheduler.set_hibernated(false);
        assert!(wait_until(Duration::from_secs(2), || {
            verif_runs.load(Ordering::Acquire) > v_before
                && ci_runs.load(Ordering::Acquire) > c_before
                && relief_runs.load(Ordering::Acquire) > r_before + 1
                && awake_runs.load(Ordering::Acquire) > a_before
        }));

        scheduler.shutdown();
    }

    #[test]
    fn slow_and_panicking_tasks_do_not_delay_or_terminate_siblings() {
        let scheduler = DesktopScheduler::new();
        let slow_release = Arc::new(AtomicBool::new(false));
        let slow_started = Arc::new(AtomicBool::new(false));
        let sibling_runs = Arc::new(AtomicUsize::new(0));
        let panic_attempts = Arc::new(AtomicUsize::new(0));

        let release_clone = Arc::clone(&slow_release);
        let started_clone = Arc::clone(&slow_started);
        assert!(scheduler.register(
            TaskSpec {
                id: "slow-task",
                active_interval: Some(Duration::from_millis(50)),
                hibernation_policy: HibernationPolicy::Park,
                wake_events: vec![],
                wake_on_resume: false,
                run_immediately: true,
            },
            move || {
                started_clone.store(true, Ordering::Release);
                while !release_clone.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(10));
                }
            },
        ));

        let panic_clone = Arc::clone(&panic_attempts);
        assert!(scheduler.register(
            TaskSpec {
                id: "panicking-task",
                active_interval: Some(Duration::from_millis(40)),
                hibernation_policy: HibernationPolicy::Park,
                wake_events: vec![],
                wake_on_resume: false,
                run_immediately: true,
            },
            move || {
                panic_clone.fetch_add(1, Ordering::AcqRel);
                panic!("simulated task panic");
            },
        ));

        let sibling_clone = Arc::clone(&sibling_runs);
        assert!(scheduler.register(
            TaskSpec {
                id: "healthy-sibling",
                active_interval: Some(Duration::from_millis(25)),
                hibernation_policy: HibernationPolicy::Park,
                wake_events: vec![],
                wake_on_resume: false,
                run_immediately: true,
            },
            move || {
                sibling_clone.fetch_add(1, Ordering::AcqRel);
            },
        ));

        assert!(wait_until(Duration::from_secs(2), || {
            slow_started.load(Ordering::Acquire)
                && panic_attempts.load(Ordering::Acquire) >= 1
                && sibling_runs.load(Ordering::Acquire) >= 4
        }));

        let snaps = scheduler.task_snapshots();
        let panic_snap = snaps.iter().find(|s| s.id == "panicking-task").unwrap();
        assert!(panic_snap.panic_count >= 1);
        let sibling_snap = snaps.iter().find(|s| s.id == "healthy-sibling").unwrap();
        assert!(sibling_snap.run_count >= 4);
        assert_eq!(sibling_snap.panic_count, 0);

        slow_release.store(true, Ordering::Release);
        scheduler.shutdown();
    }
}
