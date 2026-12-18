//! Shared common-dir filesystem watcher hub and lock-free ref generation epochs.
//!
//! Multiple worktrees of the same Git repository share a single `<common_dir>`
//! (the main repository's `.git` directory). [`CommonDirHub`] owns at most one
//! native [`RecommendedWatcher`] per canonical `<common_dir>`, maintains a
//! single-writer monotonic [`RefEpochTable`] updated on the native callback
//! thread before events are fanned out, and lets [`crate::engine::ref_cache`]
//! validate cached ref queries in `O(1)` time with zero filesystem walks and
//! zero `RACY_WINDOW` stalls.
//!
//! When a repository has no live hub entry, is still starting up, or its
//! watcher has degraded (`WatchDegradationKind::InotifyWatchLimit`),
//! [`CommonDirHub::healthy_epochs`] returns `None` so `ref_cache` falls back
//! transparently to filesystem-stamped validation.

use super::debouncer::{
    degrade_paths_non_recursive, is_inotify_watch_limit_error, Forwarder, WatchDegradation,
    WatchDegradationKind,
};
use crate::supervisor::lock_or_recover;
use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

/// Maximum number of distinct per-ref keys tracked in [`RefEpochTable::per_ref`].
///
/// Bounding the map prevents ephemeral refs (e.g. temporary agent branches or
/// CI tags) from leaking memory. Writes to untracked keys once the cap is
/// reached bump the parent namespace's overflow counter instead, which still
/// invalidates any cached query referencing an untracked key in that namespace.
pub(crate) const MAX_TRACKED_REF_KEYS: usize = 4096;

/// Epoch reading for a single requested namespace or specific ref key.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ScopeEpoch {
    AllRefs {
        heads: u64,
        tags: u64,
        remotes: u64,
        stash: u64,
        other: u64,
    },
    HeadsNamespace(u64),
    TagsNamespace(u64),
    RemotesNamespace(u64),
    StashNamespace(u64),
    OtherNamespace(u64),
    SpecificRef {
        key: String,
        /// `Some(gen)` when tracked in `per_ref`; `None` when not yet tracked.
        per_ref: Option<u64>,
        /// Parent namespace overflow counter (captured only when `per_ref` is `None`).
        overflow: u64,
    },
}

/// Point-in-time epoch tuple captured for a [`crate::engine::ref_cache`] query.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct EpochSnapshot {
    pub(crate) global_rescan: u64,
    pub(crate) packed_refs: u64,
    pub(crate) reftable: u64,
    pub(crate) config: u64,
    pub(crate) head_epoch: Option<u64>,
    pub(crate) head_overflow: u64,
    pub(crate) scopes: Vec<ScopeEpoch>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum NamespaceKind {
    Heads,
    Tags,
    Remotes,
    Stash,
    Other,
}

/// Monotonic ref-generation epoch table for one canonical `<common_dir>`.
///
/// Reads and increments of known keys never acquire a write lock: the native
/// callback thread takes at most an uncontended read lock on `per_ref` and
/// performs atomic `fetch_add` operations.
pub(crate) struct RefEpochTable {
    global_rescan: AtomicU64,
    packed_refs: AtomicU64,
    reftable: AtomicU64,
    config: AtomicU64,
    head: AtomicU64,
    ns_heads: AtomicU64,
    ns_tags: AtomicU64,
    ns_remotes: AtomicU64,
    ns_stash: AtomicU64,
    ns_other: AtomicU64,
    heads_overflow: AtomicU64,
    tags_overflow: AtomicU64,
    remotes_overflow: AtomicU64,
    other_overflow: AtomicU64,
    per_ref: RwLock<HashMap<String, Arc<AtomicU64>>>,
}

impl Default for RefEpochTable {
    fn default() -> Self {
        Self::new()
    }
}

impl RefEpochTable {
    /// Creates a new table with baseline `global_rescan = 1`.
    pub(crate) fn new() -> Self {
        Self {
            global_rescan: AtomicU64::new(1),
            packed_refs: AtomicU64::new(0),
            reftable: AtomicU64::new(0),
            config: AtomicU64::new(0),
            head: AtomicU64::new(0),
            ns_heads: AtomicU64::new(0),
            ns_tags: AtomicU64::new(0),
            ns_remotes: AtomicU64::new(0),
            ns_stash: AtomicU64::new(0),
            ns_other: AtomicU64::new(0),
            heads_overflow: AtomicU64::new(0),
            tags_overflow: AtomicU64::new(0),
            remotes_overflow: AtomicU64::new(0),
            other_overflow: AtomicU64::new(0),
            per_ref: RwLock::new(HashMap::new()),
        }
    }

    pub(crate) fn bump_global_rescan(&self) {
        self.global_rescan.fetch_add(1, Ordering::Release);
    }

    pub(crate) fn bump_packed_refs(&self) {
        self.packed_refs.fetch_add(1, Ordering::Release);
        self.global_rescan.fetch_add(1, Ordering::Release);
    }

    pub(crate) fn bump_reftable(&self) {
        self.reftable.fetch_add(1, Ordering::Release);
        self.global_rescan.fetch_add(1, Ordering::Release);
    }

    pub(crate) fn bump_config(&self) {
        self.config.fetch_add(1, Ordering::Release);
        self.global_rescan.fetch_add(1, Ordering::Release);
    }

    pub(crate) fn bump_head(&self) {
        self.head.fetch_add(1, Ordering::Release);
    }

    fn bump_namespace(&self, kind: NamespaceKind) {
        match kind {
            NamespaceKind::Heads => self.ns_heads.fetch_add(1, Ordering::Release),
            NamespaceKind::Tags => self.ns_tags.fetch_add(1, Ordering::Release),
            NamespaceKind::Remotes => self.ns_remotes.fetch_add(1, Ordering::Release),
            NamespaceKind::Stash => self.ns_stash.fetch_add(1, Ordering::Release),
            NamespaceKind::Other => self.ns_other.fetch_add(1, Ordering::Release),
        };
    }

    fn bump_overflow(&self, kind: NamespaceKind) {
        match kind {
            NamespaceKind::Heads => self.heads_overflow.fetch_add(1, Ordering::Release),
            NamespaceKind::Tags => self.tags_overflow.fetch_add(1, Ordering::Release),
            NamespaceKind::Remotes => self.remotes_overflow.fetch_add(1, Ordering::Release),
            NamespaceKind::Stash => self.ns_stash.fetch_add(1, Ordering::Release),
            NamespaceKind::Other => self.other_overflow.fetch_add(1, Ordering::Release),
        };
    }

    fn overflow_for(&self, kind: NamespaceKind) -> u64 {
        match kind {
            NamespaceKind::Heads => self.heads_overflow.load(Ordering::Acquire),
            NamespaceKind::Tags => self.tags_overflow.load(Ordering::Acquire),
            NamespaceKind::Remotes => self.remotes_overflow.load(Ordering::Acquire),
            NamespaceKind::Stash => self.ns_stash.load(Ordering::Acquire),
            NamespaceKind::Other => self.other_overflow.load(Ordering::Acquire),
        }
    }

    /// Increments the per-ref epoch for `key` and its parent namespace.
    ///
    /// Fast path takes only a read lock on `per_ref`. When `key` is new and
    /// `per_ref` has reached [`MAX_TRACKED_REF_KEYS`], the write collapses into
    /// the parent namespace overflow counter so memory stays bounded.
    fn bump_ref_key(&self, key: &str, kind: NamespaceKind) {
        self.bump_namespace(kind);
        {
            let map = self.per_ref.read().unwrap_or_else(|e| e.into_inner());
            if let Some(counter) = map.get(key) {
                counter.fetch_add(1, Ordering::Release);
                return;
            }
            if map.len() >= MAX_TRACKED_REF_KEYS {
                drop(map);
                self.bump_overflow(kind);
                return;
            }
        }
        let mut map = self.per_ref.write().unwrap_or_else(|e| e.into_inner());
        if let Some(counter) = map.get(key) {
            counter.fetch_add(1, Ordering::Release);
            return;
        }
        if map.len() >= MAX_TRACKED_REF_KEYS {
            drop(map);
            self.bump_overflow(kind);
            return;
        }
        map.insert(key.to_string(), Arc::new(AtomicU64::new(1)));
    }

    /// Records a mutation to a path relative to `<common_dir>` (with `/` separators).
    pub(crate) fn record_relative_path(&self, rel: &str) {
        let rel = rel.trim_start_matches('/').trim_end_matches('/');
        if rel.is_empty() || rel.ends_with(".lock") {
            return;
        }
        if rel == "packed-refs" {
            self.bump_packed_refs();
            return;
        }
        if rel == "reftable" || rel.starts_with("reftable/") {
            self.bump_reftable();
            return;
        }
        if rel == "config"
            || rel == "shallow"
            || rel == "info/grafts"
            || rel == "refs/replace"
            || rel.starts_with("refs/replace/")
        {
            self.bump_config();
            return;
        }
        if rel == "HEAD" {
            self.bump_head();
            return;
        }
        if rel == "refs/stash" || rel == "logs/refs/stash" {
            self.bump_namespace(NamespaceKind::Stash);
            return;
        }
        if rel == "refs/heads" {
            self.bump_namespace(NamespaceKind::Heads);
            return;
        }
        if rel.starts_with("refs/heads/") {
            self.bump_ref_key(rel, NamespaceKind::Heads);
            return;
        }
        if rel == "refs/tags" {
            self.bump_namespace(NamespaceKind::Tags);
            return;
        }
        if rel.starts_with("refs/tags/") {
            self.bump_ref_key(rel, NamespaceKind::Tags);
            return;
        }
        if rel == "refs/remotes" {
            self.bump_namespace(NamespaceKind::Remotes);
            return;
        }
        if rel.starts_with("refs/remotes/") {
            self.bump_ref_key(rel, NamespaceKind::Remotes);
            return;
        }
        if rel == "refs" {
            self.bump_global_rescan();
            return;
        }
        if rel.starts_with("refs/") {
            self.bump_ref_key(rel, NamespaceKind::Other);
            return;
        }
        if rel.starts_with("worktrees/") {
            // `worktrees/<name>/HEAD`, `worktrees/<name>/config.worktree`,
            // `worktrees/<name>/refs/...`
            if rel.ends_with("/config.worktree") {
                self.bump_config();
            } else if rel.ends_with("/HEAD") || rel.contains("/refs/") || rel.ends_with("/refs") {
                self.bump_ref_key(rel, NamespaceKind::Other);
            }
        }
    }

    fn read_specific_ref(&self, key: &str, kind: NamespaceKind) -> (Option<u64>, u64) {
        let map = self.per_ref.read().unwrap_or_else(|e| e.into_inner());
        if let Some(counter) = map.get(key) {
            (Some(counter.load(Ordering::Acquire)), 0)
        } else {
            (None, self.overflow_for(kind))
        }
    }

    fn classify_scope(&self, raw_scope: &str) -> Option<ScopeEpoch> {
        let scope = raw_scope.trim_start_matches('/').trim_end_matches('/');
        if scope.is_empty() {
            return None;
        }
        if scope == "refs" {
            return Some(ScopeEpoch::AllRefs {
                heads: self.ns_heads.load(Ordering::Acquire),
                tags: self.ns_tags.load(Ordering::Acquire),
                remotes: self.ns_remotes.load(Ordering::Acquire),
                stash: self.ns_stash.load(Ordering::Acquire),
                other: self.ns_other.load(Ordering::Acquire),
            });
        }
        if scope == "refs/heads" {
            return Some(ScopeEpoch::HeadsNamespace(
                self.ns_heads.load(Ordering::Acquire),
            ));
        }
        if scope == "refs/tags" {
            return Some(ScopeEpoch::TagsNamespace(
                self.ns_tags.load(Ordering::Acquire),
            ));
        }
        if scope == "refs/remotes" {
            return Some(ScopeEpoch::RemotesNamespace(
                self.ns_remotes.load(Ordering::Acquire),
            ));
        }
        if scope == "refs/stash" || scope == "logs/refs/stash" {
            return Some(ScopeEpoch::StashNamespace(
                self.ns_stash.load(Ordering::Acquire),
            ));
        }
        if scope == "refs/replace" || scope.starts_with("refs/replace/") {
            // Covered by `config` + `global_rescan` in the snapshot header.
            return None;
        }
        if scope.starts_with("refs/heads/") {
            let (per_ref, overflow) = self.read_specific_ref(scope, NamespaceKind::Heads);
            return Some(ScopeEpoch::SpecificRef {
                key: scope.to_string(),
                per_ref,
                overflow,
            });
        }
        if scope.starts_with("refs/tags/") {
            let (per_ref, overflow) = self.read_specific_ref(scope, NamespaceKind::Tags);
            return Some(ScopeEpoch::SpecificRef {
                key: scope.to_string(),
                per_ref,
                overflow,
            });
        }
        if scope.starts_with("refs/remotes/") {
            let (per_ref, overflow) = self.read_specific_ref(scope, NamespaceKind::Remotes);
            return Some(ScopeEpoch::SpecificRef {
                key: scope.to_string(),
                per_ref,
                overflow,
            });
        }
        if let Some(rest) = scope.strip_prefix("refs/") {
            if !rest.contains('/') {
                // Two-segment namespace such as `refs/notes` or `refs/gitpulse`.
                return Some(ScopeEpoch::OtherNamespace(
                    self.ns_other.load(Ordering::Acquire),
                ));
            }
            let (per_ref, overflow) = self.read_specific_ref(scope, NamespaceKind::Other);
            return Some(ScopeEpoch::SpecificRef {
                key: scope.to_string(),
                per_ref,
                overflow,
            });
        }
        if scope.starts_with("worktrees/") {
            let (per_ref, overflow) = self.read_specific_ref(scope, NamespaceKind::Other);
            return Some(ScopeEpoch::SpecificRef {
                key: scope.to_string(),
                per_ref,
                overflow,
            });
        }
        // Any unrecognized namespace falls back to `AllRefs` so it can never be too narrow.
        Some(ScopeEpoch::AllRefs {
            heads: self.ns_heads.load(Ordering::Acquire),
            tags: self.ns_tags.load(Ordering::Acquire),
            remotes: self.ns_remotes.load(Ordering::Acquire),
            stash: self.ns_stash.load(Ordering::Acquire),
            other: self.ns_other.load(Ordering::Acquire),
        })
    }

    /// Captures a point-in-time [`EpochSnapshot`] for `private_rel_head`
    /// (`None` for the main worktree's `HEAD`, or `Some("worktrees/<name>/HEAD")`
    /// for a linked worktree) and the requested `scopes`.
    pub(crate) fn snapshot_for(
        &self,
        private_rel_head: Option<&str>,
        scopes: &[&str],
    ) -> EpochSnapshot {
        let global_rescan = self.global_rescan.load(Ordering::Acquire);
        let packed_refs = self.packed_refs.load(Ordering::Acquire);
        let reftable = self.reftable.load(Ordering::Acquire);
        let config = self.config.load(Ordering::Acquire);
        let (head_epoch, head_overflow) = match private_rel_head {
            Some(rel_head) => self.read_specific_ref(rel_head, NamespaceKind::Other),
            None => (Some(self.head.load(Ordering::Acquire)), 0),
        };
        let mut sorted: Vec<&str> = scopes.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        let captured = sorted
            .into_iter()
            .filter_map(|scope| self.classify_scope(scope))
            .collect();
        EpochSnapshot {
            global_rescan,
            packed_refs,
            reftable,
            config,
            head_epoch,
            head_overflow,
            scopes: captured,
        }
    }

    #[cfg(test)]
    pub(crate) fn global_rescan(&self) -> u64 {
        self.global_rescan.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn tracked_ref_count(&self) -> usize {
        self.per_ref.read().unwrap_or_else(|e| e.into_inner()).len()
    }
}

struct Subscriber {
    id: u64,
    /// Present for subscribers that rely on the hub to forward common-dir events
    /// (linked worktrees whose own watcher does not watch `<common_dir>`).
    forwarder: Option<Arc<Forwarder>>,
}

/// Shared watcher state for a single canonical `<common_dir>`.
pub(crate) struct HubEntry {
    common_dir: PathBuf,
    raw_common_dir: PathBuf,
    epochs: Arc<RefEpochTable>,
    /// Set to `true` only after the native watcher is registered and the
    /// initial baseline epoch is established.
    ready: AtomicBool,
    degraded_inotify: AtomicBool,
    degradation: Mutex<Option<WatchDegradation>>,
    subscribers: RwLock<Vec<Subscriber>>,
    watcher: Mutex<Option<RecommendedWatcher>>,
}

impl HubEntry {
    fn new(common_dir: PathBuf, raw_common_dir: PathBuf) -> Arc<Self> {
        Arc::new(Self {
            common_dir,
            raw_common_dir,
            epochs: Arc::new(RefEpochTable::new()),
            ready: AtomicBool::new(false),
            degraded_inotify: AtomicBool::new(false),
            degradation: Mutex::new(None),
            subscribers: RwLock::new(Vec::new()),
            watcher: Mutex::new(None),
        })
    }

    /// Returns `true` when the hub watcher is registered, baseline-ready, and
    /// has not degraded due to OS watch limits.
    pub(crate) fn is_healthy(&self) -> bool {
        self.ready.load(Ordering::Acquire) && !self.degraded_inotify.load(Ordering::Acquire)
    }

    /// Current degradation diagnostic state, if any.
    pub(crate) fn degradation(&self) -> Option<WatchDegradation> {
        lock_or_recover(&self.degradation).clone()
    }

    /// Marks the hub entry degraded due to `InotifyWatchLimit`.
    pub(crate) fn note_inotify_limit(&self, fallback_non_recursive: bool, detail: &str) {
        self.degraded_inotify.store(true, Ordering::Release);
        let mut deg = lock_or_recover(&self.degradation);
        if deg.is_none() {
            let message = format!(
                "common-dir hub inotify watch limit reached (ENOSPC); degraded (raise fs.inotify.max_user_watches): {detail}"
            );
            log::warn!(target: "watcher", "{}: {message}", self.common_dir.display());
            *deg = Some(WatchDegradation {
                kind: WatchDegradationKind::InotifyWatchLimit,
                fallback_non_recursive,
                message,
            });
        }
    }

    /// Single writer invoked on the native watcher callback thread.
    ///
    /// Increments the matching generation counters in [`RefEpochTable`] *before*
    /// routing the event to any subscribers, so readers woken by the event
    /// immediately observe the updated epoch.
    pub(crate) fn handle_event(&self, res: Result<Event, notify::Error>) {
        match &res {
            Err(err) => {
                if is_inotify_watch_limit_error(err) {
                    self.note_inotify_limit(false, &err.to_string());
                }
                self.epochs.bump_global_rescan();
            }
            Ok(event) => {
                if !matches!(event.kind, EventKind::Access(_)) {
                    if event.need_rescan() || event.paths.is_empty() {
                        self.epochs.bump_global_rescan();
                    } else {
                        for path in &event.paths {
                            if let Some(rel) = self.relative_to_common(path) {
                                self.epochs.record_relative_path(&rel);
                            }
                        }
                    }
                }
            }
        }

        // Fan out to subscribers that depend on the hub for common-dir events.
        let subs = self.subscribers.read().unwrap_or_else(|e| e.into_inner());
        let forwarders: Vec<&Arc<Forwarder>> = subs
            .iter()
            .filter_map(|sub| sub.forwarder.as_ref())
            .collect();
        if let Some((last, rest)) = forwarders.split_last() {
            for fwd in rest {
                fwd.deliver(clone_notify_result(&res));
            }
            last.deliver(res);
        }
    }

    fn relative_to_common(&self, path: &Path) -> Option<String> {
        let stripped = path
            .strip_prefix(&self.common_dir)
            .or_else(|_| path.strip_prefix(&self.raw_common_dir))
            .ok()?;
        let rel = stripped.to_string_lossy();
        #[cfg(windows)]
        let rel = rel.replace('\\', "/");
        #[cfg(not(windows))]
        let rel = rel.into_owned();
        Some(rel)
    }

    fn start_watcher(self: &Arc<Self>) -> Result<(), String> {
        let paths = vec![(self.common_dir.clone(), RecursiveMode::Recursive)];
        let try_build = |watch_paths: &[(PathBuf, RecursiveMode)]| -> Result<RecommendedWatcher, (notify::Error, String)> {
            let entry = Arc::clone(self);
            let mut watcher = RecommendedWatcher::new(
                move |res| {
                    entry.handle_event(res);
                },
                Config::default().with_poll_interval(Duration::from_millis(150)),
            )
            .map_err(|e| (e, "Failed to create common-dir hub watcher".to_string()))?;
            let mut registrar = watcher.paths_mut();
            for (path, mode) in watch_paths {
                registrar.add(path, *mode).map_err(|e| {
                    let msg = format!(
                        "Failed to watch common git directory {}: {e}",
                        path.display()
                    );
                    (e, msg)
                })?;
            }
            registrar.commit().map_err(|e| {
                let msg = format!(
                    "Failed to commit common git directory watch {}: {e}",
                    self.common_dir.display()
                );
                (e, msg)
            })?;
            Ok(watcher)
        };

        let watcher = match try_build(&paths) {
            Ok(watcher) => watcher,
            Err((err, detail)) => {
                if is_inotify_watch_limit_error(&err) {
                    let fallback = degrade_paths_non_recursive(&paths);
                    self.note_inotify_limit(true, &detail);
                    try_build(&fallback).map_err(|(_, fallback_detail)| fallback_detail)?
                } else {
                    return Err(detail);
                }
            }
        };

        *lock_or_recover(&self.watcher) = Some(watcher);
        // Baseline epoch is established once the native watcher is committed.
        self.epochs.bump_global_rescan();
        self.ready.store(true, Ordering::Release);
        Ok(())
    }

    fn stop_watcher(&self) {
        self.ready.store(false, Ordering::Release);
        let watcher = lock_or_recover(&self.watcher).take();
        drop(watcher);
    }
}

fn clone_notify_result(res: &Result<Event, notify::Error>) -> Result<Event, notify::Error> {
    match res {
        Ok(event) => Ok(event.clone()),
        Err(err) => Err(notify::Error::generic(&err.to_string())),
    }
}

/// Process-wide hub mapping canonical `<common_dir>` paths to shared [`HubEntry`] instances.
pub(crate) struct CommonDirHub {
    entries: RwLock<HashMap<PathBuf, Arc<HubEntry>>>,
    next_id: AtomicU64,
}

impl CommonDirHub {
    fn new() -> Self {
        Self {
            entries: RwLock::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        }
    }

    pub(crate) fn global() -> &'static Self {
        static HUB: OnceLock<CommonDirHub> = OnceLock::new();
        HUB.get_or_init(CommonDirHub::new)
    }

    /// Subscribes a worktree watcher to the canonical `<common_dir>`.
    ///
    /// Pass `forwarder = Some(fwd)` when the caller does not watch `<common_dir>`
    /// itself (linked worktrees), or `None` when the caller only needs the shared
    /// epoch table (main worktree whose own watcher already covers `.git`).
    pub(crate) fn subscribe(
        &self,
        common_dir: &Path,
        forwarder: Option<Arc<Forwarder>>,
    ) -> Result<HubSubscription, String> {
        let canonical = canonicalize_common_dir(common_dir);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);

        let (entry, needs_start) = {
            let mut map = self.entries.write().unwrap_or_else(|e| e.into_inner());
            if let Some(existing) = map.get(&canonical) {
                existing
                    .subscribers
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(Subscriber { id, forwarder });
                (Arc::clone(existing), false)
            } else {
                let created = HubEntry::new(canonical.clone(), common_dir.to_path_buf());
                created
                    .subscribers
                    .write()
                    .unwrap_or_else(|e| e.into_inner())
                    .push(Subscriber { id, forwarder });
                map.insert(canonical.clone(), Arc::clone(&created));
                (created, true)
            }
        };

        if needs_start {
            if let Err(err) = entry.start_watcher() {
                self.unsubscribe(&canonical, id);
                return Err(err);
            }
        }

        Ok(HubSubscription {
            common_dir: canonical,
            id,
            entry,
        })
    }

    fn unsubscribe(&self, common_dir: &Path, id: u64) {
        let removed_entry = {
            let mut map = self.entries.write().unwrap_or_else(|e| e.into_inner());
            let should_remove = if let Some(entry) = map.get(common_dir) {
                let mut subs = entry.subscribers.write().unwrap_or_else(|e| e.into_inner());
                subs.retain(|sub| sub.id != id);
                subs.is_empty()
            } else {
                false
            };
            if should_remove {
                map.remove(common_dir)
            } else {
                None
            }
        };
        // Drop the native watcher outside the hub map lock.
        if let Some(entry) = removed_entry {
            entry.stop_watcher();
        }
    }

    /// Returns the live [`RefEpochTable`] for `common_dir` if and only if a
    /// hub entry is active, baseline-ready, and not degraded.
    pub(crate) fn healthy_epochs(&self, common_dir: &Path) -> Option<Arc<RefEpochTable>> {
        let canonical = canonicalize_common_dir(common_dir);
        let map = self.entries.read().unwrap_or_else(|e| e.into_inner());
        let entry = map.get(&canonical)?;
        entry.is_healthy().then(|| Arc::clone(&entry.epochs))
    }

    /// Looks up the active [`HubEntry`] for `common_dir`, regardless of health.
    #[cfg(test)]
    pub(crate) fn entry_for(&self, common_dir: &Path) -> Option<Arc<HubEntry>> {
        let canonical = canonicalize_common_dir(common_dir);
        let map = self.entries.read().unwrap_or_else(|e| e.into_inner());
        map.get(&canonical).cloned()
    }

    /// Registers a synthetic, watcher-free [`HubEntry`] for deterministic unit
    /// tests (without consuming OS inotify descriptors).
    #[cfg(test)]
    pub(crate) fn register_test_entry(
        &self,
        common_dir: &Path,
        ready: bool,
    ) -> (HubSubscription, Arc<HubEntry>) {
        let canonical = canonicalize_common_dir(common_dir);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let entry = HubEntry::new(canonical.clone(), common_dir.to_path_buf());
        if ready {
            entry.ready.store(true, Ordering::Release);
        }
        entry
            .subscribers
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .push(Subscriber {
                id,
                forwarder: None,
            });
        self.entries
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(canonical.clone(), Arc::clone(&entry));
        let sub = HubSubscription {
            common_dir: canonical,
            id,
            entry: Arc::clone(&entry),
        };
        (sub, entry)
    }
}

/// RAII subscription guard for a [`CommonDirHub`] entry.
pub(crate) struct HubSubscription {
    common_dir: PathBuf,
    id: u64,
    entry: Arc<HubEntry>,
}

impl HubSubscription {
    pub(crate) fn degradation(&self) -> Option<WatchDegradation> {
        self.entry.degradation()
    }
}

impl Drop for HubSubscription {
    fn drop(&mut self) {
        CommonDirHub::global().unsubscribe(&self.common_dir, self.id);
    }
}

pub(crate) fn canonicalize_common_dir(path: &Path) -> PathBuf {
    crate::engine::process::canonicalize_plain(path).unwrap_or_else(|_| path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{DataChange, Flag, ModifyKind};

    fn modify_event(path: PathBuf) -> Result<Event, notify::Error> {
        Ok(Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content))).add_path(path))
    }

    #[test]
    fn branch_a_write_leaves_branch_b_epoch_unchanged() {
        let tmp = tempfile::tempdir().unwrap();
        let common = canonicalize_common_dir(tmp.path());
        let (_sub, entry) = CommonDirHub::global().register_test_entry(&common, true);

        let before_a = entry.epochs.snapshot_for(None, &["refs/heads/branch-a"]);
        let before_b = entry.epochs.snapshot_for(None, &["refs/heads/branch-b"]);
        let before_heads = entry.epochs.snapshot_for(None, &["refs/heads"]);

        entry.handle_event(modify_event(common.join("refs/heads/branch-a")));

        let after_a = entry.epochs.snapshot_for(None, &["refs/heads/branch-a"]);
        let after_b = entry.epochs.snapshot_for(None, &["refs/heads/branch-b"]);
        let after_heads = entry.epochs.snapshot_for(None, &["refs/heads"]);

        assert_ne!(before_a, after_a, "branch-a epoch must increment");
        assert_ne!(
            before_heads, after_heads,
            "refs/heads namespace must increment"
        );
        assert_eq!(
            before_b, after_b,
            "sibling branch-b epoch must stay unchanged"
        );
    }

    #[test]
    fn packed_refs_rescan_pathless_and_errors_bump_global_rescan() {
        let tmp = tempfile::tempdir().unwrap();
        let common = canonicalize_common_dir(tmp.path());
        let (_sub, entry) = CommonDirHub::global().register_test_entry(&common, true);

        let g0 = entry.epochs.global_rescan();
        entry.handle_event(modify_event(common.join("packed-refs")));
        let g1 = entry.epochs.global_rescan();
        assert!(g1 > g0, "packed-refs must bump global_rescan");

        let rescan = Event::new(EventKind::Other).set_flag(Flag::Rescan);
        entry.handle_event(Ok(rescan));
        let g2 = entry.epochs.global_rescan();
        assert!(g2 > g1, "need_rescan must bump global_rescan");

        entry.handle_event(Ok(Event::new(EventKind::Other)));
        let g3 = entry.epochs.global_rescan();
        assert!(g3 > g2, "pathless event must bump global_rescan");

        entry.handle_event(Err(notify::Error::generic("backend failure")));
        let g4 = entry.epochs.global_rescan();
        assert!(g4 > g3, "backend error must bump global_rescan");
    }

    #[test]
    fn unready_or_inotify_degraded_entry_is_not_healthy() {
        let tmp = tempfile::tempdir().unwrap();
        let common = canonicalize_common_dir(tmp.path());
        let (sub, entry) = CommonDirHub::global().register_test_entry(&common, false);

        assert!(
            CommonDirHub::global().healthy_epochs(&common).is_none(),
            "unready hub must not be trusted"
        );

        entry.ready.store(true, Ordering::Release);
        assert!(
            CommonDirHub::global().healthy_epochs(&common).is_some(),
            "ready non-degraded hub must be healthy"
        );

        entry.handle_event(Err(notify::Error::new(notify::ErrorKind::MaxFilesWatch)));
        assert_eq!(
            entry.degradation().map(|d| d.kind),
            Some(WatchDegradationKind::InotifyWatchLimit)
        );
        assert!(
            CommonDirHub::global().healthy_epochs(&common).is_none(),
            "inotify-degraded hub must fall back"
        );

        drop(sub);
        assert!(CommonDirHub::global().entry_for(&common).is_none());
    }

    #[test]
    fn per_ref_map_is_bounded_and_overflow_invalidates_untracked_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let common = canonicalize_common_dir(tmp.path());
        let (_sub, entry) = CommonDirHub::global().register_test_entry(&common, true);

        let before_untracked = entry.epochs.snapshot_for(None, &["refs/heads/late-branch"]);
        for i in 0..(MAX_TRACKED_REF_KEYS + 128) {
            entry.handle_event(modify_event(
                common.join(format!("refs/heads/ephemeral-{i}")),
            ));
        }
        assert_eq!(
            entry.epochs.tracked_ref_count(),
            MAX_TRACKED_REF_KEYS,
            "per_ref map must stay bounded at MAX_TRACKED_REF_KEYS"
        );
        let after_overflow = entry.epochs.snapshot_for(None, &["refs/heads/late-branch"]);
        assert_ne!(
            before_untracked, after_overflow,
            "overflow into parent namespace must invalidate untracked ref keys"
        );
    }
}
