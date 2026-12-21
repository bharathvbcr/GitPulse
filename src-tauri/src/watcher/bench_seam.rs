// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The one door `benches/watcher.rs` uses to reach the event classifier.
//!
//! `record_event_signal` is the per-event decision inside the debounce loop
//! (does this filesystem event name a change worth a refresh, and of what
//! class), and `IgnoreRules` is the repository-specific half of it. Both are
//! private on purpose: nothing outside this module should classify events
//! except the watch loop. A bench is a separate crate, so without a door it
//! could measure neither, and a classifier that regresses from linear to
//! quadratic in the ignore list would be found by a user.
//!
//! This builds the same `IgnoreRules` the loop builds (from `git ls-files -o -i
//! --directory -z` output, through the same parser) and calls the same
//! function; it adds no logic of its own.
//!
//! [`start_idle_watch`] is the second door, for `benches/idle_wakeups.rs`: the
//! public `start_watch` needs a real window system's `AppHandle`, which a bench
//! does not have, and what that bench measures is the loop itself. It starts
//! the same session `start_watch` does, with callbacks that drop what they are
//! told.

use crate::ipc_error::CommandError;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use notify::Event;

use super::common_dir_hub::{
    CommonDirHub, HubEntry, RefInterest, SubscriberPriority, SubscriberSink,
};
use super::filter::EventFilter;
use super::linux_budget::plan_linux_common_dir_watches;
use super::multiplexer::{WorktreeWatchMultiplexer, DEFAULT_LINUX_INOTIFY_BUDGET};
use super::{
    parse_ignored_directories, record_event_signal, start_watch_observed, ChangeAccumulator,
    IgnoreRules, WatcherState,
};

/// Starts a real watch session on `repo_path` whose announcements go nowhere.
pub fn start_idle_watch(state: &WatcherState, repo_path: &str) -> Result<String, CommandError> {
    start_watch_observed(state, repo_path.to_owned(), |_| {}, |_| {})
}

/// A worktree's classifier: its ignore rules and the path facts the loop holds.
pub struct StormClassifier {
    rules: IgnoreRules,
    internal_roots: Vec<PathBuf>,
    worktree: PathBuf,
    worktree_canonical: Option<PathBuf>,
}

/// What classifying one burst did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StormOutcome {
    /// Events the classifier admitted as signal.
    pub admitted: u64,
    /// Events it dropped as noise.
    pub dropped: u64,
    /// Distinct changed paths one debounce window recorded (bounded).
    pub paths_recorded: u64,
    /// Distinct change classes the window recorded.
    pub kinds: u64,
    /// The window's path list hit its bound.
    pub truncated: bool,
}

impl StormClassifier {
    /// `ignored_directories_z` is `git ls-files -o -i --directory --exclude-standard -z`
    /// output. `ignored_prefixes` reports how many the parser kept.
    pub fn new(worktree: &Path, git_dir: &Path, ignored_directories_z: &str) -> (Self, usize) {
        let (prefixes, truncated) = parse_ignored_directories(ignored_directories_z);
        let kept = prefixes.len();
        let rules = IgnoreRules {
            prefixes,
            files: Default::default(),
            dirs: Vec::new(),
            load_error: None,
            truncated,
        };
        (
            Self {
                rules,
                internal_roots: vec![git_dir.to_path_buf()],
                worktree: worktree.to_path_buf(),
                worktree_canonical: worktree.canonicalize().ok(),
            },
            kept,
        )
    }

    /// Classifies `events` as one debounce window.
    pub fn classify(&self, events: &[Event]) -> StormOutcome {
        let mut window = ChangeAccumulator::default();
        let mut admitted = 0u64;
        for event in events {
            if record_event_signal(
                event,
                &self.internal_roots,
                &self.worktree,
                self.worktree_canonical.as_deref(),
                &self.rules,
                &mut window,
            ) {
                admitted += 1;
            }
        }
        StormOutcome {
            admitted,
            dropped: events.len() as u64 - admitted,
            paths_recorded: window.paths.len() as u64,
            kinds: window.kinds.len() as u64,
            truncated: window.truncated,
        }
    }
}

/// Outcome of one 50-worktree multiplexed dispatch and cross-platform vouching
/// benchmark pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiplexBenchOutcome {
    pub worktrees: u64,
    pub streams: u64,
    pub events: u64,
    pub vouched_idle: u64,
    pub invalidated: u64,
}

/// Benchmark harness for [`WorktreeWatchMultiplexer`] routing a burst across
/// sibling worktrees sharing one parent root and verifying `PollSkip` vouching.
pub struct MultiplexBenchHarness {
    parent: PathBuf,
    mux: Arc<WorktreeWatchMultiplexer>,
    filters: Vec<Arc<EventFilter>>,
}

impl MultiplexBenchHarness {
    /// Registers every worktree root under `parent` into a single multiplexed
    /// group (without opening OS watcher threads so dispatch throughput is
    /// measured deterministically).
    pub fn new(parent: &Path, worktrees: &[PathBuf]) -> Result<Self, String> {
        let mux = WorktreeWatchMultiplexer::with_config(
            Arc::new(CommonDirHub::new()),
            DEFAULT_LINUX_INOTIFY_BUDGET,
            false,
        );
        let mut filters = Vec::with_capacity(worktrees.len());
        for wt in worktrees {
            let filter = mux.register_worktree(wt, None, None, RefInterest::default())?;
            filters.push(filter);
        }
        Ok(Self {
            parent: parent.to_path_buf(),
            mux,
            filters,
        })
    }

    pub fn stream_count(&self) -> usize {
        self.mux.group_count()
    }

    /// Takes a `PollSkip` cover epoch for every registered worktree, dispatches
    /// `events` through the multiplexer, and checks how many idle worktrees
    /// remain vouched vs. how many edited worktrees were invalidated.
    pub fn dispatch_and_vouch(&self, events: &[Event]) -> MultiplexBenchOutcome {
        let now = Instant::now();
        let epochs: Vec<Option<u64>> = self
            .filters
            .iter()
            .map(|f| f.skip().cover_for_cell(now))
            .collect();
        for event in events {
            self.mux.dispatch_event(&self.parent, Ok(event.clone()));
        }
        let mut vouched_idle = 0u64;
        let mut invalidated = 0u64;
        for (filter, epoch) in self.filters.iter().zip(epochs) {
            if let Some(ep) = epoch {
                if filter.skip().vouch_for_cell(ep, now, now) {
                    vouched_idle += 1;
                } else {
                    invalidated += 1;
                }
            }
        }
        MultiplexBenchOutcome {
            worktrees: self.filters.len() as u64,
            streams: self.mux.group_count() as u64,
            events: events.len() as u64,
            vouched_idle,
            invalidated,
        }
    }
}

/// Outcome of routing a ref event burst through [`CommonDirFanoutBench`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FanoutOutcome {
    /// Total subscriber deliveries across the burst.
    pub wakeups: u64,
    /// Deliveries suppressed by the shared-ref coalescing window.
    pub coalesced_drops: u64,
    /// Deliveries filtered out by branch/priority interest.
    pub filtered_drops: u64,
    /// Deliveries to active UI tab subscribers.
    pub active_tab_wakeups: u64,
    /// Deliveries to background parked scan subscribers.
    pub parked_scan_wakeups: u64,
}

/// Deterministic `CommonDirHub` fan-out harness for `benches/watcher.rs`.
///
/// Subscribes `worktrees` worktrees (1 repo-wide active tab plus `worktrees - 1`
/// linked worktrees split across `active_tabs` active tabs and the rest as
/// parked scan watches) without starting any OS file-watcher stream.
pub struct CommonDirFanoutBench {
    entry: HubEntry,
    _counters: Vec<Arc<AtomicU64>>,
}

impl CommonDirFanoutBench {
    /// Builds a `HubEntry` with `worktrees` subscribers (`active_tabs` active
    /// tabs including the repo-wide main view, and the remainder parked scans).
    pub fn new(common_dir: &Path, worktrees: usize, active_tabs: usize) -> Self {
        let entry = HubEntry::new(common_dir.to_path_buf());
        let mut counters = Vec::with_capacity(worktrees);
        if worktrees == 0 {
            return Self {
                entry,
                _counters: counters,
            };
        }

        // Subscriber 0: repo-wide active tab view on refs/heads/main.
        let wide_counter = Arc::new(AtomicU64::new(0));
        entry.add_subscriber_with_priority(
            1,
            SubscriberSink::Counter(Arc::downgrade(&wide_counter)),
            Arc::new(RwLock::new(RefInterest {
                tracked_branch: Some("refs/heads/main".to_string()),
                base_ref: None,
                repo_wide: true,
            })),
            SubscriberPriority::ActiveTab,
        );
        counters.push(wide_counter);

        for i in 1..worktrees {
            let counter = Arc::new(AtomicU64::new(0));
            let priority = if i < active_tabs {
                SubscriberPriority::ActiveTab
            } else {
                SubscriberPriority::ParkedScan
            };
            entry.add_subscriber_with_priority(
                (i + 1) as u64,
                SubscriberSink::Counter(Arc::downgrade(&counter)),
                Arc::new(RwLock::new(RefInterest {
                    tracked_branch: Some(format!("refs/heads/wt-{i:02}")),
                    base_ref: Some("refs/heads/main".to_string()),
                    repo_wide: false,
                })),
                priority,
            );
            counters.push(counter);
        }

        Self {
            entry,
            _counters: counters,
        }
    }

    /// Routes `events` as a rapid burst spaced by `step_ms` milliseconds
    /// starting from `base_time`, resetting coalescing state first so every
    /// benchmark sample is deterministic.
    pub fn run_burst(&self, events: &[Event], base_time: Instant, step_ms: u64) -> FanoutOutcome {
        self.entry.reset_coalesce_state();
        let mut out = FanoutOutcome {
            wakeups: 0,
            coalesced_drops: 0,
            filtered_drops: 0,
            active_tab_wakeups: 0,
            parked_scan_wakeups: 0,
        };
        for (idx, event) in events.iter().enumerate() {
            let at = base_time + Duration::from_millis((idx as u64) * step_ms);
            let stats = self.entry.handle_event_at(Ok(event.clone()), at);
            out.wakeups += stats.delivered;
            out.coalesced_drops += stats.coalesced_drops;
            out.filtered_drops += stats.filtered_drops;
            out.active_tab_wakeups += stats.active_tab_delivered;
            out.parked_scan_wakeups += stats.parked_scan_delivered;
        }
        out
    }
}

/// Summary of planning Linux `inotify` watches for a Git `<common_dir>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxCommonDirPlanOutcome {
    pub descriptors_needed: usize,
    pub excluded_dirs: usize,
    pub registered_paths: usize,
    pub budget_exceeded: bool,
}

/// Plans Linux `inotify` watch registrations for `common_dir` under `budget`
/// using the production shared planner.
pub fn plan_linux_common_dir_bench(common_dir: &Path, budget: usize) -> LinuxCommonDirPlanOutcome {
    let plan = plan_linux_common_dir_watches(common_dir, budget);
    LinuxCommonDirPlanOutcome {
        descriptors_needed: plan.descriptors_needed,
        excluded_dirs: plan.excluded_dirs,
        registered_paths: plan.paths.len(),
        budget_exceeded: plan.budget_exceeded,
    }
}
