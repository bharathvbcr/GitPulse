//! `gitpulse-ptyd`: the process that holds the terminals.
//!
//! It runs the same engine the app runs in-process — `start_session`, the
//! reader, `OutputFlow`, `kill_session` — and answers one connected app over a
//! private unix socket. Because the PTY masters live here, an app that quits,
//! crashes or is killed takes no session with it: the host detaches every view,
//! keeps reading into each session's ring, writes down every exit, and waits for
//! an app to come back.
//!
//! One app at a time. A second one is refused while the first is connected,
//! with a reason; when the first one's connection ends — it quit, crashed, or
//! stopped reading for [`WRITE_DEADLINE`] — the next is welcome.

use super::proto::{
    self, Envelope, Hello, HostFrame, Request, Retired, WireEnded, WireNotice, PROTOCOL,
};
use super::receipts::Receipts;
use super::transcripts::{ArmError, Limits, Transcripts};
use crate::terminal::{
    engine, Engine, OutputSink, Place, SessionEnded, SessionEvents, TerminalLossPayload,
    TranscriptRead,
};
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::io::BufReader;
use std::os::fd::OwnedFd;
use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

/// How long a write to the app may block before the app (control socket) or
/// session view (data socket) is taken to be gone. On a per-session data
/// socket, hitting this deadline detaches only that session instead of
/// disconnecting the whole app.
pub const WRITE_DEADLINE: Duration = Duration::from_secs(5);
/// Per-session data socket send/receive buffer size. Sized to keep full-frame
/// (64 KiB) streaming fast while staying strictly below the 512 KiB `OutputFlow`
/// window (even on Linux where the kernel doubles `SO_SNDBUF`/`SO_RCVBUF`), so
/// a wedged reader fills the socketpair and hits `WRITE_DEADLINE` (5 s) rather
/// than waiting out the 30 s `OutputFlow` stall timeout.
const DATA_SEND_BUFFER_BYTES: libc::c_int = 64 * 1024;
const DATA_RECV_BUFFER_BYTES: libc::c_int = 64 * 1024;
/// Bounded per-session writer queue depth. Large enough to buffer a full
/// 512 KiB attach replay (8 × 64 KiB chunks) plus loss/end markers without
/// blocking `Takeover::hand_to` before the client receives the data FD.
const DATA_QUEUE_CAPACITY: usize = 64;
/// Maximum number of concurrent per-session data sockets allowed even on hosts
/// with a very high `RLIMIT_NOFILE`.
const MAX_DATA_SOCKET_CEILING: usize = 512;
/// Minimum file descriptor headroom reserved below `RLIMIT_NOFILE` for PTYs,
/// transcripts, receipts, logs, and control sockets.
const FD_HEADROOM: usize = 256;
/// How long a new connection has to introduce itself.
const HELLO_DEADLINE: Duration = Duration::from_secs(5);
/// How long `introduce` / `Retire` waits for a connection whose peer has
/// already hung up to finish its `disconnected` cleanup.
const DEPARTING_SETTLE: Duration = Duration::from_secs(2);
/// Brief grace when a second `Hello` arrives before EOF is visible (e.g. a
/// final fire-and-forget frame queued ahead of FIN). Wakes immediately via
/// `Condvar` when the departing connection ends.
const HANDOFF_GRACE: Duration = Duration::from_millis(250);
/// The default for how long a host with no app and no sessions waits before it
/// exits.
pub const DEFAULT_IDLE_EXIT: Duration = Duration::from_secs(30);
/// Socket send buffer asked for: a few output messages, so a burst does not
/// make the reader wait on the app's read loop for each one.
const SEND_BUFFER_BYTES: libc::c_int = 1024 * 1024;

/// How `serve` was started.
#[derive(Debug, Clone)]
pub struct ServeConfig {
    /// The host directory: socket, lock and receipts.
    pub dir: PathBuf,
    pub idle_exit: Duration,
    /// When set, counts every time the accept loop wakes, so a test can say
    /// what an idle host costs. The binary passes `None`.
    pub wakeups: Option<Arc<AtomicU64>>,
}

/// The longest a host with an app or sessions goes without looking at whether
/// it has become idle. An app leaving wakes the loop, but the last session
/// ending does not, so this is the most the idle clock can start late; a host
/// about to be idle anyway looks sooner (`accept_wait`).
const ACTIVE_LOOK: Duration = Duration::from_secs(2);

/// How long the accept loop sleeps. An idle host sleeps until it is due to
/// exit, and wakes for nothing else but a connection, a granted retire, an
/// introduction ending (`Introducing`'s drop, a failed hello included) or an
/// app leaving (`disconnected`); one that is not idle looks again after
/// `ACTIVE_LOOK`, or half its idle limit if that is shorter.
fn accept_wait(idle_for: Option<Duration>, idle_exit: Duration) -> Duration {
    match idle_for {
        Some(idle_for) => idle_exit.saturating_sub(idle_for),
        None => ACTIVE_LOOK.min(idle_exit / 2),
    }
    .max(Duration::from_millis(10))
}

/// How long the host has been idle, kept from lap to lap of the accept loop.
#[derive(Default)]
struct IdleClock {
    since: Option<Instant>,
    visits_seen: u64,
}

impl IdleClock {
    /// One look. `visits` is `Link::visits`: an app that has connected since
    /// the last look restarts the clock even if it has already left, because
    /// the clock counts from its departure, not from before it. Returns how
    /// long the host has been idle, or `None` while it is not.
    fn look(&mut self, visits: u64, idle: bool, now: Instant) -> Option<Duration> {
        if visits != self.visits_seen {
            self.visits_seen = visits;
            self.since = None;
        }
        self.since = match (idle, self.since) {
            (false, _) => None,
            (true, None) => Some(now),
            (true, since) => since,
        };
        self.since.map(|since| now.saturating_duration_since(since))
    }
}

/// Why `serve` ended, as the binary's exit code.
pub mod exit_code {
    pub const IDLE: i32 = 0;
    pub const FAILED: i32 = 1;
    pub const OCCUPIED: i32 = 3;
}

/// The one app connection.
struct Conn {
    writer: Mutex<UnixStream>,
    /// Kept to shut the connection down from any thread, which ends its read
    /// loop as well.
    control: UnixStream,
    closed: AtomicBool,
}

impl Conn {
    fn new(stream: &UnixStream) -> std::io::Result<Self> {
        Ok(Self {
            writer: Mutex::new(stream.try_clone()?),
            control: stream.try_clone()?,
            closed: AtomicBool::new(false),
        })
    }

    fn send(&self, header: &HostFrame, payload: &[u8]) -> Result<(), String> {
        self.send_with_fd(header, payload, None)
    }

    fn send_with_fd(
        &self,
        header: &HostFrame,
        payload: &[u8],
        fd: Option<RawFd>,
    ) -> Result<(), String> {
        if self.closed.load(Ordering::Acquire) {
            return Err("the app's connection is closed".into());
        }
        let writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        proto::write_frame_with_fd(&writer, header, payload, fd).map_err(|error| {
            drop(writer);
            self.close();
            format!("the app's connection failed: {error}")
        })
    }

    fn reply(&self, id: u64, result: Result<serde_json::Value, String>) {
        self.reply_with_fd(id, result, None);
    }

    fn reply_with_fd(
        &self,
        id: u64,
        result: Result<serde_json::Value, String>,
        fd: Option<OwnedFd>,
    ) {
        let frame = match result {
            Ok(ok) => HostFrame::Reply {
                id,
                ok: Some(ok),
                error: None,
            },
            Err(error) => HostFrame::Reply {
                id,
                ok: None,
                error: Some(error),
            },
        };
        let raw_fd = fd.as_ref().map(AsRawFd::as_raw_fd);
        if let Err(error) = self.send_with_fd(&frame, &[], raw_fd) {
            log::debug!(target: "terminal_host", "a reply was not delivered: {error}");
        }
        // Explicitly drop `fd` after `sendmsg` so the host closes its copy of
        // the client-side data socket immediately.
        drop(fd);
    }

    fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            let _ = self.control.shutdown(std::net::Shutdown::Both);
        }
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

#[derive(Default)]
struct LinkState {
    current: Option<Arc<Conn>>,
    /// True while a departing connection is running `detach_all` and releasing
    /// holds, so a successor never attaches views before the departing cleanup
    /// finishes.
    disconnecting: bool,
    /// Connections accepted whose first frame has not been dealt with. Each
    /// is an app that may be about to connect, so the host is not idle while
    /// any exist: a visit begins at the accept, not at the hello.
    introducing: usize,
}

/// Whichever app is connected now.
#[derive(Default)]
struct Link {
    state: Mutex<LinkState>,
    changed: Condvar,
    /// How many apps have connected. The accept loop compares it from lap to
    /// lap, so a visit that began and ended between two laps still restarts
    /// the idle clock.
    visits: AtomicU64,
}

/// A connection that has been accepted and has not yet been introduced. The
/// host counts it as an app on the way until this drops.
struct Introducing(Arc<Host>);

impl Introducing {
    fn begin(host: &Arc<Host>) -> Self {
        host.link
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .introducing += 1;
        Self(host.clone())
    }
}

impl Drop for Introducing {
    fn drop(&mut self) {
        {
            let mut state = self
                .0
                .link
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            state.introducing -= 1;
            self.0.link.changed.notify_all();
        }
        // The host may now be idle (a hello that failed), and its idle clock
        // starts from here, not from whenever the accept loop next looks.
        self.0.wake.notify();
    }
}

impl Link {
    fn current(&self) -> Option<Arc<Conn>> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .current
            .clone()
    }

    fn is_idle(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.current.is_none() && !state.disconnecting && state.introducing == 0
    }

    fn send(&self, header: &HostFrame, payload: &[u8]) -> Result<(), String> {
        self.current()
            .ok_or_else(|| "no Waylode app is connected".to_string())?
            .send(header, payload)
    }

    /// Waits out a connection that is already disconnecting or whose peer has
    /// hung up (`local_socket::peer_hung_up_silently`), plus a brief
    /// `HANDOFF_GRACE` in case final bytes precede FIN.
    fn wait_for_departing(&self) -> std::sync::MutexGuard<'_, LinkState> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let grace_deadline = Instant::now() + HANDOFF_GRACE;
        while !state.disconnecting {
            let Some(prev) = state.current.as_ref() else {
                return state;
            };
            if prev.is_closed() || crate::local_socket::peer_hung_up_silently(&prev.control) {
                prev.close();
                break;
            }
            let left = grace_deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return state;
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        let settle_deadline = Instant::now() + DEPARTING_SETTLE;
        while state.disconnecting || state.current.as_ref().is_some_and(|c| c.is_closed()) {
            let left = settle_deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        state
    }
}

/// Bounded file descriptor budget for open per-session data sockets.
struct FdBudget {
    open: AtomicUsize,
    limit: usize,
}

impl FdBudget {
    fn for_process() -> Arc<Self> {
        let mut rl = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: `rl` is a valid out-pointer for `getrlimit`.
        let soft = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) } == 0
            && rl.rlim_cur != libc::RLIM_INFINITY
        {
            usize::try_from(rl.rlim_cur).unwrap_or(1024)
        } else {
            1024
        };
        let ceiling = if soft > FD_HEADROOM * 2 {
            ((soft - FD_HEADROOM) / 2).clamp(16, MAX_DATA_SOCKET_CEILING)
        } else {
            (soft / 4).max(4)
        };
        Self::with_limit(ceiling)
    }

    fn with_limit(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            open: AtomicUsize::new(0),
            limit: limit.max(1),
        })
    }

    fn try_acquire(self: &Arc<Self>) -> Result<FdPermit, String> {
        let mut current = self.open.load(Ordering::Acquire);
        loop {
            if current >= self.limit {
                return Err(format!(
                    "Terminal host data socket limit ({}) reached; close or detach another terminal tab first.",
                    self.limit
                ));
            }
            match self.open.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Ok(FdPermit {
                        budget: self.clone(),
                    })
                }
                Err(actual) => current = actual,
            }
        }
    }
}

/// RAII permit for one open server-side data socket.
struct FdPermit {
    budget: Arc<FdBudget>,
}

impl Drop for FdPermit {
    fn drop(&mut self) {
        self.budget.open.fetch_sub(1, Ordering::AcqRel);
    }
}

struct DataMessage {
    frame: HostFrame,
    payload: Vec<u8>,
}

struct DataQueueState {
    items: VecDeque<DataMessage>,
    closed: bool,
}

struct DataQueue {
    state: Mutex<DataQueueState>,
    not_empty: Condvar,
    not_full: Condvar,
    capacity: usize,
}

impl DataQueue {
    fn new(capacity: usize) -> Self {
        Self {
            state: Mutex::new(DataQueueState {
                items: VecDeque::with_capacity(capacity),
                closed: false,
            }),
            not_empty: Condvar::new(),
            not_full: Condvar::new(),
            capacity,
        }
    }

    fn send_timeout(&self, msg: DataMessage, timeout: Duration) -> Result<(), &'static str> {
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if state.closed {
                return Err("closed");
            }
            if state.items.len() < self.capacity {
                state.items.push_back(msg);
                self.not_empty.notify_one();
                return Ok(());
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err("timed out");
            };
            if remaining.is_zero() {
                return Err("timed out");
            }
            let (guard, wait) = self
                .not_full
                .wait_timeout(state, remaining)
                .unwrap_or_else(PoisonError::into_inner);
            state = guard;
            if wait.timed_out() && state.items.len() >= self.capacity && !state.closed {
                return Err("timed out");
            }
        }
    }

    fn recv(&self) -> Option<DataMessage> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if let Some(msg) = state.items.pop_front() {
                self.not_full.notify_one();
                return Some(msg);
            }
            if state.closed {
                return None;
            }
            state = self
                .not_empty
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.closed = true;
        state.items.clear();
        self.not_empty.notify_all();
        self.not_full.notify_all();
    }
}

/// One session's dedicated Unix `socketpair` data channel, with its own
/// bounded writer queue, writer thread, and `WRITE_DEADLINE`.
struct DataChannel {
    queue: Arc<DataQueue>,
    control: Mutex<Option<UnixStream>>,
    permit: Mutex<Option<FdPermit>>,
    closed: AtomicBool,
    write_deadline: Duration,
}

impl DataChannel {
    fn spawn(
        host: Weak<Host>,
        session: String,
        mut server_stream: UnixStream,
        permit: FdPermit,
        write_deadline: Duration,
    ) -> Result<Arc<Self>, String> {
        prepare_data_socket(&server_stream, write_deadline)
            .map_err(|e| format!("failed to configure session data socket: {e}"))?;
        let control = server_stream
            .try_clone()
            .map_err(|e| format!("failed to clone session data socket: {e}"))?;
        let queue = Arc::new(DataQueue::new(DATA_QUEUE_CAPACITY));
        let channel = Arc::new(Self {
            queue: queue.clone(),
            control: Mutex::new(Some(control)),
            permit: Mutex::new(Some(permit)),
            closed: AtomicBool::new(false),
            write_deadline,
        });
        let writer_channel = channel.clone();
        let spawned = crate::supervisor::spawn_one_of_many(
            "terminal-host-data-writer",
            "terminal host session data writer",
            move || {
                while let Some(msg) = queue.recv() {
                    if writer_channel.is_closed() {
                        break;
                    }
                    let is_end = matches!(msg.frame, HostFrame::End { .. });
                    if let Err(error) =
                        proto::write_frame(&mut server_stream, &msg.frame, &msg.payload)
                    {
                        if !writer_channel.is_closed() {
                            log::warn!(
                                target: "terminal_host",
                                "session '{session}' data socket write failed or timed out ({error}); detaching only this session"
                            );
                            if let Some(host) = host.upgrade() {
                                host.detach_wedged_session(&session, &writer_channel);
                            }
                        }
                        writer_channel.close();
                        break;
                    }
                    if is_end {
                        if let Some(host) = host.upgrade() {
                            host.data_channels.remove_if_same(&session, &writer_channel);
                        }
                        writer_channel.close();
                        break;
                    }
                }
                writer_channel.close();
            },
        );
        if let Err(error) = spawned {
            channel.close();
            return Err(format!("failed to start session data writer: {error}"));
        }
        Ok(channel)
    }

    fn send(&self, frame: HostFrame, payload: Vec<u8>) -> Result<(), String> {
        if self.is_closed() {
            return Err("the session's data socket is closed".into());
        }
        self.queue
            .send_timeout(DataMessage { frame, payload }, self.write_deadline)
            .map_err(|error| {
                self.close();
                format!("the session's data socket stalled or closed: {error}")
            })
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.queue.close();
        if let Some(ctrl) = self
            .control
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            let _ = ctrl.shutdown(std::net::Shutdown::Both);
        }
        let _ = self
            .permit
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

#[derive(Default)]
struct DataChannels {
    by_session: Mutex<HashMap<String, Arc<DataChannel>>>,
}

impl DataChannels {
    fn get(&self, session: &str) -> Option<Arc<DataChannel>> {
        self.by_session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(session)
            .cloned()
    }

    fn swap(&self, session: &str, channel: Arc<DataChannel>) -> Option<Arc<DataChannel>> {
        self.by_session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(session.to_owned(), channel)
    }

    fn restore_after_failed_attach(
        &self,
        session: &str,
        failed: &Arc<DataChannel>,
        previous: Option<Arc<DataChannel>>,
    ) {
        let mut map = self
            .by_session
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if map
            .get(session)
            .is_some_and(|existing| Arc::ptr_eq(existing, failed))
        {
            match previous {
                Some(prev) => {
                    map.insert(session.to_owned(), prev);
                }
                None => {
                    map.remove(session);
                }
            }
        }
        drop(map);
        failed.close();
    }

    fn remove_if_same(&self, session: &str, channel: &Arc<DataChannel>) -> bool {
        let mut map = self
            .by_session
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if map
            .get(session)
            .is_some_and(|existing| Arc::ptr_eq(existing, channel))
        {
            map.remove(session);
            true
        } else {
            false
        }
    }

    fn close_session(&self, session: &str) {
        let removed = self
            .by_session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(session);
        if let Some(channel) = removed {
            channel.close();
        }
    }

    fn close_all(&self) {
        let channels: Vec<Arc<DataChannel>> = self
            .by_session
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain()
            .map(|(_, ch)| ch)
            .collect();
        for channel in channels {
            channel.close();
        }
    }
}

/// Routes one session's output and end marker exclusively through its dedicated
/// data socket. A write stall or error detaches only that session.
fn data_sink(host: Weak<Host>, channel: Arc<DataChannel>) -> OutputSink {
    OutputSink::from_fn(move |session, data| {
        let result = match data {
            Some(bytes) => channel.send(
                HostFrame::Output {
                    session: session.to_owned(),
                },
                bytes.to_vec(),
            ),
            None => channel.send(
                HostFrame::End {
                    session: session.to_owned(),
                },
                Vec::new(),
            ),
        };
        if result.is_err() {
            if let Some(host) = host.upgrade() {
                host.detach_wedged_session(session, &channel);
            }
        }
        result
    })
    .relayed_to_views()
}

/// What a session stopped by the host's own signal hook ended with. The
/// system (a restart, a logout, `kill`) stopped the host, so the session
/// ended without the person asking: the ledger offers it to reopen.
pub(super) const HOST_SIGNALLED: &str =
    "The terminal host was stopped by the system (a restart, logout or kill) while this session ran.";

/// Puts [`HOST_SIGNALLED`] on an exit the signal hook caused. GitPulse ended
/// the session, but nobody chose to: without a reason the exit is
/// indistinguishable from a Close, which is never offered.
fn mark_signalled(payload: &mut crate::terminal::TerminalExitPayload, signalled: bool) {
    if signalled && payload.error.is_none() {
        payload.error = Some(HOST_SIGNALLED.to_owned());
    }
}

/// One session's events: loss goes exclusively on the session's dedicated data
/// socket; notices, scan drops, and durable exits travel on the control socket.
struct HostEvents {
    link: Arc<Link>,
    data_channels: Arc<DataChannels>,
    receipts: Arc<Receipts>,
    run_id: Option<String>,
    /// Set by the signal hook before it stops the sessions.
    signalled: Arc<AtomicBool>,
}

impl SessionEvents for HostEvents {
    fn loss(&self, loss: TerminalLossPayload) {
        if let Some(channel) = self.data_channels.get(&loss.id) {
            let _ = channel.send(HostFrame::Loss { loss }, Vec::new());
        }
    }

    fn notice(&self, notice: crate::alerts::Notice) {
        let notice = WireNotice::from_notice(&notice);
        let _ = self.link.send(&HostFrame::Notice { notice }, &[]);
    }

    fn scan_drops(&self, dropped: u64) {
        let _ = self.link.send(&HostFrame::ScanDrops { dropped }, &[]);
    }

    fn exit(&self, ended: SessionEnded) {
        let mut payload = ended.payload;
        mark_signalled(&mut payload, self.signalled.load(Ordering::SeqCst));
        let ended = WireEnded {
            payload,
            ended_by_gitpulse: ended.ended_by_gitpulse,
            program: ended.program,
            cwd: ended.cwd,
            run_id: self.run_id.clone(),
        };
        // On disk before anyone is told: an app that misses the frame (none
        // is connected, or it dies reading it) learns of it at its next start.
        if let Err(error) = self.receipts.exited(&ended) {
            log::error!(target: "terminal_host", "a session's exit could not be recorded: {error}");
        }
        if let Err(error) = self.link.send(&HostFrame::Exit { ended }, &[]) {
            log::info!(target: "terminal_host", "a session ended with no app to tell; its receipt is kept: {error}");
        }
    }
}

struct Host {
    engine: Engine,
    link: Arc<Link>,
    data_channels: Arc<DataChannels>,
    fd_budget: Arc<FdBudget>,
    data_write_deadline: Duration,
    receipts: Arc<Receipts>,
    /// Each session's saved output, or why the store could not be opened: a
    /// host that cannot keep transcripts still holds terminals, and says so
    /// when asked rather than answering as if it had looked.
    transcripts: Result<Arc<Transcripts>, String>,
    /// Test-only master holds (`Request::Hold`), released by `Release` or
    /// when the connection that took them ends.
    holds: Mutex<HashMap<String, engine::MasterHold>>,
    /// Set by a granted `Retire`: the accept loop ends.
    retire: AtomicBool,
    /// Wakes the accept loop when `retire` is set, when an introduction ends
    /// and when an app leaves, which it would otherwise find only at its next
    /// look.
    wake: crate::local_socket::Wake,
    /// Set by the signal hook before it stops every session, so their exits
    /// say the system stopped them ([`HOST_SIGNALLED`]).
    signalled: Arc<AtomicBool>,
}

impl Host {
    fn session_count(&self) -> usize {
        self.engine.lock_sessions().len()
    }

    fn open_data_channel(
        self: &Arc<Self>,
        session: &str,
    ) -> Result<(Arc<DataChannel>, OwnedFd), String> {
        let permit = self.fd_budget.try_acquire()?;
        let (server_stream, client_stream) =
            crate::procguard::with_inheritance_lock(UnixStream::pair)
                .map_err(|e| format!("failed to create session data socketpair: {e}"))?;
        // SAFETY: a valid descriptor, a correctly sized int option.
        let _ = unsafe {
            libc::setsockopt(
                client_stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVBUF,
                (&DATA_RECV_BUFFER_BYTES as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        let channel = DataChannel::spawn(
            Arc::downgrade(self),
            session.to_owned(),
            server_stream,
            permit,
            self.data_write_deadline,
        )?;
        Ok((channel, OwnedFd::from(client_stream)))
    }

    /// Detaches only `session` when its dedicated data socket hits
    /// `WRITE_DEADLINE` or breaks, leaving the control socket and every other
    /// session intact.
    fn detach_wedged_session(&self, session: &str, channel: &Arc<DataChannel>) {
        if self.data_channels.remove_if_same(session, channel) {
            channel.close();
            if let Err(error) = engine::detach_session(&self.engine, session) {
                log::debug!(
                    target: "terminal_host",
                    "failed to detach wedged session '{session}': {error}"
                );
            }
        }
    }

    fn control(
        self: &Arc<Self>,
        request: Request,
    ) -> Result<(serde_json::Value, Option<OwnedFd>), String> {
        match request {
            Request::Spawn { request } => {
                let session = request.session_id.clone();
                // Refused before a receipt is written or an FD is allocated: a
                // duplicate must not touch the live session's file or channel.
                if self.engine.lock_sessions().contains_key(&session) {
                    return Err(format!("Terminal session '{session}' already exists"));
                }
                let (channel, client_fd) = self.open_data_channel(&session)?;
                let prev_channel = self.data_channels.swap(&session, channel.clone());
                let program = request
                    .program
                    .clone()
                    .filter(|p| !p.trim().is_empty())
                    .unwrap_or_else(engine::default_shell);
                let place = match &request.place {
                    Place::Repo { repo_path, .. } => repo_path.clone(),
                    Place::Task { cwd } => cwd.clone(),
                };
                if let Err(error) =
                    self.receipts
                        .spawned(&session, request.run_id.as_deref(), &program, &place)
                {
                    self.data_channels.restore_after_failed_attach(
                        &session,
                        &channel,
                        prev_channel,
                    );
                    return Err(error);
                }
                // Armed before the fork, so the ring of a program that prints
                // and exits at once is already copying its first byte.
                if let Ok(transcripts) = &self.transcripts {
                    match transcripts.arm(&session, request.run_id.as_deref()) {
                        Ok(tap) => self.engine.ring_taps.arm(&session, tap),
                        // Another request is starting this very id; the engine
                        // refuses the second, and must not touch the first's.
                        Err(ArmError::Duplicate) => {
                            self.data_channels.restore_after_failed_attach(
                                &session,
                                &channel,
                                prev_channel,
                            );
                            return Err(format!("Terminal session '{session}' already exists"));
                        }
                        Err(ArmError::Closed) => {
                            log::warn!(target: "terminal_host", "a session starts without a transcript: the store has stopped")
                        }
                    }
                }
                let events = Arc::new(HostEvents {
                    link: self.link.clone(),
                    data_channels: self.data_channels.clone(),
                    receipts: self.receipts.clone(),
                    run_id: request.run_id.clone(),
                    signalled: self.signalled.clone(),
                });
                let sink = data_sink(Arc::downgrade(self), channel.clone());
                match engine::start_unobserved(&self.engine, request, sink, events) {
                    Ok(started) => {
                        if let Some(prev) = prev_channel {
                            prev.close();
                        }
                        let (process, process_error) = match started.process {
                            Ok(process) => (Some(process), None),
                            Err(error) => (None, Some(error)),
                        };
                        Ok((
                            json(proto::SpawnReply {
                                spawned: started.spawned,
                                process,
                                process_error,
                            })?,
                            Some(client_fd),
                        ))
                    }
                    Err(error) => {
                        self.data_channels.restore_after_failed_attach(
                            &session,
                            &channel,
                            prev_channel,
                        );
                        // Only a session whose reader never started has no
                        // exit coming; one that started reports its own.
                        self.engine.ring_taps.disarm(&session);
                        if !self.engine.lock_sessions().contains_key(&session) {
                            self.receipts.discard(&session);
                            if let Ok(transcripts) = &self.transcripts {
                                transcripts.discard(&session);
                            }
                        }
                        Err(error.into_message())
                    }
                }
            }
            Request::Detach { session } => {
                let detached = engine::detach_session(&self.engine, &session)?;
                self.data_channels.close_session(&session);
                ok_json(detached)
            }
            Request::DetachAll => {
                let count = engine::detach_all(&self.engine);
                self.data_channels.close_all();
                ok_json(count)
            }
            Request::Attach {
                session,
                rows,
                cols,
            } => {
                let (channel, client_fd) = self.open_data_channel(&session)?;
                let prev_channel = self.data_channels.swap(&session, channel.clone());
                let sink = data_sink(Arc::downgrade(self), channel.clone());
                match engine::attach_session(&self.engine, &session, rows, cols, sink) {
                    Ok(spawned) => {
                        if let Some(prev) = prev_channel {
                            prev.close();
                        }
                        let _ = channel.send(
                            HostFrame::ReplayEnd {
                                session: spawned.id.clone(),
                            },
                            Vec::new(),
                        );
                        Ok((json(spawned)?, Some(client_fd)))
                    }
                    Err(error) => {
                        self.data_channels.restore_after_failed_attach(
                            &session,
                            &channel,
                            prev_channel,
                        );
                        Err(error)
                    }
                }
            }
            Request::AttachTracked { run_id, rows, cols } => {
                let session_id = {
                    let listed = engine::list_sessions(&self.engine)?;
                    listed
                        .into_iter()
                        .find(|l| l.run_id.as_deref() == Some(run_id.as_str()) && !l.ending)
                        .map(|l| l.id)
                };
                let Some(session_id) = session_id else {
                    return ok_json(None::<proto::Spawned>);
                };
                let (channel, client_fd) = self.open_data_channel(&session_id)?;
                let prev_channel = self.data_channels.swap(&session_id, channel.clone());
                let sink = data_sink(Arc::downgrade(self), channel.clone());
                match engine::attach_tracked_session(&self.engine, &run_id, rows, cols, sink) {
                    Some(spawned) => {
                        if let Some(prev) = prev_channel {
                            prev.close();
                        }
                        let _ = channel.send(
                            HostFrame::ReplayEnd {
                                session: spawned.id.clone(),
                            },
                            Vec::new(),
                        );
                        Ok((json(Some(spawned))?, Some(client_fd)))
                    }
                    None => {
                        self.data_channels.restore_after_failed_attach(
                            &session_id,
                            &channel,
                            prev_channel,
                        );
                        ok_json(None::<proto::Spawned>)
                    }
                }
            }
            Request::Kill { session } => {
                engine::kill_session(&self.engine, &session)?;
                self.data_channels.close_session(&session);
                ok_json(())
            }
            Request::StopAll => {
                engine::shutdown_sessions(&self.engine)?;
                self.data_channels.close_all();
                ok_json(())
            }
            Request::List => ok_json(engine::list_sessions(&self.engine)?),
            Request::Context { session } => {
                ok_json(engine::session_context(&self.engine, &session)?)
            }
            Request::Foreground { session } => ok_json(crate::terminal::engine_foreground_fast(
                &self.engine,
                &session,
            )?),
            Request::ListeningPorts { session } => {
                ok_json(engine::session_listening_ports(&self.engine, &session)?)
            }
            Request::Receipts => ok_json(self.receipts.pending()),
            Request::Forget { session } => ok_json(self.receipts.forget(&session)?),
            Request::Transcript {
                session,
                max_bytes,
                redact,
                run_id,
            } => ok_json(match &self.transcripts {
                Ok(transcripts) => transcripts.read(&session, max_bytes, redact, run_id.as_deref()),
                Err(why) => TranscriptRead::Unreadable {
                    reason: format!("this host could not open its transcript store: {why}"),
                },
            }),
            Request::Telemetry { session } => {
                ok_json(engine::session_telemetry(&self.engine, &session))
            }
            Request::SetAgentMeta { session, meta } => {
                self.engine.record_agent_meta_local(&session, meta);
                ok_json(())
            }
            Request::OrchestrationSnapshot => {
                ok_json(engine::hosted_session_snapshot(&self.engine))
            }
            Request::Wakeups { session } => ok_json(engine::reader_wakeups(&self.engine, &session)),
            Request::Size { session } => ok_json(engine::pty_size(&self.engine, &session)?),
            Request::Hold { session } => {
                let hold = engine::hold_master(&self.engine, &session)?;
                if let Some(earlier) = self
                    .holds
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(session, hold)
                {
                    earlier.release();
                }
                ok_json(())
            }
            Request::Release { session } => {
                let hold = self
                    .holds
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&session);
                if let Some(hold) = hold {
                    hold.release();
                }
                ok_json(())
            }
            Request::Hello { .. }
            | Request::Retire
            | Request::Write { .. }
            | Request::Resize { .. }
            | Request::Ack { .. }
            | Request::Background { .. }
            | Request::Limit { .. }
            | Request::Stall { .. } => Err("not a control request".into()),
        }
    }

    /// One request: keystrokes and resizes on the session's own lanes, the
    /// cheap bookkeeping inline, everything else on the control pool, so a
    /// close waiting out its hangup grace never holds up typing.
    fn dispatch(self: &Arc<Self>, conn: &Arc<Conn>, id: u64, request: Request, payload: Vec<u8>) {
        match request {
            Request::Hello { .. } | Request::Retire => conn.reply(
                id,
                Err("this connection has already introduced itself".into()),
            ),
            // Inline: a counter update under a short lock. Answered, so an
            // acknowledgement the window refuses is refused to the view, as
            // in-process.
            Request::Ack { session, bytes } => {
                conn.reply(
                    id,
                    engine::acknowledge_output(&self.engine, &session, bytes)
                        .map(|()| serde_json::Value::Null),
                );
            }
            Request::Background { sessions } => {
                engine::set_background_sessions(&self.engine, &sessions);
                conn.reply(id, json(()));
            }
            Request::Limit { limit } => {
                self.engine.set_session_limit(limit);
                conn.reply(id, json(self.engine.session_limit()));
            }
            Request::Stall { ms } => {
                self.engine
                    .set_output_stall_timeout(Duration::from_millis(ms));
                conn.reply(id, json(()));
            }
            Request::Write { session } => {
                let lane = match self.engine.input_lane(&session) {
                    Ok(lane) => lane,
                    Err(error) => return conn.reply(id, Err(error)),
                };
                let (host, reply_to) = (self.clone(), conn.clone());
                let queued = lane.spawn("terminal_write", move || {
                    let written = engine::write_pty_bytes(&host.engine, &session, &payload);
                    reply_to.reply(id, written.clone().map(|()| serde_json::Value::Null));
                    written
                });
                if let Err(error) = queued {
                    conn.reply(id, Err(error));
                }
            }
            Request::Resize {
                session,
                rows,
                cols,
            } => {
                let lane = match self.engine.geometry_lane(&session) {
                    Ok(lane) => lane,
                    Err(error) => return conn.reply(id, Err(error)),
                };
                let (host, reply_to) = (self.clone(), conn.clone());
                let queued = lane.spawn("terminal_resize", move || {
                    let resized = engine::resize_session(&host.engine, &session, rows, cols);
                    reply_to.reply(id, resized.clone().map(|()| serde_json::Value::Null));
                    resized
                });
                if let Err(error) = queued {
                    conn.reply(id, Err(error));
                }
            }
            request => {
                let operation = operation_label(&request);
                let (host, reply_to) = (self.clone(), conn.clone());
                let queued = self.engine.control.spawn(operation, move || {
                    let (value, fd) = match host.control(request) {
                        Ok((value, fd)) => (Ok(value), fd),
                        Err(error) => (Err(error), None),
                    };
                    let outcome = value.as_ref().map(|_| ()).map_err(Clone::clone);
                    reply_to.reply_with_fd(id, value, fd);
                    outcome
                });
                if let Err(error) = queued {
                    conn.reply(id, Err(error));
                }
            }
        }
    }

    /// The connection ended. If it was the current one, every session loses its
    /// view, exactly as a page reload would, and keeps running.
    fn disconnected(&self, conn: &Arc<Conn>) {
        conn.close();
        {
            let mut state = self
                .link
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if !state.current.as_ref().is_some_and(|c| Arc::ptr_eq(c, conn)) {
                return;
            }
            state.current = None;
            state.disconnecting = true;
            self.link.changed.notify_all();
        }
        struct Finish<'a>(&'a Host);
        impl Drop for Finish<'_> {
            fn drop(&mut self) {
                {
                    let mut state = self
                        .0
                        .link
                        .state
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    state.disconnecting = false;
                    self.0.link.changed.notify_all();
                }
                // The host may now be idle; its idle clock starts from here,
                // not from whenever the accept loop next looks.
                self.0.wake.notify();
            }
        }
        let _finish = Finish(self);
        let detached = engine::detach_all(&self.engine);
        self.data_channels.close_all();
        let holds = std::mem::take(&mut *self.holds.lock().unwrap_or_else(PoisonError::into_inner));
        for (_, hold) in holds {
            hold.release();
        }
        log::info!(target: "terminal_host", "the app disconnected; {detached} session(s) left running");
    }
}

fn operation_label(request: &Request) -> &'static str {
    match request {
        Request::Spawn { .. } => "host_spawn",
        Request::Kill { .. } => "host_kill",
        Request::StopAll => "host_stop_all",
        Request::Attach { .. } | Request::AttachTracked { .. } => "host_attach",
        Request::Context { .. } => "host_context",
        Request::Foreground { .. } => "host_foreground",
        Request::Transcript { .. } => "host_transcript",
        Request::Telemetry { .. } => "host_telemetry",
        Request::SetAgentMeta { .. } => "host_agent_meta",
        Request::OrchestrationSnapshot => "host_orchestration_snapshot",
        Request::List => "host_list",
        _ => "host_control",
    }
}

fn json(value: impl Serialize) -> Result<serde_json::Value, String> {
    serde_json::to_value(value).map_err(|e| e.to_string())
}

fn ok_json(value: impl Serialize) -> Result<(serde_json::Value, Option<OwnedFd>), String> {
    Ok((json(value)?, None))
}

/// Serves one connection until it ends.
fn serve_connection(host: Arc<Host>, stream: UnixStream, introducing: Introducing) {
    if let Err(error) = prepare(&stream) {
        log::warn!(target: "terminal_host", "a connection could not be set up: {error}");
        return;
    }
    let conn = match Conn::new(&stream) {
        Ok(conn) => Arc::new(conn),
        Err(error) => {
            log::warn!(target: "terminal_host", "a connection could not be set up: {error}");
            return;
        }
    };
    let mut reader = BufReader::new(stream);
    let introduced = introduce(&host, &conn, &mut reader);
    drop(introducing);
    if !introduced {
        conn.close();
        return;
    }
    struct ActiveConn<'a>(&'a Host, &'a Arc<Conn>);
    impl Drop for ActiveConn<'_> {
        fn drop(&mut self) {
            self.0.disconnected(self.1);
        }
    }
    let _active = ActiveConn(&host, &conn);
    loop {
        let frame = match proto::read_frame(&mut reader) {
            Ok(Some(frame)) => frame,
            Ok(None) => break,
            Err(error) => {
                log::warn!(target: "terminal_host", "the app's connection ended: {error}");
                break;
            }
        };
        match proto::decode::<Envelope>(&frame.0) {
            Ok(envelope) => host.dispatch(&conn, envelope.id, envelope.request, frame.1),
            Err(error) => {
                // A frame this host cannot read means the two do not speak the
                // same protocol after all; carrying on would guess.
                log::warn!(target: "terminal_host", "an unreadable request ended the connection: {error}");
                break;
            }
        }
    }
}

/// What a host that has been granted a `Retire` answers a late hello with. The
/// app tells it from a refusal of the app itself, and starts another host.
pub(super) const RETIRING: &str = "This terminal host is retiring.";

/// The first frame: `hello` (become the connected app) or `retire`.
fn introduce(host: &Arc<Host>, conn: &Arc<Conn>, reader: &mut BufReader<UnixStream>) -> bool {
    let _ = reader.get_ref().set_read_timeout(Some(HELLO_DEADLINE));
    let first = proto::read_frame(reader)
        .ok()
        .flatten()
        .and_then(|(header, _)| proto::decode::<Envelope>(&header).ok());
    let _ = reader.get_ref().set_read_timeout(None);
    let Some(Envelope { id, request }) = first else {
        return false;
    };
    match request {
        Request::Hello { protocol, build } => {
            let mut state = host.link.wait_for_departing();
            if host.retire.load(Ordering::Acquire) {
                drop(state);
                conn.reply(id, Err(RETIRING.into()));
                return false;
            }
            if state.disconnecting || state.current.is_some() {
                drop(state);
                conn.reply(
                    id,
                    Err("Another Waylode window is connected to this terminal host.".into()),
                );
                return false;
            }
            conn.reply(
                id,
                json(Hello {
                    protocol: PROTOCOL,
                    build: crate::updates::CURRENT_VERSION.to_owned(),
                    pid: std::process::id(),
                    sessions: host.session_count(),
                }),
            );
            if protocol != PROTOCOL {
                log::warn!(target: "terminal_host", "an app speaking protocol {protocol} (build {build}) was turned away; this host speaks {PROTOCOL}");
                return false;
            }
            if build != crate::updates::CURRENT_VERSION {
                log::info!(target: "terminal_host", "app build {build} connected to host build {}", crate::updates::CURRENT_VERSION);
            }
            state.current = Some(conn.clone());
            host.link.visits.fetch_add(1, Ordering::Release);
            host.link.changed.notify_all();
            drop(state);
            true
        }
        Request::Retire => {
            // Decided under the link lock, which a hello also takes before it
            // admits an app: either the app is connected and the retire is
            // refused, or the retire is set and the hello is.
            let state = host.link.wait_for_departing();
            let sessions = host.session_count();
            let connected = state.disconnecting || state.current.is_some();
            let retired = sessions == 0 && !connected;
            if retired {
                host.retire.store(true, Ordering::Release);
            }
            drop(state);
            if retired {
                host.wake.notify();
            }
            conn.reply(id, json(Retired { retired, sessions }));
            false
        }
        _ => {
            conn.reply(id, Err("the first request must be hello".into()));
            false
        }
    }
}

fn prepare(stream: &UnixStream) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_write_timeout(Some(WRITE_DEADLINE))?;
    // SAFETY: a valid descriptor, a correctly sized int option.
    let rc = unsafe {
        libc::setsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            (&SEND_BUFFER_BYTES as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if rc != 0 {
        log::debug!(target: "terminal_host", "the send buffer was left at its default: {}", std::io::Error::last_os_error());
    }
    Ok(())
}

fn prepare_data_socket(stream: &UnixStream, write_deadline: Duration) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_write_timeout(Some(write_deadline))?;
    // SAFETY: a valid descriptor, a correctly sized int option.
    let rc = unsafe {
        libc::setsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            (&DATA_SEND_BUFFER_BYTES as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if rc != 0 {
        log::debug!(target: "terminal_host", "a data socket send buffer was left at its default: {}", std::io::Error::last_os_error());
    }
    Ok(())
}

/// Runs the host until it is idle long enough, retired, or signalled. Returns
/// the process exit code.
pub fn serve(config: ServeConfig) -> i32 {
    serve_with(config, Engine::default(), true, None, WRITE_DEADLINE)
}

#[cfg(test)]
pub(in crate::terminal) fn serve_for_unit_test(config: ServeConfig, engine: Engine) -> i32 {
    serve_with(config, engine, false, None, WRITE_DEADLINE)
}

#[cfg(test)]
pub(in crate::terminal) fn serve_for_unit_test_with_limits(
    config: ServeConfig,
    engine: Engine,
    data_socket_limit: Option<usize>,
    data_write_deadline: Duration,
) -> i32 {
    serve_with(
        config,
        engine,
        false,
        data_socket_limit,
        data_write_deadline,
    )
}

fn serve_with(
    config: ServeConfig,
    engine: Engine,
    install_shutdown_hook: bool,
    data_socket_limit: Option<usize>,
    data_write_deadline: Duration,
) -> i32 {
    if let Err(error) = crate::local_socket::private_dir(&config.dir) {
        eprintln!("waylode-ptyd: {error}");
        return exit_code::FAILED;
    }
    let _lock = match crate::daemon_lock::acquire_named(
        &config.dir,
        &super::lock_name(PROTOCOL),
        crate::updates::CURRENT_VERSION,
    ) {
        crate::daemon_lock::Acquire::Held(lock) => lock,
        crate::daemon_lock::Acquire::Occupied(owner) => {
            eprintln!(
                "waylode-ptyd: another terminal host (pid {:?}, build {:?}) already serves protocol {PROTOCOL} in {}",
                owner.pid,
                owner.version,
                config.dir.display()
            );
            return exit_code::OCCUPIED;
        }
        crate::daemon_lock::Acquire::Unavailable(error) => {
            eprintln!("waylode-ptyd: {error}");
            return exit_code::FAILED;
        }
    };
    let receipts = match Receipts::open(config.dir.join(super::RECEIPTS_DIR)) {
        Ok(receipts) => Arc::new(receipts),
        Err(error) => {
            eprintln!("waylode-ptyd: {error}");
            return exit_code::FAILED;
        }
    };
    let transcripts =
        Transcripts::open(config.dir.join(super::TRANSCRIPTS_DIR), Limits::default()).map(Arc::new);
    if let Err(error) = &transcripts {
        // Terminals still run; reads say why there is nothing to read.
        log::error!(target: "terminal_host", "session output will not be saved: {error}");
        eprintln!("waylode-ptyd: session output will not be saved: {error}");
    }
    let recovered = receipts.recover(&std::collections::HashSet::new());
    if recovered > 0 {
        log::warn!(target: "terminal_host", "{recovered} session(s) outlived by an earlier host were recorded as ended with it");
    }
    let socket = config.dir.join(super::socket_name(PROTOCOL));
    let listener = match crate::local_socket::bind_private(&socket, "terminal host socket") {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("waylode-ptyd: {error}");
            return exit_code::FAILED;
        }
    };
    let wake = match crate::local_socket::Wake::new() {
        Ok(wake) => wake,
        Err(error) => {
            eprintln!("waylode-ptyd: {error}");
            return exit_code::FAILED;
        }
    };
    let fd_budget = match data_socket_limit {
        Some(limit) => FdBudget::with_limit(limit),
        None => FdBudget::for_process(),
    };
    let host = Arc::new(Host {
        engine,
        link: Arc::default(),
        data_channels: Arc::default(),
        fd_budget,
        data_write_deadline,
        receipts,
        transcripts,
        holds: Mutex::default(),
        retire: AtomicBool::new(false),
        wake,
        signalled: Arc::new(AtomicBool::new(false)),
    });
    if install_shutdown_hook {
        let host = host.clone();
        crate::procguard::set_shutdown_hook(move || {
            log::info!(target: "terminal_host", "signalled: stopping every session");
            // Before the first session is stopped, so every exit says why.
            host.signalled.store(true, Ordering::SeqCst);
            if let Err(error) = engine::shutdown_sessions(&host.engine) {
                log::warn!(target: "terminal_host", "terminal shutdown incomplete: {error}");
            }
            // What the sessions printed while they were being stopped.
            if let Ok(transcripts) = &host.transcripts {
                if !transcripts.flush(Duration::from_secs(3)) {
                    log::warn!(target: "terminal_host", "saved output was still being written when the host stopped");
                }
            }
        });
    }
    log::info!(target: "terminal_host", "terminal host (protocol {PROTOCOL}, build {}) listening", crate::updates::CURRENT_VERSION);
    // SAFETY: `getuid` reads this process's real user id and cannot fail.
    let own = unsafe { libc::getuid() };
    let mut clock = IdleClock {
        since: Some(Instant::now()),
        visits_seen: 0,
    };
    let code = loop {
        if let Some(wakeups) = &config.wakeups {
            wakeups.fetch_add(1, Ordering::Relaxed);
        }
        if host.retire.load(Ordering::Acquire) {
            log::info!(target: "terminal_host", "retired by a newer app");
            break exit_code::IDLE;
        }
        let idle = host.link.is_idle() && host.session_count() == 0;
        let idle_for = clock.look(
            host.link.visits.load(Ordering::Acquire),
            idle,
            Instant::now(),
        );
        if idle_for.is_some_and(|idle_for| idle_for >= config.idle_exit) {
            log::info!(target: "terminal_host", "no app and no sessions for {:?}; exiting", config.idle_exit);
            break exit_code::IDLE;
        }
        let wait = accept_wait(idle_for, config.idle_exit);
        let ready = crate::local_socket::wait_readable_or_woken_within(
            listener.as_raw_fd(),
            host.wake.reader_fd(),
            Some(wait),
        );
        if ready.woken {
            host.wake.drain();
        }
        if !ready.listener {
            continue;
        }
        match crate::procguard::with_inheritance_lock(|| listener.accept()) {
            Ok((stream, _)) => {
                if crate::local_socket::peer_uid(&stream) != Some(own) {
                    log::warn!(target: "terminal_host", "a connection from another user was refused");
                    continue;
                }
                // Counted before the next look at the idle clock; if the thread
                // cannot start, the closure drops the count with it.
                let introducing = Introducing::begin(&host);
                let host = host.clone();
                if let Err(error) = crate::supervisor::spawn_one_of_many(
                    "terminal-host-connection",
                    "terminal host connection",
                    move || serve_connection(host, stream, introducing),
                ) {
                    log::warn!(target: "terminal_host", "a connection could not be served: {error}");
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) => {}
            Err(error) => {
                log::error!(target: "terminal_host", "the terminal host stopped accepting: {error}");
                break exit_code::FAILED;
            }
        }
    };
    drop(listener);
    // The shutdown hook holds the host for the life of the process, so the
    // store is stopped here, not by a drop: what is queued is written first.
    if let Ok(transcripts) = &host.transcripts {
        transcripts.shutdown();
    }
    // Only a socket, and only ours: a successor binding the path after this
    // host decided to go must keep it, and nothing but this host binds it
    // while the lock is held.
    let _ = std::fs::remove_file(&socket);
    code
}

#[cfg(test)]
mod tests {
    use super::{mark_signalled, HOST_SIGNALLED};
    use crate::terminal::session_ledger::{ExitFacts, NewSessionRow, SessionLedger};
    use crate::terminal::TerminalExitPayload;
    use crate::workbench::conversation::Transcript;

    const UUID: &str = "6f1c2a7e-0d4b-4c1e-9a55-3b0e8f2d9c11";

    /// The exit the signal hook's stop produces: GitPulse's own close of the
    /// session, reaped, with the hangup it sent.
    fn stopped_by_host() -> TerminalExitPayload {
        TerminalExitPayload {
            id: "term-1-1".into(),
            exit_code: None,
            signal: "Hangup: 1".into(),
            error: None,
            reaped: true,
            ended_by_gitpulse: true,
        }
    }

    fn offered_after(payload: &TerminalExitPayload) -> usize {
        let dir = tempfile::tempdir().unwrap();
        let ledger = SessionLedger::in_memory();
        let cwd = dir.path().to_string_lossy().into_owned();
        ledger.record_spawn(NewSessionRow {
            terminal_id: payload.id.clone(),
            launcher: "claude".into(),
            native_id: Some(UUID.into()),
            repo_path: cwd.clone(),
            start_dir: None,
            cwd,
            mode: None,
            reopen_row_id: None,
            parent_row_id: None,
        });
        ledger.record_exit(
            &payload.id,
            ExitFacts {
                ended_by_gitpulse: payload.ended_by_gitpulse,
                exit_code: payload.exit_code,
                signal: Some(payload.signal.as_str()).filter(|s| !s.is_empty()),
                error: payload.error.as_deref(),
                reaped: payload.reaped,
            },
        );
        ledger.view_with(|_, _| Transcript::Found).reopenable_count
    }

    /// A macOS restart or logout stops the host with a signal, and the hook
    /// ends every agent itself. Those agents must be offered after the
    /// restart: the person asked for none of it.
    #[test]
    fn agents_the_host_stops_on_a_system_signal_are_offered_after_the_restart() {
        let mut payload = stopped_by_host();
        mark_signalled(&mut payload, true);
        assert_eq!(payload.error.as_deref(), Some(HOST_SIGNALLED));
        assert_eq!(offered_after(&payload), 1, "a signalled stop is offered");
    }

    /// Without the reason the same exit is GitPulse's own close, which is
    /// withdrawn: the shape that lost every agent on a normal restart.
    #[test]
    fn the_same_stop_without_the_signal_is_a_close_and_is_not_offered() {
        let mut payload = stopped_by_host();
        mark_signalled(&mut payload, false);
        assert_eq!(payload.error, None);
        assert_eq!(offered_after(&payload), 0);
    }

    /// The defect: the accept loop woke every 250 ms to ask whether it was
    /// time to exit, four wakeups a second in a host doing nothing. An idle host
    /// now sleeps until its exit is due.
    #[test]
    fn an_idle_host_sleeps_until_it_is_due_to_exit() {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::{mpsc, Arc};
        use std::time::{Duration, Instant};
        let dir = tempfile::Builder::new()
            .prefix("ut")
            .tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap())
            .unwrap();
        let wakeups = Arc::new(AtomicU64::new(0));
        let config = super::ServeConfig {
            dir: dir.path().to_path_buf(),
            idle_exit: Duration::from_millis(1500),
            wakeups: Some(wakeups.clone()),
        };
        let (done, exited) = mpsc::channel();
        let started = Instant::now();
        crate::supervisor::spawn_one_of_many("unit-idle-ptyd", "unit test idle host", move || {
            let _ = done.send(super::serve_for_unit_test(
                config,
                crate::terminal::Engine::default(),
            ));
        })
        .unwrap();
        let code = exited.recv_timeout(Duration::from_secs(20)).unwrap();
        let lived = started.elapsed();
        assert_eq!(code, super::exit_code::IDLE);
        assert!(
            lived >= Duration::from_millis(1500),
            "exited before it was idle long enough: {lived:?}"
        );
        let laps = wakeups.load(Ordering::Relaxed);
        assert!(laps <= 3, "the accept loop woke {laps} times in {lived:?}");
    }

    /// The defect: an app that joined and left inside one idle sleep did not
    /// restart the idle clock (the loop saw an idle host both before and after
    /// the visit), so the host exited at its original deadline, possibly the
    /// moment the app left. The clock now restarts for every visit.
    #[test]
    fn an_app_visit_inside_one_idle_sleep_restarts_the_idle_clock() {
        use crate::terminal::host::proto::{decode, read_frame, write_frame, Envelope, Request};
        use std::os::unix::net::UnixStream;
        use std::sync::mpsc;
        use std::time::{Duration, Instant};
        let dir = tempfile::Builder::new()
            .prefix("ut")
            .tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap())
            .unwrap();
        let idle_exit = Duration::from_millis(2000);
        let config = super::ServeConfig {
            dir: dir.path().to_path_buf(),
            idle_exit,
            wakeups: None,
        };
        let (done, exited) = mpsc::channel();
        crate::supervisor::spawn_one_of_many(
            "unit-visit-ptyd",
            "unit test visited host",
            move || {
                let _ = done.send(super::serve_for_unit_test(
                    config,
                    crate::terminal::Engine::default(),
                ));
            },
        )
        .unwrap();
        let socket = dir
            .path()
            .join(crate::terminal::host::socket_name(super::PROTOCOL));
        let bound_by = Instant::now() + Duration::from_secs(10);
        while !socket.exists() && Instant::now() < bound_by {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(socket.exists(), "the host never bound its socket");
        // Three quarters of the idle limit pass before the visit.
        std::thread::sleep(Duration::from_millis(1500));
        {
            let mut stream = UnixStream::connect(&socket).unwrap();
            let hello = Envelope {
                id: 1,
                request: Request::Hello {
                    protocol: super::PROTOCOL,
                    build: crate::updates::CURRENT_VERSION.to_owned(),
                },
            };
            write_frame(&mut stream, &hello, &[]).unwrap();
            let (reply, _) = read_frame(&mut stream).unwrap().unwrap();
            assert!(decode::<serde_json::Value>(&reply)
                .unwrap()
                .get("ok")
                .is_some());
            // Short enough that the original deadline (500 ms away) is still
            // ahead when the app leaves.
            std::thread::sleep(Duration::from_millis(150));
        }
        let left = Instant::now();
        let code = exited.recv_timeout(Duration::from_secs(20)).unwrap();
        let after_leaving = left.elapsed();
        assert_eq!(code, super::exit_code::IDLE);
        assert!(
            after_leaving >= idle_exit - Duration::from_millis(300),
            "the host exited {after_leaving:?} after the app left; its idle clock did not restart"
        );
    }

    /// The visit counter alone: a visit that began and ended between two looks
    /// (idle on both) restarts the clock, which nothing else in the loop does
    /// once the connection's own wakes have been and gone.
    #[test]
    fn a_visit_between_two_looks_restarts_the_idle_clock_on_its_own() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let mut clock = super::IdleClock::default();
        assert_eq!(clock.look(0, true, start), Some(Duration::ZERO));
        assert_eq!(
            clock.look(0, true, start + Duration::from_secs(9)),
            Some(Duration::from_secs(9)),
            "no visit: the clock runs"
        );
        // Idle again, one visit later: the app came and went unseen.
        assert_eq!(
            clock.look(1, true, start + Duration::from_secs(10)),
            Some(Duration::ZERO),
            "a visit since the last look did not restart the idle clock"
        );
        assert_eq!(clock.look(1, false, start + Duration::from_secs(11)), None);
    }

    /// The departure wake alone: an app leaving must make the loop look at once
    /// (`Finish` in `disconnected`). Without it the idle clock starts up to
    /// `ACTIVE_LOOK` late, which a host with a long idle limit never shows.
    #[test]
    fn an_app_leaving_makes_the_accept_loop_look_at_once() {
        use crate::test_support::env::wait_until;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::Arc;
        use std::time::Duration;
        let laps = Arc::new(AtomicU64::new(0));
        // Long enough that the loop's own look is ACTIVE_LOOK away.
        let host = start_host(Duration::from_secs(60), Some(laps.clone()));
        let mut stream = std::os::unix::net::UnixStream::connect(&host.socket).unwrap();
        send_hello(&mut stream);
        assert!(read_reply(&mut stream).is_some_and(|r| r.get("ok").is_some()));
        // The laps the connection itself caused have happened by now; the next
        // timed look is two seconds off.
        assert!(wait_until(Duration::from_secs(5), || {
            let before = laps.load(Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(150));
            laps.load(Ordering::Relaxed) == before
        }));
        let before = laps.load(Ordering::Relaxed);
        drop(stream);
        assert!(
            wait_until(super::ACTIVE_LOOK / 2, || {
                laps.load(Ordering::Relaxed) > before
            }),
            "the accept loop did not look when the app left"
        );
    }

    /// What the wait must keep: an idle host's wait ends when its exit is due,
    /// and one with an app or sessions still looks again soon enough for the
    /// idle clock to start on time.
    #[test]
    fn the_accept_wait_is_the_time_left_when_idle_and_a_short_look_otherwise() {
        use std::time::Duration;
        let limit = Duration::from_secs(30);
        assert_eq!(
            super::accept_wait(Some(Duration::from_secs(10)), limit),
            Duration::from_secs(20)
        );
        assert_eq!(
            super::accept_wait(Some(limit + Duration::from_secs(1)), limit),
            Duration::from_millis(10),
            "an exit already due is not waited for"
        );
        assert_eq!(super::accept_wait(None, limit), Duration::from_secs(2));
        assert_eq!(
            super::accept_wait(None, Duration::from_millis(500)),
            Duration::from_millis(250),
            "a short limit is looked at within half of it"
        );
    }

    /// The defect: a granted `Retire` only set a flag, which the accept loop
    /// found at its next look. An idle host sleeps until its exit is due, so a
    /// retired host lingered (holding its lock and protocol socket) for the
    /// whole idle limit. The grant now wakes the loop, and the host ends at once.
    #[test]
    fn a_granted_retire_ends_a_host_asleep_until_its_idle_exit() {
        use crate::terminal::host::proto::{decode, read_frame, write_frame, Envelope, Request};
        use crate::test_support::env::{coverage_relaxed, wait_until};
        use std::os::unix::net::UnixStream;
        use std::sync::mpsc;
        use std::time::Duration;
        let dir = tempfile::Builder::new()
            .prefix("ut")
            .tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap())
            .unwrap();
        // Far past the test's own limit: only the wake can end the host in time.
        let config = super::ServeConfig {
            dir: dir.path().to_path_buf(),
            idle_exit: Duration::from_secs(120),
            wakeups: None,
        };
        let (done, exited) = mpsc::channel();
        crate::supervisor::spawn_one_of_many(
            "unit-retire-ptyd",
            "unit test retired host",
            move || {
                let _ = done.send(super::serve_for_unit_test(
                    config,
                    crate::terminal::Engine::default(),
                ));
            },
        )
        .unwrap();
        let socket = dir
            .path()
            .join(crate::terminal::host::socket_name(super::PROTOCOL));
        assert!(
            wait_until(Duration::from_secs(10), || socket.exists()),
            "the host never bound its socket"
        );
        let mut stream = UnixStream::connect(&socket).unwrap();
        write_frame(
            &mut stream,
            &Envelope {
                id: 1,
                request: Request::Retire,
            },
            &[],
        )
        .unwrap();
        let (reply, _) = read_frame(&mut stream).unwrap().unwrap();
        let reply = decode::<serde_json::Value>(&reply).unwrap();
        assert_eq!(
            reply.pointer("/ok/retired"),
            Some(&serde_json::Value::Bool(true)),
            "an idle host with no app grants the retire: {reply}"
        );
        let code = exited
            .recv_timeout(coverage_relaxed(Duration::from_secs(10)))
            .expect("the retired host kept sleeping until its idle exit");
        assert_eq!(code, super::exit_code::IDLE);
    }

    /// A host served on a private socket, for the tests that speak to it.
    struct TestHost {
        _dir: tempfile::TempDir,
        socket: std::path::PathBuf,
        exited: std::sync::mpsc::Receiver<i32>,
    }

    fn start_host(
        idle_exit: std::time::Duration,
        wakeups: Option<std::sync::Arc<std::sync::atomic::AtomicU64>>,
    ) -> TestHost {
        use crate::test_support::env::wait_until;
        use std::time::Duration;
        let dir = tempfile::Builder::new()
            .prefix("ut")
            .tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap())
            .unwrap();
        let config = super::ServeConfig {
            dir: dir.path().to_path_buf(),
            idle_exit,
            wakeups,
        };
        let (done, exited) = std::sync::mpsc::channel();
        crate::supervisor::spawn_one_of_many("unit-host-ptyd", "unit test host", move || {
            let _ = done.send(super::serve_for_unit_test(
                config,
                crate::terminal::Engine::default(),
            ));
        })
        .unwrap();
        let socket = dir
            .path()
            .join(crate::terminal::host::socket_name(super::PROTOCOL));
        assert!(
            wait_until(Duration::from_secs(10), || socket.exists()),
            "the host never bound its socket"
        );
        TestHost {
            _dir: dir,
            socket,
            exited,
        }
    }

    fn send_hello(stream: &mut std::os::unix::net::UnixStream) {
        use crate::terminal::host::proto::{write_frame, Envelope, Request};
        let hello = Envelope {
            id: 1,
            request: Request::Hello {
                protocol: super::PROTOCOL,
                build: crate::updates::CURRENT_VERSION.to_owned(),
            },
        };
        // A host that has already gone is the failure the callers assert on.
        let _ = write_frame(stream, &hello, &[]);
    }

    fn read_reply(stream: &mut std::os::unix::net::UnixStream) -> Option<serde_json::Value> {
        use crate::terminal::host::proto::{decode, read_frame};
        read_frame(stream)
            .ok()
            .flatten()
            .map(|(reply, _)| decode::<serde_json::Value>(&reply).unwrap())
    }

    /// The defect: an accepted connection was not counted until its hello
    /// completed. A host whose idle deadline fell between the accept and a
    /// slow hello (up to `HELLO_DEADLINE` later) found itself idle, exited, and
    /// then answered the hello OK. The connection now keeps the host alive from
    /// the moment it is accepted.
    #[test]
    fn a_connection_still_introducing_itself_keeps_the_host_alive_past_its_idle_exit() {
        use crate::test_support::env::wait_until;
        use std::sync::mpsc::TryRecvError;
        use std::time::Duration;
        let idle_exit = Duration::from_millis(300);
        let host = start_host(idle_exit, None);
        let mut stream = std::os::unix::net::UnixStream::connect(&host.socket).unwrap();
        // Several idle limits pass between the connect and the hello. Not
        // scaled: it is a delay, and the hello must still beat HELLO_DEADLINE.
        std::thread::sleep(Duration::from_millis(1500));
        send_hello(&mut stream);
        let reply = read_reply(&mut stream);
        assert_eq!(
            host.exited.try_recv(),
            Err(TryRecvError::Empty),
            "the host exited while a connection was still introducing itself (hello reply: {reply:?})"
        );
        assert!(
            reply.as_ref().is_some_and(|r| r.get("ok").is_some()),
            "the hello was not answered OK: {reply:?}"
        );
        // Once the app leaves, the host ends as it always did.
        drop(stream);
        let mut code = None;
        assert!(wait_until(Duration::from_secs(10), || {
            code = host.exited.try_recv().ok();
            code.is_some()
        }));
        assert_eq!(code, Some(super::exit_code::IDLE));
    }

    /// The defect: a granted `Retire` ended the host while another accepted
    /// connection was about to say hello, and nothing stopped that hello being
    /// answered OK. A retired host admits no app.
    #[test]
    fn a_hello_after_a_granted_retire_is_refused() {
        use crate::terminal::host::proto::{write_frame, Envelope, Request};
        use crate::test_support::env::coverage_relaxed;
        use std::time::Duration;
        let host = start_host(Duration::from_secs(120), None);
        // Accepted first (the backlog is in order), then silent.
        let mut late = std::os::unix::net::UnixStream::connect(&host.socket).unwrap();
        let mut retirer = std::os::unix::net::UnixStream::connect(&host.socket).unwrap();
        write_frame(
            &mut retirer,
            &Envelope {
                id: 1,
                request: Request::Retire,
            },
            &[],
        )
        .unwrap();
        let granted = read_reply(&mut retirer).expect("the retire was not answered");
        assert_eq!(
            granted.pointer("/ok/retired"),
            Some(&serde_json::Value::Bool(true))
        );
        assert_eq!(
            host.exited
                .recv_timeout(coverage_relaxed(Duration::from_secs(10))),
            Ok(super::exit_code::IDLE)
        );
        send_hello(&mut late);
        let reply = read_reply(&mut late);
        assert!(
            reply.as_ref().is_some_and(|r| r.get("ok").is_none()),
            "a retired host admitted an app: {reply:?}"
        );
    }

    /// A reason the session already carries is kept.
    #[test]
    fn a_signalled_exit_keeps_an_error_it_already_has() {
        let mut payload = stopped_by_host();
        payload.error = Some("PTY reader failed: x".into());
        mark_signalled(&mut payload, true);
        assert_eq!(payload.error.as_deref(), Some("PTY reader failed: x"));
    }

    fn trusted_repo_for_unit_test() -> tempfile::TempDir {
        use crate::procguard::LockedSpawn;
        crate::engine::process::run_process_with_unlimited_spawn_rate();
        let dir = tempfile::tempdir().unwrap();
        assert!(std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(dir.path())
            .status_locked()
            .unwrap()
            .success());
        let path = dir.path().to_str().unwrap();
        let preview = crate::repository_trust::inspect(path).unwrap();
        crate::repository_trust::grant(path, &preview.identity, true).unwrap();
        dir
    }

    /// When the host's data-socket FD budget is exhausted, new attachments or
    /// spawns fail gracefully with an error, and once an existing session
    /// detaches, its FD permit is released so new attachments succeed again.
    #[test]
    fn data_socket_fd_budget_refuses_new_attachments_and_recovers_after_detach() {
        use crate::terminal::host::client::HostConfig;
        use crate::terminal::{
            attach_session, detach_session, kill_session, spawn_session, KillOrigin, OutputSink,
            TerminalSessions,
        };
        use crate::test_support::env::wait_until;
        use std::time::Duration;

        let dir = tempfile::Builder::new()
            .prefix("fdb")
            .tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap())
            .unwrap();
        let config = super::ServeConfig {
            dir: dir.path().to_path_buf(),
            idle_exit: Duration::from_secs(5),
            wakeups: None,
        };
        let (done, _exited) = std::sync::mpsc::channel();
        crate::supervisor::spawn_one_of_many("unit-host-fd-budget", "unit test host", move || {
            let _ = done.send(super::serve_for_unit_test_with_limits(
                config,
                crate::terminal::Engine::default(),
                Some(1),
                super::WRITE_DEADLINE,
            ));
        })
        .unwrap();
        let socket = dir
            .path()
            .join(crate::terminal::host::socket_name(super::PROTOCOL));
        assert!(
            wait_until(Duration::from_secs(10), || socket.exists()),
            "the host never bound its socket"
        );

        let repo = trusted_repo_for_unit_test();
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let state = TerminalSessions::with_host(HostConfig {
            dir: dir.path().to_path_buf(),
            binary: None,
            idle_exit: Some(Duration::from_secs(5)),
            log_dir: Some(dir.path().join("logs")),
        });
        state.bind_app(app.handle());

        let first = spawn_session(
            app.handle(),
            &state,
            repo.path().to_str().unwrap(),
            24,
            80,
            Some("/bin/sh".into()),
            Some(vec!["-c".into(), "read x".into()]),
            None,
            OutputSink::events(app.handle()),
        )
        .unwrap()
        .id;

        // Budget is 1: a second attached spawn must be refused gracefully.
        let err = spawn_session(
            app.handle(),
            &state,
            repo.path().to_str().unwrap(),
            24,
            80,
            Some("/bin/sh".into()),
            Some(vec!["-c".into(), "read x".into()]),
            None,
            OutputSink::events(app.handle()),
        )
        .unwrap_err();
        assert!(
            err.message().contains("data socket limit"),
            "expected FD budget error, got: {}",
            err.message()
        );

        // Detaching releases the FD permit so re-attaching or spawning succeeds.
        assert!(detach_session(&state, &first).unwrap());
        attach_session(&state, &first, 24, 80, OutputSink::events(app.handle())).unwrap();
        assert!(detach_session(&state, &first).unwrap());

        let second = spawn_session(
            app.handle(),
            &state,
            repo.path().to_str().unwrap(),
            24,
            80,
            Some("/bin/sh".into()),
            Some(vec!["-c".into(), "read x".into()]),
            None,
            OutputSink::events(app.handle()),
        )
        .unwrap()
        .id;

        kill_session(&state, &first, KillOrigin::Unspecified).unwrap();
        kill_session(&state, &second, KillOrigin::Unspecified).unwrap();
    }

    /// `AttachTracked` delivers any ring-overflow loss notice and the full
    /// ordered replay on the newly attached data socket before live output
    /// resumes.
    #[test]
    fn attach_tracked_replays_loss_and_ordered_output_before_live_output() {
        use crate::terminal::host::client::HostConfig;
        use crate::terminal::{
            acknowledge_output, attach_tracked_session, detach_session, kill_session,
            session_identity::Launcher, spawn_tracked_session_isolated, KillOrigin, OutputSink,
            SessionObserver, TerminalExitPayload, TerminalSessions,
        };
        use crate::test_support::env::wait_until;
        use base64::engine::general_purpose::STANDARD;
        use base64::Engine;
        use std::sync::{Arc, Mutex};
        use std::time::Duration;
        use tauri::Listener;

        struct TestRunObserver(String);
        impl SessionObserver for TestRunObserver {
            fn run_id(&self) -> &str {
                &self.0
            }
            fn before_spawn(&self, _session_id: &str) -> Result<(), String> {
                Ok(())
            }
            fn started(
                &self,
                _session_id: &str,
                _process: Result<(u32, String), String>,
            ) -> Result<(), String> {
                Ok(())
            }
            fn spawn_failed(&self, _session_id: &str, _reason: &str) {}
            fn finished(&self, _payload: &TerminalExitPayload) {}
        }

        let host = start_host(Duration::from_secs(5), None);
        let repo = trusted_repo_for_unit_test();
        let app = tauri::test::mock_builder().build(crate::context()).unwrap();
        let state = TerminalSessions::with_host(HostConfig {
            dir: host._dir.path().to_path_buf(),
            binary: None,
            idle_exit: Some(Duration::from_secs(5)),
            log_dir: Some(host._dir.path().join("logs")),
        });
        state.bind_app(app.handle());

        let output: Arc<Mutex<Vec<u8>>> = Arc::default();
        let losses: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
        {
            let seen = output.clone();
            let acks = state.clone();
            app.listen_any("terminal-output", move |event| {
                let data: serde_json::Value = serde_json::from_str(event.payload()).unwrap();
                let id = data["id"].as_str().unwrap();
                let bytes = STANDARD.decode(data["data_b64"].as_str().unwrap()).unwrap();
                let _ = acknowledge_output(&acks, id, bytes.len());
                seen.lock().unwrap().extend_from_slice(&bytes);
            });
        }
        {
            let lost = losses.clone();
            app.listen_any("terminal-loss", move |event| {
                lost.lock()
                    .unwrap()
                    .push(serde_json::from_str(event.payload()).unwrap());
            });
        }

        let go_overflow = host._dir.path().join("go-overflow");
        let overflow_done = host._dir.path().join("overflow-done");
        let go_live = host._dir.path().join("go-live");
        let script = format!(
            "printf 'INIT-READY\\n'; \
             while [ ! -e '{}' ]; do sleep 0.02; done; \
             dd if=/dev/zero bs=4096 count=160 2>/dev/null | tr '\\0' 'X'; \
             printf '\\nTRACKED-REPLAY-1\\nTRACKED-REPLAY-2\\nTRACKED-REPLAY-3\\n'; \
             : > '{}'; \
             while [ ! -e '{}' ]; do sleep 0.02; done; \
             printf 'TRACKED-LIVE-AFTER\\n'; read x",
            go_overflow.display(),
            overflow_done.display(),
            go_live.display(),
        );
        let run_id = "run-tracked-replay-order";
        let id = spawn_tracked_session_isolated(
            app.handle(),
            &state,
            repo.path().to_str().unwrap(),
            24,
            80,
            Launcher::Shell,
            "/bin/sh".into(),
            vec!["-c".into(), script],
            OutputSink::events(app.handle()),
            Arc::new(TestRunObserver(run_id.into())),
            None,
        )
        .unwrap()
        .id;

        assert!(wait_until(Duration::from_secs(10), || {
            String::from_utf8_lossy(&output.lock().unwrap()).contains("INIT-READY")
        }));
        assert!(detach_session(&state, &id).unwrap());
        output.lock().unwrap().clear();
        losses.lock().unwrap().clear();

        // Trigger > 640 KiB of output while detached so the 512 KiB ring overflows.
        std::fs::write(&go_overflow, b"").unwrap();
        assert!(
            wait_until(Duration::from_secs(15), || overflow_done.exists()),
            "detached shell never finished printing overflow + sentinels"
        );
        // Give the PTY reader a brief moment to ingest the final sentinel lines.
        std::thread::sleep(Duration::from_millis(100));

        let attached =
            attach_tracked_session(&state, run_id, 24, 80, OutputSink::events(app.handle()))
                .unwrap();
        assert_eq!(attached.id, id);

        // Immediately after attach_tracked_session returns, the loss notice and
        // ordered replay must already be delivered.
        assert!(
            !losses.lock().unwrap().is_empty(),
            "expected a terminal-loss notice after ring overflow while detached"
        );
        let replayed = String::from_utf8_lossy(&output.lock().unwrap()).into_owned();
        let p1 = replayed
            .find("TRACKED-REPLAY-1")
            .expect("missing TRACKED-REPLAY-1");
        let p2 = replayed
            .find("TRACKED-REPLAY-2")
            .expect("missing TRACKED-REPLAY-2");
        let p3 = replayed
            .find("TRACKED-REPLAY-3")
            .expect("missing TRACKED-REPLAY-3");
        assert!(p1 < p2 && p2 < p3, "replay out of order: {replayed:?}");
        assert!(
            !replayed.contains("TRACKED-LIVE-AFTER"),
            "live output arrived before trigger"
        );

        // Now trigger live output and verify it arrives strictly after the replay.
        std::fs::write(&go_live, b"").unwrap();
        assert!(wait_until(Duration::from_secs(10), || {
            String::from_utf8_lossy(&output.lock().unwrap()).contains("TRACKED-LIVE-AFTER")
        }));
        let full = String::from_utf8_lossy(&output.lock().unwrap()).into_owned();
        let p3_full = full.find("TRACKED-REPLAY-3").unwrap();
        let p_live = full.find("TRACKED-LIVE-AFTER").unwrap();
        assert!(
            p3_full < p_live,
            "live output must follow replay: p3={p3_full}, p_live={p_live}"
        );

        kill_session(&state, &id, KillOrigin::Unspecified).unwrap();
    }
}
