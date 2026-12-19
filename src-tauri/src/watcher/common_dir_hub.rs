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

    /// Whether a remote-tracking ref (e.g. `"refs/remotes/origin/main"`)
    /// corresponds to this subscriber's tracked branch, base ref, or repo-wide
    /// scope.
    pub(crate) fn matches_remote_ref(&self, remote_ref: &str) -> bool {
        if self.repo_wide {
            return true;
        }
        let Some(rest) = remote_ref.strip_prefix("refs/remotes/") else {
            return true;
        };
        let Some((_remote, branch)) = rest.split_once('/') else {
            return true;
        };
        if branch.is_empty() || branch == "HEAD" {
            return true;
        }
        let as_local = format!("refs/heads/{branch}");
        self.tracked_branch.as_deref() == Some(as_local.as_str())
            || self.base_ref.as_deref() == Some(as_local.as_str())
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
    /// Fail-open: shared ref-store rewrite (`packed-refs`, `reftable/`, `config`),
    /// non-branch ref, `need_rescan()`, pathless event, or unrecognized path.
    SharedOrFailOpen,
}

/// Extracts `"refs/heads/<name>"` from `path` if it lies strictly beneath
/// `<common_dir>/refs/heads/` and is not a `.lock` transient. Zero-I/O.
pub(crate) fn extract_loose_branch_ref(
    path: &Path,
    common_dir: &Path,
    common_canonical: Option<&Path>,
) -> Option<String> {
    let relative = path
        .strip_prefix(common_dir)
        .ok()
        .or_else(|| common_canonical.and_then(|canon| path.strip_prefix(canon).ok()))?;
    let mut parts: Vec<&str> = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(os) => parts.push(os.to_str()?),
            _ => return None,
        }
    }
    if parts.len() < 3 || parts[0] != "refs" || parts[1] != "heads" {
        return None;
    }
    let last = *parts.last()?;
    if last.is_empty() || last.ends_with(".lock") {
        return None;
    }
    Some(parts.join("/"))
}

/// Classifies `event` against `<common_dir>` with zero filesystem I/O.
///
/// Only returns [`CommonDirEventKind::LooseBranches`] when `event` has no
/// rescan flag, has at least one path, and EVERY path is a loose branch ref
/// under `<common_dir>/refs/heads/*` (or a `.lock` file under
/// `<common_dir>/refs/heads/*` alongside a branch ref). Any shared file
/// (`packed-refs`, `reftable/`, `config`, `refs/tags/*`, `refs/remotes/*`,
/// bare `refs/heads`, or unknown path) returns
/// [`CommonDirEventKind::SharedOrFailOpen`].
pub(crate) fn classify_common_dir_event(
    event: &Event,
    common_dir: &Path,
    common_canonical: Option<&Path>,
) -> CommonDirEventKind {
    if event.need_rescan() || event.paths.is_empty() {
        return CommonDirEventKind::SharedOrFailOpen;
    }
    let mut branches = Vec::with_capacity(event.paths.len());
    for path in &event.paths {
        if let Some(branch) = extract_loose_branch_ref(path, common_dir, common_canonical) {
            if !branches.contains(&branch) {
                branches.push(branch);
            }
        } else {
            return CommonDirEventKind::SharedOrFailOpen;
        }
    }
    if branches.is_empty() {
        CommonDirEventKind::SharedOrFailOpen
    } else {
        CommonDirEventKind::LooseBranches(branches)
    }
}

/// Extracts `"refs/remotes/<remote>/<branch>"` from `path` if it lies beneath
/// `<common_dir>/refs/remotes/`, is not `HEAD`, and is not a `.lock` transient.
/// Zero-I/O.
pub(crate) fn extract_remote_branch_ref(
    path: &Path,
    common_dir: &Path,
    common_canonical: Option<&Path>,
) -> Option<String> {
    let relative = path
        .strip_prefix(common_dir)
        .ok()
        .or_else(|| common_canonical.and_then(|canon| path.strip_prefix(canon).ok()))?;
    let mut parts: Vec<&str> = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(os) => parts.push(os.to_str()?),
            _ => return None,
        }
    }
    if parts.len() < 4 || parts[0] != "refs" || parts[1] != "remotes" {
        return None;
    }
    let last = *parts.last()?;
    if last.is_empty() || last == "HEAD" || last.ends_with(".lock") {
        return None;
    }
    Some(parts.join("/"))
}

/// Detailed classification for multiplexed `<common_dir>` routing, separating
/// remote-tracking refs from fail-open shared files (`packed-refs`, `config`,
/// `reftable/`, tags).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CommonDirRefKind {
    LooseBranches(Vec<String>),
    RemoteRefs(Vec<String>),
    SharedOrFailOpen,
}

pub(crate) fn classify_common_dir_ref_event(
    event: &Event,
    common_dir: &Path,
    common_canonical: Option<&Path>,
) -> CommonDirRefKind {
    if event.need_rescan() || event.paths.is_empty() {
        return CommonDirRefKind::SharedOrFailOpen;
    }
    if let CommonDirEventKind::LooseBranches(branches) =
        classify_common_dir_event(event, common_dir, common_canonical)
    {
        return CommonDirRefKind::LooseBranches(branches);
    }
    let mut remotes = Vec::with_capacity(event.paths.len());
    for path in &event.paths {
        if let Some(remote_ref) = extract_remote_branch_ref(path, common_dir, common_canonical) {
            if !remotes.contains(&remote_ref) {
                remotes.push(remote_ref);
            }
        } else {
            return CommonDirRefKind::SharedOrFailOpen;
        }
    }
    if remotes.is_empty() {
        CommonDirRefKind::SharedOrFailOpen
    } else {
        CommonDirRefKind::RemoteRefs(remotes)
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
/// unit tests can inject a lightweight closure sink.
enum SubscriberSink {
    Forwarder(Weak<Forwarder>),
    Filter {
        filter: Weak<EventFilter>,
        coalescer: Arc<RefEventCoalescer>,
    },
    #[cfg(test)]
    Callback(Weak<dyn Fn(Result<Event, notify::Error>) + Send + Sync>),
}

impl SubscriberSink {
    fn is_alive(&self) -> bool {
        match self {
            Self::Forwarder(w) => w.strong_count() > 0,
            Self::Filter { filter, .. } => filter.strong_count() > 0,
            #[cfg(test)]
            Self::Callback(w) => w.strong_count() > 0,
        }
    }

    fn is_multiplex_filter(&self) -> bool {
        matches!(self, Self::Filter { .. })
    }

    fn deliver(&self, res: Result<Event, notify::Error>, coalesce_key: Option<&str>) -> bool {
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
                    let allow = match coalesce_key {
                        Some(key) => coalescer.should_deliver(key, Instant::now()),
                        None => true,
                    };
                    if allow {
                        let _ = filter.admit(&res);
                    }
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
}

/// One watched `<common_dir>` shared across all subscribed worktrees.
pub(crate) struct HubEntry {
    common_dir: PathBuf,
    common_canonical: Option<PathBuf>,
    subscribers: Mutex<Vec<Subscriber>>,
    watcher: Mutex<Option<RecommendedWatcher>>,
}

impl HubEntry {
    fn new(common_dir: PathBuf) -> Self {
        let common_canonical = common_dir.canonicalize().ok();
        Self {
            common_dir,
            common_canonical,
            subscribers: Mutex::new(Vec::new()),
            watcher: Mutex::new(None),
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
        let classification = match &res {
            Ok(event) => classify_common_dir_ref_event(
                event,
                &self.common_dir,
                self.common_canonical.as_deref(),
            ),
            Err(_) => CommonDirRefKind::SharedOrFailOpen,
        };

        // Compute a coalescing key for multiplexed filter subscribers. Errors,
        // `need_rescan()`, and pathless events never coalesce (fail-open).
        let coalesce_key: Option<String> = match &res {
            Ok(event) if !event.need_rescan() && !event.paths.is_empty() => match &classification {
                CommonDirRefKind::LooseBranches(branches) => {
                    Some(format!("b:{}", branches.join(",")))
                }
                CommonDirRefKind::RemoteRefs(remotes) => Some(format!("r:{}", remotes.join(","))),
                CommonDirRefKind::SharedOrFailOpen => {
                    let is_packed_refs = event.paths.iter().all(|p| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n == "packed-refs")
                    });
                    is_packed_refs.then(|| "shared:packed-refs".to_string())
                }
            },
            _ => None,
        };

        // Snapshot matching live subscribers while holding the subscribers lock
        // briefly, then deliver outside the lock so callbacks cannot deadlock.
        let targets: Vec<SubscriberSink> = {
            let mut subs = lock_or_recover(&self.subscribers);
            subs.retain(|sub| sub.sink.is_alive());
            subs.iter()
                .filter(|sub| match &classification {
                    CommonDirRefKind::SharedOrFailOpen => true,
                    CommonDirRefKind::LooseBranches(branches) => {
                        let interest = sub.interest.read().unwrap_or_else(PoisonError::into_inner);
                        branches.iter().any(|b| interest.matches_branch(b))
                    }
                    CommonDirRefKind::RemoteRefs(remotes) => {
                        // Multiplexed filter subscribers filter remote refs by RefInterest;
                        // legacy Forwarder/Callback subscribers keep fail-open delivery.
                        if !sub.sink.is_multiplex_filter() {
                            return true;
                        }
                        let interest = sub.interest.read().unwrap_or_else(PoisonError::into_inner);
                        remotes.iter().any(|r| interest.matches_remote_ref(r))
                    }
                })
                .map(|sub| match &sub.sink {
                    SubscriberSink::Forwarder(w) => SubscriberSink::Forwarder(w.clone()),
                    SubscriberSink::Filter { filter, coalescer } => SubscriberSink::Filter {
                        filter: filter.clone(),
                        coalescer: Arc::clone(coalescer),
                    },
                    #[cfg(test)]
                    SubscriberSink::Callback(w) => SubscriberSink::Callback(w.clone()),
                })
                .collect()
        };

        for sink in targets {
            let cloned = match &res {
                Ok(event) => Ok(event.clone()),
                Err(err) => Err(notify::Error::generic(&err.to_string())),
            };
            let _ = sink.deliver(cloned, coalesce_key.as_deref());
        }
    }

    fn add_subscriber(&self, id: u64, sink: SubscriberSink, interest: Arc<RwLock<RefInterest>>) {
        let mut subs = lock_or_recover(&self.subscribers);
        subs.retain(|sub| sub.sink.is_alive());
        subs.push(Subscriber { id, sink, interest });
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

    /// Subscribes `forwarder` (with `interest`) to `<common_dir>`. Starts a
    /// shared native watcher on `<common_dir>` if one is not already active.
    pub(crate) fn subscribe(
        self: &Arc<Self>,
        common_dir: &Path,
        forwarder: &Arc<Forwarder>,
        interest: Arc<RwLock<RefInterest>>,
    ) -> Result<CommonDirSubscription, String> {
        self.subscribe_sink(
            common_dir,
            SubscriberSink::Forwarder(Arc::downgrade(forwarder)),
            interest,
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
        entry.add_subscriber(id, sink, interest);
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
}
