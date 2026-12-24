// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Coalesced, debounced backend push of `collision-risk-updated` events.
//!
//! Replaces the frontend's 15,000 ms polling loop in `TerminalPanel.svelte`
//! with event-driven updates triggered by debounced `repo-changed` watcher
//! events and live-session state transitions, backed by [`super::collision_memo`].
//!
//! When no repository has a pending update, the scheduler thread sleeps on a
//! `Condvar` and performs zero idle wakeups.

use super::CollisionRisk;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// Tauri event emitted when a watched repository's collision risk is recomputed.
pub const COLLISION_RISK_UPDATED_EVENT: &str = "collision-risk-updated";

/// Trailing debounce window to coalesce rapid edits or session transitions.
pub const DEFAULT_DEBOUNCE: Duration = Duration::from_millis(350);

/// Maximum wait before flushing a continuously-active repository.
pub const DEFAULT_MAX_WAIT: Duration = Duration::from_millis(1_500);

/// Payload emitted with [`COLLISION_RISK_UPDATED_EVENT`].
#[derive(Clone, Debug, Serialize)]
pub struct CollisionRiskUpdatedPayload {
    pub repo_path: String,
    pub risk: CollisionRisk,
}

/// The worker's thread, and its name in Diagnostics.
const WORKER: &str = "collision-push-worker";

#[derive(Debug, Clone, Copy)]
struct PendingEntry {
    first_seen: Instant,
    due: Instant,
}

#[derive(Default)]
struct SchedulerState {
    watched: HashSet<String>,
    pending: HashMap<String, PendingEntry>,
    stopped: bool,
}

/// Per-repository coalescing/debouncing scheduler for collision-risk pushes.
pub struct CollisionPushScheduler {
    state: Arc<(Mutex<SchedulerState>, Condvar)>,
    debounce: Duration,
    max_wait: Duration,
}

impl CollisionPushScheduler {
    /// Starts a new scheduler with custom `debounce`/`max_wait` and emitter callback.
    pub fn start<F>(debounce: Duration, max_wait: Duration, emit: F) -> Self
    where
        F: Fn(&str) + Send + 'static,
    {
        let state = Arc::new((Mutex::new(SchedulerState::default()), Condvar::new()));
        let worker_state = Arc::clone(&state);
        if let Err(error) = crate::supervisor::spawn_service(WORKER, move || {
            Self::worker_loop(&worker_state, &emit);
        }) {
            crate::supervisor::note_degraded(WORKER, &error.to_string());
        }
        Self {
            state,
            debounce,
            max_wait,
        }
    }

    fn worker_loop(shared: &(Mutex<SchedulerState>, Condvar), emit: &dyn Fn(&str)) {
        let (lock, cvar) = shared;
        loop {
            let due_repos: Vec<String> = {
                let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
                loop {
                    if guard.stopped {
                        return;
                    }
                    if guard.pending.is_empty() {
                        guard = cvar.wait(guard).unwrap_or_else(PoisonError::into_inner);
                        continue;
                    }
                    let now = Instant::now();
                    let next_due = guard
                        .pending
                        .values()
                        .map(|entry| entry.due)
                        .min()
                        .unwrap_or(now);
                    if next_due <= now {
                        let ready: Vec<String> = guard
                            .pending
                            .iter()
                            .filter(|(_, entry)| entry.due <= now)
                            .map(|(repo, _)| repo.clone())
                            .collect();
                        for repo in &ready {
                            guard.pending.remove(repo);
                        }
                        break ready;
                    }
                    let wait = next_due.saturating_duration_since(now);
                    let (new_guard, _) = cvar
                        .wait_timeout(guard, wait)
                        .unwrap_or_else(PoisonError::into_inner);
                    guard = new_guard;
                }
            };

            for repo in due_repos {
                emit(&repo);
            }
        }
    }

    /// Registers `repo_path` as an actively watched repository.
    pub fn register_watch(&self, repo_path: &str) {
        if repo_path.is_empty() {
            return;
        }
        let (lock, _) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        guard.watched.insert(repo_path.to_string());
    }

    /// Unregisters `repo_path` and cancels any pending emission for it.
    pub fn unregister_watch(&self, repo_path: &str) {
        let (lock, _) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        guard.watched.remove(repo_path);
        guard.pending.remove(repo_path);
    }

    /// Clears all watched repositories and cancels pending emissions.
    pub fn unregister_all(&self) {
        let (lock, _) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        guard.watched.clear();
        guard.pending.clear();
    }

    /// Schedules a coalesced, debounced collision push for `repo_path`.
    pub fn schedule(&self, repo_path: &str) {
        if repo_path.is_empty() {
            return;
        }
        let now = Instant::now();
        let (lock, cvar) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.stopped {
            return;
        }
        guard
            .pending
            .entry(repo_path.to_string())
            .and_modify(|entry| {
                let cap = entry.first_seen + self.max_wait;
                entry.due = (now + self.debounce).min(cap);
            })
            .or_insert(PendingEntry {
                first_seen: now,
                due: now + self.debounce,
            });
        cvar.notify_one();
    }

    /// Schedules a coalesced push for any watched repository that contains `cwd`
    /// (or matches its canonical path).
    pub fn schedule_for_cwd(&self, cwd: &str) {
        if cwd.is_empty() {
            return;
        }
        let cwd_path = Path::new(cwd);
        let cwd_canon = std::fs::canonicalize(cwd_path).ok();
        let matched: Vec<String> = {
            let (lock, _) = &*self.state;
            let guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
            guard
                .watched
                .iter()
                .filter(|watched| {
                    let w_path = Path::new(watched.as_str());
                    if cwd_path.starts_with(w_path) {
                        return true;
                    }
                    if let Some(ref c) = cwd_canon {
                        if c.starts_with(w_path) {
                            return true;
                        }
                    }
                    false
                })
                .cloned()
                .collect()
        };
        for repo in matched {
            self.schedule(&repo);
        }
    }

    /// Schedules a coalesced push for all currently watched repositories.
    pub fn schedule_all_watched(&self) {
        let repos: Vec<String> = {
            let (lock, _) = &*self.state;
            let guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
            guard.watched.iter().cloned().collect()
        };
        for repo in repos {
            self.schedule(&repo);
        }
    }

    /// Stops the background worker thread.
    pub fn stop(&self) {
        let (lock, cvar) = &*self.state;
        let mut guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        guard.stopped = true;
        guard.pending.clear();
        cvar.notify_all();
    }
}

impl Drop for CollisionPushScheduler {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(feature = "gui")]
mod gui_hub {
    use super::{
        CollisionPushScheduler, CollisionRiskUpdatedPayload, COLLISION_RISK_UPDATED_EVENT,
        DEFAULT_DEBOUNCE, DEFAULT_MAX_WAIT,
    };
    use std::sync::{Mutex, OnceLock, PoisonError};
    use tauri::{AppHandle, Emitter};

    static APP_HANDLE: OnceLock<Mutex<Option<AppHandle>>> = OnceLock::new();
    static SCHEDULER: OnceLock<CollisionPushScheduler> = OnceLock::new();

    fn app_slot() -> &'static Mutex<Option<AppHandle>> {
        APP_HANDLE.get_or_init(|| Mutex::new(None))
    }

    fn set_app(app: &AppHandle) {
        let mut guard = app_slot().lock().unwrap_or_else(PoisonError::into_inner);
        if guard.is_none() {
            *guard = Some(app.clone());
        }
    }

    fn scheduler() -> &'static CollisionPushScheduler {
        SCHEDULER.get_or_init(|| {
            CollisionPushScheduler::start(DEFAULT_DEBOUNCE, DEFAULT_MAX_WAIT, |repo_path| {
                let app = {
                    app_slot()
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clone()
                };
                let Some(app) = app else {
                    return;
                };
                let deadline = crate::insights::ScanDeadline::after(
                    std::time::Instant::now(),
                    crate::insights::COLLISION_RISK_DEADLINE,
                );
                let risk = crate::insights::collision_risk_memoized(repo_path, Some(&deadline));
                let payload = CollisionRiskUpdatedPayload {
                    repo_path: repo_path.to_string(),
                    risk,
                };
                if let Err(err) = app.emit(COLLISION_RISK_UPDATED_EVENT, &payload) {
                    log::warn!(
                        target: "insights",
                        "collision-risk-updated emit failed for {repo_path}: {err}"
                    );
                }
            })
        })
    }

    pub fn register_watch(app: &AppHandle, repo_path: &str) {
        set_app(app);
        scheduler().register_watch(repo_path);
    }

    pub fn unregister_watch(repo_path: &str) {
        if let Some(s) = SCHEDULER.get() {
            s.unregister_watch(repo_path);
        }
    }

    pub fn unregister_all() {
        if let Some(s) = SCHEDULER.get() {
            s.unregister_all();
        }
    }

    pub fn schedule(app: &AppHandle, repo_path: &str) {
        set_app(app);
        scheduler().schedule(repo_path);
    }

    pub fn schedule_for_cwd(app: &AppHandle, cwd: &str) {
        set_app(app);
        scheduler().schedule_for_cwd(cwd);
    }

    pub fn schedule_all_watched(app: &AppHandle) {
        set_app(app);
        scheduler().schedule_all_watched();
    }

    pub fn trigger_for_cwd(cwd: &str) {
        if let Some(s) = SCHEDULER.get() {
            s.schedule_for_cwd(cwd);
        }
    }

    pub fn trigger_all_watched() {
        if let Some(s) = SCHEDULER.get() {
            s.schedule_all_watched();
        }
    }
}

#[cfg(feature = "gui")]
pub use gui_hub::{
    register_watch, schedule, schedule_all_watched, schedule_for_cwd, trigger_all_watched,
    trigger_for_cwd, unregister_all, unregister_watch,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    /// Longer than any stall of a busy machine: only a push that never comes
    /// runs into it.
    const PUSH_LIMIT: Duration = Duration::from_secs(30);

    /// A scheduler whose pushes arrive on the returned channel.
    fn scheduler_with_pushes(
        debounce: Duration,
        max_wait: Duration,
    ) -> (CollisionPushScheduler, mpsc::Receiver<String>) {
        let (sent, pushes) = mpsc::channel();
        let scheduler = CollisionPushScheduler::start(debounce, max_wait, move |repo| {
            let _ = sent.send(repo.to_string());
        });
        (scheduler, pushes)
    }

    fn lock_state(scheduler: &CollisionPushScheduler) -> std::sync::MutexGuard<'_, SchedulerState> {
        let (lock, _) = &*scheduler.state;
        lock.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[test]
    fn coalesces_rapid_burst_into_single_emission_per_repo() {
        // Nothing falls due by itself, however long the burst takes.
        let debounce = Duration::from_secs(3_600);
        let (scheduler, pushes) = scheduler_with_pushes(debounce, debounce * 2);

        for _ in 0..25 {
            scheduler.schedule("/tmp/repo-a");
        }
        {
            let mut state = lock_state(&scheduler);
            assert_eq!(state.pending.len(), 1, "25 rapid events are one push");
            let entry = state.pending.get_mut("/tmp/repo-a").expect("the burst");
            assert!(entry.due >= entry.first_seen + debounce, "{entry:?}");
            entry.due = Instant::now();
        }
        scheduler.state.1.notify_one();

        assert_eq!(
            pushes.recv_timeout(PUSH_LIMIT).as_deref(),
            Ok("/tmp/repo-a")
        );
        // The worker takes a push out before it sends it, so none is left.
        assert!(lock_state(&scheduler).pending.is_empty());
        assert!(pushes.try_recv().is_err(), "one push for the whole burst");
    }

    #[test]
    fn zero_emissions_when_idle_and_cancels_on_unregister() {
        let count = Arc::new(AtomicUsize::new(0));
        let count_clone = Arc::clone(&count);
        let scheduler = CollisionPushScheduler::start(
            Duration::from_millis(50),
            Duration::from_millis(200),
            move |_| {
                count_clone.fetch_add(1, Ordering::Relaxed);
            },
        );

        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(count.load(Ordering::Relaxed), 0);

        scheduler.register_watch("/tmp/repo-b");
        scheduler.schedule("/tmp/repo-b");
        scheduler.unregister_watch("/tmp/repo-b");
        std::thread::sleep(Duration::from_millis(120));
        assert_eq!(
            count.load(Ordering::Relaxed),
            0,
            "unregistered repo must not emit"
        );
    }

    #[test]
    fn schedule_for_cwd_matches_watched_repo_prefix() {
        let (scheduler, pushes) =
            scheduler_with_pushes(Duration::from_millis(40), Duration::from_millis(200));

        scheduler.register_watch("/tmp/repo-x");
        scheduler.schedule_for_cwd("/tmp/repo-x/src/nested");
        assert_eq!(
            pushes.recv_timeout(PUSH_LIMIT).as_deref(),
            Ok("/tmp/repo-x")
        );
        assert!(lock_state(&scheduler).pending.is_empty());
        assert!(pushes.try_recv().is_err(), "one push for one event");
    }
}
