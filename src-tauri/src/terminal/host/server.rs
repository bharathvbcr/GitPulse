//! `waylode-ptyd`: the process that holds the terminals.
//!
//! It runs the same engine the app runs in-process — `start_session`, the
//! reader, `OutputFlow`, `kill_session` — and serves concurrent
//! [`ClientRole::Controller`] and [`ClientRole::Observer`] peers over a private
//! same-UID unix socket (`getpeereid`/`SO_PEERCRED` enforced on every
//! connection).
//!
//! Because the PTY masters live here, an app that quits, crashes or is killed
//! takes no session with it: when the last controller disconnects, the host
//! detaches controller views (so `OutputFlow` enters `Route::Hold` and the
//! reader answers cursor queries), keeps reading into each session's ring,
//! keeps fanning live bytes out to subscribed observers, writes down every
//! exit, and waits for a controller to return.
//!
//! Each peer drains through its own writer thread and priority [`Outbox`] that
//! delivers control RPC replies ahead of PTY output bursts and sheds oldest
//! queued output for slow observers, so a stalled observer never blocks PTY
//! draining or interactive controller latency.

use super::proto::{
    self, ClientRole, Envelope, Hello, HostFrame, Request, Retired, WireEnded, WireNotice, PROTOCOL,
};
use super::receipts::Receipts;
use super::transcripts::{ArmError, Limits, Transcripts};
use crate::terminal::ring::ObserverTap;
use crate::terminal::{
    engine, Engine, OutputSink, Place, SessionEnded, SessionEvents, TerminalLossPayload,
    TranscriptRead,
};
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::io::BufReader;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How long a write to a peer may block before that peer is taken to be gone.
/// Each peer drains on its own writer thread, so a wedged observer never blocks
/// interactive controllers or the PTY reader.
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
/// Chunk size used when replaying the 512 KiB ring snapshot to an observer so
/// a full replay stays well within [`OBSERVER_OUTBOX_MAX_FRAMES`] and leaves
/// headroom for host-side redaction expansion.
const OBSERVER_REPLAY_CHUNK_BYTES: usize = 32 * 1024;
/// Bounded flush wait before closing a connection that only sent a single
/// refusal or `Retire` reply during handshake.
const HANDSHAKE_FLUSH_DEADLINE: Duration = Duration::from_millis(500);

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
/// introduction ending (`Introducing`'s drop, a failed hello included) or a
/// peer leaving (`disconnected`); one that is not idle looks again after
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
    /// One look. `visits` is `Link::visits`: a peer that has connected since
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

/// One connected peer (`Controller` or `Observer`).
struct Conn {
    id: u64,
    role: Mutex<ClientRole>,
    /// When true, `writer_loop` runs host-side secret redaction on every
    /// `HostFrame::Output` payload before writing it to the socket and marks
    /// the frame `redacted: true`.
    redact: AtomicBool,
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
            redact: AtomicBool::new(false),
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

    fn is_redacted(&self) -> bool {
        self.redact.load(Ordering::Acquire)
    }

    fn set_redact(&self, redact: bool) {
        self.redact.store(redact, Ordering::Release);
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

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

/// Redacts a raw PTY output chunk using the host's canonical secret redactor
/// before bytes leave `waylode-ptyd`. Runs on the observer's dedicated writer
/// thread so `Ring::push` and the PTY reader thread never pay redaction cost.
fn redact_output_bytes(raw: &[u8]) -> Vec<u8> {
    let lossy = String::from_utf8_lossy(raw);
    crate::ledger::redact::text(&lossy).into_bytes()
}

fn writer_loop(conn: Arc<Conn>, mut stream: UnixStream) {
    while let Some((frame, payload)) = conn.outbox.pop_next() {
        let res = match frame {
            HostFrame::Output { session, .. } if conn.is_redacted() => {
                let redacted_bytes = redact_output_bytes(&payload);
                if redacted_bytes.is_empty() {
                    Ok(())
                } else {
                    let mut write_res = Ok(());
                    for chunk in redacted_bytes.chunks(proto::MAX_PAYLOAD_BYTES) {
                        let out_frame = HostFrame::Output {
                            session: session.clone(),
                            redacted: true,
                        };
                        if let Err(err) = proto::write_frame(&mut stream, &out_frame, chunk) {
                            write_res = Err(err);
                            break;
                        }
                    }
                    write_res
                }
            }
            other => proto::write_frame(&mut stream, &other, &payload),
        };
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
    /// True while the last departing controller is running `detach_all`, so a
    /// reconnecting controller never attaches views before cleanup finishes.
    disconnecting: bool,
    /// Connections accepted whose first frame has not been dealt with. Each
    /// is a peer that may be about to connect, so the host is not idle while
    /// any exist: a visit begins at the accept, not at the hello.
    introducing: usize,
}

/// Multi-client connection table and per-session observer subscription map.
///
/// Lock ordering invariant: `Ring` -> `observer_subs` -> `Outbox::state`.
/// `observer_subs` is a leaf lock that never acquires `Ring`, `Engine::sessions`,
/// or `Link::state`, so the pre-routing tap inside `Ring::push` can never
/// deadlock with the PTY reader thread.
#[derive(Default)]
struct Link {
    state: Mutex<LinkState>,
    changed: Condvar,
    /// Per-session subscribed `ClientRole::Observer` peers receiving live
    /// pre-routing fan-out from `Ring::push`.
    observer_subs: Mutex<HashMap<String, Vec<Arc<Conn>>>>,
    /// How many peers have connected. The accept loop compares it from lap to
    /// lap, so a visit that began and ended between two laps still restarts
    /// the idle clock.
    visits: AtomicU64,
}

/// A connection that has been accepted and has not yet been introduced. The
/// host counts it as a peer on the way until this drops.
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
        if new_role == ClientRole::Controller {
            self.unsubscribe_observer_all(conn.id);
        }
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

    fn snapshot_controllers(&self) -> Vec<Arc<Conn>> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .connections
            .values()
            .filter(|c| c.role() == ClientRole::Controller)
            .cloned()
            .collect()
    }

    /// Registers `conn` to receive live pre-routing output fan-out for `session`.
    fn subscribe_observer(&self, session: &str, conn: &Arc<Conn>) {
        let mut subs = self
            .observer_subs
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let entry = subs.entry(session.to_owned()).or_default();
        if !entry.iter().any(|existing| existing.id == conn.id) {
            entry.push(conn.clone());
        }
    }

    /// Removes `conn_id` from `session`'s observer subscription list.
    fn unsubscribe_observer(&self, session: &str, conn_id: u64) -> bool {
        let mut subs = self
            .observer_subs
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let Some(peers) = subs.get_mut(session) else {
            return false;
        };
        let before = peers.len();
        peers.retain(|c| c.id != conn_id);
        let removed = peers.len() != before;
        if peers.is_empty() {
            subs.remove(session);
        }
        removed
    }

    /// Removes `conn_id` from every session's observer subscription list.
    fn unsubscribe_observer_all(&self, conn_id: u64) -> usize {
        let mut subs = self
            .observer_subs
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let mut removed = 0usize;
        subs.retain(|_, peers| {
            let before = peers.len();
            peers.retain(|c| c.id != conn_id);
            if peers.len() != before {
                removed += 1;
            }
            !peers.is_empty()
        });
        removed
    }

    /// Drops all observer subscriptions for a session that has exited.
    fn clear_session_observers(&self, session: &str) {
        self.observer_subs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(session);
    }

    /// Non-blocking pre-routing fan-out invoked from `Ring::push`.
    /// Delivers live output chunks to every subscribed `ClientRole::Observer`
    /// even when no controller is attached (`Route::Hold`).
    fn fanout_to_observers(&self, session: &str, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let observers: Vec<Arc<Conn>> = {
            let subs = self
                .observer_subs
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            match subs.get(session) {
                Some(peers) if !peers.is_empty() => peers.clone(),
                _ => return,
            }
        };
        for peer in observers {
            if peer.is_closed() || peer.role() != ClientRole::Observer {
                continue;
            }
            for chunk in data.chunks(proto::MAX_PAYLOAD_BYTES) {
                let _ = peer.send_output(
                    HostFrame::Output {
                        session: session.to_owned(),
                        redacted: false,
                    },
                    chunk.to_vec(),
                );
            }
        }
    }

    /// Sends controller-routed `OutputFlow` output/end frames ONLY to
    /// `ClientRole::Controller` peers (observers receive output via the
    /// independent `Ring::push` pre-routing tap so they never starve on
    /// `Route::Hold` and never receive duplicate frames).
    fn broadcast_controller_output(
        &self,
        session: &str,
        data: Option<&[u8]>,
    ) -> Result<(), String> {
        let controllers = self.snapshot_controllers();
        if controllers.is_empty() {
            return Err("no Waylode controller is connected".to_string());
        }
        let mut any_delivered = false;
        for peer in controllers {
            let res = match data {
                Some(bytes) => peer
                    .send_output(
                        HostFrame::Output {
                            session: session.to_owned(),
                            redacted: false,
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
            Err("no live Waylode controller accepted terminal output".to_string())
        }
    }

    fn broadcast_event(&self, frame: HostFrame) -> Result<(), String> {
        let peers = self.snapshot_peers();
        if peers.is_empty() {
            return Err("no Waylode peer is connected".to_string());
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

/// Pre-routing tap installed on `Engine::ring_taps` so every byte appended to
/// any session ring is fanned out to subscribed observers regardless of
/// controller `OutputFlow` state (`Route::Hold` included).
struct ObserverFanoutTap(Arc<Link>);

impl ObserverTap for ObserverFanoutTap {
    fn chunk(&self, session: &str, data: &[u8]) {
        self.0.fanout_to_observers(session, data);
    }
}

/// Queues a session's ring snapshot onto `conn`'s low-priority outbox lane in
/// bounded chunks so the `Attach` reply watermark keeps the snapshot strictly
/// ordered ahead of the attach reply.
fn enqueue_observer_replay(conn: &Arc<Conn>, session: &str, snapshot: &[u8]) {
    for chunk in snapshot.chunks(OBSERVER_REPLAY_CHUNK_BYTES) {
        if conn
            .send_output(
                HostFrame::Output {
                    session: session.to_owned(),
                    redacted: false,
                },
                chunk.to_vec(),
            )
            .is_err()
        {
            break;
        }
    }
}

/// Controller output sink routed through `OutputFlow`. Observers bypass this
/// sink and receive output from [`ObserverFanoutTap`] inside `Ring::push`.
fn link_sink(link: Arc<Link>) -> OutputSink {
    OutputSink::from_fn(move |session, data| link.broadcast_controller_output(session, data))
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

/// One session's events, as frames to every connected peer, and its exit on disk first.
struct HostEvents {
    link: Arc<Link>,
    receipts: Arc<Receipts>,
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
        self.link.clear_session_observers(&payload.id);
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
        if let Err(error) = self.link.broadcast_event(HostFrame::Exit { ended }) {
            log::info!(target: "terminal_host", "a session ended with no peer to tell; its receipt is kept: {error}");
        }
    }
}

struct Host {
    engine: Engine,
    link: Arc<Link>,
    receipts: Arc<Receipts>,
    /// Each session's saved output, or why the store could not be opened: a
    /// host that cannot keep transcripts still holds terminals, and says so
    /// when asked rather than answering as if it had looked.
    transcripts: Result<Arc<Transcripts>, String>,
    /// Test-only master holds (`Request::Hold`), scoped by owning connection id
    /// and released by `Release` or when that connection ends.
    holds: Mutex<HashMap<String, (u64, engine::MasterHold)>>,
    /// Set by a granted `Retire`: the accept loop ends.
    retire: AtomicBool,
    /// Wakes the accept loop when `retire` is set, when an introduction ends
    /// and when a peer leaves, which it would otherwise find only at its next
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
                    run_id: request.run_id.clone(),
                    signalled: self.signalled.clone(),
                });
                match engine::start_unobserved(&self.engine, request, self.sink(), events) {
                    Ok(started) => {
                        let (process, process_error) = match started.process {
                            Ok(process) => (Some(process), None),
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
                    return json(self.link.unsubscribe_observer(&session, conn.id));
                }
                json(engine::detach_session(&self.engine, &session)?)
            }
            Request::DetachAll => {
                if role == ClientRole::Observer {
                    return json(self.link.unsubscribe_observer_all(conn.id));
                }
                json(engine::detach_all(&self.engine))
            }
            Request::Attach {
                session,
                rows,
                cols,
            } => {
                if role == ClientRole::Observer {
                    // Observers register a per-session subscription and replay
                    // the 512 KiB ring snapshot ordered ahead of the attach
                    // reply, without resizing the PTY or detaching controller
                    // views.
                    let spawned = engine::observe_session(&self.engine, &session, |snapshot| {
                        enqueue_observer_replay(conn, &session, snapshot);
                        self.link.subscribe_observer(&session, conn);
                    })?;
                    return json(spawned);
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
                if role == ClientRole::Observer {
                    let spawned = engine::observe_tracked_session(
                        &self.engine,
                        &run_id,
                        |session_id, snapshot| {
                            enqueue_observer_replay(conn, session_id, snapshot);
                            self.link.subscribe_observer(session_id, conn);
                        },
                    );
                    return json(spawned);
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
            } => json(match &self.transcripts {
                Ok(transcripts) => transcripts.read(&session, max_bytes, redact, run_id.as_deref()),
                Err(why) => TranscriptRead::Unreadable {
                    reason: format!("this host could not open its transcript store: {why}"),
                },
            }),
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
            Request::OrchestrationSnapshot => json(engine::hosted_session_snapshot(&self.engine)),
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
                if conn.is_redacted() && role == ClientRole::Controller {
                    return conn.reply(
                        id,
                        Err("redacted observer connections may not escalate to controller".into()),
                    );
                }
                self.link.update_role(conn, role);
                conn.reply(id, json(role));
            }
            // Inline: a counter update under a short lock. Observers do not
            // credit or corrupt the controller's OutputFlow window.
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
                        Err("observer connections may not resize PTY dimensions".into()),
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

    /// A connection ended. Removes its observer subscriptions, releases only
    /// holds owned by that connection, promotes a new primary controller if
    /// needed, and runs `detach_all` ONLY when the last controller has
    /// disconnected — keeping observer subscriptions active and live.
    fn disconnected(&self, conn: &Arc<Conn>) {
        conn.close();
        self.link.unsubscribe_observer_all(conn.id);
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
            &build,
            ClientRole::Controller,
            false,
        ),
        Request::HelloPeer {
            protocol,
            build,
            role,
            redact,
        } => finish_hello(host, conn, id, protocol, &build, role, redact),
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

fn finish_hello(
    host: &Arc<Host>,
    conn: &Arc<Conn>,
    id: u64,
    protocol: u32,
    build: &str,
    role: ClientRole,
    redact: bool,
) -> bool {
    let mut state = host.link.wait_for_disconnecting();
    if host.retire.load(Ordering::Acquire) {
        drop(state);
        conn.reply(id, Err(RETIRING.into()));
        return false;
    }
    conn.set_role(role);
    conn.set_redact(redact);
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
    let link = Arc::new(Link::default());
    // Install the pre-routing observer fan-out tap before accepting any client
    // so every session's Ring::push fans out to subscribed observers even when
    // no controller view is attached (`Route::Hold`).
    engine
        .ring_taps
        .set_observer_tap(Arc::new(ObserverFanoutTap(link.clone())));
    let host = Arc::new(Host {
        engine,
        link,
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

    #[test]
    fn outbox_control_replies_preempt_output_and_respect_watermark() {
        use super::Outbox;
        use crate::terminal::host::proto::{ClientRole, HostFrame};

        let outbox = Outbox::new();
        outbox
            .push_output(
                HostFrame::Output {
                    session: "s1".into(),
                    redacted: false,
                },
                b"chunk-1".to_vec(),
                ClientRole::Controller,
            )
            .unwrap();
        let wm = outbox.current_low_seq();
        outbox
            .push_output(
                HostFrame::Output {
                    session: "s1".into(),
                    redacted: false,
                },
                b"chunk-2".to_vec(),
                ClientRole::Controller,
            )
            .unwrap();
        // Immediate high-priority reply preempts both chunks.
        outbox
            .push_high(
                HostFrame::Reply {
                    id: 10,
                    ok: Some(serde_json::Value::Null),
                    error: None,
                },
                Vec::new(),
            )
            .unwrap();
        // Watermarked reply waits only for chunk-1 (seq <= wm), then preempts chunk-2.
        outbox
            .push_high_after(
                HostFrame::Reply {
                    id: 11,
                    ok: Some(serde_json::Value::Null),
                    error: None,
                },
                Vec::new(),
                wm,
            )
            .unwrap();

        let (f1, _) = outbox.pop_next().unwrap();
        assert!(matches!(f1, HostFrame::Reply { id: 10, .. }));
        let (_, p2) = outbox.pop_next().unwrap();
        assert_eq!(p2, b"chunk-1");
        let (f3, _) = outbox.pop_next().unwrap();
        assert!(matches!(f3, HostFrame::Reply { id: 11, .. }));
        let (_, p4) = outbox.pop_next().unwrap();
        assert_eq!(p4, b"chunk-2");
    }

    #[test]
    fn outbox_slow_observer_sheds_oldest_output_without_blocking() {
        use super::{Outbox, OBSERVER_OUTBOX_MAX_BYTES};
        use crate::terminal::host::proto::{ClientRole, HostFrame};

        let outbox = Outbox::new();
        let chunk = vec![b'a'; 64 * 1024];
        for i in 0..48u8 {
            let mut data = chunk.clone();
            data[0] = i;
            outbox
                .push_output(
                    HostFrame::Output {
                        session: "s1".into(),
                        redacted: false,
                    },
                    data,
                    ClientRole::Observer,
                )
                .unwrap();
        }
        // Control reply must still preempt all queued output.
        outbox
            .push_high(
                HostFrame::Reply {
                    id: 99,
                    ok: Some(serde_json::Value::Null),
                    error: None,
                },
                Vec::new(),
            )
            .unwrap();
        outbox.close();

        let (first, _) = outbox.pop_next().unwrap();
        assert!(matches!(first, HostFrame::Reply { id: 99, .. }));

        let mut remaining_bytes = 0usize;
        let mut first_marker = None;
        let mut last_marker = None;
        while let Some((_, payload)) = outbox.pop_next() {
            if first_marker.is_none() {
                first_marker = Some(payload[0]);
            }
            last_marker = Some(payload[0]);
            remaining_bytes += payload.len();
        }
        assert!(
            outbox.dropped_output() > 0,
            "observer outbox should record shed frames"
        );
        assert!(
            remaining_bytes <= OBSERVER_OUTBOX_MAX_BYTES,
            "observer outbox exceeded cap: {remaining_bytes} > {OBSERVER_OUTBOX_MAX_BYTES}"
        );
        assert!(
            first_marker.unwrap() > 0,
            "oldest observer chunks should have been shed"
        );
        assert_eq!(
            last_marker,
            Some(47),
            "newest observer chunk must be retained"
        );
    }

    #[test]
    fn observer_is_strictly_read_only_and_ack_is_a_noop() {
        use crate::terminal::host::proto::{
            decode, read_frame, write_frame, ClientRole, Envelope, HostFrame, Request, PROTOCOL,
        };
        use crate::terminal::{Place, SpawnRequest};
        use std::os::unix::net::UnixStream;
        use std::time::Duration;

        let host = start_host(Duration::from_millis(300), None);
        let mut obs = UnixStream::connect(&host.socket).unwrap();
        obs.set_read_timeout(Some(Duration::from_secs(2))).unwrap();

        // Introduce as redacted Observer via HelloPeer.
        write_frame(
            &mut obs,
            &Envelope {
                id: 1,
                request: Request::HelloPeer {
                    protocol: PROTOCOL,
                    build: "test".into(),
                    role: ClientRole::Observer,
                    redact: true,
                },
            },
            &[],
        )
        .unwrap();
        let reply = read_reply(&mut obs).unwrap();
        assert!(
            reply.get("ok").is_some(),
            "HelloPeer observer failed: {reply:?}"
        );

        let mut next_id = 2u64;
        let mut send_and_expect_err = |req: Request, payload: &[u8]| {
            let id = next_id;
            next_id += 1;
            write_frame(&mut obs, &Envelope { id, request: req }, payload).unwrap();
            let (hdr, _) = read_frame(&mut obs).unwrap().unwrap();
            let frame: HostFrame = decode(&hdr).unwrap();
            match frame {
                HostFrame::Reply {
                    id: rid,
                    ok: None,
                    error: Some(_),
                } if rid == id => {}
                other => {
                    panic!("expected error reply for observer mutating request, got {other:?}")
                }
            }
        };

        send_and_expect_err(
            Request::Spawn {
                request: SpawnRequest {
                    session_id: "nope".into(),
                    place: Place::Task { cwd: "/tmp".into() },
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
                    isolation: None,
                },
            },
            &[],
        );
        send_and_expect_err(
            Request::Write {
                session: "s".into(),
            },
            b"ls\n",
        );
        send_and_expect_err(
            Request::Resize {
                session: "s".into(),
                rows: 40,
                cols: 120,
            },
            &[],
        );
        send_and_expect_err(
            Request::Kill {
                session: "s".into(),
            },
            &[],
        );
        send_and_expect_err(Request::StopAll, &[]);
        send_and_expect_err(Request::Limit { limit: 10 }, &[]);
        send_and_expect_err(Request::Stall { ms: 500 }, &[]);
        send_and_expect_err(
            Request::Hold {
                session: "s".into(),
            },
            &[],
        );
        send_and_expect_err(
            Request::SetRole {
                role: ClientRole::Controller,
            },
            &[],
        );

        // Ack must be a no-op returning Ok(null) so observers never corrupt OutputFlow.
        let ack_id = next_id;
        write_frame(
            &mut obs,
            &Envelope {
                id: ack_id,
                request: Request::Ack {
                    session: "s".into(),
                    bytes: 4096,
                },
            },
            &[],
        )
        .unwrap();
        let (hdr, _) = read_frame(&mut obs).unwrap().unwrap();
        let frame: HostFrame = decode(&hdr).unwrap();
        assert!(matches!(
            frame,
            HostFrame::Reply {
                id,
                ok: None | Some(serde_json::Value::Null),
                error: None
            } if id == ack_id
        ));
    }

    #[test]
    fn stalled_observer_never_blocks_controller_or_pty_draining() {
        use crate::terminal::host::proto::{
            decode, read_frame, write_frame, ClientRole, Envelope, HostFrame, Request, PROTOCOL,
        };
        use crate::terminal::{Place, SpawnRequest};
        use std::os::unix::net::UnixStream;
        use std::time::{Duration, Instant};

        let host = start_host(Duration::from_millis(300), None);
        let repo_dir = tempfile::tempdir().unwrap();
        assert!(std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(repo_dir.path())
            .status()
            .unwrap()
            .success());
        crate::test_support::trust_repo(repo_dir.path());
        let mut ctrl = UnixStream::connect(&host.socket).unwrap();
        ctrl.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        send_hello(&mut ctrl);
        assert!(read_reply(&mut ctrl).unwrap().get("ok").is_some());

        // Spawn a noisy session that prints > 1 MiB of output.
        write_frame(
            &mut ctrl,
            &Envelope {
                id: 2,
                request: Request::Spawn {
                    request: SpawnRequest {
                        session_id: "term-1002-1".into(),
                        place: Place::Task {
                            cwd: repo_dir.path().to_string_lossy().into_owned(),
                        },
                        rows: 24,
                        cols: 80,
                        program: Some("/bin/sh".into()),
                        args: Some(vec![
                            "-c".into(),
                            "i=0; while [ $i -lt 4000 ]; do printf 'line-%04d-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\\n' $i; i=$((i+1)); done; sleep 0.3".into(),
                        ]),
                        env: None,
                        run_id: None,
                        parent_session_id: None,
                        child_launcher: None,
                        child_title: None,
                        token_hash_hex: None,
                        isolation: None,
                    },
                },
            },
            &[],
        )
        .unwrap();
        loop {
            let (hdr, _) = read_frame(&mut ctrl).unwrap().unwrap();
            if let HostFrame::Reply { id: 2, ok, error } = decode(&hdr).unwrap() {
                assert!(ok.is_some() && error.is_none(), "spawn failed: {error:?}");
                break;
            }
        }

        // Connect an observer, attach to the noisy session, and NEVER read from obs!
        let mut obs = UnixStream::connect(&host.socket).unwrap();
        write_frame(
            &mut obs,
            &Envelope {
                id: 1,
                request: Request::HelloPeer {
                    protocol: PROTOCOL,
                    build: "test".into(),
                    role: ClientRole::Observer,
                    redact: true,
                },
            },
            &[],
        )
        .unwrap();
        write_frame(
            &mut obs,
            &Envelope {
                id: 2,
                request: Request::Attach {
                    session: "term-1002-1".into(),
                    cols: 0,
                    rows: 0,
                },
            },
            &[],
        )
        .unwrap();

        // While the observer is stalled, the controller must remain responsive.
        let started = Instant::now();
        write_frame(
            &mut ctrl,
            &Envelope {
                id: 3,
                request: Request::List,
            },
            &[],
        )
        .unwrap();
        loop {
            let (hdr, _) = read_frame(&mut ctrl).unwrap().unwrap();
            if let HostFrame::Reply { id: 3, ok, error } = decode(&hdr).unwrap() {
                assert!(ok.is_some() && error.is_none());
                break;
            }
        }
        assert!(
            started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(2)),
            "controller List RPC stalled behind slow observer ({:?})",
            started.elapsed()
        );

        let _ = write_frame(
            &mut ctrl,
            &Envelope {
                id: 4,
                request: Request::StopAll,
            },
            &[],
        );
        drop(obs);
        drop(ctrl);
    }
}
