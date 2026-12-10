//! Embedded transcript root watcher for near-real-time multi-agent indexing.
//!
//! Watches configured transcript roots across all registered
//! [`crate::ingest`] sources (Claude Code, Codex, Antigravity, and Cursor)
//! while an active trusted repository is open in Waylode Desktop. File appends
//! are debounced and storm-suppressed before triggering
//! [`crate::ingest::catch_up_coalesced_fresh`], which respects
//! [`crate::ingest::CATCH_UP_DEADLINE`] and background process classification,
//! and emits `ledger-appended` when new rows land.
//!
//! When idle, the background thread blocks on its event channel with zero
//! polling CPU. Switching or closing the active repository releases watcher
//! interest cleanly and tears down the background thread and OS watch handles.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use super::debouncer::{
    degrade_paths_non_recursive, is_inotify_watch_limit_error, EVENT_QUEUE_CAPACITY,
};
use super::StopSignal;
use crate::supervisor::lock_or_recover;

/// Maximum transcript root directories watched simultaneously.
pub const MAX_TRANSCRIPT_WATCH_ROOTS: usize = 32;

/// Debounce and storm-suppression timing parameters for transcript watching.
#[derive(Debug, Clone, Copy)]
pub struct DebounceConfig {
    /// Quiet period after the last relevant event before flushing a pass.
    pub debounce: Duration,
    /// Upper bound on how long continuous streaming output can delay a flush.
    pub max_delay: Duration,
    /// Number of events in one window that triggers storm-suppression cooldown.
    pub storm_threshold: usize,
    /// Extended quiet window applied once storm suppression engages.
    pub storm_cooldown: Duration,
}

impl Default for DebounceConfig {
    fn default() -> Self {
        Self {
            debounce: Duration::from_millis(600),
            max_delay: Duration::from_secs(3),
            storm_threshold: 200,
            storm_cooldown: Duration::from_secs(2),
        }
    }
}

type FlushHandler = Arc<dyn Fn(&str) + Send + Sync>;
type RootsProvider = Arc<dyn Fn() -> Vec<PathBuf> + Send + Sync>;

struct ActiveSession {
    stop: Arc<StopSignal>,
    retired: Receiver<()>,
    watched_roots: Vec<PathBuf>,
}

struct Inner {
    active_repo: Option<String>,
    session: Option<ActiveSession>,
}

/// Manages transcript root OS watches for the currently active trusted
/// repository.
pub struct TranscriptWatcher {
    inner: Mutex<Inner>,
    active_repo_shared: Arc<Mutex<Option<String>>>,
    roots_provider: RootsProvider,
    flush_handler: FlushHandler,
    config: DebounceConfig,
    /// Number of live background watcher threads (used by tests to assert zero leaks).
    live_threads: Arc<AtomicUsize>,
}

impl Default for TranscriptWatcher {
    fn default() -> Self {
        Self::new()
    }
}

impl TranscriptWatcher {
    /// Creates a transcript watcher wired to all configured ingest sources and
    /// [`crate::ingest::catch_up_coalesced_fresh`].
    pub fn new() -> Self {
        Self::with_hooks(
            Arc::new(crate::ingest::configured_transcript_roots),
            Arc::new(|repo_path: &str| {
                let _ = crate::ingest::catch_up_coalesced_fresh(repo_path);
            }),
            DebounceConfig::default(),
        )
    }

    /// Creates a transcript watcher with custom root discovery, flush handler,
    /// and debounce settings (for deterministic unit/integration testing).
    pub(crate) fn with_hooks(
        roots_provider: RootsProvider,
        flush_handler: FlushHandler,
        config: DebounceConfig,
    ) -> Self {
        Self {
            inner: Mutex::new(Inner {
                active_repo: None,
                session: None,
            }),
            active_repo_shared: Arc::new(Mutex::new(None)),
            roots_provider,
            flush_handler,
            config,
            live_threads: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// Sets or clears the active trusted repository for transcript watching.
    ///
    /// - Passing `Some(repo)` registers interest in `repo`, releasing any
    ///   previous repository's interest. Starts the background watcher thread
    ///   if it is not already running.
    /// - Passing `None` releases watcher interest and tears down the
    ///   background thread and all OS watch handles.
    pub fn set_active_repo(&self, repo: Option<String>) {
        let to_retire = {
            let mut inner = lock_or_recover(&self.inner);
            let mut shared = lock_or_recover(&self.active_repo_shared);

            match repo {
                None => {
                    inner.active_repo = None;
                    *shared = None;
                    inner.session.take()
                }
                Some(path) => {
                    let already_same = inner.active_repo.as_deref() == Some(path.as_str());
                    inner.active_repo = Some(path.clone());
                    *shared = Some(path);
                    if already_same && inner.session.is_some() {
                        return;
                    }
                    if inner.session.is_some() {
                        // Reuse the existing transcript root watches for the new active repo.
                        return;
                    }
                    drop(shared);
                    let roots = self.existing_bounded_roots();
                    if roots.is_empty() {
                        return;
                    }
                    match self.spawn_session(roots) {
                        Ok(session) => {
                            inner.session = Some(session);
                        }
                        Err(err) => {
                            log::warn!(
                                target: "watcher",
                                "transcript root watcher could not start: {err}"
                            );
                        }
                    }
                    None
                }
            }
        };

        if let Some(session) = to_retire {
            retire_session(session);
        }
    }

    /// Releases watcher interest if `repo_path` is the currently active
    /// repository, tearing down the background thread and OS watch handles.
    pub fn unregister_repo(&self, repo_path: &str) {
        let to_retire = {
            let mut inner = lock_or_recover(&self.inner);
            if inner.active_repo.as_deref() != Some(repo_path) {
                return;
            }
            inner.active_repo = None;
            *lock_or_recover(&self.active_repo_shared) = None;
            inner.session.take()
        };

        if let Some(session) = to_retire {
            retire_session(session);
        }
    }

    /// Tears down all transcript root watches and stops the background thread.
    pub fn stop_all(&self) {
        self.set_active_repo(None);
    }

    /// Returns whether a background transcript watcher thread is currently live.
    #[cfg(test)]
    pub(crate) fn is_running(&self) -> bool {
        self.live_threads.load(Ordering::SeqCst) > 0
    }

    /// Returns the active repository currently registered, if any.
    #[cfg(test)]
    pub(crate) fn active_repo(&self) -> Option<String> {
        lock_or_recover(&self.inner).active_repo.clone()
    }

    fn existing_bounded_roots(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for root in (self.roots_provider)() {
            if out.len() >= MAX_TRANSCRIPT_WATCH_ROOTS {
                break;
            }
            if matches!(std::fs::metadata(&root), Ok(meta) if meta.is_dir()) {
                out.push(root);
            }
        }
        out
    }

    fn spawn_session(&self, roots: Vec<PathBuf>) -> Result<ActiveSession, String> {
        let (tx, rx) = mpsc::sync_channel::<Result<Event, notify::Error>>(EVENT_QUEUE_CAPACITY);
        let overflow = Arc::new(AtomicBool::new(false));
        let stop = StopSignal::new();
        stop.arm(tx.clone());

        let watcher = build_watcher(&roots, tx, Arc::clone(&overflow))?;
        let (retired_tx, retired_rx) = mpsc::channel::<()>();

        let loop_stop = Arc::clone(&stop);
        let loop_repo = Arc::clone(&self.active_repo_shared);
        let loop_flush = Arc::clone(&self.flush_handler);
        let loop_overflow = Arc::clone(&overflow);
        let loop_live = Arc::clone(&self.live_threads);
        let config = self.config;

        loop_live.fetch_add(1, Ordering::SeqCst);
        let spawn_res = crate::supervisor::spawn_once(
            "transcript-watcher",
            "watch agent transcript roots",
            move || {
                run_debounce_loop(
                    watcher,
                    rx,
                    loop_stop,
                    loop_overflow,
                    loop_repo,
                    loop_flush,
                    config,
                );
                loop_live.fetch_sub(1, Ordering::SeqCst);
                let _ = retired_tx.send(());
            },
        );
        if let Err(err) = spawn_res {
            self.live_threads.fetch_sub(1, Ordering::SeqCst);
            return Err(format!("spawn transcript watcher thread: {err}"));
        }

        Ok(ActiveSession {
            stop,
            retired: retired_rx,
            watched_roots: roots,
        })
    }
}

impl Drop for TranscriptWatcher {
    fn drop(&mut self) {
        self.stop_all();
    }
}

fn retire_session(session: ActiveSession) {
    session.stop.stop();
    let _ = session.retired.recv_timeout(Duration::from_secs(3));
    let _ = session.watched_roots;
}

/// Builds a `notify::RecommendedWatcher` over `roots` with automatic fallback
/// from recursive to non-recursive watching if Linux `inotify` hits `ENOSPC` /
/// `MaxFilesWatch`.
fn build_watcher(
    roots: &[PathBuf],
    tx: SyncSender<Result<Event, notify::Error>>,
    overflow: Arc<AtomicBool>,
) -> Result<RecommendedWatcher, String> {
    let paths: Vec<(PathBuf, RecursiveMode)> = roots
        .iter()
        .map(|p| (p.clone(), RecursiveMode::Recursive))
        .collect();

    match try_build_exact(&paths, tx.clone(), Arc::clone(&overflow)) {
        Ok(watcher) => Ok(watcher),
        Err(err) if is_inotify_watch_limit_error(&err) => {
            log::warn!(
                target: "watcher",
                "transcript watcher hit OS watch limit; degrading to non-recursive watches: {err}"
            );
            let degraded = degrade_paths_non_recursive(&paths);
            try_build_exact(&degraded, tx, overflow)
                .map_err(|e| format!("non-recursive transcript watcher fallback failed: {e}"))
        }
        Err(err) => Err(format!("transcript watcher registration failed: {err}")),
    }
}

fn try_build_exact(
    paths: &[(PathBuf, RecursiveMode)],
    tx: SyncSender<Result<Event, notify::Error>>,
    overflow: Arc<AtomicBool>,
) -> Result<RecommendedWatcher, notify::Error> {
    let mut watcher = RecommendedWatcher::new(
        move |res: Result<Event, notify::Error>| {
            if !admit_event(&res) {
                return;
            }
            match tx.try_send(res) {
                Ok(()) => {}
                Err(TrySendError::Full(_)) => {
                    overflow.store(true, Ordering::SeqCst);
                }
                Err(TrySendError::Disconnected(_)) => {}
            }
        },
        Config::default(),
    )?;
    for (path, mode) in paths {
        watcher.watch(path, *mode)?;
    }
    Ok(watcher)
}

/// Filters filesystem events so pure read/access noise and unrelated files do
/// not wake the debounce loop.
fn admit_event(res: &Result<Event, notify::Error>) -> bool {
    let Ok(event) = res else {
        // Surface backend errors so the loop can trigger a bounded catch-up.
        return true;
    };
    match event.kind {
        EventKind::Access(_) | EventKind::Other => return false,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_) | EventKind::Any => {}
    }
    if event.paths.is_empty() {
        return true;
    }
    event.paths.iter().any(|p| is_relevant_path(p))
}

fn is_relevant_path(path: &Path) -> bool {
    if path.extension().and_then(|e| e.to_str()) == Some("jsonl") {
        return true;
    }
    // Admit directory creations/renames (no extension, or existing dir) so
    // newly created project/date subdirectories are picked up on the next pass.
    path.extension().is_none() || path.is_dir()
}

fn run_debounce_loop(
    watcher: RecommendedWatcher,
    rx: Receiver<Result<Event, notify::Error>>,
    stop: Arc<StopSignal>,
    overflow: Arc<AtomicBool>,
    active_repo: Arc<Mutex<Option<String>>>,
    flush_handler: FlushHandler,
    config: DebounceConfig,
) {
    // Keep the native watcher alive for the lifetime of this loop; dropping it
    // before returning guarantees all OS watch handles are released on exit.
    let _watcher = watcher;

    let mut dirty = false;
    let mut first_dirty_at: Option<Instant> = None;
    let mut last_event_at: Option<Instant> = None;
    let mut window_events: usize = 0;

    loop {
        if stop.is_stopped() {
            break;
        }

        if !dirty {
            // Idle: block on the channel with zero CPU usage.
            match rx.recv() {
                Ok(ev) => {
                    if stop.is_stopped() {
                        break;
                    }
                    if is_wake_noop(&ev) && !overflow.load(Ordering::SeqCst) {
                        continue;
                    }
                    let now = Instant::now();
                    dirty = true;
                    first_dirty_at = Some(now);
                    last_event_at = Some(now);
                    window_events = 1;
                }
                Err(_) => break,
            }
            continue;
        }

        let now = Instant::now();
        let storm_active =
            window_events >= config.storm_threshold || overflow.load(Ordering::SeqCst);
        let quiet_target = if storm_active {
            config.storm_cooldown
        } else {
            config.debounce
        };

        let quiet_deadline = last_event_at.unwrap_or(now) + quiet_target;
        let max_deadline = first_dirty_at.unwrap_or(now) + config.max_delay.max(quiet_target);
        let next_flush = quiet_deadline.min(max_deadline);
        let wait = next_flush.saturating_duration_since(now);

        if wait.is_zero() {
            overflow.store(false, Ordering::SeqCst);
            dirty = false;
            first_dirty_at = None;
            last_event_at = None;
            window_events = 0;

            let repo = lock_or_recover(&active_repo).clone();
            if let Some(repo_path) = repo {
                if !stop.is_stopped() {
                    flush_handler(&repo_path);
                }
            }
            continue;
        }

        match rx.recv_timeout(wait) {
            Ok(ev) => {
                if stop.is_stopped() {
                    break;
                }
                if is_wake_noop(&ev) {
                    continue;
                }
                last_event_at = Some(Instant::now());
                window_events = window_events.saturating_add(1);
            }
            Err(RecvTimeoutError::Timeout) => {
                // Loop back; wait will be zero and trigger the flush.
            }
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

/// `StopSignal` wakes the channel with a path-less `EventKind::Other`.
fn is_wake_noop(res: &Result<Event, notify::Error>) -> bool {
    matches!(res, Ok(ev) if ev.kind == EventKind::Other && ev.paths.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::atomic::AtomicUsize;

    fn fast_config() -> DebounceConfig {
        DebounceConfig {
            debounce: Duration::from_millis(80),
            max_delay: Duration::from_millis(400),
            storm_threshold: 25,
            storm_cooldown: Duration::from_millis(160),
        }
    }

    #[test]
    fn switching_and_closing_repo_releases_watcher_cleanly() {
        let root = tempfile::tempdir().unwrap();
        let root_path = root.path().to_path_buf();
        let flushes = Arc::new(AtomicUsize::new(0));
        let flushes_clone = Arc::clone(&flushes);

        let watcher = TranscriptWatcher::with_hooks(
            Arc::new(move || vec![root_path.clone()]),
            Arc::new(move |_| {
                flushes_clone.fetch_add(1, Ordering::SeqCst);
            }),
            fast_config(),
        );

        assert!(!watcher.is_running());

        watcher.set_active_repo(Some("/tmp/repo-a".into()));
        assert!(watcher.is_running());
        assert_eq!(watcher.active_repo().as_deref(), Some("/tmp/repo-a"));

        // Switching to repo B releases repo A's interest cleanly.
        watcher.set_active_repo(Some("/tmp/repo-b".into()));
        assert!(watcher.is_running());
        assert_eq!(watcher.active_repo().as_deref(), Some("/tmp/repo-b"));

        // Unregistering repo A is a no-op since B is now active.
        watcher.unregister_repo("/tmp/repo-a");
        assert!(watcher.is_running());

        // Unregistering repo B stops the background thread and releases handles.
        watcher.unregister_repo("/tmp/repo-b");
        assert!(!watcher.is_running());
        assert_eq!(watcher.active_repo(), None);
    }

    #[test]
    fn rapid_append_burst_is_debounced_and_storm_coalesced() {
        let root = tempfile::tempdir().unwrap();
        let root_path = root.path().to_path_buf();
        let flushes = Arc::new(AtomicUsize::new(0));
        let flushes_clone = Arc::clone(&flushes);

        let watcher = TranscriptWatcher::with_hooks(
            Arc::new(move || vec![root_path.clone()]),
            Arc::new(move |_| {
                flushes_clone.fetch_add(1, Ordering::SeqCst);
            }),
            fast_config(),
        );

        watcher.set_active_repo(Some("/tmp/repo-storm".into()));
        // Give the native watcher a brief moment to settle registration.
        std::thread::sleep(Duration::from_millis(60));

        let file_path = root.path().join("stream.jsonl");
        let mut file = std::fs::File::create(&file_path).unwrap();
        for i in 0..300 {
            writeln!(file, "{{\"seq\":{i}}}").unwrap();
        }
        file.flush().unwrap();

        let deadline = Instant::now() + Duration::from_secs(3);
        while flushes.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
        // Wait one more quiet window to confirm no storm continues.
        std::thread::sleep(Duration::from_millis(250));

        let total = flushes.load(Ordering::SeqCst);
        assert!(
            (1..=4).contains(&total),
            "expected 300 rapid writes to coalesce into 1..=4 flushes, got {total}"
        );

        watcher.stop_all();
        assert!(!watcher.is_running());
    }

    #[test]
    fn absent_roots_do_not_fail_or_leak_threads() {
        let missing = PathBuf::from("/nonexistent/waylode-transcript-root-test");
        let watcher = TranscriptWatcher::with_hooks(
            Arc::new(move || vec![missing.clone()]),
            Arc::new(|_| {}),
            fast_config(),
        );
        watcher.set_active_repo(Some("/tmp/repo-empty".into()));
        assert!(!watcher.is_running());
        watcher.stop_all();
        assert!(!watcher.is_running());
    }

    #[test]
    fn appending_to_all_four_agent_transcripts_triggers_catch_up() {
        let serial = crate::test_support::env::env_serial();
        let claude_root = tempfile::tempdir().unwrap();
        let codex_root = tempfile::tempdir().unwrap();
        let agy_root = tempfile::tempdir().unwrap();
        let cursor_root = tempfile::tempdir().unwrap();

        let repo_dir = tempfile::tempdir().unwrap();
        let repo = crate::test_support::canonical_slash_path(repo_dir.path()).unwrap();
        let repo_str = repo.to_string_lossy().into_owned();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::trust_repo(&repo);

        let _env = crate::test_support::env::bind_env(&serial)
            .set("GITPULSE_TRANSCRIPT_ROOT", claude_root.path())
            .set("GITPULSE_CODEX_TRANSCRIPT_ROOT", codex_root.path())
            .set("WAYLODE_ANTIGRAVITY_TRANSCRIPT_ROOT", agy_root.path())
            .set("WAYLODE_CURSOR_TRANSCRIPT_ROOT", cursor_root.path());

        let roots = vec![
            claude_root.path().to_path_buf(),
            codex_root.path().to_path_buf(),
            agy_root.path().to_path_buf(),
            cursor_root.path().to_path_buf(),
        ];
        let flushes = Arc::new(AtomicUsize::new(0));
        let flushes_clone = Arc::clone(&flushes);

        let watcher = TranscriptWatcher::with_hooks(
            Arc::new(move || roots.clone()),
            Arc::new(move |repo_path: &str| {
                let _ = crate::ingest::catch_up_coalesced_fresh(repo_path);
                flushes_clone.fetch_add(1, Ordering::SeqCst);
            }),
            fast_config(),
        );

        watcher.set_active_repo(Some(repo_str.clone()));
        std::thread::sleep(Duration::from_millis(60));

        // 1) Claude transcript
        std::fs::write(
            claude_root.path().join("claude.jsonl"),
            format!(
                "{}\n",
                serde_json::json!({
                    "type": "assistant",
                    "sessionId": "cl-1",
                    "timestamp": "2026-10-03T12:00:01Z",
                    "version": "2.1.0",
                    "cwd": &repo_str,
                    "message": { "content": [
                        { "type": "tool_use", "name": "Write", "input": { "file_path": format!("{repo_str}/claude.rs") } }
                    ]}
                })
            ),
        )
        .unwrap();

        // 2) Codex transcript
        std::fs::write(
            codex_root.path().join("rollout-1.jsonl"),
            format!(
                "{}\n{}\n",
                serde_json::json!({
                    "timestamp": "2026-10-03T12:00:02Z",
                    "type": "session_meta",
                    "payload": { "id": "cx-1", "cwd": &repo_str, "cli_version": "0.149.1" }
                }),
                serde_json::json!({
                    "timestamp": "2026-10-03T12:00:03Z",
                    "type": "response_item",
                    "payload": {
                        "type": "function_call",
                        "name": "exec_command",
                        "arguments": serde_json::json!({ "cmd": "cargo check" }).to_string()
                    }
                })
            ),
        )
        .unwrap();

        // 3) Antigravity transcript
        std::fs::write(
            agy_root.path().join("agy.jsonl"),
            format!(
                "{}\n",
                serde_json::json!({
                    "type": "toolCall",
                    "schemaVersion": "1.0",
                    "conversationId": "agy-1",
                    "cwd": &repo_str,
                    "timestamp": "2026-10-03T12:00:04Z",
                    "toolCall": { "name": "write_file", "args": { "Path": format!("{repo_str}/agy.rs") } }
                })
            ),
        )
        .unwrap();

        // 4) Cursor transcript
        std::fs::write(
            cursor_root.path().join("cursor.jsonl"),
            format!(
                "{}\n",
                serde_json::json!({
                    "type": "tool_call",
                    "schema_version": 1,
                    "conversation_id": "cur-1",
                    "cwd": &repo_str,
                    "timestamp": "2026-10-03T12:00:05Z",
                    "tool_name": "Write",
                    "tool_input": { "file_path": format!("{repo_str}/cursor.ts") }
                })
            ),
        )
        .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut actors = std::collections::HashSet::new();
        while Instant::now() < deadline {
            if let Ok(rows) = crate::ledger::tail(&repo_str, 0, 50) {
                actors = rows.into_iter().filter_map(|r| r.actor_id).collect();
                if actors.contains("claude-code")
                    && actors.contains("codex")
                    && actors.contains("antigravity")
                    && actors.contains("cursor")
                {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }

        watcher.stop_all();
        assert!(!watcher.is_running());
        assert!(
            actors.contains("claude-code")
                && actors.contains("codex")
                && actors.contains("antigravity")
                && actors.contains("cursor"),
            "expected all 4 agents to be indexed via watcher, got actors={actors:?}, flushes={}",
            flushes.load(Ordering::SeqCst)
        );
    }
}
