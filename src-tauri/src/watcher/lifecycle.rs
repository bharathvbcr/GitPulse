//! Process-wide watcher lifecycle facade for exit, hibernation, and worktrees.
//!
//! Every `WatcherState` pool the app creates (the tab watch pool managed by
//! Tauri and the macOS `scan_watch` pool) registers here once. Exit teardown,
//! WebView hibernation, and worktree removal all go through this facade so
//! native directory handles and background watcher threads are retired under
//! one bounded deadline without duplicating pool references or stalling the
//! main UI thread.
//!
//! Headless binaries (`waylode-mcp`, `waylode-hook`, `wayloded`) and unit
//! tests that never register a `WatcherState` see an empty registry and pay
//! zero cost.

use super::{retire_sessions_within, take_matching_sessions, WatchSession, WatcherState};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

/// Shared upper bound for bulk watcher retirement across all registered pools.
/// Matches [`super::retire_sessions`]'s 3-second budget so a wedged OS backend
/// never hangs application exit or hibernation.
pub(crate) const WATCHER_RETIRE_DEADLINE: Duration = Duration::from_secs(3);

/// Summary of a watcher retirement or quiesce pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RetireReport {
    /// Number of watch sessions drained and signalled for retirement.
    pub(crate) retired: usize,
    /// Non-fatal lock or native-shutdown timeout diagnostics.
    pub(crate) errors: Vec<String>,
}

/// The process-wide registry of active `WatcherState` pools: at most the app's
/// tab watches and its macOS scan watches.
fn registry() -> &'static Mutex<Vec<WatcherState>> {
    static INSTALLED: OnceLock<Mutex<Vec<WatcherState>>> = OnceLock::new();
    INSTALLED.get_or_init(|| Mutex::new(Vec::new()))
}

/// Monotonic lifecycle epoch used to guard background hibernation retirement
/// against racing with a rapid wake. Every watch session records the epoch at
/// which it was created or re-asserted; hibernation only retires sessions with
/// `session.epoch <= max_epoch`.
static LIFECYCLE_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Registers `state` in the process-wide watcher lifecycle registry.
/// Registering the same `WatcherState` twice is a no-op.
pub(crate) fn register(state: &WatcherState) {
    let mut installed = registry().lock().unwrap_or_else(PoisonError::into_inner);
    if !installed
        .iter()
        .any(|known| Arc::ptr_eq(&known.sessions, &state.sessions))
    {
        installed.push(state.clone());
    }
}

/// Returns a snapshot of every registered `WatcherState` pool without holding
/// the registry mutex after returning.
pub(crate) fn installed_states() -> Vec<WatcherState> {
    registry()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Returns the current monotonic watcher lifecycle epoch.
pub(crate) fn current_epoch() -> u64 {
    LIFECYCLE_EPOCH.load(Ordering::SeqCst)
}

/// Advances the monotonic watcher lifecycle epoch and returns the new value.
pub(crate) fn advance_epoch() -> u64 {
    LIFECYCLE_EPOCH.fetch_add(1, Ordering::SeqCst) + 1
}

/// Begins a hibernation watcher-retirement cycle without blocking the main UI
/// thread: pauses `scan_watch` admission immediately and advances the lifecycle
/// epoch, returning the cutoff epoch to pass to [`retire_hibernated_watchers`].
///
/// Any session created or re-asserted after a subsequent [`advance_epoch`]
/// (from `begin_wake`) or [`resume_from_hibernation`] (from `main_ready`) will
/// have an epoch strictly greater than the returned cutoff and will not be
/// retired.
pub(crate) fn begin_hibernation() -> u64 {
    super::scan_watch::pause();
    advance_epoch()
}

/// Completes a wake from hibernation: advances the lifecycle epoch so any
/// in-flight hibernation trim skips post-wake sessions, and re-enables
/// `scan_watch` admission. Tab watches are re-registered by the rebuilt
/// WebView's `watchCoordinator` as the single source of truth.
pub(crate) fn resume_from_hibernation() {
    advance_epoch();
    super::scan_watch::resume();
}

/// Retires every watch session across all registered pools and stops the
/// `scan_watch` background loop, waiting up to [`WATCHER_RETIRE_DEADLINE`] for
/// native shutdown receipts.
#[allow(dead_code)]
pub(crate) fn retire_all_watchers() -> RetireReport {
    retire_all_watchers_within(WATCHER_RETIRE_DEADLINE)
}

/// Like [`retire_all_watchers`], bounded by an explicit `deadline`.
///
/// Used by [`crate::teardown::steps`] during both `RunEvent::Exit` and
/// `procguard` signal shutdown. Logs a warning on any timeout or error without
/// aborting the rest of teardown.
pub(crate) fn retire_all_watchers_within(deadline: Duration) -> RetireReport {
    super::scan_watch::stop();
    let states = installed_states();
    let report = retire_pools_within(&states, None, deadline);
    if !report.errors.is_empty() {
        log::warn!(
            target: "watcher",
            "watcher retirement on exit completed with warnings ({} session(s)): {}",
            report.retired,
            report.errors.join("; ")
        );
    }
    report
}

/// Retires pre-hibernation watch sessions (`session.epoch <= max_epoch`) across
/// all registered pools on a background worker thread, bounded by
/// [`WATCHER_RETIRE_DEADLINE`].
pub(crate) fn retire_hibernated_watchers(max_epoch: u64) -> RetireReport {
    let states = installed_states();
    let report = retire_pools_within(&states, Some(max_epoch), WATCHER_RETIRE_DEADLINE);
    if !report.errors.is_empty() {
        log::warn!(
            target: "watcher",
            "watcher retirement during hibernation completed with warnings ({} session(s)): {}",
            report.retired,
            report.errors.join("; ")
        );
    }
    report
}

/// Drains eligible sessions from every pool in `states` (releasing each pool's
/// sessions mutex immediately), signals every drained session first, and waits
/// up to one shared `deadline` for all native shutdown receipts.
pub(crate) fn retire_pools_within(
    states: &[WatcherState],
    max_epoch: Option<u64>,
    deadline: Duration,
) -> RetireReport {
    let mut drained: Vec<WatchSession> = Vec::new();
    let mut errors: Vec<String> = Vec::new();

    for state in states {
        let result = match max_epoch {
            Some(epoch) => state.drain_sessions_up_to_epoch(epoch),
            None => state
                .lock_sessions()
                .map(|mut guard| guard.drain().map(|(_, session)| session).collect()),
        };
        match result {
            Ok(mut sessions) => drained.append(&mut sessions),
            Err(error) => errors.push(error),
        }
    }

    let retired = drained.len();
    if let Err(error) = retire_sessions_within(drained, deadline) {
        errors.push(error);
    }

    RetireReport { retired, errors }
}

/// Unwatches `target_path` across every registered `WatcherState` pool and
/// waits for native handle release (`RepoFileWatcher::shutdown`) before a
/// worktree directory is renamed or deleted.
///
/// Must be called outside `repo_mutation_lock`. Any lock or shutdown-timeout
/// failure is logged as a warning rather than aborting worktree cleanup.
pub(crate) fn quiesce_worktree_watch(target_path: &str) -> usize {
    super::scan_watch::forget(target_path);
    let states = installed_states();
    if states.is_empty() {
        return 0;
    }
    let report = quiesce_worktree_in_pools(&states, target_path, WATCHER_RETIRE_DEADLINE);
    if !report.errors.is_empty() {
        log::warn!(
            target: "watcher",
            "worktree watch quiesce for {target_path} completed with warnings: {}",
            report.errors.join("; ")
        );
    }
    report.retired
}

/// Inner implementation of [`quiesce_worktree_watch`] over an explicit pool
/// slice and deadline so unit tests can exercise multi-pool matching and
/// timeouts without touching process-wide state.
pub(crate) fn quiesce_worktree_in_pools(
    states: &[WatcherState],
    target_path: &str,
    deadline: Duration,
) -> RetireReport {
    let mut matched: Vec<WatchSession> = Vec::new();
    let mut errors: Vec<String> = Vec::new();

    for state in states {
        match take_matching_sessions(state, target_path) {
            Ok(mut sessions) => matched.append(&mut sessions),
            Err(error) => errors.push(error),
        }
    }

    let retired = matched.len();
    if let Err(error) = retire_sessions_within(matched, deadline) {
        errors.push(error);
    }

    RetireReport { retired, errors }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;

    /// Serializes tests that temporarily register `WatcherState` pools in the
    /// process-wide lifecycle registry.
    pub(crate) fn registry_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Removes `state` from the process-wide registry when dropped.
    pub(crate) struct RegisteredGuard {
        state: WatcherState,
    }

    impl Drop for RegisteredGuard {
        fn drop(&mut self) {
            let mut installed = registry().lock().unwrap_or_else(PoisonError::into_inner);
            installed.retain(|known| !Arc::ptr_eq(&known.sessions, &self.state.sessions));
        }
    }

    /// Registers `state` for the lifetime of the returned guard.
    pub(crate) fn register_scoped(state: &WatcherState) -> RegisteredGuard {
        register(state);
        RegisteredGuard {
            state: state.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Instant;

    #[test]
    fn retire_pools_signals_every_pool_before_waiting_and_bounds_timeouts() {
        let tab_pool = WatcherState::default();
        let scan_pool = WatcherState::default();
        let (tx1, rx1) = std::sync::mpsc::channel();
        let (tx2, rx2) = std::sync::mpsc::channel();
        let stop1 = tab_pool.insert_mock_session("/repo/tab", Some(rx1));
        let stop2 = scan_pool.insert_mock_session("/repo/scan", Some(rx2));

        let tab_check = tab_pool.clone();
        let scan_check = scan_pool.clone();
        let worker = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !(stop1.is_stopped() && stop2.is_stopped()) {
                assert!(
                    Instant::now() < deadline,
                    "both pools must be signalled before waiting for receipts"
                );
                thread::yield_now();
            }
            assert_eq!(tab_check.watch_count().unwrap(), 0);
            assert_eq!(scan_check.watch_count().unwrap(), 0);
            tx1.send(Ok(())).unwrap();
            tx2.send(Ok(())).unwrap();
        });

        let report = retire_pools_within(
            &[tab_pool.clone(), scan_pool.clone()],
            None,
            Duration::from_secs(2),
        );
        worker.join().unwrap();
        assert_eq!(report.retired, 2);
        assert!(report.errors.is_empty(), "{:?}", report.errors);

        // A wedged backend must time out within the shared budget, never hang.
        let (_wedged_tx, wedged_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let _wedged_stop = tab_pool.insert_mock_session("/repo/wedged", Some(wedged_rx));
        let started = Instant::now();
        let timed_out = retire_pools_within(&[tab_pool], None, Duration::from_millis(120));
        let elapsed = started.elapsed();
        assert_eq!(timed_out.retired, 1);
        assert!(
            timed_out
                .errors
                .iter()
                .any(|e| e.contains("not acknowledged")),
            "{:?}",
            timed_out.errors
        );
        assert!(
            elapsed < crate::test_support::coverage_relaxed(Duration::from_secs(1)),
            "timeout exceeded bounded budget: {elapsed:?}"
        );
    }

    #[test]
    fn hibernation_epoch_retires_old_sessions_and_preserves_post_wake_sessions() {
        let _lock = test_support::registry_lock();
        let tab_pool = WatcherState::default();
        let scan_pool = WatcherState::default();

        let (pre_tx, pre_rx) = std::sync::mpsc::channel();
        let _pre_stop = tab_pool.insert_mock_session("/repo/pre-hibernate", Some(pre_rx));
        pre_tx.send(Ok(())).unwrap();

        let (scan_tx, scan_rx) = std::sync::mpsc::channel();
        let _scan_stop = scan_pool.insert_mock_session("/repo/pre-scan", Some(scan_rx));
        scan_tx.send(Ok(())).unwrap();

        let hibernate_cutoff = begin_hibernation();
        // Rapid wake advances the epoch before the background trim runs.
        resume_from_hibernation();

        let (_post_tx, post_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let post_stop = tab_pool.insert_mock_session("/repo/post-wake", Some(post_rx));

        let report = retire_pools_within(
            &[tab_pool.clone(), scan_pool.clone()],
            Some(hibernate_cutoff),
            Duration::from_secs(2),
        );
        assert_eq!(report.retired, 2);
        assert!(report.errors.is_empty(), "{:?}", report.errors);
        assert_eq!(scan_pool.watch_count().unwrap(), 0);
        assert_eq!(tab_pool.watch_count().unwrap(), 1);
        assert!(
            !post_stop.is_stopped(),
            "post-wake watch must not be signalled or retired"
        );
    }

    #[test]
    fn quiesce_worktree_unwatches_all_registered_pools_and_is_noop_when_empty() {
        let _lock = test_support::registry_lock();
        assert_eq!(quiesce_worktree_watch("/nonexistent/worktree"), 0);

        let tab_pool = WatcherState::default();
        let scan_pool = WatcherState::default();
        let _g1 = test_support::register_scoped(&tab_pool);
        let _g2 = test_support::register_scoped(&scan_pool);

        let (tx1, rx1) = std::sync::mpsc::channel();
        let (tx2, rx2) = std::sync::mpsc::channel();
        let stop1 = tab_pool.insert_mock_session("/wt/target", Some(rx1));
        let stop2 = scan_pool.insert_mock_session("/wt/target", Some(rx2));
        let (_keep_tx, keep_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let keep_stop = tab_pool.insert_mock_session("/wt/other", Some(keep_rx));

        let worker = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !(stop1.is_stopped() && stop2.is_stopped()) {
                assert!(Instant::now() < deadline);
                thread::yield_now();
            }
            tx1.send(Ok(())).unwrap();
            tx2.send(Ok(())).unwrap();
        });

        let retired = quiesce_worktree_watch("/wt/target");
        worker.join().unwrap();
        assert_eq!(retired, 2);
        assert_eq!(scan_pool.watch_count().unwrap(), 0);
        assert_eq!(tab_pool.watch_count().unwrap(), 1);
        assert!(!keep_stop.is_stopped());
    }

    #[test]
    fn quiesce_worktree_releases_real_native_watcher_handles() {
        let _lock = test_support::registry_lock();
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        crate::test_support::git_in(&root, &["init", "-q", "-b", "main"]);
        crate::test_support::trust_repo(&root);

        let state = WatcherState::default();
        let _guard = test_support::register_scoped(&state);
        let key =
            crate::watcher::start_watch_inner(&state, root.to_string_lossy().into_owned(), |_| {})
                .expect("start real native watcher");
        assert_eq!(state.watch_count().unwrap(), 1);

        let retired = quiesce_worktree_watch(&key);
        assert_eq!(retired, 1);
        assert_eq!(state.watch_count().unwrap(), 0);
    }
}
