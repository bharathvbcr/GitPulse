// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Tells the UI when a coverage report is written.
//!
//! Reports are nearly always gitignored, and [`super::filter::EventFilter`]
//! drops ignored build output so a test run cannot start a refresh storm. So a
//! rewritten `lcov.info` reached nobody. This watches only the directories the
//! coverage scanner reads reports from, and emits `coverage-artifacts-changed`
//! instead of `repo-changed`.
//!
//! A watch starts with the first coverage scan of a repository a tab watches:
//! that scan already knows where the reports are, and a repository nobody
//! measured has no report to refresh. A tab's first scan can end before its
//! watch is registered; [`resume`] then starts from what that scan found. It
//! ends with the tab's watch.
//!
//! An event only means "look again". What changed is decided by comparing
//! size and modification time, so a dropped event, a directory deleted and
//! recreated by the test tool, and an unrelated file beside a report all come
//! out right.
//!
//! Bounds: one native stream per repository, counted in the combined budget
//! ([`super::WatcherState::coverage_stream_count`]); at most
//! [`MAX_WATCHED_DIRS`] directories, none recursive, and on Linux each one
//! reserved from the shared descriptor budget. Without a descriptor left the
//! directory goes unwatched and **Rescan** still reads it.

use super::linux_budget::LinuxInotifyBudget;
use super::{watch_lookup_keys, StopSignal, WatcherState, MAX_WATCHES};
use crate::analyzer::coverage::{ArtifactLocations, ArtifactStamps};
use crate::supervisor::lock_or_recover;
use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::Serialize;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
#[cfg(feature = "gui")]
use tauri::{AppHandle, Emitter};

/// Directories watched for one repository.
const MAX_WATCHED_DIRS: usize = 32;
/// Artifact paths named in one event.
const MAX_REPORTED_ARTIFACTS: usize = 16;
/// Events only wake the loop, so a full queue loses nothing.
const EVENT_QUEUE: usize = 16;
/// A report is written in pieces; look once it has been quiet this long.
const QUIET: Duration = Duration::from_millis(300);
/// The longest continuous writes may put a look off.
const MAX_WAIT: Duration = Duration::from_secs(2);

/// Coverage reports of a watched repository were created or rewritten.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CoverageArtifactsChangedPayload {
    /// The canonical path the repository is watched under.
    pub path: String,
    /// Repo-relative, sorted; at most [`MAX_REPORTED_ARTIFACTS`].
    pub artifacts: Vec<String>,
}

/// Where the last scan of each repository no tab watched found its reports, by
/// canonical path. At most [`MAX_WATCHES`].
pub(crate) type WaitingLocations = Arc<Mutex<HashMap<String, ArtifactLocations>>>;

/// A running coverage artifact watch. Dropping it stops the watch.
pub(crate) struct CoverageWatch {
    stop: Arc<StopSignal>,
    wake: SyncSender<Result<Event, notify::Error>>,
    locations: Arc<Mutex<Option<ArtifactLocations>>>,
    retired: Receiver<()>,
}

impl CoverageWatch {
    pub(crate) fn stop(&self) {
        self.stop.stop();
    }

    /// Waits until the loop has released its native handles.
    pub(crate) fn retired_by(self, deadline: Instant) -> Result<(), String> {
        self.stop();
        self.retired
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|error| format!("Coverage watcher retirement was not acknowledged: {error}"))
    }

    /// Where a later scan found the reports to be.
    fn relocate(&self, locations: ArtifactLocations) {
        *lock_or_recover(&self.locations) = Some(locations);
        let _ = self.wake.try_send(Ok(Event::new(EventKind::Other)));
    }
}

impl Drop for CoverageWatch {
    fn drop(&mut self) {
        self.stop.stop();
    }
}

/// Starts the watch a scan asked for before the tab watch on `key` existed.
#[cfg(feature = "gui")]
pub(crate) fn resume(app: &AppHandle, state: &WatcherState, key: &str) {
    if let Some(locations) = take_waiting(state, key) {
        follow(app, state, key, locations);
    }
}

fn take_waiting(state: &WatcherState, key: &str) -> Option<ArtifactLocations> {
    lock_or_recover(&state.coverage_waiting).remove(key)
}

/// Watches the reports of `repo_path` at `locations`, when a tab watches that
/// repository; otherwise there is nobody to tell yet.
#[cfg(feature = "gui")]
pub(crate) fn follow(
    app: &AppHandle,
    state: &WatcherState,
    repo_path: &str,
    locations: ArtifactLocations,
) {
    let app = app.clone();
    follow_with(
        state,
        repo_path,
        locations,
        LinuxInotifyBudget::global(),
        move |payload| {
            if let Err(e) = app.emit("coverage-artifacts-changed", &payload) {
                log::warn!(target: "watcher", "coverage-artifacts-changed emit failed for {}: {e}", payload.path);
            }
        },
    );
}

fn follow_with(
    state: &WatcherState,
    repo_path: &str,
    locations: ArtifactLocations,
    budget: &Arc<LinuxInotifyBudget>,
    on_change: impl Fn(CoverageArtifactsChangedPayload) + Send + 'static,
) {
    if locations == ArtifactLocations::default() {
        return;
    }
    let keys = watch_lookup_keys(repo_path);
    let key = {
        let Ok(guard) = state.lock_sessions() else {
            return;
        };
        let Some(key) = keys.iter().find(|key| guard.contains_key(*key)).cloned() else {
            // Still under the sessions lock: a tab watch inserted after this
            // finds the entry when it resumes. The canonical spelling is last.
            if let Some(key) = keys.last() {
                let mut waiting = lock_or_recover(&state.coverage_waiting);
                if waiting.len() >= MAX_WATCHES {
                    waiting.clear();
                }
                waiting.insert(key.clone(), locations);
            }
            return;
        };
        if let Some(running) = guard.get(&key).and_then(|s| s.coverage.as_ref()) {
            running.relocate(locations);
            return;
        }
        key
    };
    // Outside the sessions lock: this creates a native watcher.
    match start(key.clone(), locations, Arc::clone(budget), on_change) {
        Ok(watch) => {
            let Ok(mut guard) = state.lock_sessions() else {
                return;
            };
            // The tab may have closed, or another scan started one first; the
            // watch not kept stops as it drops.
            if let Some(session) = guard.get_mut(&key) {
                if session.coverage.is_none() {
                    session.coverage = Some(watch);
                }
            }
        }
        Err(error) => {
            log::debug!(target: "watcher", "coverage reports of {key} are not watched: {error}");
        }
    }
}

fn start(
    key: String,
    locations: ArtifactLocations,
    budget: Arc<LinuxInotifyBudget>,
    on_change: impl Fn(CoverageArtifactsChangedPayload) + Send + 'static,
) -> Result<CoverageWatch, String> {
    let (tx, rx) = sync_channel(EVENT_QUEUE);
    let events = tx.clone();
    let watcher = RecommendedWatcher::new(
        move |event: Result<Event, notify::Error>| {
            // Reading a report is not writing one, and this loop reads.
            if !matches!(&event, Ok(event) if matches!(event.kind, EventKind::Access(_))) {
                let _ = events.try_send(event);
            }
        },
        Config::default(),
    )
    .map_err(|e| e.to_string())?;

    let stop = StopSignal::new();
    stop.arm(tx.clone());
    let slot = Arc::new(Mutex::new(Some(locations)));
    let (retired_tx, retired) = std::sync::mpsc::channel();
    let watch = CoverageWatch {
        stop: Arc::clone(&stop),
        wake: tx,
        locations: Arc::clone(&slot),
        retired,
    };
    crate::supervisor::spawn_one_of_many(
        "gitpulse-cov-watch",
        "coverage report watcher",
        move || {
            let mut dirs = WatchedDirs {
                root: PathBuf::from(&key),
                watcher,
                watched: BTreeSet::new(),
                budget,
            };
            run(&key, &mut dirs, &stop, &slot, &rx, on_change);
            drop(dirs);
            let _ = retired_tx.send(());
        },
    )
    .map_err(|e| e.to_string())?;
    Ok(watch)
}

fn run(
    key: &str,
    dirs: &mut WatchedDirs,
    stop: &StopSignal,
    slot: &Mutex<Option<ArtifactLocations>>,
    rx: &Receiver<Result<Event, notify::Error>>,
    on_change: impl Fn(CoverageArtifactsChangedPayload),
) {
    let mut locations = ArtifactLocations::default();
    let mut known = ArtifactStamps::new();
    while !stop.is_stopped() {
        if let Some(mut next) = lock_or_recover(slot).take() {
            // What the scan saw is not news. What this loop already knows is
            // at least as recent.
            for (path, stamp) in std::mem::take(&mut next.seen) {
                known.entry(path).or_insert(stamp);
            }
            locations = next;
        }
        // Watch first, then look: a write in between is seen by the look, and
        // one after it by the watch.
        dirs.sync(&locations);
        let now = locations.stamps(&dirs.root, dirs.watched.iter().map(String::as_str));
        let artifacts: Vec<String> = now
            .iter()
            .filter(|(path, stamp)| known.get(*path) != Some(stamp))
            .map(|(path, _)| path.clone())
            .take(MAX_REPORTED_ARTIFACTS)
            .collect();
        // A deleted report is not announced: test tools clear their output
        // folder first, and the numbers on screen stay until new ones exist.
        known = now;
        if !artifacts.is_empty() && !stop.is_stopped() {
            on_change(CoverageArtifactsChangedPayload {
                path: key.to_string(),
                artifacts,
            });
        }
        if !wait_for_quiet(stop, rx) {
            return;
        }
    }
}

/// Blocks until something happened and then settled. `false` ends the loop.
fn wait_for_quiet(stop: &StopSignal, rx: &Receiver<Result<Event, notify::Error>>) -> bool {
    if rx.recv().is_err() {
        return false;
    }
    let latest = Instant::now() + MAX_WAIT;
    while !stop.is_stopped() {
        let wait = QUIET.min(latest.saturating_duration_since(Instant::now()));
        match rx.recv_timeout(wait) {
            Ok(_) if !wait.is_zero() => {}
            Ok(_) | Err(RecvTimeoutError::Timeout) => return true,
            Err(RecvTimeoutError::Disconnected) => return false,
        }
    }
    false
}

/// The directories registered with the native watcher.
struct WatchedDirs {
    root: PathBuf,
    watcher: RecommendedWatcher,
    /// Repo-relative; `""` is the root.
    watched: BTreeSet<String>,
    budget: Arc<LinuxInotifyBudget>,
}

impl WatchedDirs {
    /// Registers the directories of `locations` that exist, with every
    /// directory above them, so one that is created later is noticed.
    fn sync(&mut self, locations: &ArtifactLocations) {
        let wanted = wanted_dirs(&self.root, locations);
        let gone: Vec<String> = self.watched.difference(&wanted).cloned().collect();
        for dir in gone {
            let _ = self.watcher.unwatch(&self.root.join(&dir));
            self.watched.remove(&dir);
            self.release(1);
        }
        for dir in wanted {
            let path = self.root.join(&dir);
            if self.watched.contains(&dir) {
                // The directory may have been deleted and made again since. An
                // inotify watch and a Windows handle follow the old one; an
                // FSEvents stream follows the path.
                if cfg!(target_os = "macos") {
                    continue;
                }
                if cfg!(windows) {
                    let _ = self.watcher.unwatch(&path);
                }
            } else if !self.reserve() {
                continue;
            }
            if self
                .watcher
                .watch(&path, RecursiveMode::NonRecursive)
                .is_ok()
            {
                self.watched.insert(dir);
            } else {
                self.watched.remove(&dir);
                self.release(1);
            }
        }
    }

    fn reserve(&self) -> bool {
        !cfg!(target_os = "linux") || self.budget.try_reserve(1)
    }

    fn release(&self, count: usize) {
        if cfg!(target_os = "linux") {
            self.budget.release(count);
        }
    }
}

impl Drop for WatchedDirs {
    fn drop(&mut self) {
        self.release(self.watched.len());
    }
}

/// The at most [`MAX_WATCHED_DIRS`] directories to watch. Those of nested
/// packages get the places the others leave, one package after another: taken
/// nearest the root first, many packages would fill every place with folders
/// that hold no report.
fn wanted_dirs(root: &Path, locations: &ArtifactLocations) -> BTreeSet<String> {
    let others = locations
        .dirs()
        .filter(|dir| !locations.packages.contains(*dir));
    let mut wanted = existing_dirs(root, others);
    for dir in locations.packages.iter().map(String::as_str) {
        let way = existing_dirs(root, std::iter::once(dir));
        if wanted.union(&way).count() > MAX_WATCHED_DIRS {
            break;
        }
        wanted.extend(way);
    }
    wanted
}

/// The real directories on the way to each of `dirs`, nearest the root first
/// up to [`MAX_WATCHED_DIRS`]. A symlink ends the way: what it points at may
/// lie outside the repository.
fn existing_dirs<'a>(root: &Path, dirs: impl Iterator<Item = &'a str>) -> BTreeSet<String> {
    let mut found = BTreeSet::from([(0usize, String::new())]);
    for dir in dirs.filter(|dir| !dir.is_empty()) {
        let ends = dir
            .match_indices('/')
            .map(|(at, _)| at)
            .chain([dir.len()])
            .enumerate();
        for (depth, end) in ends {
            let step = (depth + 1, dir[..end].to_string());
            if found.contains(&step) {
                continue;
            }
            let real = std::fs::symlink_metadata(root.join(&step.1)).is_ok_and(|m| m.is_dir());
            if !real {
                break;
            }
            found.insert(step);
        }
    }
    found
        .into_iter()
        .take(MAX_WATCHED_DIRS)
        .map(|(_, dir)| dir)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analyzer::CoverageScanner;
    use crate::test_support::git_in;
    use crate::watcher::{start_watch_inner, unwatch};
    use std::sync::mpsc::channel;
    use tempfile::TempDir;

    const REPORT: &str = "SF:src/lib.rs\nDA:1,1\nend_of_record\n";

    fn write(root: &Path, rel: &str, content: &str) {
        let path = root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn rust_repo() -> (TempDir, PathBuf) {
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        git_in(&root, &["init", "-q", "-b", "main"]);
        write(&root, ".gitignore", "lcov.info\ncoverage/\n");
        write(&root, "src/lib.rs", "pub fn a() {}\n");
        git_in(&root, &["add", "."]);
        git_in(&root, &["commit", "-q", "-m", "init"]);
        (dir, root)
    }

    fn locations(root: &Path) -> ArtifactLocations {
        CoverageScanner::scan_for_watch(root.to_str().unwrap())
            .expect("scan")
            .1
    }

    /// Writes `rel` with growing content until the watch names it, so the test
    /// does not depend on how soon the native watch is registered.
    fn write_until_named(
        root: &Path,
        rel: &str,
        rx: &Receiver<CoverageArtifactsChangedPayload>,
    ) -> CoverageArtifactsChangedPayload {
        for round in 1..=20 {
            write(root, rel, &REPORT.repeat(round));
            if let Ok(payload) = rx.recv_timeout(Duration::from_secs(1)) {
                return payload;
            }
        }
        panic!("{rel} was never announced");
    }

    #[test]
    fn an_ignored_report_is_announced_without_repo_changed() {
        let (_dir, root) = rust_repo();
        write(&root, "coverage/index.html", "an earlier run");
        let state = WatcherState::default();
        let path = root.to_string_lossy().into_owned();
        let budget = Arc::new(LinuxInotifyBudget::new(64));
        let (tx, rx) = channel();

        // No tab watches it yet: nobody to tell, but the locations are kept.
        follow_with(&state, &path, locations(&root), &budget, |_| {});
        assert_eq!(state.coverage_stream_count(), 0);

        let (repo_tx, repo_rx) = channel();
        let key = start_watch_inner(&state, path.clone(), move |p| {
            let _ = repo_tx.send(p);
        })
        .expect("watch");
        let kept = take_waiting(&state, &key).expect("the early scan's locations");
        assert_eq!(kept, locations(&root));
        assert!(take_waiting(&state, &key).is_none());
        follow_with(&state, &path, kept, &budget, move |p| {
            let _ = tx.send(p);
        });
        assert_eq!(state.coverage_stream_count(), 1);

        let payload = write_until_named(&root, "coverage/lcov.info", &rx);
        assert_eq!(payload.path, key);
        assert_eq!(payload.artifacts, vec!["coverage/lcov.info"]);
        assert!(
            repo_rx.recv_timeout(Duration::from_millis(750)).is_err(),
            "an ignored report must not reach repo-changed"
        );

        // Test tools delete their output folder and make it again.
        std::fs::remove_dir_all(root.join("coverage")).unwrap();
        while rx.recv_timeout(Duration::from_secs(1)).is_ok() {}
        let payload = write_until_named(&root, "coverage/lcov.info", &rx);
        assert_eq!(payload.artifacts, vec!["coverage/lcov.info"]);

        unwatch(&state, key).expect("unwatch");
        assert_eq!(budget.used(), 0, "every descriptor is given back");
        assert_eq!(state.coverage_stream_count(), 0);
    }

    #[test]
    fn a_report_the_scan_already_read_is_not_news() {
        let (_dir, root) = rust_repo();
        write(&root, "lcov.info", REPORT);
        let found = locations(&root);
        let (tx, rx) = channel();
        let watch = start(
            root.to_string_lossy().into_owned(),
            found.clone(),
            Arc::new(LinuxInotifyBudget::new(64)),
            move |p| {
                let _ = tx.send(p);
            },
        )
        .expect("start");
        watch.relocate(found);
        write(&root, "notes.txt", "beside the report");
        assert!(rx.recv_timeout(Duration::from_secs(2)).is_err());
        let payload = write_until_named(&root, "lcov.info", &rx);
        assert_eq!(payload.artifacts, vec!["lcov.info"]);
        watch
            .retired_by(Instant::now() + Duration::from_secs(5))
            .expect("retired");
    }

    #[test]
    fn watched_folders_stay_real_and_bounded() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("target/llvm-cov")).unwrap();
        for n in 0..60 {
            std::fs::create_dir_all(root.join(format!("m{n:02}/coverage"))).unwrap();
        }
        let few = existing_dirs(root, ["", "target/llvm-cov", "coverage"].into_iter());
        assert_eq!(
            few,
            BTreeSet::from(["", "target", "target/llvm-cov"].map(String::from))
        );
        let many: Vec<String> = (0..60).map(|n| format!("m{n:02}/coverage")).collect();
        let kept = existing_dirs(root, many.iter().map(String::as_str));
        assert_eq!(kept.len(), MAX_WATCHED_DIRS);
        assert!(kept.contains(""));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/", root.join("coverage")).unwrap();
            assert!(!existing_dirs(root, ["coverage"].into_iter()).contains("coverage"));
        }
    }

    /// The reports of many packages must not push out the watch of one that was
    /// looked for before packages were.
    #[test]
    fn nested_packages_take_only_the_places_the_other_folders_leave() {
        let (_dir, root) = rust_repo();
        write(
            &root,
            "native/core/Cargo.toml",
            "[package]\nname = \"core\"\n",
        );
        std::fs::create_dir_all(root.join("native/core/target/llvm-cov")).unwrap();
        for n in 0..MAX_WATCHED_DIRS {
            write(&root, &format!("apps/p{n:02}/package.json"), "{}");
            write(&root, &format!("apps/p{n:02}/index.js"), "x\n");
            std::fs::create_dir_all(root.join(format!("apps/p{n:02}/coverage"))).unwrap();
        }
        let found = locations(&root);
        assert!(found.packages.contains("apps/p00/coverage"));
        assert!(!found.packages.contains("native/core/target/llvm-cov"));
        let wanted = wanted_dirs(&root, &found);
        assert!(wanted.contains("native/core/target/llvm-cov"), "{wanted:?}");
        assert!(wanted.contains("apps/p00/coverage"), "{wanted:?}");
        assert_eq!(wanted.len(), MAX_WATCHED_DIRS);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_spent_descriptor_budget_leaves_folders_unwatched() {
        let (_dir, root) = rust_repo();
        std::fs::create_dir_all(root.join("coverage")).unwrap();
        let budget = Arc::new(LinuxInotifyBudget::new(1));
        let mut dirs = WatchedDirs {
            root: root.clone(),
            watcher: RecommendedWatcher::new(|_| {}, Config::default()).unwrap(),
            watched: BTreeSet::new(),
            budget: Arc::clone(&budget),
        };
        let found = locations(&root);
        dirs.sync(&found);
        dirs.sync(&found);
        assert_eq!(dirs.watched, BTreeSet::from([String::new()]));
        assert_eq!(budget.used(), 1);
        drop(dirs);
        assert_eq!(budget.used(), 0);
    }
}
