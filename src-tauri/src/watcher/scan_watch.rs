// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
//! - Cross-platform: macOS (`FSEvents`), Linux (bounded recursive `inotify`
//!   with descriptor budget and `ENOSPC` fallback), and Windows
//!   (`ReadDirectoryChangesW`).
//! - At most [`SCAN_WATCH_CAP`] multiplexed native watch groups (parent roots);
//!   sibling worktrees sharing a parent directory multiplex onto one native
//!   stream so 50+ worktrees are covered with low stream counts.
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

use super::budget_controller::WatcherBudgetController;
#[cfg(test)]
use super::budget_controller::DEFAULT_TIER3_SCAN_FLOOR;
use super::common_dir_hub::RefInterest;
use super::multiplexer::WorktreeWatchMultiplexer;
use super::WatcherState;
use crate::engine::git_cli::{resolve_git_common_dir, resolve_git_dir};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::mpsc::{sync_channel, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// Multiplexed native scan-watch groups kept at once, beside the tab watches'
/// own limit. Sibling worktrees sharing a parent directory reuse one group.
pub(crate) const SCAN_WATCH_CAP: usize = 32;
/// Default combined budget across active tab watches and background scan
/// watches when `GITPULSE_MAX_COMBINED_WATCHES` is unset.
pub(crate) const DEFAULT_COMBINED_WATCH_CAP: usize = 32;
/// Optional environment override for the combined tab + scan watch budget.
const COMBINED_WATCH_CAP_ENV: &str = "GITPULSE_MAX_COMBINED_WATCHES";
/// Maximum number of recently requested worktree paths tracked in
/// [`BoundedWantedLru`]. Bounds memory to O(1) even in 100+ repository fleets.
pub(crate) const DEFAULT_WANTED_CAPACITY: usize = 256;
/// A scan watch nobody asked for in this long is retired.
pub(crate) const SCAN_WATCH_IDLE: Duration = Duration::from_secs(10 * 60);
/// How often idle scan watches are looked for when no request arrives.
const REAP_TICK: Duration = Duration::from_secs(60);
/// Requests waiting for the registration thread. A full queue drops the ask:
/// the next scan asks again.
const QUEUE: usize = 64;

struct LruNode {
    key: String,
    at: Instant,
    prev: Option<usize>,
    next: Option<usize>,
}

/// Fixed-capacity O(1) LRU map tracking recently requested scan-watch paths.
///
/// Intentionally does *not* implement `Clone` so [`ScanWatches::step`] can
/// never regress into cloning the full table on every tick.
pub(crate) struct BoundedWantedLru {
    capacity: usize,
    index: HashMap<String, usize>,
    nodes: Vec<Option<LruNode>>,
    free: Vec<usize>,
    /// Most-recently-used node index.
    head: Option<usize>,
    /// Least-recently-used node index.
    tail: Option<usize>,
}

impl BoundedWantedLru {
    pub(crate) fn new(capacity: usize) -> Self {
        let cap = capacity.max(1);
        Self {
            capacity: cap,
            index: HashMap::with_capacity(cap.min(64)),
            nodes: Vec::with_capacity(cap.min(64)),
            free: Vec::new(),
            head: None,
            tail: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.index.len()
    }

    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.capacity
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.index.is_empty()
    }

    pub(crate) fn get(&self, key: &str) -> Option<Instant> {
        let &idx = self.index.get(key)?;
        self.nodes[idx].as_ref().map(|n| n.at)
    }

    /// Inserts or refreshes `key` at `now` and promotes it to most-recently-used
    /// in O(1), evicting the least-recently-used entry if at capacity.
    pub(crate) fn insert(&mut self, key: String, now: Instant) {
        if let Some(&idx) = self.index.get(&key) {
            if let Some(node) = self.nodes[idx].as_mut() {
                node.at = now;
            }
            self.move_to_front(idx);
            return;
        }
        if self.index.len() >= self.capacity {
            if let Some(lru_idx) = self.tail {
                self.remove_index(lru_idx);
            }
        }
        let idx = if let Some(slot) = self.free.pop() {
            self.nodes[slot] = Some(LruNode {
                key: key.clone(),
                at: now,
                prev: None,
                next: self.head,
            });
            slot
        } else {
            let slot = self.nodes.len();
            self.nodes.push(Some(LruNode {
                key: key.clone(),
                at: now,
                prev: None,
                next: self.head,
            }));
            slot
        };
        if let Some(old_head) = self.head {
            if let Some(node) = self.nodes[old_head].as_mut() {
                node.prev = Some(idx);
            }
        } else {
            self.tail = Some(idx);
        }
        self.head = Some(idx);
        self.index.insert(key, idx);
    }

    pub(crate) fn remove(&mut self, key: &str) -> Option<Instant> {
        let idx = *self.index.get(key)?;
        self.remove_index(idx)
    }

    /// Evicts all entries whose timestamp is at least `ttl` older than `now`,
    /// without cloning the map.
    pub(crate) fn evict_expired(&mut self, now: Instant, ttl: Duration) -> usize {
        let mut evicted = 0usize;
        let mut cursor = self.tail;
        while let Some(idx) = cursor {
            let (prev, expired) = match self.nodes[idx].as_ref() {
                Some(node) => (node.prev, now.saturating_duration_since(node.at) >= ttl),
                None => (None, false),
            };
            if expired {
                self.remove_index(idx);
                evicted += 1;
            }
            cursor = prev;
        }
        evicted
    }

    fn move_to_front(&mut self, idx: usize) {
        if self.head == Some(idx) {
            return;
        }
        let (prev, next) = match self.nodes[idx].as_ref() {
            Some(node) => (node.prev, node.next),
            None => return,
        };
        if let Some(p) = prev {
            if let Some(node) = self.nodes[p].as_mut() {
                node.next = next;
            }
        }
        if let Some(n) = next {
            if let Some(node) = self.nodes[n].as_mut() {
                node.prev = prev;
            }
        } else {
            self.tail = prev;
        }
        let old_head = self.head;
        if let Some(h) = old_head {
            if let Some(node) = self.nodes[h].as_mut() {
                node.prev = Some(idx);
            }
        }
        if let Some(node) = self.nodes[idx].as_mut() {
            node.prev = None;
            node.next = old_head;
        }
        self.head = Some(idx);
        if self.tail.is_none() {
            self.tail = Some(idx);
        }
    }

    fn remove_index(&mut self, idx: usize) -> Option<Instant> {
        let node = self.nodes[idx].take()?;
        self.index.remove(&node.key);
        match node.prev {
            Some(p) => {
                if let Some(prev_node) = self.nodes[p].as_mut() {
                    prev_node.next = node.next;
                }
            }
            None => self.head = node.next,
        }
        match node.next {
            Some(n) => {
                if let Some(next_node) = self.nodes[n].as_mut() {
                    next_node.prev = node.prev;
                }
            }
            None => self.tail = node.prev,
        }
        self.free.push(idx);
        Some(node.at)
    }
}

enum ScanMsg {
    Want(String),
    Reconcile,
}

struct ScanWatches {
    /// Multiplexed scan-watch hub (1 native stream per shared parent root).
    mux: Arc<WorktreeWatchMultiplexer>,
    /// The tab watches, consulted so a tab's worktree is never watched twice
    /// and combined tab + scan watches stay within the configured budget.
    tabs: WatcherState,
    /// Shared priority-tiered budget controller coordinating Tier 3 floor,
    /// zero-cost multiplexed admission, and post-eviction cooldowns.
    controller: Arc<WatcherBudgetController>,
    /// Bounded O(1) LRU map of when each worktree (canonical path) was last
    /// asked for. Pure leaf lock: never held while calling into `mux` or `tabs`.
    wanted: Mutex<BoundedWantedLru>,
    requests: SyncSender<ScanMsg>,
}

fn installed() -> &'static OnceLock<ScanWatches> {
    static SCAN: OnceLock<ScanWatches> = OnceLock::new();
    &SCAN
}

/// Parses the optional `GITPULSE_MAX_COMBINED_WATCHES` value, falling back to
/// [`DEFAULT_COMBINED_WATCH_CAP`] when unset, empty, or invalid.
pub(crate) fn parse_combined_cap(raw: Option<&str>) -> usize {
    raw.and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(DEFAULT_COMBINED_WATCH_CAP)
}

/// Returns the active combined watcher budget from the environment or
/// [`DEFAULT_COMBINED_WATCH_CAP`].
pub(crate) fn configured_combined_cap() -> usize {
    parse_combined_cap(std::env::var(COMBINED_WATCH_CAP_ENV).ok().as_deref())
}

/// Dynamic maximum number of multiplexed scan-watch native stream groups
/// permitted alongside `active_tab_streams` active multiplexed tab stream
/// groups under `combined_cap`, bounded by [`SCAN_WATCH_CAP`].
///
/// Reserves a minimum Tier 3 floor ([`DEFAULT_TIER3_SCAN_FLOOR`]) whenever
/// `combined_cap > 0` so high tab counts never starve background scan watches
/// to zero. Setting `combined_cap == 0` explicitly disables scan watches.
#[cfg(test)]
pub(crate) fn effective_cap(active_tab_streams: usize, combined_cap: usize) -> usize {
    if combined_cap == 0 {
        return 0;
    }
    let floor = DEFAULT_TIER3_SCAN_FLOOR.min(combined_cap);
    combined_cap
        .saturating_sub(active_tab_streams)
        .max(floor)
        .min(SCAN_WATCH_CAP)
}

/// Returns `true` when `state` is the background scan-watch table rather than
/// the UI tab-watch table. Background scan watches are backed by
/// [`WorktreeWatchMultiplexer`], so `WatcherState` instances always represent
/// UI tab watches.
pub(crate) fn is_scan_state(_state: &WatcherState) -> bool {
    false
}

/// Wakes the background scan-watch thread to retire any scan watches now
/// covered by a tab watch or exceeding the combined budget. Non-blocking.
pub(crate) fn notify_tab_watch_change() {
    if let Some(scan) = installed().get() {
        let _ = scan.requests.try_send(ScanMsg::Reconcile);
    }
}

/// Starts the multiplexed scan watches beside the app's tab watches (`tabs`),
/// and lets both vouch to the status cell on macOS, Linux, and Windows.
/// Called once, from the app's setup.
pub fn install(tabs: &WatcherState) {
    super::vouch::install(tabs);
    let (tx, rx) = sync_channel::<ScanMsg>(QUEUE);
    let mux = tabs.multiplexer();
    let controller = tabs.controller();
    let scan = ScanWatches {
        mux: Arc::clone(&mux),
        tabs: tabs.clone(),
        controller,
        wanted: Mutex::new(BoundedWantedLru::new(DEFAULT_WANTED_CAPACITY)),
        requests: tx,
    };
    super::vouch::install_multiplexer(&mux);
    if installed().set(scan).is_err() {
        return;
    }
    let started = crate::supervisor::spawn_once("gitpulse-scan-watch", "scan watches", move || {
        let Some(scan) = installed().get() else {
            return;
        };
        loop {
            let asked = match rx.recv_timeout(REAP_TICK) {
                Ok(ScanMsg::Want(key)) => Some(key),
                Ok(ScanMsg::Reconcile) => None,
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
        let _ = scan.requests.try_send(ScanMsg::Want(key));
    }
}

impl ScanWatches {
    fn step(&self, asked: Option<String>, now: Instant) {
        self.step_with_combined_cap(asked, configured_combined_cap(), now);
    }

    fn step_with_combined_cap(&self, asked: Option<String>, combined_cap: usize, now: Instant) {
        self.controller.prune_expired_cooldowns(now);
        let watched: HashSet<String> = self.mux.scan_watched_roots().into_iter().collect();
        let scan_only_watched = self.mux.scan_only_watched_roots();
        let tab_roots: HashSet<String> = self.tabs.watched_roots().into_iter().collect();
        let active_tab_streams = self.tabs.stream_count() + self.tabs.coverage_stream_count();
        let scan_only_groups = self.mux.scan_only_group_count();
        let stream_cap =
            self.controller
                .scan_stream_cap(active_tab_streams, combined_cap, SCAN_WATCH_CAP);
        let asked_has_group = asked
            .as_deref()
            .is_some_and(|key| self.mux.has_group_for(Path::new(key)));
        let asked_in_cooldown = asked
            .as_deref()
            .is_some_and(|key| self.controller.is_in_cooldown(key, now));
        let asked_can_admit = asked.as_deref().is_some_and(|key| {
            self.controller.can_admit_scan_watch(
                key,
                active_tab_streams,
                scan_only_groups,
                combined_cap,
                SCAN_WATCH_CAP,
                asked_has_group,
                now,
            )
        });

        // Lock `wanted` once as a pure leaf lock: evict expired entries
        // unconditionally on every `Want` and `REAP_TICK` and plan by
        // borrowing `&*wanted` directly with zero full-map clones.
        let decision = {
            let mut wanted = self.wanted.lock().unwrap_or_else(PoisonError::into_inner);
            wanted.evict_expired(now, SCAN_WATCH_IDLE);
            let decision = plan_with_capacity(
                asked.as_deref(),
                &wanted,
                &watched,
                &scan_only_watched,
                |key| tab_roots.contains(key),
                stream_cap,
                scan_only_groups,
                asked_has_group,
                asked_in_cooldown,
                asked_can_admit,
                now,
            );
            for key in &decision.forget {
                wanted.remove(key);
            }
            decision
        };

        for key in &decision.stop {
            self.mux.unregister_worktree(key);
        }
        if let Some(key) = decision.start {
            let dir = Path::new(&key);
            let git_dir = resolve_git_dir(dir).ok();
            let common_dir = resolve_git_common_dir(dir).ok();
            let interest = match git_dir.as_deref() {
                Some(gd) => RefInterest::from_git_dirs(gd, common_dir.as_deref(), false),
                None => RefInterest::default(),
            };
            if let Err(error) =
                self.mux
                    .register_worktree(dir, git_dir.as_deref(), common_dir.as_deref(), interest)
            {
                log::debug!(
                    target: "watcher",
                    "scan watch on {key} not started: {error}"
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
    /// Scan watches to retire: idle, covered by a tab watch, or over budget.
    stop: Vec<String>,
    /// Requests to forget (the idle ones among `stop`).
    forget: Vec<String>,
}

/// The decision for a step using the default combined cap with no active tabs.
#[cfg(test)]
fn plan(
    asked: Option<&str>,
    wanted: &HashMap<String, Instant>,
    watched: &HashSet<String>,
    tab_covers: impl Fn(&str) -> bool,
    now: Instant,
) -> Decision {
    plan_with_cap(
        asked,
        wanted,
        watched,
        tab_covers,
        0,
        DEFAULT_COMBINED_WATCH_CAP,
        now,
    )
}

/// The decision for a step: retire scan watches that are idle, covered by a tab
/// watch, or in excess of [`effective_cap(active_tabs, combined_cap)`], then
/// start `asked` when it is still wanted, not watched by either kind, and the
/// effective cap leaves room.
#[cfg(test)]
fn plan_with_cap(
    asked: Option<&str>,
    wanted: &HashMap<String, Instant>,
    watched: &HashSet<String>,
    tab_covers: impl Fn(&str) -> bool,
    active_tabs: usize,
    combined_cap: usize,
    now: Instant,
) -> Decision {
    let cap = effective_cap(active_tabs, combined_cap);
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

    let stop_set: HashSet<&str> = stop.iter().map(String::as_str).collect();
    let mut surviving: Vec<&String> = watched
        .iter()
        .filter(|key| !stop_set.contains(key.as_str()))
        .collect();
    if surviving.len() > cap {
        // Retire the least-recently-requested scan watches first, breaking ties
        // lexicographically so eviction order is deterministic.
        surviving.sort_by(|a, b| {
            let ta = wanted.get(*a);
            let tb = wanted.get(*b);
            ta.cmp(&tb).then_with(|| a.cmp(b))
        });
        let excess = surviving.len() - cap;
        for key in surviving.into_iter().take(excess) {
            stop.push(key.clone());
        }
        stop.sort();
    }

    let remaining = watched.len() - stop.len();
    decision.stop = stop;
    if let Some(key) = asked {
        if !idle(key) && !watched.contains(key) && !tab_covers(key) && remaining < cap {
            decision.start = Some(key.to_string());
        }
    }
    decision
}

#[allow(clippy::too_many_arguments)]
fn plan_with_capacity(
    asked: Option<&str>,
    wanted: &BoundedWantedLru,
    watched: &HashSet<String>,
    scan_only_watched: &HashSet<String>,
    tab_covers: impl Fn(&str) -> bool,
    stream_cap: usize,
    scan_only_groups: usize,
    asked_has_group: bool,
    asked_in_cooldown: bool,
    asked_can_admit: bool,
    now: Instant,
) -> Decision {
    let idle = |key: &str| {
        wanted
            .get(key)
            .is_none_or(|at| now.saturating_duration_since(at) >= SCAN_WATCH_IDLE)
    };
    let mut decision = Decision::default();
    let mut stop: Vec<String> = watched
        .iter()
        .filter(|key| idle(key) || tab_covers(key))
        .cloned()
        .collect();
    stop.sort();
    decision.forget = stop.iter().filter(|key| idle(key)).cloned().collect();

    if stream_cap == 0 {
        // Combined watch budget is explicitly disabled (0): retire all
        // remaining scan watches while keeping fresh ones in `wanted`.
        let extra: Vec<String> = {
            let stop_set: HashSet<&str> = stop.iter().map(String::as_str).collect();
            watched
                .iter()
                .filter(|k| !stop_set.contains(k.as_str()))
                .cloned()
                .collect()
        };
        stop.extend(extra);
        stop.sort();
    } else if scan_only_groups > stream_cap {
        // Retire the least-recently-requested scan-only watches to stay within
        // the dynamic Tier 3 cap while keeping zero-cost shared-group watches.
        let stop_set: HashSet<&str> = stop.iter().map(String::as_str).collect();
        let mut surviving_scan_only: Vec<&String> = scan_only_watched
            .iter()
            .filter(|k| !stop_set.contains(k.as_str()))
            .collect();
        surviving_scan_only
            .sort_by(|a, b| wanted.get(a).cmp(&wanted.get(b)).then_with(|| a.cmp(b)));
        let excess = scan_only_groups.saturating_sub(stream_cap);
        for key in surviving_scan_only.into_iter().take(excess) {
            stop.push(key.clone());
        }
        stop.sort();
    }

    if let Some(key) = asked {
        if !idle(key) && !watched.contains(key) && !tab_covers(key) && !asked_in_cooldown {
            if asked_can_admit {
                decision.start = Some(key.to_string());
            } else if !asked_has_group && stream_cap > 0 {
                // LRU preemption: when Tier 3 is at its stream-group floor/cap,
                // evict a strictly colder scan-only watch so hot worktrees stay
                // vouched.
                let stop_set: HashSet<&str> = stop.iter().map(String::as_str).collect();
                let asked_at = wanted.get(key);
                let victim = scan_only_watched
                    .iter()
                    .filter(|k| !stop_set.contains(k.as_str()))
                    .filter(|k| match (wanted.get(k), asked_at) {
                        (Some(vt), Some(at)) => vt < at,
                        (None, Some(_)) => true,
                        _ => false,
                    })
                    .min_by(|a, b| wanted.get(a).cmp(&wanted.get(b)).then_with(|| a.cmp(b)))
                    .cloned();
                if let Some(victim_key) = victim {
                    stop.push(victim_key);
                    stop.sort();
                    decision.start = Some(key.to_string());
                }
            }
        }
    }
    decision.stop = stop;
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
        crate::watcher::start_watch_observed(
            &state,
            root.to_string_lossy().into_owned(),
            |_| {},
            |_| {},
        )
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
        crate::watcher::unwatch(&state, root.to_string_lossy().into_owned()).unwrap();
    }

    #[test]
    fn default_combined_budget_caps_scan_watches_and_retires_excess_as_tabs_grow() {
        let now = Instant::now();
        let combined_cap = parse_combined_cap(None);
        assert_eq!(combined_cap, DEFAULT_COMBINED_WATCH_CAP);
        assert_eq!(effective_cap(24, combined_cap), 8);

        // With 24 active tabs and GITPULSE_MAX_COMBINED_WATCHES unset (32),
        // plan_with_cap admits at most 8 scan watches (32 combined total).
        let mut wanted: HashMap<String, Instant> = HashMap::new();
        let mut watched: HashSet<String> = HashSet::new();
        for i in 0..12 {
            let key = format!("/scan-{i:02}");
            wanted.insert(
                key.clone(),
                now.checked_sub(Duration::from_secs((12 - i) as u64))
                    .unwrap_or(now),
            );
            let decision = plan_with_cap(
                Some(&key),
                &wanted,
                &watched,
                |_| false,
                24,
                combined_cap,
                now,
            );
            if i < 8 {
                assert_eq!(
                    decision.start.as_deref(),
                    Some(key.as_str()),
                    "slot {i} should be admitted within 32 combined budget"
                );
                watched.insert(key);
            } else {
                assert_eq!(
                    decision.start, None,
                    "slot {i} must be refused once 24 tabs + 8 scans hit 32 combined budget"
                );
            }
        }
        assert_eq!(watched.len(), 8);

        // As active tab count grows from 24 to 28, 4 excess scan watches (the
        // oldest-wanted ones) are retired automatically without being forgotten.
        let retire = plan_with_cap(None, &wanted, &watched, |_| false, 28, combined_cap, now);
        assert_eq!(retire.stop.len(), 4);
        assert_eq!(
            retire.stop,
            vec!["/scan-00", "/scan-01", "/scan-02", "/scan-03"]
        );
        assert!(
            retire.forget.is_empty(),
            "budget-retired scan watches stay wanted so they can resume when tabs close"
        );
        for key in &retire.stop {
            watched.remove(key);
        }
        assert_eq!(watched.len(), 4);

        // At 32 active tabs, the reserved Tier 3 floor keeps the 4 hottest
        // scan watches active instead of starving them to 0, while refusing
        // additional scan watches above the floor.
        let full_tabs = plan_with_cap(
            Some("/scan-08"),
            &wanted,
            &watched,
            |_| false,
            32,
            combined_cap,
            now,
        );
        assert_eq!(full_tabs.stop.len(), 0);
        assert_eq!(full_tabs.start, None);

        // Explicitly disabling combined cap (0) retires all remaining scan watches.
        let disabled = plan_with_cap(Some("/scan-08"), &wanted, &watched, |_| false, 32, 0, now);
        assert_eq!(disabled.stop.len(), 4);
        assert_eq!(disabled.start, None);
    }

    #[test]
    fn combined_cap_env_override_is_honored_and_invalid_falls_back_to_default() {
        assert_eq!(parse_combined_cap(None), DEFAULT_COMBINED_WATCH_CAP);
        assert_eq!(parse_combined_cap(Some("")), DEFAULT_COMBINED_WATCH_CAP);
        assert_eq!(
            parse_combined_cap(Some("not-a-num")),
            DEFAULT_COMBINED_WATCH_CAP
        );
        assert_eq!(parse_combined_cap(Some("0")), 0);
        assert_eq!(parse_combined_cap(Some(" 48 ")), 48);
        assert_eq!(effective_cap(24, parse_combined_cap(Some("48"))), 24);
        assert_eq!(
            effective_cap(0, parse_combined_cap(Some("96"))),
            SCAN_WATCH_CAP,
            "scan watches remain bounded by SCAN_WATCH_CAP"
        );
        assert_eq!(effective_cap(24, parse_combined_cap(Some("0"))), 0);
    }

    #[test]
    fn nothing_is_watched_until_the_app_installs_it() {
        // The unit-test process never runs the app's setup.
        want(Path::new("/definitely/not/installed"));
        assert!(installed().get().is_none());
    }

    #[test]
    fn scan_watch_vouches_idle_worktrees_cross_platform_and_stops_on_enospc_or_root_move() {
        use super::super::common_dir_hub::CommonDirHub;
        use super::super::debouncer::WatchDegradationKind;
        use super::super::multiplexer::DEFAULT_LINUX_INOTIFY_BUDGET;
        use super::super::vouch::{self, test_seam::install_test_multiplexer};

        let temp = tempfile::TempDir::new().unwrap();
        let parent = temp.path().canonicalize().unwrap();
        let wt_enospc = parent.join("wt-enospc");
        let wt_moved = parent.join("wt-moved");
        std::fs::create_dir_all(&wt_enospc).unwrap();
        std::fs::create_dir_all(&wt_moved).unwrap();

        let (tx, _rx) = sync_channel::<ScanMsg>(QUEUE);
        let mux = WorktreeWatchMultiplexer::with_config(
            Arc::new(CommonDirHub::new()),
            DEFAULT_LINUX_INOTIFY_BUDGET,
            true,
        );
        let _guard = install_test_multiplexer(&mux);
        let controller = Arc::clone(mux.controller());
        let scan = ScanWatches {
            mux: Arc::clone(&mux),
            tabs: WatcherState::default(),
            controller,
            wanted: Mutex::new(BoundedWantedLru::new(DEFAULT_WANTED_CAPACITY)),
            requests: tx,
        };

        let now = Instant::now();
        for dir in [&wt_enospc, &wt_moved] {
            let key = dir.to_string_lossy().into_owned();
            scan.wanted.lock().unwrap().insert(key.clone(), now);
            scan.step(Some(key), now);
        }

        assert_eq!(mux.group_count(), 1, "sibling worktrees share 1 stream");
        let v_enospc = vouch::voucher_for(&wt_enospc)
            .expect("scan watch must vouch idle worktree on macOS, Linux, and Windows");
        let v_moved =
            vouch::voucher_for(&wt_moved).expect("scan watch must vouch second idle worktree");

        let epoch_enospc = v_enospc.cover(now).expect("covered");
        let epoch_moved = v_moved.cover(now).expect("covered");
        assert!(v_enospc.vouches(epoch_enospc, now, now));
        assert!(v_moved.vouches(epoch_moved, now, now));

        // Moving wt_moved invalidates vouching immediately via root identity.
        std::fs::rename(&wt_moved, parent.join("wt-moved-away")).unwrap();
        assert!(
            !v_moved.vouches(epoch_moved, now, now),
            "moved root must stop vouching immediately"
        );
        assert!(v_moved.cover(now).is_none());

        // Linux ENOSPC fallback records InotifyWatchLimit and stops vouching immediately.
        mux.simulate_inotify_enospc(&wt_enospc);
        assert!(
            vouch::voucher_for(&wt_enospc).is_none(),
            "degraded worktree must not return a voucher"
        );
        assert!(
            !v_enospc.vouches(epoch_enospc, now, now),
            "existing voucher must stop vouching immediately on ENOSPC"
        );
        let diags = mux.diagnostics();
        assert!(diags.iter().any(|d| d
            .degraded
            .as_ref()
            .is_some_and(|deg| deg.kind == WatchDegradationKind::InotifyWatchLimit)));
    }

    #[test]
    fn thirty_two_active_tabs_and_fifty_sibling_worktrees_keep_scan_watches_vouched_below_cap() {
        use super::super::vouch::{self, test_seam::install_test_multiplexer};
        use crate::test_support::git_in;

        let temp = tempfile::TempDir::new().unwrap();
        let parent = temp.path().canonicalize().unwrap();
        let mut worktrees = Vec::with_capacity(50);
        for i in 0..50 {
            let wt = parent.join(format!("wt-{i:02}"));
            std::fs::create_dir_all(wt.join("src")).unwrap();
            git_in(&wt, &["init", "-q", "-b", "main"]);
            worktrees.push(wt);
        }

        let tabs = WatcherState::default();
        let mux = tabs.multiplexer();
        let _guard = install_test_multiplexer(&mux);

        // Open 32 active tab watches across sibling worktrees.
        for wt in &worktrees[..32] {
            crate::watcher::start_watch_observed(
                &tabs,
                wt.to_string_lossy().into_owned(),
                |_| {},
                |_| {},
            )
            .expect("start tab watch");
        }
        assert_eq!(tabs.watched_roots().len(), 32);
        assert_eq!(
            tabs.stream_count(),
            1,
            "32 sibling tab watches must share 1 multiplexed stream group"
        );
        assert_eq!(
            effective_cap(tabs.stream_count(), DEFAULT_COMBINED_WATCH_CAP),
            DEFAULT_COMBINED_WATCH_CAP - 1,
            "stream-group budgeting leaves 31 streams of headroom instead of 0"
        );

        let (tx, _rx) = sync_channel::<ScanMsg>(QUEUE);
        let scan = ScanWatches {
            mux: Arc::clone(&mux),
            tabs: tabs.clone(),
            controller: tabs.controller(),
            wanted: Mutex::new(BoundedWantedLru::new(DEFAULT_WANTED_CAPACITY)),
            requests: tx,
        };

        // Request scan watches for all 50 sibling worktrees.
        let now = Instant::now();
        for wt in &worktrees {
            let key = wt.to_string_lossy().into_owned();
            scan.wanted.lock().unwrap().insert(key.clone(), now);
            scan.step(Some(key), now);
        }

        assert!(
            mux.group_count() < DEFAULT_COMBINED_WATCH_CAP,
            "multiplexed stream count ({}) must stay strictly below combined cap ({})",
            mux.group_count(),
            DEFAULT_COMBINED_WATCH_CAP
        );
        assert_eq!(mux.group_count(), 1);
        assert_eq!(
            mux.scan_watched_roots().len(),
            18,
            "all 18 non-tab sibling worktrees must remain actively scan-watched"
        );

        for wt in &worktrees[32..] {
            let voucher = vouch::voucher_for(wt)
                .unwrap_or_else(|| panic!("scan watch must remain vouched for {}", wt.display()));
            let epoch = voucher.cover(now).expect("covered");
            assert!(voucher.vouches(epoch, now, now));
        }

        crate::watcher::unwatch_all(&tabs).expect("unwatch all tabs");
    }

    #[test]
    fn bounded_wanted_lru_evicts_expired_and_oldest_entries_even_when_admission_blocked() {
        use super::super::common_dir_hub::CommonDirHub;
        use super::super::multiplexer::DEFAULT_LINUX_INOTIFY_BUDGET;

        let t0 = Instant::now();
        let mut lru = BoundedWantedLru::new(3);
        assert!(lru.is_empty());
        assert_eq!(lru.capacity(), 3);
        lru.insert("/a".into(), t0);
        lru.insert("/b".into(), t0 + Duration::from_secs(1));
        lru.insert("/c".into(), t0 + Duration::from_secs(2));
        // Refresh /a so /b becomes the least-recently-used entry.
        lru.insert("/a".into(), t0 + Duration::from_secs(3));
        // Inserting /d at capacity evicts /b in O(1).
        lru.insert("/d".into(), t0 + Duration::from_secs(4));
        assert_eq!(lru.len(), 3);
        assert!(lru.get("/b").is_none(), "/b must be evicted as LRU");
        assert!(lru.get("/a").is_some());
        assert!(lru.get("/c").is_some());
        assert!(lru.get("/d").is_some());

        // Now verify `ScanWatches::step_with_combined_cap` evicts expired
        // entries even when admission is completely blocked (`combined_cap = 0`,
        // `decision.stop.is_empty()`), with zero full-map clones (`BoundedWantedLru`
        // does not implement `Clone`).
        let (tx, _rx) = sync_channel::<ScanMsg>(QUEUE);
        let mux = WorktreeWatchMultiplexer::with_config(
            Arc::new(CommonDirHub::new()),
            DEFAULT_LINUX_INOTIFY_BUDGET,
            false,
        );
        let controller = Arc::clone(mux.controller());
        let scan = ScanWatches {
            mux,
            tabs: WatcherState::default(),
            controller,
            wanted: Mutex::new(BoundedWantedLru::new(4)),
            requests: tx,
        };

        let stale = t0;
        let fresh = t0 + SCAN_WATCH_IDLE + Duration::from_secs(5);
        {
            let mut wanted = scan.wanted.lock().unwrap();
            wanted.insert("/stale-1".into(), stale);
            wanted.insert("/stale-2".into(), stale);
            wanted.insert("/fresh-1".into(), fresh);
        }

        // Admission is blocked (`combined_cap = 0`) and nothing is watched
        // (`decision.stop` is empty), yet stale entries MUST still be evicted.
        scan.step_with_combined_cap(None, 0, fresh);
        let wanted = scan.wanted.lock().unwrap();
        assert_eq!(
            wanted.len(),
            1,
            "expired entries must be evicted even when admission is blocked"
        );
        assert!(wanted.get("/stale-1").is_none());
        assert!(wanted.get("/stale-2").is_none());
        assert!(wanted.get("/fresh-1").is_some());
    }

    #[test]
    fn evicted_tier3_worktree_does_not_thrash_under_back_to_back_scan_bursts() {
        use super::super::budget_controller::WatcherBudgetController;
        use super::super::common_dir_hub::CommonDirHub;
        use super::super::linux_budget::LinuxInotifyBudget;

        let temp = tempfile::TempDir::new().unwrap();
        let parent = temp.path().canonicalize().unwrap();
        let wt_evicted = parent.join("wt-evicted");
        std::fs::create_dir_all(&wt_evicted).unwrap();

        let cooldown = Duration::from_secs(30);
        let budget = Arc::new(LinuxInotifyBudget::new(128));
        let controller = Arc::new(WatcherBudgetController::with_config(
            Arc::clone(&budget),
            DEFAULT_TIER3_SCAN_FLOOR,
            cooldown,
        ));
        let hub = Arc::new(CommonDirHub::with_budget(budget));
        let mux = WorktreeWatchMultiplexer::with_controller(hub, Arc::clone(&controller), false);

        let (tx, _rx) = sync_channel::<ScanMsg>(QUEUE);
        let scan = ScanWatches {
            mux: Arc::clone(&mux),
            tabs: WatcherState::default(),
            controller: Arc::clone(&controller),
            wanted: Mutex::new(BoundedWantedLru::new(DEFAULT_WANTED_CAPACITY)),
            requests: tx,
        };

        let key = wt_evicted.to_string_lossy().into_owned();
        let t0 = Instant::now();
        // Record eviction at t0 (as Linux reclamation does).
        controller.record_eviction(&key, t0);

        // Simulate 10 back-to-back scan bursts inside the cooldown window.
        for burst in 0..10u64 {
            let now = t0 + Duration::from_secs(burst * 2);
            scan.wanted.lock().unwrap().insert(key.clone(), now);
            scan.step_with_combined_cap(Some(key.clone()), DEFAULT_COMBINED_WATCH_CAP, now);
            assert!(
                mux.scan_watched_roots().is_empty(),
                "burst {burst}: evicted Tier 3 worktree must not re-register during cooldown"
            );
        }

        // Once the cooldown expires, the next scan cleanly re-admits it.
        let after_cooldown = t0 + cooldown + Duration::from_secs(1);
        scan.wanted
            .lock()
            .unwrap()
            .insert(key.clone(), after_cooldown);
        scan.step_with_combined_cap(
            Some(key.clone()),
            DEFAULT_COMBINED_WATCH_CAP,
            after_cooldown,
        );
        assert_eq!(
            mux.scan_watched_roots(),
            vec![key],
            "worktree must re-admit cleanly after cooldown elapses"
        );
    }
}
