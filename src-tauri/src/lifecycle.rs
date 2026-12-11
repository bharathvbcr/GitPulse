//! Shared lifecycle coordinator and work-file watcher for background workers.
//!
//! Background subsystems (`exec_probe`, `awake` idle monitor,
//! `workbench::verification_driver`, `workbench::ci_watch`, and
//! `workbench::external_changes`) previously woke on independent fixed-interval
//! timers even while Waylode was hibernated with no active work.
//!
//! [`LifecycleCoordinator`] generalizes the generation-guarded condition-variable
//! pattern from `workbench::external_changes::Beacon` into a single coordinator
//! publishing:
//! - `hibernated`: main WebView is destroyed/hibernated (App Nap eligible)
//! - `window_on_screen`: main window visibility as reported by window events
//! - `active_work`: agents, managed runs, or build leases are currently active
//! - `shutting_down`: process or workbench host is shutting down
//! - monotonic generation counters (`generation`, `verification_gen`,
//!   `ci_watch_gen`, `workbench_gen`, `work_gen`) so workers can read a counter
//!   before inspecting state and park indefinitely without losing a wakeup.

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};
use std::ffi::OsStr;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// Immutable point-in-time snapshot of [`LifecycleCoordinator`] state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LifecycleSnapshot {
    pub hibernated: bool,
    pub window_on_screen: bool,
    pub active_work: bool,
    pub shutting_down: bool,
    /// Monotonic counter incremented on every state transition or domain wake.
    pub generation: u64,
    /// Monotonic counter incremented on verification-relevant workbench writes.
    pub verification_gen: u64,
    /// Monotonic counter incremented on CI attempt-branch / run mutations.
    pub ci_watch_gen: u64,
    /// Monotonic counter incremented on any workbench profile write.
    pub workbench_gen: u64,
    /// Monotonic counter incremented when agent/run work state may have changed.
    pub work_gen: u64,
}

#[derive(Debug, Clone, Copy)]
struct InnerState {
    hibernated: bool,
    window_on_screen: bool,
    active_work: bool,
    shutting_down: bool,
    generation: u64,
    verification_gen: u64,
    ci_watch_gen: u64,
    workbench_gen: u64,
    work_gen: u64,
}

impl InnerState {
    const fn new(window_on_screen: bool) -> Self {
        Self {
            hibernated: false,
            window_on_screen,
            active_work: false,
            shutting_down: false,
            generation: 0,
            verification_gen: 0,
            ci_watch_gen: 0,
            workbench_gen: 0,
            work_gen: 0,
        }
    }

    const fn snapshot(self) -> LifecycleSnapshot {
        LifecycleSnapshot {
            hibernated: self.hibernated,
            window_on_screen: self.window_on_screen,
            active_work: self.active_work,
            shutting_down: self.shutting_down,
            generation: self.generation,
            verification_gen: self.verification_gen,
            ci_watch_gen: self.ci_watch_gen,
            workbench_gen: self.workbench_gen,
            work_gen: self.work_gen,
        }
    }
}

type WakeCallback = Arc<dyn Fn() + Send + Sync>;

struct Listeners {
    next_id: u64,
    entries: Vec<(u64, WakeCallback)>,
}

impl Listeners {
    const fn new() -> Self {
        Self {
            next_id: 1,
            entries: Vec::new(),
        }
    }
}

/// Guard that unregisters a wake listener when dropped.
pub struct WakeListenerGuard {
    coordinator: Option<CoordinatorRef>,
    id: u64,
}

enum CoordinatorRef {
    Static(&'static LifecycleCoordinator),
    Owned(Arc<LifecycleCoordinator>),
}

impl CoordinatorRef {
    fn as_ref(&self) -> &LifecycleCoordinator {
        match self {
            Self::Static(c) => c,
            Self::Owned(c) => c,
        }
    }
}

impl Drop for WakeListenerGuard {
    fn drop(&mut self) {
        if let Some(coord) = self.coordinator.take() {
            coord.as_ref().unregister_listener(self.id);
        }
    }
}

/// Shared lifecycle state and condition variable for background workers.
pub struct LifecycleCoordinator {
    state: Mutex<InnerState>,
    changed: Condvar,
    listeners: Mutex<Listeners>,
}

impl LifecycleCoordinator {
    /// Creates a coordinator with `window_on_screen` as its initial visibility.
    pub const fn new(window_on_screen: bool) -> Self {
        Self {
            state: Mutex::new(InnerState::new(window_on_screen)),
            changed: Condvar::new(),
            listeners: Mutex::new(Listeners::new()),
        }
    }

    #[cfg(test)]
    pub(crate) fn set_generation_for_test(&self, value: u64) {
        self.lock_state().generation = value;
    }

    #[cfg(test)]
    pub(crate) fn is_poisoned_for_test(&self) -> bool {
        self.state.is_poisoned()
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, InnerState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn notify_listeners(&self) {
        let callbacks: Vec<WakeCallback> = {
            let guard = self
                .listeners
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.entries.iter().map(|(_, cb)| Arc::clone(cb)).collect()
        };
        for cb in callbacks {
            cb();
        }
    }

    fn unregister_listener(&self, id: u64) {
        let mut guard = self
            .listeners
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.entries.retain(|(entry_id, _)| *entry_id != id);
    }

    /// Registers a callback invoked (outside internal locks) whenever state
    /// transitions or wake signals fire. Unregistered when the returned guard
    /// is dropped.
    pub fn register_wake_listener_static(
        &'static self,
        callback: WakeCallback,
    ) -> WakeListenerGuard {
        let mut guard = self
            .listeners
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let id = guard.next_id;
        guard.next_id = guard.next_id.wrapping_add(1).max(1);
        guard.entries.push((id, callback));
        WakeListenerGuard {
            coordinator: Some(CoordinatorRef::Static(self)),
            id,
        }
    }

    /// Registers a wake listener on an `Arc<LifecycleCoordinator>`.
    pub fn register_wake_listener_arc(
        self: &Arc<Self>,
        callback: WakeCallback,
    ) -> WakeListenerGuard {
        let mut guard = self
            .listeners
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let id = guard.next_id;
        guard.next_id = guard.next_id.wrapping_add(1).max(1);
        guard.entries.push((id, callback));
        WakeListenerGuard {
            coordinator: Some(CoordinatorRef::Owned(Arc::clone(self))),
            id,
        }
    }

    /// Returns an atomic snapshot of all lifecycle flags and generation counters.
    pub fn snapshot(&self) -> LifecycleSnapshot {
        self.lock_state().snapshot()
    }

    /// Current global generation counter.
    pub fn generation(&self) -> u64 {
        self.lock_state().generation
    }

    /// Whether the main window is currently considered on screen.
    pub fn window_on_screen(&self) -> bool {
        self.lock_state().window_on_screen
    }

    /// Whether the app is currently hibernated.
    pub fn is_hibernated(&self) -> bool {
        self.lock_state().hibernated
    }

    /// Whether active agent/run work is currently reported.
    pub fn active_work(&self) -> bool {
        self.lock_state().active_work
    }

    /// Whether shutdown has been signaled.
    pub fn is_shutting_down(&self) -> bool {
        self.lock_state().shutting_down
    }

    /// Updates hibernation state and wakes subscribers when it changes.
    pub fn set_hibernated(&self, hibernated: bool) {
        let changed = {
            let mut state = self.lock_state();
            if state.hibernated == hibernated {
                false
            } else {
                state.hibernated = hibernated;
                state.generation = state.generation.wrapping_add(1);
                self.changed.notify_all();
                true
            }
        };
        if changed {
            self.notify_listeners();
        }
    }

    /// Records a window visibility event. Always bumps `generation` even when
    /// `on_screen` repeats the current value so an in-flight `correct_window_on_screen`
    /// call that read stale state before this event cannot overwrite it.
    pub fn set_window_on_screen(&self, on_screen: bool) {
        {
            let mut state = self.lock_state();
            state.window_on_screen = on_screen;
            state.generation = state.generation.wrapping_add(1);
            self.changed.notify_all();
        }
        self.notify_listeners();
    }

    /// Replaces `window_on_screen` with a direct window-system query answer,
    /// unless an event arrived after `seen`.
    pub fn correct_window_on_screen(&self, seen: u64, real: bool) {
        let mut state = self.lock_state();
        if state.generation == seen {
            state.window_on_screen = real;
        }
    }

    /// Updates whether active agent/run work is present. When the value
    /// changes, bumps `generation` and `work_gen` and wakes subscribers.
    pub fn set_active_work(&self, active_work: bool) {
        let changed = {
            let mut state = self.lock_state();
            if state.active_work == active_work {
                false
            } else {
                state.active_work = active_work;
                state.work_gen = state.work_gen.wrapping_add(1);
                state.generation = state.generation.wrapping_add(1);
                self.changed.notify_all();
                true
            }
        };
        if changed {
            self.notify_listeners();
        }
    }

    /// Signals that work state on disk (e.g. `session-ledger.jsonl` or run
    /// rows) changed, waking subscribers even if the cached `active_work` bool
    /// has not yet been recomputed.
    pub fn notify_work_changed(&self) {
        {
            let mut state = self.lock_state();
            state.work_gen = state.work_gen.wrapping_add(1);
            state.generation = state.generation.wrapping_add(1);
            self.changed.notify_all();
        }
        self.notify_listeners();
    }

    /// Signals a workbench profile write, waking `external_changes`,
    /// `verification_driver`, `ci_watch`, and `awake`.
    pub fn wake_workbench(&self) {
        {
            let mut state = self.lock_state();
            state.workbench_gen = state.workbench_gen.wrapping_add(1);
            state.verification_gen = state.verification_gen.wrapping_add(1);
            state.ci_watch_gen = state.ci_watch_gen.wrapping_add(1);
            state.work_gen = state.work_gen.wrapping_add(1);
            state.generation = state.generation.wrapping_add(1);
            self.changed.notify_all();
        }
        self.notify_listeners();
    }

    /// Signals a verification-relevant transition (e.g. task moved to `review`
    /// or manual verification started).
    pub fn wake_verification(&self) {
        {
            let mut state = self.lock_state();
            state.verification_gen = state.verification_gen.wrapping_add(1);
            state.generation = state.generation.wrapping_add(1);
            self.changed.notify_all();
        }
        self.notify_listeners();
    }

    /// Signals a CI-watch-relevant transition (e.g. attempt branch or run
    /// registration).
    pub fn wake_ci_watch(&self) {
        {
            let mut state = self.lock_state();
            state.ci_watch_gen = state.ci_watch_gen.wrapping_add(1);
            state.work_gen = state.work_gen.wrapping_add(1);
            state.generation = state.generation.wrapping_add(1);
            self.changed.notify_all();
        }
        self.notify_listeners();
    }

    /// Marks the coordinator as shutting down and wakes all parked workers.
    pub fn set_shutting_down(&self) {
        {
            let mut state = self.lock_state();
            state.shutting_down = true;
            state.generation = state.generation.wrapping_add(1);
            self.changed.notify_all();
        }
        self.notify_listeners();
    }

    /// Wakes all waiters without changing any state flag.
    pub fn wake_all(&self) {
        {
            let mut state = self.lock_state();
            state.generation = state.generation.wrapping_add(1);
            self.changed.notify_all();
        }
        self.notify_listeners();
    }

    /// Blocks until `generation != seen` or `timeout` elapses. Returns `true`
    /// if the generation moved before the deadline.
    pub fn wait_timeout(&self, seen: u64, timeout: Duration) -> bool {
        let deadline = Instant::now().checked_add(timeout);
        let mut state = self.lock_state();
        loop {
            if state.generation != seen {
                return true;
            }
            let left = deadline.map_or(timeout, |at| at.saturating_duration_since(Instant::now()));
            if left.is_zero() {
                return false;
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Parks the calling thread indefinitely until `generation != seen`.
    /// Zero timer wakeups occur while parked.
    pub fn wait_indefinitely(&self, seen: u64) {
        let mut state = self.lock_state();
        while state.generation == seen {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    pub(crate) fn set_on_screen(&self, on_screen: bool) {
        self.set_window_on_screen(on_screen);
    }

    pub(crate) fn on_screen(&self) -> bool {
        self.window_on_screen()
    }

    pub(crate) fn correct(&self, seen: u64, real: bool) {
        self.correct_window_on_screen(seen, real);
    }

    pub(crate) fn wake(&self) {
        self.wake_all();
    }

    pub(crate) fn wait(&self, seen: u64, timeout: Duration) -> bool {
        self.wait_timeout(seen, timeout)
    }
}

/// Process-wide lifecycle coordinator shared by desktop and background workers.
pub fn global() -> &'static LifecycleCoordinator {
    static GLOBAL: OnceLock<LifecycleCoordinator> = OnceLock::new();
    GLOBAL.get_or_init(|| LifecycleCoordinator::new(true))
}

/// Classifies a filesystem event in the Waylode config directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkFileSignal {
    None,
    Workbench,
    SessionLedger,
}

fn classify_work_file_event(event: &Event) -> WorkFileSignal {
    if matches!(event.kind, EventKind::Access(_)) {
        return WorkFileSignal::None;
    }
    let mut signal = WorkFileSignal::None;
    for path in &event.paths {
        let Some(name) = path.file_name().and_then(OsStr::to_str) else {
            continue;
        };
        if name == "workbench.sqlite" || name == "workbench.sqlite-wal" {
            return WorkFileSignal::Workbench;
        }
        if name == crate::terminal::session_ledger::SESSION_LEDGER_FILE {
            signal = WorkFileSignal::SessionLedger;
        }
    }
    signal
}

/// Non-recursive `notify` watcher on the config directory that translates writes
/// to `workbench.sqlite` / `workbench.sqlite-wal` and `session-ledger.jsonl`
/// into immediate [`LifecycleCoordinator`] wake signals.
pub struct WorkFileWatcher {
    _watcher: RecommendedWatcher,
}

impl WorkFileWatcher {
    /// Starts watching `config_dir` (non-recursively) and forwarding relevant
    /// file events into `coordinator`.
    pub fn start_static(
        config_dir: &Path,
        coordinator: &'static LifecycleCoordinator,
    ) -> Result<Self, notify::Error> {
        let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
            if let Ok(event) = res {
                match classify_work_file_event(&event) {
                    WorkFileSignal::Workbench => coordinator.wake_workbench(),
                    WorkFileSignal::SessionLedger => coordinator.notify_work_changed(),
                    WorkFileSignal::None => {}
                }
            }
        })?;
        watcher.watch(config_dir, RecursiveMode::NonRecursive)?;
        Ok(Self { _watcher: watcher })
    }

    /// Starts watching `config_dir` and forwarding events into an `Arc`
    /// coordinator (used by isolated tests).
    pub fn start_arc(
        config_dir: &Path,
        coordinator: Arc<LifecycleCoordinator>,
    ) -> Result<Self, notify::Error> {
        let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
            if let Ok(event) = res {
                match classify_work_file_event(&event) {
                    WorkFileSignal::Workbench => coordinator.wake_workbench(),
                    WorkFileSignal::SessionLedger => coordinator.notify_work_changed(),
                    WorkFileSignal::None => {}
                }
            }
        })?;
        watcher.watch(config_dir, RecursiveMode::NonRecursive)?;
        Ok(Self { _watcher: watcher })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    impl LifecycleCoordinator {
        pub(crate) fn poison_for_test(self: &Arc<Self>) {
            let poisoner = Arc::clone(self);
            let _ = std::thread::spawn(move || {
                let _held = poisoner.state.lock().unwrap();
                panic!("poison the coordinator");
            })
            .join();
        }
    }

    #[test]
    fn monotonic_generations_and_state_transitions() {
        let coord = LifecycleCoordinator::new(true);
        let s0 = coord.snapshot();
        assert!(!s0.hibernated);
        assert!(s0.window_on_screen);
        assert!(!s0.active_work);
        assert!(!s0.shutting_down);
        assert_eq!(s0.generation, 0);

        coord.set_hibernated(true);
        let s1 = coord.snapshot();
        assert!(s1.hibernated);
        assert!(s1.generation > s0.generation);

        // Idempotent hibernation write does not bump generation.
        coord.set_hibernated(true);
        assert_eq!(coord.generation(), s1.generation);

        // Visibility events always bump generation so in-flight corrections lose.
        coord.set_window_on_screen(true);
        let s2 = coord.snapshot();
        assert!(s2.generation > s1.generation);
        coord.correct_window_on_screen(s1.generation, false);
        assert!(coord.window_on_screen());
        coord.correct_window_on_screen(s2.generation, false);
        assert!(!coord.window_on_screen());

        coord.set_active_work(true);
        let s3 = coord.snapshot();
        assert!(s3.active_work);
        assert!(s3.work_gen > s2.work_gen);
        assert!(s3.generation > s2.generation);

        coord.wake_verification();
        let s4 = coord.snapshot();
        assert!(s4.verification_gen > s3.verification_gen);

        coord.wake_ci_watch();
        let s5 = coord.snapshot();
        assert!(s5.ci_watch_gen > s4.ci_watch_gen);

        coord.set_shutting_down();
        let s6 = coord.snapshot();
        assert!(s6.shutting_down);
        assert!(s6.generation > s5.generation);
    }

    #[test]
    fn wait_indefinitely_parks_and_wakes_on_signal() {
        let coord = Arc::new(LifecycleCoordinator::new(false));
        coord.set_hibernated(true);
        let seen = coord.generation();

        let worker_coord = Arc::clone(&coord);
        let woke = Arc::new(AtomicUsize::new(0));
        let worker_woke = Arc::clone(&woke);
        let handle = std::thread::spawn(move || {
            worker_coord.wait_indefinitely(seen);
            worker_woke.fetch_add(1, Ordering::Release);
        });

        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(woke.load(Ordering::Acquire), 0);

        let start = Instant::now();
        coord.wake_verification();
        handle.join().expect("worker joined");
        assert_eq!(woke.load(Ordering::Acquire), 1);
        assert!(
            start.elapsed() < crate::test_support::coverage_relaxed(Duration::from_millis(500))
        );
    }

    #[test]
    fn wake_listener_fires_and_unregisters_on_drop() {
        let coord = Arc::new(LifecycleCoordinator::new(true));
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_cb = Arc::clone(&hits);
        let guard = coord.register_wake_listener_arc(Arc::new(move || {
            hits_cb.fetch_add(1, Ordering::Release);
        }));

        coord.notify_work_changed();
        assert_eq!(hits.load(Ordering::Acquire), 1);

        drop(guard);
        coord.notify_work_changed();
        assert_eq!(hits.load(Ordering::Acquire), 1);
    }

    #[test]
    fn work_file_watcher_wakes_on_wal_and_session_ledger_writes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let coord = Arc::new(LifecycleCoordinator::new(false));
        coord.set_hibernated(true);
        let _watcher = WorkFileWatcher::start_arc(dir.path(), Arc::clone(&coord))
            .expect("work file watcher started");

        let before_wb = coord.snapshot();
        std::fs::write(dir.path().join("workbench.sqlite-wal"), b"wal-frame").expect("write wal");
        assert!(
            coord.wait_timeout(before_wb.generation, Duration::from_secs(2)),
            "expected workbench.sqlite-wal write to wake coordinator"
        );
        let after_wb = coord.snapshot();
        assert!(after_wb.workbench_gen > before_wb.workbench_gen);
        assert!(after_wb.verification_gen > before_wb.verification_gen);
        assert!(after_wb.ci_watch_gen > before_wb.ci_watch_gen);

        let before_ledger = coord.snapshot();
        std::fs::write(
            dir.path()
                .join(crate::terminal::session_ledger::SESSION_LEDGER_FILE),
            b"{\"row_id\":\"r1\",\"end_state\":\"running\",\"launcher\":\"claude\"}\n",
        )
        .expect("write session ledger");
        assert!(
            coord.wait_timeout(before_ledger.generation, Duration::from_secs(2)),
            "expected session-ledger.jsonl write to wake coordinator"
        );
        let after_ledger = coord.snapshot();
        assert!(after_ledger.work_gen > before_ledger.work_gen);
    }
}
