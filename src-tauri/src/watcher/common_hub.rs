//! Shared per-family `common_dir` watcher hub.
//!
//! Linked worktrees of the same repository share one `common_dir` (the main
//! checkout's `.git/`). Previously, every watched worktree registered its own
//! recursive stream on `common_dir`, multiplying `fseventsd` streams and Linux
//! `inotify` descriptors across `.git/objects/`, `refs/`, `logs/`, and
//! `worktrees/`, while every unrelated commit or staging write in a sibling
//! worktree moved every quiet worktree's [`super::skip::PollSkip`] epoch.
//!
//! [`CommonDirHub`] holds at most ONE recursive native watch per canonical
//! `common_dir` and fans events out to subscribed sessions with path-aware
//! `PollSkip` routing:
//!
//! - Moves a subscriber's `PollSkip` epoch for `config`, `config.worktree`,
//!   `info/`, `packed-refs`, the subscriber's active `HEAD` ref, backend
//!   errors, `Flag::Rescan`, and path-less events (plus main-worktree private
//!   git state when `is_main_worktree` is true).
//! - Ignores (leaves `PollSkip` unchanged for) sibling `worktrees/<other>/*`,
//!   `objects/`, `logs/`, `refs/gitpulse/turns/`, unrelated branch refs,
//!   `fsmonitor--daemon`, and `gitpulse-teardown/`.
//! - Still forwards admitted shared events (such as branch updates under
//!   `refs/heads/<other>`) through [`EventFilter::admit_common`] so active
//!   tabs receive branch-list refreshes without invalidating quiet worktrees'
//!   `PollSkip` state.

use super::debouncer::{
    degrade_paths_non_recursive, is_inotify_watch_limit_error, EventSink, Registration,
    WatchDegradation, WatchDegradationKind,
};
use super::filter::EventFilter;
use crate::supervisor::lock_or_recover;
use notify::{Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

/// Unique identifier for a session inside [`super::daemon::WatcherDaemon`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) struct SessionId(pub(crate) u64);

/// What `<git_dir>/HEAD` currently points to for a subscribed worktree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HeadRef {
    /// Symbolic ref, e.g. `"refs/heads/main"`.
    Symbolic(String),
    /// Detached HEAD (commit SHA): no branch ref write moves this checkout's HEAD.
    Detached,
    /// `HEAD` could not be read: fail closed so ref writes move `PollSkip`.
    Unknown,
}

/// Reads `<git_dir>/HEAD` without spawning git.
pub(crate) fn read_head_ref(git_dir: &Path) -> HeadRef {
    let Ok(raw) = std::fs::read_to_string(git_dir.join("HEAD")) else {
        return HeadRef::Unknown;
    };
    parse_head_ref(&raw)
}

pub(crate) fn parse_head_ref(raw: &str) -> HeadRef {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return HeadRef::Unknown;
    }
    if let Some(target) = trimmed.strip_prefix("ref:") {
        let ref_name = target.trim().replace('\\', "/");
        if ref_name.is_empty() {
            HeadRef::Unknown
        } else {
            HeadRef::Symbolic(ref_name)
        }
    } else {
        HeadRef::Detached
    }
}

/// Routing metadata for one subscribed worktree in a `common_dir` family.
#[derive(Clone, Debug)]
pub(crate) struct CommonSubscriberRouting {
    /// True when this worktree's `git_dir` IS the `common_dir` (main checkout).
    pub(crate) is_main_worktree: bool,
    /// For a linked worktree (`<common>/worktrees/<name>`), `<name>`.
    pub(crate) worktree_name: Option<String>,
    /// Current `HEAD` target of this worktree.
    pub(crate) head_ref: HeadRef,
}

/// One worktree session subscribed to a [`CommonDirHub`] family.
pub(crate) struct CommonSubscriber {
    pub(crate) session_id: SessionId,
    pub(crate) git_dir: PathBuf,
    pub(crate) is_main_worktree: bool,
    pub(crate) worktree_name: Option<String>,
    pub(crate) head_ref: RwLock<HeadRef>,
    pub(crate) filter: Arc<EventFilter>,
    pub(crate) registration: Option<Arc<Registration>>,
    pub(crate) sink: EventSink,
}

impl CommonSubscriber {
    pub(crate) fn new(
        session_id: SessionId,
        git_dir: PathBuf,
        common_dir: &Path,
        filter: Arc<EventFilter>,
        registration: Option<Arc<Registration>>,
        sink: EventSink,
    ) -> Arc<Self> {
        let is_main_worktree = paths_match(&git_dir, common_dir);
        let worktree_name = if is_main_worktree {
            None
        } else {
            linked_worktree_name(&git_dir, common_dir)
        };
        let head_ref = read_head_ref(&git_dir);
        Arc::new(Self {
            session_id,
            git_dir,
            is_main_worktree,
            worktree_name,
            head_ref: RwLock::new(head_ref),
            filter,
            registration,
            sink,
        })
    }

    pub(crate) fn refresh_head_ref(&self) {
        let next = read_head_ref(&self.git_dir);
        *self
            .head_ref
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
    }

    fn routing_snapshot(&self) -> CommonSubscriberRouting {
        let head_ref = self
            .head_ref
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        CommonSubscriberRouting {
            is_main_worktree: self.is_main_worktree,
            worktree_name: self.worktree_name.clone(),
            head_ref,
        }
    }
}

fn paths_match(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn linked_worktree_name(git_dir: &Path, common_dir: &Path) -> Option<String> {
    let rel = git_dir.strip_prefix(common_dir).ok().or_else(|| {
        let cg = git_dir.canonicalize().ok()?;
        let cc = common_dir.canonicalize().ok()?;
        cg.strip_prefix(cc).ok().map(Path::to_path_buf)?;
        None
    });
    if let Some(rel) = rel {
        let mut comps = rel.components().filter_map(|c| c.as_os_str().to_str());
        if comps.next() == Some("worktrees") {
            return comps.next().map(str::to_string);
        }
    }
    if let (Ok(cg), Ok(cc)) = (git_dir.canonicalize(), common_dir.canonicalize()) {
        if let Ok(rel) = cg.strip_prefix(cc) {
            let mut comps = rel.components().filter_map(|c| c.as_os_str().to_str());
            if comps.next() == Some("worktrees") {
                return comps.next().map(str::to_string);
            }
        }
    }
    None
}

/// Decides whether a shared `common_dir` event must advance `subscriber`'s
/// `PollSkip` epoch.
///
/// Fails closed on backend errors, `Flag::Rescan`, path-less events, and any
/// path that cannot be placed inside `common_dir`.
pub(crate) fn common_event_moves_poll_skip(
    res: &Result<Event, notify::Error>,
    common_dir: &Path,
    common_canonical: Option<&Path>,
    ctx: &CommonSubscriberRouting,
) -> bool {
    let Ok(event) = res else {
        return true;
    };
    if event.need_rescan() {
        return true;
    }
    if matches!(event.kind, EventKind::Access(_)) {
        return false;
    }
    if event.paths.is_empty() {
        return true;
    }
    event
        .paths
        .iter()
        .any(|path| common_path_moves_poll_skip(path, common_dir, common_canonical, ctx))
}

fn common_path_moves_poll_skip(
    path: &Path,
    common_dir: &Path,
    common_canonical: Option<&Path>,
    ctx: &CommonSubscriberRouting,
) -> bool {
    let Some(relative) = path
        .strip_prefix(common_dir)
        .ok()
        .or_else(|| common_canonical.and_then(|c| path.strip_prefix(c).ok()))
    else {
        // Path outside the watched common_dir: fail closed.
        return true;
    };
    let comps: Vec<&str> = relative
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    let Some(&first) = comps.first() else {
        // Bare common_dir directory touch itself carries no state change.
        return false;
    };
    match first {
        // Sibling linked-worktree private directories never affect this worktree.
        // Own `worktrees/<self>/*` does move this worktree's PollSkip.
        "worktrees" => {
            !ctx.is_main_worktree
                && comps
                    .get(1)
                    .is_some_and(|name| ctx.worktree_name.as_deref() == Some(*name))
        }
        // Loose/packed object writes, reflogs, fsmonitor cookies, teardown dirs
        // do not change a quiet worktree's status on their own.
        "objects" | "logs" | "fsmonitor--daemon" | "fsmonitor--daemon.ipc" => false,
        name if name == crate::engine::worktree::TEARDOWN_DIR => false,
        // Shared repository config, exclude/sparse info, and packed-refs can
        // change any worktree's status or HEAD resolution.
        "config" | "config.worktree" | "info" | "packed-refs" => true,
        // Refs: ignore turn checkpoints; otherwise only the subscriber's active
        // HEAD ref moves its PollSkip epoch (fail closed if HEAD is unknown).
        "refs" => {
            if comps.get(1) == Some(&"gitpulse") && comps.get(2) == Some(&"turns") {
                return false;
            }
            match &ctx.head_ref {
                HeadRef::Symbolic(active) => {
                    let joined = comps.join("/");
                    joined == *active
                }
                HeadRef::Detached => false,
                HeadRef::Unknown => true,
            }
        }
        // Main worktree's private git files live directly in `common_dir`.
        "HEAD"
        | "index"
        | "index.lock"
        | "MERGE_HEAD"
        | "MERGE_MSG"
        | "MERGE_MODE"
        | "CHERRY_PICK_HEAD"
        | "REVERT_HEAD"
        | "COMMIT_EDITMSG"
        | "COMMIT_EDITMSG.lock"
        | "ORIG_HEAD"
        | "FETCH_HEAD"
        | "AUTO_MERGE"
        | "SQUASH_MSG"
        | "BISECT_START"
        | "BISECT_LOG"
        | "BISECT_NAMES"
        | "rebase-merge"
        | "rebase-apply" => ctx.is_main_worktree,
        other if other.starts_with("sharedindex.") || other.starts_with("gc.log") => {
            ctx.is_main_worktree
        }
        other if other.ends_with(".lock") => {
            if ctx.is_main_worktree {
                true
            } else {
                // Shared locks like `config.lock` or `packed-refs.lock` are
                // transient; the real rename onto `config` / `packed-refs`
                // moves PollSkip.
                false
            }
        }
        // Any other unexpected file in common_dir (e.g. `shallow`, `modules`):
        // fail closed.
        _ => true,
    }
}

/// Checks if an event on `common_dir` wrote or renamed the main worktree's
/// `HEAD` file. Ignores `EventKind::Access(_)` so reading `HEAD` inside
/// `refresh_head_ref` does not trigger an `IN_OPEN` self-echo loop on Linux.
fn event_touches_main_head(
    event: &Event,
    common_dir: &Path,
    common_canonical: Option<&Path>,
) -> bool {
    if matches!(event.kind, EventKind::Access(_)) {
        return false;
    }
    event.paths.iter().any(|path| {
        let rel = path
            .strip_prefix(common_dir)
            .ok()
            .or_else(|| common_canonical.and_then(|c| path.strip_prefix(c).ok()));
        rel.is_some_and(|r| r == Path::new("HEAD"))
    })
}

/// Shared subscriber list for one `common_dir` family, held by both the hub
/// entry and the native watcher callback.
type SubscriberMap = Arc<RwLock<HashMap<SessionId, Arc<CommonSubscriber>>>>;

struct FamilyEntry {
    _watcher: RecommendedWatcher,
    subscribers: SubscriberMap,
    degradation: Option<WatchDegradation>,
}

/// Manages one recursive native watch per canonical `common_dir` across all
/// active tab and scan watch sessions.
#[derive(Default)]
pub(crate) struct CommonDirHub {
    families: Mutex<HashMap<PathBuf, FamilyEntry>>,
}

impl CommonDirHub {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Subscribes `subscriber` to `common_dir`. Creates a native watcher only
    /// when `common_dir` is not already watched by this hub.
    pub(crate) fn subscribe(
        &self,
        common_dir: &Path,
        subscriber: Arc<CommonSubscriber>,
    ) -> Result<PathBuf, String> {
        let key = common_dir
            .canonicalize()
            .unwrap_or_else(|_| common_dir.to_path_buf());
        let mut families = lock_or_recover(&self.families);
        if let Some(entry) = families.get(&key) {
            if let Some(deg) = &entry.degradation {
                if let Some(reg) = &subscriber.registration {
                    reg.note_inotify_limit(deg.fallback_non_recursive, &deg.message);
                }
            }
            entry
                .subscribers
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(subscriber.session_id, subscriber);
            return Ok(key);
        }

        let subscribers: SubscriberMap = Arc::new(RwLock::new(HashMap::from([(
            subscriber.session_id,
            Arc::clone(&subscriber),
        )])));
        let (watcher, degradation) = build_common_watcher(&key, Arc::clone(&subscribers))?;
        if let Some(deg) = &degradation {
            if let Some(reg) = &subscriber.registration {
                reg.note_inotify_limit(deg.fallback_non_recursive, &deg.message);
            }
        }
        families.insert(
            key.clone(),
            FamilyEntry {
                _watcher: watcher,
                subscribers,
                degradation,
            },
        );
        Ok(key)
    }

    /// Unsubscribes `session_id` from `common_key`. Tears down the native
    /// `common_dir` watcher when the last subscriber leaves.
    pub(crate) fn unsubscribe(&self, common_key: &Path, session_id: SessionId) {
        let removed_entry = {
            let mut families = lock_or_recover(&self.families);
            let should_remove = if let Some(entry) = families.get(common_key) {
                let mut subs = entry
                    .subscribers
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                subs.remove(&session_id);
                subs.is_empty()
            } else {
                false
            };
            if should_remove {
                families.remove(common_key)
            } else {
                None
            }
        };
        // Drop native watcher outside the `families` lock.
        drop(removed_entry);
    }

    /// Refreshes the cached `HEAD` ref for a subscribed session (e.g. after a
    /// `git checkout` / branch switch on that worktree).
    pub(crate) fn refresh_head(&self, common_key: &Path, session_id: SessionId) {
        let sub = {
            let families = lock_or_recover(&self.families);
            families.get(common_key).and_then(|entry| {
                entry
                    .subscribers
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(&session_id)
                    .cloned()
            })
        };
        if let Some(sub) = sub {
            sub.refresh_head_ref();
        }
    }

    /// Number of active native `common_dir` streams currently held by the hub.
    #[cfg(test)]
    pub(crate) fn family_count(&self) -> usize {
        lock_or_recover(&self.families).len()
    }

    /// Number of subscribers currently attached to `common_dir`.
    #[cfg(test)]
    pub(crate) fn subscriber_count(&self, common_dir: &Path) -> usize {
        let key = common_dir
            .canonicalize()
            .unwrap_or_else(|_| common_dir.to_path_buf());
        lock_or_recover(&self.families)
            .get(&key)
            .map(|entry| {
                entry
                    .subscribers
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .len()
            })
            .unwrap_or(0)
    }

    /// Shuts down all `common_dir` streams (called when `WatcherDaemon` drops).
    pub(crate) fn shutdown_all(&self) {
        let drained: Vec<_> = {
            let mut families = lock_or_recover(&self.families);
            families.drain().collect()
        };
        drop(drained);
    }
}

/// Fans a single native `common_dir` callback event out to all subscribers in
/// the family with path-aware `PollSkip` routing.
pub(crate) fn dispatch_common_event(
    common_dir: &Path,
    common_canonical: Option<&Path>,
    subscribers: &SubscriberMap,
    res: Result<Event, notify::Error>,
) {
    let subs: Vec<Arc<CommonSubscriber>> = subscribers
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .values()
        .cloned()
        .collect();
    if subs.is_empty() {
        return;
    }
    let touches_main_head = res
        .as_ref()
        .is_ok_and(|ev| event_touches_main_head(ev, common_dir, common_canonical));

    for sub in subs {
        if touches_main_head && sub.is_main_worktree {
            sub.refresh_head_ref();
        }
        let routing = sub.routing_snapshot();
        if common_event_moves_poll_skip(&res, common_dir, common_canonical, &routing) {
            sub.filter.skip().event();
        }
        if let Err(err) = &res {
            if is_inotify_watch_limit_error(err) {
                if let Some(reg) = &sub.registration {
                    reg.note_inotify_limit(false, &err.to_string());
                }
            }
        }
        if sub.filter.admit_common(&res) {
            let cloned = match &res {
                Ok(ev) => Ok(ev.clone()),
                Err(err) => Err(notify::Error::generic(&err.to_string())),
            };
            sub.sink.send(cloned);
        }
    }
}

fn build_common_watcher(
    common_dir: &Path,
    subscribers: SubscriberMap,
) -> Result<(RecommendedWatcher, Option<WatchDegradation>), String> {
    let paths = vec![(common_dir.to_path_buf(), RecursiveMode::Recursive)];
    match try_build_common(common_dir, &paths, Arc::clone(&subscribers)) {
        Ok(watcher) => Ok((watcher, None)),
        Err((err, detail)) if is_inotify_watch_limit_error(&err) => {
            let degraded_paths = degrade_paths_non_recursive(&paths);
            let diag = WatchDegradation {
                kind: WatchDegradationKind::InotifyWatchLimit,
                fallback_non_recursive: true,
                message: format!(
                    "inotify watch limit reached (ENOSPC) on common_dir; degraded to non-recursive watch with poll fallback (raise fs.inotify.max_user_watches): {detail}"
                ),
            };
            log::warn!(target: "watcher", "{}: {}", common_dir.display(), diag.message);
            match try_build_common(common_dir, &degraded_paths, subscribers) {
                Ok(watcher) => Ok((watcher, Some(diag))),
                Err((_, fallback_detail)) => Err(format!(
                    "inotify watch limit reached (ENOSPC) on common_dir even after non-recursive fallback: {fallback_detail}"
                )),
            }
        }
        Err((_, detail)) => Err(detail),
    }
}

fn try_build_common(
    common_dir: &Path,
    paths: &[(PathBuf, RecursiveMode)],
    subscribers: SubscriberMap,
) -> Result<RecommendedWatcher, (notify::Error, String)> {
    let dir_owned = common_dir.to_path_buf();
    let dir_canonical = common_dir.canonicalize().ok();
    let mut watcher = RecommendedWatcher::new(
        move |res| {
            dispatch_common_event(&dir_owned, dir_canonical.as_deref(), &subscribers, res);
        },
        Config::default().with_poll_interval(Duration::from_millis(150)),
    )
    .map_err(|e| {
        let msg = format!("Failed to create common_dir watcher: {e}");
        (e, msg)
    })?;
    let mut registrar = watcher.paths_mut();
    for (path, mode) in paths {
        registrar.add(path, *mode).map_err(|e| {
            let msg = format!(
                "Failed to watch common git directory {}: {e}",
                path.display()
            );
            (e, msg)
        })?;
    }
    registrar.commit().map_err(|e| {
        let msg = format!("Failed to commit common_dir watcher: {e}");
        (e, msg)
    })?;
    Ok(watcher)
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{DataChange, ModifyKind};

    fn write_event(path: PathBuf) -> Result<Event, notify::Error> {
        Ok(Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content))).add_path(path))
    }

    fn linked_ctx(name: &str, branch: &str) -> CommonSubscriberRouting {
        CommonSubscriberRouting {
            is_main_worktree: false,
            worktree_name: Some(name.to_string()),
            head_ref: HeadRef::Symbolic(format!("refs/heads/{branch}")),
        }
    }

    fn main_ctx(branch: &str) -> CommonSubscriberRouting {
        CommonSubscriberRouting {
            is_main_worktree: true,
            worktree_name: None,
            head_ref: HeadRef::Symbolic(format!("refs/heads/{branch}")),
        }
    }

    #[test]
    fn path_aware_poll_skip_ignores_sibling_and_noise_writes() {
        let common = PathBuf::from("/repo/.git");
        let ctx = linked_ctx("wt-a", "feature-a");

        for ignored in [
            "worktrees/wt-b/index",
            "worktrees/wt-b/HEAD",
            "worktrees/wt-b/logs/HEAD",
            "objects/ab/123456",
            "objects/pack/pack-1.idx",
            "logs/HEAD",
            "logs/refs/heads/feature-a",
            "refs/gitpulse/turns/abc/001",
            "refs/heads/feature-b",
            "refs/heads/main",
            "HEAD",
            "index",
            "fsmonitor--daemon/cookies/1",
            "gitpulse-teardown/old/file.txt",
        ] {
            let ev = write_event(common.join(ignored));
            assert!(
                !common_event_moves_poll_skip(&ev, &common, None, &ctx),
                "{ignored} must NOT move quiet sibling PollSkip"
            );
        }
    }

    #[test]
    fn path_aware_poll_skip_moves_on_shared_state_active_head_and_fail_closed() {
        let common = PathBuf::from("/repo/.git");
        let ctx = linked_ctx("wt-a", "feature-a");

        for moves in [
            "config",
            "config.worktree",
            "info/exclude",
            "info/sparse-checkout",
            "packed-refs",
            "refs/heads/feature-a",
            "worktrees/wt-a/index",
            "shallow",
        ] {
            let ev = write_event(common.join(moves));
            assert!(
                common_event_moves_poll_skip(&ev, &common, None, &ctx),
                "{moves} MUST move PollSkip"
            );
        }

        // Fail closed on error, Flag::Rescan, and path-less events.
        assert!(common_event_moves_poll_skip(
            &Err(notify::Error::generic("lost")),
            &common,
            None,
            &ctx,
        ));
        assert!(common_event_moves_poll_skip(
            &Ok(Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan)),
            &common,
            None,
            &ctx,
        ));
        assert!(common_event_moves_poll_skip(
            &Ok(Event::new(EventKind::Other)),
            &common,
            None,
            &ctx,
        ));
    }

    #[test]
    fn main_worktree_moves_on_own_head_and_index_but_ignores_linked_siblings() {
        let common = PathBuf::from("/repo/.git");
        let ctx = main_ctx("main");

        assert!(common_event_moves_poll_skip(
            &write_event(common.join("index")),
            &common,
            None,
            &ctx,
        ));
        assert!(common_event_moves_poll_skip(
            &write_event(common.join("HEAD")),
            &common,
            None,
            &ctx,
        ));
        assert!(common_event_moves_poll_skip(
            &write_event(common.join("refs/heads/main")),
            &common,
            None,
            &ctx,
        ));
        assert!(!common_event_moves_poll_skip(
            &write_event(common.join("worktrees/wt-b/index")),
            &common,
            None,
            &ctx,
        ));
        assert!(!common_event_moves_poll_skip(
            &write_event(common.join("refs/heads/other")),
            &common,
            None,
            &ctx,
        ));
        assert!(!common_event_moves_poll_skip(
            &write_event(common.join("objects/01/abcd")),
            &common,
            None,
            &ctx,
        ));
    }

    #[test]
    fn parse_head_ref_handles_symbolic_detached_and_empty() {
        assert_eq!(
            parse_head_ref("ref: refs/heads/main\n"),
            HeadRef::Symbolic("refs/heads/main".into())
        );
        assert_eq!(
            parse_head_ref("0123456789abcdef0123456789abcdef01234567\n"),
            HeadRef::Detached
        );
        assert_eq!(parse_head_ref(""), HeadRef::Unknown);
    }
}
