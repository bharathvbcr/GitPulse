//! `waylode-ptyd`: the process that holds the terminals.
//!
//! It runs the same engine the app runs in-process — `start_session`, the
//! reader, `OutputFlow`, `kill_session` — and serves **1 primary controller + N
//! concurrent observers/controllers** over a private unix socket. Because the
//! PTY masters live here, an app that quits, crashes or is killed takes no
//! session with it: when the last controller disconnects, the host detaches
//! desktop views, keeps reading into each session's ring and transcript tap,
//! keeps observer transcript subscriptions active, writes down every exit, and
//! waits for a controller to come back.

use super::cgroup::CgroupSupervisor;
use super::proto::{
    self, ClientRole, Envelope, Hello, HostFrame, Request, Retired, TranscriptRangeRead,
    TranscriptSubscriptionAck, WireEnded, WireNotice, PROTOCOL,
};
use super::receipts::Receipts;
use crate::terminal::transcripts::{ArmError, Limits, Transcripts};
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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
/// The default for how long a detached, provably idle plain shell survives
/// before `waylode-ptyd` reaps it.
pub const DEFAULT_DETACHED_SHELL_TTL: Duration = Duration::from_secs(15 * 60);
/// Minimum configurable detached shell TTL via CLI flags.
pub const MIN_DETACHED_SHELL_TTL: Duration = Duration::from_secs(1);
/// Maximum configurable detached shell TTL via CLI flags (24 hours).
pub const MAX_DETACHED_SHELL_TTL: Duration = Duration::from_secs(24 * 60 * 60);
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
/// Per-session coalescing window for [`HostFrame::TranscriptAdvanced`] push
/// notifications so high-throughput agent output does not flood observers.
pub(crate) const TRANSCRIPT_NOTIFY_COALESCE: Duration = Duration::from_millis(50);

/// How `serve` was started.
#[derive(Debug, Clone)]
pub struct ServeConfig {
    /// The host directory: socket, lock and receipts.
    pub dir: PathBuf,
    pub idle_exit: Duration,
    /// How long a detached, provably idle plain shell may sit before being
    /// reaped.
    pub detached_shell_ttl: Duration,
    /// When set, counts every time the accept loop wakes, so a test can say
    /// what an idle host costs. The binary passes `None`.
    pub wakeups: Option<Arc<AtomicU64>>,
}

/// The longest a host with an app or sessions goes without looking at whether
/// it has become idle. An app leaving wakes the loop, but the last session
/// ending does not, so this is the most the idle clock can start late; a host
/// about to be idle anyway looks sooner (`accept_wait`).
const ACTIVE_LOOK: Duration = Duration::from_secs(2);
/// Upper bound on how long the host waits between detached idle-shell reaper
/// passes when at least one detached session exists.
const MAX_REAP_SWEEP: Duration = Duration::from_secs(30);
/// Lower bound on how frequently the reaper sweep runs.
const MIN_REAP_SWEEP: Duration = Duration::from_millis(50);

fn reap_sweep_interval(ttl: Duration) -> Duration {
    (ttl / 4).clamp(MIN_REAP_SWEEP, MAX_REAP_SWEEP)
}

/// How long the accept loop sleeps. An idle host sleeps until it is due to
/// exit, and wakes for nothing else but a connection, a granted retire, an
/// introduction ending (`Introducing`'s drop, a failed hello included) or an
/// app leaving (`disconnected`); one that is not idle looks again after
/// `ACTIVE_LOOK`, or half its idle limit if that is shorter, or sooner if a
/// detached-shell reaper sweep is due (`reap_in`).
fn accept_wait(
    idle_for: Option<Duration>,
    idle_exit: Duration,
    reap_in: Option<Duration>,
) -> Duration {
    let base = match idle_for {
        Some(idle_for) => idle_exit.saturating_sub(idle_for),
        None => ACTIVE_LOOK.min(idle_exit / 2),
    };
    let bounded = match reap_in {
        Some(reap_in) => base.min(reap_in),
        None => base,
    };
    bounded.max(Duration::from_millis(10))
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

    pub(crate) fn current_low_seq(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .next_low_seq
    }

    pub(crate) fn push_high(&self, frame: HostFrame, payload: Vec<u8>) -> Result<(), String> {
        self.push_high_after(frame, payload, 0)
    }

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

    pub(crate) fn mark_written(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.writing = false;
        if state.high.is_empty() && state.low.is_empty() {
            self.changed.notify_all();
        }
    }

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
}

/// One connected peer (`Controller` or `Observer`).
struct Conn {
    id: u64,
    role: Mutex<ClientRole>,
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

    fn send_high(&self, header: HostFrame, payload: Vec<u8>) -> Result<(), String> {
        if self.closed.load(Ordering::Acquire) {
            return Err("the peer's connection is closed".into());
        }
        self.outbox.push_high(header, payload)
    }

    fn send_high_after(
        &self,
        header: HostFrame,
        payload: Vec<u8>,
        after_low_seq: u64,
    ) -> Result<(), String> {
        if self.closed.load(Ordering::Acquire) {
            return Err("the peer's connection is closed".into());
        }
        self.outbox.push_high_after(header, payload, after_low_seq)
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
            log::debug!(
                target: "terminal_host",
                "a reply was not delivered to peer {}: {error}",
                self.id
            );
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
    /// How many peers have connected. The accept loop compares it from lap to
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

    fn update_role(&self, conn: &Arc<Conn>, new_role: ClientRole) -> bool {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let was_controller = conn.role() == ClientRole::Controller;
        conn.set_role(new_role);
        let should_detach_all = match new_role {
            ClientRole::Controller => {
                if state.primary_controller.is_none() {
                    state.primary_controller = Some(conn.id);
                }
                false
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
                let any_controller_left = state
                    .connections
                    .values()
                    .any(|c| c.role() == ClientRole::Controller);
                let detach = was_controller && !any_controller_left;
                if detach {
                    state.disconnecting = true;
                }
                detach
            }
        };
        self.changed.notify_all();
        should_detach_all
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

    fn send_to_peers(&self, peer_ids: &[u64], frame: HostFrame) {
        let targets: Vec<Arc<Conn>> = {
            let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            peer_ids
                .iter()
                .filter_map(|id| state.connections.get(id).cloned())
                .collect()
        };
        for peer in targets {
            let _ = peer.send_high(frame.clone(), Vec::new());
        }
    }

    /// `written` is the ring's monotonic byte offset after `data`, carried on
    /// each `HostFrame::Output` so a view can persist where its snapshot ends.
    fn broadcast_output(
        &self,
        session: &str,
        data: Option<&[u8]>,
        written: Option<u64>,
    ) -> Result<(), String> {
        let peers: Vec<Arc<Conn>> = self
            .snapshot_peers()
            .into_iter()
            .filter(|peer| peer.role() == ClientRole::Controller)
            .collect();
        if peers.is_empty() {
            return Err("no Waylode controller is connected".to_string());
        }
        let mut any_delivered = false;
        for peer in peers {
            let res = match data {
                Some(bytes) => peer
                    .send_output(
                        HostFrame::Output {
                            session: session.to_owned(),
                            written,
                        },
                        bytes.to_vec(),
                    )
                    .map(|_| ()),
                None => {
                    let watermark = peer.outbox.current_low_seq();
                    peer.send_high_after(
                        HostFrame::End {
                            session: session.to_owned(),
                        },
                        Vec::new(),
                        watermark,
                    )
                }
            };
            if res.is_ok() {
                any_delivered = true;
            }
        }
        if any_delivered {
            Ok(())
        } else {
            Err("no live Waylode controller accepted terminal output".to_string())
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
            Err("no live Waylode peer accepted event".to_string())
        }
    }
}

struct PendingAdvance {
    offset: u64,
    flush_at: Instant,
}

#[derive(Default)]
struct TranscriptNotifyState {
    pending: HashMap<String, PendingAdvance>,
    subs: HashMap<String, HashSet<u64>>,
    stopped: bool,
}

/// Coalesces per-session transcript byte-offset advances over
/// [`TRANSCRIPT_NOTIFY_COALESCE`] and pushes [`HostFrame::TranscriptAdvanced`]
/// to subscribed observer peers.
struct TranscriptNotifier {
    state: Mutex<TranscriptNotifyState>,
    changed: Condvar,
}

impl Default for TranscriptNotifier {
    fn default() -> Self {
        Self {
            state: Mutex::default(),
            changed: Condvar::new(),
        }
    }
}

impl TranscriptNotifier {
    fn subscribe(&self, conn_id: u64, session: &str) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state
            .subs
            .entry(session.to_owned())
            .or_default()
            .insert(conn_id);
    }

    fn unsubscribe(&self, conn_id: u64, session: &str) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(peers) = state.subs.get_mut(session) {
            peers.remove(&conn_id);
            if peers.is_empty() {
                state.subs.remove(session);
                state.pending.remove(session);
            }
        }
    }

    fn unsubscribe_all(&self, conn_id: u64) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let mut empty_sessions = Vec::new();
        for (session, peers) in state.subs.iter_mut() {
            peers.remove(&conn_id);
            if peers.is_empty() {
                empty_sessions.push(session.clone());
            }
        }
        for session in empty_sessions {
            state.subs.remove(&session);
            state.pending.remove(&session);
        }
    }

    fn record_advance(&self, session: &str, offset: u64) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.stopped || !state.subs.contains_key(session) {
            return;
        }
        match state.pending.get_mut(session) {
            Some(entry) => {
                entry.offset = entry.offset.max(offset);
            }
            None => {
                state.pending.insert(
                    session.to_owned(),
                    PendingAdvance {
                        offset,
                        flush_at: Instant::now() + TRANSCRIPT_NOTIFY_COALESCE,
                    },
                );
                self.changed.notify_one();
            }
        }
    }

    fn stop(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.stopped = true;
        self.changed.notify_all();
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
            let due: Vec<(String, u64, Vec<u64>)> = {
                let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                loop {
                    if state.stopped {
                        return;
                    }
                    let earliest = state.pending.values().map(|p| p.flush_at).min();
                    match earliest {
                        None => {
                            state = self
                                .changed
                                .wait(state)
                                .unwrap_or_else(PoisonError::into_inner);
                        }
                        Some(at) => {
                            let now = Instant::now();
                            if at > now {
                                state = self
                                    .changed
                                    .wait_timeout(state, at.saturating_duration_since(now))
                                    .unwrap_or_else(PoisonError::into_inner)
                                    .0;
                            } else {
                                break;
                            }
                        }
                    }
                }
                let now = Instant::now();
                let ready_sessions: Vec<String> = state
                    .pending
                    .iter()
                    .filter(|(_, p)| p.flush_at <= now)
                    .map(|(s, _)| s.clone())
                    .collect();
                let mut out = Vec::with_capacity(ready_sessions.len());
                for session in ready_sessions {
                    if let Some(pending) = state.pending.remove(&session) {
                        if let Some(peers) = state.subs.get(&session) {
                            let peer_ids: Vec<u64> = peers.iter().copied().collect();
                            if !peer_ids.is_empty() {
                                out.push((session, pending.offset, peer_ids));
                            }
                        }
                    }
                }
                out
            };

            for (session, offset, peer_ids) in due {
                link.send_to_peers(&peer_ids, HostFrame::TranscriptAdvanced { session, offset });
            }
        }
    }
}

/// Every session's output goes to connected peers via their per-peer outboxes.
/// With no controller connected, the engine has detached every session and
/// holds instead of sending, and its reader answers the program's queries.
/// Each output frame carries the ring's `written` offset (protocol 8) so a
/// reattaching view can ask for only the delta after its snapshot.
fn link_sink(link: Arc<Link>, engine: Engine) -> OutputSink {
    OutputSink::from_fn(move |session, data| {
        let written = match data {
            Some(_) => crate::terminal::engine_session_written(&engine, session),
            None => None,
        };
        link.broadcast_output(session, data, written)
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

/// One session's events, as frames to the app, and its exit on disk first.
struct HostEvents {
    link: Arc<Link>,
    receipts: Arc<Receipts>,
    cgroups: Arc<CgroupSupervisor>,
    run_id: Option<String>,
    /// Set by the signal hook before it stops the sessions.
    signalled: Arc<AtomicBool>,
    /// Kill origins recorded by host-initiated closes (such as `IdleReaper`),
    /// consumed when the session's exit receipt is written.
    reaped_origins: Arc<Mutex<HashMap<String, crate::terminal::KillOrigin>>>,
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
        self.cgroups.cleanup_session(&ended.payload.id);
        let mut payload = ended.payload;
        mark_signalled(&mut payload, self.signalled.load(Ordering::SeqCst));
        let kill_origin = self
            .reaped_origins
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&payload.id)
            .or(ended.kill_origin);
        let ended = WireEnded {
            payload,
            ended_by_gitpulse: ended.ended_by_gitpulse,
            program: ended.program,
            cwd: ended.cwd,
            run_id: self.run_id.clone(),
            kill_origin,
        };
        // On disk before anyone is told: an app that misses the frame (none
        // is connected, or it dies reading it) learns of it at its next start.
        if let Err(error) = self.receipts.exited(&ended) {
            log::error!(target: "terminal_host", "a session's exit could not be recorded: {error}");
        }
        if let Err(error) = self.link.broadcast_event(HostFrame::Exit { ended }) {
            log::info!(target: "terminal_host", "a session ended with no app to tell; its receipt is kept: {error}");
        }
    }
}

/// Connections that received a granted `Request::Retire` reply and are kept
/// open until the daemon finishes `transcripts.shutdown()`, unlinks its
/// socket, drops `listener`, and releases `_lock`. Closing these streams is
/// the EOF handoff signal to the retiring client.
#[derive(Default)]
struct RetireHold {
    closed: bool,
    conns: Vec<Arc<Conn>>,
}

struct Host {
    engine: Engine,
    link: Arc<Link>,
    receipts: Arc<Receipts>,
    /// Per-terminal Linux delegated sub-cgroup supervisor (`memory.oom.group=0`).
    cgroups: Arc<CgroupSupervisor>,
    /// Each session's saved output, or why the store could not be opened: a
    /// host that cannot keep transcripts still holds terminals, and says so
    /// when asked rather than answering as if it had looked.
    transcripts: Result<Arc<Transcripts>, String>,
    /// Coalesced transcript advance push notifier for subscribed observers.
    transcript_notifier: Arc<TranscriptNotifier>,
    /// Test-only master holds (`Request::Hold`), tagged by owning connection id
    /// and released by `Release` or when that connection ends.
    holds: Mutex<HashMap<String, (u64, engine::MasterHold)>>,
    /// Set by a granted `Retire`: the accept loop ends.
    retire: AtomicBool,
    /// Granted `Retire` response connections held open until full teardown and
    /// lock release complete.
    retire_conns: Mutex<RetireHold>,
    /// Wakes the accept loop when `retire` is set, when an introduction ends
    /// and when an app leaves, which it would otherwise find only at its next
    /// look.
    wake: crate::local_socket::Wake,
    /// Set by the signal hook before it stops every session, so their exits
    /// say the system stopped them ([`HOST_SIGNALLED`]).
    signalled: Arc<AtomicBool>,
    /// Origins of host-initiated reaps (keyed by session id), read by
    /// `HostEvents::exit` when writing the durable exit receipt.
    reaped_origins: Arc<Mutex<HashMap<String, crate::terminal::KillOrigin>>>,
    /// Ensures at most one idle-shell reaper pass runs on the control pool at
    /// a time.
    reap_in_flight: AtomicBool,
    /// Bounded per-session replay buffer for headless and recent supervision events.
    supervision_replay: Arc<crate::terminal::supervision::SupervisionReplayBuffer>,
}

impl Host {
    fn session_count(&self) -> usize {
        self.engine.lock_sessions().len()
    }

    fn sink(&self) -> OutputSink {
        link_sink(self.link.clone(), self.engine.clone())
    }

    fn control(&self, conn: &Arc<Conn>, request: Request) -> Result<serde_json::Value, String> {
        let role = conn.role();
        match request {
            Request::Spawn { request } => {
                if role == ClientRole::Observer {
                    return Err("observer connections may not spawn terminal sessions".into());
                }
                let session = request.session_id.clone();
                // Refused before a receipt is written: a duplicate must not
                // touch the live session's file.
                if self.engine.lock_sessions().contains_key(&session) {
                    return Err(format!("Terminal session '{session}' already exists"));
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
                    match transcripts.arm(&session, request.run_id.as_deref()) {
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
                    cgroups: self.cgroups.clone(),
                    run_id: request.run_id.clone(),
                    signalled: self.signalled.clone(),
                    reaped_origins: self.reaped_origins.clone(),
                });
                match engine::start_unobserved(&self.engine, request, self.sink(), events) {
                    Ok(started) => {
                        let (process, process_error) = match started.process {
                            Ok(process) => {
                                let _ = self.cgroups.attach_pid(&session, process.0);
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
                if role == ClientRole::Observer {
                    return json(false);
                }
                json(engine::detach_session(&self.engine, &session)?)
            }
            Request::DetachAll => {
                if role == ClientRole::Observer {
                    return json(0usize);
                }
                json(engine::detach_all(&self.engine))
            }
            Request::Attach {
                session,
                rows,
                cols,
                since_offset,
            } => {
                if role == ClientRole::Observer {
                    let listed = engine::list_sessions(&self.engine)?;
                    let Some(info) = listed.into_iter().find(|s| s.id == session) else {
                        return Err(format!("Terminal session '{session}' has ended"));
                    };
                    return json(crate::terminal::TerminalSpawned {
                        id: info.id,
                        shell: info.shell,
                        cwd: info.cwd,
                        isolation: info.isolation,
                        written_offset: None,
                        replayed_bytes: None,
                        delta_replayed: None,
                    });
                }
                json(engine::attach_session(
                    &self.engine,
                    &session,
                    rows,
                    cols,
                    since_offset,
                    self.sink(),
                )?)
            }
            Request::AttachTracked { run_id, rows, cols } => {
                if role == ClientRole::Observer {
                    let listed = engine::list_sessions(&self.engine)?;
                    let found = listed
                        .into_iter()
                        .find(|s| s.run_id.as_deref() == Some(run_id.as_str()))
                        .map(|info| crate::terminal::TerminalSpawned {
                            id: info.id,
                            shell: info.shell,
                            cwd: info.cwd,
                            isolation: info.isolation,
                            written_offset: None,
                            replayed_bytes: None,
                            delta_replayed: None,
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
                if role == ClientRole::Observer {
                    return Err("observer connections may not kill terminal sessions".into());
                }
                json(engine::kill_session(&self.engine, &session)?)
            }
            Request::StopAll => {
                if role == ClientRole::Observer {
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
            Request::ListeningPortsBatch { sessions } => json(
                engine::session_listening_ports_batch(&self.engine, &sessions)?,
            ),
            Request::Receipts => json(self.receipts.pending()),
            Request::Forget { session } => {
                if role == ClientRole::Observer {
                    return json(());
                }
                json(self.receipts.forget(&session)?)
            }
            Request::Transcript {
                session,
                max_bytes,
                redact,
                run_id,
            } => {
                let redact = redact || role == ClientRole::Observer;
                json(match &self.transcripts {
                    Ok(transcripts) => {
                        transcripts.read(&session, max_bytes, redact, run_id.as_deref())
                    }
                    Err(why) => TranscriptRead::Unreadable {
                        reason: format!("this host could not open its transcript store: {why}"),
                    },
                })
            }
            Request::SubscribeTranscript { session } => {
                if !crate::terminal::is_session_id(&session) {
                    return Err(format!("{session:?} is not a session id"));
                }
                let transcripts = match &self.transcripts {
                    Ok(transcripts) => transcripts,
                    Err(why) => {
                        return Err(format!(
                            "this host could not open its transcript store: {why}"
                        ));
                    }
                };
                // Register before reading `current_offset` so any advance racing
                // with subscription setup is guaranteed to be pushed.
                self.transcript_notifier.subscribe(conn.id, &session);
                let offset = transcripts.current_offset(&session);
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
            } => {
                let redact = redact || role == ClientRole::Observer;
                json(match &self.transcripts {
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
                })
            }
            Request::Telemetry { session } => {
                json(engine::session_telemetry(&self.engine, &session))
            }
            Request::SetAgentMeta { session, meta } => {
                if role == ClientRole::Observer {
                    return Err("observer connections may not mutate agent metadata".into());
                }
                self.engine.record_agent_meta_local(&session, meta);
                json(())
            }
            Request::OrchestrationSnapshot => {
                if role == ClientRole::Observer {
                    return Err("observer connections may not read orchestration snapshots".into());
                }
                json(engine::hosted_session_snapshot(&self.engine))
            }
            Request::RecordSupervisionEvent { event } => {
                if role == ClientRole::Observer {
                    return Err("observer connections may not record supervision events".into());
                }
                json(self.supervision_replay.push(event))
            }
            Request::SupervisionReplay { after_seq } => {
                if role == ClientRole::Observer {
                    return Err("observer connections may not read supervision replay".into());
                }
                json(
                    self.supervision_replay
                        .snapshot_after_bounded(after_seq, proto::MAX_HEADER_BYTES / 2),
                )
            }
            Request::Wakeups { session } => json(engine::reader_wakeups(&self.engine, &session)),
            Request::Size { session } => json(engine::pty_size(&self.engine, &session)?),
            Request::Hold { session } => {
                if role == ClientRole::Observer {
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
                if role == ClientRole::Observer {
                    return Err("observer connections may not release a PTY master".into());
                }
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
            | Request::SetProtected { .. }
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
                if conn.role() == ClientRole::Observer && role == ClientRole::Controller {
                    return conn.reply(
                        id,
                        Err("observer connections may not promote themselves to controller".into()),
                    );
                }
                let should_detach_all = self.link.update_role(conn, role);
                if should_detach_all {
                    let (host, reply_to) = (self.clone(), conn.clone());
                    let queued = self.engine.control.spawn("role_demote_detach", move || {
                        host.finish_last_controller_detach();
                        reply_to.reply(id, json(role));
                        Ok(())
                    });
                    if let Err(error) = queued {
                        self.finish_last_controller_detach();
                        conn.reply(id, Err(error));
                    }
                } else {
                    conn.reply(id, json(role));
                }
            }
            // Inline: a counter update under a short lock. Observers do not
            // credit the primary controller's flow window.
            Request::Ack { session, bytes } => {
                if conn.role() == ClientRole::Observer {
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
                if conn.role() == ClientRole::Controller {
                    engine::set_background_sessions(&self.engine, &sessions);
                }
                conn.reply(id, json(()));
            }
            Request::SetProtected { session, protected } => {
                if conn.role() == ClientRole::Observer {
                    return conn.reply(
                        id,
                        Err("observer connections may not change session protection".into()),
                    );
                }
                let updated = engine::set_session_protected(&self.engine, &session, protected);
                conn.reply(id, json(updated));
            }
            Request::Limit { limit } => {
                if conn.role() == ClientRole::Observer {
                    return conn.reply(
                        id,
                        Err("observer connections may not change session limits".into()),
                    );
                }
                self.engine.set_session_limit(limit);
                conn.reply(id, json(self.engine.session_limit()));
            }
            Request::Stall { ms } => {
                if conn.role() == ClientRole::Observer {
                    return conn.reply(
                        id,
                        Err("observer connections may not change stall timeouts".into()),
                    );
                }
                self.engine
                    .set_output_stall_timeout(Duration::from_millis(ms));
                conn.reply(id, json(()));
            }
            Request::Write { session } => {
                if conn.role() == ClientRole::Observer {
                    return conn.reply(
                        id,
                        Err("observer connections are read-only and may not write to a PTY".into()),
                    );
                }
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
                if conn.role() == ClientRole::Observer {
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

    /// A connection ended. Cleans up its transcript subscriptions and holds,
    /// promotes a new primary controller if needed, and runs `detach_all` ONLY
    /// when the last controller has disconnected (leaving observer connections
    /// and their transcript subscriptions active).
    fn disconnected(&self, conn: &Arc<Conn>) {
        conn.close();
        self.transcript_notifier.unsubscribe_all(conn.id);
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
            self.wake.notify();
            return;
        }

        self.finish_last_controller_detach();
    }

    fn finish_last_controller_detach(&self) {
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
                self.0.wake.notify();
            }
        }
        let _finish = Finish(self);
        let detached = engine::detach_all(&self.engine);
        log::info!(target: "terminal_host", "the last controller disconnected; {detached} session(s) left running");
    }

    /// Schedules one non-blocking detached idle-shell reaper pass on the
    /// control pool when no pass is already in flight.
    fn spawn_idle_reaper_pass(self: &Arc<Self>, ttl: Duration) {
        if self
            .reap_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let host = self.clone();
        let queued = self.engine.control.spawn("host_idle_reaper", move || {
            struct ClearInFlight(Arc<Host>, bool);
            impl Drop for ClearInFlight {
                fn drop(&mut self) {
                    self.0.reap_in_flight.store(false, Ordering::Release);
                    if self.1 {
                        // Wake the accept loop immediately so an idle host
                        // starts its exit clock as soon as the last session
                        // has been reaped.
                        self.0.wake.notify();
                    }
                }
            }
            let mut guard = ClearInFlight(host.clone(), false);
            let candidates = engine::idle_reap_candidates(&host.engine, ttl);
            let mut reaped_any = false;
            for session_id in candidates {
                let reaped_origins = host.reaped_origins.clone();
                let sid_for_origin = session_id.clone();
                match engine::try_reap_idle_shell(&host.engine, &session_id, ttl, move || {
                    reaped_origins
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(sid_for_origin, crate::terminal::KillOrigin::IdleReaper);
                }) {
                    Ok(true) => {
                        reaped_any = true;
                        log::info!(
                            target: "terminal_host",
                            "idle reaper closed detached plain shell '{session_id}'"
                        );
                    }
                    Ok(false) => {}
                    Err(error) => {
                        log::warn!(
                            target: "terminal_host",
                            "idle reaper could not finish closing '{session_id}': {error}"
                        );
                    }
                }
            }
            if reaped_any {
                if let Ok(transcripts) = &host.transcripts {
                    if !transcripts.flush(Duration::from_secs(3)) {
                        log::warn!(
                            target: "terminal_host",
                            "saved output was still being written after idle shell reap"
                        );
                    }
                }
                guard.1 = true;
            }
            Ok(())
        });
        if let Err(error) = queued {
            self.reap_in_flight.store(false, Ordering::Release);
            log::debug!(
                target: "terminal_host",
                "idle reaper sweep skipped because control pool was busy: {error}"
            );
        }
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
        Request::Transcript { .. } | Request::TranscriptRange { .. } => "host_transcript",
        Request::SubscribeTranscript { .. } | Request::UnsubscribeTranscript { .. } => {
            "host_transcript_sub"
        }
        Request::Telemetry { .. } => "host_telemetry",
        Request::SetAgentMeta { .. } => "host_agent_meta",
        Request::OrchestrationSnapshot => "host_orchestration_snapshot",
        Request::RecordSupervisionEvent { .. } => "host_record_supervision_event",
        Request::SupervisionReplay { .. } => "host_supervision_replay",
        Request::List => "host_list",
        _ => "host_control",
    }
}

fn json(value: impl Serialize) -> Result<serde_json::Value, String> {
    serde_json::to_value(value).map_err(|e| e.to_string())
}

/// Result of a connection's opening frame (`Hello` or `Retire`).
enum IntroOutcome {
    /// Admitted as the active app connection.
    Admitted,
    /// Refused or completed immediately; close the stream now.
    Rejected,
    /// Granted `Request::Retire`: the connection is held in `Host::retire_conns`
    /// and will be closed by `serve_with` after transcripts flush, socket
    /// unlink, listener drop, and lock release complete.
    RetiredHold,
}

/// Serves one connection until it ends.
fn serve_connection(host: Arc<Host>, stream: UnixStream, introducing: Introducing) {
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
    let outcome = introduce(&host, &conn, &mut reader);
    drop(introducing);
    match outcome {
        IntroOutcome::Admitted => {}
        IntroOutcome::Rejected => {
            conn.flush_before_close();
            conn.close();
            return;
        }
        IntroOutcome::RetiredHold => {
            // Do not call `conn.close()`: `Host::retire_conns` owns the open
            // descriptors and closes them after `_lock` is released.
            return;
        }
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
fn introduce(
    host: &Arc<Host>,
    conn: &Arc<Conn>,
    reader: &mut BufReader<UnixStream>,
) -> IntroOutcome {
    let _ = reader.get_ref().set_read_timeout(Some(HELLO_DEADLINE));
    let first = proto::read_frame(reader)
        .ok()
        .flatten()
        .and_then(|(header, _)| proto::decode::<Envelope>(&header).ok());
    let _ = reader.get_ref().set_read_timeout(None);
    let Some(Envelope { id, request }) = first else {
        return IntroOutcome::Rejected;
    };
    match request {
        Request::Hello { protocol, build } => {
            if finish_hello(
                host,
                conn,
                id,
                protocol,
                &build,
                ClientRole::Controller,
                true,
            ) {
                IntroOutcome::Admitted
            } else {
                IntroOutcome::Rejected
            }
        }
        Request::HelloPeer {
            protocol,
            build,
            role,
        } => {
            if finish_hello(host, conn, id, protocol, &build, role, false) {
                IntroOutcome::Admitted
            } else {
                IntroOutcome::Rejected
            }
        }
        Request::Retire => {
            let state = host.link.wait_for_disconnecting();
            let sessions = host.session_count();
            let connected = state.disconnecting || !state.connections.is_empty();
            let retired = sessions == 0 && !connected;
            if retired {
                // Hold `retire_conns` across setting `retire`, sending the
                // reply, and registering `conn` so `serve_with` teardown cannot
                // close the stream before the reply is written.
                let mut hold = host
                    .retire_conns
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                host.retire.store(true, Ordering::Release);
                drop(state);
                conn.reply(id, json(Retired { retired, sessions }));
                if hold.closed {
                    drop(hold);
                    conn.flush_before_close();
                    conn.close();
                    return IntroOutcome::Rejected;
                }
                hold.conns.push(conn.clone());
                drop(hold);
                host.wake.notify();
                return IntroOutcome::RetiredHold;
            }
            drop(state);
            conn.reply(id, json(Retired { retired, sessions }));
            IntroOutcome::Rejected
        }
        _ => {
            conn.reply(id, Err("the first request must be hello".into()));
            IntroOutcome::Rejected
        }
    }
}

fn finish_hello(
    host: &Arc<Host>,
    conn: &Arc<Conn>,
    id: u64,
    protocol: u32,
    build: &str,
    role: ClientRole,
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
    if host.retire.load(Ordering::Acquire) {
        drop(state);
        conn.reply(id, Err(RETIRING.into()));
        return false;
    }
    if role == ClientRole::Controller && state.disconnecting {
        drop(state);
        conn.reply(
            id,
            Err("The previous Waylode controller is still disconnecting; retry shortly.".into()),
        );
        return false;
    }
    conn.set_role(role);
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
        log::warn!(
            target: "terminal_host",
            "a peer speaking protocol {protocol} (build {build}) was turned away; this host speaks {PROTOCOL}"
        );
        return false;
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

fn serve_with(config: ServeConfig, engine: Engine, install_shutdown_hook: bool) -> i32 {
    if let Err(error) = crate::local_socket::private_dir(&config.dir) {
        eprintln!("waylode-ptyd: {error}");
        return exit_code::FAILED;
    }
    let _lock = match crate::daemon_lock::acquire_named_within(
        &config.dir,
        &super::lock_name(PROTOCOL),
        crate::updates::CURRENT_VERSION,
        crate::daemon_lock::REPLACEMENT_RETRY_DEADLINE,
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
    let cgroups = Arc::new(CgroupSupervisor::detect());
    let swept_cgroups = cgroups.sweep_orphans();
    if swept_cgroups > 0 {
        log::info!(
            target: "terminal_host",
            "swept {swept_cgroups} orphaned terminal cgroup(s) on startup"
        );
    }
    let host = Arc::new(Host {
        engine,
        link,
        receipts,
        cgroups: cgroups.clone(),
        transcripts,
        transcript_notifier,
        holds: Mutex::default(),
        retire: AtomicBool::new(false),
        retire_conns: Mutex::default(),
        wake,
        signalled: Arc::new(AtomicBool::new(false)),
        reaped_origins: Arc::new(Mutex::new(HashMap::new())),
        reap_in_flight: AtomicBool::new(false),
        supervision_replay: Arc::default(),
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
    log::info!(
        target: "terminal_host",
        "terminal host (protocol {PROTOCOL}, build {}) listening; cgroup isolation: {}",
        crate::updates::CURRENT_VERSION,
        cgroups.summary()
    );
    // SAFETY: `getuid` reads this process's real user id and cannot fail.
    let own = unsafe { libc::getuid() };
    let mut clock = IdleClock {
        since: Some(Instant::now()),
        visits_seen: 0,
    };
    let sweep_every = reap_sweep_interval(config.detached_shell_ttl);
    let mut last_reap_sweep: Option<Instant> = None;
    let code = loop {
        if let Some(wakeups) = &config.wakeups {
            wakeups.fetch_add(1, Ordering::Relaxed);
        }
        if host.retire.load(Ordering::Acquire) {
            log::info!(target: "terminal_host", "retired by a newer app");
            break exit_code::IDLE;
        }
        let now = Instant::now();
        let reap_in = if engine::has_detached_sessions(&host.engine) {
            let due = last_reap_sweep
                .map(|last| sweep_every.saturating_sub(now.saturating_duration_since(last)))
                .unwrap_or(Duration::ZERO);
            if due.is_zero() {
                last_reap_sweep = Some(now);
                host.spawn_idle_reaper_pass(config.detached_shell_ttl);
                Some(sweep_every)
            } else {
                Some(due)
            }
        } else {
            last_reap_sweep = None;
            None
        };
        let idle = host.link.is_idle() && host.session_count() == 0;
        let idle_for = clock.look(host.link.visits.load(Ordering::Acquire), idle, now);
        if idle_for.is_some_and(|idle_for| idle_for >= config.idle_exit) {
            log::info!(target: "terminal_host", "no app and no sessions for {:?}; exiting", config.idle_exit);
            break exit_code::IDLE;
        }
        let wait = accept_wait(idle_for, config.idle_exit, reap_in);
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
    // The shutdown hook holds the host for the life of the process, so the
    // store and notifier are stopped here, not by a drop: what is queued is
    // written first.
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
    drop(listener);
    drop(_lock);
    // Signal retirement completion via EOF on all granted `Retire` connections
    // only after transcripts have flushed, the socket is unlinked, the listener
    // is dropped, and the daemon lock is released.
    let retire_conns = {
        let mut hold = host
            .retire_conns
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        hold.closed = true;
        std::mem::take(&mut hold.conns)
    };
    for conn in retire_conns {
        // The `Retired` reply was queued on the connection's writer; make sure
        // it reached the peer before the EOF that signals completion.
        conn.flush_before_close();
        conn.close();
    }
    code
}

#[cfg(test)]
mod tests {
    use super::{mark_signalled, HOST_SIGNALLED};
    use crate::procguard::LockedSpawn;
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
            detached_shell_ttl: super::DEFAULT_DETACHED_SHELL_TTL,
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
            detached_shell_ttl: super::DEFAULT_DETACHED_SHELL_TTL,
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
            super::accept_wait(Some(Duration::from_secs(10)), limit, None),
            Duration::from_secs(20)
        );
        assert_eq!(
            super::accept_wait(Some(limit + Duration::from_secs(1)), limit, None),
            Duration::from_millis(10),
            "an exit already due is not waited for"
        );
        assert_eq!(
            super::accept_wait(None, limit, None),
            Duration::from_secs(2)
        );
        assert_eq!(
            super::accept_wait(None, Duration::from_millis(500), None),
            Duration::from_millis(250),
            "a short limit is looked at within half of it"
        );
        assert_eq!(
            super::accept_wait(None, limit, Some(Duration::from_millis(300))),
            Duration::from_millis(300),
            "a nearer reaper pass bounds the active wait"
        );
        assert_eq!(
            super::accept_wait(None, limit, Some(Duration::ZERO)),
            Duration::from_millis(10),
            "a due reaper pass is not waited for"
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
            detached_shell_ttl: super::DEFAULT_DETACHED_SHELL_TTL,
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
            detached_shell_ttl: super::DEFAULT_DETACHED_SHELL_TTL,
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

    fn start_host_with_ttl(
        idle_exit: std::time::Duration,
        detached_shell_ttl: std::time::Duration,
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
            detached_shell_ttl,
            wakeups: None,
        };
        let (done, exited) = std::sync::mpsc::channel();
        crate::supervisor::spawn_one_of_many(
            "unit-reaper-ptyd",
            "unit test reaper host",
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
        TestHost {
            _dir: dir,
            socket,
            exited,
        }
    }

    fn temp_git_repo() -> tempfile::TempDir {
        let repo = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(repo.path())
            .status_locked()
            .expect("git init must succeed");
        assert!(status.success(), "git init failed");
        crate::test_support::trust_repo(repo.path());
        repo
    }

    /// Sends one request and reads frames until the matching reply arrives,
    /// skipping asynchronous host notifications (`Output`, `Exit`, etc.).
    fn rpc(
        stream: &mut std::os::unix::net::UnixStream,
        id: u64,
        request: crate::terminal::host::proto::Request,
        payload: &[u8],
    ) -> serde_json::Value {
        use crate::terminal::host::proto::{decode, read_frame, write_frame, Envelope};
        write_frame(stream, &Envelope { id, request }, payload).unwrap();
        loop {
            let (raw, _) = read_frame(stream)
                .expect("read_frame failed")
                .expect("host closed socket before replying");
            let val = decode::<serde_json::Value>(&raw).unwrap();
            if val.get("id").and_then(|v| v.as_u64()) == Some(id) {
                return val;
            }
        }
    }

    fn plain_shell_request(
        session_id: &str,
        repo: &std::path::Path,
        run_id: Option<&str>,
        child_launcher: Option<&str>,
    ) -> crate::terminal::SpawnRequest {
        crate::terminal::SpawnRequest {
            session_id: session_id.to_owned(),
            place: crate::terminal::Place::Repo {
                repo_path: repo.to_string_lossy().into_owned(),
                start_dir: None,
            },
            rows: 24,
            cols: 80,
            program: Some("/bin/sh".into()),
            args: None,
            env: None,
            run_id: run_id.map(str::to_owned),
            parent_session_id: None,
            child_launcher: child_launcher.map(str::to_owned),
            child_title: None,
            token_hash_hex: None,
            isolation: None,
        }
    }

    fn listed_ids(reply: &serde_json::Value) -> Vec<String> {
        reply
            .pointer("/ok")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| item.get("id").and_then(|s| s.as_str()).map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// A detached plain shell sitting idle past `detached_shell_ttl` is reaped
    /// with a durable `KillOrigin::IdleReaper` receipt, allowing the host to
    /// exit via `idle_exit` once no sessions remain.
    #[test]
    fn detached_idle_plain_shell_is_reaped_with_idle_reaper_receipt_and_host_exits() {
        use crate::terminal::host::proto::Request;
        use crate::terminal::host::receipts::Receipts;
        use crate::terminal::KillOrigin;
        use std::time::Duration;

        let repo = temp_git_repo();
        let host = start_host_with_ttl(Duration::from_millis(800), Duration::from_millis(1000));
        {
            let mut stream = std::os::unix::net::UnixStream::connect(&host.socket).unwrap();
            let hello = rpc(
                &mut stream,
                1,
                Request::Hello {
                    protocol: super::PROTOCOL,
                    build: crate::updates::CURRENT_VERSION.to_owned(),
                },
                &[],
            );
            assert!(hello.get("ok").is_some(), "hello failed: {hello}");

            let spawned = rpc(
                &mut stream,
                2,
                Request::Spawn {
                    request: plain_shell_request("term-9001-1", repo.path(), None, None),
                },
                &[],
            );
            assert!(spawned.get("ok").is_some(), "spawn failed: {spawned}");

            // Give the shell a moment to settle into its prompt before detaching.
            std::thread::sleep(Duration::from_millis(200));

            let detached = rpc(
                &mut stream,
                3,
                Request::Detach {
                    session: "term-9001-1".into(),
                },
                &[],
            );
            assert!(detached.get("ok").is_some(), "detach failed: {detached}");
        }

        // With the app disconnected and the idle shell reaped after TTL, the
        // host should exit cleanly via `idle_exit`.
        let code = host
            .exited
            .recv_timeout(Duration::from_secs(15))
            .expect("host did not reap idle detached shell and idle-exit");
        assert_eq!(code, super::exit_code::IDLE);

        // Durable receipt must carry `KillOrigin::IdleReaper`.
        let receipts =
            Receipts::open(host._dir.path().join(crate::terminal::host::RECEIPTS_DIR)).unwrap();
        let drained = receipts.pending();
        let receipt = drained
            .iter()
            .find(|r| r.payload.id == "term-9001-1")
            .expect("expected durable exit receipt for reaped idle shell");
        assert!(receipt.ended_by_gitpulse);
        assert_eq!(receipt.kill_origin, Some(KillOrigin::IdleReaper));
    }

    /// A detached plain shell running either a foreground command or a
    /// background job is never reaped.
    #[test]
    fn detached_shell_with_foreground_or_background_job_is_not_reaped() {
        use crate::terminal::host::proto::Request;
        use crate::test_support::env::wait_until;
        use std::time::Duration;

        let repo = temp_git_repo();
        let host = start_host_with_ttl(Duration::from_secs(60), Duration::from_millis(1000));
        let mut stream = std::os::unix::net::UnixStream::connect(&host.socket).unwrap();
        let mut req_id = 1u64;
        let mut next = || {
            let id = req_id;
            req_id += 1;
            id
        };

        assert!(rpc(
            &mut stream,
            next(),
            Request::Hello {
                protocol: super::PROTOCOL,
                build: crate::updates::CURRENT_VERSION.to_owned(),
            },
            &[],
        )
        .get("ok")
        .is_some());

        for id in ["term-9002-1", "term-9002-2"] {
            let reply = rpc(
                &mut stream,
                next(),
                Request::Spawn {
                    request: plain_shell_request(id, repo.path(), None, None),
                },
                &[],
            );
            assert!(reply.get("ok").is_some(), "spawn {id} failed: {reply}");
        }

        // Start a foreground command in term-9002-1 and a background job in term-9002-2.
        assert!(rpc(
            &mut stream,
            next(),
            Request::Write {
                session: "term-9002-1".into(),
            },
            b"sleep 30\n",
        )
        .get("ok")
        .is_some());
        assert!(rpc(
            &mut stream,
            next(),
            Request::Write {
                session: "term-9002-2".into(),
            },
            b"sleep 30 &\n",
        )
        .get("ok")
        .is_some());

        // Wait until process inspection observes busy/jobs before detaching.
        assert!(
            wait_until(Duration::from_secs(5), || {
                let fg = rpc(
                    &mut stream,
                    next(),
                    Request::Context {
                        session: "term-9002-1".into(),
                    },
                    &[],
                );
                let bg = rpc(
                    &mut stream,
                    next(),
                    Request::Context {
                        session: "term-9002-2".into(),
                    },
                    &[],
                );
                fg.pointer("/ok/busy") == Some(&serde_json::Value::Bool(true))
                    && bg.pointer("/ok/jobs") == Some(&serde_json::Value::Bool(true))
            }),
            "expected OS context probe to detect foreground command and background job"
        );

        for id in ["term-9002-1", "term-9002-2"] {
            assert!(rpc(
                &mut stream,
                next(),
                Request::Detach { session: id.into() },
                &[],
            )
            .get("ok")
            .is_some());
        }

        // Wait well past 2x TTL and verify both shells remain alive.
        std::thread::sleep(Duration::from_millis(2400));
        let listed = listed_ids(&rpc(&mut stream, next(), Request::List, &[]));
        assert!(
            listed.contains(&"term-9002-1".to_owned()),
            "foreground command shell was wrongly reaped: {listed:?}"
        );
        assert!(
            listed.contains(&"term-9002-2".to_owned()),
            "background job shell was wrongly reaped: {listed:?}"
        );

        let _ = rpc(&mut stream, next(), Request::StopAll, &[]);
    }

    /// Detached agent sessions, tracked task runs, and protected plain shells
    /// are never reaped; unprotecting a plain shell allows it to be reaped.
    #[test]
    fn detached_agent_tracked_and_protected_shells_are_spared() {
        use crate::terminal::host::proto::Request;
        use crate::terminal::KillOrigin;
        use crate::test_support::env::wait_until;
        use std::time::Duration;

        let repo = temp_git_repo();
        let host = start_host_with_ttl(Duration::from_secs(60), Duration::from_millis(1000));
        let mut stream = std::os::unix::net::UnixStream::connect(&host.socket).unwrap();
        let mut req_id = 1u64;
        let mut next = || {
            let id = req_id;
            req_id += 1;
            id
        };

        assert!(rpc(
            &mut stream,
            next(),
            Request::Hello {
                protocol: super::PROTOCOL,
                build: crate::updates::CURRENT_VERSION.to_owned(),
            },
            &[],
        )
        .get("ok")
        .is_some());

        assert!(rpc(
            &mut stream,
            next(),
            Request::Spawn {
                request: plain_shell_request("term-9003-1", repo.path(), None, Some("claude")),
            },
            &[],
        )
        .get("ok")
        .is_some());
        assert!(rpc(
            &mut stream,
            next(),
            Request::Spawn {
                request: plain_shell_request("term-9003-2", repo.path(), Some("run-42"), None),
            },
            &[],
        )
        .get("ok")
        .is_some());
        assert!(rpc(
            &mut stream,
            next(),
            Request::Spawn {
                request: plain_shell_request("term-9003-3", repo.path(), None, None),
            },
            &[],
        )
        .get("ok")
        .is_some());

        assert!(rpc(
            &mut stream,
            next(),
            Request::SetProtected {
                session: "term-9003-3".into(),
                protected: true,
            },
            &[],
        )
        .get("ok")
        .is_some());

        std::thread::sleep(Duration::from_millis(200));
        for id in ["term-9003-1", "term-9003-2", "term-9003-3"] {
            assert!(rpc(
                &mut stream,
                next(),
                Request::Detach { session: id.into() },
                &[],
            )
            .get("ok")
            .is_some());
        }

        // Wait past 2x TTL: all three must remain alive.
        std::thread::sleep(Duration::from_millis(2400));
        let listed = listed_ids(&rpc(&mut stream, next(), Request::List, &[]));
        assert!(
            listed.contains(&"term-9003-1".to_owned()),
            "agent session was wrongly reaped: {listed:?}"
        );
        assert!(
            listed.contains(&"term-9003-2".to_owned()),
            "tracked task run was wrongly reaped: {listed:?}"
        );
        assert!(
            listed.contains(&"term-9003-3".to_owned()),
            "protected plain shell was wrongly reaped: {listed:?}"
        );

        // Unprotecting the plain shell makes it eligible for reaping.
        assert!(rpc(
            &mut stream,
            next(),
            Request::SetProtected {
                session: "term-9003-3".into(),
                protected: false,
            },
            &[],
        )
        .get("ok")
        .is_some());

        assert!(
            wait_until(Duration::from_secs(10), || {
                let ids = listed_ids(&rpc(&mut stream, next(), Request::List, &[]));
                !ids.contains(&"term-9003-3".to_owned())
            }),
            "unprotected idle plain shell was not reaped"
        );

        let receipts = rpc(&mut stream, next(), Request::Receipts, &[]);
        let found = receipts
            .pointer("/ok")
            .and_then(|v| v.as_array())
            .and_then(|arr| {
                arr.iter().find(|r| {
                    r.pointer("/payload/id").and_then(|s| s.as_str()) == Some("term-9003-3")
                })
            })
            .cloned()
            .expect("expected receipt for reaped unprotected shell");
        assert_eq!(
            found.get("kill_origin"),
            Some(&serde_json::to_value(KillOrigin::IdleReaper).unwrap())
        );

        let _ = rpc(&mut stream, next(), Request::StopAll, &[]);
    }

    /// Re-attaching a detached plain shell clears its detach timestamp and
    /// prevents it from being reaped.
    #[test]
    fn reattaching_detached_plain_shell_cancels_reaping() {
        use crate::terminal::host::proto::Request;
        use std::time::Duration;

        let repo = temp_git_repo();
        let host = start_host_with_ttl(Duration::from_secs(60), Duration::from_millis(1200));
        let mut stream = std::os::unix::net::UnixStream::connect(&host.socket).unwrap();
        let mut req_id = 1u64;
        let mut next = || {
            let id = req_id;
            req_id += 1;
            id
        };

        assert!(rpc(
            &mut stream,
            next(),
            Request::Hello {
                protocol: super::PROTOCOL,
                build: crate::updates::CURRENT_VERSION.to_owned(),
            },
            &[],
        )
        .get("ok")
        .is_some());

        assert!(rpc(
            &mut stream,
            next(),
            Request::Spawn {
                request: plain_shell_request("term-9004-1", repo.path(), None, None),
            },
            &[],
        )
        .get("ok")
        .is_some());

        std::thread::sleep(Duration::from_millis(150));
        assert!(rpc(
            &mut stream,
            next(),
            Request::Detach {
                session: "term-9004-1".into(),
            },
            &[],
        )
        .get("ok")
        .is_some());

        // Re-attach before TTL expires.
        std::thread::sleep(Duration::from_millis(400));
        assert!(rpc(
            &mut stream,
            next(),
            Request::Attach {
                session: "term-9004-1".into(),
                rows: 24,
                cols: 80,
                since_offset: None,
            },
            &[],
        )
        .get("ok")
        .is_some());

        // Wait well past the original detach TTL: session must remain alive.
        std::thread::sleep(Duration::from_millis(2000));
        let listed = listed_ids(&rpc(&mut stream, next(), Request::List, &[]));
        assert!(
            listed.contains(&"term-9004-1".to_owned()),
            "re-attached shell was wrongly reaped: {listed:?}"
        );

        let _ = rpc(&mut stream, next(), Request::StopAll, &[]);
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
            isolation: None,
        };
        write_frame(
            &mut desktop.stream,
            &Envelope {
                id: 2,
                request: Request::Spawn { request: req },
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
            detached_shell_ttl: super::DEFAULT_DETACHED_SHELL_TTL,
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
