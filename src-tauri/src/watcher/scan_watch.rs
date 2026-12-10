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
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::mpsc::{sync_channel, RecvTimeoutError, SyncSender};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// Scan watches kept at once, beside the tab watches' own limit.
pub(crate) const SCAN_WATCH_CAP: usize = 32;
/// Optional environment variable bounding total active watches (`tab + scan`)
/// to cap peak watcher thread count when set to a non-negative integer.
pub(crate) const COMBINED_WATCH_CAP_ENV: &str = "GITPULSE_MAX_COMBINED_WATCHES";
/// A scan watch nobody asked for in this long is retired.
pub(crate) const SCAN_WATCH_IDLE: Duration = Duration::from_secs(10 * 60);
/// How often idle scan watches are looked for when no request arrives.
const REAP_TICK: Duration = Duration::from_secs(60);
/// Requests waiting for the registration thread. A full queue drops the ask:
/// the next scan asks again.
const QUEUE: usize = 64;

struct ScanWatches {
    /// The scan watches' own sessions.
    state: WatcherState,
    /// The tab watches, consulted so a tab's worktree is never watched twice.
    tabs: WatcherState,
    /// When each worktree (canonical path) was last asked for.
    wanted: Mutex<HashMap<String, Instant>>,
    requests: SyncSender<String>,
    /// Optional combined ceiling on `active tabs + active scan watches`.
    combined_cap: Option<usize>,
}

fn configured_combined_cap() -> Option<usize> {
    std::env::var(COMBINED_WATCH_CAP_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
}

fn installed() -> &'static OnceLock<ScanWatches> {
    static SCAN: OnceLock<ScanWatches> = OnceLock::new();
    &SCAN
}

/// Starts the scan watches beside the app's tab watches (`tabs`), and lets
/// both vouch to the status cell. Called once, from the app's setup.
pub fn install(tabs: &WatcherState) {
    super::vouch::install(tabs);
    if !cfg!(target_os = "macos") {
        return;
    }
    let (tx, rx) = sync_channel::<String>(QUEUE);
    let scan = ScanWatches {
        state: WatcherState::default(),
        tabs: tabs.clone(),
        wanted: Mutex::new(HashMap::new()),
        requests: tx,
        combined_cap: configured_combined_cap(),
    };
    super::vouch::install(&scan.state);
    if installed().set(scan).is_err() {
        return;
    }
    let started = crate::supervisor::spawn_once("gitpulse-scan-watch", "scan watches", move || {
        let Some(scan) = installed().get() else {
            return;
        };
        loop {
            let asked = match rx.recv_timeout(REAP_TICK) {
                Ok(key) => Some(key),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            scan.step(asked, Instant::now());
        }
    });
    if let Err(error) = started {
        log::warn!(target: "watcher", "scan watches not started: {error}");
    }
}

/// A scan that opted in to reuse read `dir` (a canonical worktree path).
/// Never blocks and never registers anything itself.
pub(crate) fn want(dir: &Path) {
    let Some(scan) = installed().get() else {
        return;
    };
    let key = dir.to_string_lossy().into_owned();
    scan.wanted
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(key.clone(), Instant::now());
    if super::vouch::voucher_for(dir).is_none() {
        let _ = scan.requests.try_send(key);
    }
}

impl ScanWatches {
    fn step(&self, asked: Option<String>, now: Instant) {
        let watched: HashSet<String> = self.state.watched_roots().into_iter().collect();
        let wanted = self
            .wanted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let tab_count = self.tabs.active_count();
        let decision = plan_with_cap(
            asked.as_deref(),
            &wanted,
            &watched,
            |key| self.tabs.filter_for(key).is_some(),
            tab_count,
            self.combined_cap,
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
            if let Err(error) = start_watch_observed(&self.state, key.clone(), |_| {}, |_| {}) {
                log::debug!(
                    target: "watcher",
                    "scan watch on {key} not started: {}",
                    error.message()
                );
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
#[cfg_attr(not(test), allow(dead_code))]
fn plan(
    asked: Option<&str>,
    wanted: &HashMap<String, Instant>,
    watched: &HashSet<String>,
    tab_covers: impl Fn(&str) -> bool,
    now: Instant,
) -> Decision {
    plan_with_cap(asked, wanted, watched, tab_covers, 0, None, now)
}

/// [`plan`] with an optional combined ceiling (`tab_count + scan watches <= combined_cap`).
///
/// When `combined_cap` is set, the effective scan-watch budget is
/// `SCAN_WATCH_CAP.min(combined_cap.saturating_sub(tab_count))`. If active
/// scan watches exceed that budget (e.g. after new tabs opened), the stalest
/// scan watches are retired without forgetting their `wanted` timestamps.
fn plan_with_cap(
    asked: Option<&str>,
    wanted: &HashMap<String, Instant>,
    watched: &HashSet<String>,
    tab_covers: impl Fn(&str) -> bool,
    tab_count: usize,
    combined_cap: Option<usize>,
    now: Instant,
) -> Decision {
    let idle = |key: &str| {
        wanted
            .get(key)
            .is_none_or(|at| now.saturating_duration_since(*at) >= SCAN_WATCH_IDLE)
    };
    let effective_cap = match combined_cap {
        Some(limit) => SCAN_WATCH_CAP.min(limit.saturating_sub(tab_count)),
        None => SCAN_WATCH_CAP,
    };
    let mut decision = Decision::default();
    let mut stop: Vec<String> = watched
        .iter()
        .filter(|key| idle(key) || tab_covers(key))
        .cloned()
        .collect();
    stop.sort();
    decision.forget = stop.iter().filter(|key| idle(key)).cloned().collect();
    let mut remaining = watched.len() - stop.len();
    if remaining > effective_cap {
        let stop_set: HashSet<&str> = stop.iter().map(String::as_str).collect();
        let mut survivors: Vec<&String> = watched
            .iter()
            .filter(|key| !stop_set.contains(key.as_str()))
            .collect();
        // Retire the stalest wanted entries first, tie-broken by path.
        survivors.sort_by(|a, b| wanted.get(*a).cmp(&wanted.get(*b)).then_with(|| a.cmp(b)));
        let excess = remaining - effective_cap;
        for key in survivors.into_iter().take(excess) {
            stop.push(key.clone());
        }
        stop.sort();
        remaining = effective_cap;
    }
    decision.stop = stop;
    if let Some(key) = asked {
        if !idle(key) && !watched.contains(key) && !tab_covers(key) && remaining < effective_cap {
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
    fn combined_cap_bounds_tab_plus_scan_watches_and_retires_stalest_on_tab_growth() {
        let now = Instant::now();
        let older = now.checked_sub(Duration::from_secs(30)).unwrap();
        let newer = now.checked_sub(Duration::from_secs(5)).unwrap();
        let wanted = HashMap::from([
            ("/s1".to_string(), older),
            ("/s2".to_string(), newer),
            ("/s3".to_string(), now),
        ]);

        // Combined cap of 4 with 2 tab watches leaves room for 2 scan watches.
        let under = plan_with_cap(
            Some("/s2"),
            &wanted,
            &set(&["/s1"]),
            |_| false,
            2,
            Some(4),
            now,
        );
        assert_eq!(under.start.as_deref(), Some("/s2"));
        assert!(under.stop.is_empty());

        // At the combined ceiling (2 tabs + 2 scan watches == 4), no new scan watch starts.
        let at_cap = plan_with_cap(
            Some("/s3"),
            &wanted,
            &set(&["/s1", "/s2"]),
            |_| false,
            2,
            Some(4),
            now,
        );
        assert_eq!(at_cap.start, None);
        assert!(at_cap.stop.is_empty());

        // When tab count grows to 3 (3 tabs + 2 scan watches > 4), retire the stalest scan watch
        // without forgetting it.
        let grown = plan_with_cap(
            Some("/s3"),
            &wanted,
            &set(&["/s1", "/s2"]),
            |_| false,
            3,
            Some(4),
            now,
        );
        assert_eq!(grown.stop, ["/s1"]);
        assert!(grown.forget.is_empty());
        assert_eq!(grown.start, None);

        // When tabs alone meet or exceed the combined cap, all scan watches are retired.
        let saturated = plan_with_cap(
            Some("/s3"),
            &wanted,
            &set(&["/s1", "/s2"]),
            |_| false,
            4,
            Some(4),
            now,
        );
        assert_eq!(saturated.stop, ["/s1", "/s2"]);
        assert_eq!(saturated.start, None);
    }
}
