use super::filter::{EventFilter, ROOT_WATCH_MODE};
use super::scope::{self, EntryKind, Plan, WatchScope};
use super::{selective_common_paths, FamilyEvent, IgnoreRules, SCAN_COALESCE};
use crate::supervisor::lock_or_recover;
use notify::event::{CreateKind, ModifyKind, RemoveKind};
use notify::{Config, ErrorKind, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::Serialize;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

/// Events the native callback may have queued for the debounce loop. A burst
/// past this is not buffered further: the callback records an overflow, and
/// the loop answers it with one full refresh (see [`RepoFileWatcher::take_overflow`]).
/// The queue used to be unbounded, so a stalled consumer grew it without limit.
pub(crate) const EVENT_QUEUE_CAPACITY: usize = 4096;

/// The most synthetic entry events one re-registration announces; past it one
/// path-less event (a full refresh) is announced instead.
const MAX_ANNOUNCED_ENTRIES: usize = 32;

/// Default per-worktree directory budget on Linux when
/// `/proc/sys/fs/inotify/max_user_watches` cannot be read.
const DEFAULT_LINUX_DIR_BUDGET: usize = 1024;
const MIN_LINUX_DIR_BUDGET: usize = 64;
const MAX_LINUX_DIR_BUDGET: usize = 2048;

/// Computes a conservative per-worktree inotify directory budget on Linux so a
/// single deep non-ignored source tree gracefully degrades before starving
/// sibling worktrees in the same host.
pub(crate) fn linux_watch_dir_budget() -> usize {
    #[cfg(target_os = "linux")]
    {
        if let Ok(raw) = std::fs::read_to_string("/proc/sys/fs/inotify/max_user_watches") {
            if let Ok(max_watches) = raw.trim().parse::<usize>() {
                let share = max_watches / (super::MAX_WATCHES * 2);
                return share.clamp(MIN_LINUX_DIR_BUDGET, MAX_LINUX_DIR_BUDGET);
            }
        }
        DEFAULT_LINUX_DIR_BUDGET
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (
            DEFAULT_LINUX_DIR_BUDGET,
            MIN_LINUX_DIR_BUDGET,
            MAX_LINUX_DIR_BUDGET,
        );
        usize::MAX
    }
}

/// Counts the directories `paths` would register on inotify, stopping as soon
/// as `budget` is exceeded. Returns `Some(count)` when over budget, `None` when
/// within budget.
pub(crate) fn exceeds_descriptor_budget(
    paths: &[(PathBuf, RecursiveMode)],
    budget: usize,
) -> Option<usize> {
    if budget == usize::MAX {
        return None;
    }
    let mut count = 0usize;
    let mut queue = VecDeque::new();
    for (path, mode) in paths {
        count += 1;
        if count > budget {
            return Some(count);
        }
        if *mode == RecursiveMode::Recursive && path.is_dir() {
            queue.push_back(path.clone());
        }
    }
    while let Some(dir) = queue.pop_front() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_dir() && !ft.is_symlink() {
                count += 1;
                if count > budget {
                    return Some(count);
                }
                queue.push_back(entry.path());
            }
        }
    }
    None
}

pub struct RepoFileWatcher {
    registration: Arc<Registration>,
    retired: Receiver<()>,
    pub receiver: Receiver<Result<Event, notify::Error>>,
    overflow: Arc<AtomicBool>,
    /// A second sender on `receiver`, kept so that something other than the
    /// native callback can wake whoever is blocked on it (see
    /// [`Self::waker`]). It also means the receiver no longer disconnects when
    /// the backend dies; [`Self::backend_alive`] is how that is noticed.
    wake: SyncSender<Result<Event, notify::Error>>,
    /// Shared with the native callback, which filters with it; the debounce
    /// loop publishes the ignore rules it classifies with (see [`super::filter`]).
    filter: Arc<EventFilter>,
}

/// Destination for events admitted by [`Forwarder`].
pub(crate) enum ForwarderSink {
    /// Standalone per-watcher queue (used by unit tests and direct callers).
    Standalone(SyncSender<Result<Event, notify::Error>>),
    /// Repository-family consolidated event queue.
    Family {
        key: String,
        tx: SyncSender<FamilyEvent>,
    },
}

/// What the native callback does with an event, and what a re-registration
/// does with the synthetic ones it injects: the SAME path, so the poll-skip
/// epoch moves and the loop refreshes exactly as for a native event.
pub(crate) struct Forwarder {
    sink: ForwarderSink,
    overflow: Arc<AtomicBool>,
    filter: Arc<EventFilter>,
}

impl Forwarder {
    fn deliver(&self, res: Result<Event, notify::Error>) {
        if self.filter.admit(&res) {
            match &self.sink {
                ForwarderSink::Standalone(tx) => forward_event(tx, &self.overflow, res),
                ForwarderSink::Family { key, tx } => {
                    match tx.try_send(FamilyEvent::Worktree {
                        key: key.clone(),
                        event: res,
                    }) {
                        Err(TrySendError::Full(_)) => self.overflow.store(true, Ordering::Release),
                        Err(TrySendError::Disconnected(_)) | Ok(()) => {}
                    }
                }
            }
        }
    }
}

/// Shared selective watcher for a repository family's common Git directory.
///
/// Registers only:
/// - `<common>` (`NonRecursive`)
/// - `<common>/refs` (`Recursive`, when present)
/// - `<common>/info` (`Recursive`, when present)
/// - `<common>/worktrees` (`NonRecursive`, when present)
///
/// Never watches `<common>/objects/**`, `<common>/logs/**`, or sibling
/// `worktrees/<name>/**`.
pub(crate) struct CommonDirWatcher {
    common_dir: PathBuf,
    tx: SyncSender<FamilyEvent>,
    overflow: Arc<AtomicBool>,
    watcher: Option<RecommendedWatcher>,
    registered: Vec<(PathBuf, RecursiveMode)>,
    lifetime: Option<Sender<()>>,
    retired: Receiver<()>,
}

impl CommonDirWatcher {
    pub(crate) fn start(
        common_dir: PathBuf,
        tx: SyncSender<FamilyEvent>,
        overflow: Arc<AtomicBool>,
    ) -> Result<Self, String> {
        let (lifetime, retired) = channel::<()>();
        let paths = selective_common_paths(&common_dir);
        let watcher = Self::build_watcher(&paths, &tx, &overflow, lifetime.clone())?;
        Ok(Self {
            common_dir,
            tx,
            overflow,
            watcher: Some(watcher),
            registered: paths,
            lifetime: Some(lifetime),
            retired,
        })
    }

    fn build_watcher(
        paths: &[(PathBuf, RecursiveMode)],
        tx: &SyncSender<FamilyEvent>,
        overflow: &Arc<AtomicBool>,
        life: Sender<()>,
    ) -> Result<RecommendedWatcher, String> {
        let cb_tx = tx.clone();
        let cb_overflow = Arc::clone(overflow);
        let mut watcher = RecommendedWatcher::new(
            move |res| {
                std::hint::black_box(&life);
                match cb_tx.try_send(FamilyEvent::Common(res)) {
                    Err(TrySendError::Full(_)) => cb_overflow.store(true, Ordering::Release),
                    Err(TrySendError::Disconnected(_)) | Ok(()) => {}
                }
            },
            Config::default().with_poll_interval(Duration::from_millis(150)),
        )
        .map_err(|e| format!("Failed to create common-dir watcher: {e}"))?;
        let mut registrar = watcher.paths_mut();
        for (path, mode) in paths {
            registrar
                .add(path, *mode)
                .map_err(|e| format!("Failed to watch common git path {}: {e}", path.display()))?;
        }
        registrar
            .commit()
            .map_err(|e| format!("Failed to commit common git watches: {e}"))?;
        Ok(watcher)
    }

    /// Re-syncs selective common paths when `<common>/refs`, `<common>/info`,
    /// or `<common>/worktrees` appears after startup.
    pub(crate) fn refresh_paths(&mut self) {
        let Some(life) = self.lifetime.clone() else {
            return;
        };
        let desired = selective_common_paths(&self.common_dir);
        if desired == self.registered {
            return;
        }
        match Self::build_watcher(&desired, &self.tx, &self.overflow, life) {
            Ok(next) => {
                let old = self.watcher.replace(next);
                drop(old);
                self.registered = desired;
            }
            Err(err) => {
                log::warn!(
                    target: "watcher",
                    "common-dir watch refresh failed for {}: {err}",
                    self.common_dir.display()
                );
            }
        }
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn registered_paths(&self) -> Vec<(PathBuf, RecursiveMode)> {
        self.registered.clone()
    }

    pub(crate) fn backend_alive(&self) -> bool {
        !matches!(
            self.retired.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        )
    }

    pub(crate) fn shutdown(&mut self) -> Result<(), String> {
        drop(self.lifetime.take());
        let Some(watcher) = self.watcher.take() else {
            return Ok(());
        };
        drop(watcher);
        match self.retired.recv_timeout(Duration::from_secs(2)) {
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Ok(()),
            _ => Err(
                "Common-dir filesystem watcher did not release its native resources within 2 seconds"
                    .into(),
            ),
        }
    }
}

impl Drop for CommonDirWatcher {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

/// Explicit diagnostic classification when a native file watcher degrades.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WatchDegradationKind {
    InotifyWatchLimit,
}

/// Explicit diagnostic state surfaced when recursive watching cannot be
/// sustained (e.g. Linux `inotify` `ENOSPC` / `MaxFilesWatch`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WatchDegradation {
    pub kind: WatchDegradationKind,
    pub fallback_non_recursive: bool,
    pub message: String,
}

/// Returns `true` when `err` indicates the OS watch-descriptor ceiling was hit
/// (Linux `inotify` `ENOSPC` / `notify::ErrorKind::MaxFilesWatch`).
pub(crate) fn is_inotify_watch_limit_error(err: &notify::Error) -> bool {
    match &err.kind {
        ErrorKind::MaxFilesWatch => true,
        ErrorKind::Io(io_err) => io_err.raw_os_error() == Some(28),
        _ => {
            let text = err.to_string();
            text.contains("MaxFilesWatch") || text.contains("No space left on device")
        }
    }
}

/// Downgrades any `RecursiveMode::Recursive` watch entries to
/// `RecursiveMode::NonRecursive` for `ENOSPC` fallback.
pub(crate) fn degrade_paths_non_recursive(
    paths: &[(PathBuf, RecursiveMode)],
) -> Vec<(PathBuf, RecursiveMode)> {
    paths
        .iter()
        .map(|(path, _)| (path.clone(), RecursiveMode::NonRecursive))
        .collect()
}

/// Where a registration watches, fixed for its life.
struct Target {
    git_dir: PathBuf,
    common: Option<PathBuf>,
    /// Whether this registration itself should watch `git_dir`. False for the
    /// main checkout inside a repository family where `git_dir == common_dir`
    /// is already watched selectively by [`CommonDirWatcher`].
    watch_git_dir: bool,
    /// The worktree root, when there is one separate from the git directory.
    root: Option<PathBuf>,
    root_mode: RecursiveMode,
    /// A narrowed registration is possible at all: a recursive root.
    narrowable: bool,
    /// Optional directory descriptor budget (set on Linux; configurable in tests).
    dir_budget: Option<usize>,
}

struct State {
    watcher: Option<RecommendedWatcher>,
    plan: Plan,
    registered: Vec<(PathBuf, RecursiveMode)>,
    /// What the caller last asked for. An evidence-driven widening does not
    /// change it, so a re-watch that repeats the same request is a no-op.
    requested: WatchScope,
    /// Widened for evidence: whole for the rest of this watch's life, until the
    /// caller asks for a scope again.
    permanent: bool,
    last: Option<Instant>,
    /// A change was due while the rate bound was closed.
    pending: bool,
    rules: Arc<IgnoreRules>,
    /// The rules the current plan was computed from.
    planned_from: Option<Arc<IgnoreRules>>,
    /// The rules loaded before the first registration, for the loop's first
    /// load to reuse.
    initial_rules: Option<Arc<IgnoreRules>>,
    logged_reason: Option<String>,
    degradation: Option<WatchDegradation>,
    shut: bool,
    ancestors: Option<super::ancestors::AncestorWatch>,
}

enum Mode {
    /// Plan again from the published rules.
    Recompute,
    /// Ask (a) and (b) again of the exclusions in force.
    Revalidate,
}

/// The native watcher and everything that decides what it registers.
///
/// Owned through an `Arc` by the debounce loop, the kqueue thread on a
/// narrowed registration, and the session (so a command can change the scope):
/// any of them may re-register. A re-registration builds the NEW stream and
/// commits it before the old one is dropped, so the two overlap rather than
/// leaving a gap (a fresh `FSEventStream` starts at "now" and loses whatever
/// landed between a stop and a start).
///
/// Lock order: `refresh_lock`, then `state`. The native callback never takes
/// either.
pub(crate) struct Registration {
    /// What the ancestor-watch thread holds, so it never keeps a watch alive.
    me: Weak<Registration>,
    target: Target,
    forwarder: Arc<Forwarder>,
    /// The clone every native callback holds. Taken by [`Self::shutdown`]
    /// before the watcher is dropped, or the disconnect that says the backend
    /// has released its callbacks never arrives.
    lifetime: Mutex<Option<Sender<()>>>,
    /// Serialises plan-then-install, so two threads do not plan against each
    /// other's stale view. Never taken by [`Self::widen_for_evidence`].
    refresh_lock: Mutex<()>,
    state: Mutex<State>,
    reregistrations: AtomicU64,
}

struct BuiltWatcher {
    watcher: Option<RecommendedWatcher>,
    paths: Vec<(PathBuf, RecursiveMode)>,
    degradation: Option<WatchDegradation>,
}

impl Registration {
    fn whole_paths(&self) -> Vec<(PathBuf, RecursiveMode)> {
        let target = &self.target;
        let mut paths = Vec::new();
        if target.watch_git_dir {
            paths.push((target.git_dir.clone(), RecursiveMode::Recursive));
        }
        if let Some(common) = &target.common {
            if *common != target.git_dir && common.exists() {
                paths.extend(selective_common_paths(common));
            }
        }
        if let Some(root) = &target.root {
            paths.push((root.clone(), target.root_mode));
        }
        paths
    }

    /// Minimal non-recursive fallback path set when recursive registration hits
    /// Linux's inotify watch limit or exceeds the per-worktree descriptor
    /// budget.
    fn degraded_non_recursive_paths(
        &self,
        fallback_from: &[(PathBuf, RecursiveMode)],
    ) -> Vec<(PathBuf, RecursiveMode)> {
        let whole = self.whole_paths();
        if whole.is_empty() {
            degrade_paths_non_recursive(fallback_from)
        } else {
            degrade_paths_non_recursive(&whole)
        }
    }

    /// Builds a new native watcher over `paths` and starts it. If recursive
    /// registration exceeds the Linux per-worktree descriptor budget or hits
    /// Linux's `inotify` watch limit (`MaxFilesWatch` / `ENOSPC`), it degrades
    /// to non-recursive watches with explicit diagnostic state rather than
    /// starving sibling worktrees or failing silently.
    fn build_with_fallback(
        &self,
        paths: &[(PathBuf, RecursiveMode)],
    ) -> Result<BuiltWatcher, String> {
        if paths.is_empty() {
            return Ok(BuiltWatcher {
                watcher: None,
                paths: Vec::new(),
                degradation: None,
            });
        }
        let mut effective = paths.to_vec();
        let has_recursive = effective
            .iter()
            .any(|(_, mode)| *mode == RecursiveMode::Recursive);

        if has_recursive {
            if let Some(budget) = self.target.dir_budget {
                if let Some(seen) = exceeds_descriptor_budget(&effective, budget) {
                    effective = self.degraded_non_recursive_paths(&effective);
                    let diag = WatchDegradation {
                        kind: WatchDegradationKind::InotifyWatchLimit,
                        fallback_non_recursive: true,
                        message: format!(
                            "inotify descriptor budget ({budget} dirs) exceeded ({seen}+ dirs); degraded to non-recursive watch with poll fallback (raise fs.inotify.max_user_watches)"
                        ),
                    };
                    log::warn!(target: "watcher", "{}: {}", self.describe(), diag.message);
                    let watcher = self.try_build_exact(&effective).map_err(|(_, msg)| msg)?;
                    return Ok(BuiltWatcher {
                        watcher: Some(watcher),
                        paths: effective,
                        degradation: Some(diag),
                    });
                }
            }
        }

        match self.try_build_exact(&effective) {
            Ok(watcher) => Ok(BuiltWatcher {
                watcher: Some(watcher),
                paths: effective,
                degradation: None,
            }),
            Err((err, detail)) => {
                if has_recursive && is_inotify_watch_limit_error(&err) {
                    effective = self.degraded_non_recursive_paths(&effective);
                    let diag = WatchDegradation {
                        kind: WatchDegradationKind::InotifyWatchLimit,
                        fallback_non_recursive: true,
                        message: format!(
                            "inotify watch limit reached (ENOSPC); degraded to non-recursive watch with poll fallback (raise fs.inotify.max_user_watches): {detail}"
                        ),
                    };
                    log::warn!(target: "watcher", "{}: {}", self.describe(), diag.message);
                    match self.try_build_exact(&effective) {
                        Ok(watcher) => Ok(BuiltWatcher {
                            watcher: Some(watcher),
                            paths: effective,
                            degradation: Some(diag),
                        }),
                        Err((fallback_err, fallback_detail)) => {
                            if is_inotify_watch_limit_error(&fallback_err) {
                                Err(format!(
                                    "inotify watch limit reached (ENOSPC) even after non-recursive fallback; raise fs.inotify.max_user_watches: {fallback_detail}"
                                ))
                            } else {
                                Err(fallback_detail)
                            }
                        }
                    }
                } else if is_inotify_watch_limit_error(&err) {
                    Err(format!(
                        "inotify watch limit reached (ENOSPC); raise fs.inotify.max_user_watches: {detail}"
                    ))
                } else {
                    Err(detail)
                }
            }
        }
    }

    fn try_build_exact(
        &self,
        paths: &[(PathBuf, RecursiveMode)],
    ) -> Result<RecommendedWatcher, (notify::Error, String)> {
        let life = lock_or_recover(&self.lifetime).clone().ok_or_else(|| {
            let msg = "the watch has been shut down".to_string();
            (notify::Error::generic(&msg), msg)
        })?;
        let forwarder = Arc::clone(&self.forwarder);
        let mut watcher = RecommendedWatcher::new(
            move |res| {
                // The sender's lifetime follows every native callback owner.
                // It is never sent to: disconnect is the shutdown receipt.
                std::hint::black_box(&life);
                #[cfg(test)]
                forwarder.filter.count_callback();
                forwarder.deliver(res);
            },
            Config::default().with_poll_interval(Duration::from_millis(150)),
        )
        .map_err(|e| {
            let msg = format!("Failed to create filesystem watcher: {e}");
            (e, msg)
        })?;
        let mut registrar = watcher.paths_mut();
        for (path, mode) in paths {
            registrar.add(path, *mode).map_err(|e| {
                let msg = if *path == self.target.git_dir {
                    format!("Failed to watch git directory: {e}")
                } else if self.target.common.as_ref() == Some(path) {
                    format!("Failed to watch common git directory: {e}")
                } else if self.target.root.as_ref() == Some(path) {
                    format!("Failed to watch work tree root: {e}")
                } else {
                    format!("Failed to watch {}: {e}", path.display())
                };
                (e, msg)
            })?;
        }
        // One stream creation for the whole set. An early `?` above drops the
        // registrar without committing, which leaves the watcher stopped
        // rather than partially armed.
        registrar.commit().map_err(|e| {
            let msg = format!("Failed to install repository watches: {e}");
            (e, msg)
        })?;
        Ok(watcher)
    }

    /// Registers `plan` first, with nothing to replace. Falls back to the whole
    /// root when a narrowed registration cannot be made.
    fn start(
        target: Target,
        forwarder: Arc<Forwarder>,
        lifetime: Sender<()>,
        scope: WatchScope,
    ) -> Result<Arc<Self>, String> {
        let filter = Arc::clone(&forwarder.filter);
        let narrowing = scope == WatchScope::Narrow && target.narrowable;
        let mut rules = Arc::new(IgnoreRules::builtin());
        let mut initial_rules = None;
        let mut plan = Plan::Whole(None);
        if narrowing {
            // Before the first registration, so it costs one RPC to fseventsd,
            // not two; the loop reuses these instead of listing again.
            if let Some(root) = &target.root {
                let loaded = Arc::new(IgnoreRules::load(root));
                filter.publish_rules(Arc::clone(&loaded));
                plan = scope::plan_for_target(
                    root,
                    &target.git_dir,
                    target.common.as_deref(),
                    target.watch_git_dir,
                    &loaded,
                );
                initial_rules = Some(Arc::clone(&loaded));
                rules = loaded;
            }
        }
        let planned_from = initial_rules.clone();
        let registration = Arc::new_cyclic(|me| Registration {
            me: me.clone(),
            target,
            forwarder,
            lifetime: Mutex::new(Some(lifetime)),
            refresh_lock: Mutex::new(()),
            state: Mutex::new(State {
                watcher: None,
                plan: Plan::Whole(None),
                registered: Vec::new(),
                requested: scope,
                permanent: false,
                last: None,
                pending: false,
                rules,
                planned_from,
                initial_rules,
                logged_reason: None,
                degradation: None,
                shut: false,
                ancestors: None,
            }),
            reregistrations: AtomicU64::new(0),
        });
        {
            let mut state = lock_or_recover(&registration.state);
            let narrow_first = matches!(plan, Plan::Narrow(_));
            match registration.swap_in(&mut state, plan, false) {
                Ok(()) => {}
                Err(reason) if narrow_first => {
                    log::info!(
                        target: "watcher",
                        "{}: registering the whole worktree: {reason}",
                        registration.describe()
                    );
                    registration.swap_in(&mut state, Plan::Whole(Some(reason)), false)?;
                }
                Err(reason) => return Err(reason),
            }
        }
        filter.bind(&registration);
        Ok(registration)
    }

    fn describe(&self) -> String {
        self.target
            .root
            .as_ref()
            .unwrap_or(&self.target.git_dir)
            .display()
            .to_string()
    }

    /// Makes `plan` the registration. The new stream is live before the old one
    /// is dropped. `announce` injects the synthetic events a re-registration
    /// owes (the first registration owes none).
    fn swap_in(&self, state: &mut State, plan: Plan, announce: bool) -> Result<(), String> {
        if state.shut {
            return Err("the watch has been shut down".into());
        }
        let paths = match &plan {
            Plan::Whole(_) => self.whole_paths(),
            Plan::Narrow(layout) => layout.paths.clone(),
        };
        let BuiltWatcher {
            watcher,
            paths: effective_paths,
            degradation,
        } = self.build_with_fallback(&paths)?;
        let degraded_non_recursive = degradation
            .as_ref()
            .is_some_and(|diag| diag.fallback_non_recursive);
        let final_plan = if degraded_non_recursive {
            let reason = degradation.as_ref().map(|diag| diag.message.clone());
            Plan::Whole(reason)
        } else {
            plan
        };
        self.sync_ancestors(state, &final_plan)?;
        // The new stream is running; only now does the old one stop.
        let old = match watcher {
            Some(watcher) => state.watcher.replace(watcher),
            None => state.watcher.take(),
        };
        drop(old);
        if degraded_non_recursive {
            // Disables PollSkip immediately so the 6 s poll stays authoritative.
            self.forwarder.filter.mark_non_recursive();
            state.permanent = true;
        }
        // A wider registration now covers directories whose earlier writes no
        // event announced, so no read kept before the swap may vouch past it.
        self.forwarder.filter.skip().event();
        let previous = std::mem::replace(&mut state.plan, final_plan);
        state.registered = effective_paths;
        if degradation.is_some() {
            state.degradation = degradation;
        }
        state.pending = false;
        self.forwarder
            .filter
            .set_excluded(state.plan.excluded().to_vec());
        self.note_reason(state);
        if announce {
            state.last = Some(Instant::now());
            self.reregistrations.fetch_add(1, Ordering::AcqRel);
            self.announce(&previous, &state.plan);
        }
        Ok(())
    }

    fn sync_ancestors(&self, state: &mut State, plan: &Plan) -> Result<(), String> {
        match (plan, &self.target.root) {
            (Plan::Narrow(layout), Some(root)) => {
                let dirs = scope::ancestor_dirs(root, layout);
                match &state.ancestors {
                    Some(ancestors) => ancestors.set_dirs(dirs),
                    None => {
                        state.ancestors = Some(super::ancestors::AncestorWatch::start(
                            self.me.clone(),
                            dirs,
                        )?);
                    }
                }
            }
            _ => {
                if let Some(ancestors) = state.ancestors.take() {
                    // May be this very thread: stop it, never wait for it.
                    ancestors.stop();
                }
            }
        }
        Ok(())
    }

    /// Logs a refusal to narrow once per distinct reason.
    fn note_reason(&self, state: &mut State) {
        if let Plan::Whole(Some(reason)) = &state.plan {
            if state.logged_reason.as_ref() != Some(reason) {
                log::info!(
                    target: "watcher",
                    "{}: registering the whole worktree: {reason}",
                    self.describe()
                );
                state.logged_reason = Some(reason.clone());
            }
        }
    }

    /// The events that make the loop refresh after a re-registration: the
    /// entries that appeared, vanished or came under the stream, or else the
    /// worktree root. Whatever landed before the new stream started is lost to
    /// it; these are what make the next read see it.
    fn announce(&self, old: &Plan, new: &Plan) {
        let Some(root) = &self.target.root else {
            return;
        };
        let mut events = Vec::new();
        if let (Plan::Narrow(old), Plan::Narrow(new)) = (old, new) {
            let changes = scope::differences(root, old, new);
            if changes.len() > MAX_ANNOUNCED_ENTRIES {
                // Too many to name: a path-less event, which the classifier
                // reads as "unknown" and answers with a full refresh. A root-only
                // event would not (the root names no file), and entries that
                // landed before the new stream started would wait for the poll.
                events.push(Event::new(EventKind::Other));
            } else {
                for (path, kind) in changes {
                    let kind = match kind {
                        Some(EntryKind::Dir) => EventKind::Create(CreateKind::Folder),
                        Some(EntryKind::File) => EventKind::Create(CreateKind::File),
                        Some(_) => EventKind::Create(CreateKind::Any),
                        None => EventKind::Remove(RemoveKind::Any),
                    };
                    events.push(Event::new(kind).add_path(path));
                }
            }
        }
        if events.is_empty() {
            events.push(Event::new(EventKind::Modify(ModifyKind::Any)).add_path(root.clone()));
        }
        for event in events {
            self.forwarder.deliver(Ok(event));
        }
    }

    fn window_open(last: Option<Instant>) -> bool {
        last.is_none_or(|last| last.elapsed() >= SCAN_COALESCE)
    }

    /// Plans again and installs the result when it differs. Narrowing waits for
    /// the rate bound; widening to the whole root never does.
    fn refresh(&self, mode: Mode, immediate: bool) {
        if !self.target.narrowable {
            return;
        }
        let Some(root) = &self.target.root else {
            return;
        };
        let _serial = lock_or_recover(&self.refresh_lock);
        let (rules, current) = {
            let state = lock_or_recover(&self.state);
            if state.shut || state.requested == WatchScope::Whole || state.permanent {
                return;
            }
            (Arc::clone(&state.rules), state.plan.excluded().to_vec())
        };
        let common = self.target.common.as_deref();
        let desired = match mode {
            Mode::Recompute => scope::plan_for_target(
                root,
                &self.target.git_dir,
                common,
                self.target.watch_git_dir,
                &rules,
            ),
            Mode::Revalidate => scope::replan_for_target(
                root,
                &self.target.git_dir,
                common,
                self.target.watch_git_dir,
                &current,
            ),
        };
        let mut state = lock_or_recover(&self.state);
        if state.shut || state.requested == WatchScope::Whole || state.permanent {
            return;
        }
        if matches!(mode, Mode::Recompute) {
            state.planned_from = Some(rules);
        }
        if desired.same_registration(&state.plan) {
            self.note_reason_of(&mut state, &desired);
            return;
        }
        let widening = matches!(desired, Plan::Whole(_));
        if !widening && !immediate && !Self::window_open(state.last) {
            state.pending = true;
            return;
        }
        self.install(&mut state, desired);
    }

    fn note_reason_of(&self, state: &mut State, desired: &Plan) {
        if let Plan::Whole(Some(reason)) = desired {
            if state.logged_reason.as_ref() != Some(reason) {
                log::info!(
                    target: "watcher",
                    "{}: registering the whole worktree: {reason}",
                    self.describe()
                );
                state.logged_reason = Some(reason.clone());
            }
        }
    }

    /// Installs `desired`; a narrowed registration that cannot be made becomes
    /// the whole root.
    fn install(&self, state: &mut State, desired: Plan) {
        let narrowing = matches!(desired, Plan::Narrow(_));
        let Err(reason) = self.swap_in(state, desired, true) else {
            return;
        };
        if state.shut {
            return;
        }
        log::warn!(
            target: "watcher",
            "{}: re-registering the watch failed: {reason}",
            self.describe()
        );
        if narrowing {
            if let Err(reason) = self.swap_in(state, Plan::Whole(Some(reason)), true) {
                log::error!(
                    target: "watcher",
                    "{}: falling back to the whole worktree failed: {reason}",
                    self.describe()
                );
            }
        }
    }

    // ---- what the loop, the kqueue thread and the command thread call -----

    /// The rules the loop loaded before the first registration, once.
    pub(crate) fn take_initial_rules(&self) -> Option<Arc<IgnoreRules>> {
        lock_or_recover(&self.state).initial_rules.take()
    }

    /// The loop loaded (or reloaded) the ignore rules: narrow, widen or
    /// re-narrow to match.
    pub(crate) fn apply_rules(&self, rules: &Arc<IgnoreRules>) {
        {
            let mut state = lock_or_recover(&self.state);
            state.rules = Arc::clone(rules);
            if state
                .planned_from
                .as_ref()
                .is_some_and(|planned| Arc::ptr_eq(planned, rules))
            {
                return;
            }
        }
        self.refresh(Mode::Recompute, false);
    }

    /// True when exclusions are in force, which is when an index write may have
    /// made one of them wrong.
    pub(crate) fn has_exclusions(&self) -> bool {
        !lock_or_recover(&self.state).plan.excluded().is_empty()
    }

    /// Asks (a) and (b) again of the exclusions in force (two spawns, no new
    /// listing). What makes `git add -f target/x` drop `target` from the set.
    pub(crate) fn revalidate(&self) {
        self.refresh(Mode::Revalidate, false);
    }

    /// When a re-registration the rate bound held back may go ahead.
    pub(crate) fn pending_at(&self) -> Option<Instant> {
        let state = lock_or_recover(&self.state);
        if !state.pending || state.shut {
            return None;
        }
        Some(
            state
                .last
                .map_or_else(Instant::now, |last| last + SCAN_COALESCE),
        )
    }

    /// Performs a held-back re-registration whose window has ended.
    pub(crate) fn run_pending(&self) {
        {
            let mut state = lock_or_recover(&self.state);
            if !state.pending || state.shut || !Self::window_open(state.last) {
                return;
            }
            // Claimed here, so the loop and the kqueue thread never both plan
            // for one request.
            state.pending = false;
        }
        self.refresh(Mode::Recompute, false);
    }

    /// The ancestor monitor says a split ancestor changed: if its entry names
    /// are not what was registered, plan again. An atomic save (a temporary
    /// name that came and went) leaves the names as they were and costs nothing.
    pub(crate) fn ancestors_changed(&self) {
        let Some(root) = &self.target.root else {
            return;
        };
        let layout = {
            let state = lock_or_recover(&self.state);
            match &state.plan {
                Plan::Narrow(layout) if !state.shut => layout.clone(),
                _ => return,
            }
        };
        if scope::entries_changed(root, &layout) {
            {
                // The rate bound covers the planning too (two git spawns), not
                // only the re-registration: a burst of top-level churn must not
                // be a burst of git processes.
                let mut state = lock_or_recover(&self.state);
                if !Self::window_open(state.last) {
                    state.pending = true;
                    return;
                }
            }
            self.refresh(Mode::Recompute, false);
        }
    }

    /// Evidence that the narrowing is wrong (a status row under an excluded
    /// directory, a convicted poll): the whole root, immediately, for the rest
    /// of this watch's life.
    pub(crate) fn widen_for_evidence(&self, reason: &str) {
        let mut state = lock_or_recover(&self.state);
        if state.shut {
            return;
        }
        if !state.permanent {
            state.permanent = true;
            if matches!(state.plan, Plan::Narrow(_)) {
                log::warn!(
                    target: "watcher",
                    "{}: registering the whole worktree for the rest of this watch: {reason}",
                    self.describe()
                );
            }
        }
        if matches!(state.plan, Plan::Narrow(_)) {
            self.install(&mut state, Plan::Whole(Some(format!("evidence: {reason}"))));
        }
    }

    /// An explicit scope from the caller. The same scope again changes
    /// nothing; a different one re-arms whatever evidence had widened.
    pub(crate) fn set_scope(&self, scope: WatchScope) {
        {
            let mut state = lock_or_recover(&self.state);
            if state.shut || state.requested == scope {
                return;
            }
            state.requested = scope;
            state.permanent = false;
            state.pending = false;
            if scope == WatchScope::Whole {
                if matches!(state.plan, Plan::Narrow(_)) {
                    self.install(&mut state, Plan::Whole(None));
                }
                return;
            }
        }
        self.refresh(Mode::Recompute, true);
    }

    /// Stops the native watcher. True when this call released one. Waits no
    /// more than half a second for the kqueue thread.
    pub(crate) fn shutdown(&self) -> bool {
        let mut released = false;
        let ancestors = {
            let mut state = lock_or_recover(&self.state);
            state.shut = true;
            // Before the watcher is dropped: its callbacks hold the other
            // clones, and the loss of the last one is the shutdown receipt.
            drop(lock_or_recover(&self.lifetime).take());
            if let Some(watcher) = state.watcher.take() {
                drop(watcher);
                released = true;
            }
            state.ancestors.take()
        };
        if let Some(mut ancestors) = ancestors {
            ancestors.stop();
            ancestors.join(Duration::from_millis(500));
        }
        released
    }

    // ---- observation, for tests and logs ---------------------------------

    /// Re-registrations made since the first registration.
    #[cfg_attr(not(test), allow(dead_code, reason = "an accessor for tests and logs"))]
    pub(crate) fn reregistrations(&self) -> u64 {
        self.reregistrations.load(Ordering::Acquire)
    }

    /// The scope last asked for.
    #[cfg_attr(not(test), allow(dead_code, reason = "an accessor for tests and logs"))]
    pub(crate) fn scope(&self) -> WatchScope {
        lock_or_recover(&self.state).requested
    }

    /// True when the current registration leaves directories out.
    #[cfg_attr(not(test), allow(dead_code, reason = "an accessor for tests and logs"))]
    pub(crate) fn narrowed(&self) -> bool {
        matches!(lock_or_recover(&self.state).plan, Plan::Narrow(_))
    }

    /// The directories left out, worktree-relative.
    #[cfg_attr(not(test), allow(dead_code, reason = "an accessor for tests and logs"))]
    pub(crate) fn excluded(&self) -> Vec<String> {
        lock_or_recover(&self.state).plan.excluded().to_vec()
    }

    /// Every path the native stream was given.
    #[cfg_attr(not(test), allow(dead_code, reason = "an accessor for tests and logs"))]
    pub(crate) fn registered_paths(&self) -> Vec<PathBuf> {
        lock_or_recover(&self.state)
            .registered
            .iter()
            .map(|(path, _)| path.clone())
            .collect()
    }

    /// Every (path, mode) pair the native stream was given.
    #[cfg(test)]
    pub(crate) fn registered_entries(&self) -> Vec<(PathBuf, RecursiveMode)> {
        lock_or_recover(&self.state).registered.clone()
    }

    /// Current degradation diagnostic state, if the watch hit an OS ceiling.
    pub(crate) fn degradation(&self) -> Option<WatchDegradation> {
        lock_or_recover(&self.state).degradation.clone()
    }

    /// Records explicit diagnostic state when an `inotify` watch-limit error
    /// (`MaxFilesWatch` / `ENOSPC`) is observed on the live event stream, and
    /// degrades this worktree's registration to non-recursive mode while
    /// disabling poll skipping.
    pub(crate) fn note_inotify_limit(&self, fallback_non_recursive: bool, detail: &str) {
        let mut state = lock_or_recover(&self.state);
        if state.degradation.is_none() {
            let message = format!(
                "inotify watch limit reached (ENOSPC); watch degraded (raise fs.inotify.max_user_watches): {detail}"
            );
            log::warn!(target: "watcher", "{}: {message}", self.describe());
            state.degradation = Some(WatchDegradation {
                kind: WatchDegradationKind::InotifyWatchLimit,
                fallback_non_recursive,
                message,
            });
        }
        if fallback_non_recursive {
            self.forwarder.filter.mark_non_recursive();
            state.permanent = true;
            if let Some(ancestors) = state.ancestors.take() {
                ancestors.stop();
            }
            if !state.shut {
                let degraded = self.degraded_non_recursive_paths(&state.registered);
                if let Ok(watcher) = self.try_build_exact(&degraded) {
                    let old = state.watcher.replace(watcher);
                    drop(old);
                    state.registered = degraded;
                    state.plan = Plan::Whole(Some(format!("degraded: {detail}")));
                    self.forwarder.filter.set_excluded(Vec::new());
                }
            }
        }
    }
}

impl RepoFileWatcher {
    pub(crate) fn filter(&self) -> Arc<EventFilter> {
        Arc::clone(&self.filter)
    }

    /// The registration, shared with the session so a command can change the
    /// scope of a live watch.
    pub(crate) fn registration(&self) -> Arc<Registration> {
        Arc::clone(&self.registration)
    }

    /// A sender onto this watcher's event channel, for waking its reader.
    pub(crate) fn waker(&self) -> SyncSender<Result<Event, notify::Error>> {
        self.wake.clone()
    }

    /// False once the native backend has released its callback, which is what
    /// the channel's disconnecting used to say before it had a second sender.
    /// A watcher whose backend was shut down on purpose is not alive either.
    pub(crate) fn backend_alive(&self) -> bool {
        !matches!(
            self.retired.try_recv(),
            Err(std::sync::mpsc::TryRecvError::Disconnected)
        )
    }

    #[cfg(test)]
    pub(crate) fn simulate_overflow(&self) {
        self.overflow.store(true, Ordering::Release);
    }

    /// True once if events were dropped because the queue was full since the
    /// last call. Dropped events are unknowable, so the caller refreshes
    /// everything — the same answer a `Rescan` event gets.
    pub(crate) fn take_overflow(&self) -> bool {
        self.overflow.swap(false, Ordering::AcqRel)
    }

    /// Wait for the backend to release its callback and outstanding native
    /// reads. notify's Windows Drop only queues Stop; dropping its Rust handle
    /// alone does not mean ReadDirectoryChangesW has relinquished the tree.
    pub(crate) fn shutdown(&mut self) -> Result<(), String> {
        // Whatever this watch said before it ended is not to be relied on after.
        self.filter.skip().end();
        let started = Instant::now();
        if self.registration.shutdown() {
            let budget = Duration::from_secs(2).saturating_sub(started.elapsed());
            match self.retired.recv_timeout(budget) {
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Ok(()),
                _ => Err(
                    "Filesystem watcher did not release its native resources within 2 seconds"
                        .into(),
                ),
            }
        } else {
            Ok(())
        }
    }

    /// Watches only a resolved git directory recursively (work-tree `.git`,
    /// linked-worktree git dir, or bare repo). See [`Self::watch_repo`] for
    /// the full-repo form.
    pub fn watch(git_dir: &Path) -> Result<Self, String> {
        Self::watch_repo(git_dir, None, None)
    }

    /// Watches a repository for the change detector: the resolved git dir
    /// recursively, the shared common dir when it differs (linked worktrees
    /// keep refs in the main repo's git dir, so branch/ref writes made
    /// anywhere must fire), and — when the repository has a separate
    /// worktree root — that root too.
    ///
    /// How the worktree root is watched depends on the platform
    /// ([`ROOT_WATCH_MODE`]).
    ///
    /// On macOS it is RECURSIVE. FSEvents is recursive in the kernel, and the
    /// stream already covers the root because `.git` lives under it; the
    /// backend's `NonRecursive` mode was only a user-space filter that threw
    /// nested paths away (`framework/notify/src/fsevent.rs`, `callback_impl`).
    /// Choosing `Recursive` removes that filter, adds no stream and no
    /// registration, and lets a nested edit be seen. What would then flood the
    /// bounded event queue (a build writing thousands of files under `target/`)
    /// is dropped by [`EventFilter::admit`] on the callback thread, before it
    /// takes a slot; see [`super::filter`] for what that gate may be wrong about.
    /// It is still `fseventsd` that pays for those events, which is what
    /// [`WatchScope::Narrow`] (the default here) avoids; see [`super::scope`].
    ///
    /// On Linux and Windows it stays NON-recursive (top-level entries only):
    /// inotify watches one descriptor per directory and ReadDirectoryChangesW
    /// reports a whole tree, so recursion there is bounded by descriptors or
    /// pays for the whole tree. Deeper edits still reach us through the
    /// index/HEAD writes they cause inside `.git`, and the status poll covers
    /// the rest. The scope changes nothing there.
    ///
    /// # Registration is atomic (was: lossy on macOS)
    ///
    /// Every path is accumulated through one `Watcher::paths_mut()` handle and
    /// installed by a single `commit()`, rather than by successive `watch()`
    /// calls.
    ///
    /// This is not tidiness. notify's fsevent backend implements each
    /// `watch()` as `stop()` + append-path + `run()`, and `run()` recreates
    /// the whole `FSEventStream` with a fresh `kFSEventStreamEventIdSinceNow`
    /// epoch — so a change landing between two successive registrations fell
    /// into no epoch and was missed permanently. With three paths to register
    /// (git dir, common dir, worktree root) that left two windows on every
    /// watch startup, and the six-second status poll existed partly to paper
    /// over them. `FsEventPathsMut` stops once on construction, only appends
    /// in `add()`, and runs once in `commit()`: one stream creation for the
    /// whole set, and no window at all. A later re-registration (see
    /// [`Registration`]) builds its new stream before dropping the old one for
    /// the same reason.
    ///
    /// The `PathsMut` API is uniform across backends (inotify and the polling
    /// fallback implement it as plain add/remove), so this is not a
    /// macOS-specific code path — it is the same call everywhere, and it is
    /// simply also correct on FSEvents.
    pub fn watch_repo(
        git_dir: &Path,
        worktree_root: Option<&Path>,
        common_dir: Option<&Path>,
    ) -> Result<Self, String> {
        Self::watch_repo_scoped(git_dir, worktree_root, common_dir, WatchScope::default())
    }

    /// [`Self::watch_repo`] with the scope named.
    pub fn watch_repo_scoped(
        git_dir: &Path,
        worktree_root: Option<&Path>,
        common_dir: Option<&Path>,
        scope: WatchScope,
    ) -> Result<Self, String> {
        Self::watch_repo_inner(
            git_dir,
            worktree_root,
            common_dir,
            ROOT_WATCH_MODE,
            scope,
            #[cfg(target_os = "linux")]
            Some(linux_watch_dir_budget()),
            #[cfg(not(target_os = "linux"))]
            None,
        )
    }

    /// [`Self::watch_repo`] with the worktree root's mode named, so a test can
    /// exercise the mode the other platforms use on this one.
    #[cfg(test)]
    pub(crate) fn watch_repo_with(
        git_dir: &Path,
        worktree_root: Option<&Path>,
        common_dir: Option<&Path>,
        root_mode: RecursiveMode,
    ) -> Result<Self, String> {
        Self::watch_repo_inner(
            git_dir,
            worktree_root,
            common_dir,
            root_mode,
            WatchScope::default(),
            #[cfg(target_os = "linux")]
            Some(linux_watch_dir_budget()),
            #[cfg(not(target_os = "linux"))]
            None,
        )
    }

    /// [`Self::watch_repo`] with an explicit Linux descriptor budget, for tests
    /// that exercise graceful non-recursive fallback without exhausting host
    /// kernel limits.
    #[cfg(test)]
    pub(crate) fn watch_repo_with_budget(
        git_dir: &Path,
        worktree_root: Option<&Path>,
        common_dir: Option<&Path>,
        scope: WatchScope,
        dir_budget: usize,
    ) -> Result<Self, String> {
        Self::watch_repo_inner(
            git_dir,
            worktree_root,
            common_dir,
            ROOT_WATCH_MODE,
            scope,
            Some(dir_budget),
        )
    }

    /// Watches one worktree attached to a repository family: forwards admitted
    /// events directly into the family's consolidated event channel, and omits
    /// `common_dir` (and `git_dir` when `git_dir == common_dir`) because the
    /// family's shared [`CommonDirWatcher`] covers it selectively.
    pub(crate) fn watch_worktree_into(
        key: String,
        git_dir: &Path,
        worktree_root: Option<&Path>,
        common_dir: Option<&Path>,
        scope: WatchScope,
        family_tx: SyncSender<FamilyEvent>,
    ) -> Result<Self, String> {
        if !git_dir.exists() {
            return Err(format!(
                "Git directory does not exist: {}",
                git_dir.display()
            ));
        }
        if let Some(root) = worktree_root {
            if !root.exists() {
                return Err(format!(
                    "Repository work tree does not exist: {}",
                    root.display()
                ));
            }
        }
        let (dummy_tx, rx) = sync_channel(1);
        let overflow = Arc::new(AtomicBool::new(false));
        let (lifetime, retired) = channel::<()>();

        let mut internal_roots = vec![git_dir.to_path_buf()];
        if let Some(common) = common_dir {
            if !internal_roots.iter().any(|root| root == common) {
                internal_roots.push(common.to_path_buf());
            }
        }
        let root = worktree_root.filter(|root| *root != git_dir);
        let root_mode = ROOT_WATCH_MODE;
        let filter = EventFilter::new(root, internal_roots, root_mode);
        let forwarder = Arc::new(Forwarder {
            sink: ForwarderSink::Family { key, tx: family_tx },
            overflow: Arc::clone(&overflow),
            filter: Arc::clone(&filter),
        });
        let watch_git_dir = common_dir.is_none_or(|common| common != git_dir);
        let target = Target {
            git_dir: git_dir.to_path_buf(),
            // Common dir is owned by the family's shared CommonDirWatcher.
            common: None,
            watch_git_dir,
            root: root.map(Path::to_path_buf),
            root_mode,
            narrowable: root_mode == RecursiveMode::Recursive && root.is_some(),
            dir_budget: if cfg!(target_os = "linux") {
                Some(linux_watch_dir_budget())
            } else {
                None
            },
        };
        let registration = Registration::start(target, forwarder, lifetime, scope)?;
        Ok(Self {
            registration,
            retired,
            receiver: rx,
            overflow,
            wake: dummy_tx,
            filter,
        })
    }

    fn watch_repo_inner(
        git_dir: &Path,
        worktree_root: Option<&Path>,
        common_dir: Option<&Path>,
        root_mode: RecursiveMode,
        scope: WatchScope,
        dir_budget: Option<usize>,
    ) -> Result<Self, String> {
        if !git_dir.exists() {
            return Err(format!(
                "Git directory does not exist: {}",
                git_dir.display()
            ));
        }

        // Validate before touching the watcher: a missing worktree root used to
        // be reported only AFTER two paths were already live, which left a
        // half-registered watcher behind on the error path.
        if let Some(root) = worktree_root {
            if !root.exists() {
                return Err(format!(
                    "Repository work tree does not exist: {}",
                    root.display()
                ));
            }
        }

        let (tx, rx) = sync_channel(EVENT_QUEUE_CAPACITY);
        let wake = tx.clone();
        let overflow = Arc::new(AtomicBool::new(false));
        let (lifetime, retired) = channel::<()>();

        let mut internal_roots = vec![git_dir.to_path_buf()];
        if let Some(common) = common_dir {
            if !internal_roots.iter().any(|root| root == common) {
                internal_roots.push(common.to_path_buf());
            }
        }
        let root = worktree_root.filter(|root| *root != git_dir);
        let filter = EventFilter::new(root, internal_roots, root_mode);
        let forwarder = Arc::new(Forwarder {
            sink: ForwarderSink::Standalone(tx),
            overflow: Arc::clone(&overflow),
            filter: Arc::clone(&filter),
        });
        let target = Target {
            git_dir: git_dir.to_path_buf(),
            common: common_dir.map(Path::to_path_buf),
            watch_git_dir: true,
            root: root.map(Path::to_path_buf),
            root_mode,
            narrowable: root_mode == RecursiveMode::Recursive && root.is_some(),
            dir_budget,
        };
        let registration = Registration::start(target, forwarder, lifetime, scope)?;

        Ok(Self {
            registration,
            retired,
            receiver: rx,
            overflow,
            wake,
            filter,
        })
    }
}

/// Hands one native event to the debounce loop without ever blocking the
/// backend's callback thread: a full queue records an overflow instead.
fn forward_event(
    tx: &SyncSender<Result<Event, notify::Error>>,
    overflow: &AtomicBool,
    res: Result<Event, notify::Error>,
) {
    match tx.try_send(res) {
        Err(TrySendError::Full(_)) => overflow.store(true, Ordering::Release),
        // The consumer is gone; the loop's own disconnect handling reports it.
        Err(TrySendError::Disconnected(_)) | Ok(()) => {}
    }
}

impl Drop for RepoFileWatcher {
    fn drop(&mut self) {
        if let Err(error) = self.shutdown() {
            log::warn!(target: "watcher", "{error}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_queue_records_one_overflow_instead_of_growing() {
        let (tx, rx) = sync_channel(2);
        let overflow = AtomicBool::new(false);
        for _ in 0..5 {
            forward_event(&tx, &overflow, Ok(Event::new(notify::EventKind::Any)));
        }
        assert_eq!(rx.try_iter().count(), 2, "the queue is bounded");
        assert!(
            overflow.swap(false, Ordering::AcqRel),
            "the drop is recorded"
        );
        assert!(!overflow.load(Ordering::Acquire));
    }

    #[test]
    fn detects_inotify_watch_limit_errors_and_downgrades_recursive_paths() {
        let max_watch = notify::Error::new(ErrorKind::MaxFilesWatch);
        assert!(is_inotify_watch_limit_error(&max_watch));

        let enospc = notify::Error::io(std::io::Error::from_raw_os_error(28));
        assert!(is_inotify_watch_limit_error(&enospc));

        let not_limit = notify::Error::new(ErrorKind::PathNotFound);
        assert!(!is_inotify_watch_limit_error(&not_limit));

        let paths = vec![
            (PathBuf::from("/repo/.git"), RecursiveMode::Recursive),
            (PathBuf::from("/repo"), RecursiveMode::NonRecursive),
        ];
        let degraded = degrade_paths_non_recursive(&paths);
        assert_eq!(
            degraded,
            vec![
                (PathBuf::from("/repo/.git"), RecursiveMode::NonRecursive),
                (PathBuf::from("/repo"), RecursiveMode::NonRecursive),
            ]
        );
    }
}
