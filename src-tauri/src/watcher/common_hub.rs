//! Reference-counted shared watcher for Git common directories (`common_dir`).
//!
//! Linked worktrees of the same repository share one `common_dir` (the main
//! repository's `.git` directory). Watching `common_dir` recursively once per
//! worktree multiplied `fseventsd` CPU on macOS, multiplied `inotify`
//! descriptors across `.git/objects/` fanout directories on Linux, and bumped
//! every sibling worktree's [`super::skip::PollSkip`] epoch on every commit,
//! stage, or turn-checkpoint write anywhere in the family.
//!
//! `CommonDirHub` holds at most one recursive `RecommendedWatcher` per
//! canonical `common_dir` across both tab watches (`WatcherState`) and scan
//! watches (`scan_watch::ScanWatches`). It starts the native stream when the
//! first subscriber joins a family, stops it when the last subscriber leaves,
//! and routes events with path-scoped `PollSkip` rules:
//!
//! - **Fail closed on uncertainty**: backend errors, `Flag::Rescan`, path-less
//!   events, queue overflows, and subscriber registration boundaries bump
//!   `PollSkip` epochs on every subscriber in the family.
//! - **Path-scoped `PollSkip` bumps**: only `config`, `info/`, `packed-refs`,
//!   and `refs/` paths matching a subscriber's active `HEAD` ref (or any
//!   non-turn `refs/` write when `HEAD` is unknown) bump that subscriber's
//!   `PollSkip` epoch.
//! - **Quiet sibling isolation**: `worktrees/<other>/*`, main checkout `index`
//!   / `HEAD` / `logs/`, `objects/`, and `refs/gitpulse/turns/` writes do NOT
//!   bump sibling `PollSkip` epochs. Relevant `Refs`, `GitState`, and `Objects`
//!   events are still forwarded to `Tab` subscribers so branch and worktree
//!   lists refresh, while `Scan` subscribers omit UI fanout.
//!
//! Lock discipline: no mutex or rwlock is ever held across
//! `RecommendedWatcher` creation, `commit()`, or `drop()`.

use super::debouncer::{
    degrade_paths_non_recursive, is_inotify_watch_limit_error, Forwarder, WatchDegradation,
    WatchDegradationKind,
};
use super::filter::EventFilter;
use crate::supervisor::lock_or_recover;
use notify::{Config, ErrorKind, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};
use std::time::Duration;

/// How a subscriber consumes events from [`CommonDirHub`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SubscriptionMode {
    /// Interactive tab watcher: receives forwarded `Refs`, `GitState`,
    /// `Objects`, `Config`, `Ignore`, and `Unknown` events for UI refresh.
    #[default]
    Tab,
    /// Background scan watcher (`scan_watch`): receives `PollSkip` epoch bumps
    /// for shared-state changes, but omits UI event fanout.
    Scan,
}

struct Subscriber {
    git_dir: PathBuf,
    git_dir_canonical: Option<PathBuf>,
    forwarder: Arc<Forwarder>,
    filter: Arc<EventFilter>,
    mode: SubscriptionMode,
}

impl Subscriber {
    fn is_under_own_git_dir(&self, path: &Path) -> bool {
        path.starts_with(&self.git_dir)
            || self
                .git_dir_canonical
                .as_deref()
                .is_some_and(|canon| path.starts_with(canon))
    }
}

/// What a subscriber's `<git_dir>/HEAD` currently points to.
#[derive(Debug, PartialEq, Eq)]
enum HeadTarget {
    /// Symbolic ref, e.g. `refs/heads/main`.
    SymRef(String),
    /// Detached commit SHA (no branch ref under `refs/` is active).
    Detached,
    /// `HEAD` could not be read or parsed; fail closed on `refs/` writes.
    Unknown,
}

/// Reads `<git_dir>/HEAD` to determine the subscriber's active ref.
fn read_head_target(git_dir: &Path) -> HeadTarget {
    let Ok(raw) = std::fs::read_to_string(git_dir.join("HEAD")) else {
        return HeadTarget::Unknown;
    };
    parse_head_contents(&raw)
}

fn parse_head_contents(raw: &str) -> HeadTarget {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return HeadTarget::Unknown;
    }
    if let Some(target) = trimmed.strip_prefix("ref:") {
        let target = target.trim();
        if target.is_empty() {
            return HeadTarget::Unknown;
        }
        return HeadTarget::SymRef(target.replace('\\', "/"));
    }
    // Detached HEAD is a 40-char (SHA-1) or 64-char (SHA-256) hex object ID.
    if (trimmed.len() == 40 || trimmed.len() == 64)
        && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return HeadTarget::Detached;
    }
    HeadTarget::Unknown
}

/// Whether a path relative to `common_dir` is under `refs/gitpulse/turns/`
/// (or its reflog `logs/refs/gitpulse/turns/`).
fn is_turn_checkpoint_relative(relative: &Path) -> bool {
    const TURNS: [&str; 3] = ["refs", "gitpulse", "turns"];
    let mut components = relative.components().map(|c| c.as_os_str());
    let first = components.next();
    let head = if first.is_some_and(|c| c == "logs") {
        components.next()
    } else {
        first
    };
    let mut under = head.into_iter().chain(components);
    TURNS
        .iter()
        .all(|want| under.next().is_some_and(|c| c == *want))
}

/// Normalizes a `common_dir`-relative path to `/`-separated components.
fn relative_slash_string(relative: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(os) => parts.push(os.to_string_lossy()),
            Component::CurDir => {}
            _ => return None,
        }
    }
    Some(parts.join("/"))
}

/// Decides whether a `common_dir`-relative path must bump a subscriber's
/// `PollSkip` epoch.
///
/// Only `config`, `info/`, `packed-refs`, and `refs/` paths matching the
/// subscriber's active `HEAD` ref (or any non-turn `refs/` write when `HEAD`
/// is unknown) bump `PollSkip`. Sibling `worktrees/<other>/*`, main checkout
/// `index`/`HEAD`/`logs/`, `objects/`, and `refs/gitpulse/turns/` do not.
fn relative_path_bumps_poll_skip(relative: &Path, git_dir: &Path) -> bool {
    let mut components = relative.components().filter_map(|c| match c {
        Component::Normal(os) => os.to_str(),
        _ => None,
    });
    let Some(first) = components.next() else {
        // Bare `common_dir` itself carries no leaf change; file writes inside
        // `common_dir` deliver their own paths.
        return false;
    };
    match first {
        "config" | "info" | "packed-refs" => true,
        "refs" => {
            if is_turn_checkpoint_relative(relative) {
                return false;
            }
            match read_head_target(git_dir) {
                HeadTarget::Unknown => true,
                HeadTarget::Detached => false,
                HeadTarget::SymRef(head_ref) => {
                    let Some(rel_str) = relative_slash_string(relative) else {
                        return true;
                    };
                    rel_str == head_ref
                }
            }
        }
        // Explicitly skipped for sibling PollSkip isolation:
        // `worktrees/<other>/*`, main checkout `index`/`HEAD`/`logs/`, `objects/`,
        // and any other transient/noise paths.
        _ => false,
    }
}

/// Clones a `notify::Error` for fan-out across subscribers, preserving
/// `MaxFilesWatch` classification so degradation detection stays intact.
fn clone_notify_error(err: &notify::Error) -> notify::Error {
    let mut cloned = if is_inotify_watch_limit_error(err) {
        notify::Error::new(ErrorKind::MaxFilesWatch)
    } else {
        notify::Error::generic(&err.to_string())
    };
    cloned.paths = err.paths.clone();
    cloned
}

struct BuiltCommonWatcher {
    watcher: RecommendedWatcher,
    degradation: Option<WatchDegradation>,
}

struct Family {
    key: PathBuf,
    common_dir: PathBuf,
    common_dir_canonical: Option<PathBuf>,
    subscribers: RwLock<HashMap<u64, Arc<Subscriber>>>,
    watcher: Mutex<Option<RecommendedWatcher>>,
    degradation: Mutex<Option<WatchDegradation>>,
}

impl Family {
    fn new(key: PathBuf, common_dir: PathBuf, common_dir_canonical: Option<PathBuf>) -> Self {
        Self {
            key,
            common_dir,
            common_dir_canonical,
            subscribers: RwLock::new(HashMap::new()),
            watcher: Mutex::new(None),
            degradation: Mutex::new(None),
        }
    }

    fn snapshot_subscribers(&self) -> Vec<Arc<Subscriber>> {
        self.subscribers
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .cloned()
            .collect()
    }

    fn bump_all_poll_skip(&self) {
        for sub in self.snapshot_subscribers() {
            sub.filter.skip().event();
        }
    }

    fn degradation(&self) -> Option<WatchDegradation> {
        lock_or_recover(&self.degradation).clone()
    }

    fn record_degradation(&self, diag: WatchDegradation) {
        let mut slot = lock_or_recover(&self.degradation);
        if slot.is_none() {
            *slot = Some(diag);
        }
    }

    fn note_inotify_limit(&self, fallback_non_recursive: bool, detail: &str) {
        let mut slot = lock_or_recover(&self.degradation);
        if slot.is_none() {
            let message = format!(
                "inotify watch limit reached (ENOSPC) on shared common_dir; watch degraded (raise fs.inotify.max_user_watches): {detail}"
            );
            log::warn!(target: "watcher", "{}: {message}", self.common_dir.display());
            *slot = Some(WatchDegradation {
                kind: WatchDegradationKind::InotifyWatchLimit,
                fallback_non_recursive,
                message,
            });
        }
    }

    fn relative_path<'a>(&self, path: &'a Path) -> Option<&'a Path> {
        path.strip_prefix(&self.common_dir).ok().or_else(|| {
            self.common_dir_canonical
                .as_deref()
                .and_then(|canon| path.strip_prefix(canon).ok())
        })
    }

    /// Routes one native event from the shared `common_dir` stream to every
    /// subscriber in this family.
    fn dispatch_event(&self, res: Result<Event, notify::Error>) {
        let subscribers = self.snapshot_subscribers();
        if subscribers.is_empty() {
            return;
        }
        match res {
            Err(err) => {
                if is_inotify_watch_limit_error(&err) {
                    self.note_inotify_limit(false, &err.to_string());
                }
                for sub in &subscribers {
                    sub.filter.skip().event();
                    if sub.mode == SubscriptionMode::Tab {
                        sub.forwarder
                            .deliver_from_common(Err(clone_notify_error(&err)));
                    }
                }
            }
            Ok(event) => {
                // Fail closed on rescan flags or path-less events.
                if event.need_rescan() || event.paths.is_empty() {
                    for sub in &subscribers {
                        sub.filter.skip().event();
                        if sub.mode == SubscriptionMode::Tab {
                            sub.forwarder.deliver_from_common(Ok(event.clone()));
                        }
                    }
                    return;
                }
                // Reads move nothing.
                if matches!(event.kind, EventKind::Access(_)) {
                    return;
                }
                for sub in &subscribers {
                    let mut should_bump = false;
                    let mut has_non_own_path = false;
                    for path in &event.paths {
                        if sub.is_under_own_git_dir(path) {
                            // The subscriber's own private `git_dir` watcher
                            // already covers this path and bumps `PollSkip`.
                            continue;
                        }
                        has_non_own_path = true;
                        match self.relative_path(path) {
                            Some(relative) => {
                                if relative_path_bumps_poll_skip(relative, &sub.git_dir) {
                                    should_bump = true;
                                }
                            }
                            // Unexpected path outside `common_dir`: fail closed.
                            None => {
                                should_bump = true;
                            }
                        }
                    }
                    if should_bump {
                        sub.filter.skip().event();
                    }
                    if sub.mode == SubscriptionMode::Tab && has_non_own_path {
                        sub.forwarder.deliver_from_common(Ok(event.clone()));
                    }
                }
            }
        }
    }
}

/// Builds one native `RecommendedWatcher` for `common_dir` outside all locks,
/// falling back to `NonRecursive` on Linux `inotify` `ENOSPC` / `MaxFilesWatch`.
fn build_common_watcher(
    family_weak: Weak<Family>,
    common_dir: &Path,
) -> Result<BuiltCommonWatcher, String> {
    let paths = vec![(common_dir.to_path_buf(), RecursiveMode::Recursive)];
    match try_build_common_exact(&family_weak, &paths) {
        Ok(watcher) => Ok(BuiltCommonWatcher {
            watcher,
            degradation: None,
        }),
        Err((err, detail)) => {
            if is_inotify_watch_limit_error(&err) {
                let degraded_paths = degrade_paths_non_recursive(&paths);
                let diag = WatchDegradation {
                    kind: WatchDegradationKind::InotifyWatchLimit,
                    fallback_non_recursive: true,
                    message: format!(
                        "inotify watch limit reached (ENOSPC) on shared common_dir; degraded to non-recursive watch with poll fallback (raise fs.inotify.max_user_watches): {detail}"
                    ),
                };
                log::warn!(target: "watcher", "{}: {}", common_dir.display(), diag.message);
                match try_build_common_exact(&family_weak, &degraded_paths) {
                    Ok(watcher) => Ok(BuiltCommonWatcher {
                        watcher,
                        degradation: Some(diag),
                    }),
                    Err((fallback_err, fallback_detail)) => {
                        if is_inotify_watch_limit_error(&fallback_err) {
                            Err(format!(
                                "inotify watch limit reached (ENOSPC) on shared common_dir even after non-recursive fallback; raise fs.inotify.max_user_watches: {fallback_detail}"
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

fn try_build_common_exact(
    family_weak: &Weak<Family>,
    paths: &[(PathBuf, RecursiveMode)],
) -> Result<RecommendedWatcher, (notify::Error, String)> {
    let weak = family_weak.clone();
    let mut watcher = RecommendedWatcher::new(
        move |res| {
            if let Some(family) = weak.upgrade() {
                family.dispatch_event(res);
            }
        },
        Config::default().with_poll_interval(Duration::from_millis(150)),
    )
    .map_err(|e| {
        let msg = format!("Failed to create shared common_dir watcher: {e}");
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
        let msg = format!("Failed to install shared common_dir watch: {e}");
        (e, msg)
    })?;
    Ok(watcher)
}

/// Process- or state-shared hub managing one recursive `common_dir` watch per
/// repository family across both tab and scan watches.
pub(crate) struct CommonDirHub {
    families: Mutex<HashMap<PathBuf, Arc<Family>>>,
    next_id: AtomicU64,
}

impl Default for CommonDirHub {
    fn default() -> Self {
        Self::new()
    }
}

impl CommonDirHub {
    pub(crate) fn new() -> Self {
        Self {
            families: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
        }
    }

    fn canonical_key(common_dir: &Path) -> (PathBuf, Option<PathBuf>) {
        match common_dir.canonicalize() {
            Ok(canon) => (canon.clone(), Some(canon)),
            Err(_) => (common_dir.to_path_buf(), None),
        }
    }

    /// Subscribes one linked worktree to the shared `common_dir` stream for its
    /// repository family. Starts a recursive `RecommendedWatcher` when the
    /// first subscriber joins; reuses the existing stream for subsequent ones.
    ///
    /// No locks are held across `RecommendedWatcher` creation or `commit()`.
    pub(crate) fn subscribe(
        self: &Arc<Self>,
        common_dir: &Path,
        git_dir: &Path,
        forwarder: Arc<Forwarder>,
        filter: Arc<EventFilter>,
        mode: SubscriptionMode,
    ) -> Result<CommonDirSubscription, String> {
        let (key, canonical) = Self::canonical_key(common_dir);
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let subscriber = Arc::new(Subscriber {
            git_dir: git_dir.to_path_buf(),
            git_dir_canonical: git_dir.canonicalize().ok(),
            forwarder,
            filter,
            mode,
        });

        let (family, needs_watcher) = {
            let mut families = lock_or_recover(&self.families);
            let family = families
                .entry(key.clone())
                .or_insert_with(|| {
                    Arc::new(Family::new(
                        key.clone(),
                        common_dir.to_path_buf(),
                        canonical.clone(),
                    ))
                })
                .clone();
            family
                .subscribers
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(id, subscriber);
            let needs_watcher = lock_or_recover(&family.watcher).is_none();
            (family, needs_watcher)
        };

        // Fail closed across subscriber registration boundaries.
        family.bump_all_poll_skip();

        if needs_watcher {
            // Build the native watcher outside all locks.
            let built = match build_common_watcher(Arc::downgrade(&family), &family.key) {
                Ok(built) => built,
                Err(err) => {
                    self.remove_subscriber(&family, id);
                    return Err(err);
                }
            };
            let BuiltCommonWatcher {
                watcher,
                degradation,
            } = built;
            let extra_watcher = {
                let mut families = lock_or_recover(&self.families);
                let still_has_subs = !family
                    .subscribers
                    .read()
                    .unwrap_or_else(PoisonError::into_inner)
                    .is_empty();
                let mut slot = lock_or_recover(&family.watcher);
                if !still_has_subs {
                    if families
                        .get(&family.key)
                        .is_some_and(|existing| Arc::ptr_eq(existing, &family))
                    {
                        families.remove(&family.key);
                    }
                    Some(watcher)
                } else if slot.is_some() {
                    // Another concurrent subscriber beat us to installing it.
                    Some(watcher)
                } else {
                    *slot = Some(watcher);
                    if let Some(diag) = degradation {
                        family.record_degradation(diag);
                    }
                    None
                }
            };
            // Drop any redundant watcher outside all locks.
            drop(extra_watcher);
            // Bump again after stream installation so any write during startup
            // is never covered by a pre-install status read.
            family.bump_all_poll_skip();
        }

        Ok(CommonDirSubscription {
            hub: Arc::clone(self),
            family,
            id,
            active: true,
        })
    }

    fn remove_subscriber(&self, family: &Arc<Family>, id: u64) {
        let watcher_to_drop = {
            let mut families = lock_or_recover(&self.families);
            let mut subs = family
                .subscribers
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            subs.remove(&id);
            if subs.is_empty() {
                if families
                    .get(&family.key)
                    .is_some_and(|existing| Arc::ptr_eq(existing, family))
                {
                    families.remove(&family.key);
                }
                lock_or_recover(&family.watcher).take()
            } else {
                None
            }
        };
        // Drop the native watcher outside all locks.
        drop(watcher_to_drop);
    }

    // ---- observation and test helpers ------------------------------------

    #[cfg(test)]
    pub(crate) fn family_count(&self) -> usize {
        lock_or_recover(&self.families).len()
    }

    #[cfg(test)]
    pub(crate) fn active_watcher_count(&self) -> usize {
        let families = lock_or_recover(&self.families);
        families
            .values()
            .filter(|family| lock_or_recover(&family.watcher).is_some())
            .count()
    }

    #[cfg(test)]
    pub(crate) fn subscriber_count(&self, common_dir: &Path) -> usize {
        let (key, _) = Self::canonical_key(common_dir);
        let families = lock_or_recover(&self.families);
        families.get(&key).map_or(0, |family| {
            family
                .subscribers
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .len()
        })
    }

    #[cfg(test)]
    pub(crate) fn dispatch_for_test(&self, common_dir: &Path, res: Result<Event, notify::Error>) {
        let (key, _) = Self::canonical_key(common_dir);
        let family = lock_or_recover(&self.families).get(&key).cloned();
        if let Some(family) = family {
            family.dispatch_event(res);
        }
    }

    #[cfg(test)]
    pub(crate) fn record_degradation_for_test(&self, common_dir: &Path, diag: WatchDegradation) {
        let (key, _) = Self::canonical_key(common_dir);
        let family = lock_or_recover(&self.families).get(&key).cloned();
        if let Some(family) = family {
            family.record_degradation(diag);
        }
    }
}

/// RAII handle representing one worktree's subscription to [`CommonDirHub`].
/// Dropping it unsubscribes and stops the family's native watcher once the
/// last subscriber leaves.
pub(crate) struct CommonDirSubscription {
    hub: Arc<CommonDirHub>,
    family: Arc<Family>,
    id: u64,
    active: bool,
}

impl CommonDirSubscription {
    /// Current degradation state of the shared `common_dir` family watcher, if
    /// any (e.g. Linux `inotify` `ENOSPC`).
    pub(crate) fn degradation(&self) -> Option<WatchDegradation> {
        self.family.degradation()
    }

    /// Explicitly releases the subscription now (also called on `Drop`).
    pub(crate) fn unsubscribe(&mut self) {
        if self.active {
            self.active = false;
            self.hub.remove_subscriber(&self.family, self.id);
        }
    }
}

impl Drop for CommonDirSubscription {
    fn drop(&mut self) {
        self.unsubscribe();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{AccessKind, CreateKind, DataChange, Flag, ModifyKind};
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc::sync_channel;

    fn make_subscriber_fixture(
        root: &Path,
        git_dir: &Path,
        common_dir: &Path,
        mode: SubscriptionMode,
    ) -> (
        Arc<Forwarder>,
        Arc<EventFilter>,
        std::sync::mpsc::Receiver<Result<Event, notify::Error>>,
    ) {
        let (tx, rx) = sync_channel(64);
        let overflow = Arc::new(AtomicBool::new(false));
        let filter = EventFilter::new(
            Some(root),
            vec![git_dir.to_path_buf(), common_dir.to_path_buf()],
            RecursiveMode::Recursive,
        );
        let forwarder = Arc::new(Forwarder::new(tx, overflow, Arc::clone(&filter)));
        let _ = mode;
        (forwarder, filter, rx)
    }

    fn modify_event(path: PathBuf) -> Result<Event, notify::Error> {
        Ok(Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content))).add_path(path))
    }

    #[test]
    fn parses_symbolic_detached_and_unknown_head_files() {
        assert_eq!(
            parse_head_contents("ref: refs/heads/main\n"),
            HeadTarget::SymRef("refs/heads/main".into())
        );
        assert_eq!(
            parse_head_contents("ref: refs/heads/feat/topic\r\n"),
            HeadTarget::SymRef("refs/heads/feat/topic".into())
        );
        assert_eq!(
            parse_head_contents("0123456789abcdef0123456789abcdef01234567\n"),
            HeadTarget::Detached
        );
        assert_eq!(parse_head_contents(""), HeadTarget::Unknown);
        assert_eq!(parse_head_contents("ref: "), HeadTarget::Unknown);
        assert_eq!(parse_head_contents("not-a-sha"), HeadTarget::Unknown);
    }

    #[test]
    fn sibling_writes_do_not_bump_quiet_worktree_epoch_while_shared_state_and_own_ref_do() {
        let temp = tempfile::TempDir::new().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let common_dir = base.join("repo/.git");
        let git_a = common_dir.join("worktrees/wt-a");
        let git_b = common_dir.join("worktrees/wt-b");
        let root_a = base.join("wt-a");
        let root_b = base.join("wt-b");
        std::fs::create_dir_all(&git_a).unwrap();
        std::fs::create_dir_all(&git_b).unwrap();
        std::fs::create_dir_all(&root_a).unwrap();
        std::fs::create_dir_all(&root_b).unwrap();
        std::fs::write(git_a.join("HEAD"), "ref: refs/heads/branch-a\n").unwrap();
        std::fs::write(git_b.join("HEAD"), "ref: refs/heads/branch-b\n").unwrap();

        let hub = Arc::new(CommonDirHub::new());
        let (fwd_a, filter_a, rx_a) =
            make_subscriber_fixture(&root_a, &git_a, &common_dir, SubscriptionMode::Tab);
        let (fwd_b, filter_b, rx_b) =
            make_subscriber_fixture(&root_b, &git_b, &common_dir, SubscriptionMode::Tab);
        let (fwd_scan, filter_scan, rx_scan) =
            make_subscriber_fixture(&root_b, &git_b, &common_dir, SubscriptionMode::Scan);

        let sub_a = hub
            .subscribe(
                &common_dir,
                &git_a,
                fwd_a,
                Arc::clone(&filter_a),
                SubscriptionMode::Tab,
            )
            .unwrap();
        let epoch_a_after_first = filter_a.skip().epoch_now();
        assert!(
            epoch_a_after_first >= 1,
            "registration boundary bumps epoch"
        );

        let sub_b = hub
            .subscribe(
                &common_dir,
                &git_b,
                fwd_b,
                Arc::clone(&filter_b),
                SubscriptionMode::Tab,
            )
            .unwrap();
        assert!(
            filter_a.skip().epoch_now() > epoch_a_after_first,
            "second subscriber joining bumps family epochs (registration boundary)"
        );
        let sub_scan = hub
            .subscribe(
                &common_dir,
                &git_b,
                fwd_scan,
                Arc::clone(&filter_scan),
                SubscriptionMode::Scan,
            )
            .unwrap();

        assert_eq!(hub.family_count(), 1);
        assert_eq!(hub.active_watcher_count(), 1);
        assert_eq!(hub.subscriber_count(&common_dir), 3);

        // Drain any startup events.
        while rx_a.try_recv().is_ok() {}
        while rx_b.try_recv().is_ok() {}
        while rx_scan.try_recv().is_ok() {}

        let b_before = filter_b.skip().epoch_now();
        let scan_before = filter_scan.skip().epoch_now();

        // 1. Sibling staging, committing, main checkout state, objects, and turn checkpoints
        // must NOT bump quiet sibling B's PollSkip epoch.
        let non_bumping_paths = [
            common_dir.join("worktrees/wt-a/index"),
            common_dir.join("worktrees/wt-a/HEAD"),
            common_dir.join("worktrees/wt-a/logs/HEAD"),
            common_dir.join("index"),
            common_dir.join("HEAD"),
            common_dir.join("logs/HEAD"),
            common_dir.join("objects/ab/cdef0123456789"),
            common_dir.join("refs/heads/branch-a"),
            common_dir.join("refs/gitpulse/turns/session-1"),
            common_dir.join("logs/refs/gitpulse/turns/session-1"),
        ];
        for path in &non_bumping_paths {
            hub.dispatch_for_test(&common_dir, modify_event(path.clone()));
        }
        assert_eq!(
            filter_b.skip().epoch_now(),
            b_before,
            "sibling worktree A activity must not bump quiet worktree B PollSkip epoch"
        );
        assert_eq!(
            filter_scan.skip().epoch_now(),
            scan_before,
            "sibling worktree A activity must not bump quiet scan watch PollSkip epoch"
        );
        // Tab subscriber B still receives Refs (`branch-a`) and GitState
        // (`wt-a/HEAD`). The object store does not reach it: the forwarder's
        // own filter drops `objects/**` as git-internal noise, since any
        // change a reader can see also writes a ref or the index.
        let forwarded_b: Vec<PathBuf> = rx_b
            .try_iter()
            .filter_map(|r| r.ok())
            .flat_map(|e| e.paths)
            .collect();
        assert!(
            forwarded_b.contains(&common_dir.join("refs/heads/branch-a")),
            "tab watcher must still receive sibling branch ref updates: {forwarded_b:?}"
        );
        assert!(
            forwarded_b.contains(&common_dir.join("worktrees/wt-a/HEAD")),
            "tab watcher must still receive sibling worktree HEAD updates: {forwarded_b:?}"
        );
        assert!(
            !forwarded_b.contains(&common_dir.join("objects/ab/cdef0123456789")),
            "object store writes are filtered before the tab watcher: {forwarded_b:?}"
        );
        assert!(
            !forwarded_b.contains(&common_dir.join("refs/gitpulse/turns/session-1")),
            "turn checkpoint refs stay filtered out: {forwarded_b:?}"
        );
        assert!(
            rx_scan.try_recv().is_err(),
            "scan subscriber must omit UI fanout"
        );

        // 2. Shared-state writes and B's own checked-out ref MUST bump B's epoch.
        let bumping_paths = [
            ("config", common_dir.join("config")),
            ("info/exclude", common_dir.join("info/exclude")),
            ("packed-refs", common_dir.join("packed-refs")),
            ("own HEAD ref", common_dir.join("refs/heads/branch-b")),
        ];
        for (label, path) in bumping_paths {
            let before_b = filter_b.skip().epoch_now();
            let before_scan = filter_scan.skip().epoch_now();
            hub.dispatch_for_test(&common_dir, modify_event(path));
            assert_eq!(
                filter_b.skip().epoch_now(),
                before_b + 1,
                "{label} must bump tab subscriber B epoch"
            );
            assert_eq!(
                filter_scan.skip().epoch_now(),
                before_scan + 1,
                "{label} must bump scan subscriber B epoch"
            );
        }
        assert!(
            rx_scan.try_recv().is_err(),
            "scan subscriber still omits UI fanout even when PollSkip bumps"
        );

        // 3. Unknown HEAD fails closed on any non-turn refs/ write.
        std::fs::remove_file(git_b.join("HEAD")).unwrap();
        let before_unknown = filter_b.skip().epoch_now();
        hub.dispatch_for_test(
            &common_dir,
            modify_event(common_dir.join("refs/heads/unrelated")),
        );
        assert_eq!(
            filter_b.skip().epoch_now(),
            before_unknown + 1,
            "unknown HEAD must fail closed on refs/ writes"
        );
        // Turn checkpoint writes still skip even with unknown HEAD.
        let before_turn = filter_b.skip().epoch_now();
        hub.dispatch_for_test(
            &common_dir,
            modify_event(common_dir.join("refs/gitpulse/turns/t2")),
        );
        assert_eq!(filter_b.skip().epoch_now(), before_turn);

        // 4. Access events do nothing.
        let before_access = filter_b.skip().epoch_now();
        hub.dispatch_for_test(
            &common_dir,
            Ok(Event::new(EventKind::Access(AccessKind::Any)).add_path(common_dir.join("config"))),
        );
        assert_eq!(filter_b.skip().epoch_now(), before_access);

        // 5. Backend error, Flag::Rescan, and path-less event bump ALL subscribers.
        for (label, ev) in [
            (
                "backend error",
                Err(notify::Error::new(ErrorKind::MaxFilesWatch)),
            ),
            (
                "Flag::Rescan",
                Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)),
            ),
            (
                "path-less event",
                Ok(Event::new(EventKind::Create(CreateKind::Any))),
            ),
        ] {
            let ea = filter_a.skip().epoch_now();
            let eb = filter_b.skip().epoch_now();
            let es = filter_scan.skip().epoch_now();
            hub.dispatch_for_test(&common_dir, ev);
            assert_eq!(filter_a.skip().epoch_now(), ea + 1, "{label} bumps A");
            assert_eq!(filter_b.skip().epoch_now(), eb + 1, "{label} bumps B");
            assert_eq!(filter_scan.skip().epoch_now(), es + 1, "{label} bumps scan");
        }

        // MaxFilesWatch error recorded degradation on the family, visible to all subscribers.
        let diag_a = sub_a.degradation().expect("hub degradation recorded");
        assert_eq!(diag_a.kind, WatchDegradationKind::InotifyWatchLimit);
        assert_eq!(sub_b.degradation(), Some(diag_a));

        // 6. Dropping all subscribers stops and removes the family watcher.
        drop(sub_a);
        assert_eq!(hub.active_watcher_count(), 1);
        drop(sub_b);
        assert_eq!(hub.active_watcher_count(), 1);
        drop(sub_scan);
        assert_eq!(hub.family_count(), 0);
        assert_eq!(hub.active_watcher_count(), 0);
    }
}
