// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Multiplexed native worktree watcher hub.
//!
//! Watching 50+ sibling worktrees individually opens 50+ native streams (and
//! hits `SCAN_WATCH_CAP = 32` on macOS, leaving worktrees 33+ unvouched).
//! [`WorktreeWatchMultiplexer`] groups worktrees sharing a repo root or common
//! parent directory onto **one** native `RecommendedWatcher` stream and routes
//! each filesystem event to its owning worktree's [`EventFilter`] and
//! [`super::skip::PollSkip`] epoch by longest-prefix path match.
//!
//! Platform coverage:
//! - **macOS (FSEvents)** and **Windows (`ReadDirectoryChangesW`)**: one
//!   kernel-recursive stream on the shared parent root covers all sibling
//!   worktrees.
//! - **Linux (`inotify`)**: one `inotify` watcher instance per shared parent
//!   group, bounded by a configurable directory-descriptor budget
//!   ([`DEFAULT_LINUX_INOTIFY_BUDGET`]) that excludes `.git` and build output
//!   directories (`target`, `node_modules`, etc.) *before* registering
//!   subdirectories. Exceeding the budget or hitting `ENOSPC`
//!   (`MaxFilesWatch`) records [`WatchDegradationKind::InotifyWatchLimit`] and
//!   immediately degrades affected filters to non-recursive so vouching stops
//!   and scans fall back cleanly to normal `git status` reads.
//!
//! Shared Git ref writes (`refs/heads/*`, `packed-refs`, `refs/remotes/*`) are
//! routed through [`CommonDirHub`] with [`RefInterest`] filtering and burst
//! coalescing. Native callback threads never spawn `git` subprocesses.

use super::budget_controller::{WatchTier, WatcherBudgetController};
use super::common_dir_hub::{
    CommonDirHub, CommonDirSubscription, RefInterest, DEFAULT_REF_COALESCE_WINDOW,
};
use super::debouncer::{
    is_inotify_watch_limit_error, Forwarder, WatchDegradation, WatchDegradationKind,
};
use super::filter::EventFilter;
pub(crate) use super::linux_budget::{
    plan_linux_worktree_watches, LinuxInotifyBudget, LinuxWatchPlan, DEFAULT_LINUX_INOTIFY_BUDGET,
};
use super::{IgnoreRules, RepoWatchDiagnostic};
use crate::supervisor::lock_or_recover;
use notify::{Config, Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};
use std::time::{Duration, Instant};

/// Computes the shared parent directory for `worktree_root` when safe to
/// multiplex, falling back to `worktree_root` itself for shallow paths (e.g.
/// directly under `/` or `/tmp`).
pub(crate) fn multiplex_group_root(worktree_root: &Path) -> PathBuf {
    let Some(parent) = worktree_root.parent() else {
        return worktree_root.to_path_buf();
    };
    let normal_components = parent
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .count();
    if normal_components >= 2 {
        parent.to_path_buf()
    } else {
        worktree_root.to_path_buf()
    }
}

/// One registered worktree inside a [`MultiplexGroup`].
struct WorktreeSlot {
    id: u64,
    root: PathBuf,
    filter: Arc<EventFilter>,
    forwarder: Mutex<Option<Weak<Forwarder>>>,
    has_tab: AtomicBool,
    has_scan: AtomicBool,
    /// Current priority tier (`WatchTier as u8`) for reclamation decisions.
    tier: AtomicU8,
    /// Logical recency counter updated on registration/access so Linux
    /// descriptor reclamation evicts the least-recently-used Tier 3 watch.
    last_used: AtomicU64,
    /// Linux `inotify` watch paths registered for this slot in the group's
    /// `RecommendedWatcher`, unwatched on [`MultiplexGroup::remove_slot`].
    linux_watched_paths: Mutex<Vec<PathBuf>>,
    /// Number of Linux `inotify` directory descriptors accounted against
    /// `MultiplexGroup::linux_descriptors_used` for this slot.
    linux_descriptors: AtomicUsize,
    /// Kept alive for the lifetime of the slot so `CommonDirHub` routes shared
    /// ref events into `filter` and unsubscribes automatically on drop.
    _common_sub: Mutex<Option<CommonDirSubscription>>,
}

/// RAII guard ensuring pre-reserved Linux `inotify` descriptors are released
/// back to [`LinuxInotifyBudget`] if native registration fails or unwinds.
struct LinuxBudgetReservation<'a> {
    budget: &'a LinuxInotifyBudget,
    count: usize,
    committed: bool,
}

impl<'a> LinuxBudgetReservation<'a> {
    fn new(budget: &'a LinuxInotifyBudget, count: usize) -> Self {
        Self {
            budget,
            count,
            committed: false,
        }
    }

    fn commit(mut self) -> usize {
        self.committed = true;
        self.count
    }
}

impl Drop for LinuxBudgetReservation<'_> {
    fn drop(&mut self) {
        if !self.committed && self.count > 0 {
            self.budget.release(self.count);
        }
    }
}

/// Outcome of planning and reserving Linux `inotify` descriptors for a slot
/// before acquiring [`MultiplexGroup::watcher`].
enum PreparedLinuxPlan<'a> {
    Reserved {
        plan: LinuxWatchPlan,
        reservation: LinuxBudgetReservation<'a>,
    },
    Degraded {
        remaining: usize,
    },
}

impl WorktreeSlot {
    fn deliver(&self, res: Result<Event, notify::Error>) {
        let forwarder = lock_or_recover(&self.forwarder)
            .as_ref()
            .and_then(Weak::upgrade);
        if let Some(forwarder) = forwarder {
            if !forwarder.shares_filter(&self.filter) {
                let _ = self.filter.admit(&res);
            }
            forwarder.deliver(res);
        } else {
            let _ = self.filter.admit(&res);
        }
    }
}

/// Path-component prefix trie for O(depth) zero-allocation longest-prefix
/// worktree lookup on the native callback thread.
#[derive(Default)]
struct TrieNode {
    slot: Option<Arc<WorktreeSlot>>,
    children: HashMap<OsString, TrieNode>,
}

#[derive(Default)]
struct PrefixTrie {
    root: TrieNode,
}

impl PrefixTrie {
    fn insert(&mut self, relative: &Path, slot: Arc<WorktreeSlot>) {
        let mut node = &mut self.root;
        for component in relative.components() {
            if let Component::Normal(part) = component {
                node = node.children.entry(part.to_os_string()).or_default();
            }
        }
        node.slot = Some(slot);
    }

    fn remove(&mut self, relative: &Path, id: u64) {
        let parts: Vec<OsString> = relative
            .components()
            .filter_map(|c| match c {
                Component::Normal(part) => Some(part.to_os_string()),
                _ => None,
            })
            .collect();
        Self::remove_rec(&mut self.root, &parts, id);
    }

    fn remove_rec(node: &mut TrieNode, parts: &[OsString], id: u64) -> bool {
        if let Some((head, tail)) = parts.split_first() {
            if let Some(child) = node.children.get_mut(head) {
                if Self::remove_rec(child, tail, id) {
                    node.children.remove(head);
                }
            }
        } else if node.slot.as_ref().is_some_and(|s| s.id == id) {
            node.slot = None;
        }
        node.slot.is_none() && node.children.is_empty()
    }

    /// Finds the longest registered worktree prefix for `relative` with zero
    /// heap allocations.
    fn longest_prefix(&self, relative: &Path) -> Option<Arc<WorktreeSlot>> {
        let mut node = &self.root;
        let mut best: Option<&Arc<WorktreeSlot>> = node.slot.as_ref();
        for component in relative.components() {
            let Component::Normal(part) = component else {
                break;
            };
            let Some(next) = node.children.get(part) else {
                break;
            };
            node = next;
            if let Some(slot) = node.slot.as_ref() {
                best = Some(slot);
            }
        }
        best.cloned()
    }
}

/// One shared native watcher stream covering all worktrees beneath `group_root`.
struct MultiplexGroup {
    group_root: PathBuf,
    group_canonical: Option<PathBuf>,
    trie: RwLock<PrefixTrie>,
    slots: RwLock<HashMap<u64, Arc<WorktreeSlot>>>,
    watcher: Mutex<Option<RecommendedWatcher>>,
    degradation: Mutex<Option<WatchDegradation>>,
    linux_budget: Arc<LinuxInotifyBudget>,
}

impl MultiplexGroup {
    fn new(group_root: PathBuf, linux_budget: Arc<LinuxInotifyBudget>) -> Self {
        let group_canonical = group_root.canonicalize().ok();
        Self {
            group_root,
            group_canonical,
            trie: RwLock::new(PrefixTrie::default()),
            slots: RwLock::new(HashMap::new()),
            watcher: Mutex::new(None),
            degradation: Mutex::new(None),
            linux_budget,
        }
    }

    fn relative_to_group<'a>(&self, path: &'a Path) -> Option<&'a Path> {
        path.strip_prefix(&self.group_root).ok().or_else(|| {
            self.group_canonical
                .as_deref()
                .and_then(|canon| path.strip_prefix(canon).ok())
        })
    }

    fn insert_slot(&self, slot: Arc<WorktreeSlot>) {
        let relative = self
            .relative_to_group(&slot.root)
            .unwrap_or_else(|| Path::new(""))
            .to_path_buf();
        self.trie
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(&relative, Arc::clone(&slot));
        self.slots
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(slot.id, slot);
    }

    fn remove_slot(&self, id: u64) -> bool {
        let removed = self
            .slots
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
        if let Some(slot) = removed {
            let relative = self
                .relative_to_group(&slot.root)
                .unwrap_or_else(|| Path::new(""))
                .to_path_buf();
            self.trie
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&relative, id);
            if cfg!(target_os = "linux") {
                let paths = std::mem::take(&mut *lock_or_recover(&slot.linux_watched_paths));
                if !paths.is_empty() {
                    let mut guard = lock_or_recover(&self.watcher);
                    if let Some(watcher) = guard.as_mut() {
                        for path in paths.iter().rev() {
                            let _ = watcher.unwatch(path);
                        }
                    }
                }
                let descriptors = slot.linux_descriptors.swap(0, Ordering::AcqRel);
                self.linux_budget.release(descriptors);
                if self.linux_budget.used() < self.linux_budget.limit() {
                    let any_degraded = self
                        .slots
                        .read()
                        .unwrap_or_else(PoisonError::into_inner)
                        .values()
                        .any(|s| !s.filter.recursive());
                    if !any_degraded {
                        let mut diag = lock_or_recover(&self.degradation);
                        if diag
                            .as_ref()
                            .is_some_and(|d| d.kind == WatchDegradationKind::InotifyWatchLimit)
                        {
                            *diag = None;
                        }
                    }
                }
            }
            slot.filter.skip().end();
            drop(lock_or_recover(&slot._common_sub).take());
        }
        self.slots
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .is_empty()
    }

    fn stop_watcher(&self) {
        let old = lock_or_recover(&self.watcher).take();
        drop(old);
    }

    fn record_inotify_degradation(&self, slot: Option<&Arc<WorktreeSlot>>, detail: &str) {
        let message = format!(
            "inotify watch limit reached (ENOSPC); scan watch degraded to non-recursive fallback (raise fs.inotify.max_user_watches): {detail}"
        );
        log::warn!(target: "watcher", "{}: {message}", self.group_root.display());
        {
            let mut diag = lock_or_recover(&self.degradation);
            if diag.is_none() {
                *diag = Some(WatchDegradation {
                    kind: WatchDegradationKind::InotifyWatchLimit,
                    fallback_non_recursive: true,
                    message,
                });
            }
        }
        if let Some(slot) = slot {
            slot.filter.degrade_non_recursive();
        } else {
            let all: Vec<Arc<WorktreeSlot>> = self
                .slots
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .values()
                .cloned()
                .collect();
            for s in all {
                s.filter.degrade_non_recursive();
            }
        }
    }

    /// Ensures the group's single native watcher is running and covers `slot`.
    ///
    /// - On macOS & Windows: one recursive watch on `group_root` covers every
    ///   worktree in the group.
    /// - On Linux: one `inotify` watcher instance per group registers the
    ///   pre-planned, ignore-pruned paths from `prepared`, degrading cleanly on
    ///   budget exhaustion or `ENOSPC`.
    fn ensure_native_coverage(
        self: &Arc<Self>,
        slot: &Arc<WorktreeSlot>,
        prepared: Option<PreparedLinuxPlan<'_>>,
    ) -> Result<(), String> {
        let mut guard = lock_or_recover(&self.watcher);
        if guard.is_none() {
            let weak = Arc::downgrade(self);
            let mut watcher = RecommendedWatcher::new(
                move |res| {
                    if let Some(group) = weak.upgrade() {
                        group.handle_event(res);
                    }
                },
                Config::default().with_poll_interval(Duration::from_millis(150)),
            )
            .map_err(|e| format!("Failed to create multiplexed watcher: {e}"))?;

            if !cfg!(target_os = "linux") {
                let mut registrar = watcher.paths_mut();
                registrar
                    .add(&self.group_root, RecursiveMode::Recursive)
                    .map_err(|e| {
                        format!(
                            "Failed to watch multiplexed root {}: {e}",
                            self.group_root.display()
                        )
                    })?;
                registrar.commit().map_err(|e| {
                    format!(
                        "Failed to commit multiplexed watch on {}: {e}",
                        self.group_root.display()
                    )
                })?;
            }
            *guard = Some(watcher);
        }

        if cfg!(target_os = "linux") {
            let (plan, reservation) = match prepared {
                Some(PreparedLinuxPlan::Reserved { plan, reservation }) => (plan, reservation),
                Some(PreparedLinuxPlan::Degraded { remaining }) => {
                    self.record_inotify_degradation(
                        Some(slot),
                        &format!(
                            "worktree {} exceeded Linux inotify descriptor budget ({remaining} remaining of {})",
                            slot.root.display(),
                            self.linux_budget.limit()
                        ),
                    );
                    return Ok(());
                }
                None => return Ok(()),
            };
            if let Some(watcher) = guard.as_mut() {
                let mut added_paths: Vec<PathBuf> = Vec::with_capacity(plan.paths.len());
                let mut register_err: Option<(notify::Error, String)> = None;
                {
                    let mut registrar = watcher.paths_mut();
                    for (path, mode) in &plan.paths {
                        match registrar.add(path, *mode) {
                            Ok(()) => added_paths.push(path.clone()),
                            Err(err) => {
                                register_err =
                                    Some((err, format!("Failed to watch {}", path.display())));
                                break;
                            }
                        }
                    }
                    if register_err.is_none() {
                        if let Err(err) = registrar.commit() {
                            register_err = Some((
                                err,
                                format!(
                                    "Failed to commit Linux multiplexed watches for {}",
                                    slot.root.display()
                                ),
                            ));
                        }
                    }
                }
                if let Some((err, context)) = register_err {
                    for path in added_paths.iter().rev() {
                        let _ = watcher.unwatch(path);
                    }
                    drop(reservation);
                    if is_inotify_watch_limit_error(&err) {
                        self.record_inotify_degradation(Some(slot), &err.to_string());
                        return Ok(());
                    }
                    return Err(format!("{context}: {err}"));
                }
                *lock_or_recover(&slot.linux_watched_paths) = added_paths;
                slot.linux_descriptors
                    .store(reservation.commit(), Ordering::Release);
            }
        }

        Ok(())
    }

    /// Routes one native event to its owning worktree(s) by longest-prefix
    /// path match. Zero `git` subprocesses.
    fn handle_event(&self, res: Result<Event, notify::Error>) {
        match &res {
            Err(err) => {
                if is_inotify_watch_limit_error(err) {
                    self.record_inotify_degradation(None, &err.to_string());
                }
                self.broadcast_fail_open(res);
            }
            Ok(event) if event.need_rescan() || event.paths.is_empty() => {
                self.broadcast_fail_open(res);
            }
            Ok(event) => {
                if event.paths.len() == 1 {
                    let target = {
                        let trie = self.trie.read().unwrap_or_else(PoisonError::into_inner);
                        self.relative_to_group(&event.paths[0])
                            .and_then(|rel| trie.longest_prefix(rel))
                    };
                    if let Some(slot) = target {
                        slot.deliver(res);
                    }
                    return;
                }

                let targets: Vec<Arc<WorktreeSlot>> = {
                    let trie = self.trie.read().unwrap_or_else(PoisonError::into_inner);
                    let mut matched: Vec<Arc<WorktreeSlot>> = Vec::new();
                    for path in &event.paths {
                        if let Some(slot) = self
                            .relative_to_group(path)
                            .and_then(|rel| trie.longest_prefix(rel))
                        {
                            if !matched.iter().any(|existing| existing.id == slot.id) {
                                matched.push(slot);
                            }
                        }
                    }
                    matched
                };

                for slot in targets {
                    slot.deliver(Ok(event.clone()));
                }
            }
        }
    }

    fn broadcast_fail_open(&self, res: Result<Event, notify::Error>) {
        let targets: Vec<Arc<WorktreeSlot>> = self
            .slots
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect();
        for slot in targets {
            let cloned = match &res {
                Ok(event) => Ok(event.clone()),
                Err(err) => Err(notify::Error::generic(&err.to_string())),
            };
            slot.deliver(cloned);
        }
    }

    fn degradation(&self) -> Option<WatchDegradation> {
        lock_or_recover(&self.degradation).clone()
    }
}

type WorktreeEntry = (PathBuf, u64, Arc<WorktreeSlot>);

/// Hub that multiplexes worktrees sharing a repo root or common parent
/// directory onto one native watcher stream per group and dispatches events
/// by longest-prefix path match.
pub(crate) struct WorktreeWatchMultiplexer {
    groups: Mutex<HashMap<PathBuf, Arc<MultiplexGroup>>>,
    by_worktree: Mutex<HashMap<String, WorktreeEntry>>,
    common_hub: Arc<CommonDirHub>,
    linux_budget: Arc<LinuxInotifyBudget>,
    controller: Arc<WatcherBudgetController>,
    start_native: bool,
    next_id: AtomicU64,
    access_seq: AtomicU64,
}

impl WorktreeWatchMultiplexer {
    pub(crate) fn new() -> Arc<Self> {
        Self::with_budget(
            Arc::clone(CommonDirHub::global()),
            Arc::clone(LinuxInotifyBudget::global()),
            true,
        )
    }

    pub(crate) fn with_budget(
        common_hub: Arc<CommonDirHub>,
        linux_budget: Arc<LinuxInotifyBudget>,
        start_native: bool,
    ) -> Arc<Self> {
        let controller = Arc::new(WatcherBudgetController::new(Arc::clone(&linux_budget)));
        Self::with_controller(common_hub, controller, start_native)
    }

    pub(crate) fn with_controller(
        common_hub: Arc<CommonDirHub>,
        controller: Arc<WatcherBudgetController>,
        start_native: bool,
    ) -> Arc<Self> {
        let linux_budget = Arc::clone(controller.linux_budget());
        Arc::new(Self {
            groups: Mutex::new(HashMap::new()),
            by_worktree: Mutex::new(HashMap::new()),
            common_hub,
            linux_budget,
            controller,
            start_native,
            next_id: AtomicU64::new(1),
            access_seq: AtomicU64::new(1),
        })
    }

    pub(crate) fn with_config(
        common_hub: Arc<CommonDirHub>,
        linux_budget: usize,
        start_native: bool,
    ) -> Arc<Self> {
        let budget = if common_hub.linux_budget().limit() == linux_budget {
            Arc::clone(common_hub.linux_budget())
        } else {
            Arc::new(LinuxInotifyBudget::new(linux_budget))
        };
        Self::with_budget(common_hub, budget, start_native)
    }

    pub(crate) fn controller(&self) -> &Arc<WatcherBudgetController> {
        &self.controller
    }

    fn next_access_seq(&self) -> u64 {
        self.access_seq.fetch_add(1, Ordering::Relaxed)
    }

    /// Updates the priority tier and recency of a registered tab watch.
    #[allow(dead_code)]
    pub(crate) fn set_tab_tier(&self, key: &str, tier: WatchTier) {
        let by_wt = lock_or_recover(&self.by_worktree);
        if let Some((_, _, slot)) = by_wt.get(key) {
            if slot.has_tab.load(Ordering::Acquire) {
                slot.tier.store(tier.as_u8(), Ordering::Release);
                slot.last_used
                    .store(self.next_access_seq(), Ordering::Release);
            }
        }
    }

    /// Plans Linux `inotify` registrations (including `.gitignore` directory
    /// pruning via [`IgnoreRules::load`]) and reserves descriptors *before*
    /// acquiring any [`MultiplexGroup`] lock.
    ///
    /// For Tier 1 and Tier 2 registrations (`tier.can_reclaim_tier3()`), when
    /// `linux_budget.remaining()` is insufficient this reclaims the
    /// least-recently-used Tier 3 scan watches first so active tabs stay
    /// recursively watched without deadlocking on `MultiplexGroup::watcher`.
    fn prepare_linux_plan(
        &self,
        canonical: &Path,
        tier: WatchTier,
    ) -> Option<PreparedLinuxPlan<'_>> {
        if !cfg!(target_os = "linux") || !self.start_native {
            return None;
        }
        let ignored_prefixes = if canonical.join(".git").exists() {
            IgnoreRules::load(canonical).prefixes().clone()
        } else {
            HashSet::new()
        };
        let plan =
            plan_linux_worktree_watches(canonical, self.linux_budget.limit(), &ignored_prefixes);
        if plan.budget_exceeded {
            return Some(PreparedLinuxPlan::Degraded {
                remaining: self.linux_budget.remaining(),
            });
        }
        let reserved = if tier.can_reclaim_tier3() {
            self.linux_budget
                .try_reserve_with_reclaim(plan.descriptors_needed, || {
                    self.reclaim_one_tier3_slot(Instant::now())
                })
        } else {
            self.linux_budget.try_reserve(plan.descriptors_needed)
        };
        if reserved {
            let count = plan.descriptors_needed;
            Some(PreparedLinuxPlan::Reserved {
                plan,
                reservation: LinuxBudgetReservation::new(&self.linux_budget, count),
            })
        } else {
            Some(PreparedLinuxPlan::Degraded {
                remaining: self.linux_budget.remaining(),
            })
        }
    }

    /// Evicts the single least-recently-used pure Tier 3 scan-watch slot that
    /// currently holds Linux `inotify` descriptors, records its eviction
    /// cooldown in [`WatcherBudgetController`], and tears it down to release
    /// its descriptors back to [`LinuxInotifyBudget`].
    ///
    /// Lock order matches [`Self::unregister_worktree`]:
    /// `by_worktree` (drop) -> `controller` (drop) -> `groups` (drop) ->
    /// `group` internals (drop) -> `groups` (drop).
    fn reclaim_one_tier3_slot(&self, now: Instant) -> bool {
        let victim = {
            let mut by_wt = lock_or_recover(&self.by_worktree);
            let candidate_key = by_wt
                .iter()
                .filter(|(_, (_, _, slot))| {
                    !slot.has_tab.load(Ordering::Acquire)
                        && slot.has_scan.load(Ordering::Acquire)
                        && WatchTier::from_u8(slot.tier.load(Ordering::Acquire))
                            == WatchTier::ScanWatch
                        && slot.linux_descriptors.load(Ordering::Acquire) > 0
                })
                .min_by(|(ka, (_, _, sa)), (kb, (_, _, sb))| {
                    sa.last_used
                        .load(Ordering::Acquire)
                        .cmp(&sb.last_used.load(Ordering::Acquire))
                        .then_with(|| ka.cmp(kb))
                })
                .map(|(k, _)| k.clone());
            candidate_key.and_then(|key| {
                by_wt
                    .remove(&key)
                    .map(|(group_root, id, slot)| (key, group_root, id, slot))
            })
        };

        let Some((victim_key, group_root, id, slot)) = victim else {
            return false;
        };
        slot.has_scan.store(false, Ordering::Release);
        self.controller.record_eviction(&victim_key, now);
        self.teardown_slot(&group_root, id);
        true
    }

    /// Resolves which group root `canonical` belongs to: reuses an existing
    /// ancestor group root if one already covers `canonical`, otherwise uses
    /// [`multiplex_group_root`].
    fn resolve_group_root(&self, canonical: &Path) -> PathBuf {
        let groups = lock_or_recover(&self.groups);
        // Prefer an existing ancestor group (e.g. nested worktree under a repo
        // root or sibling worktree under an existing parent group).
        if let Some(existing) = groups
            .keys()
            .filter(|root| canonical.starts_with(root))
            .max_by_key(|root| root.components().count())
        {
            return existing.clone();
        }
        multiplex_group_root(canonical)
    }

    /// True if registering `worktree_root` would reuse an already-active native
    /// multiplexed group without opening a new native stream.
    pub(crate) fn has_group_for(&self, worktree_root: &Path) -> bool {
        let canonical = worktree_root
            .canonicalize()
            .unwrap_or_else(|_| worktree_root.to_path_buf());
        let groups = lock_or_recover(&self.groups);
        if groups.keys().any(|root| canonical.starts_with(root)) {
            return true;
        }
        let candidate = multiplex_group_root(&canonical);
        groups.contains_key(&candidate)
    }

    /// Registers `worktree_root` in the multiplexer and returns its
    /// [`EventFilter`] (which carries its [`super::skip::PollSkip`] trust
    /// state). Idempotent if `worktree_root` is already registered.
    pub(crate) fn register_worktree(
        &self,
        worktree_root: &Path,
        git_dir: Option<&Path>,
        common_dir: Option<&Path>,
        interest: RefInterest,
    ) -> Result<Arc<EventFilter>, String> {
        let canonical = worktree_root
            .canonicalize()
            .unwrap_or_else(|_| worktree_root.to_path_buf());
        let key = canonical.to_string_lossy().into_owned();

        if let Some((_, _, existing)) = lock_or_recover(&self.by_worktree).get(&key) {
            existing.has_scan.store(true, Ordering::Release);
            existing
                .last_used
                .store(self.next_access_seq(), Ordering::Release);
            return Ok(Arc::clone(&existing.filter));
        }

        let mut internal_roots = Vec::new();
        if let Some(gd) = git_dir {
            internal_roots.push(gd.to_path_buf());
        }
        if let Some(cd) = common_dir {
            if !internal_roots.iter().any(|r| r == cd) {
                internal_roots.push(cd.to_path_buf());
            }
        }

        let filter = EventFilter::new_with_common(
            Some(&canonical),
            internal_roots,
            common_dir.or(git_dir),
            interest,
            RecursiveMode::Recursive,
        );

        let common_sub = match common_dir.filter(|d| d.exists()) {
            Some(cd) => Some(self.common_hub.subscribe_filter(
                cd,
                &filter,
                filter.ref_interest(),
                DEFAULT_REF_COALESCE_WINDOW,
                self.start_native,
            )?),
            None => None,
        };

        let prepared = self.prepare_linux_plan(&canonical, WatchTier::ScanWatch);

        let group_root = self.resolve_group_root(&canonical);
        let group = {
            let mut groups = lock_or_recover(&self.groups);
            Arc::clone(groups.entry(group_root.clone()).or_insert_with(|| {
                Arc::new(MultiplexGroup::new(
                    group_root.clone(),
                    Arc::clone(&self.linux_budget),
                ))
            }))
        };

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let slot = Arc::new(WorktreeSlot {
            id,
            root: canonical,
            filter: Arc::clone(&filter),
            forwarder: Mutex::new(None),
            has_tab: AtomicBool::new(false),
            has_scan: AtomicBool::new(true),
            tier: AtomicU8::new(WatchTier::ScanWatch.as_u8()),
            last_used: AtomicU64::new(self.next_access_seq()),
            linux_watched_paths: Mutex::new(Vec::new()),
            linux_descriptors: AtomicUsize::new(0),
            _common_sub: Mutex::new(common_sub),
        });
        group.insert_slot(Arc::clone(&slot));

        if self.start_native {
            if let Err(err) = group.ensure_native_coverage(&slot, prepared) {
                let empty = group.remove_slot(id);
                if empty {
                    let mut groups = lock_or_recover(&self.groups);
                    if groups
                        .get(&group_root)
                        .is_some_and(|g| Arc::ptr_eq(g, &group))
                    {
                        groups.remove(&group_root);
                        drop(groups);
                        group.stop_watcher();
                    }
                }
                return Err(err);
            }
        }

        lock_or_recover(&self.by_worktree).insert(key, (group_root, id, slot));
        Ok(filter)
    }

    /// Registers a UI tab watch for `worktree_root` in the multiplexer with an
    /// explicit [`WatchTier`] (Tier 1 [`WatchTier::ForegroundTab`] or Tier 2
    /// [`WatchTier::BackgroundTab`]) and attaches `forwarder` to its
    /// [`WorktreeSlot`]. If a scan-watch slot already covers `worktree_root`,
    /// reuses that slot and attaches `forwarder` without opening a second
    /// native stream.
    pub(crate) fn register_tab_worktree_with_tier(
        &self,
        worktree_root: &Path,
        filter: Arc<EventFilter>,
        forwarder: Weak<Forwarder>,
        tier: WatchTier,
    ) -> Result<String, String> {
        let canonical = worktree_root
            .canonicalize()
            .unwrap_or_else(|_| worktree_root.to_path_buf());
        let key = canonical.to_string_lossy().into_owned();
        self.controller.clear_cooldown(&key);

        if let Some((_, _, existing)) = lock_or_recover(&self.by_worktree).get(&key) {
            *lock_or_recover(&existing.forwarder) = Some(forwarder);
            existing.has_tab.store(true, Ordering::Release);
            existing.tier.store(tier.as_u8(), Ordering::Release);
            existing
                .last_used
                .store(self.next_access_seq(), Ordering::Release);
            if !existing.filter.recursive() {
                filter.degrade_non_recursive();
            }
            return Ok(key);
        }

        let prepared = self.prepare_linux_plan(&canonical, tier);

        let group_root = self.resolve_group_root(&canonical);
        let group = {
            let mut groups = lock_or_recover(&self.groups);
            Arc::clone(groups.entry(group_root.clone()).or_insert_with(|| {
                Arc::new(MultiplexGroup::new(
                    group_root.clone(),
                    Arc::clone(&self.linux_budget),
                ))
            }))
        };

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let slot = Arc::new(WorktreeSlot {
            id,
            root: canonical,
            filter: Arc::clone(&filter),
            forwarder: Mutex::new(Some(forwarder)),
            has_tab: AtomicBool::new(true),
            has_scan: AtomicBool::new(false),
            tier: AtomicU8::new(tier.as_u8()),
            last_used: AtomicU64::new(self.next_access_seq()),
            linux_watched_paths: Mutex::new(Vec::new()),
            linux_descriptors: AtomicUsize::new(0),
            _common_sub: Mutex::new(None),
        });
        group.insert_slot(Arc::clone(&slot));

        if self.start_native {
            if let Err(err) = group.ensure_native_coverage(&slot, prepared) {
                let empty = group.remove_slot(id);
                if empty {
                    let mut groups = lock_or_recover(&self.groups);
                    if groups
                        .get(&group_root)
                        .is_some_and(|g| Arc::ptr_eq(g, &group))
                    {
                        groups.remove(&group_root);
                        drop(groups);
                        group.stop_watcher();
                    }
                }
                return Err(err);
            }
        }

        lock_or_recover(&self.by_worktree).insert(key.clone(), (group_root, id, slot));
        Ok(key)
    }

    /// Detaches a UI tab watch from `key`, removing the underlying slot and
    /// tearing down the group's native watcher if no scan watch remains on it.
    pub(crate) fn unregister_tab_worktree(&self, key: &str) {
        let remove_entry = {
            let mut by_wt = lock_or_recover(&self.by_worktree);
            match by_wt.get(key) {
                Some((_, _, slot)) => {
                    *lock_or_recover(&slot.forwarder) = None;
                    slot.has_tab.store(false, Ordering::Release);
                    if slot.has_scan.load(Ordering::Acquire) {
                        slot.tier
                            .store(WatchTier::ScanWatch.as_u8(), Ordering::Release);
                        None
                    } else {
                        by_wt.remove(key)
                    }
                }
                None => None,
            }
        };
        if let Some((group_root, id, _slot)) = remove_entry {
            self.teardown_slot(&group_root, id);
        }
    }

    /// Unregisters a scan watch on `key` (a canonical worktree path), ending
    /// its `PollSkip` vouching and tearing down the group's native watcher if
    /// no tab watch remains on it.
    pub(crate) fn unregister_worktree(&self, key: &str) {
        let remove_entry = {
            let mut by_wt = lock_or_recover(&self.by_worktree);
            match by_wt.get(key) {
                Some((_, _, slot)) => {
                    slot.has_scan.store(false, Ordering::Release);
                    if slot.has_tab.load(Ordering::Acquire) {
                        None
                    } else {
                        by_wt.remove(key)
                    }
                }
                None => None,
            }
        };
        if let Some((group_root, id, _slot)) = remove_entry {
            self.teardown_slot(&group_root, id);
        }
    }

    fn teardown_slot(&self, group_root: &Path, id: u64) {
        let group = {
            let groups = lock_or_recover(&self.groups);
            groups.get(group_root).cloned()
        };
        if let Some(group) = group {
            let empty = group.remove_slot(id);
            if empty {
                let mut groups = lock_or_recover(&self.groups);
                if groups
                    .get(group_root)
                    .is_some_and(|g| Arc::ptr_eq(g, &group))
                {
                    let still_empty = group
                        .slots
                        .read()
                        .unwrap_or_else(PoisonError::into_inner)
                        .is_empty();
                    if still_empty {
                        groups.remove(group_root);
                        drop(groups);
                        group.stop_watcher();
                    }
                }
            }
        }
    }

    /// Returns the [`EventFilter`] for `key` (a canonical worktree path), if
    /// registered in this multiplexer.
    pub(crate) fn filter_for(&self, key: &str) -> Option<Arc<EventFilter>> {
        lock_or_recover(&self.by_worktree)
            .get(key)
            .map(|(_, _, slot)| Arc::clone(&slot.filter))
    }

    /// Canonical paths of all worktrees currently registered.
    #[allow(dead_code)]
    pub(crate) fn watched_roots(&self) -> Vec<String> {
        let mut keys: Vec<String> = lock_or_recover(&self.by_worktree).keys().cloned().collect();
        keys.sort();
        keys
    }

    /// Canonical paths of all worktrees currently registered as scan watches.
    pub(crate) fn scan_watched_roots(&self) -> Vec<String> {
        let mut keys: Vec<String> = lock_or_recover(&self.by_worktree)
            .iter()
            .filter(|(_, (_, _, slot))| slot.has_scan.load(Ordering::Acquire))
            .map(|(k, _)| k.clone())
            .collect();
        keys.sort();
        keys
    }

    /// Number of active multiplexed native watch groups (1 per shared parent).
    pub(crate) fn group_count(&self) -> usize {
        lock_or_recover(&self.groups).len()
    }

    /// Number of active multiplexed native watch groups that carry at least one
    /// UI tab watch.
    pub(crate) fn tab_group_count(&self) -> usize {
        let groups: HashSet<PathBuf> = lock_or_recover(&self.by_worktree)
            .values()
            .filter(|(_, _, slot)| slot.has_tab.load(Ordering::Acquire))
            .map(|(group_root, _, _)| group_root.clone())
            .collect();
        groups.len()
    }

    /// Number of active multiplexed native watch groups that carry *only*
    /// Tier 3 scan watches (no tab watches). Scan watches sharing a tab group
    /// cost zero additional native streams.
    pub(crate) fn scan_only_group_count(&self) -> usize {
        let by_wt = lock_or_recover(&self.by_worktree);
        let mut tab_groups: HashSet<&Path> = HashSet::new();
        let mut scan_groups: HashSet<&Path> = HashSet::new();
        for (group_root, _, slot) in by_wt.values() {
            if slot.has_tab.load(Ordering::Acquire) {
                tab_groups.insert(group_root.as_path());
            }
            if slot.has_scan.load(Ordering::Acquire) {
                scan_groups.insert(group_root.as_path());
            }
        }
        scan_groups.difference(&tab_groups).count()
    }

    /// Canonical keys of Tier 3 scan watches whose parent group carries no tab
    /// watches (i.e. they consume Tier 3 stream quota).
    pub(crate) fn scan_only_watched_roots(&self) -> HashSet<String> {
        let by_wt = lock_or_recover(&self.by_worktree);
        let tab_groups: HashSet<&Path> = by_wt
            .values()
            .filter(|(_, _, slot)| slot.has_tab.load(Ordering::Acquire))
            .map(|(group_root, _, _)| group_root.as_path())
            .collect();
        by_wt
            .iter()
            .filter(|(_, (group_root, _, slot))| {
                slot.has_scan.load(Ordering::Acquire)
                    && !slot.has_tab.load(Ordering::Acquire)
                    && !tab_groups.contains(group_root.as_path())
            })
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// Total Linux `inotify` descriptors currently accounted across the shared
    /// budget (worktrees + `<common_dir>` watches).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn linux_descriptors_used(&self) -> usize {
        self.linux_budget.used()
    }

    /// Degradation diagnostic for the multiplexed group or `<common_dir>`
    /// covering `key`, if any.
    pub(crate) fn degradation_for(&self, key: &str) -> Option<WatchDegradation> {
        let (group_root, common_diag) = {
            let by_wt = lock_or_recover(&self.by_worktree);
            let (gr, _, slot) = by_wt.get(key)?;
            let common_diag = lock_or_recover(&slot._common_sub)
                .as_ref()
                .and_then(CommonDirSubscription::degradation);
            (gr.clone(), common_diag)
        };
        lock_or_recover(&self.groups)
            .get(&group_root)
            .and_then(|g| g.degradation())
            .or(common_diag)
    }

    /// Number of registered worktrees across all groups.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn worktree_count(&self) -> usize {
        lock_or_recover(&self.by_worktree).len()
    }

    /// Diagnostic snapshot for every registered worktree (including any Linux
    /// `inotify` `ENOSPC` watch-limit degradation).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn diagnostics(&self) -> Vec<RepoWatchDiagnostic> {
        let entries: Vec<(String, PathBuf, Option<WatchDegradation>)> =
            lock_or_recover(&self.by_worktree)
                .iter()
                .map(|(k, (group_root, _, slot))| {
                    let common_diag = lock_or_recover(&slot._common_sub)
                        .as_ref()
                        .and_then(CommonDirSubscription::degradation);
                    (k.clone(), group_root.clone(), common_diag)
                })
                .collect();
        let groups = lock_or_recover(&self.groups);
        let mut out: Vec<RepoWatchDiagnostic> = entries
            .into_iter()
            .map(|(path, group_root, common_diag)| RepoWatchDiagnostic {
                path,
                degraded: groups
                    .get(&group_root)
                    .and_then(|g| g.degradation())
                    .or(common_diag),
            })
            .collect();
        out.sort_by(|a, b| a.path.cmp(&b.path));
        out
    }

    /// Dispatches a synthetic filesystem event into the group covering
    /// `group_root`. Used by unit tests and `benches/watcher.rs`.
    pub(crate) fn dispatch_event(&self, group_root: &Path, res: Result<Event, notify::Error>) {
        let canonical = group_root
            .canonicalize()
            .unwrap_or_else(|_| group_root.to_path_buf());
        let group = {
            let groups = lock_or_recover(&self.groups);
            groups
                .get(&canonical)
                .or_else(|| groups.get(group_root))
                .cloned()
        };
        if let Some(group) = group {
            group.handle_event(res);
        }
    }

    /// Dispatches a synthetic shared-ref event through the multiplexer's
    /// [`CommonDirHub`].
    #[cfg(test)]
    pub(crate) fn dispatch_common_dir_event(
        &self,
        common_dir: &Path,
        res: Result<Event, notify::Error>,
    ) {
        self.common_hub.dispatch_event(common_dir, res);
    }

    /// Simulates an `ENOSPC` (`MaxFilesWatch`) error on the group covering
    /// `worktree_root`, verifying that degradation is recorded and vouching
    /// stops immediately.
    #[cfg(test)]
    pub(crate) fn simulate_inotify_enospc(&self, worktree_root: &Path) {
        let canonical = worktree_root
            .canonicalize()
            .unwrap_or_else(|_| worktree_root.to_path_buf());
        let group_root = {
            let by_wt = lock_or_recover(&self.by_worktree);
            by_wt
                .get(canonical.to_string_lossy().as_ref())
                .map(|(gr, _, _)| gr.clone())
        };
        if let Some(group_root) = group_root {
            self.dispatch_event(
                &group_root,
                Err(notify::Error::new(notify::ErrorKind::MaxFilesWatch)),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{DataChange, ModifyKind};
    use notify::EventKind;
    use std::time::Instant;

    fn write_event(path: PathBuf) -> Result<Event, notify::Error> {
        Ok(Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content))).add_path(path))
    }

    #[test]
    fn fifty_sibling_worktrees_share_one_multiplexed_group_and_route_only_to_owner() {
        let temp = tempfile::TempDir::new().unwrap();
        let parent = temp.path().canonicalize().unwrap();
        let hub = Arc::new(CommonDirHub::new());
        let mux = WorktreeWatchMultiplexer::with_config(hub, DEFAULT_LINUX_INOTIFY_BUDGET, false);

        let mut roots = Vec::with_capacity(50);
        let mut filters = Vec::with_capacity(50);
        let mut epochs = Vec::with_capacity(50);
        let now = Instant::now();

        for i in 0..50 {
            let wt = parent.join(format!("wt-{i:02}"));
            std::fs::create_dir_all(wt.join("src")).unwrap();
            let filter = mux
                .register_worktree(&wt, None, None, RefInterest::default())
                .expect("register worktree");
            let epoch = filter
                .skip()
                .cover_for_cell(now)
                .expect("worktree should be covered for vouching");
            assert!(filter.skip().vouch_for_cell(epoch, now, now));
            roots.push(wt);
            filters.push(filter);
            epochs.push(epoch);
        }

        assert_eq!(mux.worktree_count(), 50);
        assert_eq!(
            mux.group_count(),
            1,
            "50 sibling worktrees under one parent must allocate exactly 1 multiplexed group"
        );

        // Edit a file inside worktree #27 only.
        mux.dispatch_event(&parent, write_event(roots[27].join("src/lib.rs")));

        for i in 0..50 {
            let vouched = filters[i].skip().vouch_for_cell(epochs[i], now, now);
            if i == 27 {
                assert!(
                    !vouched,
                    "owning worktree #27 must have its PollSkip epoch invalidated"
                );
                assert_eq!(filters[i].skip().epoch_now(), epochs[i] + 1);
            } else {
                assert!(
                    vouched,
                    "sibling worktree #{i} must remain vouched with unchanged epoch"
                );
                assert_eq!(filters[i].skip().epoch_now(), epochs[i]);
            }
        }

        // An edit in an unrelated sibling directory must not touch any worktree.
        mux.dispatch_event(&parent, write_event(parent.join("unrelated/foo.txt")));
        for i in 0..50 {
            if i != 27 {
                assert_eq!(filters[i].skip().epoch_now(), epochs[i]);
            }
        }
    }

    #[test]
    fn nested_worktree_matches_by_longest_prefix() {
        let temp = tempfile::TempDir::new().unwrap();
        let parent = temp.path().canonicalize().unwrap();
        let main_repo = parent.join("repo");
        let nested_wt = main_repo.join(".claude/worktrees/lane-1");
        std::fs::create_dir_all(main_repo.join("src")).unwrap();
        std::fs::create_dir_all(nested_wt.join("src")).unwrap();

        let hub = Arc::new(CommonDirHub::new());
        let mux = WorktreeWatchMultiplexer::with_config(hub, DEFAULT_LINUX_INOTIFY_BUDGET, false);

        let main_filter = mux
            .register_worktree(&main_repo, None, None, RefInterest::default())
            .unwrap();
        let nested_filter = mux
            .register_worktree(&nested_wt, None, None, RefInterest::default())
            .unwrap();

        assert_eq!(mux.group_count(), 1);
        let main_before = main_filter.skip().epoch_now();
        let nested_before = nested_filter.skip().epoch_now();

        // File inside nested worktree routes ONLY to nested_wt (longest prefix).
        mux.dispatch_event(&parent, write_event(nested_wt.join("src/change.rs")));
        assert_eq!(nested_filter.skip().epoch_now(), nested_before + 1);
        assert_eq!(main_filter.skip().epoch_now(), main_before);

        // File inside main repo routes ONLY to main_repo.
        mux.dispatch_event(&parent, write_event(main_repo.join("src/main.rs")));
        assert_eq!(main_filter.skip().epoch_now(), main_before + 1);
        assert_eq!(nested_filter.skip().epoch_now(), nested_before + 1);
    }

    #[test]
    fn common_dir_hub_filters_by_ref_interest_and_coalesces_bursts() {
        let temp = tempfile::TempDir::new().unwrap();
        let parent = temp.path().canonicalize().unwrap();
        let common = parent.join("main/.git");
        let wt_a = parent.join("wt-a");
        let wt_b = parent.join("wt-b");
        std::fs::create_dir_all(common.join("refs/heads")).unwrap();
        std::fs::create_dir_all(common.join("refs/remotes/origin")).unwrap();
        std::fs::create_dir_all(&wt_a).unwrap();
        std::fs::create_dir_all(&wt_b).unwrap();

        let hub = Arc::new(CommonDirHub::new());
        let mux = WorktreeWatchMultiplexer::with_config(hub, DEFAULT_LINUX_INOTIFY_BUDGET, false);

        let filter_a = mux
            .register_worktree(
                &wt_a,
                None,
                Some(&common),
                RefInterest {
                    tracked_branch: Some("refs/heads/feat-a".into()),
                    base_ref: Some("refs/heads/main".into()),
                    repo_wide: false,
                },
            )
            .unwrap();
        let filter_b = mux
            .register_worktree(
                &wt_b,
                None,
                Some(&common),
                RefInterest {
                    tracked_branch: Some("refs/heads/feat-b".into()),
                    base_ref: Some("refs/heads/main".into()),
                    repo_wide: false,
                },
            )
            .unwrap();

        // 1. Loose branch write on feat-a wakes only wt-a; burst of 5 coalesces to 1.
        for _ in 0..5 {
            mux.dispatch_common_dir_event(&common, write_event(common.join("refs/heads/feat-a")));
        }
        assert_eq!(filter_a.skip().epoch_now(), 1, "burst coalesced to 1 wake");
        assert_eq!(
            filter_b.skip().epoch_now(),
            0,
            "unrelated sibling stays quiet"
        );

        // 2. Remote ref write on origin/feat-b wakes only wt-b; burst coalesces to 1.
        for _ in 0..5 {
            mux.dispatch_common_dir_event(
                &common,
                write_event(common.join("refs/remotes/origin/feat-b")),
            );
        }
        assert_eq!(filter_a.skip().epoch_now(), 1);
        assert_eq!(filter_b.skip().epoch_now(), 1);

        // 3. Shared packed-refs burst wakes BOTH wt-a and wt-b once (coalesced).
        for _ in 0..5 {
            mux.dispatch_common_dir_event(&common, write_event(common.join("packed-refs")));
        }
        assert_eq!(filter_a.skip().epoch_now(), 2);
        assert_eq!(filter_b.skip().epoch_now(), 2);
    }

    #[test]
    fn linux_watch_plan_excludes_build_dirs_and_enforces_descriptor_budget() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("src/sub")).unwrap();
        std::fs::create_dir_all(root.join("target/debug/deps/a/b/c")).unwrap();
        std::fs::create_dir_all(root.join("node_modules/pkg/dist/x/y")).unwrap();
        std::fs::create_dir_all(root.join(".git/objects/pack")).unwrap();

        // Only root + src + src/sub = 3 descriptors; target, node_modules, .git excluded.
        let plan = plan_linux_worktree_watches(&root, 5, &HashSet::new());
        assert!(!plan.budget_exceeded);
        assert_eq!(plan.descriptors_needed, 3);
        assert_eq!(plan.excluded_dirs, 3);
        assert!(
            plan.paths.iter().all(|(p, _)| {
                !p.ends_with("target") && !p.ends_with("node_modules") && !p.ends_with(".git")
            }),
            "excluded dirs must never be registered: {:?}",
            plan.paths
        );

        // Tight budget (2 < 3) triggers budget_exceeded cleanly.
        let tight = plan_linux_worktree_watches(&root, 2, &HashSet::new());
        assert!(tight.budget_exceeded);
        assert!(tight.paths.is_empty());
    }

    #[test]
    fn enospc_degradation_records_diagnostic_and_stops_vouching_immediately() {
        let temp = tempfile::TempDir::new().unwrap();
        let parent = temp.path().canonicalize().unwrap();
        let wt = parent.join("wt-enospc");
        std::fs::create_dir_all(&wt).unwrap();

        let hub = Arc::new(CommonDirHub::new());
        let mux = WorktreeWatchMultiplexer::with_config(hub, DEFAULT_LINUX_INOTIFY_BUDGET, false);
        let filter = mux
            .register_worktree(&wt, None, None, RefInterest::default())
            .unwrap();

        let now = Instant::now();
        let epoch = filter.skip().cover_for_cell(now).expect("covered");
        assert!(filter.recursive());
        assert!(filter.skip().vouch_for_cell(epoch, now, now));

        // Simulate Linux ENOSPC (MaxFilesWatch).
        mux.simulate_inotify_enospc(&wt);

        assert!(!filter.recursive(), "filter must degrade to non-recursive");
        assert!(
            !filter.skip().vouch_for_cell(epoch, now, now),
            "vouching must stop immediately on ENOSPC"
        );
        assert!(filter.skip().cover_for_cell(now).is_none());

        let diags = mux.diagnostics();
        assert_eq!(diags.len(), 1);
        let degraded = diags[0]
            .degraded
            .as_ref()
            .expect("InotifyWatchLimit diagnostic must be recorded");
        assert_eq!(degraded.kind, WatchDegradationKind::InotifyWatchLimit);
        assert!(degraded.fallback_non_recursive);
    }

    #[test]
    fn linux_worktree_churn_releases_descriptors_and_clears_degradation() {
        let temp = tempfile::TempDir::new().unwrap();
        let parent = temp.path().canonicalize().unwrap();
        let sentinel = parent.join("wt-sentinel");
        std::fs::create_dir_all(sentinel.join("src")).unwrap();

        // Tight per-group budget (12 descriptors). Each churned worktree has 3
        // directories (root + src + src/sub), so 10 churn cycles = 30
        // cumulative descriptors (> 2.5x budget).
        let budget = 12usize;
        let hub = Arc::new(CommonDirHub::new());
        let mux = WorktreeWatchMultiplexer::with_config(hub, budget, true);

        // Keep sentinel registered so the MultiplexGroup stays alive across
        // churn cycles, exercising `MultiplexGroup::remove_slot` directly.
        let _sentinel_filter = mux
            .register_worktree(&sentinel, None, None, RefInterest::default())
            .expect("register sentinel");

        for cycle in 0..10 {
            let wt = parent.join(format!("wt-churn-{cycle:02}"));
            std::fs::create_dir_all(wt.join("src/sub")).unwrap();
            let filter = mux
                .register_worktree(&wt, None, None, RefInterest::default())
                .expect("register churn worktree");
            assert!(
                filter.recursive(),
                "cycle {cycle}: worktree must stay recursive without hitting budget"
            );
            assert!(
                mux.diagnostics().iter().all(|d| d.degraded.is_none()),
                "cycle {cycle}: no InotifyWatchLimit degradation expected during churn"
            );
            mux.unregister_worktree(&wt.to_string_lossy());
        }

        // Now exceed the budget intentionally on Linux and verify that
        // removing the over-budget slot clears InotifyWatchLimit degradation.
        if cfg!(target_os = "linux") {
            let big = parent.join("wt-over-budget");
            for i in 0..15 {
                std::fs::create_dir_all(big.join(format!("dir-{i:02}"))).unwrap();
            }
            let big_filter = mux
                .register_worktree(&big, None, None, RefInterest::default())
                .expect("register over-budget worktree");
            assert!(
                !big_filter.recursive(),
                "over-budget slot must degrade to non-recursive"
            );
            assert!(
                mux.diagnostics().iter().any(|d| d
                    .degraded
                    .as_ref()
                    .is_some_and(|deg| deg.kind == WatchDegradationKind::InotifyWatchLimit)),
                "InotifyWatchLimit degradation must be recorded when budget is exceeded"
            );
            mux.unregister_worktree(&big.to_string_lossy());
            assert!(
                mux.diagnostics().iter().all(|d| d.degraded.is_none()),
                "removing the degraded slot below budget must clear InotifyWatchLimit degradation"
            );
        }

        mux.unregister_worktree(&sentinel.to_string_lossy());
        assert_eq!(
            mux.linux_descriptors_used(),
            0,
            "linux_descriptors_used must return to 0 after all worktrees unregister"
        );
        assert!(mux.diagnostics().is_empty());
    }

    #[test]
    fn worktree_and_common_dir_share_single_linux_inotify_budget_and_prune_git_noise() {
        let temp = tempfile::TempDir::new().unwrap();
        let parent = temp.path().canonicalize().unwrap();
        let common = parent.join("repo/.git");
        std::fs::create_dir_all(common.join("refs/heads/a/b")).unwrap();
        for shard in 0..32u8 {
            std::fs::create_dir_all(common.join(format!("objects/{shard:02x}"))).unwrap();
        }
        std::fs::create_dir_all(common.join("worktrees/wt-1/logs")).unwrap();
        std::fs::create_dir_all(common.join("logs/refs/heads")).unwrap();
        std::fs::create_dir_all(common.join("hooks")).unwrap();
        std::fs::create_dir_all(common.join("info")).unwrap();
        std::fs::create_dir_all(common.join("modules/sub")).unwrap();

        let wt1 = parent.join("wt-1");
        std::fs::create_dir_all(wt1.join("src")).unwrap();
        let wt2 = parent.join("wt-2");
        for i in 0..8 {
            std::fs::create_dir_all(wt2.join(format!("pkg-{i:02}"))).unwrap();
        }

        // Shared host budget = 12:
        // - common_dir needs 8 descriptors: .git + refs + heads + a + b, and
        //   worktrees + worktrees/wt-1 + its logs, because HEAD and the index of
        //   a linked worktree are in there. All 32 object shards and
        //   logs/hooks/info/modules are pruned.
        // - wt1 needs 2 descriptors (wt-1 + src) -> combined 10 <= 12.
        // - wt2 needs 9 descriptors (wt-2 + 8 pkg dirs) -> 10 + 9 > 12 -> degrades!
        let shared_budget = Arc::new(LinuxInotifyBudget::new(12));
        let hub = Arc::new(CommonDirHub::with_budget(Arc::clone(&shared_budget)));
        let mux = WorktreeWatchMultiplexer::with_budget(hub, Arc::clone(&shared_budget), true);

        let filter1 = mux
            .register_worktree(&wt1, None, Some(&common), RefInterest::default())
            .expect("register wt1");
        if cfg!(target_os = "linux") {
            assert!(filter1.recursive(), "wt1 + common_dir fit in shared budget");
            assert_eq!(
                shared_budget.used(),
                10,
                "combined descriptors = 8 (common_dir) + 2 (wt1)"
            );
            assert_eq!(mux.linux_descriptors_used(), 10);
            assert!(mux.diagnostics().iter().all(|d| d.degraded.is_none()));
        }

        let filter2 = mux
            .register_worktree(&wt2, None, Some(&common), RefInterest::default())
            .expect("register wt2");
        if cfg!(target_os = "linux") {
            assert!(
                shared_budget.used() <= shared_budget.limit(),
                "combined descriptors must never exceed shared budget"
            );
            assert!(
                !filter2.recursive(),
                "wt2 exceeding remaining shared budget must degrade to non-recursive"
            );
            let diag = mux
                .degradation_for(&wt2.to_string_lossy())
                .expect("InotifyWatchLimit diagnostic must be recorded");
            assert_eq!(diag.kind, WatchDegradationKind::InotifyWatchLimit);
            assert!(diag.fallback_non_recursive);
        }

        mux.unregister_worktree(&wt2.to_string_lossy());
        mux.unregister_worktree(&wt1.to_string_lossy());
        assert_eq!(
            shared_budget.used(),
            0,
            "all worktree and common_dir descriptors must be released on unregister"
        );
    }

    #[test]
    fn tier1_tab_watch_reclaims_lru_tier3_scan_watches_on_linux_without_degradation() {
        let temp = tempfile::TempDir::new().unwrap();
        let parent = temp.path().canonicalize().unwrap();

        // Three Tier 3 scan worktrees, each needing 3 descriptors (root + src + src/sub).
        let scan_old = parent.join("scan-old");
        let scan_mid = parent.join("scan-mid");
        let scan_hot = parent.join("scan-hot");
        let tab_fg = parent.join("tab-fg");
        for dir in [&scan_old, &scan_mid, &scan_hot] {
            std::fs::create_dir_all(dir.join("src/sub")).unwrap();
        }
        // Tier 1 tab needs 5 descriptors (root + a + b + c + d).
        for sub in ["a", "b", "c", "d"] {
            std::fs::create_dir_all(tab_fg.join(sub)).unwrap();
        }

        // Budget of 9 fits all three Tier 3 scan watches (3 + 3 + 3 = 9),
        // leaving 0 remaining descriptors when the Tier 1 tab arrives.
        let shared_budget = Arc::new(LinuxInotifyBudget::new(9));
        let hub = Arc::new(CommonDirHub::with_budget(Arc::clone(&shared_budget)));
        let mux = WorktreeWatchMultiplexer::with_budget(hub, Arc::clone(&shared_budget), true);

        let f_old = mux
            .register_worktree(&scan_old, None, None, RefInterest::default())
            .expect("register scan_old");
        let f_mid = mux
            .register_worktree(&scan_mid, None, None, RefInterest::default())
            .expect("register scan_mid");
        let f_hot = mux
            .register_worktree(&scan_hot, None, None, RefInterest::default())
            .expect("register scan_hot");

        if cfg!(target_os = "linux") {
            assert_eq!(shared_budget.used(), 9);
            assert_eq!(shared_budget.remaining(), 0);
            assert!(f_old.recursive());
            assert!(f_mid.recursive());
            assert!(f_hot.recursive());
        }

        // Now register a Tier 1 foreground tab needing 5 descriptors.
        // On Linux it must reclaim the two oldest Tier 3 watches (scan_old,
        // scan_mid -> 6 descriptors freed) and stay recursive with ZERO
        // InotifyWatchLimit degradation, while keeping scan_hot untouched.
        let tab_filter = EventFilter::new_with_common(
            Some(&tab_fg),
            Vec::new(),
            None,
            RefInterest::default(),
            RecursiveMode::Recursive,
        );
        let tab_key = mux
            .register_tab_worktree_with_tier(
                &tab_fg,
                Arc::clone(&tab_filter),
                Weak::new(),
                WatchTier::ForegroundTab,
            )
            .expect("register Tier 1 tab");

        if cfg!(target_os = "linux") {
            assert!(
                tab_filter.recursive(),
                "Tier 1 tab must stay recursive by reclaiming idle Tier 3 descriptors"
            );
            assert!(
                mux.degradation_for(&tab_key).is_none(),
                "Tier 1 tab must not trigger InotifyWatchLimit degradation"
            );
            assert!(
                mux.diagnostics().iter().all(|d| d.degraded.is_none()),
                "no worktree should be degraded after clean reclamation: {:?}",
                mux.diagnostics()
            );
            // scan_old and scan_mid were evicted in LRU order; scan_hot survived.
            let remaining_scans = mux.scan_watched_roots();
            assert_eq!(
                remaining_scans,
                vec![scan_hot.to_string_lossy().into_owned()],
                "only the hottest Tier 3 scan watch should remain"
            );
            // Evicted Tier 3 worktrees must be placed in cooldown.
            let now = Instant::now();
            assert!(mux
                .controller()
                .is_in_cooldown(&scan_old.to_string_lossy(), now));
            assert!(mux
                .controller()
                .is_in_cooldown(&scan_mid.to_string_lossy(), now));
            assert!(!mux
                .controller()
                .is_in_cooldown(&scan_hot.to_string_lossy(), now));
            assert_eq!(shared_budget.used(), 8, "3 (scan_hot) + 5 (tab_fg) = 8");
        }

        mux.unregister_tab_worktree(&tab_key);
        mux.unregister_worktree(&scan_hot.to_string_lossy());
        assert_eq!(shared_budget.used(), 0);
    }

    #[test]
    fn linux_multiplexer_prunes_gitignore_directories_before_descriptor_reservation() {
        use crate::test_support::git_in;

        let temp = tempfile::TempDir::new().unwrap();
        let parent = temp.path().canonicalize().unwrap();
        let repo = parent.join("repo-gitignore");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        git_in(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join(".gitignore"), "generated/\nvendor_cache/\n").unwrap();
        // Create 20 subdirectories inside gitignored trees (not built-in build
        // dir names like `target` or `node_modules`).
        for i in 0..10 {
            std::fs::create_dir_all(repo.join(format!("generated/dir-{i:02}"))).unwrap();
            std::fs::create_dir_all(repo.join(format!("vendor_cache/pkg-{i:02}"))).unwrap();
        }

        // Budget of 4 is far smaller than the 24 total directories, but easily
        // fits the 2 non-ignored directories (`repo` + `src`) once `.gitignore`
        // prefixes are pruned before descriptor reservation.
        let shared_budget = Arc::new(LinuxInotifyBudget::new(4));
        let hub = Arc::new(CommonDirHub::with_budget(Arc::clone(&shared_budget)));
        let mux = WorktreeWatchMultiplexer::with_budget(hub, Arc::clone(&shared_budget), true);

        let filter = mux
            .register_worktree(&repo, None, None, RefInterest::default())
            .expect("register repo with gitignored dirs");

        if cfg!(target_os = "linux") {
            assert!(
                filter.recursive(),
                "repo with gitignored directories must stay recursive under tight budget"
            );
            assert_eq!(
                shared_budget.used(),
                2,
                "only repo root + src/ should consume inotify descriptors"
            );
            assert!(
                mux.diagnostics().iter().all(|d| d.degraded.is_none()),
                "no InotifyWatchLimit degradation expected when .gitignore dirs are pruned"
            );
        }

        mux.unregister_worktree(&repo.to_string_lossy());
        assert_eq!(shared_budget.used(), 0);
    }
}
