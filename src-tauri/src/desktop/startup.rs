//! Phased startup orchestrator for desktop bootstrap tasks.
//!
//! Why this exists:
//! Tauri's `.setup()` hook runs synchronously on the main thread before the
//! main window is created. Mixing critical pre-window state wiring with
//! blocking disk scans, file syncs, or subprocess probes directly delays first
//! paint. This module enforces three explicit startup phases:
//!
//! 1. [`StartupPhase::PreWindowCritical`]: runs synchronously in registration
//!    order before main window creation.
//! 2. [`StartupPhase::PostWindowBackground`]: runs asynchronously on supervised
//!    background threads immediately after main window creation, with optional
//!    lightweight [`ReadinessBarrier`] gates for callers that depend on a task.
//! 3. [`StartupPhase::IdleMaintenance`]: runs asynchronously on supervised
//!    background threads after a brief idle defer for non-urgent maintenance.
//!
//! Every background task executes through [`crate::supervisor::spawn_once`] so
//! panics are recorded as degraded subsystems in Diagnostics rather than lost,
//! and every task emits structured timing logs under `target: "startup"`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// Default defer applied to [`StartupPhase::IdleMaintenance`] tasks so they do
/// not contend with initial window paint and immediate post-window work.
pub const DEFAULT_IDLE_DELAY: Duration = Duration::from_millis(250);

/// Explicit execution phase for a startup task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StartupPhase {
    /// Must complete synchronously before main window creation.
    PreWindowCritical,
    /// Runs asynchronously right after main window creation; callers can wait
    /// on its [`ReadinessBarrier`] if they need its result early.
    PostWindowBackground,
    /// Runs asynchronously after a brief idle defer for non-urgent maintenance.
    IdleMaintenance,
}

impl StartupPhase {
    /// Stable structured-log label for this phase.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PreWindowCritical => "pre_window_critical",
            Self::PostWindowBackground => "post_window_background",
            Self::IdleMaintenance => "idle_maintenance",
        }
    }
}

/// Recorded execution timing for a single startup task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskTiming {
    pub id: &'static str,
    pub phase: StartupPhase,
    pub duration: Duration,
    pub panicked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BarrierState {
    Pending,
    Completed { panicked: bool },
}

/// Lightweight synchronization barrier for a background startup task.
///
/// Once the task finishes (normally or via panic), subsequent calls to
/// [`Self::wait`] return immediately via a single `Acquire` atomic load with
/// no mutex contention.
#[derive(Clone, Debug)]
pub struct ReadinessBarrier {
    done: Arc<AtomicBool>,
    state: Arc<(Mutex<BarrierState>, Condvar)>,
}

impl ReadinessBarrier {
    /// Creates a barrier in the pending state.
    pub fn new_pending() -> Self {
        Self {
            done: Arc::new(AtomicBool::new(false)),
            state: Arc::new((Mutex::new(BarrierState::Pending), Condvar::new())),
        }
    }

    /// Creates a barrier that is already satisfied.
    pub fn new_ready() -> Self {
        Self {
            done: Arc::new(AtomicBool::new(true)),
            state: Arc::new((
                Mutex::new(BarrierState::Completed { panicked: false }),
                Condvar::new(),
            )),
        }
    }

    /// Signals normal completion and wakes all waiters.
    pub fn mark_ready(&self) {
        self.finish(false);
    }

    /// Signals abnormal completion (panic or launch failure) and wakes all
    /// waiters so nothing can deadlock on a failed background task.
    pub fn mark_failed(&self) {
        self.finish(true);
    }

    fn finish(&self, panicked: bool) {
        let (lock, cvar) = &*self.state;
        let mut guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if matches!(*guard, BarrierState::Pending) {
            *guard = BarrierState::Completed { panicked };
            self.done.store(true, Ordering::Release);
            cvar.notify_all();
        }
    }

    /// Returns `true` once the associated task has finished (or failed).
    pub fn is_ready(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    /// Returns `true` if the associated task finished via panic or spawn failure.
    pub fn panicked(&self) -> bool {
        if !self.is_ready() {
            return false;
        }
        let (lock, _) = &*self.state;
        matches!(
            *lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
            BarrierState::Completed { panicked: true }
        )
    }

    /// Blocks until the associated task finishes.
    pub fn wait(&self) {
        if self.done.load(Ordering::Acquire) {
            return;
        }
        let (lock, cvar) = &*self.state;
        let mut guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while matches!(*guard, BarrierState::Pending) {
            guard = cvar
                .wait(guard)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    /// Blocks until the associated task finishes or `timeout` elapses.
    /// Returns `true` if the barrier is ready when this call returns.
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        if self.done.load(Ordering::Acquire) {
            return true;
        }
        let deadline = Instant::now() + timeout;
        let (lock, cvar) = &*self.state;
        let mut guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while matches!(*guard, BarrierState::Pending) {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let (next, result) = cvar
                .wait_timeout(guard, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard = next;
            if result.timed_out() && matches!(*guard, BarrierState::Pending) {
                return false;
            }
        }
        true
    }
}

/// RAII guard that ensures a background task's [`ReadinessBarrier`] is always
/// signaled and its timing recorded even when the task body unwinds.
struct TaskCompletionGuard {
    id: &'static str,
    phase: StartupPhase,
    started: Instant,
    barrier: ReadinessBarrier,
    timings: Arc<Mutex<Vec<TaskTiming>>>,
    completed: bool,
}

impl TaskCompletionGuard {
    fn new(
        id: &'static str,
        phase: StartupPhase,
        barrier: ReadinessBarrier,
        timings: Arc<Mutex<Vec<TaskTiming>>>,
    ) -> Self {
        Self {
            id,
            phase,
            started: Instant::now(),
            barrier,
            timings,
            completed: false,
        }
    }

    fn complete(mut self) {
        let duration = self.started.elapsed();
        self.completed = true;
        record_timing(&self.timings, self.id, self.phase, duration, false);
        log::info!(
            target: "startup",
            "startup task completed phase={} task={} duration_ms={:.2}",
            self.phase.as_str(),
            self.id,
            duration.as_secs_f64() * 1000.0
        );
        self.barrier.mark_ready();
    }
}

impl Drop for TaskCompletionGuard {
    fn drop(&mut self) {
        if !self.completed {
            let duration = self.started.elapsed();
            record_timing(&self.timings, self.id, self.phase, duration, true);
            log::warn!(
                target: "startup",
                "startup task failed phase={} task={} duration_ms={:.2}",
                self.phase.as_str(),
                self.id,
                duration.as_secs_f64() * 1000.0
            );
            self.barrier.mark_failed();
        }
    }
}

fn record_timing(
    timings: &Arc<Mutex<Vec<TaskTiming>>>,
    id: &'static str,
    phase: StartupPhase,
    duration: Duration,
    panicked: bool,
) {
    let mut guard = timings
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.push(TaskTiming {
        id,
        phase,
        duration,
        panicked,
    });
}

/// Shared handle to all background startup readiness barriers and recorded
/// startup task timings.
#[derive(Clone, Default)]
pub struct StartupReadiness {
    barriers: Arc<HashMap<&'static str, ReadinessBarrier>>,
    timings: Arc<Mutex<Vec<TaskTiming>>>,
    pre_window_total: Arc<Mutex<Option<Duration>>>,
}

impl StartupReadiness {
    /// Returns the readiness barrier for a registered background task, if any.
    pub fn barrier(&self, id: &str) -> Option<ReadinessBarrier> {
        self.barriers.get(id).cloned()
    }

    /// Blocks until the named background task completes. Returns immediately
    /// if `id` was not registered (e.g. skipped in safe mode).
    pub fn wait_for(&self, id: &str) {
        if let Some(barrier) = self.barriers.get(id) {
            barrier.wait();
        }
    }

    /// Blocks up to `timeout` for the named background task to complete.
    /// Returns `true` if the task is ready or was not registered.
    pub fn wait_for_timeout(&self, id: &str, timeout: Duration) -> bool {
        match self.barriers.get(id) {
            Some(barrier) => barrier.wait_timeout(timeout),
            None => true,
        }
    }

    /// Snapshot of all startup task timings recorded so far.
    pub fn timings(&self) -> Vec<TaskTiming> {
        self.timings
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Total duration of the [`StartupPhase::PreWindowCritical`] phase, once
    /// [`StartupOrchestrator::run_pre_window`] has completed.
    pub fn pre_window_duration(&self) -> Option<Duration> {
        *self
            .pre_window_total
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

type PreWindowTaskFn<'a> = Box<dyn FnOnce() -> Result<(), Box<dyn std::error::Error>> + 'a>;
type BackgroundTaskFn = Box<dyn FnOnce() + Send + 'static>;

struct PreWindowTask<'a> {
    id: &'static str,
    body: PreWindowTaskFn<'a>,
}

struct BackgroundTask {
    id: &'static str,
    subsystem: &'static str,
    phase: StartupPhase,
    barrier: ReadinessBarrier,
    body: BackgroundTaskFn,
}

/// Coordinates phased desktop startup tasks across [`StartupPhase::PreWindowCritical`],
/// [`StartupPhase::PostWindowBackground`], and [`StartupPhase::IdleMaintenance`].
pub struct StartupOrchestrator<'a> {
    pre_window: Vec<PreWindowTask<'a>>,
    post_window: Vec<BackgroundTask>,
    idle_maintenance: Vec<BackgroundTask>,
    barriers: HashMap<&'static str, ReadinessBarrier>,
    timings: Arc<Mutex<Vec<TaskTiming>>>,
    pre_window_total: Arc<Mutex<Option<Duration>>>,
    idle_delay: Duration,
    launched: bool,
}

impl Default for StartupOrchestrator<'_> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'a> StartupOrchestrator<'a> {
    /// Creates an orchestrator with [`DEFAULT_IDLE_DELAY`].
    pub fn new() -> Self {
        Self::with_idle_delay(DEFAULT_IDLE_DELAY)
    }

    /// Creates an orchestrator with an explicit defer duration for
    /// [`StartupPhase::IdleMaintenance`] tasks.
    pub fn with_idle_delay(idle_delay: Duration) -> Self {
        Self {
            pre_window: Vec::new(),
            post_window: Vec::new(),
            idle_maintenance: Vec::new(),
            barriers: HashMap::new(),
            timings: Arc::new(Mutex::new(Vec::new())),
            pre_window_total: Arc::new(Mutex::new(None)),
            idle_delay,
            launched: false,
        }
    }

    /// Registers an infallible task in [`StartupPhase::PreWindowCritical`].
    pub fn add_pre_window(&mut self, id: &'static str, body: impl FnOnce() + 'a) {
        self.add_pre_window_fallible(id, move || {
            body();
            Ok(())
        });
    }

    /// Registers a fallible task in [`StartupPhase::PreWindowCritical`].
    /// Returning `Err` aborts [`Self::run_pre_window`] immediately.
    pub fn add_pre_window_fallible(
        &mut self,
        id: &'static str,
        body: impl FnOnce() -> Result<(), Box<dyn std::error::Error>> + 'a,
    ) {
        self.pre_window.push(PreWindowTask {
            id,
            body: Box::new(body),
        });
    }

    /// Registers a task in [`StartupPhase::PostWindowBackground`] and returns
    /// its [`ReadinessBarrier`].
    pub fn add_post_window(
        &mut self,
        id: &'static str,
        subsystem: &'static str,
        body: impl FnOnce() + Send + 'static,
    ) -> ReadinessBarrier {
        let barrier = ReadinessBarrier::new_pending();
        self.barriers.insert(id, barrier.clone());
        self.post_window.push(BackgroundTask {
            id,
            subsystem,
            phase: StartupPhase::PostWindowBackground,
            barrier: barrier.clone(),
            body: Box::new(body),
        });
        barrier
    }

    /// Registers a task in [`StartupPhase::IdleMaintenance`] and returns its
    /// [`ReadinessBarrier`].
    pub fn add_idle_maintenance(
        &mut self,
        id: &'static str,
        subsystem: &'static str,
        body: impl FnOnce() + Send + 'static,
    ) -> ReadinessBarrier {
        let barrier = ReadinessBarrier::new_pending();
        self.barriers.insert(id, barrier.clone());
        self.idle_maintenance.push(BackgroundTask {
            id,
            subsystem,
            phase: StartupPhase::IdleMaintenance,
            barrier: barrier.clone(),
            body: Box::new(body),
        });
        barrier
    }

    /// Executes all [`StartupPhase::PreWindowCritical`] tasks synchronously in
    /// registration order, emitting structured per-task and phase total logs.
    pub fn run_pre_window(&mut self) -> Result<Duration, Box<dyn std::error::Error>> {
        let tasks = std::mem::take(&mut self.pre_window);
        let task_count = tasks.len();
        let phase_started = Instant::now();

        for task in tasks {
            let started = Instant::now();
            let result = (task.body)();
            let duration = started.elapsed();
            record_timing(
                &self.timings,
                task.id,
                StartupPhase::PreWindowCritical,
                duration,
                false,
            );
            log::info!(
                target: "startup",
                "startup task completed phase={} task={} duration_ms={:.2}",
                StartupPhase::PreWindowCritical.as_str(),
                task.id,
                duration.as_secs_f64() * 1000.0
            );
            result?;
        }

        let total = phase_started.elapsed();
        *self
            .pre_window_total
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(total);
        log::info!(
            target: "startup",
            "startup phase completed phase={} tasks={} duration_ms={:.2}",
            StartupPhase::PreWindowCritical.as_str(),
            task_count,
            total.as_secs_f64() * 1000.0
        );
        Ok(total)
    }

    /// Spawns all [`StartupPhase::PostWindowBackground`] and
    /// [`StartupPhase::IdleMaintenance`] tasks through [`crate::supervisor::spawn_once`].
    pub fn launch_background_phases(mut self) -> StartupReadiness {
        self.launched = true;
        let readiness = StartupReadiness {
            barriers: Arc::new(std::mem::take(&mut self.barriers)),
            timings: Arc::clone(&self.timings),
            pre_window_total: Arc::clone(&self.pre_window_total),
        };

        let post_tasks = std::mem::take(&mut self.post_window);
        let idle_tasks = std::mem::take(&mut self.idle_maintenance);
        let post_count = post_tasks.len();
        let idle_count = idle_tasks.len();

        for task in post_tasks {
            self.spawn_background_task(task, Duration::ZERO);
        }
        log::info!(
            target: "startup",
            "startup phase scheduled phase={} tasks={}",
            StartupPhase::PostWindowBackground.as_str(),
            post_count
        );

        let idle_delay = self.idle_delay;
        for task in idle_tasks {
            self.spawn_background_task(task, idle_delay);
        }
        log::info!(
            target: "startup",
            "startup phase scheduled phase={} tasks={} defer_ms={}",
            StartupPhase::IdleMaintenance.as_str(),
            idle_count,
            idle_delay.as_millis()
        );

        readiness
    }

    fn spawn_background_task(&self, task: BackgroundTask, defer: Duration) {
        let timings = Arc::clone(&self.timings);
        let id = task.id;
        let subsystem = task.subsystem;
        let phase = task.phase;
        let barrier = task.barrier;
        let body = task.body;
        let fallback_barrier = barrier.clone();

        let spawned = crate::supervisor::spawn_once(id, subsystem, move || {
            if !defer.is_zero() {
                std::thread::sleep(defer);
            }
            let guard = TaskCompletionGuard::new(id, phase, barrier, timings);
            body();
            guard.complete();
        });

        if let Err(error) = spawned {
            log::warn!(
                target: "startup",
                "startup task did not start phase={} task={}: {error}",
                phase.as_str(),
                id
            );
            fallback_barrier.mark_failed();
        }
    }
}

impl Drop for StartupOrchestrator<'_> {
    fn drop(&mut self) {
        // If `run_pre_window` aborted early and `launch_background_phases` was
        // never called, unblock any barriers handed out before launch.
        if !self.launched {
            for barrier in self.barriers.values() {
                barrier.mark_failed();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn phases_execute_in_order_and_record_timings() {
        let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let mut orchestrator = StartupOrchestrator::with_idle_delay(Duration::from_millis(25));

        let pre_log_1 = Arc::clone(&log);
        orchestrator.add_pre_window("pre-1", move || {
            pre_log_1.lock().unwrap().push("pre-1");
        });
        let pre_log_2 = Arc::clone(&log);
        orchestrator.add_pre_window("pre-2", move || {
            pre_log_2.lock().unwrap().push("pre-2");
        });

        let post_log = Arc::clone(&log);
        let post_barrier = orchestrator.add_post_window("post-1", "startup test post", move || {
            post_log.lock().unwrap().push("post-1");
        });

        let idle_log = Arc::clone(&log);
        let idle_barrier =
            orchestrator.add_idle_maintenance("idle-1", "startup test idle", move || {
                idle_log.lock().unwrap().push("idle-1");
            });

        // Pre-window tasks run synchronously before window creation.
        let pre_duration = orchestrator.run_pre_window().expect("pre-window succeeds");
        assert_eq!(*log.lock().unwrap(), vec!["pre-1", "pre-2"]);
        assert!(!post_barrier.is_ready());
        assert!(!idle_barrier.is_ready());

        // Simulate window creation boundary.
        log.lock().unwrap().push("window-built");

        // Launch background phases after window creation.
        let readiness = orchestrator.launch_background_phases();
        assert!(readiness.wait_for_timeout("post-1", Duration::from_secs(5)));
        assert!(readiness.wait_for_timeout("idle-1", Duration::from_secs(5)));
        assert!(post_barrier.is_ready() && !post_barrier.panicked());
        assert!(idle_barrier.is_ready() && !idle_barrier.panicked());

        let events = log.lock().unwrap().clone();
        assert_eq!(&events[..3], &["pre-1", "pre-2", "window-built"]);
        assert!(events.contains(&"post-1"));
        assert!(events.contains(&"idle-1"));

        // Verify pre-window total and per-task timings are recorded.
        assert_eq!(readiness.pre_window_duration(), Some(pre_duration));
        let timings = readiness.timings();
        for expected in [
            ("pre-1", StartupPhase::PreWindowCritical),
            ("pre-2", StartupPhase::PreWindowCritical),
            ("post-1", StartupPhase::PostWindowBackground),
            ("idle-1", StartupPhase::IdleMaintenance),
        ] {
            assert!(
                timings
                    .iter()
                    .any(|t| t.id == expected.0 && t.phase == expected.1 && !t.panicked),
                "missing timing for {expected:?} in {timings:?}"
            );
        }
    }

    #[test]
    fn readiness_barrier_blocks_caller_until_background_task_completes() {
        let mut orchestrator = StartupOrchestrator::with_idle_delay(Duration::ZERO);
        let started = Arc::new((Mutex::new(false), Condvar::new()));
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let counter = Arc::new(AtomicUsize::new(0));

        let started_bg = Arc::clone(&started);
        let release_bg = Arc::clone(&release);
        let counter_bg = Arc::clone(&counter);
        let barrier = orchestrator.add_post_window("gated-task", "startup test gated", move || {
            {
                let mut flag = started_bg.0.lock().unwrap();
                *flag = true;
                started_bg.1.notify_all();
            }
            let mut go = release_bg.0.lock().unwrap();
            while !*go {
                go = release_bg.1.wait(go).unwrap();
            }
            counter_bg.store(42, Ordering::SeqCst);
        });

        let readiness = orchestrator.launch_background_phases();

        // Wait until the background thread has entered the task.
        {
            let mut flag = started.0.lock().unwrap();
            while !*flag {
                flag = started.1.wait(flag).unwrap();
            }
        }
        assert!(!barrier.is_ready());
        assert!(!barrier.wait_timeout(Duration::from_millis(15)));

        // Release the task from another thread while we block on `wait()`.
        let release_thread = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            let mut go = release.0.lock().unwrap();
            *go = true;
            release.1.notify_all();
        });

        readiness.wait_for("gated-task");
        release_thread.join().unwrap();
        assert_eq!(counter.load(Ordering::SeqCst), 42);
        assert!(barrier.is_ready());
        // Unknown task IDs do not block.
        assert!(readiness.wait_for_timeout("unregistered-task", Duration::from_millis(1)));
    }

    #[test]
    fn panicking_background_task_reports_to_supervisor_and_unblocks_barrier() {
        const SUBSYSTEM: &str = "startup-orchestrator-panic-test";
        let mut orchestrator = StartupOrchestrator::with_idle_delay(Duration::ZERO);
        let barrier = orchestrator.add_post_window("panic-task", SUBSYSTEM, || {
            panic!("injected startup task panic");
        });

        let readiness = orchestrator.launch_background_phases();
        assert!(
            barrier.wait_timeout(Duration::from_secs(5)),
            "panicking task must unblock its readiness barrier"
        );
        assert!(barrier.panicked());

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut found = None;
        while Instant::now() < deadline {
            if let Some(entry) = crate::supervisor::degraded()
                .into_iter()
                .find(|d| d.subsystem == SUBSYSTEM)
            {
                found = Some(entry);
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let entry = found.expect("supervisor must record panicking startup task as degraded");
        assert!(entry.stopped);
        assert!(entry.reason.contains("injected startup task panic"));
        assert!(readiness
            .timings()
            .iter()
            .any(|t| t.id == "panic-task" && t.panicked));

        crate::supervisor::note_recovered(SUBSYSTEM);
    }

    #[test]
    fn pre_window_failure_aborts_and_unblocks_registered_barriers_on_drop() {
        let mut orchestrator = StartupOrchestrator::with_idle_delay(Duration::ZERO);
        let ran_after_err = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&ran_after_err);

        orchestrator.add_pre_window_fallible("failing-critical", || {
            Err(std::io::Error::other("simulated critical failure").into())
        });
        orchestrator.add_pre_window("never-runs", move || {
            flag.store(true, Ordering::SeqCst);
        });
        let barrier = orchestrator.add_post_window("never-launched", "never launched", || {});

        let err = orchestrator.run_pre_window().unwrap_err();
        assert!(err.to_string().contains("simulated critical failure"));
        assert!(!ran_after_err.load(Ordering::SeqCst));
        drop(orchestrator);

        assert!(barrier.is_ready());
        assert!(barrier.panicked());
    }

    #[test]
    fn safe_mode_and_background_lazy_window_flows_preserve_task_gating() {
        // Simulate safe-mode + --background lazy window creation:
        // - task-run-reconcile is omitted when safe_mode is true
        // - lazy window path skips eager main window build but still runs
        //   PreWindowCritical and schedules PostWindowBackground + IdleMaintenance.
        let safe_mode = true;
        let is_background = true;
        let tray_hint = Some((true, true));
        let skip_main_on_bg = is_background && matches!(tray_hint, Some((true, _)));

        let events = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let mut orchestrator = StartupOrchestrator::with_idle_delay(Duration::ZERO);

        let e1 = Arc::clone(&events);
        orchestrator.add_pre_window("critical-init", move || {
            e1.lock().unwrap().push("critical-init");
        });

        let e2 = Arc::clone(&events);
        orchestrator.add_post_window("awake-startup", "startup test awake", move || {
            e2.lock().unwrap().push("awake-startup");
        });

        if !safe_mode {
            let e3 = Arc::clone(&events);
            orchestrator.add_post_window(
                "task-run-reconcile",
                "startup test reconcile",
                move || {
                    e3.lock().unwrap().push("task-run-reconcile");
                },
            );
        }

        let e4 = Arc::clone(&events);
        orchestrator.add_idle_maintenance("agy-plugin-sync", "startup test agy", move || {
            e4.lock().unwrap().push("agy-plugin-sync");
        });

        orchestrator.run_pre_window().unwrap();
        if skip_main_on_bg {
            events.lock().unwrap().push("lazy-bg-tray-only");
        } else {
            events.lock().unwrap().push("build-main-window");
        }

        let readiness = orchestrator.launch_background_phases();
        assert!(readiness.wait_for_timeout("awake-startup", Duration::from_secs(5)));
        assert!(readiness.wait_for_timeout("agy-plugin-sync", Duration::from_secs(5)));
        // Skipped in safe mode: barrier is absent and waiting returns immediately.
        assert!(readiness.barrier("task-run-reconcile").is_none());
        assert!(readiness.wait_for_timeout("task-run-reconcile", Duration::from_millis(1)));

        let recorded = events.lock().unwrap().clone();
        assert_eq!(&recorded[..2], &["critical-init", "lazy-bg-tray-only"]);
        assert!(recorded.contains(&"awake-startup"));
        assert!(recorded.contains(&"agy-plugin-sync"));
        assert!(!recorded.contains(&"task-run-reconcile"));
    }
}
