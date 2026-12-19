// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Shared native watcher hub for Git `<common_dir>` directories.
//!
//! Linked worktrees of the same repository share one `<common_dir>` (where
//! `refs/heads/*`, `packed-refs`, `reftable/`, and `config` live). Previously,
//! every open worktree installed its own recursive watch on `<common_dir>` and
//! received every sibling branch ref event, turning a single branch commit into
//! an `O(W)` wakeup storm across `W` open worktrees.
//!
//! `CommonDirHub` installs a single native watch per canonical `<common_dir>`
//! and routes loose branch events under `<common_dir>/refs/heads/*` only to
//! subscribers whose tracked branch, base ref, or explicit repo-wide scope
//! matches that ref. Shared ref-store rewrites (`packed-refs`, `reftable/`,
//! `config`), non-branch refs (`refs/tags/*`, `refs/remotes/*`), backend
//! errors, `need_rescan()` events, and pathless events remain fail-open and are
//! delivered to every live subscriber.

use super::debouncer::{degrade_paths_non_recursive, is_inotify_watch_limit_error, Forwarder};
use super::filter::EventFilter;
use crate::supervisor::lock_or_recover;
use notify::{Config, Event, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock, Weak};
use std::time::{Duration, Instant};

/// Default coalescing window for rapid shared-ref bursts (`packed-refs`,
/// `refs/heads/*`, `refs/remotes/*`) routed into multiplexed worktree filters.
pub(crate) const DEFAULT_REF_COALESCE_WINDOW: Duration = Duration::from_millis(50);
/// Coalescing window for rapid shared-ref bursts (`packed-refs`, `reftable/`,
/// `refs/tags/*`, `refs/remotes/*`) delivered to active UI tab subscribers.
pub(crate) const SHARED_REF_COALESCE_WINDOW: Duration = Duration::from_millis(150);
/// Longer coalescing window for background scan-watch subscribers during
/// shared-ref bursts so parked scan watches do not wake repeatedly while
/// active tabs remain responsive.
pub(crate) const PARKED_SCAN_COALESCE_WINDOW: Duration = Duration::from_millis(2_000);

/// Delivery priority for a [`CommonDirHub`] subscriber.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SubscriberPriority {
    /// Active UI tab watch: delivered ahead of parked scan watches with a
    /// short shared-ref coalescing window.
    #[default]
    ActiveTab,
    /// Background scan watch used for status-cell vouching: deprioritized
    /// during shared-ref bursts and skipped for non-status shared refs such as
    /// `refs/tags/*`.
    ParkedScan,
}

/// Coalescable shared-ref burst categories under `<common_dir>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SharedBurstKind {
    PackedRefs = 0,
    Reftable = 1,
    Tags = 2,
    Remotes = 3,
}

impl SharedBurstKind {
    const COUNT: usize = 4;

    const fn slot(self) -> usize {
        self as usize
    }
}

/// Counters returned by [`HubEntry::handle_event_at`] for tests and benchmarks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DispatchStats {
    pub(crate) delivered: u64,
    pub(crate) coalesced_drops: u64,
    pub(crate) filtered_drops: u64,
    pub(crate) active_tab_delivered: u64,
    pub(crate) parked_scan_delivered: u64,
}

/// Which refs inside `<common_dir>` a subscribed worktree cares about.
///
/// Shared via `Arc<RwLock<RefInterest>>` between [`CommonDirHub`] and
/// [`super::filter::EventFilter`] so updating a worktree's tracked branch when
/// its own `HEAD` changes keeps both layers in sync without extra I/O on the
/// native watcher callback thread.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RefInterest {
    /// Active branch ref of this worktree (e.g. `"refs/heads/branch-a"`), or
    /// `None` when `HEAD` is detached or unreadable.
    pub(crate) tracked_branch: Option<String>,
    /// Optional base branch ref (e.g. `"refs/heads/main"`) whose moves also
    /// affect this worktree's ahead/behind or verification base.
    pub(crate) base_ref: Option<String>,
    /// Explicit repo-wide scope (e.g. a graph view or main repository view)
    /// that wants every loose branch event under `refs/heads/*`.
    pub(crate) repo_wide: bool,
}

impl RefInterest {
    /// Whether a loose branch ref (e.g. `"refs/heads/branch-a"`) should wake
    /// this subscriber.
    pub(crate) fn matches_branch(&self, branch_ref: &str) -> bool {
        if self.repo_wide {
            return true;
        }
        self.tracked_branch.as_deref() == Some(branch_ref)
            || self.base_ref.as_deref() == Some(branch_ref)
    }

    /// Reads initial interest for `git_dir` / `common_dir` from disk without
    /// spawning a `git` subprocess. Must be called off the native callback
    /// thread.
    pub(crate) fn from_git_dirs(
        git_dir: &Path,
        common_dir: Option<&Path>,
        repo_wide: bool,
    ) -> Self {
        let tracked_branch = read_head_branch_ref(git_dir);
        let base_ref = common_dir.or(Some(git_dir)).and_then(read_default_base_ref);
        Self {
            tracked_branch,
            base_ref,
            repo_wide,
        }
    }
}

/// Reads `<git_dir>/HEAD` and returns `"refs/heads/..."` when `HEAD` is a plain
/// symbolic ref to a local branch. Returns `None` for detached `HEAD` or any
/// unreadable/unexpected shape.
pub(crate) fn read_head_branch_ref(git_dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let target = raw.trim().strip_prefix("ref:")?.trim();
    if !target.starts_with("refs/heads/") {
        return None;
    }
    let valid = Path::new(target)
        .components()
        .all(|c| matches!(c, Component::Normal(_)));
    valid.then(|| target.to_string())
}

/// Best-effort zero-subprocess read of the repository's default base branch ref
/// (e.g. `"refs/heads/main"`). Checks `<common_dir>/refs/remotes/origin/HEAD`
/// first, then conventional local branch names.
pub(crate) fn read_default_base_ref(common_dir: &Path) -> Option<String> {
    if let Ok(raw) = std::fs::read_to_string(
        common_dir
            .join("refs")
            .join("remotes")
            .join("origin")
            .join("HEAD"),
    ) {
        if let Some(target) = raw.trim().strip_prefix("ref:").map(str::trim) {
            if let Some(short) = target.strip_prefix("refs/remotes/origin/") {
                if !short.is_empty()
                    && Path::new(short)
                        .components()
                        .all(|c| matches!(c, Component::Normal(_)))
                {
                    return Some(format!("refs/heads/{short}"));
                }
            }
        }
    }
    for name in ["main", "master", "trunk", "develop"] {
        if common_dir.join("refs").join("heads").join(name).is_file() {
            return Some(format!("refs/heads/{name}"));
        }
    }
    None
}

/// Classification of a `<common_dir>` filesystem event (zero-I/O).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CommonDirEventKind {
    /// Every path in the event is a loose branch ref under `<common_dir>/refs/heads/*`
    /// (excluding lockfiles). Contains the normalized `"refs/heads/..."` names.
    LooseBranches(Vec<String>),
    /// Every path in the event is a remote-tracking branch ref under
    /// `<common_dir>/refs/remotes/<remote>/<branch>` (excluding lockfiles and
    /// `HEAD`). Contains the corresponding `"refs/heads/<branch>"` names so
    /// only worktrees tracking or based on those branches (plus repo-wide
    /// views) wake, coalesced under [`SharedBurstKind::Remotes`].
    RemoteRefs { branch_refs: Vec<String> },
    /// Coalescable shared ref-store or tag burst (`packed-refs`, `reftable/`,
    /// `refs/tags/*`, or unparsed `refs/remotes/*`).
    SharedBurst(SharedBurstKind),
    /// Unconditional immediate fail-open: `config`, `need_rescan()`, pathless
    /// event, backend error, `<common_dir>` removal/rename, or unrecognized
    /// path. Never coalesced; always delivered to every live subscriber.
    FailOpenImmediate,
}

#[derive(Debug, PartialEq, Eq)]
enum PathClass {
    LooseBranch(String),
    RemoteBranch(String),
    Shared(SharedBurstKind),
    FailOpenImmediate,
}

fn classify_common_dir_path(
    path: &Path,
    common_dir: &Path,
    common_canonical: Option<&Path>,
) -> PathClass {
    let Some(relative) = path
        .strip_prefix(common_dir)
        .ok()
        .or_else(|| common_canonical.and_then(|canon| path.strip_prefix(canon).ok()))
    else {
        return PathClass::FailOpenImmediate;
    };
    let mut parts: Vec<&str> = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(os) => match os.to_str() {
                Some(s) => parts.push(s),
                None => return PathClass::FailOpenImmediate,
            },
            _ => return PathClass::FailOpenImmediate,
        }
    }
    if parts.is_empty() {
        // The `<common_dir>` root itself (e.g. directory removal or rename).
        return PathClass::FailOpenImmediate;
    }
    match parts[0] {
        "packed-refs" | "packed-refs.new" | "packed-refs.lock" if parts.len() == 1 => {
            PathClass::Shared(SharedBurstKind::PackedRefs)
        }
        "reftable" => PathClass::Shared(SharedBurstKind::Reftable),
        "refs" if parts.len() >= 2 => match parts[1] {
            "heads" if parts.len() >= 3 => {
                let last = *parts.last().unwrap_or(&"");
                if last.is_empty() || last.ends_with(".lock") {
                    PathClass::FailOpenImmediate
                } else {
                    PathClass::LooseBranch(parts.join("/"))
                }
            }
            "tags" => PathClass::Shared(SharedBurstKind::Tags),
            "remotes" => {
                if parts.len() >= 4 {
                    let last = *parts.last().unwrap_or(&"");
                    if !last.is_empty() && !last.ends_with(".lock") && parts[3] != "HEAD" {
                        let branch = parts[3..].join("/");
                        return PathClass::RemoteBranch(format!("refs/heads/{branch}"));
                    }
                }
                PathClass::Shared(SharedBurstKind::Remotes)
            }
            _ => PathClass::FailOpenImmediate,
        },
        _ => PathClass::FailOpenImmediate,
    }
}

/// Classifies `event` against `<common_dir>` with zero filesystem I/O.
///
/// - Returns [`CommonDirEventKind::LooseBranches`] when every path is a loose
///   branch ref under `<common_dir>/refs/heads/*`.
/// - Returns [`CommonDirEventKind::RemoteRefs`] when every path is a specific
///   remote branch ref under `<common_dir>/refs/remotes/<remote>/<branch>`.
/// - Returns [`CommonDirEventKind::SharedBurst`] when every path belongs to one
///   coalescable shared-ref category (`packed-refs`, `reftable/`, `refs/tags/*`,
///   or `refs/remotes/*`).
/// - Returns [`CommonDirEventKind::FailOpenImmediate`] for `need_rescan()`,
///   pathless events, `<common_dir>` root events (removal/rename), `config`,
///   mixed categories, or unrecognized paths.
pub(crate) fn classify_common_dir_event(
    event: &Event,
    common_dir: &Path,
    common_canonical: Option<&Path>,
) -> CommonDirEventKind {
    if event.need_rescan() || event.paths.is_empty() {
        return CommonDirEventKind::FailOpenImmediate;
    }
    let mut loose_branches: Vec<String> = Vec::new();
    let mut remote_branches: Vec<String> = Vec::new();
    let mut shared_kind: Option<SharedBurstKind> = None;
    let mut all_loose = true;
    let mut all_remote_branch = true;

    for path in &event.paths {
        match classify_common_dir_path(path, common_dir, common_canonical) {
            PathClass::FailOpenImmediate => return CommonDirEventKind::FailOpenImmediate,
            PathClass::LooseBranch(branch) => {
                all_remote_branch = false;
                if shared_kind.is_some() {
                    return CommonDirEventKind::FailOpenImmediate;
                }
                if !loose_branches.contains(&branch) {
                    loose_branches.push(branch);
                }
            }
            PathClass::RemoteBranch(branch) => {
                all_loose = false;
                match shared_kind {
                    None | Some(SharedBurstKind::Remotes) => {
                        if !remote_branches.contains(&branch) {
                            remote_branches.push(branch);
                        }
                    }
                    Some(_) => return CommonDirEventKind::FailOpenImmediate,
                }
            }
            PathClass::Shared(kind) => {
                all_loose = false;
                all_remote_branch = false;
                if !loose_branches.is_empty() {
                    return CommonDirEventKind::FailOpenImmediate;
                }
                if !remote_branches.is_empty() && kind != SharedBurstKind::Remotes {
                    return CommonDirEventKind::FailOpenImmediate;
                }
                match shared_kind {
                    None => shared_kind = Some(kind),
                    Some(existing) if existing == kind => {}
                    Some(_) => return CommonDirEventKind::FailOpenImmediate,
                }
            }
        }
    }

    if all_loose && !loose_branches.is_empty() {
        CommonDirEventKind::LooseBranches(loose_branches)
    } else if all_remote_branch && !remote_branches.is_empty() {
        CommonDirEventKind::RemoteRefs {
            branch_refs: remote_branches,
        }
    } else if let Some(kind) = shared_kind {
        CommonDirEventKind::SharedBurst(kind)
    } else {
        CommonDirEventKind::FailOpenImmediate
    }
}

/// Coalesces rapid bursts of identical shared-ref events (`refs/heads/*`,
/// `packed-refs`, `refs/remotes/*`) within a bounded window so multiplexed
/// worktree subscribers wake once per burst instead of once per raw write.
///
/// The first event for a key always passes immediately so `PollSkip` epochs
/// advance without delay; only duplicate bursts inside `window` are suppressed.
pub(crate) struct RefEventCoalescer {
    window: Duration,
    last_seen: Mutex<HashMap<String, Instant>>,
}

impl RefEventCoalescer {
    pub(crate) fn new(window: Duration) -> Self {
        Self {
            window,
            last_seen: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn should_deliver(&self, key: &str, now: Instant) -> bool {
        if self.window.is_zero() {
            return true;
        }
        let mut guard = lock_or_recover(&self.last_seen);
        if let Some(prev) = guard.get(key) {
            if now.saturating_duration_since(*prev) < self.window {
                return false;
            }
        }
        // Cap map size to prevent unbounded growth from transient branch names.
        if guard.len() >= 256 && !guard.contains_key(key) {
            let window = self.window;
            guard.retain(|_, ts| now.saturating_duration_since(*ts) < window);
        }
        guard.insert(key.to_string(), now);
        true
    }
}

/// Delivery sink for a [`HubEntry`] subscriber. Production uses
/// `Weak<Forwarder>` or `Weak<EventFilter>` (for multiplexed scan watches);
/// benchmarks use `Weak<AtomicU64>`; unit tests can inject a lightweight
/// closure sink.
pub(crate) enum SubscriberSink {
    Forwarder(Weak<Forwarder>),
    Filter {
        filter: Weak<EventFilter>,
        coalescer: Arc<RefEventCoalescer>,
    },
    Counter(Weak<AtomicU64>),
    #[cfg(test)]
    Callback(Weak<dyn Fn(Result<Event, notify::Error>) + Send + Sync>),
}

impl SubscriberSink {
    fn clone_weak(&self) -> Self {
        match self {
            Self::Forwarder(w) => Self::Forwarder(w.clone()),
            Self::Filter { filter, coalescer } => Self::Filter {
                filter: filter.clone(),
                coalescer: Arc::clone(coalescer),
            },
            Self::Counter(w) => Self::Counter(w.clone()),
            #[cfg(test)]
            Self::Callback(w) => Self::Callback(w.clone()),
        }
    }

    fn is_alive(&self) -> bool {
        match self {
            Self::Forwarder(w) => w.strong_count() > 0,
            Self::Filter { filter, .. } => filter.strong_count() > 0,
            Self::Counter(w) => w.strong_count() > 0,
            #[cfg(test)]
            Self::Callback(w) => w.strong_count() > 0,
        }
    }

    fn deliver(&self, res: Result<Event, notify::Error>, now: Instant) -> bool {
        match self {
            Self::Forwarder(w) => {
                if let Some(forwarder) = w.upgrade() {
                    forwarder.deliver(res);
                    true
                } else {
                    false
                }
            }
            Self::Filter { filter, coalescer } => {
                if let Some(filter) = filter.upgrade() {
                    let allow = match &res {
                        Ok(ev) if !ev.need_rescan() && !ev.paths.is_empty() => {
                            let key = ev
                                .paths
                                .iter()
                                .map(|p| p.to_string_lossy())
                                .collect::<Vec<_>>()
                                .join("\0");
                            coalescer.should_deliver(&key, now)
                        }
                        _ => true,
                    };
                    if allow {
                        let _ = filter.admit(&res);
                    }
                    true
                } else {
                    false
                }
            }
            Self::Counter(w) => {
                if let Some(counter) = w.upgrade() {
                    counter.fetch_add(1, Ordering::Relaxed);
                    true
                } else {
                    false
                }
            }
            #[cfg(test)]
            Self::Callback(w) => {
                if let Some(cb) = w.upgrade() {
                    cb(res);
                    true
                } else {
                    false
                }
            }
        }
    }
}

struct Subscriber {
    id: u64,
    sink: SubscriberSink,
    interest: Arc<RwLock<RefInterest>>,
    priority: SubscriberPriority,
    /// Last delivery timestamp per [`SharedBurstKind`] for leading-edge
    /// coalescing without heap allocation or background timers.
    last_shared_burst: [Option<Instant>; SharedBurstKind::COUNT],
}

impl Subscriber {
    fn coalesce_window(&self) -> Duration {
        match self.priority {
            SubscriberPriority::ActiveTab => SHARED_REF_COALESCE_WINDOW,
            SubscriberPriority::ParkedScan => PARKED_SCAN_COALESCE_WINDOW,
        }
    }
}

/// One watched `<common_dir>` shared across all subscribed worktrees.
pub(crate) struct HubEntry {
    common_dir: PathBuf,
    common_canonical: Option<PathBuf>,
    subscribers: Mutex<Vec<Subscriber>>,
    watcher: Mutex<Option<RecommendedWatcher>>,
}

impl HubEntry {
    pub(crate) fn new(common_dir: PathBuf) -> Self {
        let common_canonical = common_dir.canonicalize().ok();
        Self {
            common_dir,
            common_canonical,
            subscribers: Mutex::new(Vec::new()),
            watcher: Mutex::new(None),
        }
    }

    /// Clears per-subscriber coalescing timestamps so repeated benchmark
    /// samples start from an identical state.
    pub(crate) fn reset_coalesce_state(&self) {
        let mut subs = lock_or_recover(&self.subscribers);
        for sub in subs.iter_mut() {
            sub.last_shared_burst = [None; SharedBurstKind::COUNT];
        }
    }

    fn start_watcher(self: &Arc<Self>) -> Result<(), String> {
        let mut guard = lock_or_recover(&self.watcher);
        if guard.is_some() {
            return Ok(());
        }
        let weak_entry = Arc::downgrade(self);
        let build = |mode: RecursiveMode| -> Result<RecommendedWatcher, (notify::Error, String)> {
            let weak = weak_entry.clone();
            let mut watcher = RecommendedWatcher::new(
                move |res| {
                    if let Some(entry) = weak.upgrade() {
                        entry.handle_event(res);
                    }
                },
                Config::default().with_poll_interval(Duration::from_millis(150)),
            )
            .map_err(|e| {
                let msg = format!("Failed to create common-dir watcher: {e}");
                (e, msg)
            })?;
            let mut registrar = watcher.paths_mut();
            registrar.add(&self.common_dir, mode).map_err(|e| {
                let msg = format!(
                    "Failed to watch common git directory {}: {e}",
                    self.common_dir.display()
                );
                (e, msg)
            })?;
            registrar.commit().map_err(|e| {
                let msg = format!(
                    "Failed to install common-dir watch on {}: {e}",
                    self.common_dir.display()
                );
                (e, msg)
            })?;
            Ok(watcher)
        };

        let watcher = match build(RecursiveMode::Recursive) {
            Ok(w) => w,
            Err((err, detail)) if is_inotify_watch_limit_error(&err) => {
                let degraded = degrade_paths_non_recursive(&[(
                    self.common_dir.clone(),
                    RecursiveMode::Recursive,
                )]);
                log::warn!(
                    target: "watcher",
                    "CommonDirHub {}: inotify watch limit reached (ENOSPC); degrading to non-recursive: {detail}",
                    self.common_dir.display()
                );
                let mode = degraded
                    .first()
                    .map(|(_, m)| *m)
                    .unwrap_or(RecursiveMode::NonRecursive);
                build(mode).map_err(|(_, fallback_detail)| fallback_detail)?
            }
            Err((_, detail)) => return Err(detail),
        };
        *guard = Some(watcher);
        Ok(())
    }

    /// Routes one native event from `<common_dir>` to matching live subscribers.
    pub(crate) fn handle_event(&self, res: Result<Event, notify::Error>) {
        let _ = self.handle_event_at(res, Instant::now());
    }

    /// Routes one native event from `<common_dir>` at timestamp `now`,
    /// returning delivery and drop counters. Zero blocking I/O.
    pub(crate) fn handle_event_at(
        &self,
        res: Result<Event, notify::Error>,
        now: Instant,
    ) -> DispatchStats {
        let classification = match &res {
            Ok(event) => {
                classify_common_dir_event(event, &self.common_dir, self.common_canonical.as_deref())
            }
            Err(_) => CommonDirEventKind::FailOpenImmediate,
        };

        let mut stats = DispatchStats::default();
        let mut active_targets: Vec<SubscriberSink> = Vec::new();
        let mut parked_targets: Vec<SubscriberSink> = Vec::new();

        // Snapshot matching live subscribers while holding the subscribers lock
        // briefly, then deliver outside the lock so callbacks cannot deadlock.
        {
            let mut subs = lock_or_recover(&self.subscribers);
            subs.retain(|sub| sub.sink.is_alive());
            for sub in subs.iter_mut() {
                let burst_kind = match &classification {
                    CommonDirEventKind::FailOpenImmediate => None,
                    CommonDirEventKind::LooseBranches(branches) => {
                        let interest = sub.interest.read().unwrap_or_else(PoisonError::into_inner);
                        if !branches.iter().any(|b| interest.matches_branch(b)) {
                            stats.filtered_drops += 1;
                            continue;
                        }
                        None
                    }
                    CommonDirEventKind::RemoteRefs { branch_refs } => {
                        let interest = sub.interest.read().unwrap_or_else(PoisonError::into_inner);
                        if !branch_refs.iter().any(|b| interest.matches_branch(b)) {
                            stats.filtered_drops += 1;
                            continue;
                        }
                        Some(SharedBurstKind::Remotes)
                    }
                    CommonDirEventKind::SharedBurst(kind) => {
                        if matches!(kind, SharedBurstKind::Tags | SharedBurstKind::Remotes)
                            && sub.priority == SubscriberPriority::ParkedScan
                        {
                            let interest =
                                sub.interest.read().unwrap_or_else(PoisonError::into_inner);
                            if !interest.repo_wide {
                                stats.filtered_drops += 1;
                                continue;
                            }
                        }
                        Some(*kind)
                    }
                };

                if let Some(kind) = burst_kind {
                    let window = sub.coalesce_window();
                    let slot = &mut sub.last_shared_burst[kind.slot()];
                    if let Some(last) = *slot {
                        if now.saturating_duration_since(last) < window {
                            stats.coalesced_drops += 1;
                            continue;
                        }
                    }
                    *slot = Some(now);
                }

                match sub.priority {
                    SubscriberPriority::ActiveTab => active_targets.push(sub.sink.clone_weak()),
                    SubscriberPriority::ParkedScan => parked_targets.push(sub.sink.clone_weak()),
                }
            }
        }

        // Prioritize active tab subscribers ahead of parked scan subscribers.
        for sink in active_targets {
            let cloned = match &res {
                Ok(event) => Ok(event.clone()),
                Err(err) => Err(notify::Error::generic(&err.to_string())),
            };
            if sink.deliver(cloned, now) {
                stats.delivered += 1;
                stats.active_tab_delivered += 1;
            }
        }
        for sink in parked_targets {
            let cloned = match &res {
                Ok(event) => Ok(event.clone()),
                Err(err) => Err(notify::Error::generic(&err.to_string())),
            };
            if sink.deliver(cloned, now) {
                stats.delivered += 1;
                stats.parked_scan_delivered += 1;
            }
        }

        stats
    }

    pub(crate) fn add_subscriber_with_priority(
        &self,
        id: u64,
        sink: SubscriberSink,
        interest: Arc<RwLock<RefInterest>>,
        priority: SubscriberPriority,
    ) {
        let mut subs = lock_or_recover(&self.subscribers);
        subs.retain(|sub| sub.sink.is_alive());
        subs.push(Subscriber {
            id,
            sink,
            interest,
            priority,
            last_shared_burst: [None; SharedBurstKind::COUNT],
        });
    }

    #[cfg(test)]
    fn add_subscriber(&self, id: u64, sink: SubscriberSink, interest: Arc<RwLock<RefInterest>>) {
        self.add_subscriber_with_priority(id, sink, interest, SubscriberPriority::ActiveTab);
    }

    /// Removes `id` and returns `true` if no live subscribers remain.
    fn remove_subscriber(&self, id: u64) -> bool {
        let mut subs = lock_or_recover(&self.subscribers);
        subs.retain(|sub| sub.id != id && sub.sink.is_alive());
        subs.is_empty()
    }

    fn stop_watcher(&self) {
        let old = lock_or_recover(&self.watcher).take();
        drop(old);
    }
}

/// Process-wide (or test-local) registry of shared `<common_dir>` watchers.
pub(crate) struct CommonDirHub {
    entries: Mutex<HashMap<PathBuf, Arc<HubEntry>>>,
    next_id: AtomicU64,
}

impl CommonDirHub {
    pub(crate) fn new() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        }
    }

    pub(crate) fn global() -> &'static Arc<Self> {
        static HUB: OnceLock<Arc<CommonDirHub>> = OnceLock::new();
        HUB.get_or_init(|| Arc::new(CommonDirHub::new()))
    }

    fn canonical_key(common_dir: &Path) -> PathBuf {
        common_dir
            .canonicalize()
            .unwrap_or_else(|_| common_dir.to_path_buf())
    }

    /// Subscribes `forwarder` (with `interest` and [`SubscriberPriority::ActiveTab`])
    /// to `<common_dir>`. Starts a shared native watcher on `<common_dir>` if
    /// one is not already active.
    #[allow(dead_code)]
    pub(crate) fn subscribe(
        self: &Arc<Self>,
        common_dir: &Path,
        forwarder: &Arc<Forwarder>,
        interest: Arc<RwLock<RefInterest>>,
    ) -> Result<CommonDirSubscription, String> {
        self.subscribe_with_priority(
            common_dir,
            forwarder,
            interest,
            SubscriberPriority::ActiveTab,
        )
    }

    /// Subscribes `forwarder` with explicit `priority` to `<common_dir>`.
    pub(crate) fn subscribe_with_priority(
        self: &Arc<Self>,
        common_dir: &Path,
        forwarder: &Arc<Forwarder>,
        interest: Arc<RwLock<RefInterest>>,
        priority: SubscriberPriority,
    ) -> Result<CommonDirSubscription, String> {
        self.subscribe_sink(
            common_dir,
            SubscriberSink::Forwarder(Arc::downgrade(forwarder)),
            interest,
            priority,
            true,
        )
    }

    /// Subscribes a multiplexed worktree's [`EventFilter`] to `<common_dir>`,
    /// filtering loose and remote branch writes by `interest` and coalescing
    /// rapid ref bursts before advancing the worktree's `PollSkip` epoch.
    pub(crate) fn subscribe_filter(
        self: &Arc<Self>,
        common_dir: &Path,
        filter: &Arc<EventFilter>,
        interest: Arc<RwLock<RefInterest>>,
        coalesce_window: Duration,
        start_native: bool,
    ) -> Result<CommonDirSubscription, String> {
        self.subscribe_sink(
            common_dir,
            SubscriberSink::Filter {
                filter: Arc::downgrade(filter),
                coalescer: Arc::new(RefEventCoalescer::new(coalesce_window)),
            },
            interest,
            SubscriberPriority::ParkedScan,
            start_native,
        )
    }

    /// Dispatches a synthetic event to the entry for `common_dir` (if any).
    /// Used by unit tests to verify `CommonDirHub` routing and coalescing
    /// without relying on OS event timing.
    #[cfg(test)]
    pub(crate) fn dispatch_event(&self, common_dir: &Path, res: Result<Event, notify::Error>) {
        let key = Self::canonical_key(common_dir);
        let entry = {
            let map = lock_or_recover(&self.entries);
            map.get(&key).cloned()
        };
        if let Some(entry) = entry {
            entry.handle_event(res);
        }
    }

    fn subscribe_sink(
        self: &Arc<Self>,
        common_dir: &Path,
        sink: SubscriberSink,
        interest: Arc<RwLock<RefInterest>>,
        priority: SubscriberPriority,
        start_native: bool,
    ) -> Result<CommonDirSubscription, String> {
        let key = Self::canonical_key(common_dir);
        let entry = {
            let mut map = lock_or_recover(&self.entries);
            Arc::clone(
                map.entry(key.clone())
                    .or_insert_with(|| Arc::new(HubEntry::new(common_dir.to_path_buf()))),
            )
        };
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        entry.add_subscriber_with_priority(id, sink, interest, priority);
        if start_native {
            if let Err(err) = entry.start_watcher() {
                let empty = entry.remove_subscriber(id);
                if empty {
                    let mut map = lock_or_recover(&self.entries);
                    if map.get(&key).is_some_and(|cur| Arc::ptr_eq(cur, &entry)) {
                        map.remove(&key);
                    }
                }
                return Err(err);
            }
        }
        Ok(CommonDirSubscription {
            hub: Arc::clone(self),
            key,
            entry,
            id,
        })
    }

    fn unsubscribe(&self, key: &Path, entry: &Arc<HubEntry>, id: u64) {
        let empty = entry.remove_subscriber(id);
        if empty {
            let mut map = lock_or_recover(&self.entries);
            if map.get(key).is_some_and(|cur| Arc::ptr_eq(cur, entry)) {
                // Re-check under the map lock to avoid racing a concurrent subscribe.
                let still_empty = lock_or_recover(&entry.subscribers).is_empty();
                if still_empty {
                    map.remove(key);
                    drop(map);
                    entry.stop_watcher();
                }
            }
        }
    }
}

/// RAII subscription handle held by a worktree's watcher registration.
/// Unsubscribes (and tears down the shared watcher when the last subscriber
/// leaves) on drop.
pub(crate) struct CommonDirSubscription {
    hub: Arc<CommonDirHub>,
    key: PathBuf,
    entry: Arc<HubEntry>,
    id: u64,
}

impl Drop for CommonDirSubscription {
    fn drop(&mut self) {
        self.hub.unsubscribe(&self.key, &self.entry, self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{DataChange, ModifyKind};
    use notify::EventKind;
    use std::sync::atomic::AtomicUsize;

    type TestCallback = Arc<dyn Fn(Result<Event, notify::Error>) + Send + Sync>;

    fn make_entry(common_dir: &Path) -> HubEntry {
        HubEntry::new(common_dir.to_path_buf())
    }

    fn add_test_subscriber(
        entry: &HubEntry,
        id: u64,
        interest: RefInterest,
    ) -> (Arc<AtomicUsize>, Arc<RwLock<RefInterest>>, TestCallback) {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        let cb: TestCallback = Arc::new(move |_res| {
            hits_clone.fetch_add(1, Ordering::SeqCst);
        });
        let interest = Arc::new(RwLock::new(interest));
        entry.add_subscriber(
            id,
            SubscriberSink::Callback(Arc::downgrade(&cb)),
            Arc::clone(&interest),
        );
        (hits, interest, cb)
    }

    fn write_event(path: PathBuf) -> Result<Event, notify::Error> {
        Ok(Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content))).add_path(path))
    }

    #[test]
    fn loose_branch_commit_wakes_only_matching_worktree_not_siblings() {
        let temp = tempfile::tempdir().unwrap();
        let common = temp.path().join(".git");
        std::fs::create_dir_all(common.join("refs/heads")).unwrap();
        let entry = make_entry(&common);

        let (hits_a, _int_a, _keep_a) = add_test_subscriber(
            &entry,
            1,
            RefInterest {
                tracked_branch: Some("refs/heads/branch-a".into()),
                base_ref: Some("refs/heads/main".into()),
                repo_wide: false,
            },
        );
        let (hits_b, _int_b, _keep_b) = add_test_subscriber(
            &entry,
            2,
            RefInterest {
                tracked_branch: Some("refs/heads/branch-b".into()),
                base_ref: Some("refs/heads/main".into()),
                repo_wide: false,
            },
        );
        let (hits_wide, _int_wide, _keep_wide) = add_test_subscriber(
            &entry,
            3,
            RefInterest {
                tracked_branch: Some("refs/heads/main".into()),
                base_ref: None,
                repo_wide: true,
            },
        );

        // Commit on refs/heads/branch-a wakes worktree A and repo-wide view, NOT worktree B.
        entry.handle_event(write_event(common.join("refs/heads/branch-a")));
        assert_eq!(
            hits_a.load(Ordering::SeqCst),
            1,
            "branch-a subscriber wakes"
        );
        assert_eq!(
            hits_b.load(Ordering::SeqCst),
            0,
            "branch-b sibling must receive zero wakeups"
        );
        assert_eq!(
            hits_wide.load(Ordering::SeqCst),
            1,
            "repo-wide subscriber wakes"
        );

        // Commit on shared base ref refs/heads/main wakes A, B, and repo-wide.
        entry.handle_event(write_event(common.join("refs/heads/main")));
        assert_eq!(hits_a.load(Ordering::SeqCst), 2, "base ref wakes A");
        assert_eq!(hits_b.load(Ordering::SeqCst), 1, "base ref wakes B");
        assert_eq!(hits_wide.load(Ordering::SeqCst), 2, "base ref wakes wide");
    }

    #[test]
    fn switching_tracked_branch_updates_routing_immediately() {
        let temp = tempfile::tempdir().unwrap();
        let common = temp.path().join(".git");
        std::fs::create_dir_all(common.join("refs/heads")).unwrap();
        let entry = make_entry(&common);

        let (hits, interest, _keep) = add_test_subscriber(
            &entry,
            1,
            RefInterest {
                tracked_branch: Some("refs/heads/branch-a".into()),
                base_ref: None,
                repo_wide: false,
            },
        );

        entry.handle_event(write_event(common.join("refs/heads/branch-b")));
        assert_eq!(hits.load(Ordering::SeqCst), 0);

        // Simulate HEAD switch to branch-b.
        interest.write().unwrap().tracked_branch = Some("refs/heads/branch-b".into());
        entry.handle_event(write_event(common.join("refs/heads/branch-b")));
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Old branch-a no longer wakes this subscriber.
        entry.handle_event(write_event(common.join("refs/heads/branch-a")));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn fail_open_events_deliver_to_all_live_subscribers() {
        let temp = tempfile::tempdir().unwrap();
        let common = temp.path().join(".git");
        std::fs::create_dir_all(common.join("refs/heads")).unwrap();
        let entry = make_entry(&common);

        let (hits_a, _ia, _ka) = add_test_subscriber(
            &entry,
            1,
            RefInterest {
                tracked_branch: Some("refs/heads/branch-a".into()),
                base_ref: None,
                repo_wide: false,
            },
        );
        let (hits_b, _ib, _kb) = add_test_subscriber(
            &entry,
            2,
            RefInterest {
                tracked_branch: Some("refs/heads/branch-b".into()),
                base_ref: None,
                repo_wide: false,
            },
        );

        let fail_open_events: Vec<(&str, Result<Event, notify::Error>)> = vec![
            ("packed-refs", write_event(common.join("packed-refs"))),
            ("reftable", write_event(common.join("reftable/tables.list"))),
            ("config", write_event(common.join("config"))),
            (
                "need_rescan",
                Ok(Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan)),
            ),
            (
                "backend error",
                Err(notify::Error::generic("queue overflow")),
            ),
            ("pathless event", Ok(Event::new(EventKind::Other))),
        ];

        for (i, (label, event)) in fail_open_events.into_iter().enumerate() {
            entry.handle_event(event);
            let expected = i + 1;
            assert_eq!(
                hits_a.load(Ordering::SeqCst),
                expected,
                "{label} must deliver to subscriber A"
            );
            assert_eq!(
                hits_b.load(Ordering::SeqCst),
                expected,
                "{label} must deliver to subscriber B"
            );
        }
    }

    #[test]
    fn nested_branch_names_route_by_full_ref_path() {
        let temp = tempfile::tempdir().unwrap();
        let common = temp.path().join(".git");
        std::fs::create_dir_all(common.join("refs/heads/agent")).unwrap();
        let entry = make_entry(&common);

        let (hits_a, _ia, _ka) = add_test_subscriber(
            &entry,
            1,
            RefInterest {
                tracked_branch: Some("refs/heads/agent/task-1".into()),
                base_ref: None,
                repo_wide: false,
            },
        );
        let (hits_b, _ib, _kb) = add_test_subscriber(
            &entry,
            2,
            RefInterest {
                tracked_branch: Some("refs/heads/agent/task-2".into()),
                base_ref: None,
                repo_wide: false,
            },
        );

        entry.handle_event(write_event(common.join("refs/heads/agent/task-1")));
        assert_eq!(hits_a.load(Ordering::SeqCst), 1);
        assert_eq!(hits_b.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn fifty_worktrees_loose_branch_and_shared_ref_burst_coalescing() {
        let temp = tempfile::tempdir().unwrap();
        let common = temp.path().join(".git");
        std::fs::create_dir_all(common.join("refs/heads")).unwrap();
        let entry = make_entry(&common);

        let mut counters: Vec<Arc<AtomicU64>> = Vec::with_capacity(50);
        // Subscriber 0: repo-wide ActiveTab view on main.
        let wide_hits = Arc::new(AtomicU64::new(0));
        entry.add_subscriber_with_priority(
            1,
            SubscriberSink::Counter(Arc::downgrade(&wide_hits)),
            Arc::new(RwLock::new(RefInterest {
                tracked_branch: Some("refs/heads/main".into()),
                base_ref: None,
                repo_wide: true,
            })),
            SubscriberPriority::ActiveTab,
        );
        counters.push(wide_hits);

        // Subscribers 1..50: 49 linked worktrees (first 23 ActiveTab, remaining 26 ParkedScan).
        for i in 1..50usize {
            let hits = Arc::new(AtomicU64::new(0));
            let priority = if i < 24 {
                SubscriberPriority::ActiveTab
            } else {
                SubscriberPriority::ParkedScan
            };
            entry.add_subscriber_with_priority(
                (i + 1) as u64,
                SubscriberSink::Counter(Arc::downgrade(&hits)),
                Arc::new(RwLock::new(RefInterest {
                    tracked_branch: Some(format!("refs/heads/wt-{i:02}")),
                    base_ref: Some("refs/heads/main".into()),
                    repo_wide: false,
                })),
                priority,
            );
            counters.push(hits);
        }

        let t0 = Instant::now();

        // 1. Loose branch commit on wt-07 wakes ONLY wt-07 + repo-wide view (2 of 50).
        let loose = entry.handle_event_at(write_event(common.join("refs/heads/wt-07")), t0);
        assert_eq!(loose.delivered, 2);
        assert_eq!(loose.filtered_drops, 48);
        assert_eq!(counters[0].load(Ordering::Relaxed), 1, "repo-wide wakes");
        assert_eq!(
            counters[7].load(Ordering::Relaxed),
            1,
            "matching worktree wakes"
        );
        for (idx, counter) in counters.iter().enumerate() {
            if idx != 0 && idx != 7 {
                assert_eq!(
                    counter.load(Ordering::Relaxed),
                    0,
                    "unrelated worktree {idx} must not wake"
                );
            }
        }

        // 2. Burst of 20 packed-refs writes within the coalescing window must NOT
        // trigger 1,000 raw deliveries; it collapses to 1 delivery per subscriber (50 total).
        let mut packed_delivered = 0u64;
        let mut packed_coalesced = 0u64;
        for step in 0..20u64 {
            let stats = entry.handle_event_at(
                write_event(common.join("packed-refs")),
                t0 + Duration::from_millis(step * 5),
            );
            packed_delivered += stats.delivered;
            packed_coalesced += stats.coalesced_drops;
        }
        assert_eq!(
            packed_delivered, 50,
            "leading-edge delivers once per subscriber"
        );
        assert_eq!(
            packed_coalesced, 950,
            "remaining 19 writes coalesce for all 50 subscribers"
        );

        // After ActiveTab window (150ms) elapses, ActiveTab subscribers wake again
        // while ParkedScan subscribers stay coalesced within PARKED_SCAN_COALESCE_WINDOW.
        let after_tab_window = entry.handle_event_at(
            write_event(common.join("packed-refs")),
            t0 + SHARED_REF_COALESCE_WINDOW,
        );
        assert_eq!(after_tab_window.active_tab_delivered, 24);
        assert_eq!(after_tab_window.parked_scan_delivered, 0);
        assert_eq!(after_tab_window.coalesced_drops, 26);

        // 3. Burst of 20 refs/remotes/origin/wt-07 writes filters to wt-07 + repo-wide
        // and coalesces to 2 deliveries total (not 1,000).
        let mut remote_delivered = 0u64;
        let mut remote_coalesced = 0u64;
        let mut remote_filtered = 0u64;
        for step in 0..20u64 {
            let stats = entry.handle_event_at(
                write_event(common.join("refs/remotes/origin/wt-07")),
                t0 + Duration::from_millis(step * 5),
            );
            remote_delivered += stats.delivered;
            remote_coalesced += stats.coalesced_drops;
            remote_filtered += stats.filtered_drops;
        }
        assert_eq!(remote_delivered, 2);
        assert_eq!(remote_coalesced, 38);
        assert_eq!(remote_filtered, 960);

        // 4. Burst of 20 refs/tags/* writes skips non-repo-wide ParkedScan subscribers
        // and coalesces ActiveTab deliveries to 24 total (not 1,000).
        let mut tag_delivered = 0u64;
        let mut tag_filtered = 0u64;
        for step in 0..20u64 {
            let stats = entry.handle_event_at(
                write_event(common.join(format!("refs/tags/v1.0.{step}"))),
                t0 + Duration::from_millis(step * 5),
            );
            tag_delivered += stats.delivered;
            tag_filtered += stats.filtered_drops;
        }
        assert_eq!(tag_delivered, 24);
        assert_eq!(tag_filtered, 26 * 20);
    }

    #[test]
    fn active_tabs_deliver_before_parked_scans_and_common_dir_removal_fails_open() {
        let temp = tempfile::tempdir().unwrap();
        let common = temp.path().join(".git");
        std::fs::create_dir_all(common.join("refs/heads")).unwrap();
        let entry = make_entry(&common);

        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let order_parked = Arc::clone(&order);
        let parked_cb: TestCallback = Arc::new(move |_| {
            order_parked.lock().unwrap().push("parked");
        });
        let order_active = Arc::clone(&order);
        let active_cb: TestCallback = Arc::new(move |_| {
            order_active.lock().unwrap().push("active");
        });

        // Register ParkedScan BEFORE ActiveTab to prove delivery prioritizes ActiveTab.
        entry.add_subscriber_with_priority(
            1,
            SubscriberSink::Callback(Arc::downgrade(&parked_cb)),
            Arc::new(RwLock::new(RefInterest::default())),
            SubscriberPriority::ParkedScan,
        );
        entry.add_subscriber_with_priority(
            2,
            SubscriberSink::Callback(Arc::downgrade(&active_cb)),
            Arc::new(RwLock::new(RefInterest::default())),
            SubscriberPriority::ActiveTab,
        );

        let t0 = Instant::now();
        let stats = entry.handle_event_at(write_event(common.join("packed-refs")), t0);
        assert_eq!(stats.delivered, 2);
        assert_eq!(*order.lock().unwrap(), vec!["active", "parked"]);

        // `<common_dir>` removal/rename is always FailOpenImmediate (never coalesced).
        order.lock().unwrap().clear();
        let remove_ev = Ok(
            Event::new(EventKind::Remove(notify::event::RemoveKind::Folder))
                .add_path(common.clone()),
        );
        let rename_ev = Ok(Event::new(EventKind::Modify(ModifyKind::Name(
            notify::event::RenameMode::Both,
        )))
        .add_path(common.clone()));
        assert_eq!(entry.handle_event_at(remove_ev, t0).delivered, 2);
        assert_eq!(entry.handle_event_at(rename_ev, t0).delivered, 2);
        assert_eq!(
            *order.lock().unwrap(),
            vec!["active", "parked", "active", "parked"]
        );
    }
}
