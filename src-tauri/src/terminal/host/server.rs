//! `waylode-ptyd`: the process that holds the terminals.
//!
//! It runs the same engine the app runs in-process — `start_session`, the
//! reader, `OutputFlow`, `kill_session` — and serves **1 primary controller +
//! N concurrent observers/controllers** over a private same-UID Unix socket
//! (`getpeereid`/`SO_PEERCRED` enforced on every connection).
//!
//! Because the PTY masters live here, an app that quits, crashes or is killed
//! takes no session with it: when the last controller disconnects, the host
//! detaches every view, keeps reading into each session's ring, writes down
//! every exit, and waits for a controller to return.
//!
//! Each connection drains through its own priority [`Outbox`] that delivers
//! control RPC replies ahead of PTY output bursts, so a slow observer never
//! stalls interactive typing or PTY draining.

use super::cgroup::{self, CgroupPlan};
use super::proto::{
    self, CapabilityFlags, ClientRole, Envelope, Hello, HostFrame, Request, Retired,
    TranscriptRangeRead, TranscriptSubscriptionAck, WireEnded, WireNotice, AUTOMATIC_INPUT,
    MIN_SUPPORTED_PROTOCOL, PROTOCOL,
};
use super::receipts::Receipts;
use super::recovery::RecoveryTracker;
use super::transcripts::{ArmError, Limits, Transcripts};
use crate::terminal::{
    engine, Engine, OutputSink, Place, SessionEnded, SessionEvents, TerminalLossPayload,
    TranscriptRead,
};
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::BufReader;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How long a write to a peer may block before that peer is taken to be gone.
/// Each peer drains on its own writer thread, so a wedged observer never blocks
/// the primary controller or the PTY reader.
pub const WRITE_DEADLINE: Duration = Duration::from_secs(5);
/// How long a new connection has to introduce itself.
const HELLO_DEADLINE: Duration = Duration::from_secs(5);
/// How long `introduce` / `Retire` waits for a departing last controller to
/// finish its `detach_all` cleanup.
const DEPARTING_SETTLE: Duration = Duration::from_secs(2);
/// The default for how long a host with no connected peers and no sessions
/// waits before it exits.
pub const DEFAULT_IDLE_EXIT: Duration = Duration::from_secs(30);
/// Socket send buffer asked for: a few output messages, so a burst does not
/// make the writer wait on the peer's read loop for each one.
const SEND_BUFFER_BYTES: libc::c_int = 1024 * 1024;
/// Bounded low-priority output queue limits so a slow observer drops its own
/// backlog instead of stalling PTY draining or interactive control RPCs.
const OBSERVER_OUTBOX_MAX_FRAMES: usize = 64;
const OBSERVER_OUTBOX_MAX_BYTES: usize = 2 * 1024 * 1024;
const CONTROLLER_OUTBOX_MAX_FRAMES: usize = 512;
const CONTROLLER_OUTBOX_MAX_BYTES: usize = 16 * 1024 * 1024;
/// Bounded flush wait before closing a connection that only sent a single
/// refusal or `Retire` reply during handshake.
const HANDSHAKE_FLUSH_DEADLINE: Duration = Duration::from_millis(500);
/// Coalescing window for [`HostFrame::TranscriptAdvanced`] push notifications.
const TRANSCRIPT_NOTIFY_COALESCE: Duration = Duration::from_millis(50);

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

/// High-priority frame (control RPC reply or lifecycle event) queued ahead of
/// PTY output bursts, with an optional replay watermark (`after_low_seq`) so
/// `Attach` replies never overtake their own ring replay.
struct HighItem {
    frame: HostFrame,
    payload: Vec<u8>,
    after_low_seq: u64,
}

/// Low-priority PTY output chunk queued behind control replies.
struct LowItem {
    seq: u64,
    frame: HostFrame,
    payload: Vec<u8>,
}

#[derive(Default)]
struct OutboxState {
    high: VecDeque<HighItem>,
    low: VecDeque<LowItem>,
    low_bytes: usize,
    next_low_seq: u64,
    drained_low_seq: u64,
    dropped_output: u64,
    /// True while the writer thread has popped a frame and is still flushing
    /// it to the socket, so `wait_drained` never closes the stream mid-write.
    writing: bool,
    closed: bool,
}

/// Per-connection priority outbox: control RPC replies (`high`) always jump
/// ahead of PTY output bursts (`low`), except when a reply carries an explicit
/// `after_low_seq` watermark (ring replay on `Attach`/`AttachTracked`).
pub(crate) struct Outbox {
    state: Mutex<OutboxState>,
    changed: Condvar,
}

impl Default for Outbox {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            changed: Condvar::new(),
        }
    }
}

impl Outbox {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Current low-priority output sequence number (used as watermark for
    /// ordered `Attach` replies).
    pub(crate) fn current_low_seq(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .next_low_seq
    }

    /// Queues a high-priority control reply or lifecycle event ahead of any
    /// queued PTY output bursts.
    pub(crate) fn push_high(&self, frame: HostFrame, payload: Vec<u8>) -> Result<(), String> {
        self.push_high_after(frame, payload, 0)
    }

    /// Queues a high-priority frame that must not overtake low-priority frames
    /// numbered `<= after_low_seq` (ring replay barrier for `Attach`).
    pub(crate) fn push_high_after(
        &self,
        frame: HostFrame,
        payload: Vec<u8>,
        after_low_seq: u64,
    ) -> Result<(), String> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.closed {
            return Err("the peer's connection is closed".into());
        }
        state.high.push_back(HighItem {
            frame,
            payload,
            after_low_seq,
        });
        self.changed.notify_all();
        Ok(())
    }

    /// Queues a PTY output frame in the low-priority lane. When a slow peer's
    /// queue exceeds its bound, drops oldest low-priority output for that peer
    /// so PTY draining and other peers never stall.
    pub(crate) fn push_output(
        &self,
        frame: HostFrame,
        payload: Vec<u8>,
        role: ClientRole,
    ) -> Result<bool, String> {
        let (max_frames, max_bytes) = match role {
            ClientRole::Observer => (OBSERVER_OUTBOX_MAX_FRAMES, OBSERVER_OUTBOX_MAX_BYTES),
            ClientRole::Controller => (CONTROLLER_OUTBOX_MAX_FRAMES, CONTROLLER_OUTBOX_MAX_BYTES),
        };
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.closed {
            return Err("the peer's connection is closed".into());
        }
        let incoming_len = payload.len();
        let mut shed = false;
        while state.low.len() >= max_frames
            || (state.low_bytes.saturating_add(incoming_len) > max_bytes && !state.low.is_empty())
        {
            if let Some(dropped) = state.low.pop_front() {
                state.low_bytes = state.low_bytes.saturating_sub(dropped.payload.len());
                state.drained_low_seq = state.drained_low_seq.max(dropped.seq);
                state.dropped_output = state.dropped_output.saturating_add(1);
                shed = true;
            }
        }
        if incoming_len > max_bytes {
            state.dropped_output = state.dropped_output.saturating_add(1);
            return Ok(false);
        }
        state.next_low_seq = state.next_low_seq.saturating_add(1);
        let seq = state.next_low_seq;
        state.low_bytes = state.low_bytes.saturating_add(incoming_len);
        state.low.push_back(LowItem {
            seq,
            frame,
            payload,
        });
        self.changed.notify_all();
        Ok(!shed)
    }

    /// Pops the next frame to transmit, strictly prioritizing `high` unless
    /// `high.front()` waits on a replay watermark in `low`.
    pub(crate) fn pop_next(&self) -> Option<(HostFrame, Vec<u8>)> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let high_ready = state
                .high
                .front()
                .is_some_and(|item| item.after_low_seq <= state.drained_low_seq);
            if high_ready {
                let item = state.high.pop_front()?;
                state.writing = true;
                return Some((item.frame, item.payload));
            }
            if let Some(item) = state.low.pop_front() {
                state.low_bytes = state.low_bytes.saturating_sub(item.payload.len());
                state.drained_low_seq = state.drained_low_seq.max(item.seq);
                state.writing = true;
                return Some((item.frame, item.payload));
            }
            // If `low` is empty, any watermarked `high` frame is now ready.
            if let Some(item) = state.high.pop_front() {
                state.writing = true;
                return Some((item.frame, item.payload));
            }
            if state.closed {
                return None;
            }
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Marks the frame returned by [`Self::pop_next`] as written and flushed
    /// to the peer socket.
    pub(crate) fn mark_written(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.writing = false;
        if state.high.is_empty() && state.low.is_empty() {
            self.changed.notify_all();
        }
    }

    /// Waits up to `timeout` for all queued frames to be written and flushed.
    pub(crate) fn wait_drained(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        while !state.closed && (state.writing || !state.high.is_empty() || !state.low.is_empty()) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    pub(crate) fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.closed = true;
        self.changed.notify_all();
    }

    #[cfg(test)]
    pub(crate) fn dropped_output(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .dropped_output
    }
}

/// One connected peer (`Controller` or `Observer`) with its negotiated
/// protocol version and granted [`CapabilityFlags`].
struct Conn {
    id: u64,
    role: Mutex<ClientRole>,
    capabilities: Mutex<CapabilityFlags>,
    negotiated_protocol: AtomicU32,
    outbox: Arc<Outbox>,
    /// Kept to shut the connection down from any thread, which ends its read
    /// and write loops as well.
    control: UnixStream,
    closed: AtomicBool,
}

impl Conn {
    fn start(id: u64, stream: &UnixStream) -> std::io::Result<Arc<Self>> {
        let writer_stream = stream.try_clone()?;
        let control = stream.try_clone()?;
        let conn = Arc::new(Self {
            id,
            role: Mutex::new(ClientRole::Controller),
            capabilities: Mutex::new(CapabilityFlags::CONTROLLER_ALL),
            negotiated_protocol: AtomicU32::new(PROTOCOL),
            outbox: Arc::new(Outbox::new()),
            control,
            closed: AtomicBool::new(false),
        });
        let writer_conn = conn.clone();
        crate::supervisor::spawn_one_of_many(
            "terminal-host-writer",
            "terminal host writer",
            move || writer_loop(writer_conn, writer_stream),
        )
        .map_err(|err| std::io::Error::other(err.to_string()))?;
        Ok(conn)
    }

    fn role(&self) -> ClientRole {
        *self.role.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_role(&self, role: ClientRole) {
        *self.role.lock().unwrap_or_else(PoisonError::into_inner) = role;
    }

    fn capabilities(&self) -> CapabilityFlags {
        *self
            .capabilities
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn set_capabilities(&self, caps: CapabilityFlags) {
        *self
            .capabilities
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = caps;
    }

    fn set_negotiated_protocol(&self, protocol: u32) {
        self.negotiated_protocol.store(protocol, Ordering::Release);
    }

    fn send_high(&self, header: HostFrame, payload: Vec<u8>) -> Result<(), String> {
        if self.closed.load(Ordering::Acquire) {
            return Err("the peer's connection is closed".into());
        }
        self.outbox.push_high(header, payload)
    }

    fn send_output(&self, header: HostFrame, payload: Vec<u8>) -> Result<bool, String> {
        if self.closed.load(Ordering::Acquire) {
            return Err("the peer's connection is closed".into());
        }
        self.outbox.push_output(header, payload, self.role())
    }

    fn reply(&self, id: u64, result: Result<serde_json::Value, String>) {
        self.reply_after(id, result, 0);
    }

    fn reply_after(&self, id: u64, result: Result<serde_json::Value, String>, after_low_seq: u64) {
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
        if let Err(error) = self
            .outbox
            .push_high_after(frame, Vec::new(), after_low_seq)
        {
            log::debug!(target: "terminal_host", "a reply was not delivered to peer {}: {error}", self.id);
        }
    }

    fn flush_before_close(&self) {
        self.outbox.wait_drained(HANDSHAKE_FLUSH_DEADLINE);
    }

    fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            self.outbox.close();
            let _ = self.control.shutdown(std::net::Shutdown::Both);
        }
    }
}

fn writer_loop(conn: Arc<Conn>, mut stream: UnixStream) {
    while let Some((frame, payload)) = conn.outbox.pop_next() {
        let res = proto::write_frame(&mut stream, &frame, &payload);
        conn.outbox.mark_written();
        if let Err(error) = res {
            log::debug!(
                target: "terminal_host",
                "peer {} writer failed: {error}",
                conn.id
            );
            conn.close();
            break;
        }
    }
}

#[derive(Default)]
struct LinkState {
    next_id: u64,
    connections: HashMap<u64, Arc<Conn>>,
    primary_controller: Option<u64>,
    /// True while the last departing controller is running `detach_all` and
    /// releasing holds, so a reconnecting controller never attaches views
    /// before cleanup finishes.
    disconnecting: bool,
    /// Connections accepted whose first frame has not been dealt with. Each
    /// is an app that may be about to connect, so the host is not idle while
    /// any exist: a visit begins at the accept, not at the hello.
    introducing: usize,
}

/// Multi-client connection table: 1 primary controller + N concurrent
/// observers/controllers.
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
    fn next_conn_id(&self) -> u64 {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.next_id = state.next_id.saturating_add(1);
        state.next_id
    }

    fn is_idle(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.connections.is_empty() && !state.disconnecting && state.introducing == 0
    }

    fn wait_for_disconnecting(&self) -> std::sync::MutexGuard<'_, LinkState> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let settle_deadline = Instant::now() + DEPARTING_SETTLE;
        while state.disconnecting {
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

    fn register_locked(state: &mut LinkState, conn: &Arc<Conn>) {
        state.connections.insert(conn.id, conn.clone());
        if conn.role() == ClientRole::Controller && state.primary_controller.is_none() {
            state.primary_controller = Some(conn.id);
        }
    }

    fn update_role(&self, conn: &Arc<Conn>, new_role: ClientRole) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        conn.set_role(new_role);
        match new_role {
            ClientRole::Controller => {
                if state.primary_controller.is_none() {
                    state.primary_controller = Some(conn.id);
                }
            }
            ClientRole::Observer => {
                if state.primary_controller == Some(conn.id) {
                    state.primary_controller = state
                        .connections
                        .values()
                        .filter(|c| c.role() == ClientRole::Controller)
                        .map(|c| c.id)
                        .min();
                }
            }
        }
        self.changed.notify_all();
    }

    fn snapshot_peers(&self) -> Vec<Arc<Conn>> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .connections
            .values()
            .cloned()
            .collect()
    }

    fn broadcast_output(&self, session: &str, data: Option<&[u8]>) -> Result<(), String> {
        let peers = self.snapshot_peers();
        if peers.is_empty() {
            return Err("no Waylode app is connected".to_string());
        }
        let mut any_delivered = false;
        for peer in peers {
            let res = match data {
                Some(bytes) => peer
                    .send_output(
                        HostFrame::Output {
                            session: session.to_owned(),
                        },
                        bytes.to_vec(),
                    )
                    .map(|_| ()),
                None => peer.send_high(
                    HostFrame::End {
                        session: session.to_owned(),
                    },
                    Vec::new(),
                ),
            };
            if res.is_ok() {
                any_delivered = true;
            }
        }
        if any_delivered {
            Ok(())
        } else {
            Err("no live Waylode peer accepted terminal output".to_string())
        }
    }

    fn broadcast_event(&self, frame: HostFrame) -> Result<(), String> {
        let peers = self.snapshot_peers();
        if peers.is_empty() {
            return Err("no Waylode app is connected".to_string());
        }
        let mut any_delivered = false;
        for peer in peers {
            if peer.send_high(frame.clone(), Vec::new()).is_ok() {
                any_delivered = true;
            }
        }
        if any_delivered {
            Ok(())
        } else {
            Err("no live Waylode peer accepted terminal event".to_string())
        }
    }
}

/// Every session's output fans out to every connected peer via its priority
/// [`Outbox`]. With no peers connected, the engine has detached every session
/// and holds instead of sending, and its reader answers the program's queries.
/// The app answers them otherwise: its views, as they did before the host
/// existed, or the app itself for a request no view there was shown
/// (`HostClient`'s `output`).
fn link_sink(link: Arc<Link>) -> OutputSink {
    OutputSink::from_fn(move |session, data| link.broadcast_output(session, data))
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

/// Tracks whether the most recent input into a session was human typing or
/// [`AUTOMATIC_INPUT`], so automated injections never clear attention badges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct InputRecord {
    automatic: bool,
    last_human_at: Option<Instant>,
    automatic_count: u64,
    human_count: u64,
}

/// One session's events, as frames to every connected peer, and its exit on disk first.
struct HostEvents {
    link: Arc<Link>,
    receipts: Arc<Receipts>,
    recovery: Arc<RecoveryTracker>,
    cgroups: Arc<Mutex<HashMap<String, CgroupPlan>>>,
    run_id: Option<String>,
    /// Set by the signal hook before it stops the sessions.
    signalled: Arc<AtomicBool>,
}

impl SessionEvents for HostEvents {
    fn loss(&self, loss: TerminalLossPayload) {
        let _ = self.link.broadcast_event(HostFrame::Loss { loss });
    }

    fn notice(&self, notice: crate::alerts::Notice) {
        let notice = WireNotice::from_notice(&notice);
        let _ = self.link.broadcast_event(HostFrame::Notice { notice });
    }

    fn scan_drops(&self, dropped: u64) {
        let _ = self.link.broadcast_event(HostFrame::ScanDrops { dropped });
    }

    fn exit(&self, ended: SessionEnded) {
        let mut payload = ended.payload;
        if let Some(plan) = self
            .cgroups
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&payload.id)
        {
            cgroup::cleanup_terminal_cgroup(&plan);
        }
        let signalled = self.signalled.load(Ordering::SeqCst);
        mark_signalled(&mut payload, signalled);
        if ended.ended_by_gitpulse && !signalled {
            self.recovery.forget(&payload.id);
        } else {
            let decision = self.recovery.record_exit(&payload.id);
            log::debug!(
                target: "terminal_host",
                "session '{}' exited unexpectedly (failures={}, backoff={:?}, stable={})",
                payload.id,
                decision.consecutive_failures,
                decision.delay,
                decision.was_stable
            );
        }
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
        if let Err(error) = self.link.broadcast_event(HostFrame::Exit { ended }) {
            log::info!(target: "terminal_host", "a session ended with no peer to tell; its receipt is kept: {error}");
        }
    }
}

#[derive(Default)]
struct TranscriptNotifyState {
    /// `session_id -> set of subscribed peer connection ids`.
    subscribers: HashMap<String, HashSet<u64>>,
    /// `session_id -> latest monotonic byte offset` pending flush.
    pending: HashMap<String, u64>,
    /// Earliest timestamp when a pending batch was dirtied.
    first_dirty: Option<Instant>,
    shutdown: bool,
}

/// Coalesces transcript disk-append notifications per session over
/// [`TRANSCRIPT_NOTIFY_COALESCE`] (50 ms) and pushes
/// [`HostFrame::TranscriptAdvanced`] to subscribed peer connections.
#[derive(Default)]
struct TranscriptNotifier {
    state: Mutex<TranscriptNotifyState>,
    wake: Condvar,
}

impl TranscriptNotifier {
    fn subscribe(&self, conn_id: u64, session: &str) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .subscribers
            .entry(session.to_owned())
            .or_default()
            .insert(conn_id);
    }

    fn unsubscribe(&self, conn_id: u64, session: &str) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(peers) = state.subscribers.get_mut(session) {
            peers.remove(&conn_id);
            if peers.is_empty() {
                state.subscribers.remove(session);
            }
        }
    }

    fn remove_conn(&self, conn_id: u64) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.subscribers.retain(|_, peers| {
            peers.remove(&conn_id);
            !peers.is_empty()
        });
    }

    fn record_advance(&self, session: &str, offset: u64) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.shutdown {
            return;
        }
        let has_subs = state
            .subscribers
            .get(session)
            .is_some_and(|peers| !peers.is_empty());
        if !has_subs {
            return;
        }
        let entry = state.pending.entry(session.to_owned()).or_insert(0);
        if offset > *entry {
            *entry = offset;
        }
        if state.first_dirty.is_none() {
            state.first_dirty = Some(Instant::now());
            self.wake.notify_one();
        }
    }

    fn stop(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.shutdown = true;
        self.wake.notify_all();
    }

    fn start_flusher(self: &Arc<Self>, link: Arc<Link>) -> std::io::Result<JoinHandle<()>> {
        let notifier = self.clone();
        crate::supervisor::spawn_service("terminal-transcript-notify", move || {
            notifier.run(link.clone());
        })
        .map_err(|err| std::io::Error::other(err.to_string()))
    }

    fn run(&self, link: Arc<Link>) {
        loop {
            let batch: Vec<(String, u64, Vec<u64>)> = {
                let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                loop {
                    if state.shutdown {
                        return;
                    }
                    let Some(since) = state.first_dirty else {
                        state = self
                            .wake
                            .wait(state)
                            .unwrap_or_else(PoisonError::into_inner);
                        continue;
                    };
                    let elapsed = since.elapsed();
                    if elapsed < TRANSCRIPT_NOTIFY_COALESCE {
                        let (woken, _) = self
                            .wake
                            .wait_timeout(state, TRANSCRIPT_NOTIFY_COALESCE - elapsed)
                            .unwrap_or_else(PoisonError::into_inner);
                        state = woken;
                        continue;
                    }
                    state.first_dirty = None;
                    let pending = std::mem::take(&mut state.pending);
                    let mut out = Vec::with_capacity(pending.len());
                    for (session, offset) in pending {
                        if let Some(peers) = state.subscribers.get(&session) {
                            if !peers.is_empty() {
                                out.push((session, offset, peers.iter().copied().collect()));
                            }
                        }
                    }
                    break out;
                }
            };

            if batch.is_empty() {
                continue;
            }
            let conns: HashMap<u64, Arc<Conn>> = {
                let state = link.state.lock().unwrap_or_else(PoisonError::into_inner);
                state.connections.clone()
            };
            for (session, offset, peer_ids) in batch {
                for peer_id in peer_ids {
                    if let Some(conn) = conns.get(&peer_id) {
                        let _ = conn.outbox.push_high(
                            HostFrame::TranscriptAdvanced {
                                session: session.clone(),
                                offset,
                            },
                            Vec::new(),
                        );
                    }
                }
            }
        }
    }
}

struct Host {
    engine: Engine,
    link: Arc<Link>,
    receipts: Arc<Receipts>,
    recovery: Arc<RecoveryTracker>,
    /// Each session's saved output, or why the store could not be opened: a
    /// host that cannot keep transcripts still holds terminals, and says so
    /// when asked rather than answering as if it had looked.
    transcripts: Result<Arc<Transcripts>, String>,
    /// Coalesced push notifier for subscribed observer peers.
    transcript_notifier: Arc<TranscriptNotifier>,
    /// Test-only master holds (`Request::Hold`), scoped by owning connection id
    /// and released by `Release` or when that connection ends.
    holds: Mutex<HashMap<String, (u64, engine::MasterHold)>>,
    /// Per-terminal Linux delegated sub-cgroup plans (cleaned up on exit).
    cgroups: Arc<Mutex<HashMap<String, CgroupPlan>>>,
    /// Per-session tracking of human vs [`AUTOMATIC_INPUT`] writes.
    input_records: Mutex<HashMap<String, InputRecord>>,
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

    fn sink(&self) -> OutputSink {
        link_sink(self.link.clone())
    }

    fn record_write_input(&self, session: &str, flags: u32) {
        let automatic = (flags & AUTOMATIC_INPUT) != 0;
        let mut records = self
            .input_records
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = records.entry(session.to_owned()).or_default();
        entry.automatic = automatic;
        if automatic {
            entry.automatic_count = entry.automatic_count.saturating_add(1);
        } else {
            entry.human_count = entry.human_count.saturating_add(1);
            entry.last_human_at = Some(Instant::now());
        }
    }

    fn control(&self, conn: &Arc<Conn>, request: Request) -> Result<serde_json::Value, String> {
        let role = conn.role();
        let caps = conn.capabilities();
        match request {
            Request::Spawn { request } => {
                if !caps.has_full_control() {
                    return Err("observer connections may not spawn terminal sessions".into());
                }
                let session = request.session_id.clone();
                // Refused before a receipt is written: a duplicate must not
                // touch the live session's file.
                if self.engine.lock_sessions().contains_key(&session) {
                    return Err(format!("Terminal session '{session}' already exists"));
                }
                if let Err(remaining) = self.recovery.check_spawn(&session) {
                    return Err(format!(
                        "Terminal session '{session}' is in recovery backoff ({:.1}s remaining)",
                        remaining.as_secs_f64()
                    ));
                }
                let program = request
                    .program
                    .clone()
                    .filter(|p| !p.trim().is_empty())
                    .unwrap_or_else(engine::default_shell);
                let place = match &request.place {
                    Place::Repo { repo_path, .. } => repo_path.clone(),
                    Place::Task { cwd } => cwd.clone(),
                };
                self.receipts
                    .spawned(&session, request.run_id.as_deref(), &program, &place)?;
                // Armed before the fork, so the ring of a program that prints
                // and exits at once is already copying its first byte.
                if let Ok(transcripts) = &self.transcripts {
                    match transcripts.arm_scrubbed(&session, request.run_id.as_deref(), Vec::new())
                    {
                        Ok(tap) => self.engine.ring_taps.arm(&session, tap),
                        // Another request is starting this very id; the engine
                        // refuses the second, and must not touch the first's.
                        Err(ArmError::Duplicate) => {
                            return Err(format!("Terminal session '{session}' already exists"))
                        }
                        Err(ArmError::Closed) => {
                            log::warn!(target: "terminal_host", "a session starts without a transcript: the store has stopped")
                        }
                    }
                }
                let events = Arc::new(HostEvents {
                    link: self.link.clone(),
                    receipts: self.receipts.clone(),
                    recovery: self.recovery.clone(),
                    cgroups: self.cgroups.clone(),
                    run_id: request.run_id.clone(),
                    signalled: self.signalled.clone(),
                });
                match engine::start_unobserved(&self.engine, *request, self.sink(), events) {
                    Ok(started) => {
                        self.recovery.record_spawn(&session);
                        let (process, process_error) = match started.process {
                            Ok(process) => {
                                let plan =
                                    cgroup::attach_pid_to_terminal_cgroup(&session, process.0);
                                if matches!(plan, CgroupPlan::DelegatedSubCgroup { .. }) {
                                    self.cgroups
                                        .lock()
                                        .unwrap_or_else(PoisonError::into_inner)
                                        .insert(session.clone(), plan);
                                }
                                (Some(process), None)
                            }
                            Err(error) => (None, Some(error)),
                        };
                        json(proto::SpawnReply {
                            spawned: started.spawned,
                            process,
                            process_error,
                        })
                    }
                    Err(error) => {
                        // Only a session whose reader never started has no
                        // exit coming; one that started reports its own.
                        self.engine.ring_taps.disarm(&session);
                        if !self.engine.lock_sessions().contains_key(&session) {
                            self.recovery.record_exit(&session);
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
                if !caps.has_full_control() {
                    return json(false);
                }
                json(engine::detach_session(&self.engine, &session)?)
            }
            Request::DetachAll => {
                if !caps.has_full_control() {
                    return json(0usize);
                }
                json(engine::detach_all(&self.engine))
            }
            Request::Attach {
                session,
                rows,
                cols,
            } => {
                if role == ClientRole::Observer
                    || (!caps.has_full_control() && !caps.can_fit_to_phone_resize())
                {
                    // Observers subscribe to output without stealing PTY
                    // dimensions or detaching the primary controller's view
                    // (`herdr-core#69`).
                    let listed = engine::list_sessions(&self.engine)?;
                    let Some(info) = listed.into_iter().find(|s| s.id == session) else {
                        return Err(format!("Terminal session '{session}' has ended"));
                    };
                    return json(crate::terminal::TerminalSpawned {
                        id: info.id,
                        shell: info.shell,
                        cwd: info.cwd,
                        isolation: info.isolation,
                    });
                }
                json(engine::attach_session(
                    &self.engine,
                    &session,
                    rows,
                    cols,
                    self.sink(),
                )?)
            }
            Request::AttachTracked { run_id, rows, cols } => {
                if role == ClientRole::Observer
                    || (!caps.has_full_control() && !caps.can_fit_to_phone_resize())
                {
                    let listed = engine::list_sessions(&self.engine)?;
                    let found = listed
                        .into_iter()
                        .find(|s| s.run_id.as_deref() == Some(run_id.as_str()))
                        .map(|info| crate::terminal::TerminalSpawned {
                            id: info.id,
                            shell: info.shell,
                            cwd: info.cwd,
                            isolation: info.isolation,
                        });
                    return json(found);
                }
                json(engine::attach_tracked_session(
                    &self.engine,
                    &run_id,
                    rows,
                    cols,
                    self.sink(),
                ))
            }
            Request::Kill { session } => {
                if !caps.has_full_control() {
                    return Err("observer connections may not kill terminal sessions".into());
                }
                json(engine::kill_session(&self.engine, &session)?)
            }
            Request::StopAll => {
                if !caps.has_full_control() {
                    return Err("observer connections may not stop terminal sessions".into());
                }
                json(engine::shutdown_sessions(&self.engine)?)
            }
            Request::List => json(engine::list_sessions(&self.engine)?),
            Request::Context { session } => json(engine::session_context(&self.engine, &session)?),
            Request::Foreground { session } => json(crate::terminal::engine_foreground_fast(
                &self.engine,
                &session,
            )?),
            Request::ListeningPorts { session } => {
                json(engine::session_listening_ports(&self.engine, &session)?)
            }
            Request::Receipts => json(self.receipts.pending()),
            Request::Forget { session } => {
                if !caps.has_full_control() {
                    return json(());
                }
                json(self.receipts.forget(&session)?)
            }
            Request::Transcript {
                session,
                max_bytes,
                redact,
                run_id,
            } => json(match &self.transcripts {
                Ok(transcripts) => transcripts.read(&session, max_bytes, redact, run_id.as_deref()),
                Err(why) => TranscriptRead::Unreadable {
                    reason: format!("this host could not open its transcript store: {why}"),
                },
            }),
            Request::SubscribeTranscript { session } => {
                if !crate::terminal::is_session_id(&session) {
                    return Err(format!("{session:?} is not a session id"));
                }
                self.transcript_notifier.subscribe(conn.id, &session);
                let offset = match &self.transcripts {
                    Ok(transcripts) => transcripts.current_offset(&session),
                    Err(_) => 0,
                };
                json(TranscriptSubscriptionAck { session, offset })
            }
            Request::UnsubscribeTranscript { session } => {
                self.transcript_notifier.unsubscribe(conn.id, &session);
                json(())
            }
            Request::TranscriptRange {
                session,
                from_offset,
                max_bytes,
                redact,
                run_id,
            } => json(match &self.transcripts {
                Ok(transcripts) => transcripts.read_range(
                    &session,
                    from_offset,
                    max_bytes,
                    redact,
                    run_id.as_deref(),
                ),
                Err(why) => TranscriptRangeRead::Unreadable {
                    reason: format!("this host could not open its transcript store: {why}"),
                },
            }),
            Request::Telemetry { session } => {
                json(engine::session_telemetry(&self.engine, &session))
            }
            Request::SetAgentMeta { session, meta } => {
                if !caps.has_full_control() {
                    return Err("observer connections may not mutate agent metadata".into());
                }
                self.engine.record_agent_meta_local(&session, meta);
                json(())
            }
            Request::OrchestrationSnapshot => json(engine::hosted_session_snapshot(&self.engine)),
            Request::Wakeups { session } => json(engine::reader_wakeups(&self.engine, &session)),
            Request::Size { session } => json(engine::pty_size(&self.engine, &session)?),
            Request::Hold { session } => {
                if !caps.has_full_control() {
                    return Err("observer connections may not hold a PTY master".into());
                }
                let hold = engine::hold_master(&self.engine, &session)?;
                if let Some((_, earlier)) = self
                    .holds
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(session, (conn.id, hold))
                {
                    earlier.release();
                }
                json(())
            }
            Request::Release { session } => {
                let hold = self
                    .holds
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&session);
                if let Some((_, hold)) = hold {
                    hold.release();
                }
                json(())
            }
            Request::Hello { .. }
            | Request::HelloPeer { .. }
            | Request::SetRole { .. }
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
            Request::Hello { .. } | Request::HelloPeer { .. } | Request::Retire => conn.reply(
                id,
                Err("this connection has already introduced itself".into()),
            ),
            Request::SetRole { role } => {
                let caps = conn.capabilities();
                if role == ClientRole::Controller
                    && !caps.has_full_control()
                    && !caps.can_fit_to_phone_resize()
                {
                    return conn.reply(
                        id,
                        Err(
                            "observer connections without fit_to_phone_resize capability may not promote to controller"
                                .into(),
                        ),
                    );
                }
                // Role promotion for `fit_to_phone_resize` never escalates
                // `conn.capabilities()` to `full_control`.
                self.link.update_role(conn, role);
                conn.reply(id, json(role));
            }
            // Inline: a counter update under a short lock. Observers do not
            // credit the primary controller's flow window.
            Request::Ack { session, bytes } => {
                if !conn.capabilities().has_full_control() {
                    conn.reply(id, Ok(serde_json::Value::Null));
                    return;
                }
                conn.reply(
                    id,
                    engine::acknowledge_output(&self.engine, &session, bytes)
                        .map(|()| serde_json::Value::Null),
                );
            }
            Request::Background { sessions } => {
                if conn.capabilities().has_full_control() {
                    engine::set_background_sessions(&self.engine, &sessions);
                }
                conn.reply(id, json(()));
            }
            Request::Limit { limit } => {
                if !conn.capabilities().has_full_control() {
                    return conn.reply(
                        id,
                        Err("observer connections may not change session limits".into()),
                    );
                }
                self.engine.set_session_limit(limit);
                conn.reply(id, json(self.engine.session_limit()));
            }
            Request::Stall { ms } => {
                if !conn.capabilities().has_full_control() {
                    return conn.reply(
                        id,
                        Err("observer connections may not change stall timeouts".into()),
                    );
                }
                self.engine
                    .set_output_stall_timeout(Duration::from_millis(ms));
                conn.reply(id, json(()));
            }
            Request::Write { session, flags } => {
                if !conn.capabilities().can_write_input() {
                    return conn.reply(
                        id,
                        Err("observer connections are read-only and may not write to a PTY".into()),
                    );
                }
                let lane = match self.engine.input_lane(&session) {
                    Ok(lane) => lane,
                    Err(error) => return conn.reply(id, Err(error)),
                };
                self.record_write_input(&session, flags);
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
                // Observers (mobile/CLI watchers) never steal PTY dimensions
                // (`herdr-core#69`) unless explicitly promoted to Controller
                // with `fit_to_phone_resize` or `full_control`.
                let caps = conn.capabilities();
                let allowed = caps.has_full_control()
                    || (conn.role() == ClientRole::Controller && caps.can_fit_to_phone_resize());
                if !allowed {
                    return conn.reply(
                        id,
                        Err(
                            "observer connections may not resize PTY dimensions (herdr-core#69)"
                                .into(),
                        ),
                    );
                }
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
                let is_attach = matches!(
                    request,
                    Request::Attach { .. } | Request::AttachTracked { .. }
                );
                let operation = operation_label(&request);
                let (host, reply_to) = (self.clone(), conn.clone());
                let queued = self.engine.control.spawn(operation, move || {
                    let result = host.control(&reply_to, request);
                    let outcome = result.as_ref().map(|_| ()).map_err(Clone::clone);
                    if is_attach && result.is_ok() {
                        let watermark = reply_to.outbox.current_low_seq();
                        reply_to.reply_after(id, result, watermark);
                    } else {
                        reply_to.reply(id, result);
                    }
                    outcome
                });
                if let Err(error) = queued {
                    conn.reply(id, Err(error));
                }
            }
        }
    }

    /// A connection ended. Releases any holds owned by that connection, promotes
    /// a new primary controller if needed, and runs `detach_all` ONLY when the
    /// last controller has disconnected.
    fn disconnected(&self, conn: &Arc<Conn>) {
        conn.close();
        self.transcript_notifier.remove_conn(conn.id);
        let should_detach_all = {
            let mut state = self
                .link
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let Some(removed) = state.connections.remove(&conn.id) else {
                return;
            };
            let was_controller = removed.role() == ClientRole::Controller;
            if state.primary_controller == Some(conn.id) {
                state.primary_controller = state
                    .connections
                    .values()
                    .filter(|c| c.role() == ClientRole::Controller)
                    .map(|c| c.id)
                    .min();
            }
            let any_controller_left = state
                .connections
                .values()
                .any(|c| c.role() == ClientRole::Controller);
            let detach = was_controller && !any_controller_left;
            if detach {
                state.disconnecting = true;
            }
            self.link.changed.notify_all();
            detach
        };

        // Release only holds taken by this connection.
        {
            let mut holds = self.holds.lock().unwrap_or_else(PoisonError::into_inner);
            let mine: Vec<String> = holds
                .iter()
                .filter(|(_, (owner, _))| *owner == conn.id)
                .map(|(session, _)| session.clone())
                .collect();
            for session in mine {
                if let Some((_, hold)) = holds.remove(&session) {
                    hold.release();
                }
            }
        }

        if !should_detach_all {
            log::debug!(
                target: "terminal_host",
                "peer {} ({:?}) disconnected; remaining peers keep sessions active",
                conn.id,
                conn.role()
            );
            // The host may now be idle (the last peer was an observer); its
            // idle clock starts from here, not from the accept loop's next look.
            self.wake.notify();
            return;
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
        log::info!(target: "terminal_host", "the last controller disconnected; {detached} session(s) left running");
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
        Request::SubscribeTranscript { .. } => "host_subscribe_transcript",
        Request::UnsubscribeTranscript { .. } => "host_unsubscribe_transcript",
        Request::TranscriptRange { .. } => "host_transcript_range",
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

/// Verifies that `stream` belongs to the same effective Unix UID (`getpeereid`
/// on macOS / `SO_PEERCRED` on Linux).
fn verify_peer_uid(stream: &UnixStream, expected_uid: libc::uid_t) -> bool {
    crate::local_socket::peer_uid(stream) == Some(expected_uid)
}

/// Serves one connection until it ends.
fn serve_connection(
    host: Arc<Host>,
    stream: UnixStream,
    expected_uid: libc::uid_t,
    introducing: Introducing,
) {
    if !verify_peer_uid(&stream, expected_uid) {
        log::warn!(target: "terminal_host", "a connection from another user was refused");
        return;
    }
    if let Err(error) = prepare(&stream) {
        log::warn!(target: "terminal_host", "a connection could not be set up: {error}");
        return;
    }
    let conn_id = host.link.next_conn_id();
    let conn = match Conn::start(conn_id, &stream) {
        Ok(conn) => conn,
        Err(error) => {
            log::warn!(target: "terminal_host", "a connection could not be set up: {error}");
            return;
        }
    };
    let mut reader = BufReader::new(stream);
    let introduced = introduce(&host, &conn, &mut reader);
    drop(introducing);
    if !introduced {
        conn.flush_before_close();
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
                log::warn!(target: "terminal_host", "peer {} connection ended: {error}", conn.id);
                break;
            }
        };
        match proto::decode::<Envelope>(&frame.0) {
            Ok(envelope) => host.dispatch(&conn, envelope.id, envelope.request, frame.1),
            Err(error) => {
                // A frame this host cannot read means the two do not speak the
                // same protocol after all; carrying on would guess.
                log::warn!(target: "terminal_host", "an unreadable request ended peer {}: {error}", conn.id);
                break;
            }
        }
    }
}

/// What a host that has been granted a `Retire` answers a late hello with. The
/// app tells it from a refusal of the app itself, and starts another host.
pub(super) const RETIRING: &str = "This terminal host is retiring.";

/// The first frame: `hello` (`Controller`), `hello_peer` (explicit `ClientRole`),
/// or `retire`. Multi-client: concurrent controllers and observers are accepted
/// without single-client refusal.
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
        Request::Hello { protocol, build } => finish_hello(
            host,
            conn,
            id,
            protocol,
            None,
            None,
            &build,
            ClientRole::Controller,
            None,
            true,
        ),
        Request::HelloPeer {
            protocol,
            min_protocol,
            max_protocol,
            build,
            role,
            capabilities,
        } => finish_hello(
            host,
            conn,
            id,
            protocol,
            min_protocol,
            max_protocol,
            &build,
            role,
            capabilities,
            false,
        ),
        Request::Retire => {
            // Decided under the link lock, which a hello also takes before it
            // admits a peer: either a peer is connected and the retire is
            // refused, or the retire is set and the hello is.
            let state = host.link.wait_for_disconnecting();
            let sessions = host.session_count();
            let connected = state.disconnecting || !state.connections.is_empty();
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

#[allow(clippy::too_many_arguments)]
fn finish_hello(
    host: &Arc<Host>,
    conn: &Arc<Conn>,
    id: u64,
    protocol: u32,
    min_protocol: Option<u32>,
    max_protocol: Option<u32>,
    build: &str,
    role: ClientRole,
    requested_capabilities: Option<CapabilityFlags>,
    claim_exclusive_primary: bool,
) -> bool {
    let mut state = host.link.wait_for_disconnecting();
    if claim_exclusive_primary {
        if let Some(primary_id) = state.primary_controller {
            if let Some(primary) = state.connections.get(&primary_id).cloned() {
                if primary.closed.load(Ordering::Acquire)
                    || crate::local_socket::peer_hung_up_silently(&primary.control)
                {
                    primary.close();
                    drop(state);
                    state = host.link.wait_for_disconnecting();
                } else {
                    drop(state);
                    conn.reply(
                        id,
                        Err("Another Waylode window is connected to this terminal host.".into()),
                    );
                    return false;
                }
            }
        }
    }
    // A retired host admits no peer. Checked under the link lock, which a granted
    // `Retire` also decides under (see `introduce`).
    if host.retire.load(Ordering::Acquire) {
        drop(state);
        conn.reply(id, Err(RETIRING.into()));
        return false;
    }

    if claim_exclusive_primary {
        // Legacy `Request::Hello` keeps its frozen wire shape and exact
        // protocol match for daemon discovery and upgrade handshakes.
        conn.set_role(ClientRole::Controller);
        conn.set_capabilities(CapabilityFlags::CONTROLLER_ALL);
        conn.set_negotiated_protocol(PROTOCOL);
        conn.reply(
            id,
            json(Hello {
                protocol: PROTOCOL,
                build: crate::updates::CURRENT_VERSION.to_owned(),
                pid: std::process::id(),
                sessions: host.session_count(),
                negotiated_protocol: None,
                granted_capabilities: None,
            }),
        );
        if protocol != PROTOCOL {
            log::warn!(
                target: "terminal_host",
                "a peer speaking protocol {protocol} (build {build}) was turned away; this host speaks {PROTOCOL}"
            );
            return false;
        }
    } else {
        let negotiated = proto::negotiate_protocol(
            protocol,
            min_protocol,
            max_protocol,
            MIN_SUPPORTED_PROTOCOL,
            PROTOCOL,
        );
        let requested = requested_capabilities.unwrap_or_else(|| CapabilityFlags::for_role(role));
        let granted = requested.clamp_for_role(role);
        conn.set_role(role);
        conn.set_capabilities(granted);
        if let Some(proto_ver) = negotiated {
            conn.set_negotiated_protocol(proto_ver);
        }
        conn.reply(
            id,
            json(Hello {
                protocol: PROTOCOL,
                build: crate::updates::CURRENT_VERSION.to_owned(),
                pid: std::process::id(),
                sessions: host.session_count(),
                negotiated_protocol: negotiated,
                granted_capabilities: negotiated.map(|_| granted),
            }),
        );
        if negotiated.is_none() {
            log::warn!(
                target: "terminal_host",
                "a peer speaking protocol {protocol} (range {:?}..={:?}, build {build}) was turned away; this host supports {MIN_SUPPORTED_PROTOCOL}..={PROTOCOL}",
                min_protocol,
                max_protocol,
            );
            return false;
        }
    }

    if build != crate::updates::CURRENT_VERSION {
        log::info!(
            target: "terminal_host",
            "peer {} ({role:?}, build {build}) connected to host build {}",
            conn.id,
            crate::updates::CURRENT_VERSION
        );
    }
    Link::register_locked(&mut state, conn);
    // A visit restarts the idle clock even if it ends before the accept loop
    // next looks (see `IdleClock`).
    host.link.visits.fetch_add(1, Ordering::Release);
    host.link.changed.notify_all();
    drop(state);
    true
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

/// Runs the host until it is idle long enough, retired, or signalled. Returns
/// the process exit code.
pub fn serve(config: ServeConfig) -> i32 {
    serve_with(config, Engine::default(), true)
}

#[cfg(test)]
pub(in crate::terminal) fn serve_for_unit_test(config: ServeConfig, engine: Engine) -> i32 {
    serve_with(config, engine, false)
}

#[cfg(test)]
pub(crate) fn serve_for_crate_test(config: ServeConfig) -> i32 {
    serve_with(config, Engine::default(), false)
}

fn serve_with(config: ServeConfig, engine: Engine, install_shutdown_hook: bool) -> i32 {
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
    let link: Arc<Link> = Arc::default();
    let transcript_notifier = Arc::new(TranscriptNotifier::default());
    let notify_thread = match transcript_notifier.start_flusher(link.clone()) {
        Ok(handle) => Some(handle),
        Err(error) => {
            eprintln!("waylode-ptyd: {error}");
            return exit_code::FAILED;
        }
    };
    let advance_notifier = transcript_notifier.clone();
    let transcripts = Transcripts::open_with_observer(
        config.dir.join(super::TRANSCRIPTS_DIR),
        Limits::default(),
        Some(Arc::new(move |session, offset| {
            advance_notifier.record_advance(session, offset);
        })),
    )
    .map(Arc::new);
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
            transcript_notifier.stop();
            if let Some(handle) = notify_thread {
                let _ = handle.join();
            }
            eprintln!("waylode-ptyd: {error}");
            return exit_code::FAILED;
        }
    };
    let wake = match crate::local_socket::Wake::new() {
        Ok(wake) => wake,
        Err(error) => {
            transcript_notifier.stop();
            if let Some(handle) = notify_thread {
                let _ = handle.join();
            }
            eprintln!("waylode-ptyd: {error}");
            return exit_code::FAILED;
        }
    };
    let host = Arc::new(Host {
        engine,
        link,
        receipts,
        recovery: Arc::new(RecoveryTracker::new()),
        transcripts,
        transcript_notifier,
        holds: Mutex::default(),
        cgroups: Arc::default(),
        input_records: Mutex::default(),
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
    log::info!(target: "terminal_host", "terminal host (protocol {PROTOCOL}, build {}, multi-client) listening", crate::updates::CURRENT_VERSION);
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
            log::info!(target: "terminal_host", "no peer and no sessions for {:?}; exiting", config.idle_exit);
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
                if !verify_peer_uid(&stream, own) {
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
                    move || serve_connection(host, stream, own, introducing),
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
    host.transcript_notifier.stop();
    if let Some(handle) = notify_thread {
        let _ = handle.join();
    }
    // Only a socket, and only ours: a successor binding the path after this
    // host decided to go must keep it, and nothing but this host binds it
    // while the lock is held.
    let _ = std::fs::remove_file(&socket);
    code
}

#[cfg(test)]
mod tests {
    use super::{
        mark_signalled, serve_for_crate_test, serve_for_unit_test, Outbox, ServeConfig,
        HOST_SIGNALLED, OBSERVER_OUTBOX_MAX_FRAMES,
    };
    use crate::terminal::host::proto::{
        self, CapabilityFlags, ClientRole, Envelope, Hello, HostFrame, Request, AUTOMATIC_INPUT,
        MIN_SUPPORTED_PROTOCOL, PROTOCOL,
    };
    use crate::terminal::session_ledger::{ExitFacts, NewSessionRow, SessionLedger};
    use crate::terminal::{Engine, TerminalExitPayload};
    use crate::workbench::conversation::Transcript;
    use std::io::BufReader;
    use std::os::unix::net::UnixStream;
    use std::time::{Duration, Instant};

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
            runner: None,
            runner_session_id: None,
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

    #[test]
    fn outbox_prioritizes_control_replies_ahead_of_pty_output_bursts_and_bounds_observers() {
        let outbox = Outbox::new();
        for idx in 0..(OBSERVER_OUTBOX_MAX_FRAMES + 12) {
            let _ = outbox.push_output(
                HostFrame::Output {
                    session: "term-1".into(),
                },
                format!("chunk-{idx}").into_bytes(),
                ClientRole::Observer,
            );
        }
        assert_eq!(
            outbox.dropped_output(),
            12,
            "slow observer must shed oldest output rather than grow unbounded"
        );
        outbox
            .push_high(
                HostFrame::Reply {
                    id: 99,
                    ok: Some(serde_json::json!(true)),
                    error: None,
                },
                Vec::new(),
            )
            .unwrap();
        let (first, _) = outbox.pop_next().unwrap();
        assert!(
            matches!(first, HostFrame::Reply { id: 99, .. }),
            "control reply must preempt queued PTY output burst: got {first:?}"
        );
    }

    #[test]
    fn outbox_respects_replay_watermark_for_attach_replies() {
        let outbox = Outbox::new();
        outbox
            .push_output(
                HostFrame::Output {
                    session: "term-1".into(),
                },
                b"replay-1".to_vec(),
                ClientRole::Controller,
            )
            .unwrap();
        let watermark = outbox.current_low_seq();
        outbox
            .push_high_after(
                HostFrame::Reply {
                    id: 7,
                    ok: Some(serde_json::json!("attached")),
                    error: None,
                },
                Vec::new(),
                watermark,
            )
            .unwrap();
        outbox
            .push_output(
                HostFrame::Output {
                    session: "term-1".into(),
                },
                b"live-after".to_vec(),
                ClientRole::Controller,
            )
            .unwrap();

        let (f1, p1) = outbox.pop_next().unwrap();
        assert!(matches!(f1, HostFrame::Output { .. }));
        assert_eq!(p1, b"replay-1");
        let (f2, _) = outbox.pop_next().unwrap();
        assert!(matches!(f2, HostFrame::Reply { id: 7, .. }));
        let (f3, p3) = outbox.pop_next().unwrap();
        assert!(matches!(f3, HostFrame::Output { .. }));
        assert_eq!(p3, b"live-after");
    }

    fn rpc(
        stream: &mut UnixStream,
        reader: &mut BufReader<UnixStream>,
        id: u64,
        request: Request,
    ) -> HostFrame {
        proto::write_frame(stream, &Envelope { id, request }, &[]).unwrap();
        let (hdr, _) = proto::read_frame(reader).unwrap().unwrap();
        proto::decode::<HostFrame>(&hdr).unwrap()
    }

    #[test]
    fn multi_client_server_accepts_concurrent_controller_and_observer_and_blocks_observer_resize() {
        let base = std::env::temp_dir().canonicalize().unwrap();
        let dir = tempfile::Builder::new()
            .prefix("mc")
            .tempdir_in(base)
            .unwrap();
        let sock = dir
            .path()
            .join(crate::terminal::host::socket_name(PROTOCOL));
        let serve_cfg = ServeConfig {
            dir: dir.path().to_path_buf(),
            idle_exit: Duration::from_millis(300),
            wakeups: None,
        };
        let handle = std::thread::spawn(move || serve_for_unit_test(serve_cfg, Engine::default()));

        // Wait for socket without a sub-100ms sleep.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut controller = loop {
            match UnixStream::connect(&sock) {
                Ok(s) => break s,
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(e) => panic!("host socket never appeared: {e}"),
            }
        };
        let mut ctrl_reader = BufReader::new(controller.try_clone().unwrap());
        let reply = rpc(
            &mut controller,
            &mut ctrl_reader,
            1,
            Request::Hello {
                protocol: PROTOCOL,
                build: "1.0.0".into(),
            },
        );
        let HostFrame::Reply {
            ok: Some(v),
            error: None,
            ..
        } = reply
        else {
            panic!("controller hello failed: {reply:?}");
        };
        let hello: Hello = serde_json::from_value(v).unwrap();
        assert_eq!(hello.protocol, PROTOCOL);

        // Second concurrent connection as Observer succeeds immediately (no takeover!).
        let mut observer = UnixStream::connect(&sock).unwrap();
        let mut obs_reader = BufReader::new(observer.try_clone().unwrap());
        let obs_reply = rpc(
            &mut observer,
            &mut obs_reader,
            1,
            Request::HelloPeer {
                protocol: PROTOCOL,
                min_protocol: None,
                max_protocol: None,
                build: "1.0.0".into(),
                role: ClientRole::Observer,
                capabilities: None,
            },
        );
        assert!(
            matches!(
                obs_reply,
                HostFrame::Reply {
                    ok: Some(_),
                    error: None,
                    ..
                }
            ),
            "concurrent observer must be accepted without single-client refusal: {obs_reply:?}"
        );

        // Third concurrent connection as a secondary Controller peer succeeds!
        let mut ctrl2 = UnixStream::connect(&sock).unwrap();
        let mut ctrl2_reader = BufReader::new(ctrl2.try_clone().unwrap());
        let ctrl2_reply = rpc(
            &mut ctrl2,
            &mut ctrl2_reader,
            1,
            Request::HelloPeer {
                protocol: PROTOCOL,
                min_protocol: None,
                max_protocol: None,
                build: "1.0.0".into(),
                role: ClientRole::Controller,
                capabilities: None,
            },
        );
        assert!(
            matches!(
                ctrl2_reply,
                HostFrame::Reply {
                    ok: Some(_),
                    error: None,
                    ..
                }
            ),
            "second controller peer must be accepted concurrently: {ctrl2_reply:?}"
        );

        // Observer Resize MUST be refused (`herdr-core#69`).
        let resize_reply = rpc(
            &mut observer,
            &mut obs_reader,
            2,
            Request::Resize {
                session: "term-1".into(),
                rows: 40,
                cols: 120,
            },
        );
        assert!(
            matches!(resize_reply, HostFrame::Reply { error: Some(ref e), .. } if e.contains("observer")),
            "observer resize must be refused: {resize_reply:?}"
        );

        // Observer Write MUST be refused.
        let write_reply = rpc(
            &mut observer,
            &mut obs_reader,
            3,
            Request::Write {
                session: "term-1".into(),
                flags: AUTOMATIC_INPUT,
            },
        );
        assert!(
            matches!(write_reply, HostFrame::Reply { error: Some(ref e), .. } if e.contains("read-only")),
            "observer write must be refused: {write_reply:?}"
        );

        // Observer List succeeds concurrently alongside controllers.
        let list_reply = rpc(&mut observer, &mut obs_reader, 4, Request::List);
        assert!(matches!(
            list_reply,
            HostFrame::Reply {
                ok: Some(_),
                error: None,
                ..
            }
        ));

        drop(observer);
        drop(obs_reader);
        drop(ctrl2);
        drop(ctrl2_reader);
        drop(controller);
        drop(ctrl_reader);
        let code = handle.join().unwrap();
        assert_eq!(code, super::exit_code::IDLE);
    }

    #[test]
    fn hello_peer_negotiates_protocol_5_and_mobile_interactive_capabilities() {
        let dir = tempfile::tempdir().unwrap();
        let host_dir = dir.path().to_path_buf();
        let sock = host_dir.join(crate::terminal::host::socket_name(PROTOCOL));
        let serve_dir = host_dir.clone();
        let handle = std::thread::spawn(move || {
            serve_for_crate_test(ServeConfig {
                dir: serve_dir,
                idle_exit: Duration::from_millis(120),
                wakeups: None,
            })
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while !sock.exists() {
            assert!(Instant::now() < deadline, "host did not bind socket");
            std::thread::sleep(Duration::from_millis(10));
        }

        let rpc = |stream: &mut UnixStream,
                   reader: &mut BufReader<UnixStream>,
                   id: u64,
                   request: Request|
         -> HostFrame {
            proto::write_frame(stream, &Envelope { id, request }, b"").unwrap();
            loop {
                let (hdr, _payload) = proto::read_frame(reader).unwrap().expect("eof");
                let frame: HostFrame = proto::decode(&hdr).unwrap();
                if matches!(frame, HostFrame::Reply { id: rid, .. } if rid == id) {
                    return frame;
                }
            }
        };

        // 1. Legacy protocol-5 peer negotiates cleanly with protocol-6 daemon.
        let mut peer5 = UnixStream::connect(&sock).unwrap();
        let mut peer5_reader = BufReader::new(peer5.try_clone().unwrap());
        let reply5 = rpc(
            &mut peer5,
            &mut peer5_reader,
            1,
            Request::HelloPeer {
                protocol: 5,
                min_protocol: None,
                max_protocol: None,
                build: "legacy-mobile-0.1".into(),
                role: ClientRole::Observer,
                capabilities: None,
            },
        );
        let HostFrame::Reply {
            ok: Some(val),
            error: None,
            ..
        } = reply5
        else {
            panic!("expected protocol-5 peer to negotiate cleanly: {reply5:?}");
        };
        let hello5: Hello = serde_json::from_value(val).unwrap();
        assert_eq!(hello5.protocol, PROTOCOL);
        assert_eq!(hello5.negotiated_protocol, Some(5));
        assert_eq!(
            hello5.granted_capabilities,
            Some(CapabilityFlags::READ_ONLY)
        );
        // Confirm the connection stayed alive by listing sessions.
        assert!(matches!(
            rpc(&mut peer5, &mut peer5_reader, 2, Request::List),
            HostFrame::Reply {
                ok: Some(_),
                error: None,
                ..
            }
        ));

        // 2. Unsupported protocol-4 peer is rejected and disconnected.
        let mut peer4 = UnixStream::connect(&sock).unwrap();
        let mut peer4_reader = BufReader::new(peer4.try_clone().unwrap());
        let reply4 = rpc(
            &mut peer4,
            &mut peer4_reader,
            1,
            Request::HelloPeer {
                protocol: 4,
                min_protocol: None,
                max_protocol: None,
                build: "ancient".into(),
                role: ClientRole::Observer,
                capabilities: None,
            },
        );
        let HostFrame::Reply {
            ok: Some(val4),
            error: None,
            ..
        } = reply4
        else {
            panic!("expected hello reply before disconnect: {reply4:?}");
        };
        let hello4: Hello = serde_json::from_value(val4).unwrap();
        assert_eq!(hello4.negotiated_protocol, None);
        assert_eq!(hello4.granted_capabilities, None);
        assert!(
            proto::read_frame(&mut peer4_reader).unwrap().is_none(),
            "unsupported protocol-4 peer must be closed after hello reply"
        );

        // 3. Mobile interactive peer (Observer + MOBILE_INTERACTIVE, even requesting full_control)
        // gets clamped to MOBILE_INTERACTIVE, can Write + SetRole(Controller) + Resize,
        // but Kill and Spawn remain rejected.
        let mut mobile = UnixStream::connect(&sock).unwrap();
        let mut mobile_reader = BufReader::new(mobile.try_clone().unwrap());
        let mobile_reply = rpc(
            &mut mobile,
            &mut mobile_reader,
            1,
            Request::HelloPeer {
                protocol: PROTOCOL,
                min_protocol: Some(MIN_SUPPORTED_PROTOCOL),
                max_protocol: Some(PROTOCOL),
                build: "waylode-mobile".into(),
                role: ClientRole::Observer,
                capabilities: Some(CapabilityFlags::CONTROLLER_ALL),
            },
        );
        let HostFrame::Reply {
            ok: Some(mval),
            error: None,
            ..
        } = mobile_reply
        else {
            panic!("mobile handshake failed: {mobile_reply:?}");
        };
        let mhello: Hello = serde_json::from_value(mval).unwrap();
        assert_eq!(mhello.negotiated_protocol, Some(PROTOCOL));
        assert_eq!(
            mhello.granted_capabilities,
            Some(CapabilityFlags::MOBILE_INTERACTIVE),
            "observer role must clamp out full_control"
        );

        // Write is allowed by capability (fails only with missing session, NOT read-only).
        let write_reply = rpc(
            &mut mobile,
            &mut mobile_reader,
            2,
            Request::Write {
                session: "missing-term".into(),
                flags: 0,
            },
        );
        assert!(
            matches!(write_reply, HostFrame::Reply { error: Some(ref e), .. } if !e.contains("read-only")),
            "mobile write should pass capability check: {write_reply:?}"
        );

        // Promote to Controller for FitToPhone resize succeeds without escalating full_control.
        let promote = rpc(
            &mut mobile,
            &mut mobile_reader,
            3,
            Request::SetRole {
                role: ClientRole::Controller,
            },
        );
        assert!(
            matches!(
                promote,
                HostFrame::Reply {
                    ok: Some(_),
                    error: None,
                    ..
                }
            ),
            "mobile fit-to-phone promotion must succeed: {promote:?}"
        );

        // Resize passes capability check after promotion (only fails on missing session).
        let resize_reply = rpc(
            &mut mobile,
            &mut mobile_reader,
            4,
            Request::Resize {
                session: "missing-term".into(),
                rows: 30,
                cols: 80,
            },
        );
        assert!(
            matches!(resize_reply, HostFrame::Reply { error: Some(ref e), .. } if !e.contains("herdr-core#69")),
            "mobile resize after SetRole(Controller) must pass capability check: {resize_reply:?}"
        );

        // Kill MUST still be rejected even after SetRole(Controller)!
        let kill_reply = rpc(
            &mut mobile,
            &mut mobile_reader,
            5,
            Request::Kill {
                session: "missing-term".into(),
            },
        );
        assert!(
            matches!(kill_reply, HostFrame::Reply { error: Some(ref e), .. } if e.contains("kill")),
            "mobile Kill must remain rejected: {kill_reply:?}"
        );

        drop(mobile);
        drop(mobile_reader);
        drop(peer4);
        drop(peer4_reader);
        drop(peer5);
        drop(peer5_reader);
        let code = handle.join().unwrap();
        assert_eq!(code, super::exit_code::IDLE);
    }

    #[test]
    fn autostart_scrub_removes_all_inherited_agent_env_vars() {
        let mut cmd = std::process::Command::new("env");
        for var in crate::terminal::host::client::AUTOSTART_SCRUBBED_ENV {
            cmd.env(var, "leaked");
        }
        crate::terminal::host::client::apply_autostart_env_scrub(&mut cmd);
        let removed: Vec<String> = cmd
            .get_envs()
            .filter(|(_, v)| v.is_none())
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        for var in crate::terminal::host::client::AUTOSTART_SCRUBBED_ENV {
            assert!(
                removed.iter().any(|k| k == var),
                "expected {var} to be scrubbed on autostart: {removed:?}"
            );
        }
    }

    #[test]
    fn request_spawn_refuses_paused_or_unreadable_team_kill_switch_without_writing_receipt() {
        use crate::terminal::{Place, SpawnRequest};

        let world = crate::team::test_support::world();
        crate::team::test_support::enable(&world);
        crate::team::test_support::attach_and_pause(&world, true);

        let serial = crate::test_support::env::env_serial();
        let _env_guard = crate::test_support::env::bind_env(&serial).set(
            crate::tool_config::TOOL_CONFIG_ENV,
            world.paths.tools.as_ref().unwrap(),
        );

        let base = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let dir = tempfile::Builder::new()
            .prefix("ptyd-ks-")
            .tempdir_in(base)
            .unwrap();
        let sock = dir
            .path()
            .join(crate::terminal::host::socket_name(PROTOCOL));
        let serve_cfg = ServeConfig {
            dir: dir.path().to_path_buf(),
            idle_exit: Duration::from_millis(300),
            wakeups: None,
        };
        let handle = std::thread::spawn(move || serve_for_unit_test(serve_cfg, Engine::default()));

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut controller = loop {
            match UnixStream::connect(&sock) {
                Ok(s) => break s,
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => panic!("host socket never appeared: {e}"),
            }
        };
        let mut reader = BufReader::new(controller.try_clone().unwrap());
        let hello = rpc(
            &mut controller,
            &mut reader,
            1,
            Request::Hello {
                protocol: PROTOCOL,
                build: "1.0.0".into(),
            },
        );
        assert!(matches!(
            hello,
            HostFrame::Reply {
                ok: Some(_),
                error: None,
                ..
            }
        ));

        let make_spawn = |id: &str, place: Place| Request::Spawn {
            request: Box::new(SpawnRequest {
                session_id: id.into(),
                place,
                rows: 24,
                cols: 80,
                program: None,
                args: None,
                env: None,
                run_id: None,
                parent_session_id: None,
                child_launcher: None,
                child_title: None,
                token_hash_hex: None,
                secret_env: Vec::new(),
                isolation: None,
            }),
        };

        // 1. Paused repository (Place::Repo) is refused before writing receipts.
        let reply = rpc(
            &mut controller,
            &mut reader,
            2,
            make_spawn(
                "term-paused-repo",
                Place::Repo {
                    repo_path: world.main.to_string_lossy().into_owned(),
                    start_dir: None,
                },
            ),
        );
        assert!(
            matches!(
                reply,
                HostFrame::Reply { error: Some(ref e), .. }
                    if e.contains("Waylode team kill switch") && e.contains("sp_team")
            ),
            "expected kill switch refusal for Place::Repo, got: {reply:?}"
        );

        // 2. Linked worktree (Place::Task) is also refused.
        let reply = rpc(
            &mut controller,
            &mut reader,
            3,
            make_spawn(
                "term-paused-task",
                Place::Task {
                    cwd: world.linked.to_string_lossy().into_owned(),
                },
            ),
        );
        assert!(
            matches!(
                reply,
                HostFrame::Reply { error: Some(ref e), .. }
                    if e.contains("Waylode team kill switch") && e.contains("sp_team")
            ),
            "expected kill switch refusal for Place::Task, got: {reply:?}"
        );

        // 3. Unreadable team-state.json fails closed even for unattached repositories.
        std::fs::write(world.paths.state.as_ref().unwrap(), "{corrupt").unwrap();
        let reply = rpc(
            &mut controller,
            &mut reader,
            4,
            make_spawn(
                "term-unreadable",
                Place::Repo {
                    repo_path: world.other.to_string_lossy().into_owned(),
                    start_dir: None,
                },
            ),
        );
        assert!(
            matches!(
                reply,
                HostFrame::Reply { error: Some(ref e), .. } if e.contains("team-state.json")
            ),
            "expected team-state.json refusal, got: {reply:?}"
        );

        // No sessions or receipts should exist.
        let list = rpc(&mut controller, &mut reader, 5, Request::List);
        let HostFrame::Reply {
            ok: Some(val),
            error: None,
            ..
        } = list
        else {
            panic!("list failed: {list:?}");
        };
        assert_eq!(val.as_array().map(Vec::len), Some(0));
        let receipts_dir = dir.path().join("receipts");
        let receipt_count = std::fs::read_dir(&receipts_dir)
            .map(|rd| rd.count())
            .unwrap_or(0);
        assert_eq!(receipt_count, 0, "refused spawns must not write receipts");

        drop(controller);
        drop(reader);
        let code = handle.join().unwrap();
        assert_eq!(code, super::exit_code::IDLE);
    }

    #[test]
    fn concurrent_controller_and_observer_receive_coalesced_pushes_on_detached_session() {
        use crate::remote::ptyd_handoff::{
            connect_desktop_controller, PtydPeerCoordinator, TranscriptPushObserver,
        };
        use crate::terminal::host::proto::{write_frame, Envelope, Request};
        use crate::terminal::SpawnRequest;
        use std::time::Duration;

        let host = start_host(Duration::from_secs(30), None);
        let timeout = Duration::from_secs(5);

        // 1. Daemon observer and Desktop controller connect concurrently without takeover.
        let coord = PtydPeerCoordinator::new();
        let obs_hello = coord
            .daemon_attach_observer(&host.socket, crate::updates::CURRENT_VERSION, timeout)
            .expect("observer connects");
        assert_eq!(obs_hello.sessions, 0);

        let mut desktop =
            connect_desktop_controller(&host.socket, crate::updates::CURRENT_VERSION, timeout)
                .expect("controller connects concurrently with observer");
        assert_eq!(desktop.hello.sessions, 0);

        // 2. Desktop spawns a shell session that writes output even after desktop detaches.
        let repo_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        crate::test_support::trust_repo(std::path::Path::new(&repo_root));
        let req = SpawnRequest {
            session_id: "term-900-1".into(),
            place: crate::terminal::Place::Repo {
                repo_path: repo_root,
                start_dir: None,
            },
            rows: 24,
            cols: 80,
            program: Some("/bin/sh".into()),
            args: Some(vec![
                "-c".into(),
                "sleep 0.15; printf 'detached-line-1\\n'; sleep 0.1; printf 'detached-line-2\\n'; sleep 1"
                    .into(),
            ]),
            env: None,
            run_id: None,
            parent_session_id: None,
            child_launcher: None,
            child_title: None,
            token_hash_hex: None,
            secret_env: Vec::new(),
            isolation: None,
        };
        write_frame(
            &mut desktop.stream,
            &Envelope {
                id: 2,
                request: Request::Spawn {
                    request: Box::new(req),
                },
            },
            &[],
        )
        .unwrap();
        let reply = read_reply(&mut desktop.stream).expect("spawn reply");
        let session_id = reply
            .pointer("/ok/spawned/id")
            .and_then(|v| v.as_str())
            .unwrap_or_else(|| panic!("spawn reply missing /ok/spawned/id: {reply}"))
            .to_string();

        // 3. Open persistent TranscriptPushObserver and subscribe BEFORE desktop disconnects.
        let push_obs =
            TranscriptPushObserver::connect(&host.socket, crate::updates::CURRENT_VERSION, timeout)
                .expect("push observer connects");
        let ack = push_obs
            .subscribe(&session_id, timeout)
            .expect("subscribe_transcript ack");
        assert_eq!(ack.session, session_id);

        // 4. Desktop controller disconnects; session enters Route::Hold (detached).
        drop(desktop.stream);

        // 5. Observer still receives coalesced TranscriptAdvanced push notifications
        //    and fetches host-redacted incremental bytes via TranscriptRange.
        let mut cursor = Some(0u64);
        let mut collected = String::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(6);
        while std::time::Instant::now() < deadline && !collected.contains("detached-line-2") {
            match push_obs.recv_timeout(Duration::from_millis(500)) {
                Ok(ev) => {
                    assert_eq!(ev.session, session_id);
                    let chunk = coord
                        .redacted_transcript_range(&session_id, cursor, 16 * 1024, timeout)
                        .expect("redacted_transcript_range succeeds");
                    cursor = Some(chunk.next_offset);
                    collected.push_str(&String::from_utf8_lossy(&chunk.bytes));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("push observer disconnected unexpectedly")
                }
            }
        }
        assert!(
            collected.contains("detached-line-1") && collected.contains("detached-line-2"),
            "observer did not receive detached session output via push+range: {collected:?}"
        );

        push_obs
            .unsubscribe(&session_id, timeout)
            .expect("unsubscribe succeeds");
        drop(push_obs);
        coord.disconnect();
    }

    #[test]
    fn transcript_range_reports_unreadable_when_store_failed_to_open() {
        use crate::terminal::host::proto::{
            write_frame, ClientRole, Envelope, Request, TranscriptRangeRead, PROTOCOL,
        };
        use crate::terminal::host::TRANSCRIPTS_DIR;
        use std::time::Duration;

        // Pre-place a regular file where the transcripts directory should be so
        // Transcripts::open_with_observer fails, while the host still serves.
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(TRANSCRIPTS_DIR), b"not a directory").unwrap();
        let socket = dir
            .path()
            .join(crate::terminal::host::socket_name(PROTOCOL));
        let cfg = super::ServeConfig {
            dir: dir.path().to_path_buf(),
            idle_exit: Duration::from_secs(10),
            wakeups: None,
        };
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let server_thread = std::thread::spawn(move || {
            let code = super::serve_for_unit_test(cfg, crate::terminal::Engine::default());
            let _ = done_tx.send(code);
        });

        assert!(crate::test_support::env::wait_until(
            Duration::from_secs(5),
            || socket.exists()
        ));

        let (mut stream, _hello) = crate::remote::ptyd_handoff::connect_peer_once(
            &socket,
            crate::updates::CURRENT_VERSION,
            ClientRole::Observer,
            Duration::from_secs(5),
        )
        .expect("observer connects even when transcript store failed to open");

        write_frame(
            &mut stream,
            &Envelope {
                id: 2,
                request: Request::TranscriptRange {
                    session: "term-1-1".into(),
                    from_offset: None,
                    max_bytes: 4096,
                    redact: true,
                    run_id: None,
                },
            },
            &[],
        )
        .unwrap();
        let reply = read_reply(&mut stream).expect("transcript_range reply");
        let parsed: TranscriptRangeRead =
            serde_json::from_value(reply.get("ok").cloned().expect("ok payload"))
                .expect("decode TranscriptRangeRead");
        assert!(
            matches!(parsed, TranscriptRangeRead::Unreadable { .. }),
            "expected explicit Unreadable when transcript store failed to open, got {parsed:?}"
        );

        drop(stream);
        // Retire host cleanly.
        let mut retirer = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        write_frame(
            &mut retirer,
            &Envelope {
                id: 1,
                request: Request::Retire,
            },
            &[],
        )
        .unwrap();
        let _ = read_reply(&mut retirer);
        let _ = done_rx.recv_timeout(Duration::from_secs(5));
        let _ = server_thread.join();
    }
}
