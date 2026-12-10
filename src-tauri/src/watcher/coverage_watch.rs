//! Dedicated coverage artifact watcher.
//!
//! Monitors only the specific coverage artifact parent directories and expected
//! filenames returned by [`crate::analyzer::coverage::CoverageScanner::watch_targets`].
//! Events flow directly to a dedicated `coverage-artifact-changed` Tauri event
//! with artifact paths and SHA-256 content hashes, completely bypassing the
//! worktree [`super::filter::EventFilter`] queue (which drops gitignored outputs
//! like `lcov.info`) and frontend `COST_FLOOR` throttling.
//!
//! Watch descriptors are bounded by [`super::MAX_WATCHES`], registered with
//! [`RecursiveMode::NonRecursive`] (no recursive full-repo watches on Linux or
//! Windows), and released cleanly when a repository closes or stops watching.

use super::{lexical_normalizations, watch_lookup_keys, StopSignal, MAX_WATCHES};
use crate::analyzer::coverage::{
    is_known_coverage_artifact_filename, CoverageScanner, CoverageWatchTargets,
};
use crate::ipc_error::CommandError;
use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
#[cfg(feature = "gui")]
use tauri::{AppHandle, Emitter};

/// Event name emitted whenever one or more expected coverage artifacts change.
pub const COVERAGE_ARTIFACT_CHANGED_EVENT: &str = "coverage-artifact-changed";

/// Short settle window so rapid multi-chunk writes coalesce while staying well
/// under the 2-second delivery target.
const SETTLE_WINDOW: Duration = Duration::from_millis(250);
const POLL_HEARTBEAT: Duration = Duration::from_millis(250);
/// Cap on how many bytes we hash for a single artifact (matches scanner cap).
const MAX_HASH_BYTES: usize = 8 * 1024 * 1024;
/// Bounded queue between native OS callback and the settle loop.
const COVERAGE_EVENT_QUEUE_CAPACITY: usize = 512;

/// One coverage artifact path and its SHA-256 content hash.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageArtifactHash {
    pub path: String,
    pub hash: String,
}

/// Payload emitted on [`COVERAGE_ARTIFACT_CHANGED_EVENT`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageArtifactChangedPayload {
    pub repo_path: String,
    pub artifacts: Vec<CoverageArtifactHash>,
}

type EmitCallback = Arc<dyn Fn(CoverageArtifactChangedPayload) + Send + Sync>;

struct CoverageWatchSession {
    stop: Arc<StopSignal>,
    retired: Option<Receiver<()>>,
    aliases: Vec<String>,
}

impl Drop for CoverageWatchSession {
    fn drop(&mut self) {
        self.stop.stop();
    }
}

/// Manages dedicated coverage artifact watchers across open repositories.
#[derive(Clone, Default)]
pub struct CoverageWatcherState {
    sessions: Arc<Mutex<HashMap<String, CoverageWatchSession>>>,
}

impl CoverageWatcherState {
    /// Number of currently active coverage artifact watch sessions.
    pub fn watch_count(&self) -> usize {
        crate::supervisor::lock_or_recover(&self.sessions).len()
    }

    /// Starts watching resolved coverage artifact paths for `repo_path` and
    /// emits [`COVERAGE_ARTIFACT_CHANGED_EVENT`] through `app`.
    #[cfg(feature = "gui")]
    pub fn start_watch(&self, app: AppHandle, repo_path: String) -> Result<(), CommandError> {
        let emit: EmitCallback = Arc::new(move |payload| {
            let _ = app.emit(COVERAGE_ARTIFACT_CHANGED_EVENT, payload);
        });
        self.start_watch_with_emitter(repo_path, emit)
    }

    /// Starts watching resolved coverage artifact paths for `repo_path` using
    /// a custom emission callback (used by both GUI and headless unit tests).
    pub fn start_watch_with_emitter(
        &self,
        repo_path: String,
        emit: EmitCallback,
    ) -> Result<(), CommandError> {
        let targets = CoverageScanner::watch_targets(&repo_path)?;
        let canonical = targets.repo_root.to_string_lossy().into_owned();

        let mut aliases = vec![canonical.clone()];
        if repo_path != canonical {
            aliases.push(repo_path.clone());
        }
        for norm in lexical_normalizations(&repo_path) {
            if !aliases.contains(&norm) {
                aliases.push(norm);
            }
        }

        // Check existing session or MAX_WATCHES capacity.
        {
            let guard = crate::supervisor::lock_or_recover(&self.sessions);
            if guard.contains_key(&canonical) {
                return Ok(());
            }
            if guard.len() >= MAX_WATCHES {
                return Err(
                    format!("Too many watched coverage repositories (max {MAX_WATCHES})").into(),
                );
            }
        }

        let stop = StopSignal::new();
        let (event_tx, event_rx) =
            mpsc::sync_channel::<Result<Event, notify::Error>>(COVERAGE_EVENT_QUEUE_CAPACITY);
        stop.arm(event_tx.clone());

        let mut watcher = RecommendedWatcher::new(
            move |res: Result<Event, notify::Error>| {
                let _ = event_tx.try_send(res);
            },
            Config::default(),
        )
        .map_err(|e| CommandError::from(format!("Failed to start coverage watcher: {e}")))?;

        let mut watched_dirs: HashSet<PathBuf> = HashSet::new();
        register_existing_target_dirs(&mut watcher, &targets, &mut watched_dirs);

        let initial_hashes = snapshot_artifact_hashes(&targets);
        let (retired_tx, retired_rx) = mpsc::channel();
        let thread_stop = Arc::clone(&stop);
        let thread_repo = canonical.clone();

        std::thread::Builder::new()
            .name("waylode-cov-watch".into())
            .spawn(move || {
                run_coverage_watch_loop(
                    watcher,
                    targets,
                    watched_dirs,
                    initial_hashes,
                    event_rx,
                    thread_stop,
                    thread_repo,
                    emit,
                );
                let _ = retired_tx.send(());
            })
            .map_err(|e| {
                CommandError::from(format!("Failed to spawn coverage watch thread: {e}"))
            })?;

        let session = CoverageWatchSession {
            stop,
            retired: Some(retired_rx),
            aliases,
        };

        let mut guard = crate::supervisor::lock_or_recover(&self.sessions);
        if guard.contains_key(&canonical) {
            // Lost a concurrent race; drop the redundant session cleanly.
            drop(session);
            return Ok(());
        }
        if guard.len() >= MAX_WATCHES {
            drop(session);
            return Err(
                format!("Too many watched coverage repositories (max {MAX_WATCHES})").into(),
            );
        }
        guard.insert(canonical, session);
        Ok(())
    }

    /// Stops watching coverage artifacts for `repo_path` and releases all OS
    /// watch descriptors for that repository.
    pub fn stop_watch(&self, repo_path: &str) -> Result<(), String> {
        let keys = watch_lookup_keys(repo_path);
        let lexical = lexical_normalizations(repo_path);
        let mut retired = Vec::new();
        {
            let mut guard = crate::supervisor::lock_or_recover(&self.sessions);
            for key in keys {
                if let Some(session) = guard.remove(&key) {
                    retired.push(session);
                }
            }
            let stale: Vec<String> = guard
                .iter()
                .filter(|(key, session)| {
                    lexical.iter().any(|cand| {
                        *key == cand || session.aliases.iter().any(|alias| alias == cand)
                    })
                })
                .map(|(key, _)| key.clone())
                .collect();
            for key in stale {
                if let Some(session) = guard.remove(&key) {
                    retired.push(session);
                }
            }
        }
        retire_coverage_sessions(retired);
        Ok(())
    }

    /// Stops every active coverage artifact watcher and releases all handles.
    pub fn stop_all(&self) {
        let retired: Vec<CoverageWatchSession> = {
            let mut guard = crate::supervisor::lock_or_recover(&self.sessions);
            guard.drain().map(|(_, session)| session).collect()
        };
        retire_coverage_sessions(retired);
    }
}

fn retire_coverage_sessions(mut sessions: Vec<CoverageWatchSession>) {
    for session in &sessions {
        session.stop.stop();
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    for session in &mut sessions {
        if let Some(rx) = session.retired.take() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let _ = rx.recv_timeout(remaining);
        }
    }
}

/// Registers non-recursive watches on every existing target directory, plus the
/// nearest existing ancestor (still non-recursive) for target directories that
/// do not yet exist so their creation can be noticed and watched immediately.
fn register_existing_target_dirs(
    watcher: &mut RecommendedWatcher,
    targets: &CoverageWatchTargets,
    watched_dirs: &mut HashSet<PathBuf>,
) {
    for dir in &targets.directories {
        if dir.is_dir() {
            watch_dir_non_recursive(watcher, dir, watched_dirs);
            continue;
        }
        // Directory does not exist yet (e.g. `coverage/` before first test run).
        // Watch its nearest existing ancestor inside the repo non-recursively.
        let mut cursor = dir.parent();
        while let Some(ancestor) = cursor {
            if !ancestor.starts_with(&targets.repo_root) {
                break;
            }
            if ancestor.is_dir() {
                watch_dir_non_recursive(watcher, ancestor, watched_dirs);
                break;
            }
            cursor = ancestor.parent();
        }
    }
}

fn watch_dir_non_recursive(
    watcher: &mut RecommendedWatcher,
    dir: &Path,
    watched_dirs: &mut HashSet<PathBuf>,
) {
    if watched_dirs.contains(dir) {
        return;
    }
    if watcher.watch(dir, RecursiveMode::NonRecursive).is_ok() {
        watched_dirs.insert(dir.to_path_buf());
    }
}

#[allow(clippy::too_many_arguments)]
fn run_coverage_watch_loop(
    mut watcher: RecommendedWatcher,
    targets: CoverageWatchTargets,
    mut watched_dirs: HashSet<PathBuf>,
    mut last_hashes: BTreeMap<String, String>,
    event_rx: Receiver<Result<Event, notify::Error>>,
    stop: Arc<StopSignal>,
    repo_path: String,
    emit: EmitCallback,
) {
    let mut dirty_since: Option<Instant> = None;

    while !stop.is_stopped() {
        let timeout = match dirty_since {
            Some(since) => SETTLE_WINDOW.saturating_sub(since.elapsed()),
            None => POLL_HEARTBEAT,
        };

        match event_rx.recv_timeout(timeout) {
            Ok(Ok(event)) => {
                if stop.is_stopped() {
                    break;
                }
                if matches!(event.kind, EventKind::Other) && event.paths.is_empty() {
                    continue;
                }
                // Check if any newly created directory is one of our target dirs
                // (or an intermediate parent of one) and register it non-recursively.
                let mut relevant = false;
                for path in &event.paths {
                    if is_relevant_target_dir_or_ancestor(path, &targets) {
                        register_existing_target_dirs(&mut watcher, &targets, &mut watched_dirs);
                        relevant = true;
                    }
                    if is_relevant_artifact_path(path, &targets) {
                        relevant = true;
                    }
                }
                if relevant && dirty_since.is_none() {
                    dirty_since = Some(Instant::now());
                }
            }
            Ok(Err(_)) => {
                // Backend error: re-check hashes after settle window just in case.
                if dirty_since.is_none() {
                    dirty_since = Some(Instant::now());
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }

        if let Some(since) = dirty_since {
            if since.elapsed() >= SETTLE_WINDOW {
                dirty_since = None;
                // Re-register any target dirs that appeared during the burst.
                register_existing_target_dirs(&mut watcher, &targets, &mut watched_dirs);
                let current_hashes = snapshot_artifact_hashes(&targets);
                if current_hashes != last_hashes {
                    let changed = diff_artifact_hashes(&last_hashes, &current_hashes);
                    last_hashes = current_hashes;
                    if !changed.is_empty() {
                        emit(CoverageArtifactChangedPayload {
                            repo_path: repo_path.clone(),
                            artifacts: changed,
                        });
                    }
                }
            }
        }
    }

    // Explicitly drop watcher before signalling retirement so OS handles are
    // guaranteed released when `stop_watch` returns.
    drop(watcher);
}

fn is_relevant_target_dir_or_ancestor(path: &Path, targets: &CoverageWatchTargets) -> bool {
    targets
        .directories
        .iter()
        .any(|target_dir| target_dir == path || target_dir.starts_with(path))
}

fn is_relevant_artifact_path(path: &Path, targets: &CoverageWatchTargets) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if !targets.filenames.contains(name) && !is_known_coverage_artifact_filename(name) {
        return false;
    }
    let Some(parent) = path.parent() else {
        return false;
    };
    targets.directories.iter().any(|dir| dir == parent)
}

/// Computes SHA-256 content hashes for all currently present expected coverage
/// artifacts in `targets`.
fn snapshot_artifact_hashes(targets: &CoverageWatchTargets) -> BTreeMap<String, String> {
    let mut hashes = BTreeMap::new();
    let mut checked_paths: HashSet<PathBuf> = HashSet::new();

    for rel in &targets.relative_paths {
        let abs = targets.repo_root.join(rel);
        if checked_paths.insert(abs.clone()) {
            if let Some(hash) = hash_file_bounded(&abs) {
                hashes.insert(rel.clone(), hash);
            }
        }
    }

    // Also probe existing target directories for recognized dynamically named
    // artifact files (e.g. `coverage/app.lcov`).
    for dir in &targets.directories {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.filter_map(|e| e.ok()).take(64) {
            let abs = entry.path();
            if !abs.is_file() || !checked_paths.insert(abs.clone()) {
                continue;
            }
            let Some(name) = abs.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !targets.filenames.contains(name) && !is_known_coverage_artifact_filename(name) {
                continue;
            }
            let Ok(rel) = abs.strip_prefix(&targets.repo_root) else {
                continue;
            };
            if let Some(hash) = hash_file_bounded(&abs) {
                hashes.insert(rel.to_string_lossy().replace('\\', "/"), hash);
            }
        }
    }

    hashes
}

fn diff_artifact_hashes(
    previous: &BTreeMap<String, String>,
    current: &BTreeMap<String, String>,
) -> Vec<CoverageArtifactHash> {
    let mut changed = Vec::new();
    for (path, hash) in current {
        if previous.get(path) != Some(hash) {
            changed.push(CoverageArtifactHash {
                path: path.clone(),
                hash: hash.clone(),
            });
        }
    }
    // Also report removed artifacts with an empty hash so the UI can rescan.
    for path in previous.keys() {
        if !current.contains_key(path) {
            changed.push(CoverageArtifactHash {
                path: path.clone(),
                hash: String::new(),
            });
        }
    }
    changed
}

fn hash_file_bounded(path: &Path) -> Option<String> {
    let bytes = crate::fs_entry::read_bounded_nofollow(path, MAX_HASH_BYTES).ok()?;
    let digest = Sha256::digest(&bytes);
    Some(format!("{digest:x}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use tempfile::TempDir;

    fn init_git_repo_with_js_file() -> TempDir {
        let dir = TempDir::new().expect("tempdir");
        let run = |args: &[&str]| {
            let out = Command::new("git")
                .current_dir(dir.path())
                .args(args)
                .output()
                .expect("git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/index.ts"), "export const x = 1;\n").unwrap();
        std::fs::write(dir.path().join(".gitignore"), "coverage/\nlcov.info\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "init"]);
        dir
    }

    #[test]
    fn gitignored_artifact_write_emits_event_with_hash_within_two_seconds() {
        let repo = init_git_repo_with_js_file();
        let state = CoverageWatcherState::default();
        let (tx, rx) = mpsc::channel();
        let emitter: EmitCallback = Arc::new(move |payload| {
            let _ = tx.send(payload);
        });

        let repo_str = repo.path().to_string_lossy().into_owned();
        state
            .start_watch_with_emitter(repo_str.clone(), emitter)
            .expect("start coverage watch");
        assert_eq!(state.watch_count(), 1);

        // Write a gitignored coverage artifact in a newly created `coverage/` directory.
        std::fs::create_dir_all(repo.path().join("coverage")).unwrap();
        let lcov_content = "SF:src/index.ts\nDA:1,1\nLF:1\nLH:1\nend_of_record\n";
        std::fs::write(repo.path().join("coverage/lcov.info"), lcov_content).unwrap();

        let payload = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("coverage-artifact-changed event within 2 seconds");
        assert!(
            payload
                .artifacts
                .iter()
                .any(|a| a.path == "coverage/lcov.info" && !a.hash.is_empty()),
            "expected coverage/lcov.info hash in payload: {:?}",
            payload.artifacts
        );

        // Identical rewrite must not emit a duplicate event.
        std::fs::write(repo.path().join("coverage/lcov.info"), lcov_content).unwrap();
        assert!(
            rx.recv_timeout(Duration::from_millis(600)).is_err(),
            "identical content should not re-emit"
        );

        // Clean teardown releases watch slot.
        state.stop_watch(&repo_str).expect("stop watch");
        assert_eq!(state.watch_count(), 0);
    }

    #[test]
    fn enforces_max_watches_and_releases_on_stop() {
        let state = CoverageWatcherState::default();
        {
            let mut guard = crate::supervisor::lock_or_recover(&state.sessions);
            for i in 0..MAX_WATCHES {
                guard.insert(
                    format!("/fake/repo/{i}"),
                    CoverageWatchSession {
                        stop: StopSignal::new(),
                        retired: None,
                        aliases: vec![format!("/fake/repo/{i}")],
                    },
                );
            }
        }
        assert_eq!(state.watch_count(), MAX_WATCHES);

        let repo = init_git_repo_with_js_file();
        let err = state
            .start_watch_with_emitter(repo.path().to_string_lossy().into_owned(), Arc::new(|_| {}))
            .expect_err("must reject when MAX_WATCHES is reached");
        assert!(err
            .to_string()
            .contains("Too many watched coverage repositories"));

        state.stop_watch("/fake/repo/0").expect("stop one");
        assert_eq!(state.watch_count(), MAX_WATCHES - 1);
        state.stop_all();
        assert_eq!(state.watch_count(), 0);
    }
}
