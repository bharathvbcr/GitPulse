//! Watches the app keeps on worktrees no tab watches, so the status cell can
//! answer a scan of an unchanged worktree without reading it.
//!
//! The listing, insights and collision scans read every worktree of a
//! repository; a tab's watch covers one. A scan that opted in to reuse
//! ([`crate::engine::process::read_cancel::with_reuse_unchanged`]) asks for a
//! watch on each worktree it read ([`want`]); this keeps one, through the same
//! [`super::start_watch_observed`] a tab uses (same registration, same Narrow
//! scope, same trust rules in [`super::skip`]), with nothing told to the UI.
//!
//! Bounds, each of which only ever means "the cell reads, as before":
//!
//! - App process only: nothing is watched until [`install`] runs, which the
//!   app's setup does. `waylode-mcp`, hooks and headless runs never register a
//!   stream.
//! - macOS only: elsewhere a watch is not recursive and cannot vouch.
//! - At most [`SCAN_WATCH_CAP`] scan watches. A worktree past the cap is read.
//! - One registration at a time, from one thread: `fseventsd` serves stream
//!   registrations one by one for every client, so a burst of scan watches
//!   never queues more than one ahead of a tab's.
//! - A worktree a tab watches gets no scan watch, and a scan watch is retired
//!   once a tab watch covers its worktree.
//! - A scan watch no scan asked for in [`SCAN_WATCH_IDLE`] is retired. A
//!   removed worktree's watch loop reaps itself, as a tab's does.
//!
//! What a scan watch costs is a tab watch's cost: a stream (whose registered
//! roots include the repository's common git directory, so every commit in the
//! family moves its epoch), its loop thread, and the git reads its ignore
//! rules and narrowing take on start and after index writes.

use super::filter::EventFilter;
use super::{start_watch_observed, unwatch, WatcherState};
use notify::{Config, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// Scan watches kept at once, beside the tab watches' own limit.
pub(crate) const SCAN_WATCH_CAP: usize = 32;
/// Lightweight recursive directory watches kept at once for trust admission
/// (the persistent trust store plus active repositories' `<common>` / `<git_dir>`).
pub(crate) const TRUST_DIR_WATCH_CAP: usize = 32;
/// A scan watch nobody asked for in this long is retired.
pub(crate) const SCAN_WATCH_IDLE: Duration = Duration::from_secs(10 * 60);
/// Requests waiting for the registration thread. A full queue drops the ask:
/// the next scan asks again.
const QUEUE: usize = 64;

enum Request {
    Worktree(String),
    TrustDir(PathBuf),
}

#[derive(Default)]
struct ScanQueue {
    requests: VecDeque<Request>,
    paused: bool,
    stopped: bool,
}

struct DirWatchSession {
    /// Kept alive for as long as this directory is watched; dropping stops the
    /// native stream.
    _watcher: RecommendedWatcher,
    filter: Arc<EventFilter>,
}

impl Drop for DirWatchSession {
    fn drop(&mut self) {
        self.filter.skip().end();
    }
}

struct ScanWatches {
    /// The scan watches' own sessions.
    state: WatcherState,
    /// The tab watches, consulted so a tab's worktree is never watched twice.
    tabs: WatcherState,
    /// When each worktree (canonical path) was last asked for.
    wanted: Mutex<HashMap<String, Instant>>,
    /// Active lightweight recursive directory watches (trust store, `<common>`).
    dir_watches: Mutex<HashMap<PathBuf, DirWatchSession>>,
    /// Filters published to [`super::vouch`] only after native registration
    /// commits.
    dir_filters: super::vouch::DirWatchMap,
    /// When each trust directory (canonical path) was last asked for.
    dir_wanted: Mutex<HashMap<PathBuf, Instant>>,
    /// Bounded request queue plus pause/stop control flags.
    queue: Mutex<ScanQueue>,
    /// Signals the background loop on new requests, pause, resume, or stop.
    cvar: Condvar,
}

fn installed() -> &'static OnceLock<ScanWatches> {
    static SCAN: OnceLock<ScanWatches> = OnceLock::new();
    &SCAN
}

/// Starts the scan watches beside the app's tab watches (`tabs`), and lets
/// both vouch to the status cell. Called once, from the app's setup.
pub fn install(tabs: &WatcherState) {
    super::lifecycle::register(tabs);
    if !cfg!(target_os = "macos") {
        return;
    }
    let scan = ScanWatches::new(tabs);
    super::lifecycle::register(&scan.state);
    super::vouch::install_dir_watches(&scan.dir_filters);
    if installed().set(scan).is_err() {
        return;
    }
    let started = crate::supervisor::spawn_once("gitpulse-scan-watch", "scan watches", move || {
        let Some(scan) = installed().get() else {
            return;
        };
        scan.run_loop();
    });
    if let Err(error) = started {
        log::warn!(target: "watcher", "scan watches not started: {error}");
    }
}

/// Pauses `scan_watch` admission and parks its background loop without timer
/// wakeups (used when the main WebView hibernates). Safe and O(1) on the main
/// thread; a no-op when `scan_watch` is not installed.
pub(crate) fn pause() {
    if let Some(scan) = installed().get() {
        scan.pause_admission();
    }
}

/// Re-enables `scan_watch` admission after waking from hibernation.
/// A no-op when `scan_watch` is not installed.
pub(crate) fn resume() {
    if let Some(scan) = installed().get() {
        scan.resume_admission();
    }
}

/// Permanently stops the `scan_watch` background loop on application exit.
/// A no-op when `scan_watch` is not installed.
pub(crate) fn stop() {
    if let Some(scan) = installed().get() {
        scan.stop_loop();
    }
}

/// Drops any pending or remembered scan-watch interest in `target_path` so a
/// worktree being removed is not re-admitted by the scan-watch loop.
pub(crate) fn forget(target_path: &str) {
    if let Some(scan) = installed().get() {
        scan.forget_path(target_path);
    }
}

/// A scan that opted in to reuse read `dir` (a canonical worktree path).
/// Never blocks and never registers anything itself.
pub(crate) fn want(dir: &Path) {
    let Some(scan) = installed().get() else {
        return;
    };
    scan.enqueue_want(dir);
}

/// Requests a lightweight recursive watch on `dir` (such as the persistent
/// trust-store directory or a repository's `<common>` directory) so trust
/// admissions can be vouched against its epoch. Never blocks and is a no-op
/// outside the desktop app process.
pub(crate) fn want_trust_dir(dir: &Path) {
    let Some(scan) = installed().get() else {
        return;
    };
    let Ok(canonical) = dir.canonicalize() else {
        return;
    };
    scan.enqueue_trust_dir(canonical);
}

impl ScanWatches {
    fn new(tabs: &WatcherState) -> Self {
        Self {
            // A scan sibling shares the tabs' common-dir hub, so a family's
            // common_dir is watched once across tab and scan watches.
            state: tabs.new_scan_sibling(),
            tabs: tabs.clone(),
            wanted: Mutex::new(HashMap::new()),
            dir_watches: Mutex::new(HashMap::new()),
            dir_filters: Arc::new(Mutex::new(HashMap::new())),
            dir_wanted: Mutex::new(HashMap::new()),
            queue: Mutex::new(ScanQueue::default()),
            cvar: Condvar::new(),
        }
    }

    fn is_paused_or_stopped(&self) -> bool {
        let q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        q.paused || q.stopped
    }

    fn pause_admission(&self) {
        {
            let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            q.paused = true;
            q.requests.clear();
        }
        self.wanted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.dir_wanted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.cvar.notify_all();
    }

    fn resume_admission(&self) {
        {
            let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            if q.stopped {
                return;
            }
            q.paused = false;
        }
        self.cvar.notify_all();
    }

    fn stop_loop(&self) {
        {
            let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            q.paused = true;
            q.stopped = true;
            q.requests.clear();
        }
        self.wanted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.dir_wanted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.retire_all_dir_watches();
        self.cvar.notify_all();
    }

    /// Unpublishes and drops every trust-directory watch (on exit). Sessions
    /// are dropped outside the locks so native teardown cannot contend with
    /// readers.
    fn retire_all_dir_watches(&self) {
        self.dir_filters
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        let retired: Vec<DirWatchSession> = self
            .dir_watches
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain()
            .map(|(_, session)| session)
            .collect();
        drop(retired);
    }

    fn forget_path(&self, target_path: &str) {
        let mut keys = super::watch_lookup_keys(target_path);
        for lexical in super::lexical_normalizations(target_path) {
            if !keys.contains(&lexical) {
                keys.push(lexical);
            }
        }
        {
            let mut wanted = self.wanted.lock().unwrap_or_else(PoisonError::into_inner);
            for key in &keys {
                wanted.remove(key);
            }
        }
        let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        q.requests.retain(|queued| match queued {
            Request::Worktree(queued) => !keys.iter().any(|k| k == queued),
            Request::TrustDir(_) => true,
        });
    }

    fn enqueue_want(&self, dir: &Path) {
        let key = dir.to_string_lossy().into_owned();
        {
            let q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            if q.paused || q.stopped {
                return;
            }
        }
        self.wanted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(key.clone(), Instant::now());
        if super::vouch::voucher_for(dir).is_none() {
            self.push_request(Request::Worktree(key));
        }
    }

    fn enqueue_trust_dir(&self, canonical: PathBuf) {
        if self.is_paused_or_stopped() {
            return;
        }
        let now = Instant::now();
        self.dir_wanted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(canonical.clone(), now);
        if super::vouch::voucher_covering(&canonical)
            .and_then(|voucher| voucher.trust_epoch(now))
            .is_none()
        {
            self.push_request(Request::TrustDir(canonical));
        }
    }

    /// Queues `request` unless paused, stopped or full (a dropped request is
    /// asked again by the next scan).
    fn push_request(&self, request: Request) {
        let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        if !q.paused && !q.stopped && q.requests.len() < QUEUE {
            q.requests.push_back(request);
            self.cvar.notify_one();
        }
    }

    fn run_loop(&self) {
        self.run_loop_with(
            |now| self.next_wait(now),
            |asked, now| self.step(asked, now),
        );
    }

    /// Drives the scan-watch thread with dynamic deadline sleeping: parks
    /// without a timeout while paused or when `next_wait` returns `None`, and
    /// otherwise sleeps only until the earliest `SCAN_WATCH_IDLE` expiration.
    /// Returns once the loop is stopped.
    fn run_loop_with(
        &self,
        mut next_wait: impl FnMut(Instant) -> Option<Duration>,
        mut on_step: impl FnMut(Option<Request>, Instant),
    ) {
        'outer: loop {
            // Computed outside the queue lock: `next_wait` takes other locks.
            let wait = next_wait(Instant::now());
            let asked = {
                let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
                loop {
                    if q.stopped {
                        return;
                    }
                    if q.paused {
                        // Park with zero timer wakeups while hibernated, then
                        // recompute the reap deadline once woken.
                        drop(self.cvar.wait(q).unwrap_or_else(PoisonError::into_inner));
                        continue 'outer;
                    }
                    if let Some(request) = q.requests.pop_front() {
                        break Some(request);
                    }
                    match wait {
                        None => {
                            // Nothing to reap: block until a request, pause,
                            // resume or stop, with no timer wakeups.
                            q = self.cvar.wait(q).unwrap_or_else(PoisonError::into_inner);
                        }
                        Some(duration) => {
                            let (guard, timeout) = self
                                .cvar
                                .wait_timeout(q, duration)
                                .unwrap_or_else(PoisonError::into_inner);
                            q = guard;
                            if q.stopped {
                                return;
                            }
                            if q.paused {
                                continue 'outer;
                            }
                            if let Some(request) = q.requests.pop_front() {
                                break Some(request);
                            }
                            if timeout.timed_out() {
                                break None;
                            }
                        }
                    }
                }
            };
            on_step(asked, Instant::now());
        }
    }

    fn next_wait(&self, now: Instant) -> Option<Duration> {
        let watched: HashSet<String> = self.state.watched_roots().into_iter().collect();
        let worktrees = if watched.is_empty() {
            None
        } else {
            let wanted = self.wanted.lock().unwrap_or_else(PoisonError::into_inner);
            next_reap_wait(&wanted, &watched, now)
        };
        // Trust-directory watches retire on the same idle clock, so the loop
        // must also wake for the earliest of those.
        let dirs: HashSet<PathBuf> = self
            .dir_watches
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .keys()
            .cloned()
            .collect();
        let trust_dirs = if dirs.is_empty() {
            None
        } else {
            let wanted = self
                .dir_wanted
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            next_reap_wait(&wanted, &dirs, now)
        };
        match (worktrees, trust_dirs) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn step(&self, asked: Option<Request>, now: Instant) {
        if self.is_paused_or_stopped() {
            return;
        }
        let (asked_worktree, asked_dir) = match asked {
            Some(Request::Worktree(key)) => (Some(key), None),
            Some(Request::TrustDir(path)) => (None, Some(path)),
            None => (None, None),
        };
        self.step_worktrees(asked_worktree, now);
        self.step_trust_dirs(asked_dir, now);
    }

    fn step_worktrees(&self, asked: Option<String>, now: Instant) {
        let watched: HashSet<String> = self.state.watched_roots().into_iter().collect();
        let wanted = self
            .wanted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let decision = plan(
            asked.as_deref(),
            &wanted,
            &watched,
            |key| self.tabs.filter_for(key).is_some(),
            now,
        );
        for key in &decision.stop {
            if let Err(error) = unwatch(&self.state, key.clone()) {
                log::debug!(target: "watcher", "scan watch on {key} not retired: {error}");
            }
        }
        if !decision.stop.is_empty() {
            let mut wanted = self.wanted.lock().unwrap_or_else(PoisonError::into_inner);
            for key in &decision.forget {
                wanted.remove(key);
            }
        }
        if let Some(key) = decision.start {
            if self.is_paused_or_stopped() {
                return;
            }
            match start_watch_observed(&self.state, key.clone(), |_| {}, |_| {}) {
                Ok(_) => {
                    // If pause/stop raced with native registration, retire the
                    // just-created session immediately so hibernation/exit
                    // leaves zero leaked scan watches.
                    if self.is_paused_or_stopped() {
                        let _ = unwatch(&self.state, key);
                    }
                }
                Err(error) => {
                    log::debug!(
                        target: "watcher",
                        "scan watch on {key} not started: {}",
                        error.message()
                    );
                }
            }
        }
    }

    fn step_trust_dirs(&self, asked: Option<PathBuf>, now: Instant) {
        let (watched, moved): (HashSet<PathBuf>, HashSet<PathBuf>) = {
            let guard = self
                .dir_watches
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let mut watched = HashSet::with_capacity(guard.len());
            let mut moved = HashSet::new();
            for (path, session) in guard.iter() {
                watched.insert(path.clone());
                if session.filter.skip().root_moved() {
                    moved.insert(path.clone());
                }
            }
            (watched, moved)
        };
        let wanted = self
            .dir_wanted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let decision = plan_dirs(asked.as_deref(), &wanted, &watched, &moved, now);
        if !decision.stop.is_empty() {
            {
                let mut filters = self
                    .dir_filters
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                for path in &decision.stop {
                    filters.remove(path);
                }
            }
            let retired: Vec<DirWatchSession> = {
                let mut watches = self
                    .dir_watches
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                decision
                    .stop
                    .iter()
                    .filter_map(|path| watches.remove(path))
                    .collect()
            };
            // Drop sessions outside locks so native stream teardown cannot
            // contend with readers.
            drop(retired);
            if !decision.forget.is_empty() {
                let mut wanted = self
                    .dir_wanted
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                for path in &decision.forget {
                    wanted.remove(path);
                }
            }
        }
        if let Some(path) = decision.start {
            if self.is_paused_or_stopped() {
                return;
            }
            match start_dir_watch(&path) {
                Ok(session) => {
                    let filter = Arc::clone(&session.filter);
                    self.dir_watches
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(path.clone(), session);
                    // Published only after `commit()` succeeded, so no
                    // admission can be vouched before the stream is live.
                    self.dir_filters
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(path, filter);
                    // If stop raced with native registration, retire the
                    // just-created watch so exit leaves none behind.
                    if self.is_paused_or_stopped() {
                        self.retire_all_dir_watches();
                    }
                }
                Err(error) => {
                    log::debug!(
                        target: "watcher",
                        "trust dir watch on {} not started: {error}",
                        path.display()
                    );
                }
            }
        }
    }
}

/// Starts a lightweight recursive native watch on `dir` whose callback
/// advances the filter's `PollSkip` epoch on every invocation. No Git
/// processes, ignore rules, or debounce loop threads are created.
fn start_dir_watch(dir: &Path) -> Result<DirWatchSession, String> {
    if !dir.is_dir() {
        return Err(format!("directory does not exist: {}", dir.display()));
    }
    let filter = EventFilter::new(Some(dir), Vec::new(), RecursiveMode::Recursive);
    let callback_filter = Arc::clone(&filter);
    let mut watcher = RecommendedWatcher::new(
        move |_res| {
            callback_filter.skip().event();
        },
        Config::default().with_poll_interval(Duration::from_millis(150)),
    )
    .map_err(|e| format!("Failed to create trust directory watcher: {e}"))?;
    let mut registrar = watcher.paths_mut();
    registrar
        .add(dir, RecursiveMode::Recursive)
        .map_err(|e| format!("Failed to watch trust directory {}: {e}", dir.display()))?;
    registrar.commit().map_err(|e| {
        format!(
            "Failed to commit trust directory watch {}: {e}",
            dir.display()
        )
    })?;
    Ok(DirWatchSession {
        _watcher: watcher,
        filter,
    })
}

/// What one step of the trust-directory watcher pool does.
#[derive(Debug, Default, PartialEq, Eq)]
struct DirDecision {
    start: Option<PathBuf>,
    stop: Vec<PathBuf>,
    forget: Vec<PathBuf>,
}

/// Retires idle or moved trust-directory watches, then starts `asked` when it
/// is still wanted, not currently watched (or was just retired because it
/// moved), and the cap leaves room.
fn plan_dirs(
    asked: Option<&Path>,
    wanted: &HashMap<PathBuf, Instant>,
    watched: &HashSet<PathBuf>,
    moved: &HashSet<PathBuf>,
    now: Instant,
) -> DirDecision {
    let idle = |path: &Path| {
        wanted
            .get(path)
            .is_none_or(|at| now.saturating_duration_since(*at) >= SCAN_WATCH_IDLE)
    };
    let mut decision = DirDecision::default();
    let mut stop: Vec<PathBuf> = watched
        .iter()
        .filter(|path| idle(path) || moved.contains(*path))
        .cloned()
        .collect();
    stop.sort();
    decision.forget = stop.iter().filter(|path| idle(path)).cloned().collect();
    let remaining = watched.len() - stop.len();
    decision.stop = stop;
    if let Some(path) = asked {
        let still_watched = watched.contains(path) && !moved.contains(path);
        if !idle(path) && !still_watched && remaining < TRUST_DIR_WATCH_CAP {
            decision.start = Some(path.to_path_buf());
        }
    }
    decision
}

/// Computes how long the scan-watch loop should sleep before the earliest
/// active scan watch reaches [`SCAN_WATCH_IDLE`]. Returns `None` when no scan
/// watches are active so the thread parks on the queue with no timeout.
fn next_reap_wait<K: std::hash::Hash + Eq>(
    wanted: &HashMap<K, Instant>,
    watched: &HashSet<K>,
    now: Instant,
) -> Option<Duration> {
    if watched.is_empty() {
        return None;
    }
    watched
        .iter()
        .map(|key| match wanted.get(key) {
            Some(&at) => (at + SCAN_WATCH_IDLE).saturating_duration_since(now),
            None => Duration::ZERO,
        })
        .min()
}

/// What one step of the registration thread does.
#[derive(Debug, Default, PartialEq, Eq)]
struct Decision {
    /// The watch to start, if any.
    start: Option<String>,
    /// Scan watches to retire: idle, or covered by a tab watch.
    stop: Vec<String>,
    /// Requests to forget (the idle ones among `stop`).
    forget: Vec<String>,
}

/// The decision for a step: retire scan watches that are idle or that a tab
/// now covers, then start `asked` when it is still wanted, not watched by
/// either kind, and the cap leaves room.
fn plan(
    asked: Option<&str>,
    wanted: &HashMap<String, Instant>,
    watched: &HashSet<String>,
    tab_covers: impl Fn(&str) -> bool,
    now: Instant,
) -> Decision {
    let idle = |key: &str| {
        wanted
            .get(key)
            .is_none_or(|at| now.saturating_duration_since(*at) >= SCAN_WATCH_IDLE)
    };
    let mut decision = Decision::default();
    let mut stop: Vec<String> = watched
        .iter()
        .filter(|key| idle(key) || tab_covers(key))
        .cloned()
        .collect();
    stop.sort();
    decision.forget = stop.iter().filter(|key| idle(key)).cloned().collect();
    let remaining = watched.len() - stop.len();
    decision.stop = stop;
    if let Some(key) = asked {
        if !idle(key) && !watched.contains(key) && !tab_covers(key) && remaining < SCAN_WATCH_CAP {
            decision.start = Some(key.to_string());
        }
    }
    decision
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(keys: &[&str]) -> HashSet<String> {
        keys.iter().map(|k| k.to_string()).collect()
    }

    #[test]
    fn a_wanted_unwatched_worktree_is_started_once() {
        let now = Instant::now();
        let wanted = HashMap::from([("/a".to_string(), now)]);
        let d = plan(Some("/a"), &wanted, &set(&[]), |_| false, now);
        assert_eq!(d.start.as_deref(), Some("/a"));
        let again = plan(Some("/a"), &wanted, &set(&["/a"]), |_| false, now);
        assert_eq!(again.start, None, "already watched");
        assert!(again.stop.is_empty());
    }

    #[test]
    fn a_tab_watch_wins_and_retires_the_scan_watch() {
        let now = Instant::now();
        let wanted = HashMap::from([("/a".to_string(), now)]);
        let fresh = plan(Some("/a"), &wanted, &set(&[]), |k| k == "/a", now);
        assert_eq!(fresh.start, None, "a tab already watches it");
        let retire = plan(None, &wanted, &set(&["/a"]), |k| k == "/a", now);
        assert_eq!(retire.stop, ["/a"]);
        assert!(retire.forget.is_empty(), "still wanted; only covered");
    }

    #[test]
    fn an_idle_scan_watch_is_retired_and_forgotten() {
        let now = Instant::now();
        let long_ago = now.checked_sub(SCAN_WATCH_IDLE).unwrap();
        let wanted = HashMap::from([("/idle".to_string(), long_ago), ("/busy".to_string(), now)]);
        let d = plan(
            None,
            &wanted,
            &set(&["/idle", "/busy", "/never"]),
            |_| false,
            now,
        );
        assert_eq!(d.stop, ["/idle", "/never"]);
        assert_eq!(d.forget, ["/idle", "/never"]);
        assert_eq!(d.start, None);
    }

    #[test]
    fn the_cap_holds_and_retirement_makes_room() {
        let now = Instant::now();
        let mut wanted: HashMap<String, Instant> = (0..SCAN_WATCH_CAP)
            .map(|i| (format!("/w{i}"), now))
            .collect();
        wanted.insert("/new".to_string(), now);
        let full: HashSet<String> = (0..SCAN_WATCH_CAP).map(|i| format!("/w{i}")).collect();
        let d = plan(Some("/new"), &wanted, &full, |_| false, now);
        assert_eq!(d.start, None, "at the cap");
        let stale = now.checked_sub(SCAN_WATCH_IDLE).unwrap();
        wanted.insert("/w0".to_string(), stale);
        let d = plan(Some("/new"), &wanted, &full, |_| false, now);
        assert_eq!(d.stop, ["/w0"]);
        assert_eq!(
            d.start.as_deref(),
            Some("/new"),
            "the retired one made room"
        );
    }

    /// What one scan watch costs in git children, on its own fixture: the
    /// registration's reads at start, then per index write (each one may
    /// reload ignore rules and re-check narrowing). A measurement, run by hand:
    /// `cargo test --lib watcher::scan_watch::tests::measure -- --ignored --nocapture`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "measurement: registers a real FSEvents stream"]
    fn measure_git_children_one_scan_watch_costs() {
        use crate::engine::process::spawn_log::spawns_in;
        use crate::test_support::git_in;
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        git_in(&root, &["init", "-q", "-b", "main"]);
        std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(root.join("a.txt"), "a\n").unwrap();
        git_in(&root, &["add", "-A"]);
        git_in(&root, &["commit", "-q", "-m", "seed"]);

        let state = WatcherState::default();
        let before = spawns_in(&root).len();
        start_watch_observed(&state, root.to_string_lossy().into_owned(), |_| {}, |_| {})
            .expect("watch");
        std::thread::sleep(Duration::from_secs(3));
        let at_start = spawns_in(&root).len() - before;

        const WRITES: usize = 5;
        for i in 0..WRITES {
            std::fs::write(root.join(format!("f{i}.txt")), "x\n").unwrap();
            git_in(&root, &["add", "-A"]);
            std::thread::sleep(Duration::from_secs(2));
        }
        let per_write = spawns_in(&root).len() - before - at_start;
        let argvs: Vec<String> = spawns_in(&root)[before..]
            .iter()
            .map(|argv| argv.join(" "))
            .collect();
        eprintln!(
            "scan watch git children: {at_start} at start, {per_write} over {WRITES} index writes\n{}",
            argvs.join("\n")
        );
        unwatch(&state, root.to_string_lossy().into_owned()).unwrap();
    }

    #[test]
    fn nothing_is_watched_until_the_app_installs_it() {
        // The unit-test process never runs the app's setup.
        want(Path::new("/definitely/not/installed"));
        want_trust_dir(Path::new("/definitely/not/installed"));
        assert!(installed().get().is_none());
    }

    #[test]
    fn pause_suppresses_admission_parks_loop_and_stop_exits_cleanly() {
        let scan = std::sync::Arc::new(ScanWatches::new(&WatcherState::default()));
        let worker_scan = std::sync::Arc::clone(&scan);
        let handle = std::thread::spawn(move || {
            worker_scan.run_loop();
        });

        scan.pause_admission();
        scan.enqueue_want(Path::new("/worktree/while-paused"));
        assert!(
            scan.wanted
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_empty(),
            "paused scan_watch must ignore want()"
        );
        assert!(
            scan.queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .requests
                .is_empty(),
            "paused scan_watch must not enqueue requests"
        );

        scan.resume_admission();
        scan.enqueue_want(Path::new("/worktree/after-resume"));
        scan.forget_path("/worktree/after-resume");
        assert!(
            !scan
                .wanted
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains_key("/worktree/after-resume"),
            "forget_path must drop wanted entry"
        );

        scan.stop_loop();
        handle
            .join()
            .expect("scan_watch loop must exit cleanly on stop");
    }

    #[test]
    fn next_reap_wait_is_none_when_empty_and_earliest_deadline_when_populated() {
        let now = Instant::now();
        let empty: HashSet<String> = HashSet::new();
        let wanted = HashMap::from([("/a".to_string(), now)]);
        assert_eq!(next_reap_wait(&wanted, &empty, now), None);

        let older = now - Duration::from_secs(120);
        let newer = now - Duration::from_secs(30);
        let wanted = HashMap::from([("/older".to_string(), older), ("/newer".to_string(), newer)]);
        let watched = set(&["/older", "/newer"]);
        assert_eq!(
            next_reap_wait(&wanted, &watched, now),
            Some(SCAN_WATCH_IDLE - Duration::from_secs(120))
        );

        // An active watch without a wanted entry is due for immediate reap.
        let watched_unknown = set(&["/older", "/unwanted"]);
        assert_eq!(
            next_reap_wait(&wanted, &watched_unknown, now),
            Some(Duration::ZERO)
        );
    }

    #[test]
    fn scan_watch_loop_blocks_without_waking_when_empty_and_wakes_at_deadline() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // 1. Empty: the loop parks with zero timeout wakeups until a request or stop.
        let scan = Arc::new(ScanWatches::new(&WatcherState::default()));
        let steps = Arc::new(AtomicUsize::new(0));
        let worker_scan = Arc::clone(&scan);
        let steps_clone = Arc::clone(&steps);
        let handle = std::thread::spawn(move || {
            worker_scan.run_loop_with(
                |_| None,
                |asked, _| {
                    assert!(asked.is_some(), "empty loop must never wake on timeout");
                    steps_clone.fetch_add(1, Ordering::Relaxed);
                },
            );
        });
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(steps.load(Ordering::Relaxed), 0);
        scan.push_request(Request::Worktree("/a".to_string()));
        let give_up = Instant::now() + Duration::from_secs(5);
        while steps.load(Ordering::Relaxed) == 0 && Instant::now() < give_up {
            std::thread::sleep(Duration::from_millis(5));
        }
        scan.stop_loop();
        handle.join().unwrap();
        assert_eq!(steps.load(Ordering::Relaxed), 1);

        // 2. Populated: wakes at the deadline returned by next_wait.
        let scan = Arc::new(ScanWatches::new(&WatcherState::default()));
        let timeout_wakes = Arc::new(AtomicUsize::new(0));
        let worker_scan = Arc::clone(&scan);
        let wakes_clone = Arc::clone(&timeout_wakes);
        let deadline = Duration::from_millis(40);
        let started = Instant::now();
        let handle = std::thread::spawn(move || {
            let active = std::cell::Cell::new(true);
            worker_scan.run_loop_with(
                |_| active.get().then_some(deadline),
                |asked, _| {
                    if asked.is_none() {
                        wakes_clone.fetch_add(1, Ordering::Relaxed);
                        active.set(false);
                    }
                },
            );
        });
        std::thread::sleep(Duration::from_millis(120));
        assert_eq!(timeout_wakes.load(Ordering::Relaxed), 1);
        assert!(started.elapsed() >= deadline);
        scan.stop_loop();
        handle.join().unwrap();
    }

    #[test]
    fn trust_dir_watch_plan_enforces_cap_and_retires_idle_and_moved() {
        let now = Instant::now();
        let a = PathBuf::from("/trust/a");
        let wanted = HashMap::from([(a.clone(), now)]);
        let empty = HashSet::new();
        let d = plan_dirs(Some(&a), &wanted, &empty, &empty, now);
        assert_eq!(d.start, Some(a.clone()));
        assert!(d.stop.is_empty());

        let watched = HashSet::from([a.clone()]);
        let again = plan_dirs(Some(&a), &wanted, &watched, &empty, now);
        assert_eq!(again.start, None, "already watched");

        // A moved directory is retired and immediately eligible for re-registration.
        let moved = HashSet::from([a.clone()]);
        let rearm = plan_dirs(Some(&a), &wanted, &watched, &moved, now);
        assert_eq!(rearm.stop, vec![a.clone()]);
        assert_eq!(rearm.start, Some(a.clone()));

        // Cap holds until an idle entry is retired.
        let mut full_wanted: HashMap<PathBuf, Instant> = (0..TRUST_DIR_WATCH_CAP)
            .map(|i| (PathBuf::from(format!("/d{i}")), now))
            .collect();
        let newcomer = PathBuf::from("/new");
        full_wanted.insert(newcomer.clone(), now);
        let full_watched: HashSet<PathBuf> = (0..TRUST_DIR_WATCH_CAP)
            .map(|i| PathBuf::from(format!("/d{i}")))
            .collect();
        let capped = plan_dirs(Some(&newcomer), &full_wanted, &full_watched, &empty, now);
        assert_eq!(capped.start, None, "at the trust dir watch cap");

        let stale = now.checked_sub(SCAN_WATCH_IDLE).unwrap();
        full_wanted.insert(PathBuf::from("/d0"), stale);
        let freed = plan_dirs(Some(&newcomer), &full_wanted, &full_watched, &empty, now);
        assert_eq!(freed.stop, vec![PathBuf::from("/d0")]);
        assert_eq!(freed.forget, vec![PathBuf::from("/d0")]);
        assert_eq!(freed.start, Some(newcomer));
    }
}
