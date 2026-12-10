//! Unified watcher daemon with a multiplexed debounce scheduler and bounded
//! worker pool.
//!
//! Replaces per-session `gitpulse-fs-watch` threads and the separate tab/scan
//! `WatcherState` pools with one [`WatcherDaemon`] that:
//!
//! - Stores one session per canonical worktree path with a [`WatchMode`]
//!   (`Tab`, `Scan`, or `Both`), promoting `Scan -> Both` in-place by attaching
//!   UI callbacks without tearing down or re-registering the native stream or
//!   resetting [`super::skip::PollSkip`].
//! - Embeds a per-family [`CommonDirHub`] so each canonical `common_dir` has at
//!   most one recursive native watch with path-aware `PollSkip` routing.
//! - Runs one event-driven debounce scheduler thread (`gitpulse-fs-scheduler`)
//!   backed by a timer heap and per-session bounded inboxes so a file storm in
//!   one worktree overflows only that session without starving siblings.
//! - Offloads blocking operations (`IgnoreRules::load`, `scope::plan`/
//!   `replan`, `git_dir.exists()` dead-repo checks, and UI callbacks) onto a
//!   bounded worker pool (`WORKER_POOL_THREADS = 3`), with `catch_unwind`
//!   isolation so a panic in one session reaps only that session.

use super::common_hub::{CommonDirHub, CommonSubscriber, SessionId};
use super::debouncer::{
    is_inotify_watch_limit_error, EventSink, Registration, RepoFileWatcher, EVENT_QUEUE_CAPACITY,
};
use super::filter::{EventFilter, ROOT_WATCH_MODE};
use super::parent_mux::ParentStreamMux;
#[cfg(target_os = "macos")]
use super::parent_mux::{shared_container_parent, ContainerSubscriber};
use super::scope::WatchScope;
use super::{
    event_may_change_ignore_rules, event_writes_own_index, lexical_normalizations, next_wait,
    panic_payload_text, record_event_signal, rules_due, rules_retry_at, scan_is_due,
    watch_lookup_keys, ChangeAccumulator, ChangeKind, IgnoreRules, RepoChangedPayload,
    RepoGonePayload, RepoWatchDiagnostic, WaitPlan, DEAD_RECHECK, IDLE_HEARTBEAT, MAX_WATCHES,
    SCAN_COALESCE,
};
use crate::engine::git_cli::{resolve_git_common_dir, resolve_git_dir, validate_repo_git_safe};
use crate::ipc_error::CommandError;
use crate::supervisor::lock_or_recover;
use notify::Event;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, RecvTimeoutError, Sender, SyncSender};
#[cfg(target_os = "macos")]
use std::sync::OnceLock;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Number of bounded worker threads offloading blocking git/fs/callback work.
/// Total daemon OS threads: 1 scheduler + 3 workers (+1 AncestorMux on macOS,
/// +1 scan_watch coordinator on macOS) = 4..6 threads, well under 10.
pub(crate) const WORKER_POOL_THREADS: usize = 3;

/// Maximum queued jobs in the shared worker pool channel.
pub(crate) const WORKER_QUEUE_CAPACITY: usize = 256;

/// Maximum events drained from a single session's inbox per scheduler turn,
/// preventing one busy worktree from starving sibling debounce timers.
const MAX_EVENTS_PER_TURN: usize = 256;

/// Consecutive failed `git_dir.exists()` checks before reaping a vanished repo.
pub(crate) const DEAD_MISSES: u32 = 3;

/// Type-erased UI change callback, wrapped in a `Mutex` so callers only need
/// `Fn + Send + 'static` (not `Sync`) and per-session invocations are ordered.
pub(crate) type ChangeCallback = Arc<Mutex<Box<dyn Fn(RepoChangedPayload) + Send>>>;

/// Type-erased repo-gone callback, invoked at most once when a repo vanishes.
pub(crate) type GoneCallback = Box<dyn FnOnce(RepoGonePayload) + Send>;

/// Which consumer(s) own a watch session inside [`WatcherDaemon`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WatchMode {
    Tab,
    Scan,
    Both,
}

impl WatchMode {
    pub(crate) fn has_tab(self) -> bool {
        matches!(self, WatchMode::Tab | WatchMode::Both)
    }

    pub(crate) fn has_scan(self) -> bool {
        matches!(self, WatchMode::Scan | WatchMode::Both)
    }

    pub(crate) fn add_tab(self) -> Self {
        match self {
            WatchMode::Tab | WatchMode::Both => self,
            WatchMode::Scan => WatchMode::Both,
        }
    }

    pub(crate) fn add_scan(self) -> Self {
        match self {
            WatchMode::Scan | WatchMode::Both => self,
            WatchMode::Tab => WatchMode::Both,
        }
    }

    pub(crate) fn remove_tab(self) -> Option<Self> {
        match self {
            WatchMode::Tab => None,
            WatchMode::Both => Some(WatchMode::Scan),
            WatchMode::Scan => Some(WatchMode::Scan),
        }
    }

    pub(crate) fn remove_scan(self) -> Option<Self> {
        match self {
            WatchMode::Scan => None,
            WatchMode::Both => Some(WatchMode::Tab),
            WatchMode::Tab => Some(WatchMode::Tab),
        }
    }
}

/// Per-session bounded event queue feeding the multiplexed scheduler.
///
/// Isolating each session's ring buffer guarantees that a 50,000-file storm in
/// one worktree only overflows that session's inbox (triggering a fail-closed
/// `ChangeKind::Unknown` + `PollSkip::event()`) and never drops events or
/// starves timers for sibling sessions.
pub(crate) struct SessionInbox {
    session_id: SessionId,
    queue: Mutex<VecDeque<Result<Event, notify::Error>>>,
    overflow: AtomicBool,
    notified: AtomicBool,
    filter: Arc<EventFilter>,
    scheduler_tx: SyncSender<DaemonMsg>,
}

impl SessionInbox {
    fn new(
        session_id: SessionId,
        filter: Arc<EventFilter>,
        scheduler_tx: SyncSender<DaemonMsg>,
    ) -> Arc<Self> {
        Arc::new(Self {
            session_id,
            queue: Mutex::new(VecDeque::new()),
            overflow: AtomicBool::new(false),
            notified: AtomicBool::new(false),
            filter,
            scheduler_tx,
        })
    }

    /// Pushes one event from a native callback without blocking.
    pub(crate) fn push(&self, res: Result<Event, notify::Error>) {
        let should_wake = {
            let mut queue = lock_or_recover(&self.queue);
            if queue.len() >= EVENT_QUEUE_CAPACITY {
                self.overflow.store(true, Ordering::Release);
                // Fail closed on overflow: no kept PollSkip read may cover
                // dropped events.
                self.filter.skip().event();
            } else {
                queue.push_back(res);
            }
            !self.notified.swap(true, Ordering::AcqRel)
        };
        if should_wake {
            if let Err(std::sync::mpsc::TrySendError::Full(_)) = self
                .scheduler_tx
                .try_send(DaemonMsg::SessionReady(self.session_id))
            {
                // Allow a subsequent push to retry waking the scheduler rather
                // than stranding `notified = true` until the next heartbeat.
                self.notified.store(false, Ordering::Release);
            }
        }
    }

    /// Creates an [`EventSink`] that routes events into this inbox.
    pub(crate) fn sink(self: &Arc<Self>) -> EventSink {
        let inbox = Arc::clone(self);
        EventSink::Mux(Arc::new(move |res| inbox.push(res)))
    }

    /// Drains up to `limit` queued events. Returns `(events, has_more)`.
    fn drain_batch(&self, limit: usize) -> (Vec<Result<Event, notify::Error>>, bool) {
        let mut queue = lock_or_recover(&self.queue);
        let count = queue.len().min(limit);
        let mut batch = Vec::with_capacity(count);
        for _ in 0..count {
            if let Some(ev) = queue.pop_front() {
                batch.push(ev);
            }
        }
        let has_more = !queue.is_empty();
        if !has_more {
            // Cleared under the queue lock so a concurrent `push` cannot miss
            // waking the scheduler.
            self.notified.store(false, Ordering::Release);
        }
        (batch, has_more)
    }

    fn take_overflow(&self) -> bool {
        self.overflow.swap(false, Ordering::AcqRel)
    }
}

/// Registry entry stored in `WatcherDaemon::sessions`.
pub(crate) struct DaemonSessionHandle {
    pub(crate) id: SessionId,
    pub(crate) mode: WatchMode,
    pub(crate) aliases: Vec<String>,
    pub(crate) filter: Option<Arc<EventFilter>>,
    pub(crate) registration: Option<Arc<Registration>>,
    retired: Option<Receiver<()>>,
    common_key: Option<PathBuf>,
    container_key: Option<PathBuf>,
    #[cfg(test)]
    pub(crate) inbox: Option<Arc<SessionInbox>>,
}

struct AddSessionPayload {
    id: SessionId,
    key: String,
    git_dir: PathBuf,
    internal_roots: Vec<PathBuf>,
    common_key: Option<PathBuf>,
    mode: WatchMode,
    filter: Arc<EventFilter>,
    registration: Arc<Registration>,
    inbox: Arc<SessionInbox>,
    on_change: Option<ChangeCallback>,
    on_gone: Option<GoneCallback>,
}

enum DaemonMsg {
    SessionReady(SessionId),
    AddSession(Box<AddSessionPayload>),
    PromoteToTab {
        id: SessionId,
        on_change: ChangeCallback,
        on_gone: GoneCallback,
    },
    DemoteToScan {
        id: SessionId,
    },
    RemoveSession {
        id: SessionId,
        ack: Option<Sender<()>>,
    },
    WorkerResult(WorkerResult),
    Shutdown,
}

enum WorkerJob {
    LoadRules {
        session_id: SessionId,
        root: PathBuf,
        filter: Arc<EventFilter>,
        registration: Arc<Registration>,
    },
    Revalidate {
        session_id: SessionId,
        registration: Arc<Registration>,
    },
    RunPending {
        session_id: SessionId,
        registration: Arc<Registration>,
    },
    CheckLiveness {
        session_id: SessionId,
        git_dir: PathBuf,
    },
    VerifyAndEmit {
        session_id: SessionId,
        git_dir: PathBuf,
        payload: RepoChangedPayload,
        on_change: ChangeCallback,
    },
    EmitGone {
        session_id: SessionId,
        payload: RepoGonePayload,
        on_gone: GoneCallback,
    },
}

enum WorkerResult {
    RulesLoaded {
        session_id: SessionId,
        rules: Arc<IgnoreRules>,
    },
    RevalidateDone {
        session_id: SessionId,
    },
    RunPendingDone {
        session_id: SessionId,
    },
    Liveness {
        session_id: SessionId,
        alive: bool,
    },
    EmitDone {
        session_id: SessionId,
        alive: bool,
    },
    Panicked {
        session_id: SessionId,
        detail: String,
    },
}

struct DaemonRuntime {
    scheduler_tx: SyncSender<DaemonMsg>,
    scheduler_handle: Option<JoinHandle<()>>,
    worker_tx: Option<SyncSender<WorkerJob>>,
    worker_handles: Vec<JoinHandle<()>>,
}

/// The unified watcher daemon shared across tabs and background scan watches.
pub(crate) struct WatcherDaemon {
    next_id: AtomicU64,
    sessions: Arc<Mutex<HashMap<String, DaemonSessionHandle>>>,
    common_hub: Arc<CommonDirHub>,
    parent_mux: Arc<ParentStreamMux>,
    #[cfg(target_os = "macos")]
    ancestors: OnceLock<Arc<super::ancestors::AncestorMux>>,
    runtime: Mutex<Option<DaemonRuntime>>,
}

impl Default for WatcherDaemon {
    fn default() -> Self {
        Self::new()
    }
}

impl WatcherDaemon {
    pub(crate) fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            sessions: Arc::new(Mutex::new(HashMap::new())),
            common_hub: Arc::new(CommonDirHub::new()),
            parent_mux: Arc::new(ParentStreamMux::new()),
            #[cfg(target_os = "macos")]
            ancestors: OnceLock::new(),
            runtime: Mutex::new(None),
        }
    }

    fn alloc_id(&self) -> SessionId {
        SessionId(self.next_id.fetch_add(1, Ordering::Relaxed))
    }

    /// Lazily starts the single debounce scheduler thread and bounded worker
    /// pool on first live watch.
    fn ensure_runtime(&self) -> Result<SyncSender<DaemonMsg>, String> {
        let mut guard = lock_or_recover(&self.runtime);
        if let Some(rt) = guard.as_ref() {
            return Ok(rt.scheduler_tx.clone());
        }

        let (scheduler_tx, scheduler_rx) = sync_channel::<DaemonMsg>(EVENT_QUEUE_CAPACITY);
        let (worker_tx, worker_rx) = sync_channel::<WorkerJob>(WORKER_QUEUE_CAPACITY);
        let shared_worker_rx = Arc::new(Mutex::new(worker_rx));

        let mut worker_handles = Vec::with_capacity(WORKER_POOL_THREADS);
        for idx in 0..WORKER_POOL_THREADS {
            let rx = Arc::clone(&shared_worker_rx);
            let sched_tx = scheduler_tx.clone();
            let name = format!("gitpulse-fs-worker-{idx}");
            let handle = crate::supervisor::spawn_once(&name, "watcher worker", move || {
                run_worker_thread(rx, sched_tx);
            })
            .map_err(|e| format!("Failed to start watcher worker thread: {e}"))?;
            worker_handles.push(handle);
        }

        let sched_sessions = Arc::clone(&self.sessions);
        let sched_common = Arc::clone(&self.common_hub);
        let sched_parent = Arc::clone(&self.parent_mux);
        let sched_worker_tx = worker_tx.clone();
        let scheduler_handle = crate::supervisor::spawn_once(
            "gitpulse-fs-scheduler",
            "watcher scheduler",
            move || {
                run_scheduler_thread(
                    scheduler_rx,
                    sched_worker_tx,
                    sched_sessions,
                    sched_common,
                    sched_parent,
                );
            },
        )
        .map_err(|e| format!("Failed to start watcher scheduler thread: {e}"))?;

        let tx = scheduler_tx.clone();
        *guard = Some(DaemonRuntime {
            scheduler_tx,
            scheduler_handle: Some(scheduler_handle),
            worker_tx: Some(worker_tx),
            worker_handles,
        });
        Ok(tx)
    }

    #[cfg(target_os = "macos")]
    fn ancestor_mux(&self) -> Result<Arc<super::ancestors::AncestorMux>, String> {
        if let Some(mux) = self.ancestors.get() {
            return Ok(Arc::clone(mux));
        }
        let created = super::ancestors::AncestorMux::start()?;
        let _ = self.ancestors.set(Arc::clone(&created));
        Ok(self.ancestors.get().map(Arc::clone).unwrap_or(created))
    }

    /// Starts (or promotes in-place) a tab watch session.
    pub(crate) fn start_tab_watch<F, G>(
        &self,
        repo_path: String,
        scope: Option<WatchScope>,
        on_change: F,
        on_gone: G,
    ) -> Result<String, CommandError>
    where
        F: Fn(RepoChangedPayload) + Send + 'static,
        G: FnOnce(RepoGonePayload) + Send + 'static,
    {
        let canonical = validate_repo_git_safe(&repo_path)?;
        let key = canonical.to_string_lossy().into_owned();
        let git_dir = resolve_git_dir(&canonical)?;
        let worktree_root = if git_dir == canonical {
            None
        } else {
            Some(canonical.clone())
        };

        // Fast path: existing session (either Tab, Both, or Scan to promote in-place).
        let existing_action = {
            let mut guard = lock_or_recover(&self.sessions);
            let tab_count = guard.values().filter(|s| s.mode.has_tab()).count();
            if let Some(session) = guard.get_mut(&key) {
                if session.mode.has_tab() {
                    // Already a Tab or Both watch: idempotent, just apply scope if requested.
                    if !session.aliases.contains(&repo_path) {
                        session.aliases.push(repo_path.clone());
                    }
                    Some((false, session.id, session.registration.clone()))
                } else {
                    // Promote Scan -> Both in-place! Check tab capacity first.
                    if tab_count >= MAX_WATCHES {
                        return Err(
                            format!("Too many watched repositories (max {MAX_WATCHES})").into()
                        );
                    }
                    session.mode = session.mode.add_tab();
                    if !session.aliases.contains(&repo_path) {
                        session.aliases.push(repo_path.clone());
                    }
                    Some((true, session.id, session.registration.clone()))
                }
            } else {
                if tab_count >= MAX_WATCHES {
                    return Err(format!("Too many watched repositories (max {MAX_WATCHES})").into());
                }
                None
            }
        };

        if let Some((promoted, id, registration)) = existing_action {
            if promoted {
                let on_change_cb: ChangeCallback = Arc::new(Mutex::new(Box::new(on_change)));
                let on_gone_cb: GoneCallback = Box::new(on_gone);
                if let Some(rt) = lock_or_recover(&self.runtime).as_ref() {
                    let _ = rt.scheduler_tx.send(DaemonMsg::PromoteToTab {
                        id,
                        on_change: on_change_cb,
                        on_gone: on_gone_cb,
                    });
                }
            }
            if let (Some(reg), Some(scope)) = (registration, scope) {
                reg.set_scope(scope);
            }
            return Ok(key);
        }

        let on_change_cb: ChangeCallback = Arc::new(Mutex::new(Box::new(on_change)));
        let on_gone_cb: GoneCallback = Box::new(on_gone);
        self.register_new_session(
            key,
            repo_path,
            canonical,
            git_dir,
            worktree_root,
            WatchMode::Tab,
            scope.unwrap_or_default(),
            Some(on_change_cb),
            Some(on_gone_cb),
        )
    }

    /// Starts a background scan watch session (no UI callbacks).
    pub(crate) fn start_scan_watch(&self, repo_path: String) -> Result<String, CommandError> {
        let canonical = validate_repo_git_safe(&repo_path)?;
        let key = canonical.to_string_lossy().into_owned();
        let git_dir = resolve_git_dir(&canonical)?;
        let worktree_root = if git_dir == canonical {
            None
        } else {
            Some(canonical.clone())
        };

        {
            let mut guard = lock_or_recover(&self.sessions);
            if let Some(session) = guard.get_mut(&key) {
                // Already watched as Tab, Scan, or Both: mark scan active if needed.
                session.mode = session.mode.add_scan();
                return Ok(key);
            }
            let scan_count = guard.values().filter(|s| s.mode.has_scan()).count();
            if scan_count >= super::scan_watch::SCAN_WATCH_CAP {
                return Err(format!(
                    "Too many scan-watched repositories (max {})",
                    super::scan_watch::SCAN_WATCH_CAP
                )
                .into());
            }
        }

        self.register_new_session(
            key,
            repo_path,
            canonical,
            git_dir,
            worktree_root,
            WatchMode::Scan,
            WatchScope::default(),
            None,
            None,
        )
    }

    /// Retires the scan mode on `repo_path`. If the session is `Both`, it
    /// demotes in-place to `Tab` without tearing down the native stream. If it
    /// is `Scan`-only, it shuts down and removes the session.
    pub(crate) fn stop_scan_watch(&self, repo_path: &str) -> Result<(), String> {
        let keys = watch_lookup_keys(repo_path);
        let removed = {
            let mut guard = lock_or_recover(&self.sessions);
            let mut to_retire = Vec::new();
            for key in keys {
                let Some(session) = guard.get_mut(&key) else {
                    continue;
                };
                match session.mode.remove_scan() {
                    Some(next_mode) => {
                        session.mode = next_mode;
                    }
                    None => {
                        if let Some(removed) = guard.remove(&key) {
                            to_retire.push(removed);
                        }
                    }
                }
            }
            to_retire
        };
        self.retire_handles(removed)
    }

    #[allow(clippy::too_many_arguments)]
    fn register_new_session(
        &self,
        key: String,
        repo_path: String,
        canonical: PathBuf,
        git_dir: PathBuf,
        worktree_root: Option<PathBuf>,
        mode: WatchMode,
        scope: WatchScope,
        on_change: Option<ChangeCallback>,
        on_gone: Option<GoneCallback>,
    ) -> Result<String, CommandError> {
        let scheduler_tx = self.ensure_runtime()?;
        let common_dir = match resolve_git_common_dir(&canonical) {
            Ok(dir) => Some(dir),
            Err(e) => {
                log::debug!(
                    target: "watcher",
                    "linked-worktree ref watching degraded for {key}: {}",
                    e.message()
                );
                None
            }
        };

        let mut internal_roots = vec![git_dir.clone()];
        if let Some(common) = &common_dir {
            if common != &git_dir && !internal_roots.contains(common) {
                internal_roots.push(common.clone());
            }
        }

        let session_id = self.alloc_id();
        let root_for_filter = worktree_root.as_deref().filter(|r| *r != git_dir.as_path());
        let filter = EventFilter::new(root_for_filter, internal_roots.clone(), ROOT_WATCH_MODE);
        let inbox = SessionInbox::new(session_id, Arc::clone(&filter), scheduler_tx.clone());
        let sink = inbox.sink();

        // When `common_dir` is present and equals `git_dir` (main checkout or
        // standalone repo), CommonDirHub owns the single recursive watch on
        // `.git`, so the per-worktree Registration skips watching `git_dir`
        // directly (avoiding duplicate FSEvents/inotify streams on `.git`).
        // For linked worktrees (`git_dir != common_dir`), the per-worktree
        // Registration watches private `git_dir` + worktree root, and
        // CommonDirHub owns the shared `common_dir`.
        let common_exists = common_dir.as_ref().is_some_and(|c| c.exists());
        let git_dir_owned_by_hub =
            common_exists && common_dir.as_ref().is_some_and(|c| c == &git_dir);
        let watch_git_dir = !git_dir_owned_by_hub;

        #[cfg(target_os = "macos")]
        let ancestor_mux = self.ancestor_mux().ok();

        // Optionally coalesce macOS `Whole`-scope worktrees living under a
        // shared worktree container (e.g. `.gitpulse/worktrees/`) behind one
        // parent-container `FSEventStream` that demultiplexes by canonical
        // prefix.
        #[cfg(target_os = "macos")]
        let (worktree_root_for_reg, container_key) = if scope == WatchScope::Whole
            && worktree_root.is_some()
        {
            if let Some(container) = shared_container_parent(&canonical) {
                let sub = Arc::new(ContainerSubscriber {
                    session_id,
                    canonical_root: canonical.clone(),
                    filter: Arc::clone(&filter),
                    sink: sink.clone(),
                });
                match self.parent_mux.subscribe(&container, sub) {
                    Ok(pk) => (None, Some(pk)),
                    Err(err) => {
                        log::debug!(
                            target: "watcher",
                            "parent container mux unavailable for {key}, falling back to per-worktree stream: {err}"
                        );
                        (worktree_root.as_deref(), None)
                    }
                }
            } else {
                (worktree_root.as_deref(), None)
            }
        } else {
            (worktree_root.as_deref(), None)
        };
        #[cfg(not(target_os = "macos"))]
        let (worktree_root_for_reg, container_key): (Option<&Path>, Option<PathBuf>) =
            (worktree_root.as_deref(), None);

        let (registration, retired) = match RepoFileWatcher::register_for_daemon(
            &git_dir,
            worktree_root_for_reg,
            common_dir.as_deref(),
            ROOT_WATCH_MODE,
            scope,
            watch_git_dir,
            Arc::clone(&filter),
            sink.clone(),
            #[cfg(target_os = "macos")]
            ancestor_mux,
        ) {
            Ok(pair) => pair,
            Err(err) => {
                if let Some(pk) = &container_key {
                    self.parent_mux.unsubscribe(pk, session_id);
                }
                return Err(err.into());
            }
        };

        let common_key = if common_exists {
            if let Some(common) = &common_dir {
                let subscriber = CommonSubscriber::new(
                    session_id,
                    git_dir.clone(),
                    common,
                    Arc::clone(&filter),
                    Some(Arc::clone(&registration)),
                    sink,
                );
                match self.common_hub.subscribe(common, subscriber) {
                    Ok(ck) => Some(ck),
                    Err(err) => {
                        if let Some(pk) = &container_key {
                            self.parent_mux.unsubscribe(pk, session_id);
                        }
                        registration.shutdown();
                        return Err(err.into());
                    }
                }
            } else {
                None
            }
        } else {
            None
        };

        let mut aliases = vec![key.clone()];
        if !aliases.contains(&repo_path) {
            aliases.push(repo_path);
        }

        // Insert into the unified session registry, checking for races.
        let mut raced_promote_id: Option<SessionId> = None;
        let inserted = {
            let mut guard = lock_or_recover(&self.sessions);
            let tab_count = guard.values().filter(|s| s.mode.has_tab()).count();
            if let Some(existing) = guard.get_mut(&key) {
                if mode.has_tab() && !existing.mode.has_tab() {
                    if tab_count >= MAX_WATCHES {
                        drop(guard);
                        if let Some(ck) = &common_key {
                            self.common_hub.unsubscribe(ck, session_id);
                        }
                        if let Some(pk) = &container_key {
                            self.parent_mux.unsubscribe(pk, session_id);
                        }
                        registration.shutdown();
                        return Err(
                            format!("Too many watched repositories (max {MAX_WATCHES})").into()
                        );
                    }
                    existing.mode = existing.mode.add_tab();
                    raced_promote_id = Some(existing.id);
                } else if mode.has_scan() {
                    existing.mode = existing.mode.add_scan();
                }
                false
            } else {
                if mode.has_tab() && tab_count >= MAX_WATCHES {
                    drop(guard);
                    if let Some(ck) = &common_key {
                        self.common_hub.unsubscribe(ck, session_id);
                    }
                    if let Some(pk) = &container_key {
                        self.parent_mux.unsubscribe(pk, session_id);
                    }
                    registration.shutdown();
                    return Err(format!("Too many watched repositories (max {MAX_WATCHES})").into());
                }
                guard.insert(
                    key.clone(),
                    DaemonSessionHandle {
                        id: session_id,
                        mode,
                        aliases,
                        filter: Some(Arc::clone(&filter)),
                        registration: Some(Arc::clone(&registration)),
                        retired: Some(retired),
                        common_key: common_key.clone(),
                        container_key: container_key.clone(),
                        #[cfg(test)]
                        inbox: Some(Arc::clone(&inbox)),
                    },
                );
                true
            }
        };

        if !inserted {
            if let Some(ck) = &common_key {
                self.common_hub.unsubscribe(ck, session_id);
            }
            if let Some(pk) = &container_key {
                self.parent_mux.unsubscribe(pk, session_id);
            }
            registration.shutdown();
            if let (Some(existing_id), Some(on_change_cb), Some(on_gone_cb)) =
                (raced_promote_id, on_change, on_gone)
            {
                let _ = scheduler_tx.send(DaemonMsg::PromoteToTab {
                    id: existing_id,
                    on_change: on_change_cb,
                    on_gone: on_gone_cb,
                });
            }
            return Ok(key);
        }

        let payload = Box::new(AddSessionPayload {
            id: session_id,
            key: key.clone(),
            git_dir,
            internal_roots,
            common_key,
            mode,
            filter,
            registration,
            inbox,
            on_change,
            on_gone,
        });
        if scheduler_tx.send(DaemonMsg::AddSession(payload)).is_err() {
            // Scheduler died unexpectedly: clean up.
            let removed = lock_or_recover(&self.sessions).remove(&key);
            if let Some(handle) = removed {
                let _ = self.retire_handles(vec![handle]);
            }
            return Err("Watcher scheduler is unavailable".into());
        }

        Ok(key)
    }

    /// Unwatches a tab watch on `repo_path`. If the session is `Both`, demotes
    /// it to `Scan` in-place (detaching UI callbacks). If it is `Tab`-only (or
    /// a reserved test slot), removes and retires it.
    pub(crate) fn unwatch_tab(&self, repo_path: String) -> Result<(), String> {
        let keys = watch_lookup_keys(&repo_path);
        let mut to_retire = Vec::new();
        let mut demoted_ids = Vec::new();
        {
            let mut guard = lock_or_recover(&self.sessions);
            // Pass 1: exact matches against canonical / lookup keys.
            for key in keys {
                if let Some(session) = guard.get_mut(&key) {
                    match session.mode.remove_tab() {
                        Some(WatchMode::Scan) if session.mode == WatchMode::Both => {
                            session.mode = WatchMode::Scan;
                            demoted_ids.push(session.id);
                        }
                        Some(_) => {}
                        None => {
                            if let Some(removed) = guard.remove(&key) {
                                to_retire.push(removed);
                            }
                        }
                    }
                }
            }
            // Pass 2: post-deletion recovery using lexical normalizations and aliases.
            let lexical = lexical_normalizations(&repo_path);
            let stale: Vec<String> = guard
                .iter()
                .filter(|(key, session)| {
                    session.mode.has_tab()
                        && lexical.iter().any(|candidate| {
                            key == &candidate
                                || session.aliases.iter().any(|alias| alias == candidate)
                        })
                })
                .map(|(key, _)| key.clone())
                .collect();
            for key in stale {
                if let Some(session) = guard.get_mut(&key) {
                    match session.mode.remove_tab() {
                        Some(WatchMode::Scan) => {
                            session.mode = WatchMode::Scan;
                            demoted_ids.push(session.id);
                        }
                        Some(_) => {}
                        None => {
                            if let Some(removed) = guard.remove(&key) {
                                to_retire.push(removed);
                            }
                        }
                    }
                }
            }
        }

        if !demoted_ids.is_empty() {
            if let Some(rt) = lock_or_recover(&self.runtime).as_ref() {
                for id in demoted_ids {
                    let _ = rt.scheduler_tx.send(DaemonMsg::DemoteToScan { id });
                }
            }
        }
        self.retire_handles(to_retire)
    }

    /// Shuts down and removes every active session (both tab and scan).
    pub(crate) fn unwatch_all(&self) -> Result<(), String> {
        let retired: Vec<DaemonSessionHandle> = {
            let mut guard = lock_or_recover(&self.sessions);
            guard.drain().map(|(_, s)| s).collect()
        };
        self.retire_handles(retired)
    }

    fn retire_handles(&self, mut handles: Vec<DaemonSessionHandle>) -> Result<(), String> {
        if handles.is_empty() {
            return Ok(());
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        let scheduler_tx = lock_or_recover(&self.runtime)
            .as_ref()
            .map(|rt| rt.scheduler_tx.clone());

        let mut acks = Vec::new();
        for handle in &handles {
            if let Some(filter) = &handle.filter {
                filter.skip().end();
            }
            if let Some(ck) = &handle.common_key {
                self.common_hub.unsubscribe(ck, handle.id);
            }
            if let Some(pk) = &handle.container_key {
                self.parent_mux.unsubscribe(pk, handle.id);
            }
            if let Some(tx) = &scheduler_tx {
                let (ack_tx, ack_rx) = channel();
                if tx
                    .send(DaemonMsg::RemoveSession {
                        id: handle.id,
                        ack: Some(ack_tx),
                    })
                    .is_ok()
                {
                    acks.push(ack_rx);
                }
            }
        }

        let mut errors = Vec::new();
        for handle in &mut handles {
            if let Some(reg) = &handle.registration {
                if reg.shutdown() {
                    if let Some(retired) = handle.retired.take() {
                        let budget = deadline.saturating_duration_since(Instant::now());
                        match retired.recv_timeout(budget) {
                            Err(RecvTimeoutError::Disconnected) => {}
                            _ => errors.push(
                                "Filesystem watcher did not release its native resources within 3 seconds"
                                    .to_string(),
                            ),
                        }
                    }
                }
            }
        }
        for ack in acks {
            let budget = deadline.saturating_duration_since(Instant::now());
            let _ = ack.recv_timeout(budget);
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("; "))
        }
    }

    // ---- Queries & diagnostics --------------------------------------------

    pub(crate) fn filter_for(&self, key: &str) -> Option<Arc<EventFilter>> {
        let guard = lock_or_recover(&self.sessions);
        guard.get(key)?.filter.clone()
    }

    pub(crate) fn watched_roots(&self) -> Vec<String> {
        let guard = lock_or_recover(&self.sessions);
        let mut keys: Vec<String> = guard.keys().cloned().collect();
        keys.sort();
        keys
    }

    pub(crate) fn scan_watched_roots(&self) -> Vec<String> {
        let guard = lock_or_recover(&self.sessions);
        let mut keys: Vec<String> = guard
            .iter()
            .filter(|(_, s)| s.mode.has_scan())
            .map(|(k, _)| k.clone())
            .collect();
        keys.sort();
        keys
    }

    pub(crate) fn has_tab_watch(&self, key: &str) -> bool {
        let guard = lock_or_recover(&self.sessions);
        guard.get(key).is_some_and(|s| s.mode.has_tab())
    }

    pub(crate) fn diagnostics(&self) -> Vec<RepoWatchDiagnostic> {
        let guard = lock_or_recover(&self.sessions);
        let mut out: Vec<RepoWatchDiagnostic> = guard
            .iter()
            .map(|(path, session)| RepoWatchDiagnostic {
                path: path.clone(),
                degraded: session
                    .registration
                    .as_ref()
                    .and_then(|reg| reg.degradation()),
            })
            .collect();
        out.sort_by(|a, b| a.path.cmp(&b.path));
        out
    }

    // ---- Test helpers -----------------------------------------------------

    #[cfg(test)]
    pub(crate) fn begin_watch_slot(&self, key: &str) -> Result<bool, String> {
        let mut guard = lock_or_recover(&self.sessions);
        if guard.contains_key(key) {
            return Ok(false);
        }
        let tab_count = guard.values().filter(|s| s.mode.has_tab()).count();
        if tab_count >= MAX_WATCHES {
            return Err(format!("Too many watched repositories (max {MAX_WATCHES})"));
        }
        let id = self.alloc_id();
        guard.insert(
            key.to_string(),
            DaemonSessionHandle {
                id,
                mode: WatchMode::Tab,
                aliases: vec![key.to_string()],
                filter: None,
                registration: None,
                retired: None,
                common_key: None,
                container_key: None,
                inbox: None,
            },
        );
        Ok(true)
    }

    #[cfg(test)]
    pub(crate) fn watch_count(&self) -> usize {
        lock_or_recover(&self.sessions).len()
    }

    #[cfg(test)]
    pub(crate) fn is_watching(&self, key: &str) -> bool {
        lock_or_recover(&self.sessions).contains_key(key)
    }

    #[cfg(test)]
    pub(crate) fn mode_of(&self, key: &str) -> Option<WatchMode> {
        lock_or_recover(&self.sessions).get(key).map(|s| s.mode)
    }

    #[cfg(test)]
    pub(crate) fn registration_of(&self, key: &str) -> Option<Arc<Registration>> {
        lock_or_recover(&self.sessions)
            .get(key)
            .and_then(|s| s.registration.clone())
    }

    #[cfg(test)]
    pub(crate) fn inbox_of(&self, key: &str) -> Option<Arc<SessionInbox>> {
        lock_or_recover(&self.sessions)
            .get(key)
            .and_then(|s| s.inbox.clone())
    }

    #[cfg(test)]
    pub(crate) fn common_hub(&self) -> &CommonDirHub {
        &self.common_hub
    }

    #[cfg(test)]
    pub(crate) fn insert_test_filter_slot(&self, key: &str, filter: Arc<EventFilter>) {
        let mut guard = lock_or_recover(&self.sessions);
        let id = self.alloc_id();
        guard.insert(
            key.to_string(),
            DaemonSessionHandle {
                id,
                mode: WatchMode::Tab,
                aliases: vec![key.to_string()],
                filter: Some(filter),
                registration: None,
                retired: None,
                common_key: None,
                container_key: None,
                inbox: None,
            },
        );
    }

    #[cfg(test)]
    pub(crate) fn daemon_thread_count(&self) -> usize {
        let guard = lock_or_recover(&self.runtime);
        match guard.as_ref() {
            None => 0,
            Some(rt) => {
                let sched = usize::from(rt.scheduler_handle.is_some());
                let workers = rt.worker_handles.len();
                #[cfg(target_os = "macos")]
                let anc = usize::from(self.ancestors.get().is_some());
                #[cfg(not(target_os = "macos"))]
                let anc = 0;
                sched + workers + anc
            }
        }
    }
}

impl Drop for WatcherDaemon {
    fn drop(&mut self) {
        let _ = self.unwatch_all();
        self.common_hub.shutdown_all();
        self.parent_mux.shutdown_all();
        let rt = lock_or_recover(&self.runtime).take();
        if let Some(mut rt) = rt {
            let _ = rt.scheduler_tx.send(DaemonMsg::Shutdown);
            drop(rt.worker_tx.take());
            if let Some(handle) = rt.scheduler_handle.take() {
                if handle.thread().id() != std::thread::current().id() {
                    let _ = handle.join();
                }
            }
            for handle in rt.worker_handles {
                if handle.thread().id() != std::thread::current().id() {
                    let _ = handle.join();
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Bounded worker pool
// ---------------------------------------------------------------------------

fn run_worker_thread(rx: Arc<Mutex<Receiver<WorkerJob>>>, scheduler_tx: SyncSender<DaemonMsg>) {
    loop {
        let job = {
            let guard = lock_or_recover(&rx);
            match guard.recv() {
                Ok(job) => job,
                Err(_) => return,
            }
        };
        let session_id = job.session_id();
        let outcome = catch_unwind(AssertUnwindSafe(move || execute_worker_job(job)));
        match outcome {
            Ok(Some(result)) => {
                let _ = scheduler_tx.send(DaemonMsg::WorkerResult(result));
            }
            Ok(None) => {}
            Err(panic) => {
                crate::supervisor::note_stopped("watcher worker", &*panic);
                let detail = panic_payload_text(&*panic);
                log::error!(
                    target: "watcher",
                    "watcher worker PANICKED for session {:?}: {detail}; reaping session",
                    session_id
                );
                let _ = scheduler_tx.send(DaemonMsg::WorkerResult(WorkerResult::Panicked {
                    session_id,
                    detail,
                }));
            }
        }
    }
}

impl WorkerJob {
    fn session_id(&self) -> SessionId {
        match self {
            WorkerJob::LoadRules { session_id, .. }
            | WorkerJob::Revalidate { session_id, .. }
            | WorkerJob::RunPending { session_id, .. }
            | WorkerJob::CheckLiveness { session_id, .. }
            | WorkerJob::VerifyAndEmit { session_id, .. }
            | WorkerJob::EmitGone { session_id, .. } => *session_id,
        }
    }
}

fn execute_worker_job(job: WorkerJob) -> Option<WorkerResult> {
    match job {
        WorkerJob::LoadRules {
            session_id,
            root,
            filter,
            registration,
        } => {
            let loaded = Arc::new(IgnoreRules::load(&root));
            filter.publish_rules(Arc::clone(&loaded));
            registration.apply_rules(&loaded);
            Some(WorkerResult::RulesLoaded {
                session_id,
                rules: loaded,
            })
        }
        WorkerJob::Revalidate {
            session_id,
            registration,
        } => {
            registration.revalidate();
            Some(WorkerResult::RevalidateDone { session_id })
        }
        WorkerJob::RunPending {
            session_id,
            registration,
        } => {
            registration.run_pending();
            Some(WorkerResult::RunPendingDone { session_id })
        }
        WorkerJob::CheckLiveness {
            session_id,
            git_dir,
        } => Some(WorkerResult::Liveness {
            session_id,
            alive: git_dir.exists(),
        }),
        WorkerJob::VerifyAndEmit {
            session_id,
            git_dir,
            payload,
            on_change,
        } => {
            if !git_dir.exists() {
                return Some(WorkerResult::EmitDone {
                    session_id,
                    alive: false,
                });
            }
            let cb = lock_or_recover(&on_change);
            (cb)(payload);
            Some(WorkerResult::EmitDone {
                session_id,
                alive: true,
            })
        }
        WorkerJob::EmitGone {
            payload, on_gone, ..
        } => {
            on_gone(payload);
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Event-driven multiplexed debounce scheduler
// ---------------------------------------------------------------------------

struct ScheduledSession {
    #[allow(dead_code)]
    id: SessionId,
    key: String,
    git_dir: PathBuf,
    internal_roots: Vec<PathBuf>,
    common_key: Option<PathBuf>,
    mode: WatchMode,
    filter: Arc<EventFilter>,
    registration: Arc<Registration>,
    inbox: Arc<SessionInbox>,
    on_change: Option<ChangeCallback>,
    on_gone: Option<GoneCallback>,

    // Debounce & coalesce state
    pending: bool,
    last_event: Instant,
    first_pending: Option<Instant>,
    last_scan: Option<Instant>,
    change: ChangeAccumulator,

    // Rules & narrowing state
    rules: Arc<IgnoreRules>,
    last_rules_load: Instant,
    reload_wanted: bool,
    revalidate_wanted: bool,
    last_revalidate: Option<Instant>,

    // Liveness state
    dead_misses: u32,
    last_liveness_at: Instant,
    next_liveness_at: Instant,
    liveness_recheck_wanted: bool,

    // Per-session in-flight worker job guards (prevent queue flooding)
    rules_in_flight: bool,
    revalidate_in_flight: bool,
    pending_in_flight: bool,
    liveness_in_flight: bool,
    emit_in_flight: bool,

    // Monotonic timer generation for lazy heap invalidation
    timer_gen: u64,
}

impl ScheduledSession {
    fn from_add(add: AddSessionPayload, now: Instant) -> (Self, bool) {
        let initial_rules = add.registration.take_initial_rules();
        let needs_initial_load = initial_rules.is_none();
        let rules = initial_rules.unwrap_or_else(|| Arc::new(IgnoreRules::builtin()));
        let session = Self {
            id: add.id,
            key: add.key,
            git_dir: add.git_dir,
            internal_roots: add.internal_roots,
            common_key: add.common_key,
            mode: add.mode,
            filter: add.filter,
            registration: add.registration,
            inbox: add.inbox,
            on_change: add.on_change,
            on_gone: add.on_gone,
            pending: false,
            last_event: now,
            first_pending: None,
            last_scan: None,
            change: ChangeAccumulator::default(),
            rules,
            last_rules_load: now,
            reload_wanted: false,
            revalidate_wanted: false,
            last_revalidate: None,
            dead_misses: 0,
            last_liveness_at: now,
            next_liveness_at: now + IDLE_HEARTBEAT,
            liveness_recheck_wanted: false,
            rules_in_flight: false,
            revalidate_in_flight: false,
            pending_in_flight: false,
            liveness_in_flight: false,
            emit_in_flight: false,
            timer_gen: 0,
        };
        (session, needs_initial_load)
    }

    fn next_deadline(&self, now: Instant) -> Instant {
        let wait = next_wait(&WaitPlan {
            now,
            pending: self.pending,
            last_event: self.last_event,
            first_pending: self.first_pending,
            last_scan: self.last_scan,
            dead_misses: self.dead_misses,
            rules_retry_at: [
                (!self.rules_in_flight)
                    .then(|| rules_retry_at(&self.rules, self.last_rules_load))
                    .flatten(),
                (self.reload_wanted && !self.rules_in_flight)
                    .then(|| self.last_rules_load + SCAN_COALESCE),
                (self.revalidate_wanted && !self.revalidate_in_flight)
                    .then(|| self.last_revalidate.map_or(now, |at| at + SCAN_COALESCE)),
                (!self.pending_in_flight)
                    .then(|| self.registration.pending_at())
                    .flatten(),
            ]
            .into_iter()
            .flatten()
            .min(),
        });
        let base = now + wait;
        base.min(self.next_liveness_at)
    }
}

struct Scheduler {
    sessions: HashMap<SessionId, ScheduledSession>,
    timers: BinaryHeap<Reverse<(Instant, u64, SessionId)>>,
    worker_tx: SyncSender<WorkerJob>,
    registry: Arc<Mutex<HashMap<String, DaemonSessionHandle>>>,
    common_hub: Arc<CommonDirHub>,
    parent_mux: Arc<ParentStreamMux>,
}

impl Scheduler {
    fn schedule_timer(&mut self, id: SessionId, now: Instant) {
        if let Some(session) = self.sessions.get_mut(&id) {
            session.timer_gen = session.timer_gen.wrapping_add(1);
            let deadline = session.next_deadline(now);
            self.timers.push(Reverse((deadline, session.timer_gen, id)));
        }
    }

    fn next_sleep(&mut self, now: Instant) -> Option<Duration> {
        while let Some(&Reverse((deadline, gen, id))) = self.timers.peek() {
            let valid = self.sessions.get(&id).is_some_and(|s| s.timer_gen == gen);
            if !valid {
                self.timers.pop();
                continue;
            }
            return Some(deadline.saturating_duration_since(now));
        }
        None
    }

    fn pop_due_sessions(&mut self, now: Instant) -> Vec<SessionId> {
        let mut due = Vec::new();
        while let Some(&Reverse((deadline, gen, id))) = self.timers.peek() {
            if deadline > now {
                break;
            }
            self.timers.pop();
            if self.sessions.get(&id).is_some_and(|s| s.timer_gen == gen) {
                due.push(id);
            }
        }
        due
    }

    fn try_dispatch_worker(&self, job: WorkerJob) -> bool {
        self.worker_tx.try_send(job).is_ok()
    }

    fn handle_msg(&mut self, msg: DaemonMsg, now: Instant) -> bool {
        match msg {
            DaemonMsg::Shutdown => return false,
            DaemonMsg::AddSession(add) => {
                let id = add.id;
                let (mut session, needs_load) = ScheduledSession::from_add(*add, now);
                if needs_load {
                    let job = WorkerJob::LoadRules {
                        session_id: id,
                        root: PathBuf::from(&session.key),
                        filter: Arc::clone(&session.filter),
                        registration: Arc::clone(&session.registration),
                    };
                    if self.try_dispatch_worker(job) {
                        session.rules_in_flight = true;
                    } else {
                        session.reload_wanted = true;
                    }
                }
                self.sessions.insert(id, session);
                // Drain any events that arrived between native watcher startup
                // and `AddSession` reaching the scheduler; otherwise a prior
                // `SessionReady(id)` dropped before insertion would leave
                // `inbox.notified == true` permanently.
                self.run_isolated(id, |this, id| this.process_session_events(id, now));
            }
            DaemonMsg::PromoteToTab {
                id,
                on_change,
                on_gone,
            } => {
                if let Some(session) = self.sessions.get_mut(&id) {
                    session.mode = session.mode.add_tab();
                    session.on_change = Some(on_change);
                    session.on_gone = Some(on_gone);
                }
            }
            DaemonMsg::DemoteToScan { id } => {
                if let Some(session) = self.sessions.get_mut(&id) {
                    session.mode = WatchMode::Scan;
                    session.on_change = None;
                    session.on_gone = None;
                }
            }
            DaemonMsg::RemoveSession { id, ack } => {
                self.sessions.remove(&id);
                if let Some(ack) = ack {
                    let _ = ack.send(());
                }
            }
            DaemonMsg::SessionReady(id) => {
                self.run_isolated(id, |this, id| this.process_session_events(id, now));
            }
            DaemonMsg::WorkerResult(result) => {
                let id = result.session_id();
                self.run_isolated(id, |this, _| this.handle_worker_result(result, now));
            }
        }
        true
    }

    fn run_isolated(&mut self, id: SessionId, f: impl FnOnce(&mut Self, SessionId)) {
        let res = catch_unwind(AssertUnwindSafe(|| f(self, id)));
        if let Err(panic) = res {
            crate::supervisor::note_stopped("watcher scheduler", &*panic);
            let detail = panic_payload_text(&*panic);
            log::error!(
                target: "watcher",
                "watcher scheduler PANICKED for session {:?}: {detail}; reaping session",
                id
            );
            self.reap_session(id, false);
        }
    }

    fn process_session_events(&mut self, id: SessionId, now: Instant) {
        let Some(session) = self.sessions.get_mut(&id) else {
            return;
        };
        let (batch, has_more) = session.inbox.drain_batch(MAX_EVENTS_PER_TURN);
        let overflowed = session.inbox.take_overflow();

        if overflowed {
            session.change.kind(ChangeKind::Unknown);
            if !session.pending {
                session.first_pending = Some(now);
            }
            session.pending = true;
            session.last_event = now;
        }

        if !batch.is_empty() {
            let worktree = Path::new(&session.key);
            let worktree_canonical = worktree.canonicalize().ok();
            let own_head = session.git_dir.join("HEAD");
            let own_head_canonical = session.git_dir.canonicalize().ok().map(|p| p.join("HEAD"));
            let mut significant = false;
            let mut touched_own_head = false;
            let mut urgent_liveness = false;
            for item in batch {
                match item {
                    Ok(event) => {
                        if matches!(
                            event.kind,
                            notify::EventKind::Remove(_)
                                | notify::EventKind::Modify(notify::event::ModifyKind::Name(_))
                        ) {
                            urgent_liveness = true;
                        }
                        if session.common_key.is_some()
                            && !matches!(event.kind, notify::EventKind::Access(_))
                            && event.paths.iter().any(|p| {
                                p == &own_head
                                    || own_head_canonical.as_ref().is_some_and(|ch| p == ch)
                            })
                        {
                            touched_own_head = true;
                        }
                        session.reload_wanted |= event_may_change_ignore_rules(
                            &event,
                            &session.internal_roots,
                            session.filter.recursive(),
                        );
                        session.revalidate_wanted |=
                            event_writes_own_index(&event, &session.internal_roots)
                                && session.registration.has_exclusions();
                        significant |= record_event_signal(
                            &event,
                            &session.internal_roots,
                            worktree,
                            worktree_canonical.as_deref(),
                            &session.rules,
                            &mut session.change,
                        );
                    }
                    Err(err) => {
                        urgent_liveness = true;
                        if is_inotify_watch_limit_error(&err) {
                            session
                                .registration
                                .note_inotify_limit(false, &err.to_string());
                        }
                        session.change.kind(ChangeKind::Unknown);
                        significant = true;
                    }
                }
            }
            if touched_own_head {
                if let Some(ck) = &session.common_key {
                    self.common_hub.refresh_head(ck, id);
                }
            }
            if significant {
                if !session.pending {
                    session.first_pending = Some(now);
                }
                session.pending = true;
                session.last_event = now;
            }
            // Directory remove/rename or backend errors must always prompt an
            // immediate worker-pool liveness check (even if a check just ran or
            // is in flight). Other events prompt a check at most once per
            // `DEAD_RECHECK`.
            if urgent_liveness {
                if session.liveness_in_flight {
                    session.liveness_recheck_wanted = true;
                } else {
                    session.next_liveness_at = session.next_liveness_at.min(now);
                }
            } else if session.dead_misses == 0
                && now.saturating_duration_since(session.last_liveness_at) >= DEAD_RECHECK
            {
                session.next_liveness_at = session.next_liveness_at.min(now);
            }
        }

        self.tick_session(id, now, has_more);
    }

    fn process_due_session(&mut self, id: SessionId, now: Instant) {
        self.tick_session(id, now, false);
    }

    fn tick_session(&mut self, id: SessionId, now: Instant, has_more_events: bool) {
        let mut jobs: Vec<WorkerJob> = Vec::new();
        {
            let Some(session) = self.sessions.get_mut(&id) else {
                return;
            };

            if session.inbox.take_overflow() {
                session.change.kind(ChangeKind::Unknown);
                if !session.pending {
                    session.first_pending = Some(now);
                }
                session.pending = true;
                session.last_event = now;
            }

            // Offload liveness check on heartbeat / dead-recheck schedule.
            if !session.liveness_in_flight && now >= session.next_liveness_at {
                session.liveness_in_flight = true;
                jobs.push(WorkerJob::CheckLiveness {
                    session_id: id,
                    git_dir: session.git_dir.clone(),
                });
            }

            // Offload ignore-rules reload when due.
            if !session.rules_in_flight
                && rules_due(
                    &session.rules,
                    session.last_rules_load,
                    now,
                    session.reload_wanted,
                )
            {
                session.rules_in_flight = true;
                session.reload_wanted = false;
                jobs.push(WorkerJob::LoadRules {
                    session_id: id,
                    root: PathBuf::from(&session.key),
                    filter: Arc::clone(&session.filter),
                    registration: Arc::clone(&session.registration),
                });
            }

            // Offload narrowed-scope revalidation after own index writes.
            if !session.revalidate_in_flight
                && session.revalidate_wanted
                && session
                    .last_revalidate
                    .is_none_or(|at| now.saturating_duration_since(at) >= SCAN_COALESCE)
            {
                session.revalidate_in_flight = true;
                session.revalidate_wanted = false;
                session.last_revalidate = Some(now);
                jobs.push(WorkerJob::Revalidate {
                    session_id: id,
                    registration: Arc::clone(&session.registration),
                });
            }

            // Offload held-back re-registration whose rate-limit window opened.
            if !session.pending_in_flight
                && session
                    .registration
                    .pending_at()
                    .is_some_and(|at| now >= at)
            {
                session.pending_in_flight = true;
                jobs.push(WorkerJob::RunPending {
                    session_id: id,
                    registration: Arc::clone(&session.registration),
                });
            }

            // Emit debounced change when due.
            if !session.emit_in_flight
                && scan_is_due(
                    session.pending,
                    session.last_event,
                    session.first_pending,
                    session.last_scan,
                    now,
                )
            {
                let payload = RepoChangedPayload {
                    path: session.key.clone(),
                    change: session.change.take(),
                };
                session.pending = false;
                session.first_pending = None;
                session.last_scan = Some(now);
                if session.mode.has_tab() {
                    if let Some(on_change) = session.on_change.clone() {
                        session.emit_in_flight = true;
                        jobs.push(WorkerJob::VerifyAndEmit {
                            session_id: id,
                            git_dir: session.git_dir.clone(),
                            payload,
                            on_change,
                        });
                    }
                }
            }
        }

        for job in jobs {
            if let Err(std::sync::mpsc::TrySendError::Full(rejected)) = self.worker_tx.try_send(job)
            {
                // Bounded worker queue is full: clear ONLY the rejected job's
                // in-flight flag (and restore pending work) so it retries on
                // the next tick without corrupting other in-flight jobs.
                let sid = rejected.session_id();
                if let Some(session) = self.sessions.get_mut(&sid) {
                    match rejected {
                        WorkerJob::LoadRules { .. } => {
                            session.rules_in_flight = false;
                            session.reload_wanted = true;
                        }
                        WorkerJob::Revalidate { .. } => {
                            session.revalidate_in_flight = false;
                            session.revalidate_wanted = true;
                        }
                        WorkerJob::RunPending { .. } => {
                            session.pending_in_flight = false;
                        }
                        WorkerJob::CheckLiveness { .. } => {
                            session.liveness_in_flight = false;
                        }
                        WorkerJob::VerifyAndEmit { payload, .. } => {
                            session.emit_in_flight = false;
                            for kind in payload.change.kinds {
                                session.change.kind(kind);
                            }
                            session.pending = true;
                            if session.first_pending.is_none() {
                                session.first_pending = Some(now);
                            }
                        }
                        WorkerJob::EmitGone { .. } => {}
                    }
                }
            }
        }

        if has_more_events {
            // Re-arm immediate processing on the next turn without starving
            // other sessions that may also be ready.
            if let Some(session) = self.sessions.get_mut(&id) {
                session.timer_gen = session.timer_gen.wrapping_add(1);
                self.timers.push(Reverse((now, session.timer_gen, id)));
            }
        } else {
            self.schedule_timer(id, now);
        }
    }

    fn handle_worker_result(&mut self, result: WorkerResult, now: Instant) {
        match result {
            WorkerResult::RulesLoaded { session_id, rules } => {
                if let Some(session) = self.sessions.get_mut(&session_id) {
                    session.rules = rules;
                    session.last_rules_load = now;
                    session.rules_in_flight = false;
                }
                self.schedule_timer(session_id, now);
            }
            WorkerResult::RevalidateDone { session_id } => {
                if let Some(session) = self.sessions.get_mut(&session_id) {
                    session.revalidate_in_flight = false;
                }
                self.schedule_timer(session_id, now);
            }
            WorkerResult::RunPendingDone { session_id } => {
                if let Some(session) = self.sessions.get_mut(&session_id) {
                    session.pending_in_flight = false;
                }
                self.schedule_timer(session_id, now);
            }
            WorkerResult::Liveness { session_id, alive } => {
                let mut dead = false;
                if let Some(session) = self.sessions.get_mut(&session_id) {
                    session.liveness_in_flight = false;
                    session.last_liveness_at = now;
                    if alive {
                        session.dead_misses = 0;
                        if session.liveness_recheck_wanted {
                            session.liveness_recheck_wanted = false;
                            session.next_liveness_at = now + DEAD_RECHECK;
                        } else {
                            session.next_liveness_at = now + IDLE_HEARTBEAT;
                        }
                    } else {
                        session.liveness_recheck_wanted = false;
                        session.dead_misses += 1;
                        if session.dead_misses >= DEAD_MISSES {
                            dead = true;
                        } else {
                            session.next_liveness_at = now + DEAD_RECHECK;
                        }
                    }
                }
                if dead {
                    self.reap_session(session_id, true);
                } else {
                    self.schedule_timer(session_id, now);
                }
            }
            WorkerResult::EmitDone { session_id, alive } => {
                if let Some(session) = self.sessions.get_mut(&session_id) {
                    session.emit_in_flight = false;
                }
                if !alive {
                    self.reap_session(session_id, true);
                } else {
                    self.schedule_timer(session_id, now);
                }
            }
            WorkerResult::Panicked { session_id, detail } => {
                log::warn!(
                    target: "watcher",
                    "reaping session {:?} after worker panic: {detail}",
                    session_id
                );
                self.reap_session(session_id, false);
            }
        }
    }

    fn reap_session(&mut self, id: SessionId, notify_gone: bool) {
        let Some(mut session) = self.sessions.remove(&id) else {
            return;
        };
        session.filter.skip().end();
        if let Some(ck) = &session.common_key {
            self.common_hub.unsubscribe(ck, id);
        }
        // Remove from daemon registry only if it is still this exact session.
        let removed_handle = {
            let mut guard = lock_or_recover(&self.registry);
            if guard.get(&session.key).is_some_and(|h| h.id == id) {
                guard.remove(&session.key)
            } else {
                None
            }
        };
        if let Some(handle) = removed_handle {
            if let Some(pk) = &handle.container_key {
                self.parent_mux.unsubscribe(pk, id);
            }
        }
        session.registration.shutdown();

        if notify_gone {
            log::info!(
                target: "watcher",
                "watch on {} ended: repository disappeared",
                session.key
            );
            if let Some(on_gone) = session.on_gone.take() {
                let _ = self.try_dispatch_worker(WorkerJob::EmitGone {
                    session_id: id,
                    payload: RepoGonePayload { path: session.key },
                    on_gone,
                });
            }
        }
    }
}

impl WorkerResult {
    fn session_id(&self) -> SessionId {
        match self {
            WorkerResult::RulesLoaded { session_id, .. }
            | WorkerResult::RevalidateDone { session_id }
            | WorkerResult::RunPendingDone { session_id }
            | WorkerResult::Liveness { session_id, .. }
            | WorkerResult::EmitDone { session_id, .. }
            | WorkerResult::Panicked { session_id, .. } => *session_id,
        }
    }
}

fn run_scheduler_thread(
    rx: Receiver<DaemonMsg>,
    worker_tx: SyncSender<WorkerJob>,
    registry: Arc<Mutex<HashMap<String, DaemonSessionHandle>>>,
    common_hub: Arc<CommonDirHub>,
    parent_mux: Arc<ParentStreamMux>,
) {
    let mut scheduler = Scheduler {
        sessions: HashMap::new(),
        timers: BinaryHeap::new(),
        worker_tx,
        registry,
        common_hub,
        parent_mux,
    };

    loop {
        let now = Instant::now();
        let sleep = scheduler.next_sleep(now);
        let msg = match sleep {
            Some(wait) => match rx.recv_timeout(wait) {
                Ok(msg) => Some(msg),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return,
            },
            None => match rx.recv() {
                Ok(msg) => Some(msg),
                Err(_) => return,
            },
        };

        let now = Instant::now();
        if let Some(msg) = msg {
            if !scheduler.handle_msg(msg, now) {
                return;
            }
            // Drain any other queued messages before checking timers.
            while let Ok(next) = rx.try_recv() {
                if !scheduler.handle_msg(next, Instant::now()) {
                    return;
                }
            }
        }

        let now = Instant::now();
        let due = scheduler.pop_due_sessions(now);
        for id in due {
            scheduler.run_isolated(id, |this, id| this.process_due_session(id, now));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{DataChange, ModifyKind};
    use notify::EventKind;
    use std::process::Command;
    use std::sync::atomic::AtomicUsize;

    fn run_git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        run_git(dir, &["init", "-b", "main"]);
        run_git(dir, &["config", "user.email", "test@example.com"]);
        run_git(dir, &["config", "user.name", "Test"]);
        std::fs::write(dir.join("README.md"), "hello\n").unwrap();
        run_git(dir, &["add", "README.md"]);
        run_git(dir, &["commit", "-m", "initial"]);
    }

    #[test]
    fn daemon_thread_count_stays_bounded_under_ten_across_many_sessions() {
        let daemon = WatcherDaemon::new();
        let temp = tempfile::TempDir::new().unwrap();
        let main = temp.path().join("main");
        init_repo(&main);

        // Start 1 main repo + 9 linked worktrees (mix of Tab and Scan).
        daemon
            .start_tab_watch(main.to_string_lossy().into_owned(), None, |_| {}, |_| {})
            .unwrap();
        for idx in 0..9 {
            let wt = temp.path().join(format!("wt-{idx}"));
            let branch = format!("branch-{idx}");
            run_git(
                &main,
                &["worktree", "add", "-b", &branch, wt.to_str().unwrap()],
            );
            if idx % 2 == 0 {
                daemon
                    .start_tab_watch(wt.to_string_lossy().into_owned(), None, |_| {}, |_| {})
                    .unwrap();
            } else {
                daemon
                    .start_scan_watch(wt.to_string_lossy().into_owned())
                    .unwrap();
            }
        }

        assert_eq!(daemon.watch_count(), 10);
        let threads = daemon.daemon_thread_count();
        assert!(
            threads > 0 && threads < 10,
            "daemon thread count must stay strictly under 10, got {threads}"
        );
        // All 10 worktrees share ONE CommonDirHub stream for the single `.git` common_dir.
        assert_eq!(
            daemon.common_hub().family_count(),
            1,
            "all worktrees in one repo family must share a single CommonDirHub stream"
        );
        assert_eq!(daemon.common_hub().subscriber_count(&main.join(".git")), 10);

        daemon.unwatch_all().unwrap();
        assert_eq!(daemon.common_hub().family_count(), 0);
    }

    #[test]
    fn scan_to_tab_promotion_is_in_place_with_zero_reregistrations_and_preserves_poll_skip() {
        let daemon = WatcherDaemon::new();
        let temp = tempfile::TempDir::new().unwrap();
        let repo = temp.path().join("repo");
        init_repo(&repo);

        let key = daemon
            .start_scan_watch(repo.to_string_lossy().into_owned())
            .unwrap();
        assert_eq!(daemon.mode_of(&key), Some(WatchMode::Scan));
        let filter_before = daemon.filter_for(&key).expect("filter");
        let reg_before = daemon.registration_of(&key).expect("registration");
        let rereg_before = reg_before.reregistrations();
        let epoch_before = filter_before.skip().epoch_now();

        let (tx, rx) = channel::<RepoChangedPayload>();
        let promoted_key = daemon
            .start_tab_watch(
                repo.to_string_lossy().into_owned(),
                None,
                move |payload| {
                    let _ = tx.send(payload);
                },
                |_| {},
            )
            .unwrap();
        assert_eq!(promoted_key, key);
        assert_eq!(daemon.mode_of(&key), Some(WatchMode::Both));

        let filter_after = daemon.filter_for(&key).expect("filter after");
        let reg_after = daemon.registration_of(&key).expect("registration after");
        assert!(
            Arc::ptr_eq(&filter_before, &filter_after),
            "promotion must reuse the exact same EventFilter / PollSkip"
        );
        assert!(
            Arc::ptr_eq(&reg_before, &reg_after),
            "promotion must reuse the exact same Registration without teardown"
        );
        assert_eq!(
            reg_after.reregistrations(),
            rereg_before,
            "promotion must perform zero stream re-registrations"
        );
        assert_eq!(
            filter_after.skip().epoch_now(),
            epoch_before,
            "promotion must preserve PollSkip epoch"
        );

        // Inject an event into the promoted session's inbox and verify UI callback fires.
        let inbox = daemon.inbox_of(&key).expect("inbox");
        inbox.push(Ok(Event::new(EventKind::Modify(ModifyKind::Data(
            DataChange::Content,
        )))
        .add_path(PathBuf::from(&key).join("README.md"))));
        let payload = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("promoted tab session must deliver change callbacks");
        assert_eq!(payload.path, key);

        // Demoting the tab watch returns the session to Scan without tearing down the stream.
        daemon.unwatch_tab(key.clone()).unwrap();
        assert_eq!(daemon.mode_of(&key), Some(WatchMode::Scan));
        assert!(Arc::ptr_eq(
            &reg_before,
            &daemon.registration_of(&key).expect("still watched")
        ));

        daemon.stop_scan_watch(&key).unwrap();
        assert!(!daemon.is_watching(&key));
    }

    #[test]
    fn storm_in_one_worktree_does_not_starve_unrelated_worktree() {
        let daemon = WatcherDaemon::new();
        let temp = tempfile::TempDir::new().unwrap();
        let repo_a = temp.path().join("repo-a");
        let repo_b = temp.path().join("repo-b");
        init_repo(&repo_a);
        init_repo(&repo_b);

        let a_hits = Arc::new(AtomicUsize::new(0));
        let a_hits_cb = Arc::clone(&a_hits);
        let key_a = daemon
            .start_tab_watch(
                repo_a.to_string_lossy().into_owned(),
                None,
                move |_| {
                    a_hits_cb.fetch_add(1, Ordering::SeqCst);
                },
                |_| {},
            )
            .unwrap();

        let (tx_b, rx_b) = channel::<RepoChangedPayload>();
        let key_b = daemon
            .start_tab_watch(
                repo_b.to_string_lossy().into_owned(),
                None,
                move |payload| {
                    let _ = tx_b.send(payload);
                },
                |_| {},
            )
            .unwrap();

        let inbox_a = daemon.inbox_of(&key_a).unwrap();
        let inbox_b = daemon.inbox_of(&key_b).unwrap();

        // Flood repo A with 50,000 events.
        let file_a = PathBuf::from(&key_a).join("README.md");
        for _ in 0..50_000 {
            inbox_a.push(Ok(Event::new(EventKind::Modify(ModifyKind::Data(
                DataChange::Content,
            )))
            .add_path(file_a.clone())));
        }

        // Send one event to unrelated repo B and measure delivery latency.
        let started = Instant::now();
        inbox_b.push(Ok(Event::new(EventKind::Modify(ModifyKind::Data(
            DataChange::Content,
        )))
        .add_path(PathBuf::from(&key_b).join("README.md"))));

        let payload_b = rx_b
            .recv_timeout(Duration::from_secs(2))
            .expect("unrelated worktree must still receive debounce delivery during storm");
        assert_eq!(payload_b.path, key_b);
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "unrelated worktree delivery was delayed too long: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn panic_in_one_session_callback_reaps_only_that_session() {
        let daemon = WatcherDaemon::new();
        let temp = tempfile::TempDir::new().unwrap();
        let repo_bad = temp.path().join("repo-bad");
        let repo_good = temp.path().join("repo-good");
        init_repo(&repo_bad);
        init_repo(&repo_good);

        let key_bad = daemon
            .start_tab_watch(
                repo_bad.to_string_lossy().into_owned(),
                None,
                |_| {
                    panic!("simulated callback panic");
                },
                |_| {},
            )
            .unwrap();

        let (tx_good, rx_good) = channel::<RepoChangedPayload>();
        let key_good = daemon
            .start_tab_watch(
                repo_good.to_string_lossy().into_owned(),
                None,
                move |payload| {
                    let _ = tx_good.send(payload);
                },
                |_| {},
            )
            .unwrap();

        // Trigger the panicking session.
        let inbox_bad = daemon.inbox_of(&key_bad).unwrap();
        inbox_bad.push(Ok(Event::new(EventKind::Modify(ModifyKind::Data(
            DataChange::Content,
        )))
        .add_path(PathBuf::from(&key_bad).join("README.md"))));

        // Wait until the bad session is reaped from the registry.
        let deadline = Instant::now() + Duration::from_secs(3);
        while daemon.is_watching(&key_bad) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !daemon.is_watching(&key_bad),
            "panicking session must be reaped"
        );
        assert!(
            daemon.is_watching(&key_good),
            "healthy sibling session must remain active"
        );

        // Verify the healthy session still delivers events normally.
        let inbox_good = daemon.inbox_of(&key_good).unwrap();
        inbox_good.push(Ok(Event::new(EventKind::Modify(ModifyKind::Data(
            DataChange::Content,
        )))
        .add_path(PathBuf::from(&key_good).join("README.md"))));
        let payload = rx_good
            .recv_timeout(Duration::from_secs(2))
            .expect("healthy sibling session must continue receiving events after panic");
        assert_eq!(payload.path, key_good);
    }

    #[test]
    fn sibling_commit_preserves_quiet_worktree_poll_skip_epoch() {
        let daemon = WatcherDaemon::new();
        let temp = tempfile::TempDir::new().unwrap();
        let main = temp.path().join("main");
        init_repo(&main);

        let wt_a = temp.path().join("wt-a");
        let wt_b = temp.path().join("wt-b");
        run_git(
            &main,
            &["worktree", "add", "-b", "feat-a", wt_a.to_str().unwrap()],
        );
        run_git(
            &main,
            &["worktree", "add", "-b", "feat-b", wt_b.to_str().unwrap()],
        );

        let key_a = daemon
            .start_tab_watch(wt_a.to_string_lossy().into_owned(), None, |_| {}, |_| {})
            .unwrap();
        let key_b = daemon
            .start_tab_watch(wt_b.to_string_lossy().into_owned(), None, |_| {}, |_| {})
            .unwrap();

        // Give native watchers a moment to settle initial registration.
        std::thread::sleep(Duration::from_millis(200));

        let filter_b = daemon.filter_for(&key_b).unwrap();
        let epoch_b_before = filter_b.skip().epoch_now();

        // Stage and commit in worktree A, plus write a turn checkpoint ref.
        std::fs::write(wt_a.join("README.md"), "updated in a\n").unwrap();
        run_git(&wt_a, &["add", "README.md"]);
        run_git(&wt_a, &["commit", "-m", "commit in a"]);
        let turn_dir = main.join(".git/refs/gitpulse/turns/session-1");
        std::fs::create_dir_all(&turn_dir).unwrap();
        std::fs::write(
            turn_dir.join("0001"),
            "0000000000000000000000000000000000000000\n",
        )
        .unwrap();

        std::thread::sleep(Duration::from_millis(300));

        assert_eq!(
            filter_b.skip().epoch_now(),
            epoch_b_before,
            "quiet sibling worktree B must preserve its PollSkip epoch across worktree A commits and turn-checkpoint writes"
        );
        assert_eq!(daemon.common_hub().family_count(), 1);
        let _ = key_a;
    }
}
