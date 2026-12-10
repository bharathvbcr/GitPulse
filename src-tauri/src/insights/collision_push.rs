//! Debounced backend push of `insights:collision-risk` events.
//!
//! Replaces steady-state frontend polling in `TerminalPanel.svelte` by pushing
//! updated [`CollisionRisk`] payloads only when a watched repository's worktree
//! status changes or live session membership changes. Rapid bursts are coalesced
//! inside a debounce window and each scan runs under a bounded [`ScanDeadline`]
//! through [`super::collision_risk_memoized`].

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Serialize;

use super::{live_sessions, CollisionRisk, ScanDeadline};

/// Tauri event name emitted when collision risk updates for a watched repository.
pub const COLLISION_RISK_EVENT: &str = "insights:collision-risk";

/// Quiet window used to coalesce rapid bursts of file or session changes.
pub(crate) const DEBOUNCE_WINDOW: Duration = Duration::from_millis(250);
/// Upper bound on how long continuous bursts can defer a push.
pub(crate) const MAX_DEBOUNCE_WAIT: Duration = Duration::from_millis(1000);
/// Bounded scan budget per pushed collision recomputation.
pub(crate) const PUSH_SCAN_BUDGET: Duration = Duration::from_millis(1500);

/// Payload emitted on [`COLLISION_RISK_EVENT`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CollisionRiskEvent {
    pub repo_path: String,
    pub risk: CollisionRisk,
}

#[derive(Debug, Clone, Copy)]
struct PendingEntry {
    first: Instant,
    latest: Instant,
}

#[derive(Default)]
struct PendingState {
    repos: HashMap<String, PendingEntry>,
    stop: bool,
}

type WatchedReposFn = Arc<dyn Fn() -> Vec<String> + Send + Sync>;
type ComputeRiskFn = Arc<dyn Fn(&str, &ScanDeadline) -> CollisionRisk + Send + Sync>;
type EmitEventFn = Arc<dyn Fn(CollisionRiskEvent) + Send + Sync>;

/// Coordinates debounced collision-risk recomputation and deduplicated pushes.
pub(crate) struct CollisionPushCoordinator {
    debounce: Duration,
    max_wait: Duration,
    scan_budget: Duration,
    pending: Mutex<PendingState>,
    cv: Condvar,
    last_emitted: Mutex<HashMap<String, String>>,
    watched_repos: WatchedReposFn,
    compute: ComputeRiskFn,
    emit: EmitEventFn,
}

impl CollisionPushCoordinator {
    pub(crate) fn new(
        debounce: Duration,
        max_wait: Duration,
        scan_budget: Duration,
        watched_repos: WatchedReposFn,
        compute: ComputeRiskFn,
        emit: EmitEventFn,
    ) -> Self {
        Self {
            debounce,
            max_wait,
            scan_budget,
            pending: Mutex::new(PendingState::default()),
            cv: Condvar::new(),
            last_emitted: Mutex::new(HashMap::new()),
            watched_repos,
            compute,
            emit,
        }
    }

    /// Schedules a debounced collision recomputation for `repo_path`.
    pub(crate) fn schedule_repo(&self, repo_path: &str) {
        if repo_path.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut state = crate::supervisor::lock_or_recover(&self.pending);
        if state.stop {
            return;
        }
        state
            .repos
            .entry(repo_path.to_string())
            .and_modify(|entry| entry.latest = now)
            .or_insert(PendingEntry {
                first: now,
                latest: now,
            });
        self.cv.notify_all();
    }

    /// Schedules a debounced collision recomputation for every currently watched
    /// repository (called when live session membership changes).
    pub(crate) fn schedule_all_watched(&self) {
        let repos = (self.watched_repos)();
        if repos.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut state = crate::supervisor::lock_or_recover(&self.pending);
        if state.stop {
            return;
        }
        for repo in repos {
            if repo.is_empty() {
                continue;
            }
            state
                .repos
                .entry(repo)
                .and_modify(|entry| entry.latest = now)
                .or_insert(PendingEntry {
                    first: now,
                    latest: now,
                });
        }
        self.cv.notify_all();
    }

    /// Drops pending and deduplication state for a removed or unwatched repo.
    pub(crate) fn remove_repo(&self, repo_path: &str) {
        {
            let mut state = crate::supervisor::lock_or_recover(&self.pending);
            state.repos.remove(repo_path);
        }
        let mut last = crate::supervisor::lock_or_recover(&self.last_emitted);
        last.remove(repo_path);
    }

    #[cfg(test)]
    pub(crate) fn stop(&self) {
        let mut state = crate::supervisor::lock_or_recover(&self.pending);
        state.stop = true;
        self.cv.notify_all();
    }

    /// Runs the debounce and push loop until stopped.
    pub(crate) fn run_loop(&self) {
        loop {
            let ready = self.take_ready();
            let Some(repos) = ready else {
                return;
            };
            for repo_path in repos {
                let deadline = ScanDeadline::after(Instant::now(), self.scan_budget);
                let risk = (self.compute)(&repo_path, &deadline);
                let serialized = serde_json::to_string(&risk).ok();
                let should_emit = match serialized {
                    Some(json) => {
                        let mut last = crate::supervisor::lock_or_recover(&self.last_emitted);
                        match last.get(&repo_path) {
                            Some(prev) if prev == &json => false,
                            _ => {
                                last.insert(repo_path.clone(), json);
                                true
                            }
                        }
                    }
                    None => true,
                };
                if should_emit {
                    (self.emit)(CollisionRiskEvent { repo_path, risk });
                }
            }
        }
    }

    fn take_ready(&self) -> Option<Vec<String>> {
        let mut state = crate::supervisor::lock_or_recover(&self.pending);
        loop {
            if state.stop {
                return None;
            }
            if state.repos.is_empty() {
                state = self
                    .cv
                    .wait(state)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                continue;
            }
            let now = Instant::now();
            let mut ready = Vec::new();
            let mut next_wake: Option<Instant> = None;
            for (repo, entry) in &state.repos {
                let quiet_at = entry.latest + self.debounce;
                let max_at = entry.first + self.max_wait;
                let due_at = quiet_at.min(max_at);
                if now >= due_at {
                    ready.push(repo.clone());
                } else {
                    next_wake = Some(match next_wake {
                        Some(existing) => existing.min(due_at),
                        None => due_at,
                    });
                }
            }
            if !ready.is_empty() {
                for repo in &ready {
                    state.repos.remove(repo);
                }
                return Some(ready);
            }
            if let Some(wake_at) = next_wake {
                let wait = wake_at.saturating_duration_since(now);
                let (guard, _) = self
                    .cv
                    .wait_timeout(state, wait)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state = guard;
            }
        }
    }
}

static COORDINATOR: OnceLock<Arc<CollisionPushCoordinator>> = OnceLock::new();

/// Installs and starts the supervised backend collision push service.
#[cfg(feature = "gui")]
pub fn install(app: tauri::AppHandle, watcher: crate::watcher::WatcherState) {
    use tauri::Emitter as _;

    let coord = Arc::new(CollisionPushCoordinator::new(
        DEBOUNCE_WINDOW,
        MAX_DEBOUNCE_WAIT,
        PUSH_SCAN_BUDGET,
        Arc::new(move || watcher.watched_roots()),
        Arc::new(|repo, deadline| super::collision_risk_memoized(repo, Some(deadline)).risk),
        Arc::new(move |event| {
            if let Err(error) = app.emit(COLLISION_RISK_EVENT, &event) {
                log::debug!(
                    target: "insights",
                    "collision-risk push not delivered for {}: {error}",
                    event.repo_path
                );
            }
        }),
    ));
    if COORDINATOR.set(Arc::clone(&coord)).is_err() {
        return;
    }
    if let Err(error) = crate::supervisor::spawn_service("insights-collision-push", move || {
        coord.run_loop();
    }) {
        log::warn!(
            target: "insights",
            "collision push service did not start: {error}"
        );
    }
}

/// Notifies the collision push coordinator that a watched repository's worktree
/// status changed.
pub(crate) fn notify_repo_changed(repo_path: &str) {
    live_sessions::note_activity();
    if let Some(coord) = COORDINATOR.get() {
        coord.schedule_repo(repo_path);
    }
}

/// Notifies the collision push coordinator that a repository is no longer
/// watched or has disappeared.
pub(crate) fn notify_repo_removed(repo_path: &str) {
    if let Some(coord) = COORDINATOR.get() {
        coord.remove_repo(repo_path);
    }
}

/// Notifies the collision push coordinator that live agent session membership
/// changed.
pub(crate) fn notify_sessions_changed() {
    if let Some(coord) = COORDINATOR.get() {
        coord.schedule_all_watched();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn sample_risk(overlapping_files: u32) -> CollisionRisk {
        CollisionRisk {
            ok: true,
            error: String::new(),
            overlapping_files,
            worktrees_involved: if overlapping_files > 0 { 2 } else { 0 },
            scanned_worktrees: 2,
            unscanned_worktrees: 0,
            failed_worktrees: 0,
            truncated_worktrees: Vec::new(),
            truncated: false,
            items: Vec::new(),
            sessions_ok: true,
            sessions_error: String::new(),
            shared_worktree_files: 0,
            shared_worktrees: Vec::new(),
            missing_worktrees: Vec::new(),
            file_claims: Vec::new(),
            claims_error: String::new(),
            claims_total: 0,
            claims_truncated: false,
        }
    }

    #[test]
    fn coalesces_rapid_bursts_and_deduplicates_unchanged_risk() {
        let computes = Arc::new(AtomicUsize::new(0));
        let computes_clone = Arc::clone(&computes);
        let overlap_count = Arc::new(AtomicUsize::new(1));
        let overlap_clone = Arc::clone(&overlap_count);
        let emitted: Arc<Mutex<Vec<CollisionRiskEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let emitted_clone = Arc::clone(&emitted);

        let coord = Arc::new(CollisionPushCoordinator::new(
            Duration::from_millis(40),
            Duration::from_millis(200),
            Duration::from_millis(500),
            Arc::new(|| vec!["/tmp/repo-a".to_string()]),
            Arc::new(move |_repo, _deadline| {
                computes_clone.fetch_add(1, Ordering::SeqCst);
                sample_risk(overlap_clone.load(Ordering::SeqCst) as u32)
            }),
            Arc::new(move |event| {
                emitted_clone.lock().unwrap().push(event);
            }),
        ));

        let runner = Arc::clone(&coord);
        let handle = std::thread::spawn(move || runner.run_loop());

        // Rapid burst of 5 triggers within 15ms should coalesce into 1 compute & emit.
        for _ in 0..5 {
            coord.schedule_repo("/tmp/repo-a");
            std::thread::sleep(Duration::from_millis(3));
        }

        let deadline = Instant::now() + Duration::from_secs(2);
        while emitted.lock().unwrap().is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(computes.load(Ordering::SeqCst), 1);
        assert_eq!(emitted.lock().unwrap().len(), 1);
        assert_eq!(emitted.lock().unwrap()[0].repo_path, "/tmp/repo-a");
        assert_eq!(emitted.lock().unwrap()[0].risk.overlapping_files, 1);

        // Re-triggering with unchanged risk computes again but does NOT emit a duplicate event.
        coord.schedule_all_watched();
        let deadline2 = Instant::now() + Duration::from_secs(2);
        while computes.load(Ordering::SeqCst) < 2 && Instant::now() < deadline2 {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(
            emitted.lock().unwrap().len(),
            1,
            "unchanged risk must not emit duplicate event"
        );

        // Changing risk emits a second event.
        overlap_count.store(2, Ordering::SeqCst);
        coord.schedule_all_watched();
        let deadline3 = Instant::now() + Duration::from_secs(2);
        while emitted.lock().unwrap().len() < 2 && Instant::now() < deadline3 {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(emitted.lock().unwrap().len(), 2);
        assert_eq!(emitted.lock().unwrap()[1].risk.overlapping_files, 2);

        coord.stop();
        handle.join().unwrap();
    }
}
