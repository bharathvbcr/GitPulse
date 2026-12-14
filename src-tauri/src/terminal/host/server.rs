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

use super::broker::{AttachOutcome, BrokerDelivery, BrokerRegistry};
use super::proto::{
    self, CapabilityFlags, ClientRole, Envelope, Hello, HostFrame, Request, Retired, WireEnded,
    WireNotice, AUTOMATIC_INPUT, MIN_SUPPORTED_PROTOCOL, PROTOCOL,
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
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How long a write to the app may block before the app is taken to be gone.
/// A live app reads on a thread of its own, so only a stopped or wedged one
/// takes this long; its connection is closed and every session is detached,
/// which is what its death would have done.
pub const WRITE_DEADLINE: Duration = Duration::from_secs(5);
/// How long a new connection has to introduce itself.
const HELLO_DEADLINE: Duration = Duration::from_secs(5);
/// How long `introduce` / `Retire` waits for a connection whose peer has
/// already hung up to finish its `disconnected` cleanup.
const DEPARTING_SETTLE: Duration = Duration::from_secs(2);
/// The default for how long a host with no app and no sessions waits before it
/// exits.
pub const DEFAULT_IDLE_EXIT: Duration = Duration::from_secs(30);
/// Socket send buffer asked for: a few output messages, so a burst does not
/// make the reader wait on the app's read loop for each one.
const SEND_BUFFER_BYTES: libc::c_int = 1024 * 1024;
/// Maximum time to wait for a handshake/retire reply to flush before closing.
const HANDSHAKE_FLUSH_DEADLINE: Duration = Duration::from_secs(2);
/// Per-observer low-priority output queue bounds.
const OBSERVER_OUTBOX_MAX_FRAMES: usize = 64;
const OBSERVER_OUTBOX_MAX_BYTES: usize = 256 * 1024;
/// Per-controller low-priority output queue bounds.
const CONTROLLER_OUTBOX_MAX_FRAMES: usize = 256;
const CONTROLLER_OUTBOX_MAX_BYTES: usize = 2 * 1024 * 1024;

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

/// High-priority control reply or lifecycle event.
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
    writing: bool,
    closed: bool,
}

/// Per-connection priority outbox: control RPC replies (`high`) always jump
/// ahead of PTY output bursts (`low`), except when a reply carries an explicit
/// `after_low_seq` watermark (ring replay on `Attach`/`AttachTracked`).
struct Outbox {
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
    fn new() -> Self {
        Self::default()
    }

    fn current_low_seq(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .next_low_seq
    }

    fn push_high(&self, frame: HostFrame, payload: Vec<u8>) -> Result<(), String> {
        self.push_high_after(frame, payload, 0)
    }

    fn push_high_after(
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

    fn push_output(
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
                shed = true;
            }
        }
        if incoming_len > max_bytes {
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

    fn pop_next(&self) -> Option<(HostFrame, Vec<u8>)> {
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

    fn mark_written(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.writing = false;
        if state.high.is_empty() && state.low.is_empty() {
            self.changed.notify_all();
        }
    }

    fn wait_drained(&self, timeout: Duration) {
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

    fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.closed = true;
        self.changed.notify_all();
    }
}

/// One connected peer (`Controller` or `Observer`) with its negotiated
/// protocol version, granted [`CapabilityFlags`], and stable lease identity.
struct Conn {
    id: u64,
    role: Mutex<ClientRole>,
    capabilities: Mutex<CapabilityFlags>,
    client_instance_id: Mutex<String>,
    resume_offset: Mutex<Option<u64>>,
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
            client_instance_id: Mutex::new(format!("conn-{id}")),
            resume_offset: Mutex::new(None),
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

    fn client_instance_id(&self) -> String {
        self.client_instance_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set_client_instance_id(&self, id: String) {
        *self
            .client_instance_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = id;
    }

    fn resume_offset(&self) -> Option<u64> {
        *self
            .resume_offset
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn set_resume_offset(&self, offset: Option<u64>) {
        *self
            .resume_offset
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = offset;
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
            log::debug!(target: "terminal_host", "peer {} writer failed: {error}", conn.id);
            conn.close();
            break;
        }
    }
}

#[derive(Default)]
struct LinkState {
    next_id: u64,
    connections: HashMap<u64, Arc<Conn>>,
    /// Lease index: `client_instance_id -> active conn_id` for atomic
    /// connection replacement on fast reconnect.
    by_instance: HashMap<String, u64>,
    primary_controller: Option<u64>,
    disconnecting: bool,
    introducing: usize,
}

/// Multi-client connection table: 1 primary controller + N concurrent
/// observers/controllers.
#[derive(Default)]
struct Link {
    state: Mutex<LinkState>,
    changed: Condvar,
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

    fn register_locked(state: &mut LinkState, conn: &Arc<Conn>) -> Option<Arc<Conn>> {
        let instance_id = conn.client_instance_id();
        let replaced = state
            .by_instance
            .insert(instance_id, conn.id)
            .and_then(|old_id| state.connections.remove(&old_id));
        state.connections.insert(conn.id, conn.clone());
        if let Some(ref old) = replaced {
            if state.primary_controller == Some(old.id) {
                state.primary_controller = Some(conn.id);
            }
        }
        if conn.role() == ClientRole::Controller && state.primary_controller.is_none() {
            state.primary_controller = Some(conn.id);
        }
        replaced
    }

    fn connection(&self, conn_id: u64) -> Option<Arc<Conn>> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .connections
            .get(&conn_id)
            .cloned()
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

/// Routes each session's PTY output through its per-session [`SessionBroker`]
/// so every attached client drains independently on its own cursor and
/// flow-control window.
fn broker_sink(brokers: Arc<BrokerRegistry>, link: Arc<Link>) -> OutputSink {
    OutputSink::from_fn(move |session, data| match data {
        Some(bytes) => {
            let dispatch = brokers.on_output(session, bytes);
            let idle_shed = dispatch.deliveries.is_empty();
            deliver_broker_actions(&brokers, &link, session, dispatch.deliveries);
            if idle_shed {
                std::thread::sleep(Duration::from_millis(2));
            }
            if dispatch.delivered_to_controller {
                Ok(())
            } else {
                Err("no controller attached to answer cursor queries".to_string())
            }
        }
        None => {
            let peers = brokers.on_end(session);
            for conn_id in peers {
                if let Some(peer) = link.connection(conn_id) {
                    let _ = peer.send_high(
                        HostFrame::End {
                            session: session.to_owned(),
                        },
                        Vec::new(),
                    );
                }
            }
            Ok(())
        }
    })
    .relayed_to_views()
    .brokered()
}

fn deliver_broker_actions(
    brokers: &BrokerRegistry,
    link: &Link,
    session: &str,
    actions: Vec<BrokerDelivery>,
) {
    for action in actions {
        match action {
            BrokerDelivery::Output { conn_id, bytes } => {
                if let Some(peer) = link.connection(conn_id) {
                    let len = bytes.len();
                    match peer.send_output(
                        HostFrame::Output {
                            session: session.to_owned(),
                        },
                        bytes,
                    ) {
                        Ok(true) => {}
                        Ok(false) | Err(_) => {
                            if let Some(BrokerDelivery::Loss { message, .. }) =
                                brokers.note_send_failure(session, conn_id, len)
                            {
                                let _ = peer.send_high(
                                    HostFrame::Loss {
                                        loss: TerminalLossPayload {
                                            id: session.to_owned(),
                                            message,
                                        },
                                    },
                                    Vec::new(),
                                );
                            }
                        }
                    }
                }
            }
            BrokerDelivery::Loss { conn_id, message }
            | BrokerDelivery::ObserverDropped { conn_id, message } => {
                if let Some(peer) = link.connection(conn_id) {
                    let _ = peer.send_high(
                        HostFrame::Loss {
                            loss: TerminalLossPayload {
                                id: session.to_owned(),
                                message,
                            },
                        },
                        Vec::new(),
                    );
                }
            }
        }
    }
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
    brokers: Arc<BrokerRegistry>,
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
        self.brokers.remove_session(&payload.id);
        mark_signalled(&mut payload, self.signalled.load(Ordering::SeqCst));
        let ended = WireEnded {
            payload,
            ended_by_gitpulse: ended.ended_by_gitpulse,
            program: ended.program,
            cwd: ended.cwd,
            run_id: self.run_id.clone(),
        };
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
    brokers: Arc<BrokerRegistry>,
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
        broker_sink(self.brokers.clone(), self.link.clone())
    }

    fn apply_broker_resize(&self, session: &str, size: Option<(u16, u16)>) {
        if let Some((rows, cols)) = size {
            if let Err(error) = engine::resize_session(&self.engine, session, rows, cols) {
                log::debug!(
                    target: "terminal_host",
                    "broker resize for session '{}' to {}x{} skipped: {error}",
                    session,
                    rows,
                    cols
                );
            }
        }
    }

    fn enqueue_attach_outcome(conn: &Arc<Conn>, session: &str, outcome: AttachOutcome) {
        if outcome.lost_bytes > 0 {
            let _ = conn.send_high(
                HostFrame::Loss {
                    loss: TerminalLossPayload {
                        id: session.to_owned(),
                        message: crate::terminal::ring::lost_notice(outcome.lost_bytes),
                    },
                },
                Vec::new(),
            );
        }
        for chunk in outcome.replay_chunks {
            let _ = conn.send_output(
                HostFrame::Output {
                    session: session.to_owned(),
                },
                chunk,
            );
        }
        if outcome.ended {
            let _ = conn.send_high(
                HostFrame::End {
                    session: session.to_owned(),
                },
                Vec::new(),
            );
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
                if let Ok(transcripts) = &self.transcripts {
                    match transcripts.arm(&session, request.run_id.as_deref()) {
                        Ok(tap) => self.engine.ring_taps.arm(&session, tap),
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
                    brokers: self.brokers.clone(),
                    receipts: self.receipts.clone(),
                    run_id: request.run_id.clone(),
                    signalled: self.signalled.clone(),
                });
                let spawn_rows = request.rows;
                let spawn_cols = request.cols;
                self.brokers.attach(
                    &session,
                    conn.id,
                    conn.client_instance_id(),
                    role,
                    caps,
                    spawn_rows,
                    spawn_cols,
                    None,
                );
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
                        self.engine.ring_taps.disarm(&session);
                        if !self.engine.lock_sessions().contains_key(&session) {
                            self.brokers.remove_session(&session);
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
                let exists = self.engine.lock_sessions().contains_key(&session);
                let (_, target_resize) = self.brokers.detach(&session, conn.id);
                self.apply_broker_resize(&session, target_resize);
                json(exists)
            }
            Request::DetachAll => {
                let (count, resizes) = self.brokers.detach_conn(conn.id);
                for (session, size) in resizes {
                    self.apply_broker_resize(&session, Some(size));
                }
                json(count)
            }
            Request::Attach {
                session,
                rows,
                cols,
                resume_offset,
            } => {
                let listed = engine::list_sessions(&self.engine)?;
                let Some(info) = listed.into_iter().find(|s| s.id == session) else {
                    return Err(format!("Terminal session '{session}' has ended"));
                };
                let outcome = self.brokers.attach(
                    &info.id,
                    conn.id,
                    conn.client_instance_id(),
                    role,
                    caps,
                    rows,
                    cols,
                    resume_offset.or_else(|| conn.resume_offset()),
                );
                let target_resize = outcome.target_resize;
                Self::enqueue_attach_outcome(conn, &info.id, outcome);
                self.apply_broker_resize(&info.id, target_resize);
                json(crate::terminal::TerminalSpawned {
                    id: info.id,
                    shell: info.shell,
                    cwd: info.cwd,
                    isolation: info.isolation,
                })
            }
            Request::AttachTracked {
                run_id,
                rows,
                cols,
                resume_offset,
            } => {
                let listed = engine::list_sessions(&self.engine)?;
                let Some(info) = listed
                    .into_iter()
                    .find(|s| s.run_id.as_deref() == Some(run_id.as_str()))
                else {
                    return json(Option::<crate::terminal::TerminalSpawned>::None);
                };
                let outcome = self.brokers.attach(
                    &info.id,
                    conn.id,
                    conn.client_instance_id(),
                    role,
                    caps,
                    rows,
                    cols,
                    resume_offset.or_else(|| conn.resume_offset()),
                );
                let target_resize = outcome.target_resize;
                Self::enqueue_attach_outcome(conn, &info.id, outcome);
                self.apply_broker_resize(&info.id, target_resize);
                json(Some(crate::terminal::TerminalSpawned {
                    id: info.id,
                    shell: info.shell,
                    cwd: info.cwd,
                    isolation: info.isolation,
                }))
            }
            Request::SetResizePolicy { session, policy } => {
                if !caps.has_full_control() {
                    return Err("observer connections may not change resize policy".into());
                }
                if !self.engine.lock_sessions().contains_key(&session) {
                    return Err(format!("Terminal session '{session}' has ended"));
                }
                let target = self.brokers.set_resize_policy(&session, policy);
                self.apply_broker_resize(&session, target);
                json(policy)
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
            Request::List => {
                let mut sessions = engine::list_sessions(&self.engine)?;
                for item in &mut sessions {
                    item.detached = !self.brokers.is_attached(&item.id, conn.id);
                }
                json(sessions)
            }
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
                self.link.update_role(conn, role);
                self.brokers.update_client_role(conn.id, role, caps);
                conn.reply(id, json(role));
            }
            Request::Ack { session, bytes } => {
                match self.brokers.acknowledge(&session, conn.id, bytes) {
                    Ok(actions) => {
                        deliver_broker_actions(&self.brokers, &self.link, &session, actions);
                        conn.reply(id, Ok(serde_json::Value::Null));
                    }
                    Err(error) => conn.reply(id, Err(error)),
                }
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
                if (flags & AUTOMATIC_INPUT) == 0 {
                    self.brokers.record_human_input(&session, conn.id);
                }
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
                let target = match self.brokers.evaluate_resize(
                    &session,
                    conn.id,
                    conn.role(),
                    conn.capabilities(),
                    rows,
                    cols,
                ) {
                    Ok(Some(size)) => size,
                    Ok(None) => return conn.reply(id, Ok(serde_json::Value::Null)),
                    Err(error) => return conn.reply(id, Err(error)),
                };
                let lane = match self.engine.geometry_lane(&session) {
                    Ok(lane) => lane,
                    Err(error) => return conn.reply(id, Err(error)),
                };
                let (host, reply_to) = (self.clone(), conn.clone());
                let queued = lane.spawn("terminal_resize", move || {
                    let resized =
                        engine::resize_session(&host.engine, &session, target.0, target.1);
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

    fn disconnected(&self, conn: &Arc<Conn>) {
        conn.close();
        let instance_id = conn.client_instance_id();
        {
            let mut state = self
                .link
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let Some(_removed) = state.connections.remove(&conn.id) else {
                return;
            };
            if state.by_instance.get(&instance_id) == Some(&conn.id) {
                state.by_instance.remove(&instance_id);
            }
            if state.primary_controller == Some(conn.id) {
                state.primary_controller = state
                    .connections
                    .values()
                    .filter(|c| c.role() == ClientRole::Controller)
                    .map(|c| c.id)
                    .min();
            }
            self.link.changed.notify_all();
        }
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
        let (detached, resizes) = self.brokers.detach_conn(conn.id);
        for (session, size) in resizes {
            self.apply_broker_resize(&session, Some(size));
        }
        log::debug!(
            target: "terminal_host",
            "peer {} ({:?}) disconnected; detached from {} broker stream(s)",
            conn.id,
            conn.role(),
            detached
        );
        self.wake.notify();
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
                log::warn!(target: "terminal_host", "an unreadable request ended peer {}: {error}", conn.id);
                break;
            }
        }
    }
}

/// What a host that has been granted a `Retire` answers a late hello with. The
/// app tells it from a refusal of the app itself, and starts another host.
pub(super) const RETIRING: &str = "This terminal host is retiring.";

/// The first frame: `hello` (legacy v6/v7 compat shim), `hello_peer` (v8), or `retire`.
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
            None,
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
            client_instance_id,
            resume_offset,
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
            client_instance_id,
            resume_offset,
            false,
        ),
        Request::Retire => {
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
    client_instance_id: Option<String>,
    resume_offset: Option<u64>,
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

    if claim_exclusive_primary {
        conn.set_role(ClientRole::Controller);
        conn.set_capabilities(CapabilityFlags::CONTROLLER_ALL);
        conn.set_negotiated_protocol(PROTOCOL);
        conn.set_client_instance_id(format!("legacy-hello-{}", conn.id));
        conn.set_resume_offset(None);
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
            log::warn!(target: "terminal_host", "an app speaking protocol {protocol} (build {build}) was turned away; this host speaks {PROTOCOL}");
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
        if negotiated.is_some_and(|v| v >= 8) {
            let valid_id = client_instance_id
                .as_deref()
                .map(str::trim)
                .is_some_and(|s| !s.is_empty());
            if !valid_id {
                drop(state);
                conn.reply(
                    id,
                    Err("protocol 8 handshake requires a non-empty client_instance_id".into()),
                );
                return false;
            }
        }
        let requested = requested_capabilities.unwrap_or_else(|| CapabilityFlags::for_role(role));
        let granted = requested.clamp_for_role(role);
        conn.set_role(role);
        conn.set_capabilities(granted);
        if let Some(proto_ver) = negotiated {
            conn.set_negotiated_protocol(proto_ver);
        }
        let instance_id = client_instance_id
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("legacy-peer-{}", conn.id));
        conn.set_client_instance_id(instance_id);
        conn.set_resume_offset(resume_offset);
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
        log::info!(target: "terminal_host", "peer {} ({role:?}, build {build}) connected to host build {}", conn.id, crate::updates::CURRENT_VERSION);
    }
    let replaced = Link::register_locked(&mut state, conn);
    let transferred = if let Some(old_conn) = replaced {
        let items = host.brokers.transfer_lease(
            old_conn.id,
            conn.id,
            conn.role(),
            conn.capabilities(),
            resume_offset,
        );
        {
            let mut holds = host.holds.lock().unwrap_or_else(PoisonError::into_inner);
            for (owner, _) in holds.values_mut() {
                if *owner == old_conn.id {
                    *owner = conn.id;
                }
            }
        }
        old_conn.close();
        items
    } else {
        Vec::new()
    };
    host.link.visits.fetch_add(1, Ordering::Release);
    host.link.changed.notify_all();
    drop(state);

    for item in transferred {
        if item.lost_bytes > 0 {
            let _ = conn.send_high(
                HostFrame::Loss {
                    loss: TerminalLossPayload {
                        id: item.session.clone(),
                        message: crate::terminal::ring::lost_notice(item.lost_bytes),
                    },
                },
                Vec::new(),
            );
        }
        for chunk in item.replay_chunks {
            let _ = conn.send_output(
                HostFrame::Output {
                    session: item.session.clone(),
                },
                chunk,
            );
        }
        if item.ended {
            let _ = conn.send_high(
                HostFrame::End {
                    session: item.session,
                },
                Vec::new(),
            );
        }
    }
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
    let host = Arc::new(Host {
        engine,
        link: Arc::default(),
        brokers: Arc::new(BrokerRegistry::default()),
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
                request: Request::HelloPeer {
                    protocol: super::PROTOCOL,
                    min_protocol: Some(super::MIN_SUPPORTED_PROTOCOL),
                    max_protocol: Some(super::PROTOCOL),
                    build: crate::updates::CURRENT_VERSION.to_owned(),
                    role: super::ClientRole::Controller,
                    capabilities: Some(super::CapabilityFlags::CONTROLLER_ALL),
                    client_instance_id: Some("test-visit-client".to_owned()),
                    resume_offset: None,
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
        use crate::terminal::host::proto::{
            write_frame, CapabilityFlags, ClientRole, Envelope, Request, MIN_SUPPORTED_PROTOCOL,
        };
        let hello = Envelope {
            id: 1,
            request: Request::HelloPeer {
                protocol: super::PROTOCOL,
                min_protocol: Some(MIN_SUPPORTED_PROTOCOL),
                max_protocol: Some(super::PROTOCOL),
                build: crate::updates::CURRENT_VERSION.to_owned(),
                role: ClientRole::Controller,
                capabilities: Some(CapabilityFlags::CONTROLLER_ALL),
                client_instance_id: Some("test-unit-client".to_owned()),
                resume_offset: None,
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
    fn protocol_8_enforces_client_instance_id_and_compat_shim_detects_v6_v7_skew() {
        use crate::terminal::host::proto::{
            self, CapabilityFlags, ClientRole, Envelope, Hello, HostFrame, Request,
            MIN_SUPPORTED_PROTOCOL, PROTOCOL,
        };
        use std::io::BufReader;
        use std::os::unix::net::UnixStream;
        use std::time::{Duration, Instant};

        let host = start_host(Duration::from_millis(120), None);
        let rpc = |stream: &mut UnixStream,
                   reader: &mut BufReader<UnixStream>,
                   id: u64,
                   request: Request|
         -> HostFrame {
            proto::write_frame(stream, &Envelope { id, request }, b"").unwrap();
            loop {
                let (hdr, _) = proto::read_frame(reader).unwrap().expect("eof");
                let frame: HostFrame = proto::decode(&hdr).unwrap();
                if matches!(frame, HostFrame::Reply { id: rid, .. } if rid == id) {
                    return frame;
                }
            }
        };

        // 1. PROTOCOL 8 HelloPeer without client_instance_id is rejected.
        let mut bad = UnixStream::connect(&host.socket).unwrap();
        let mut bad_reader = BufReader::new(bad.try_clone().unwrap());
        let bad_reply = rpc(
            &mut bad,
            &mut bad_reader,
            1,
            Request::HelloPeer {
                protocol: PROTOCOL,
                min_protocol: Some(MIN_SUPPORTED_PROTOCOL),
                max_protocol: Some(PROTOCOL),
                build: "1.0.0".into(),
                role: ClientRole::Controller,
                capabilities: Some(CapabilityFlags::CONTROLLER_ALL),
                client_instance_id: None,
                resume_offset: None,
            },
        );
        assert!(
            matches!(bad_reply, HostFrame::Reply { error: Some(ref e), .. } if e.contains("client_instance_id")),
            "v8 HelloPeer without client_instance_id must be rejected: {bad_reply:?}"
        );

        // 2. Legacy v6 and v7 Request::Hello frames receive Hello with PROTOCOL=8
        //    and are disconnected cleanly so older binaries detect protocol skew.
        for legacy_proto in [6u32, 7u32] {
            let mut old = UnixStream::connect(&host.socket).unwrap();
            let mut old_reader = BufReader::new(old.try_clone().unwrap());
            let old_reply = rpc(
                &mut old,
                &mut old_reader,
                1,
                Request::Hello {
                    protocol: legacy_proto,
                    build: "legacy".into(),
                },
            );
            let HostFrame::Reply {
                ok: Some(val),
                error: None,
                ..
            } = old_reply
            else {
                panic!("v{legacy_proto} Hello must get skew reply: {old_reply:?}");
            };
            let hello: Hello = serde_json::from_value(val).unwrap();
            assert_eq!(hello.protocol, PROTOCOL);
            assert!(
                proto::read_frame(&mut old_reader).unwrap().is_none(),
                "v{legacy_proto} Hello peer must be disconnected after skew reply"
            );
        }

        let _ = Instant::now();
        let code = host.exited.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(code, super::exit_code::IDLE);
    }

    #[test]
    fn lease_replacement_evicts_old_socket_without_detaching_other_peers() {
        use crate::terminal::host::proto::{
            self, CapabilityFlags, ClientRole, Envelope, HostFrame, Request,
            MIN_SUPPORTED_PROTOCOL, PROTOCOL,
        };
        use std::io::BufReader;
        use std::os::unix::net::UnixStream;
        use std::time::Duration;

        let host = start_host(Duration::from_millis(120), None);
        let rpc = |stream: &mut UnixStream,
                   reader: &mut BufReader<UnixStream>,
                   id: u64,
                   request: Request|
         -> HostFrame {
            proto::write_frame(stream, &Envelope { id, request }, b"").unwrap();
            loop {
                let (hdr, _) = proto::read_frame(reader).unwrap().expect("eof");
                let frame: HostFrame = proto::decode(&hdr).unwrap();
                if matches!(frame, HostFrame::Reply { id: rid, .. } if rid == id) {
                    return frame;
                }
            }
        };

        let mut peer_a1 = UnixStream::connect(&host.socket).unwrap();
        let mut peer_a1_reader = BufReader::new(peer_a1.try_clone().unwrap());
        let r1 = rpc(
            &mut peer_a1,
            &mut peer_a1_reader,
            1,
            Request::HelloPeer {
                protocol: PROTOCOL,
                min_protocol: Some(MIN_SUPPORTED_PROTOCOL),
                max_protocol: Some(PROTOCOL),
                build: "1.0.0".into(),
                role: ClientRole::Controller,
                capabilities: Some(CapabilityFlags::CONTROLLER_ALL),
                client_instance_id: Some("desktop-1".into()),
                resume_offset: None,
            },
        );
        assert!(matches!(
            r1,
            HostFrame::Reply {
                ok: Some(_),
                error: None,
                ..
            }
        ));

        let mut peer_b = UnixStream::connect(&host.socket).unwrap();
        let mut peer_b_reader = BufReader::new(peer_b.try_clone().unwrap());
        let r2 = rpc(
            &mut peer_b,
            &mut peer_b_reader,
            1,
            Request::HelloPeer {
                protocol: PROTOCOL,
                min_protocol: Some(MIN_SUPPORTED_PROTOCOL),
                max_protocol: Some(PROTOCOL),
                build: "1.0.0".into(),
                role: ClientRole::Observer,
                capabilities: Some(CapabilityFlags::READ_ONLY),
                client_instance_id: Some("observer-2".into()),
                resume_offset: None,
            },
        );
        assert!(matches!(
            r2,
            HostFrame::Reply {
                ok: Some(_),
                error: None,
                ..
            }
        ));

        // Fast reconnect with same client_instance_id evicts peer_a1 without affecting peer_b.
        let mut peer_a2 = UnixStream::connect(&host.socket).unwrap();
        let mut peer_a2_reader = BufReader::new(peer_a2.try_clone().unwrap());
        let r3 = rpc(
            &mut peer_a2,
            &mut peer_a2_reader,
            1,
            Request::HelloPeer {
                protocol: PROTOCOL,
                min_protocol: Some(MIN_SUPPORTED_PROTOCOL),
                max_protocol: Some(PROTOCOL),
                build: "1.0.0".into(),
                role: ClientRole::Controller,
                capabilities: Some(CapabilityFlags::CONTROLLER_ALL),
                client_instance_id: Some("desktop-1".into()),
                resume_offset: None,
            },
        );
        assert!(matches!(
            r3,
            HostFrame::Reply {
                ok: Some(_),
                error: None,
                ..
            }
        ));

        peer_a1_reader
            .get_ref()
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        assert!(
            proto::read_frame(&mut peer_a1_reader)
                .map(|opt| opt.is_none())
                .unwrap_or(true),
            "evicted socket must close cleanly"
        );

        assert!(matches!(
            rpc(&mut peer_a2, &mut peer_a2_reader, 2, Request::List),
            HostFrame::Reply {
                ok: Some(_),
                error: None,
                ..
            }
        ));
        assert!(matches!(
            rpc(&mut peer_b, &mut peer_b_reader, 2, Request::List),
            HostFrame::Reply {
                ok: Some(_),
                error: None,
                ..
            }
        ));

        drop(peer_a1);
        drop(peer_a1_reader);
        drop(peer_a2);
        drop(peer_a2_reader);
        drop(peer_b);
        drop(peer_b_reader);
        let code = host.exited.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(code, super::exit_code::IDLE);
    }
}
