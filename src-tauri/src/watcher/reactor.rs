//! Single shared multiplexed watcher reactor for all watched repositories.
//!
//! Replaces per-repository `gitpulse-fs-watch` threads and the separate
//! `gitpulse-scan-watch` reaper thread with one shared reactor thread
//! (`gitpulse-fs-reactor`).
//!
//! # Architecture
//!
//! - **One bounded event queue** (`REACTOR_EVENT_CAPACITY`) with a per-session
//!   in-flight quota (`PER_SESSION_QUEUE_CAP`) so a file-write storm in one
//!   repository cannot fill the shared channel or starve other repositories.
//! - **Separate prioritized control queue** under the same mutex/condvar so
//!   `Register`, `Unregister`, `BackendDropped`, `WindowVisibility`, and
//!   `ScanWatchRequest` messages are never dropped or delayed by event bursts.
//! - **Priority queue timer wheel** (`BinaryHeap<Reverse<TimerEntry>>`) with
//!   lazy generation invalidation managing per-session debounce, `rules_retry_at`,
//!   `dead_misses`, scan-watch idle retirement, and a single coalesced liveness
//!   sweep armed only when the main window is visible.
//! - **Zero idle wakeups when hidden**: when `window_visible` is `false` and no
//!   debounce/retry timer is pending, the reactor sleeps in `Condvar::wait` with
//!   no timeout.
//! - **Per-session panic isolation**: every session event, timer tick, callback,
//!   and shutdown runs inside `catch_unwind`; a panicking session is reaped via
//!   `Arc::ptr_eq` without affecting any other watched repository.

use super::debouncer::{self, Registration, RepoFileWatcher};
use super::filter::EventFilter;
use super::{
    event_may_change_ignore_rules, event_writes_own_index, next_wait, panic_payload_text,
    record_event_signal, rules_due, rules_retry_at, scan_is_due, ChangeAccumulator, ChangeKind,
    IgnoreRules, RepoChangedPayload, RepoGonePayload, StopSignal, WaitPlan, WatchEndedPayload,
    WatchLoopExit, WatchSession, DEAD_RECHECK, SCAN_COALESCE,
};
use notify::Event;
use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// Shared bounded event queue capacity across all watched repositories.
pub(crate) const REACTOR_EVENT_CAPACITY: usize = 8192;

/// Maximum queued events any single session may occupy in the shared channel
/// simultaneously. Keeps a write storm in one repository from starving others
/// (`MAX_WATCHES * PER_SESSION_QUEUE_CAP` fits comfortably inside
/// `REACTOR_EVENT_CAPACITY`).
pub(crate) const PER_SESSION_QUEUE_CAP: usize = 128;

/// Maximum events drained per reactor turn before servicing timers and control
/// messages, preventing continuous churn in one repo from delaying another's
/// debounce emission.
const MAX_EVENTS_PER_TURN: usize = 256;

/// Single coalesced liveness sweep interval when the main window is visible.
pub(crate) const LIVENESS_SWEEP_INTERVAL: Duration = Duration::from_secs(30);

/// Consecutive missing `git_dir.exists()` checks before a repository is
/// declared dead (`DeadRepo`).
const DEAD_MISSES: u32 = 3;

thread_local! {
    /// True only on the shared reactor thread, so `retire_sessions` never
    /// deadlocks waiting on a retirement receipt from itself (e.g. when
    /// `scan_watch` retires an idle watch from inside the reactor).
    static IN_REACTOR_THREAD: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn is_reactor_thread() -> bool {
    IN_REACTOR_THREAD.with(Cell::get)
}

/// Whether the main application window is currently visible on screen.
/// Starts `true` because the window is created visible unless launched hidden.
static WINDOW_VISIBLE: AtomicBool = AtomicBool::new(true);

/// Monotonic session identifier generator for reactor routing.
static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);

/// Number of times the reactor's timed wait expired (used by tests to verify
/// zero timer wakeups when hidden).
static REACTOR_TIMER_WAKES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn next_session_id() -> u64 {
    NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed)
}

pub(crate) struct SessionEvent {
    pub(crate) session_id: u64,
    pub(crate) event: Result<Event, notify::Error>,
    pub(crate) queued: Arc<AtomicUsize>,
}

pub(crate) struct RegisterSessionSpec {
    pub(crate) session_id: u64,
    pub(crate) watcher: RepoFileWatcher,
    pub(crate) git_dir: PathBuf,
    pub(crate) internal_roots: Vec<PathBuf>,
    pub(crate) emit_path: String,
    pub(crate) stop: Arc<StopSignal>,
    pub(crate) sessions: Arc<Mutex<HashMap<String, WatchSession>>>,
    pub(crate) retired_tx: Sender<Result<(), String>>,
    pub(crate) on_change: Box<dyn Fn(RepoChangedPayload) + Send + 'static>,
    pub(crate) on_gone: Box<dyn FnOnce(RepoGonePayload) + Send + 'static>,
    pub(crate) on_ended: Box<dyn FnOnce(WatchEndedPayload) + Send + 'static>,
}

pub(crate) enum ControlMsg {
    Register(Box<RegisterSessionSpec>),
    Unregister(u64),
    BackendDropped(u64),
    WindowVisibility(bool),
    ScanWatchRequest(String),
    ScanWatchTabStarted,
}

#[derive(Default)]
struct Inbox {
    control: VecDeque<ControlMsg>,
    events: VecDeque<SessionEvent>,
}

/// Shared bounded event queue + prioritized control queue backed by one
/// `Mutex`/`Condvar` pair so the reactor thread sleeps with zero polling.
pub(crate) struct ReactorChannel {
    inbox: Mutex<Inbox>,
    wake: Condvar,
}

impl ReactorChannel {
    fn new() -> Self {
        Self {
            inbox: Mutex::new(Inbox::default()),
            wake: Condvar::new(),
        }
    }

    /// Pushes a native callback event for `session_id` without blocking.
    /// Enforces both the per-session quota and global bounded capacity;
    /// overflows are recorded on the session's `overflow` flag.
    pub(crate) fn push_event(
        &self,
        session_id: u64,
        queued: &Arc<AtomicUsize>,
        overflow: &AtomicBool,
        event: Result<Event, notify::Error>,
    ) {
        let prev = queued.fetch_add(1, Ordering::AcqRel);
        if prev >= PER_SESSION_QUEUE_CAP {
            queued.fetch_sub(1, Ordering::AcqRel);
            overflow.store(true, Ordering::Release);
            self.wake.notify_one();
            return;
        }
        let mut inbox = self.inbox.lock().unwrap_or_else(PoisonError::into_inner);
        if inbox.events.len() >= REACTOR_EVENT_CAPACITY {
            queued.fetch_sub(1, Ordering::AcqRel);
            overflow.store(true, Ordering::Release);
            drop(inbox);
            self.wake.notify_one();
            return;
        }
        inbox.events.push_back(SessionEvent {
            session_id,
            event,
            queued: Arc::clone(queued),
        });
        drop(inbox);
        self.wake.notify_one();
    }

    /// Pushes a control message that is never dropped due to event-queue pressure.
    pub(crate) fn push_control(&self, msg: ControlMsg) {
        let mut inbox = self.inbox.lock().unwrap_or_else(PoisonError::into_inner);
        inbox.control.push_back(msg);
        drop(inbox);
        self.wake.notify_one();
    }
}

static REACTOR: OnceLock<Arc<ReactorChannel>> = OnceLock::new();

/// Returns the shared reactor channel, lazily spawning the single
/// `gitpulse-fs-reactor` thread on first use.
pub(crate) fn channel() -> Arc<ReactorChannel> {
    Arc::clone(REACTOR.get_or_init(|| {
        let chan = Arc::new(ReactorChannel::new());
        let thread_chan = Arc::clone(&chan);
        if let Err(error) = crate::supervisor::spawn_once(
            "gitpulse-fs-reactor",
            "file watcher reactor",
            move || run_reactor(thread_chan),
        ) {
            log::error!(target: "watcher", "failed to start shared watcher reactor: {error}");
        }
        chan
    }))
}

pub(crate) fn register_session(spec: RegisterSessionSpec) {
    channel().push_control(ControlMsg::Register(Box::new(spec)));
}

pub(crate) fn unregister_session(session_id: u64) {
    if let Some(chan) = REACTOR.get() {
        chan.push_control(ControlMsg::Unregister(session_id));
    }
}

pub(crate) fn notify_backend_dropped(session_id: u64) {
    if let Some(chan) = REACTOR.get() {
        chan.push_control(ControlMsg::BackendDropped(session_id));
    }
}

/// Records main window visibility and notifies the shared reactor so liveness
/// sweeps pause completely while the window is hidden.
pub(crate) fn set_window_visible(visible: bool) {
    let prev = WINDOW_VISIBLE.swap(visible, Ordering::AcqRel);
    if prev != visible {
        if let Some(chan) = REACTOR.get() {
            chan.push_control(ControlMsg::WindowVisibility(visible));
        }
    }
}

pub(crate) fn send_scan_watch_request(key: String) {
    channel().push_control(ControlMsg::ScanWatchRequest(key));
}

pub(crate) fn notify_tab_watch_started() {
    if let Some(chan) = REACTOR.get() {
        chan.push_control(ControlMsg::ScanWatchTabStarted);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum TimerKind {
    Session(u64),
    LivenessSweep,
    ScanWatchReap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct TimerEntry {
    deadline: Instant,
    kind: TimerKind,
    gen: u64,
}

struct SessionEntry {
    watcher: RepoFileWatcher,
    filter: Arc<EventFilter>,
    registration: Arc<Registration>,
    git_dir: PathBuf,
    internal_roots: Vec<PathBuf>,
    emit_path: String,
    stop: Arc<StopSignal>,
    sessions: Arc<Mutex<HashMap<String, WatchSession>>>,
    retired_tx: Option<Sender<Result<(), String>>>,
    on_change: Box<dyn Fn(RepoChangedPayload) + Send + 'static>,
    on_gone: Option<Box<dyn FnOnce(RepoGonePayload) + Send + 'static>>,
    on_ended: Option<Box<dyn FnOnce(WatchEndedPayload) + Send + 'static>>,

    pending: bool,
    last_event: Instant,
    first_pending: Option<Instant>,
    last_scan: Option<Instant>,
    change: ChangeAccumulator,
    rules: Arc<IgnoreRules>,
    last_rules_load: Instant,
    reload_wanted: bool,
    revalidate_wanted: bool,
    last_revalidate: Option<Instant>,
    dead_misses: u32,
    dead_recheck_at: Option<Instant>,
    timer_gen: u64,
}

impl SessionEntry {
    fn from_spec(spec: RegisterSessionSpec, now: Instant) -> Self {
        let filter = spec.watcher.filter();
        let registration = spec.watcher.registration();
        let rules = match registration.take_initial_rules() {
            Some(rules) => rules,
            None => {
                let loaded = Arc::new(IgnoreRules::load(Path::new(&spec.emit_path)));
                filter.publish_rules(Arc::clone(&loaded));
                loaded
            }
        };
        registration.apply_rules(&rules);
        Self {
            watcher: spec.watcher,
            filter,
            registration,
            git_dir: spec.git_dir,
            internal_roots: spec.internal_roots,
            emit_path: spec.emit_path,
            stop: spec.stop,
            sessions: spec.sessions,
            retired_tx: Some(spec.retired_tx),
            on_change: spec.on_change,
            on_gone: Some(spec.on_gone),
            on_ended: Some(spec.on_ended),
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
            dead_recheck_at: None,
            timer_gen: 0,
        }
    }

    fn load_rules(&mut self, now: Instant) {
        let loaded = Arc::new(IgnoreRules::load(Path::new(&self.emit_path)));
        self.filter.publish_rules(Arc::clone(&loaded));
        self.registration.apply_rules(&loaded);
        self.rules = loaded;
        self.last_rules_load = now;
        self.reload_wanted = false;
    }

    fn next_deadline(&self, now: Instant) -> Option<Instant> {
        let mut earliest = next_wait(&WaitPlan {
            now,
            pending: self.pending,
            last_event: self.last_event,
            first_pending: self.first_pending,
            last_scan: self.last_scan,
            dead_misses: self.dead_misses,
            rules_retry_at: [
                rules_retry_at(&self.rules, self.last_rules_load),
                self.reload_wanted
                    .then(|| self.last_rules_load + SCAN_COALESCE),
                self.revalidate_wanted
                    .then(|| self.last_revalidate.map_or(now, |at| at + SCAN_COALESCE)),
                self.registration.pending_at(),
            ]
            .into_iter()
            .flatten()
            .min(),
        })
        .map(|wait| now + wait);

        if let Some(recheck) = self.dead_recheck_at {
            earliest = Some(earliest.map_or(recheck, |cur| cur.min(recheck)));
        }
        earliest
    }

    fn process_overflow_and_maintenance(&mut self, now: Instant) {
        if self.watcher.take_overflow() {
            self.change.kind(ChangeKind::Unknown);
            if !self.pending {
                self.first_pending = Some(now);
            }
            self.pending = true;
            self.last_event = now;
        }
        if self.revalidate_wanted
            && self
                .last_revalidate
                .is_none_or(|at| now.saturating_duration_since(at) >= SCAN_COALESCE)
        {
            self.revalidate_wanted = false;
            self.last_revalidate = Some(now);
            self.registration.revalidate();
        }
        self.registration.run_pending();
    }

    fn handle_event(
        &mut self,
        res: Result<Event, notify::Error>,
        now: Instant,
    ) -> Option<WatchLoopExit> {
        if self.stop.is_stopped() {
            return Some(WatchLoopExit::Stopped);
        }
        if !self.git_dir.exists() {
            self.dead_misses += 1;
            if self.dead_misses >= DEAD_MISSES {
                return Some(WatchLoopExit::DeadRepo);
            }
            self.dead_recheck_at = Some(now + DEAD_RECHECK);
            return None;
        } else {
            self.dead_misses = 0;
            self.dead_recheck_at = None;
        }
        self.process_overflow_and_maintenance(now);

        match res {
            Ok(event) => {
                let worktree = Path::new(&self.emit_path);
                let worktree_canonical = worktree.canonicalize().ok();
                self.reload_wanted |= event_may_change_ignore_rules(
                    &event,
                    &self.internal_roots,
                    self.filter.recursive(),
                );
                self.revalidate_wanted |= event_writes_own_index(&event, &self.internal_roots)
                    && self.registration.has_exclusions();
                #[cfg(not(target_os = "macos"))]
                if self.registration.has_exclusions() && is_ancestor_entry_event(&event) {
                    self.registration.ancestors_changed();
                }
                let significant = record_event_signal(
                    &event,
                    &self.internal_roots,
                    worktree,
                    worktree_canonical.as_deref(),
                    &self.rules,
                    &mut self.change,
                );
                if rules_due(&self.rules, self.last_rules_load, now, self.reload_wanted) {
                    self.load_rules(now);
                }
                if significant {
                    if !self.pending {
                        self.first_pending = Some(now);
                    }
                    self.pending = true;
                    self.last_event = now;
                }
                if scan_is_due(
                    self.pending,
                    self.last_event,
                    self.first_pending,
                    self.last_scan,
                    now,
                ) {
                    if !self.git_dir.exists() {
                        return Some(WatchLoopExit::DeadRepo);
                    }
                    let payload = RepoChangedPayload {
                        path: self.emit_path.clone(),
                        change: self.change.take(),
                    };
                    (self.on_change)(payload);
                    self.pending = false;
                    self.first_pending = None;
                    self.last_scan = Some(now);
                }
            }
            Err(err) => {
                if debouncer::is_inotify_watch_limit_error(&err) {
                    self.registration.note_inotify_limit(true, &err.to_string());
                }
                self.change.kind(ChangeKind::Unknown);
                if !self.pending {
                    self.first_pending = Some(now);
                }
                self.pending = true;
                self.last_event = now;
            }
        }
        None
    }

    fn handle_timer(&mut self, now: Instant) -> Option<WatchLoopExit> {
        if self.stop.is_stopped() {
            return Some(WatchLoopExit::Stopped);
        }
        if !self.watcher.backend_alive() {
            return Some(WatchLoopExit::EventStreamClosed);
        }
        if self.dead_recheck_at.is_some_and(|at| now >= at) {
            self.dead_recheck_at = None;
            if !self.git_dir.exists() {
                self.dead_misses += 1;
                if self.dead_misses >= DEAD_MISSES {
                    return Some(WatchLoopExit::DeadRepo);
                }
                self.dead_recheck_at = Some(now + DEAD_RECHECK);
            } else {
                self.dead_misses = 0;
            }
        }
        self.process_overflow_and_maintenance(now);
        if rules_due(&self.rules, self.last_rules_load, now, self.reload_wanted) {
            self.load_rules(now);
        }
        if scan_is_due(
            self.pending,
            self.last_event,
            self.first_pending,
            self.last_scan,
            now,
        ) {
            if !self.git_dir.exists() {
                return Some(WatchLoopExit::DeadRepo);
            }
            let payload = RepoChangedPayload {
                path: self.emit_path.clone(),
                change: self.change.take(),
            };
            (self.on_change)(payload);
            self.pending = false;
            self.first_pending = None;
            self.last_scan = Some(now);
        }
        None
    }

    fn check_liveness(&mut self, now: Instant) -> Option<WatchLoopExit> {
        if self.stop.is_stopped() {
            return Some(WatchLoopExit::Stopped);
        }
        if !self.watcher.backend_alive() {
            return Some(WatchLoopExit::EventStreamClosed);
        }
        if !self.git_dir.exists() {
            self.dead_misses += 1;
            if self.dead_misses >= DEAD_MISSES {
                return Some(WatchLoopExit::DeadRepo);
            }
            self.dead_recheck_at = Some(now + DEAD_RECHECK);
        } else {
            self.dead_misses = 0;
            self.dead_recheck_at = None;
        }
        None
    }
}

/// On Linux and Windows, split ancestors are watched `NonRecursive` directly in
/// the main `RecommendedWatcher`. Directory/file creation, removal, or rename
/// events may have changed a split ancestor's entry set.
#[cfg(not(target_os = "macos"))]
fn is_ancestor_entry_event(event: &Event) -> bool {
    matches!(
        event.kind,
        notify::EventKind::Create(_)
            | notify::EventKind::Remove(_)
            | notify::EventKind::Modify(notify::event::ModifyKind::Name(_))
    )
}

fn reap_session_slot(entry: &SessionEntry) {
    let mut guard = entry
        .sessions
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if guard
        .get(&entry.emit_path)
        .is_some_and(|session| Arc::ptr_eq(&session.stop, &entry.stop))
    {
        guard.remove(&entry.emit_path);
    }
}

fn finish_session(mut entry: SessionEntry, exit: WatchLoopExit, panic_reason: Option<String>) {
    if matches!(
        exit,
        WatchLoopExit::DeadRepo | WatchLoopExit::EventStreamClosed
    ) || panic_reason.is_some()
    {
        reap_session_slot(&entry);
    }

    // Release native handles before acknowledging retirement or firing callbacks.
    let retired =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| entry.watcher.shutdown()))
            .unwrap_or_else(|panic| {
                Err(format!(
                    "watcher shutdown panicked: {}",
                    panic_payload_text(&*panic)
                ))
            });
    if let Err(error) = &retired {
        log::warn!(target: "watcher", "{}: {error}", entry.emit_path);
    }
    if let Some(tx) = entry.retired_tx.take() {
        let _ = tx.send(retired);
    }

    if let Some(reason) = panic_reason {
        if let Some(on_ended) = entry.on_ended.take() {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                on_ended(WatchEndedPayload {
                    path: entry.emit_path.clone(),
                    reason,
                });
            }));
        }
        return;
    }

    match exit {
        WatchLoopExit::Stopped => {
            log::debug!(target: "watcher", "watch on {} stopped by request", entry.emit_path);
        }
        WatchLoopExit::DeadRepo => {
            log::info!(
                target: "watcher",
                "watch on {} ended: repository disappeared",
                entry.emit_path
            );
            if let Some(on_gone) = entry.on_gone.take() {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    on_gone(RepoGonePayload {
                        path: entry.emit_path.clone(),
                    });
                }));
            }
        }
        WatchLoopExit::EventStreamClosed => {
            log::warn!(
                target: "watcher",
                "watch event stream closed unexpectedly for {}; notifying frontend",
                entry.emit_path
            );
            if let Some(on_ended) = entry.on_ended.take() {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    on_ended(WatchEndedPayload {
                        path: entry.emit_path.clone(),
                        reason: "filesystem watch event stream closed unexpectedly".into(),
                    });
                }));
            }
        }
    }
}

struct ReactorState {
    sessions: HashMap<u64, SessionEntry>,
    timers: BinaryHeap<Reverse<TimerEntry>>,
    window_visible: bool,
    liveness_gen: u64,
    liveness_armed: bool,
    scan_reap_gen: u64,
    scan_reap_armed: bool,
}

impl ReactorState {
    fn new() -> Self {
        Self {
            sessions: HashMap::new(),
            timers: BinaryHeap::new(),
            window_visible: WINDOW_VISIBLE.load(Ordering::Acquire),
            liveness_gen: 0,
            liveness_armed: false,
            scan_reap_gen: 0,
            scan_reap_armed: false,
        }
    }

    fn schedule_session_timer(&mut self, session_id: u64, now: Instant) {
        let Some(entry) = self.sessions.get_mut(&session_id) else {
            return;
        };
        entry.timer_gen = entry.timer_gen.wrapping_add(1);
        if let Some(deadline) = entry.next_deadline(now) {
            self.timers.push(Reverse(TimerEntry {
                deadline,
                kind: TimerKind::Session(session_id),
                gen: entry.timer_gen,
            }));
        }
    }

    fn sync_liveness_timer(&mut self, now: Instant, immediate_if_arming: bool) {
        let want = self.window_visible && !self.sessions.is_empty();
        if want && !self.liveness_armed {
            self.liveness_gen = self.liveness_gen.wrapping_add(1);
            self.liveness_armed = true;
            let deadline = if immediate_if_arming {
                now
            } else {
                now + LIVENESS_SWEEP_INTERVAL
            };
            self.timers.push(Reverse(TimerEntry {
                deadline,
                kind: TimerKind::LivenessSweep,
                gen: self.liveness_gen,
            }));
        } else if !want && self.liveness_armed {
            self.liveness_gen = self.liveness_gen.wrapping_add(1);
            self.liveness_armed = false;
        }
    }

    fn schedule_scan_reap(&mut self, next_at: Option<Instant>) {
        self.scan_reap_gen = self.scan_reap_gen.wrapping_add(1);
        if let Some(deadline) = next_at {
            self.scan_reap_armed = true;
            self.timers.push(Reverse(TimerEntry {
                deadline,
                kind: TimerKind::ScanWatchReap,
                gen: self.scan_reap_gen,
            }));
        } else {
            self.scan_reap_armed = false;
        }
    }

    fn is_timer_valid(&self, entry: &TimerEntry) -> bool {
        match entry.kind {
            TimerKind::Session(id) => self
                .sessions
                .get(&id)
                .is_some_and(|session| session.timer_gen == entry.gen),
            TimerKind::LivenessSweep => self.liveness_armed && self.liveness_gen == entry.gen,
            TimerKind::ScanWatchReap => self.scan_reap_armed && self.scan_reap_gen == entry.gen,
        }
    }

    fn peek_next_deadline(&mut self) -> Option<Instant> {
        while let Some(Reverse(top)) = self.timers.peek() {
            if self.is_timer_valid(top) {
                return Some(top.deadline);
            }
            self.timers.pop();
        }
        None
    }

    fn handle_control(&mut self, msg: ControlMsg, now: Instant) {
        match msg {
            ControlMsg::Register(spec) => {
                let id = spec.session_id;
                let emit_path = spec.emit_path.clone();
                if spec.stop.is_stopped() {
                    let entry = SessionEntry::from_spec(*spec, now);
                    finish_session(entry, WatchLoopExit::Stopped, None);
                    return;
                }
                let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    SessionEntry::from_spec(*spec, now)
                }));
                match built {
                    Ok(entry) => {
                        self.sessions.insert(id, entry);
                        self.schedule_session_timer(id, now);
                        self.sync_liveness_timer(now, false);
                    }
                    Err(panic) => {
                        crate::supervisor::note_stopped("file watcher", &*panic);
                        log::error!(
                            target: "watcher",
                            "watcher session panicked during registration for {emit_path}: {}",
                            panic_payload_text(&*panic)
                        );
                    }
                }
            }
            ControlMsg::Unregister(id) => {
                if let Some(entry) = self.sessions.remove(&id) {
                    finish_session(entry, WatchLoopExit::Stopped, None);
                    self.sync_liveness_timer(now, false);
                }
            }
            ControlMsg::BackendDropped(id) => {
                let should_close = self.sessions.get(&id).is_some_and(|entry| {
                    !entry.stop.is_stopped() && !entry.watcher.backend_alive()
                });
                if should_close {
                    if let Some(entry) = self.sessions.remove(&id) {
                        finish_session(entry, WatchLoopExit::EventStreamClosed, None);
                        self.sync_liveness_timer(now, false);
                    }
                }
            }
            ControlMsg::WindowVisibility(visible) => {
                let was_visible = self.window_visible;
                self.window_visible = visible;
                self.sync_liveness_timer(now, visible && !was_visible);
            }
            ControlMsg::ScanWatchRequest(key) => {
                let next = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    super::scan_watch::step_from_reactor(Some(key), now)
                }))
                .unwrap_or_else(|panic| {
                    crate::supervisor::note_stopped("scan watches", &*panic);
                    log::error!(
                        target: "watcher",
                        "scan watch step panicked: {}",
                        panic_payload_text(&*panic)
                    );
                    None
                });
                self.schedule_scan_reap(next);
            }
            ControlMsg::ScanWatchTabStarted => {
                let next = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    super::scan_watch::step_from_reactor(None, now)
                }))
                .unwrap_or(None);
                self.schedule_scan_reap(next);
            }
        }
    }

    fn handle_event(&mut self, msg: SessionEvent, now: Instant) {
        msg.queued.fetch_sub(1, Ordering::AcqRel);
        let id = msg.session_id;
        let Some(entry) = self.sessions.get_mut(&id) else {
            return;
        };
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            entry.handle_event(msg.event, now)
        }));
        match result {
            Ok(Some(exit)) => {
                if let Some(entry) = self.sessions.remove(&id) {
                    finish_session(entry, exit, None);
                    self.sync_liveness_timer(now, false);
                }
            }
            Ok(None) => {
                self.schedule_session_timer(id, now);
            }
            Err(panic) => {
                let reason = panic_payload_text(&*panic);
                crate::supervisor::note_stopped("file watcher", &*panic);
                if let Some(entry) = self.sessions.remove(&id) {
                    log::error!(
                        target: "watcher",
                        "watcher session PANICKED for {}: {reason}; reaping session slot",
                        entry.emit_path
                    );
                    finish_session(
                        entry,
                        WatchLoopExit::EventStreamClosed,
                        Some(format!("watcher panicked: {reason}")),
                    );
                    self.sync_liveness_timer(now, false);
                }
            }
        }
    }

    fn fire_due_timers(&mut self, now: Instant) {
        while let Some(Reverse(top)) = self.timers.peek().copied() {
            if !self.is_timer_valid(&top) {
                self.timers.pop();
                continue;
            }
            if top.deadline > now {
                break;
            }
            self.timers.pop();
            match top.kind {
                TimerKind::Session(id) => {
                    let Some(entry) = self.sessions.get_mut(&id) else {
                        continue;
                    };
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        entry.handle_timer(now)
                    }));
                    match result {
                        Ok(Some(exit)) => {
                            if let Some(entry) = self.sessions.remove(&id) {
                                finish_session(entry, exit, None);
                                self.sync_liveness_timer(now, false);
                            }
                        }
                        Ok(None) => {
                            self.schedule_session_timer(id, now);
                        }
                        Err(panic) => {
                            let reason = panic_payload_text(&*panic);
                            crate::supervisor::note_stopped("file watcher", &*panic);
                            if let Some(entry) = self.sessions.remove(&id) {
                                log::error!(
                                    target: "watcher",
                                    "watcher timer PANICKED for {}: {reason}; reaping session slot",
                                    entry.emit_path
                                );
                                finish_session(
                                    entry,
                                    WatchLoopExit::EventStreamClosed,
                                    Some(format!("watcher panicked: {reason}")),
                                );
                                self.sync_liveness_timer(now, false);
                            }
                        }
                    }
                }
                TimerKind::LivenessSweep => {
                    self.liveness_armed = false;
                    if !self.window_visible || self.sessions.is_empty() {
                        continue;
                    }
                    let ids: Vec<u64> = self.sessions.keys().copied().collect();
                    let mut ended = Vec::new();
                    for id in ids {
                        let Some(entry) = self.sessions.get_mut(&id) else {
                            continue;
                        };
                        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            entry.check_liveness(now)
                        }));
                        match res {
                            Ok(Some(exit)) => ended.push((id, exit, None)),
                            Ok(None) => {
                                if entry.dead_recheck_at.is_some() {
                                    self.schedule_session_timer(id, now);
                                }
                            }
                            Err(panic) => {
                                let reason = panic_payload_text(&*panic);
                                crate::supervisor::note_stopped("file watcher", &*panic);
                                ended.push((
                                    id,
                                    WatchLoopExit::EventStreamClosed,
                                    Some(format!("watcher liveness panicked: {reason}")),
                                ));
                            }
                        }
                    }
                    for (id, exit, panic_reason) in ended {
                        if let Some(entry) = self.sessions.remove(&id) {
                            finish_session(entry, exit, panic_reason);
                        }
                    }
                    self.sync_liveness_timer(now, false);
                }
                TimerKind::ScanWatchReap => {
                    self.scan_reap_armed = false;
                    let next = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        super::scan_watch::step_from_reactor(None, now)
                    }))
                    .unwrap_or_else(|panic| {
                        crate::supervisor::note_stopped("scan watches", &*panic);
                        log::error!(
                            target: "watcher",
                            "scan watch reap panicked: {}",
                            panic_payload_text(&*panic)
                        );
                        None
                    });
                    self.schedule_scan_reap(next);
                }
            }
        }
    }
}

fn run_reactor(chan: Arc<ReactorChannel>) {
    IN_REACTOR_THREAD.with(|flag| flag.set(true));
    let mut state = ReactorState::new();
    let mut control_batch = Vec::new();
    let mut event_batch = Vec::new();

    loop {
        // 1. Drain control messages and up to MAX_EVENTS_PER_TURN events.
        {
            let mut inbox = chan.inbox.lock().unwrap_or_else(PoisonError::into_inner);
            control_batch.extend(inbox.control.drain(..));
            let take = inbox.events.len().min(MAX_EVENTS_PER_TURN);
            event_batch.extend(inbox.events.drain(..take));
        }

        let now = Instant::now();
        for msg in control_batch.drain(..) {
            state.handle_control(msg, now);
        }
        for ev in event_batch.drain(..) {
            state.handle_event(ev, now);
        }

        // 2. Fire any timers whose deadline has arrived.
        state.fire_due_timers(Instant::now());

        // 3. Sleep until the next message or earliest valid timer deadline.
        let next_deadline = state.peek_next_deadline();
        let inbox = chan.inbox.lock().unwrap_or_else(PoisonError::into_inner);
        if !inbox.control.is_empty() || !inbox.events.is_empty() {
            continue;
        }
        match next_deadline {
            Some(deadline) => {
                let wait = deadline.saturating_duration_since(Instant::now());
                if wait.is_zero() {
                    continue;
                }
                let (_guard, wait_res) = chan
                    .wake
                    .wait_timeout(inbox, wait)
                    .unwrap_or_else(PoisonError::into_inner);
                if wait_res.timed_out() {
                    REACTOR_TIMER_WAKES.fetch_add(1, Ordering::Relaxed);
                }
            }
            None => {
                let _guard = chan
                    .wake
                    .wait(inbox)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use crate::watcher::{
        start_watch_inner, start_watch_scoped_with_ended, unwatch, unwatch_all, WatcherState,
    };
    use std::process::Command;
    use std::sync::mpsc;
    use tempfile::TempDir;

    fn init_repo() -> (TempDir, PathBuf) {
        let dir = TempDir::new().unwrap();
        let output = Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(dir.path())
            .output_locked()
            .expect("git init");
        assert!(output.status.success());
        crate::test_support::trust_repo(dir.path());
        let root = dir.path().canonicalize().unwrap();
        (dir, root)
    }

    #[cfg(target_os = "linux")]
    fn thread_names() -> Vec<String> {
        let Ok(entries) = std::fs::read_dir("/proc/self/task") else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|e| std::fs::read_to_string(e.path().join("comm")).ok())
            .map(|s| s.trim().to_string())
            .collect()
    }

    #[test]
    fn single_shared_reactor_thread_serves_many_watched_repos() {
        let state = WatcherState::default();
        let mut dirs = Vec::new();
        let mut paths = Vec::new();
        for _ in 0..16 {
            let (dir, root) = init_repo();
            let key = start_watch_inner(&state, root.to_string_lossy().into_owned(), |_| {})
                .expect("start watch");
            dirs.push(dir);
            paths.push(key);
        }
        assert_eq!(state.watched_roots().len(), 16);

        #[cfg(target_os = "linux")]
        {
            let names = thread_names();
            // Linux /proc/*/comm truncates thread names to 15 bytes:
            // "gitpulse-fs-reactor" -> "gitpulse-fs-rea"
            // "gitpulse-fs-watch"   -> "gitpulse-fs-wat"
            // "gitpulse-scan-watch" -> "gitpulse-scan-w"
            let reactor_threads = names
                .iter()
                .filter(|n| n.starts_with("gitpulse-fs-rea"))
                .count();
            let per_repo_threads = names
                .iter()
                .filter(|n| n.starts_with("gitpulse-fs-wat"))
                .count();
            let scan_watch_threads = names
                .iter()
                .filter(|n| n.starts_with("gitpulse-scan-w"))
                .count();
            assert_eq!(
                reactor_threads, 1,
                "expected 1 shared reactor thread: {names:?}"
            );
            assert_eq!(
                per_repo_threads, 0,
                "expected 0 per-repo watch threads: {names:?}"
            );
            assert_eq!(
                scan_watch_threads, 0,
                "expected 0 scan-watch threads: {names:?}"
            );
        }

        unwatch_all(&state).expect("unwatch_all");
        assert!(state.watched_roots().is_empty());
    }

    #[test]
    fn build_storm_in_one_repo_does_not_starve_sibling_repo() {
        let state = WatcherState::default();
        let (_dir_a, root_a) = init_repo();
        let (_dir_b, root_b) = init_repo();
        std::fs::create_dir_all(root_a.join("target")).unwrap();

        let (tx_b, rx_b) = mpsc::channel();
        start_watch_inner(&state, root_a.to_string_lossy().into_owned(), |_| {}).expect("watch a");
        start_watch_inner(&state, root_b.to_string_lossy().into_owned(), move |p| {
            let _ = tx_b.send(p);
        })
        .expect("watch b");

        // Flood repo A's target/ directory and root while writing one real file in repo B.
        let storm_root = root_a.clone();
        let storm = std::thread::spawn(move || {
            for i in 0..500 {
                let _ = std::fs::write(storm_root.join("target").join(format!("obj-{i}.o")), "x");
                if i % 25 == 0 {
                    let _ = std::fs::write(storm_root.join(format!("churn-{i}.txt")), "y");
                }
            }
        });

        std::thread::sleep(Duration::from_millis(50));
        std::fs::write(root_b.join("important.txt"), "hello").unwrap();

        let payload = rx_b
            .recv_timeout(Duration::from_secs(5))
            .expect("sibling repo must not be starved by build storm");
        assert!(
            payload
                .path
                .ends_with(root_b.file_name().unwrap().to_str().unwrap()),
            "unexpected payload path: {payload:?}"
        );

        let _ = storm.join();
        unwatch_all(&state).expect("unwatch_all");
    }

    #[test]
    fn panicking_session_is_isolated_reaped_and_announces_watch_ended() {
        let state = WatcherState::default();
        let (_dir_a, root_a) = init_repo();
        let (_dir_b, root_b) = init_repo();

        let (ended_tx, ended_rx) = mpsc::channel();
        let (tx_b, rx_b) = mpsc::channel();

        let key_a = start_watch_scoped_with_ended(
            &state,
            root_a.to_string_lossy().into_owned(),
            None,
            |_| panic!("simulated callback panic"),
            |_| {},
            move |payload| {
                let _ = ended_tx.send(payload);
            },
        )
        .expect("watch a");

        start_watch_inner(&state, root_b.to_string_lossy().into_owned(), move |p| {
            let _ = tx_b.send(p);
        })
        .expect("watch b");

        std::fs::write(root_a.join("boom.txt"), "trigger").unwrap();

        let ended = ended_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("panicking session must emit watch-ended");
        assert_eq!(ended.path, key_a);
        assert!(
            ended.reason.contains("panic"),
            "expected panic reason, got: {:?}",
            ended.reason
        );

        // Wait briefly for the ptr_eq reap to complete, then verify slot was reaped.
        let deadline = Instant::now() + Duration::from_secs(2);
        while state.watched_roots().contains(&key_a) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !state.watched_roots().contains(&key_a),
            "panicked session slot must be reaped"
        );

        // Sibling repo B must still receive events cleanly on the same reactor.
        std::fs::write(root_b.join("alive.txt"), "still working").unwrap();
        let payload = rx_b
            .recv_timeout(Duration::from_secs(5))
            .expect("sibling repo must remain alive after another session panics");
        assert!(payload
            .path
            .ends_with(root_b.file_name().unwrap().to_str().unwrap()));

        let _ = unwatch(&state, root_b.to_string_lossy().into_owned());
    }

    #[test]
    fn hidden_window_arms_no_liveness_timer_deadline() {
        let (_dir, root) = init_repo();
        let git_dir = root.join(".git");
        let session_id = next_session_id();
        let watcher = RepoFileWatcher::watch_repo_for_reactor(
            &git_dir,
            Some(&root),
            None,
            crate::watcher::WatchScope::Narrow,
            session_id,
            channel(),
        )
        .expect("watcher");
        let (retired_tx, _retired_rx) = mpsc::channel();
        let state = WatcherState::default();
        let stop = StopSignal::new();

        let mut reactor = ReactorState::new();
        let now = Instant::now();
        reactor.handle_control(
            ControlMsg::Register(Box::new(RegisterSessionSpec {
                session_id,
                watcher,
                git_dir,
                internal_roots: vec![root.join(".git")],
                emit_path: root.to_string_lossy().into_owned(),
                stop,
                sessions: state.sessions.clone(),
                retired_tx,
                on_change: Box::new(|_| {}),
                on_gone: Box::new(|_| {}),
                on_ended: Box::new(|_| {}),
            })),
            now,
        );

        // Visible window with an active session has a coalesced liveness sweep armed.
        reactor.handle_control(ControlMsg::WindowVisibility(true), now);
        assert!(
            reactor.peek_next_deadline().is_some(),
            "visible window should arm the coalesced liveness sweep"
        );

        // Hidden window with an idle session must have ZERO pending timer deadlines.
        reactor.handle_control(ControlMsg::WindowVisibility(false), now);
        assert_eq!(
            reactor.peek_next_deadline(),
            None,
            "hidden window with idle session must produce zero periodic timer wakeups"
        );

        reactor.handle_control(ControlMsg::Unregister(session_id), now);
    }

    #[test]
    fn inotify_degradation_flips_poll_skip_to_not_recursive() {
        let (_dir, root) = init_repo();
        let git_dir = root.join(".git");
        let mut watcher = RepoFileWatcher::watch_repo_scoped(
            &git_dir,
            Some(&root),
            None,
            crate::watcher::WatchScope::Narrow,
        )
        .expect("watcher");
        assert_eq!(
            watcher.filter().skip().unavailable(),
            None,
            "recursive watch must be eligible for PollSkip"
        );
        watcher
            .registration()
            .note_inotify_limit(true, "simulated ENOSPC");
        assert_eq!(
            watcher.filter().skip().unavailable(),
            Some(crate::watcher::skip::Why::NotRecursive),
            "degraded NonRecursive fallback must disable PollSkip"
        );
        watcher.shutdown().expect("shutdown");
    }
}
