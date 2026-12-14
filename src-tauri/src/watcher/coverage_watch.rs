//! Dedicated, bounded `notify` watcher scoped exclusively to discovered
//! coverage artifact paths and directories.
//!
//! GitPulse's main repository watcher deliberately drops events for gitignored
//! coverage files (such as `lcov.info` or `coverage/lcov.info`) in
//! [`super::filter::EventFilter`] so build/test output never triggers unrelated
//! git or storage watcher storms. This watcher runs on an independent channel
//! scoped only to paths from `specs_for` and `extra_dirs_for`, emitting
//! `coverage-artifacts-changed` without ever firing `repo-changed`.

use super::StopSignal;
use crate::analyzer::coverage::{coverage_watch_targets, CoverageWatchTargets};
use crate::analyzer::language::LanguageDetector;
use notify::{Config, Event, RecommendedWatcher, RecursiveMode, Watcher};
use serde::Serialize;
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Bounded channel capacity for raw `notify` events in the coverage watcher.
const COVERAGE_EVENT_QUEUE: usize = 256;
/// Coalescing window so multi-write report generation emits a single update.
const COVERAGE_DEBOUNCE: Duration = Duration::from_millis(200);
/// Idle recv timeout so the loop periodically checks its stop flag.
const COVERAGE_POLL_TICK: Duration = Duration::from_millis(500);
/// Maximum number of non-recursive directory watches registered per repo.
const MAX_COVERAGE_WATCH_DIRS: usize = 32;
/// Maximum artifact paths listed in a single event payload.
const MAX_REPORTED_ARTIFACTS: usize = 16;

/// Emitted when a discovered coverage artifact on disk is created or modified.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CoverageArtifactsChangedPayload {
    pub path: String,
    pub artifacts: Vec<String>,
}

/// Handle to a running coverage artifact watcher. Stopping or dropping it
/// signals the watcher thread to exit and release its native `notify` handles.
pub(crate) struct CoverageWatchHandle {
    stop: Arc<StopSignal>,
    retired: Option<std::sync::mpsc::Receiver<()>>,
}

impl CoverageWatchHandle {
    pub(crate) fn stop(&self) {
        self.stop.stop();
    }

    pub(crate) fn wait_retired(&mut self, timeout: Duration) {
        self.stop.stop();
        if let Some(rx) = self.retired.take() {
            let _ = rx.recv_timeout(timeout);
        }
    }
}

impl Drop for CoverageWatchHandle {
    fn drop(&mut self) {
        self.stop.stop();
    }
}

fn is_coverage_artifact_filename(rel: &str) -> bool {
    let lower = rel.to_ascii_lowercase();
    let file_name = lower.rsplit('/').next().unwrap_or(&lower);
    matches!(
        file_name,
        "lcov.info"
            | "coverage.info"
            | "coverage.xml"
            | "cobertura.xml"
            | "cobertura-coverage.xml"
            | "coverage.cobertura.xml"
            | "clover.xml"
            | "jacoco.xml"
            | "jacocotestreport.xml"
            | "coverage-final.json"
            | "coverage.json"
            | ".resultset.json"
            | "coverage.out"
            | "cover.out"
            | "coverage.txt"
            | ".coverage"
    ) || file_name.ends_with(".lcov")
        || file_name.ends_with(".info")
        || (file_name.contains("cov")
            && (file_name.ends_with(".xml")
                || file_name.ends_with(".json")
                || file_name.ends_with(".out")))
}

/// Returns `Some(normalized_rel)` when `abs_path` matches a coverage artifact
/// spec path or a coverage-shaped file inside one of `targets.extra_dirs`.
pub(crate) fn match_coverage_artifact_path(
    repo: &Path,
    repo_canonical: Option<&Path>,
    targets: &CoverageWatchTargets,
    abs_path: &Path,
) -> Option<String> {
    let relative = abs_path
        .strip_prefix(repo)
        .ok()
        .or_else(|| repo_canonical.and_then(|root| abs_path.strip_prefix(root).ok()))?;
    let rel_raw = relative.to_string_lossy().replace('\\', "/");
    let rel = LanguageDetector::normalize_rel_path(&rel_raw);
    if rel.is_empty() {
        return None;
    }
    if targets.spec_paths.contains(&rel) {
        return Some(rel);
    }
    if let Some((parent, _)) = rel.rsplit_once('/') {
        if targets.extra_dirs.contains(parent) && is_coverage_artifact_filename(&rel) {
            return Some(rel);
        }
    }
    None
}

/// Returns `Some(abs_dir)` if `abs_path` is a newly-created directory listed
/// in `targets.extra_dirs` so the watcher can attach a non-recursive watch.
fn match_extra_dir_creation(
    repo: &Path,
    repo_canonical: Option<&Path>,
    targets: &CoverageWatchTargets,
    abs_path: &Path,
) -> Option<PathBuf> {
    let relative = abs_path
        .strip_prefix(repo)
        .ok()
        .or_else(|| repo_canonical.and_then(|root| abs_path.strip_prefix(root).ok()))?;
    let rel_raw = relative.to_string_lossy().replace('\\', "/");
    let rel = LanguageDetector::normalize_rel_path(&rel_raw);
    if targets.extra_dirs.contains(&rel) && abs_path.is_dir() {
        return Some(abs_path.to_path_buf());
    }
    None
}

/// Starts a dedicated, bounded `notify` watcher scoped only to discovered
/// coverage artifact paths/directories for `repo_root`.
pub(crate) fn start_coverage_watch_observed<F>(
    repo_root: PathBuf,
    emit_path: String,
    on_artifacts_changed: F,
) -> Result<CoverageWatchHandle, String>
where
    F: Fn(CoverageArtifactsChangedPayload) + Send + 'static,
{
    let targets = coverage_watch_targets(&repo_root);
    let repo_canonical = std::fs::canonicalize(&repo_root).ok();

    let (tx, rx) = sync_channel::<Result<Event, notify::Error>>(COVERAGE_EVENT_QUEUE);
    let callback_tx = tx.clone();
    let mut watcher = RecommendedWatcher::new(
        move |res| {
            let _ = callback_tx.try_send(res);
        },
        Config::default(),
    )
    .map_err(|e| format!("Failed to create coverage artifact watcher: {e}"))?;

    let mut watched_dirs: HashSet<PathBuf> = HashSet::new();
    for dir in &targets.watch_dirs {
        if watched_dirs.len() >= MAX_COVERAGE_WATCH_DIRS {
            break;
        }
        if dir.is_dir() && watcher.watch(dir, RecursiveMode::NonRecursive).is_ok() {
            watched_dirs.insert(dir.clone());
        }
    }

    let stop = StopSignal::new();
    stop.arm(tx);
    let thread_stop = Arc::clone(&stop);
    let (retired_tx, retired_rx) = std::sync::mpsc::channel();

    crate::supervisor::spawn_one_of_many(
        "gitpulse-cov-watch",
        "coverage artifact watcher",
        move || {
            let mut pending: BTreeSet<String> = BTreeSet::new();
            let mut last_event: Option<Instant> = None;

            loop {
                if thread_stop.is_stopped() {
                    break;
                }
                let wait = match last_event {
                    Some(ts) => {
                        let elapsed = ts.elapsed();
                        if elapsed >= COVERAGE_DEBOUNCE {
                            if !pending.is_empty() {
                                let artifacts: Vec<String> = pending
                                    .iter()
                                    .take(MAX_REPORTED_ARTIFACTS)
                                    .cloned()
                                    .collect();
                                pending.clear();
                                on_artifacts_changed(CoverageArtifactsChangedPayload {
                                    path: emit_path.clone(),
                                    artifacts,
                                });
                            }
                            last_event = None;
                            COVERAGE_POLL_TICK
                        } else {
                            COVERAGE_DEBOUNCE.saturating_sub(elapsed)
                        }
                    }
                    None => COVERAGE_POLL_TICK,
                };

                match rx.recv_timeout(wait) {
                    Ok(Ok(event)) => {
                        if thread_stop.is_stopped() {
                            break;
                        }
                        if matches!(event.kind, notify::EventKind::Access(_)) {
                            continue;
                        }
                        for path in &event.paths {
                            if let Some(rel) = match_coverage_artifact_path(
                                &repo_root,
                                repo_canonical.as_deref(),
                                &targets,
                                path,
                            ) {
                                pending.insert(rel);
                                last_event = Some(Instant::now());
                                continue;
                            }
                            if let Some(new_dir) = match_extra_dir_creation(
                                &repo_root,
                                repo_canonical.as_deref(),
                                &targets,
                                path,
                            ) {
                                if watched_dirs.len() < MAX_COVERAGE_WATCH_DIRS
                                    && !watched_dirs.contains(&new_dir)
                                    && watcher.watch(&new_dir, RecursiveMode::NonRecursive).is_ok()
                                {
                                    watched_dirs.insert(new_dir.clone());
                                }
                                // Check if an artifact was already written inside
                                // the newly created coverage directory.
                                if let Ok(entries) = std::fs::read_dir(&new_dir) {
                                    for entry in entries.flatten().take(32) {
                                        let entry_path = entry.path();
                                        if let Some(rel) = match_coverage_artifact_path(
                                            &repo_root,
                                            repo_canonical.as_deref(),
                                            &targets,
                                            &entry_path,
                                        ) {
                                            pending.insert(rel);
                                            last_event = Some(Instant::now());
                                        }
                                    }
                                }
                            }
                        }
                    }
                    Ok(Err(error)) => {
                        log::debug!(
                            target: "watcher",
                            "coverage artifact watcher error for {emit_path}: {error}"
                        );
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }

            drop(watcher);
            let _ = retired_tx.send(());
        },
    )
    .map_err(|e| format!("Failed to spawn coverage artifact watcher thread: {e}"))?;

    Ok(CoverageWatchHandle {
        stop,
        retired: Some(retired_rx),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use crate::watcher::{start_watch_inner, unwatch, WatcherState};
    use std::process::Command;
    use tempfile::TempDir;

    fn init_git_repo(dir: &Path) {
        let run = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(dir)
                .output_locked()
                .expect("spawn git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.name", "Test"]);
        run(&["config", "user.email", "test@example.com"]);
        std::fs::write(dir.join(".gitignore"), "lcov.info\ncoverage/\n").unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/lib.rs"), "pub fn a() {}\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "init"]);
    }

    #[test]
    fn matches_spec_and_extra_dir_artifacts_and_ignores_source_files() {
        let dir = TempDir::new().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        init_git_repo(&repo);
        let targets = coverage_watch_targets(&repo);

        assert_eq!(
            match_coverage_artifact_path(&repo, Some(&repo), &targets, &repo.join("lcov.info")),
            Some("lcov.info".to_string())
        );
        assert_eq!(
            match_coverage_artifact_path(
                &repo,
                Some(&repo),
                &targets,
                &repo.join("coverage/lcov.info")
            ),
            Some("coverage/lcov.info".to_string())
        );
        assert_eq!(
            match_coverage_artifact_path(&repo, Some(&repo), &targets, &repo.join("src/lib.rs")),
            None
        );
        assert_eq!(
            match_coverage_artifact_path(&repo, Some(&repo), &targets, &repo.join("README.md")),
            None
        );
    }

    #[test]
    fn gitignored_lcov_triggers_coverage_watcher_without_firing_repo_changed() {
        let dir = TempDir::new().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        init_git_repo(&repo);

        std::fs::create_dir_all(repo.join("coverage")).unwrap();

        let (cov_tx, cov_rx) = std::sync::mpsc::channel();
        let mut cov_handle = start_coverage_watch_observed(
            repo.clone(),
            repo.to_string_lossy().into_owned(),
            move |payload| {
                let _ = cov_tx.send(payload);
            },
        )
        .expect("start coverage watcher");

        let state = WatcherState::default();
        let (repo_tx, repo_rx) = std::sync::mpsc::channel();
        let key = start_watch_inner(
            &state,
            repo.to_string_lossy().into_owned(),
            move |payload| {
                let _ = repo_tx.send(payload);
            },
        )
        .expect("start repo watcher");

        // Write a gitignored coverage/lcov.info inside the ignored coverage directory.
        std::fs::write(
            repo.join("coverage/lcov.info"),
            "SF:src/lib.rs\nDA:1,1\nend_of_record\n",
        )
        .unwrap();

        let received = cov_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("coverage-artifacts-changed should fire for gitignored coverage/lcov.info");
        assert_eq!(received.path, key);
        assert!(received.artifacts.iter().any(|a| a == "coverage/lcov.info"));

        // The main repo watcher must NOT emit repo-changed for gitignored coverage/lcov.info.
        assert!(
            repo_rx.recv_timeout(Duration::from_millis(750)).is_err(),
            "writing gitignored coverage/lcov.info must not trigger repo-changed"
        );

        cov_handle.wait_retired(Duration::from_secs(2));
        unwatch(&state, key).expect("unwatch repo");
    }
}
