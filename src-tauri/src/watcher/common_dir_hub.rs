//! Per-repository shared watcher hub for Git common directories (`<common_dir>`).
//!
//! Every worktree in a repository family (the main checkout, linked worktrees,
//! and background scan watches) shares one `<common_dir>` (typically
//! `<main>/.git`). Watching `<common_dir>` recursively once per worktree fans
//! every `.git` write out across up to 56 OS streams, bumping `PollSkip` epochs
//! and triggering subprocess storms on untouched sibling worktrees.
//!
//! [`CommonDirHub`] maintains at most one live [`RecommendedWatcher`] per
//! canonical `<common_dir>` path. Inside its callback — without ever acquiring
//! [`super::debouncer::Registration`] locks or spawning subprocesses — it drops
//! git-internal noise once, routes worktree-private writes (`worktrees/<name>/
//! {index,logs}` and main `{HEAD,index,logs}`) only to the owning checkout, and
//! broadcasts shared updates (`refs/`, `packed-refs`, `config`, `info/exclude`,
//! `worktrees/<name>/HEAD`), backend errors, and `Flag::Rescan` events to all
//! active subscribers of that `<common_dir>`.

use super::debouncer::{
    degrade_paths_non_recursive, is_inotify_watch_limit_error, Forwarder, WatchDegradation,
    WatchDegradationKind,
};
use super::{
    is_fsmonitor_daemon_path, is_noise_leaf_name, is_teardown_aside_path, is_turn_checkpoint_ref,
};
use crate::supervisor::lock_or_recover;
use notify::event::ModifyKind;
use notify::{Config, ErrorKind, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock, Weak};
use std::time::Duration;

/// Checkout identity of a subscriber relative to its `<common_dir>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CheckoutIdentity {
    /// Main checkout or bare repository (`git_dir == common_dir`).
    Main,
    /// Linked worktree whose private git directory is `<common_dir>/worktrees/<name>`.
    Linked(OsString),
    /// Private git directory lies outside `<common_dir>` (e.g. synthetic test layouts).
    External,
}

impl CheckoutIdentity {
    /// Classifies `git_dir` relative to `common_dir` (both canonicalized when possible).
    pub(crate) fn classify(common_dir: &Path, git_dir: &Path) -> Self {
        let common_canon = canonical_or_raw(common_dir);
        let git_canon = canonical_or_raw(git_dir);
        if git_canon == common_canon || git_dir == common_dir {
            return Self::Main;
        }
        let rel = git_canon
            .strip_prefix(&common_canon)
            .ok()
            .or_else(|| git_dir.strip_prefix(common_dir).ok());
        if let Some(rel) = rel {
            let mut comps = rel.components().map(|c| c.as_os_str());
            if comps.next() == Some(std::ffi::OsStr::new("worktrees")) {
                if let Some(name) = comps.next() {
                    if comps.next().is_none() {
                        return Self::Linked(name.to_os_string());
                    }
                }
            }
        }
        Self::External
    }
}

/// Returns `true` when `git_dir` equals `common` or resides inside `common`,
/// meaning [`CommonDirHub`] already watches it recursively.
pub(crate) fn git_dir_covered_by_common(git_dir: &Path, common: &Path) -> bool {
    if git_dir == common || git_dir.starts_with(common) {
        return true;
    }
    let git_canon = canonical_or_raw(git_dir);
    let common_canon = canonical_or_raw(common);
    git_canon == common_canon || git_canon.starts_with(&common_canon)
}

fn canonical_or_raw(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

struct Subscriber {
    id: u64,
    #[allow(dead_code, reason = "retained for diagnostics and identity inspection")]
    git_dir: PathBuf,
    identity: CheckoutIdentity,
    forwarder: Weak<Forwarder>,
    /// Clone of the subscriber's shutdown receipt sender. Dropped when the
    /// subscriber detaches from the hub so `RepoFileWatcher::retired` stays
    /// deterministic even for registrations without a per-worktree watcher.
    _lifetime: Sender<()>,
}

struct HubEntry {
    common_dir: PathBuf,
    common_dir_raw: PathBuf,
    subscribers: RwLock<Vec<Subscriber>>,
    watcher: Mutex<Option<RecommendedWatcher>>,
    degradation: Mutex<Option<WatchDegradation>>,
    /// Last observed bytes of `<common_dir>/info/exclude` so spurious metadata
    /// touches without content changes do not trigger ignore-rule reloads across
    /// every subscribed worktree.
    last_exclude_bytes: Mutex<Option<Option<Vec<u8>>>>,
}

impl HubEntry {
    fn degradation(&self) -> Option<WatchDegradation> {
        lock_or_recover(&self.degradation).clone()
    }

    fn note_inotify_limit(&self, fallback_non_recursive: bool, detail: &str) {
        let mut slot = lock_or_recover(&self.degradation);
        if slot.is_none() {
            let message = format!(
                "inotify watch limit reached (ENOSPC) on shared common git dir {}; watch degraded (raise fs.inotify.max_user_watches): {detail}",
                self.common_dir.display()
            );
            log::warn!(target: "watcher", "{message}");
            *slot = Some(WatchDegradation {
                kind: WatchDegradationKind::InotifyWatchLimit,
                fallback_non_recursive,
                message,
            });
        }
    }

    /// Returns `true` if `info/exclude` actually changed (or its contents cannot
    /// be proven identical to the previous observation, e.g. in synthetic tests).
    fn exclude_rules_changed(&self, path: &Path, kind: &EventKind) -> bool {
        if matches!(kind, EventKind::Modify(ModifyKind::Metadata(_))) {
            return false;
        }
        let current = std::fs::read(path).ok();
        let mut cache = lock_or_recover(&self.last_exclude_bytes);
        match (cache.as_ref(), &current) {
            // File does not exist on disk and did not exist before (e.g. a
            // synthetic test event): fail open and broadcast.
            (None, None) | (Some(None), None) => true,
            (Some(prev), _) => {
                let changed = prev != &current;
                *cache = Some(current);
                changed
            }
            (None, Some(_)) => {
                *cache = Some(current);
                true
            }
        }
    }

    fn common_roots(&self) -> Vec<PathBuf> {
        if self.common_dir_raw != self.common_dir {
            vec![self.common_dir.clone(), self.common_dir_raw.clone()]
        } else {
            vec![self.common_dir.clone()]
        }
    }

    /// Classifies and routes one `<common_dir>` event or error to matching live
    /// subscribers. Runs on the native backend's callback thread: never acquires
    /// `Registration::state`, never spawns subprocesses, and releases the
    /// subscriber read lock before calling [`Forwarder::deliver`].
    fn handle_event(&self, res: Result<Event, notify::Error>) {
        match res {
            Err(err) => {
                if is_inotify_watch_limit_error(&err) {
                    self.note_inotify_limit(false, &err.to_string());
                }
                let targets = self.all_live_forwarders();
                for forwarder in targets {
                    deliver_to_subscriber(&forwarder, Err(clone_notify_error(&err)));
                }
            }
            Ok(event) => {
                if event.need_rescan() || event.paths.is_empty() {
                    let targets = self.all_live_forwarders();
                    for forwarder in targets {
                        deliver_to_subscriber(&forwarder, Ok(event.clone()));
                    }
                    return;
                }
                if matches!(event.kind, EventKind::Access(_)) {
                    return;
                }

                let common_roots = self.common_roots();
                let mut broadcast_paths: Vec<PathBuf> = Vec::new();
                let mut main_paths: Vec<PathBuf> = Vec::new();
                let mut worktree_paths: HashMap<OsString, Vec<PathBuf>> = HashMap::new();

                for path in &event.paths {
                    // Deletion or rename of `<common_dir>` itself must wake every
                    // subscribed loop immediately so they detect DeadRepo and reap.
                    if common_roots.iter().any(|root| path == root) {
                        if matches!(
                            event.kind,
                            EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
                        ) {
                            broadcast_paths.push(path.clone());
                        }
                        continue;
                    }

                    if is_turn_checkpoint_ref(path, &common_roots)
                        || is_fsmonitor_daemon_path(path, &common_roots)
                        || is_teardown_aside_path(path, &common_roots)
                        || is_noise_leaf_name(path)
                    {
                        continue;
                    }

                    let Some(rel) = strip_common_prefix(path, &common_roots) else {
                        // Fail open if the backend reported a path outside the
                        // expected prefix spelling.
                        broadcast_paths.push(path.clone());
                        continue;
                    };

                    if is_info_exclude_rel(rel) && !self.exclude_rules_changed(path, &event.kind) {
                        continue;
                    }

                    match classify_common_dir_path(rel) {
                        RouteTarget::Main => main_paths.push(path.clone()),
                        RouteTarget::Worktree(name) => {
                            worktree_paths.entry(name).or_default().push(path.clone());
                        }
                        RouteTarget::Broadcast => broadcast_paths.push(path.clone()),
                    }
                }

                if broadcast_paths.is_empty() && main_paths.is_empty() && worktree_paths.is_empty()
                {
                    return;
                }

                // Snapshot matching `(Arc<Forwarder>, Event)` pairs under the read
                // lock, then release the lock before delivering.
                let deliveries: Vec<(Arc<Forwarder>, Event)> = {
                    let subs = self
                        .subscribers
                        .read()
                        .unwrap_or_else(PoisonError::into_inner);
                    let mut out = Vec::new();
                    for sub in subs.iter() {
                        let Some(forwarder) = sub.forwarder.upgrade() else {
                            continue;
                        };
                        let mut paths = broadcast_paths.clone();
                        match &sub.identity {
                            CheckoutIdentity::Main => {
                                paths.extend(main_paths.iter().cloned());
                            }
                            CheckoutIdentity::Linked(name) => {
                                if let Some(wt_paths) = worktree_paths.get(name) {
                                    paths.extend(wt_paths.iter().cloned());
                                }
                            }
                            CheckoutIdentity::External => {}
                        }
                        if paths.is_empty() {
                            continue;
                        }
                        let mut routed = event.clone();
                        routed.paths = paths;
                        out.push((forwarder, routed));
                    }
                    out
                };

                for (forwarder, routed) in deliveries {
                    deliver_to_subscriber(&forwarder, Ok(routed));
                }
            }
        }
    }

    fn all_live_forwarders(&self) -> Vec<Arc<Forwarder>> {
        let subs = self
            .subscribers
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        subs.iter()
            .filter_map(|sub| sub.forwarder.upgrade())
            .collect()
    }
}

fn deliver_to_subscriber(forwarder: &Forwarder, res: Result<Event, notify::Error>) {
    #[cfg(test)]
    forwarder.filter.count_callback();
    forwarder.deliver(res);
}

#[derive(Debug, PartialEq, Eq)]
enum RouteTarget {
    Main,
    Worktree(OsString),
    Broadcast,
}

fn strip_common_prefix<'a>(path: &'a Path, common_roots: &[PathBuf]) -> Option<&'a Path> {
    common_roots
        .iter()
        .find_map(|root| path.strip_prefix(root).ok())
}

fn is_info_exclude_rel(rel: &Path) -> bool {
    let mut comps = rel.components().map(|c| c.as_os_str().to_str());
    matches!(
        (comps.next(), comps.next(), comps.next()),
        (Some(Some("info")), Some(Some("exclude")), None)
    )
}

/// Routes a non-noise path relative to `<common_dir>`:
/// - `worktrees/<name>/index` and `worktrees/<name>/logs/...` -> `Worktree(name)`
/// - Top-level `HEAD`, `index`, `logs/...` -> `Main`
/// - Everything else (`refs/`, `packed-refs`, `config`, `info/exclude`,
///   `worktrees/<name>/HEAD`, etc.) -> `Broadcast`
fn classify_common_dir_path(rel: &Path) -> RouteTarget {
    let mut comps = rel.components().map(|c| c.as_os_str());
    let first = comps.next();
    let second = comps.next();
    let third = comps.next();
    match (
        first.and_then(|s| s.to_str()),
        second,
        third.and_then(|s| s.to_str()),
    ) {
        (Some("worktrees"), Some(name), Some("index" | "logs")) => {
            RouteTarget::Worktree(name.to_os_string())
        }
        (Some("HEAD" | "index" | "logs"), _, _) => RouteTarget::Main,
        _ => RouteTarget::Broadcast,
    }
}

/// Clones a [`notify::Error`] for fan-out broadcast to multiple subscribers.
fn clone_notify_error(err: &notify::Error) -> notify::Error {
    let kind = match &err.kind {
        ErrorKind::Generic(msg) => ErrorKind::Generic(msg.clone()),
        ErrorKind::Io(io_err) => {
            let cloned_io = io_err
                .raw_os_error()
                .map(std::io::Error::from_raw_os_error)
                .unwrap_or_else(|| std::io::Error::new(io_err.kind(), io_err.to_string()));
            ErrorKind::Io(cloned_io)
        }
        ErrorKind::PathNotFound => ErrorKind::PathNotFound,
        ErrorKind::WatchNotFound => ErrorKind::WatchNotFound,
        ErrorKind::InvalidConfig(cfg) => ErrorKind::InvalidConfig(*cfg),
        ErrorKind::MaxFilesWatch => ErrorKind::MaxFilesWatch,
    };
    let mut out = notify::Error::new(kind);
    for path in &err.paths {
        out = out.add_path(path.clone());
    }
    out
}

/// Process-wide registry mapping each canonical `<common_dir>` path to its
/// single shared [`RecommendedWatcher`] and active checkout subscribers.
pub(crate) struct CommonDirHub {
    entries: Mutex<HashMap<PathBuf, Arc<HubEntry>>>,
    next_id: AtomicU64,
    #[cfg(test)]
    watchers_created: AtomicU64,
}

impl CommonDirHub {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            entries: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            #[cfg(test)]
            watchers_created: AtomicU64::new(0),
        })
    }

    /// Global hub shared across tab watches (`WatcherState`) and background
    /// scan watches (`scan_watch`).
    pub(crate) fn global() -> &'static Arc<Self> {
        static HUB: OnceLock<Arc<CommonDirHub>> = OnceLock::new();
        HUB.get_or_init(Self::new)
    }

    /// Subscribes a checkout (`git_dir`) to the shared watcher for `common_dir`.
    /// Creates the single [`RecommendedWatcher`] for `common_dir` on the first
    /// subscriber and reuses it for all subsequent subscribers in the family.
    pub(crate) fn subscribe(
        self: &Arc<Self>,
        common_dir: &Path,
        git_dir: &Path,
        forwarder: Weak<Forwarder>,
        lifetime: Sender<()>,
    ) -> Result<HubSubscription, String> {
        let canonical = canonical_or_raw(common_dir);
        let identity = CheckoutIdentity::classify(&canonical, git_dir);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let subscriber = Subscriber {
            id,
            git_dir: git_dir.to_path_buf(),
            identity,
            forwarder,
            _lifetime: lifetime,
        };

        let mut entries = lock_or_recover(&self.entries);
        if let Some(entry) = entries.get(&canonical) {
            let mut subs = entry
                .subscribers
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            // Opportunistically drop any dead subscribers whose Forwarder was
            // already released.
            subs.retain(|s| s.forwarder.strong_count() > 0);
            subs.push(subscriber);
            let entry_weak = Arc::downgrade(entry);
            return Ok(HubSubscription {
                hub: Arc::clone(self),
                common_dir: canonical,
                id,
                entry: entry_weak,
                detached: AtomicBool::new(false),
            });
        }

        let initial_exclude = std::fs::read(canonical.join("info").join("exclude")).ok();
        let entry = Arc::new(HubEntry {
            common_dir: canonical.clone(),
            common_dir_raw: common_dir.to_path_buf(),
            subscribers: RwLock::new(vec![subscriber]),
            watcher: Mutex::new(None),
            degradation: Mutex::new(None),
            last_exclude_bytes: Mutex::new(Some(initial_exclude)),
        });

        let (watcher, degradation) = build_hub_watcher_with_fallback(&entry)?;
        *lock_or_recover(&entry.watcher) = Some(watcher);
        if degradation.is_some() {
            *lock_or_recover(&entry.degradation) = degradation;
        }
        #[cfg(test)]
        self.watchers_created.fetch_add(1, Ordering::AcqRel);

        let entry_weak = Arc::downgrade(&entry);
        entries.insert(canonical.clone(), entry);
        Ok(HubSubscription {
            hub: Arc::clone(self),
            common_dir: canonical,
            id,
            entry: entry_weak,
            detached: AtomicBool::new(false),
        })
    }

    fn unsubscribe(&self, common_dir: &Path, id: u64) {
        let watcher_to_drop = {
            let mut entries = lock_or_recover(&self.entries);
            let Some(entry) = entries.get(common_dir) else {
                return;
            };
            let empty = {
                let mut subs = entry
                    .subscribers
                    .write()
                    .unwrap_or_else(PoisonError::into_inner);
                subs.retain(|s| s.id != id && s.forwarder.strong_count() > 0);
                subs.is_empty()
            };
            if empty {
                let removed = entries.remove(common_dir);
                removed.and_then(|entry| lock_or_recover(&entry.watcher).take())
            } else {
                None
            }
        };
        // Drop the native watcher OUTSIDE all hub locks so its backend stop
        // cannot deadlock with an in-flight callback reading `subscribers`.
        drop(watcher_to_drop);
    }

    #[cfg(test)]
    pub(crate) fn active_common_dir_watcher_count(&self, common_dir: &Path) -> usize {
        let canonical = canonical_or_raw(common_dir);
        let entries = lock_or_recover(&self.entries);
        match entries.get(&canonical) {
            Some(entry) if lock_or_recover(&entry.watcher).is_some() => 1,
            _ => 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn subscriber_count(&self, common_dir: &Path) -> usize {
        let canonical = canonical_or_raw(common_dir);
        let entries = lock_or_recover(&self.entries);
        match entries.get(&canonical) {
            Some(entry) => entry
                .subscribers
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .iter()
                .filter(|s| s.forwarder.strong_count() > 0)
                .count(),
            None => 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn total_watchers_created(&self) -> u64 {
        self.watchers_created.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn dispatch_for_test(&self, common_dir: &Path, res: Result<Event, notify::Error>) {
        let canonical = canonical_or_raw(common_dir);
        let entry = {
            let entries = lock_or_recover(&self.entries);
            entries.get(&canonical).cloned()
        };
        if let Some(entry) = entry {
            entry.handle_event(res);
        }
    }
}

/// Handle representing one registration's subscription to [`CommonDirHub`].
/// Detaches automatically on [`Self::detach`] or [`Drop`].
pub(crate) struct HubSubscription {
    hub: Arc<CommonDirHub>,
    common_dir: PathBuf,
    id: u64,
    entry: Weak<HubEntry>,
    detached: AtomicBool,
}

impl HubSubscription {
    /// Detaches this subscriber from the hub. Returns `true` if this call
    /// performed the detach (idempotent).
    pub(crate) fn detach(&self) -> bool {
        if self.detached.swap(true, Ordering::AcqRel) {
            return false;
        }
        self.hub.unsubscribe(&self.common_dir, self.id);
        true
    }

    /// Returns the shared `<common_dir>` watcher's degradation state, if any.
    pub(crate) fn degradation(&self) -> Option<WatchDegradation> {
        self.entry.upgrade().and_then(|entry| entry.degradation())
    }
}

impl Drop for HubSubscription {
    fn drop(&mut self) {
        self.detach();
    }
}

/// Builds the shared `<common_dir>` watcher with Linux `inotify` `ENOSPC`
/// non-recursive fallback, matching [`super::debouncer::Registration`].
fn build_hub_watcher_with_fallback(
    entry: &Arc<HubEntry>,
) -> Result<(RecommendedWatcher, Option<WatchDegradation>), String> {
    let initial = vec![(entry.common_dir.clone(), RecursiveMode::Recursive)];
    match try_build_hub_watcher(entry, &initial) {
        Ok(watcher) => Ok((watcher, None)),
        Err((err, detail)) => {
            if is_inotify_watch_limit_error(&err) {
                let degraded_paths = degrade_paths_non_recursive(&initial);
                let diag = WatchDegradation {
                    kind: WatchDegradationKind::InotifyWatchLimit,
                    fallback_non_recursive: true,
                    message: format!(
                        "inotify watch limit reached (ENOSPC) on shared common git dir {}; degraded to non-recursive watch with poll fallback (raise fs.inotify.max_user_watches): {detail}",
                        entry.common_dir.display()
                    ),
                };
                log::warn!(target: "watcher", "{}", diag.message);
                match try_build_hub_watcher(entry, &degraded_paths) {
                    Ok(watcher) => Ok((watcher, Some(diag))),
                    Err((fallback_err, fallback_detail)) => {
                        if is_inotify_watch_limit_error(&fallback_err) {
                            Err(format!(
                                "inotify watch limit reached (ENOSPC) even after non-recursive fallback on common git dir; raise fs.inotify.max_user_watches: {fallback_detail}"
                            ))
                        } else {
                            Err(fallback_detail)
                        }
                    }
                }
            } else {
                Err(detail)
            }
        }
    }
}

fn try_build_hub_watcher(
    entry: &Arc<HubEntry>,
    paths: &[(PathBuf, RecursiveMode)],
) -> Result<RecommendedWatcher, (notify::Error, String)> {
    let weak_entry = Arc::downgrade(entry);
    let mut watcher = RecommendedWatcher::new(
        move |res| {
            if let Some(entry) = weak_entry.upgrade() {
                entry.handle_event(res);
            }
        },
        Config::default().with_poll_interval(Duration::from_millis(150)),
    )
    .map_err(|e| {
        let msg = format!("Failed to create shared common-dir watcher: {e}");
        (e, msg)
    })?;
    let mut registrar = watcher.paths_mut();
    for (path, mode) in paths {
        registrar.add(path, *mode).map_err(|e| {
            let msg = format!("Failed to watch common git directory: {e}");
            (e, msg)
        })?;
    }
    registrar.commit().map_err(|e| {
        let msg = format!("Failed to install shared common-dir watch: {e}");
        (e, msg)
    })?;
    Ok(watcher)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watcher::debouncer::EVENT_QUEUE_CAPACITY;
    use crate::watcher::filter::EventFilter;
    use notify::event::{AccessKind, DataChange, Flag, RemoveKind};
    use std::sync::mpsc::{channel, sync_channel, Receiver};

    struct TestMember {
        _forwarder: Arc<Forwarder>,
        filter: Arc<EventFilter>,
        rx: Receiver<Result<Event, notify::Error>>,
        retired: Receiver<()>,
        sub: Option<HubSubscription>,
    }

    fn make_member(
        hub: &Arc<CommonDirHub>,
        common_dir: &Path,
        git_dir: &Path,
        worktree_root: &Path,
    ) -> TestMember {
        let (tx, rx) = sync_channel(EVENT_QUEUE_CAPACITY);
        let overflow = Arc::new(AtomicBool::new(false));
        let (life_tx, retired) = channel();
        let mut internal_roots = vec![git_dir.to_path_buf()];
        if common_dir != git_dir {
            internal_roots.push(common_dir.to_path_buf());
        }
        // Use Recursive mode so PollSkip::epoch advances on every delivery across
        // both Linux and macOS test targets.
        let filter = EventFilter::new(
            Some(worktree_root),
            internal_roots,
            RecursiveMode::Recursive,
        );
        let forwarder = Arc::new(Forwarder::new(tx, overflow, Arc::clone(&filter)));
        let sub = hub
            .subscribe(common_dir, git_dir, Arc::downgrade(&forwarder), life_tx)
            .expect("subscribe");
        TestMember {
            _forwarder: forwarder,
            filter,
            rx,
            retired,
            sub: Some(sub),
        }
    }

    fn modify_event(path: PathBuf) -> Result<Event, notify::Error> {
        Ok(Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content))).add_path(path))
    }

    #[test]
    fn w_subscribers_share_one_os_watcher_and_teardown_drops_it() {
        let temp = tempfile::TempDir::new().unwrap();
        let common = temp.path().canonicalize().unwrap().join(".git");
        let wt_a_git = common.join("worktrees").join("wt-a");
        let wt_b_git = common.join("worktrees").join("wt-b");
        let wt_c_git = common.join("worktrees").join("wt-c");
        std::fs::create_dir_all(&wt_a_git).unwrap();
        std::fs::create_dir_all(&wt_b_git).unwrap();
        std::fs::create_dir_all(&wt_c_git).unwrap();

        let hub = CommonDirHub::new();
        let mut members = [
            make_member(&hub, &common, &common, temp.path()),
            make_member(&hub, &common, &wt_a_git, &temp.path().join("wt-a")),
            make_member(&hub, &common, &wt_b_git, &temp.path().join("wt-b")),
            make_member(&hub, &common, &wt_c_git, &temp.path().join("wt-c")),
        ];

        assert_eq!(hub.active_common_dir_watcher_count(&common), 1);
        assert_eq!(hub.total_watchers_created(), 1);
        assert_eq!(hub.subscriber_count(&common), 4);

        // Detach all but the last: watcher stays alive.
        for member in members.iter_mut().take(3) {
            assert!(member.sub.take().unwrap().detach());
            assert!(matches!(
                member.retired.try_recv(),
                Err(std::sync::mpsc::TryRecvError::Disconnected)
            ));
        }
        assert_eq!(hub.active_common_dir_watcher_count(&common), 1);
        assert_eq!(hub.subscriber_count(&common), 1);

        // Detach the final subscriber: shared watcher tears down and receipt fires.
        assert!(members[3].sub.take().unwrap().detach());
        assert!(matches!(
            members[3].retired.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        ));
        assert_eq!(hub.active_common_dir_watcher_count(&common), 0);
        assert_eq!(hub.subscriber_count(&common), 0);
    }

    #[test]
    fn worktree_private_events_route_only_to_owner_and_preserve_sibling_poll_skip() {
        let temp = tempfile::TempDir::new().unwrap();
        let common = temp.path().canonicalize().unwrap().join(".git");
        let wt_a_git = common.join("worktrees").join("wt-a");
        let wt_b_git = common.join("worktrees").join("wt-b");
        std::fs::create_dir_all(&wt_a_git).unwrap();
        std::fs::create_dir_all(&wt_b_git).unwrap();

        let hub = CommonDirHub::new();
        let main = make_member(&hub, &common, &common, temp.path());
        let wt_a = make_member(&hub, &common, &wt_a_git, &temp.path().join("wt-a"));
        let wt_b = make_member(&hub, &common, &wt_b_git, &temp.path().join("wt-b"));

        let main_epoch = main.filter.skip().epoch_now();
        let a_epoch = wt_a.filter.skip().epoch_now();
        let b_epoch = wt_b.filter.skip().epoch_now();

        // Write to wt-a/index and wt-a/logs/HEAD: ONLY wt-a receives events & bumps epoch.
        hub.dispatch_for_test(&common, modify_event(wt_a_git.join("index")));
        hub.dispatch_for_test(&common, modify_event(wt_a_git.join("logs").join("HEAD")));

        assert_eq!(wt_a.rx.try_iter().count(), 2);
        assert_eq!(wt_a.filter.callbacks(), 2);
        assert_eq!(wt_a.filter.skip().epoch_now(), a_epoch + 2);

        assert_eq!(wt_b.rx.try_iter().count(), 0);
        assert_eq!(wt_b.filter.callbacks(), 0);
        assert_eq!(wt_b.filter.skip().epoch_now(), b_epoch);

        assert_eq!(main.rx.try_iter().count(), 0);
        assert_eq!(main.filter.callbacks(), 0);
        assert_eq!(main.filter.skip().epoch_now(), main_epoch);

        // Write to top-level <common>/index, HEAD, logs/HEAD: ONLY main receives them.
        hub.dispatch_for_test(&common, modify_event(common.join("index")));
        hub.dispatch_for_test(&common, modify_event(common.join("HEAD")));
        hub.dispatch_for_test(&common, modify_event(common.join("logs").join("HEAD")));

        assert_eq!(main.rx.try_iter().count(), 3);
        assert_eq!(main.filter.callbacks(), 3);
        assert_eq!(main.filter.skip().epoch_now(), main_epoch + 3);

        assert_eq!(wt_a.rx.try_iter().count(), 0);
        assert_eq!(wt_a.filter.skip().epoch_now(), a_epoch + 2);
        assert_eq!(wt_b.rx.try_iter().count(), 0);
        assert_eq!(wt_b.filter.skip().epoch_now(), b_epoch);
    }

    #[test]
    fn shared_refs_errors_and_rescan_broadcast_while_noise_drops_for_all() {
        let temp = tempfile::TempDir::new().unwrap();
        let common = temp.path().canonicalize().unwrap().join(".git");
        let wt_a_git = common.join("worktrees").join("wt-a");
        let wt_b_git = common.join("worktrees").join("wt-b");
        std::fs::create_dir_all(&wt_a_git).unwrap();
        std::fs::create_dir_all(&wt_b_git).unwrap();

        let hub = CommonDirHub::new();
        let main = make_member(&hub, &common, &common, temp.path());
        let wt_a = make_member(&hub, &common, &wt_a_git, &temp.path().join("wt-a"));
        let wt_b = make_member(&hub, &common, &wt_b_git, &temp.path().join("wt-b"));

        // Noise events: zero deliveries, zero callbacks, zero PollSkip bumps.
        let noise_events = vec![
            Ok(Event::new(EventKind::Access(AccessKind::Any))
                .add_path(common.join("refs/heads/main"))),
            modify_event(common.join("refs/gitpulse/turns/turn-1")),
            modify_event(common.join("logs/refs/gitpulse/turns/turn-1")),
            modify_event(common.join("index.lock")),
            modify_event(wt_a_git.join("index.lock")),
            modify_event(common.join("packed-refs.lock")),
            modify_event(common.join("fsmonitor--daemon/cookies/1")),
            modify_event(wt_a_git.join("fsmonitor--daemon.ipc")),
            modify_event(common.join("gitpulse-teardown/lane/file.rs")),
        ];
        for ev in noise_events {
            hub.dispatch_for_test(&common, ev);
        }
        for m in [&main, &wt_a, &wt_b] {
            assert_eq!(m.rx.try_iter().count(), 0);
            assert_eq!(m.filter.callbacks(), 0);
            assert_eq!(m.filter.skip().epoch_now(), 0);
        }

        // Broadcast events: delivered to every subscriber and bump every epoch.
        let broadcasts = vec![
            modify_event(common.join("refs/heads/main")),
            modify_event(common.join("packed-refs")),
            modify_event(common.join("config")),
            modify_event(common.join("info/exclude")),
            modify_event(wt_a_git.join("HEAD")),
            Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)),
            Err(notify::Error::new(ErrorKind::MaxFilesWatch)),
        ];
        let expected = broadcasts.len();
        for ev in broadcasts {
            hub.dispatch_for_test(&common, ev);
        }
        for m in [&main, &wt_a, &wt_b] {
            assert_eq!(m.rx.try_iter().count(), expected);
            assert_eq!(m.filter.callbacks(), expected as u64);
            assert_eq!(m.filter.skip().epoch_now(), expected as u64);
        }
        // MaxFilesWatch error recorded degradation on the hub and propagated to all subscribers.
        for m in [&main, &wt_a, &wt_b] {
            let deg = m
                .sub
                .as_ref()
                .unwrap()
                .degradation()
                .expect("degradation propagated");
            assert_eq!(deg.kind, WatchDegradationKind::InotifyWatchLimit);
        }
    }

    #[test]
    fn common_dir_removal_broadcasts_to_all_subscribers() {
        let temp = tempfile::TempDir::new().unwrap();
        let common = temp.path().canonicalize().unwrap().join(".git");
        let wt_a_git = common.join("worktrees").join("wt-a");
        std::fs::create_dir_all(&wt_a_git).unwrap();

        let hub = CommonDirHub::new();
        let main = make_member(&hub, &common, &common, temp.path());
        let wt_a = make_member(&hub, &common, &wt_a_git, &temp.path().join("wt-a"));

        hub.dispatch_for_test(
            &common,
            Ok(Event::new(EventKind::Remove(RemoveKind::Folder)).add_path(common.clone())),
        );
        assert_eq!(main.filter.callbacks(), 1);
        assert_eq!(wt_a.filter.callbacks(), 1);
    }

    #[test]
    fn multi_worktree_family_uses_one_common_dir_watcher_isolates_siblings_and_cleans_up() {
        use crate::engine::git_cli::{resolve_git_common_dir, resolve_git_dir};
        use crate::test_support::{git_in, trust_repo};
        use crate::watcher::{start_watch_observed, unwatch, RepoFileWatcher, WatcherState};
        use std::time::Instant;

        let main_dir = tempfile::TempDir::new().unwrap();
        let main_root = main_dir.path().canonicalize().unwrap();
        git_in(&main_root, &["init", "-b", "main"]);
        trust_repo(&main_root);
        std::fs::write(main_root.join("README.md"), "hello\n").unwrap();
        git_in(&main_root, &["add", "README.md"]);
        git_in(&main_root, &["commit", "-m", "init"]);

        let wt_parent = tempfile::TempDir::new().unwrap();
        let wt_parent_canon = wt_parent.path().canonicalize().unwrap();
        let wt_a_root = wt_parent_canon.join("wt-a");
        let wt_b_root = wt_parent_canon.join("wt-b");
        git_in(
            &main_root,
            &[
                "worktree",
                "add",
                "-b",
                "branch-a",
                wt_a_root.to_str().unwrap(),
            ],
        );
        git_in(
            &main_root,
            &[
                "worktree",
                "add",
                "-b",
                "branch-b",
                wt_b_root.to_str().unwrap(),
            ],
        );
        trust_repo(&wt_a_root);
        trust_repo(&wt_b_root);

        let common = resolve_git_common_dir(&main_root).unwrap();
        let main_git = resolve_git_dir(&main_root).unwrap();
        let wt_a_git = resolve_git_dir(&wt_a_root).unwrap();
        let wt_b_git = resolve_git_dir(&wt_b_root).unwrap();

        // 1. Start W=3 live watches through WatcherState (main + wt-a + wt-b).
        let state = WatcherState::default();
        let main_key = start_watch_observed(
            &state,
            main_root.to_string_lossy().into_owned(),
            |_| {},
            |_| {},
        )
        .unwrap();
        let wt_a_key = start_watch_observed(
            &state,
            wt_a_root.to_string_lossy().into_owned(),
            |_| {},
            |_| {},
        )
        .unwrap();
        let wt_b_key = start_watch_observed(
            &state,
            wt_b_root.to_string_lossy().into_owned(),
            |_| {},
            |_| {},
        )
        .unwrap();

        let hub = CommonDirHub::global();
        assert_eq!(
            hub.active_common_dir_watcher_count(&common),
            1,
            "W=3 watches must share 1 OS watcher on <common_dir>"
        );
        assert_eq!(hub.subscriber_count(&common), 3);

        // Unwatch all 3: every retired receipt completes without deadlock and
        // the shared <common_dir> watcher tears down.
        unwatch(&state, main_key).expect("unwatch main");
        assert_eq!(hub.active_common_dir_watcher_count(&common), 1);
        unwatch(&state, wt_a_key).expect("unwatch wt-a");
        assert_eq!(hub.active_common_dir_watcher_count(&common), 1);
        unwatch(&state, wt_b_key).expect("unwatch wt-b");
        assert_eq!(
            hub.active_common_dir_watcher_count(&common),
            0,
            "shared <common_dir> watcher must stop when last subscriber detaches"
        );
        assert_eq!(hub.subscriber_count(&common), 0);

        // 2. Real OS-level write routing & PollSkip isolation.
        // Use ROOT_WATCH_MODE for main (NonRecursive on Linux, Narrow/Recursive
        // on macOS) so Linux inotify does not recursively watch `main/.git`
        // through the worktree root; linked worktrees sit outside `main/.git`
        // so RecursiveMode::Recursive exercises PollSkip on both Linux & macOS.
        let mut w_main = RepoFileWatcher::watch_repo_with(
            &main_git,
            Some(&main_root),
            Some(&common),
            crate::watcher::filter::ROOT_WATCH_MODE,
        )
        .unwrap();
        let mut w_a = RepoFileWatcher::watch_repo_with(
            &wt_a_git,
            Some(&wt_a_root),
            Some(&common),
            RecursiveMode::Recursive,
        )
        .unwrap();
        let mut w_b = RepoFileWatcher::watch_repo_with(
            &wt_b_git,
            Some(&wt_b_root),
            Some(&common),
            RecursiveMode::Recursive,
        )
        .unwrap();

        // None of the per-worktree registrations should register <common_dir> or
        // a hub-covered git_dir directly.
        for (name, w) in [("main", &w_main), ("wt-a", &w_a), ("wt-b", &w_b)] {
            let paths = w.registration().registered_paths();
            assert!(
                !paths.contains(&common),
                "{name} must not register <common_dir> directly: {paths:?}"
            );
        }
        assert_eq!(hub.active_common_dir_watcher_count(&common), 1);
        assert_eq!(hub.subscriber_count(&common), 3);

        // Drain any startup noise and snapshot epochs/callbacks.
        std::thread::sleep(Duration::from_millis(200));
        while w_main.receiver.try_recv().is_ok() {}
        while w_a.receiver.try_recv().is_ok() {}
        while w_b.receiver.try_recv().is_ok() {}
        let main_epoch_before = w_main.filter().skip().epoch_now();
        let b_epoch_before = w_b.filter().skip().epoch_now();
        let main_cb_before = w_main.filter().callbacks();
        let b_cb_before = w_b.filter().callbacks();

        // Write to <common_dir>/worktrees/wt-a/index and verify ONLY wt-a sees it.
        let wt_a_index = wt_a_git.join("index");
        let original_index = std::fs::read(&wt_a_index).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut a_received = false;
        while !a_received && Instant::now() < deadline {
            std::fs::write(&wt_a_index, &original_index).unwrap();
            if let Ok(Ok(ev)) = w_a.receiver.recv_timeout(Duration::from_millis(250)) {
                if ev.paths.iter().any(|p| p.ends_with("index")) {
                    a_received = true;
                }
            }
        }
        assert!(a_received, "wt-a must receive its own index write");
        assert!(
            w_a.filter().skip().epoch_now() > 0,
            "wt-a PollSkip epoch must advance"
        );
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(
            w_b.filter().callbacks(),
            b_cb_before,
            "untouched sibling wt-b must receive zero callbacks"
        );
        assert_eq!(
            w_b.filter().skip().epoch_now(),
            b_epoch_before,
            "untouched sibling wt-b PollSkip epoch must remain unchanged"
        );
        assert_eq!(
            w_main.filter().callbacks(),
            main_cb_before,
            "untouched main worktree must receive zero callbacks"
        );
        assert_eq!(
            w_main.filter().skip().epoch_now(),
            main_epoch_before,
            "untouched main worktree PollSkip epoch must remain unchanged"
        );

        w_main.shutdown().unwrap();
        w_a.shutdown().unwrap();
        w_b.shutdown().unwrap();
        assert_eq!(hub.active_common_dir_watcher_count(&common), 0);
    }

    #[test]
    fn info_exclude_broadcasts_only_when_content_actually_changes() {
        let temp = tempfile::TempDir::new().unwrap();
        let common = temp.path().canonicalize().unwrap().join(".git");
        let exclude = common.join("info").join("exclude");
        std::fs::create_dir_all(exclude.parent().unwrap()).unwrap();
        std::fs::write(&exclude, "*.tmp\n").unwrap();

        let hub = CommonDirHub::new();
        let main = make_member(&hub, &common, &common, temp.path());

        // Same content on disk as at subscribe time: suppressed.
        hub.dispatch_for_test(&common, modify_event(exclude.clone()));
        assert_eq!(main.rx.try_iter().count(), 0);

        // Actual content change: broadcast (may arrive via the live OS watcher
        // or the synthetic dispatch, never dropped).
        std::fs::write(&exclude, "*.tmp\ndist/\n").unwrap();
        hub.dispatch_for_test(&common, modify_event(exclude.clone()));
        assert!(
            main.rx.recv_timeout(Duration::from_secs(2)).is_ok(),
            "changed info/exclude must be broadcast"
        );
        // Drain any duplicate OS event from the same write, then verify that a
        // subsequent event with unchanged content is suppressed.
        std::thread::sleep(Duration::from_millis(100));
        while main.rx.try_recv().is_ok() {}
        hub.dispatch_for_test(&common, modify_event(exclude));
        assert_eq!(main.rx.try_iter().count(), 0);
    }
}
