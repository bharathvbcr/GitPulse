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

use super::{start_watch_observed, unwatch, WatcherState};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// Scan watches kept at once, beside the tab watches' own limit.
pub(crate) const SCAN_WATCH_CAP: usize = 32;
/// A scan watch nobody asked for in this long is retired.
pub(crate) const SCAN_WATCH_IDLE: Duration = Duration::from_secs(10 * 60);
/// How often idle scan watches are looked for when no request arrives.
const REAP_TICK: Duration = Duration::from_secs(60);
/// Requests waiting for the registration thread. A full queue drops the ask:
/// the next scan asks again.
const QUEUE: usize = 64;

#[derive(Default)]
struct ScanQueue {
    requests: VecDeque<String>,
    paused: bool,
    stopped: bool,
}

struct ScanWatches {
    /// The scan watches' own sessions.
    state: WatcherState,
    /// The tab watches, consulted so a tab's worktree is never watched twice.
    tabs: WatcherState,
    /// When each worktree (canonical path) was last asked for.
    wanted: Mutex<HashMap<String, Instant>>,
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
    if installed().set(scan).is_err() {
        return;
    }
    let started = crate::supervisor::spawn_once("gitpulse-scan-watch", "scan watches", move || {
        let Some(scan) = installed().get() else {
            return;
        };
        scan.run_loop(REAP_TICK);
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

impl ScanWatches {
    fn new(tabs: &WatcherState) -> Self {
        Self {
            // A scan sibling shares the tabs' common-dir hub, so a family's
            // common_dir is watched once across tab and scan watches.
            state: tabs.new_scan_sibling(),
            tabs: tabs.clone(),
            wanted: Mutex::new(HashMap::new()),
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
        self.cvar.notify_all();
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
        q.requests
            .retain(|queued| !keys.iter().any(|k| k == queued));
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
            let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
            if !q.paused && !q.stopped && q.requests.len() < QUEUE {
                q.requests.push_back(key);
                self.cvar.notify_one();
            }
        }
    }

    fn run_loop(&self, reap_tick: Duration) {
        loop {
            let asked = {
                let mut q = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
                loop {
                    if q.stopped {
                        return;
                    }
                    if q.paused {
                        // Park with zero timer wakeups while hibernated.
                        q = self.cvar.wait(q).unwrap_or_else(PoisonError::into_inner);
                        continue;
                    }
                    if let Some(key) = q.requests.pop_front() {
                        break Some(key);
                    }
                    let (guard, timeout) = self
                        .cvar
                        .wait_timeout(q, reap_tick)
                        .unwrap_or_else(PoisonError::into_inner);
                    q = guard;
                    if q.stopped {
                        return;
                    }
                    if q.paused {
                        continue;
                    }
                    if let Some(key) = q.requests.pop_front() {
                        break Some(key);
                    }
                    if timeout.timed_out() {
                        break None;
                    }
                }
            };
            self.step(asked, Instant::now());
        }
    }

    fn step(&self, asked: Option<String>, now: Instant) {
        if self.is_paused_or_stopped() {
            return;
        }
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
        assert!(installed().get().is_none());
    }

    #[test]
    fn pause_suppresses_admission_parks_loop_and_stop_exits_cleanly() {
        let scan = std::sync::Arc::new(ScanWatches::new(&WatcherState::default()));
        let worker_scan = std::sync::Arc::clone(&scan);
        let handle = std::thread::spawn(move || {
            worker_scan.run_loop(Duration::from_millis(20));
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
}
