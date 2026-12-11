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
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufReader, Write};
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
/// Brief grace when a second `Hello` arrives before EOF is visible (e.g. a
/// final fire-and-forget frame queued ahead of FIN). Wakes immediately via
/// `Condvar` when the departing connection ends.
const HANDOFF_GRACE: Duration = Duration::from_millis(250);
/// The default for how long a host with no app and no sessions waits before it
/// exits.
pub const DEFAULT_IDLE_EXIT: Duration = Duration::from_secs(30);
/// Socket send buffer asked for: capped at 256 KiB (four writer batches) so
/// high-priority control replies preempt output bursts before a 1 MiB kernel
/// buffer fills ahead of them.
const SEND_BUFFER_BYTES: libc::c_int = 256 * 1024;
/// Maximum bytes gathered into a single `write_all` batch by
/// `terminal-host-writer`, keeping socket writes small enough for control
/// replies to preempt visible output bursts promptly.
const WRITER_BATCH_BYTES: usize = 64 * 1024;
/// Per-visit deficit round-robin quantum for visible (and background) session
/// queues in [`WriterQueue`].
const VISIBLE_DRR_QUANTUM: usize = 16 * 1024;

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

struct QueuedFrame {
    seq: u64,
    bytes: Vec<u8>,
}

struct ControlFrame {
    bytes: Vec<u8>,
    /// When set, every frame queued for this session with `seq < barrier_seq`
    /// is drained ahead of this control frame (used for `Attach` /
    /// `AttachTracked` replay ordering and per-session `Exit` ordering).
    barrier: Option<(String, u64)>,
}

#[derive(Default)]
struct SessionQueue {
    frames: VecDeque<QueuedFrame>,
    deficit: usize,
    credited: bool,
}

/// Three-tier priority queue for host-to-app socket writes:
/// 1. `control`: replies, notices, scan drops, and session exits.
/// 2. `visible`: per-session queues for visible output and ordered session
///    events (`End`, `Loss`), scheduled with deficit round-robin.
/// 3. `low`: per-session queues for backgrounded tabs, drained only when both
///    higher tiers are empty.
#[derive(Default)]
struct WriterQueue {
    next_seq: u64,
    control: VecDeque<ControlFrame>,
    visible: HashMap<String, SessionQueue>,
    visible_order: VecDeque<String>,
    low: HashMap<String, SessionQueue>,
    low_order: VecDeque<String>,
    background: HashSet<String>,
}

impl WriterQueue {
    fn is_empty(&self) -> bool {
        self.control.is_empty() && self.visible.is_empty() && self.low.is_empty()
    }

    fn alloc_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        seq
    }

    fn push_control(&mut self, bytes: Vec<u8>, barrier_session: Option<String>) {
        let seq = self.alloc_seq();
        let barrier = barrier_session.map(|session| (session, seq));
        self.control.push_back(ControlFrame { bytes, barrier });
    }

    fn push_session(&mut self, session: &str, bytes: Vec<u8>) {
        let seq = self.alloc_seq();
        let frame = QueuedFrame { seq, bytes };
        if self.background.contains(session) {
            if !self.low.contains_key(session) {
                self.low_order.push_back(session.to_owned());
            }
            self.low
                .entry(session.to_owned())
                .or_default()
                .frames
                .push_back(frame);
        } else {
            if !self.visible.contains_key(session) {
                self.visible_order.push_back(session.to_owned());
            }
            self.visible
                .entry(session.to_owned())
                .or_default()
                .frames
                .push_back(frame);
        }
    }

    fn push_frame(&mut self, header: &HostFrame, bytes: Vec<u8>, barrier_session: Option<String>) {
        match header {
            HostFrame::Reply { .. } => self.push_control(bytes, barrier_session),
            HostFrame::Notice { .. } | HostFrame::ScanDrops { .. } => {
                self.push_control(bytes, None);
            }
            HostFrame::Exit { ended } => {
                self.push_control(bytes, Some(ended.payload.id.clone()));
            }
            HostFrame::Output { session } | HostFrame::End { session } => {
                self.push_session(session, bytes);
            }
            HostFrame::Loss { loss } => {
                self.push_session(&loss.id, bytes);
            }
        }
    }

    /// Updates which sessions belong in the `low` tier, migrating any already
    /// queued frames between `visible` and `low` while preserving per-session
    /// FIFO order.
    fn set_background(&mut self, sessions: &[String]) {
        let next_bg: HashSet<String> = sessions.iter().cloned().collect();
        let to_low: Vec<String> = self
            .visible
            .keys()
            .filter(|id| next_bg.contains(*id))
            .cloned()
            .collect();
        for id in to_low {
            if let Some(mut queue) = self.visible.remove(&id) {
                self.visible_order.retain(|s| s != &id);
                queue.deficit = 0;
                queue.credited = false;
                if !queue.frames.is_empty() {
                    if !self.low.contains_key(&id) {
                        self.low_order.push_back(id.clone());
                    }
                    self.low.entry(id).or_default().frames.extend(queue.frames);
                }
            }
        }
        let to_visible: Vec<String> = self
            .low
            .keys()
            .filter(|id| !next_bg.contains(*id))
            .cloned()
            .collect();
        for id in to_visible {
            if let Some(mut queue) = self.low.remove(&id) {
                self.low_order.retain(|s| s != &id);
                queue.deficit = 0;
                queue.credited = false;
                if !queue.frames.is_empty() {
                    if !self.visible.contains_key(&id) {
                        self.visible_order.push_back(id.clone());
                    }
                    self.visible
                        .entry(id)
                        .or_default()
                        .frames
                        .extend(queue.frames);
                }
            }
        }
        self.background = next_bg;
    }

    /// Drains frames for `session` with `seq < barrier_seq` into `batch` up to
    /// [`WRITER_BATCH_BYTES`]. Returns `true` when no frames older than
    /// `barrier_seq` remain for `session`.
    fn drain_session_before(
        &mut self,
        session: &str,
        barrier_seq: u64,
        batch: &mut Vec<Vec<u8>>,
        batch_bytes: &mut usize,
    ) -> bool {
        let in_visible = self.visible.contains_key(session);
        let (queues, order) = if in_visible {
            (&mut self.visible, &mut self.visible_order)
        } else if self.low.contains_key(session) {
            (&mut self.low, &mut self.low_order)
        } else {
            return true;
        };
        let Some(queue) = queues.get_mut(session) else {
            return true;
        };
        while let Some(front) = queue.frames.front() {
            if front.seq >= barrier_seq {
                break;
            }
            let frame_len = front.bytes.len();
            if *batch_bytes > 0 && *batch_bytes + frame_len > WRITER_BATCH_BYTES {
                return false;
            }
            let frame = queue.frames.pop_front().unwrap();
            *batch_bytes += frame_len;
            batch.push(frame.bytes);
        }
        let drained = queue
            .frames
            .front()
            .is_none_or(|front| front.seq >= barrier_seq);
        if queue.frames.is_empty() {
            queues.remove(session);
            order.retain(|s| s != session);
        }
        drained
    }

    fn pop_drr_tier(
        queues: &mut HashMap<String, SessionQueue>,
        order: &mut VecDeque<String>,
        batch: &mut Vec<Vec<u8>>,
        batch_bytes: &mut usize,
    ) {
        while *batch_bytes < WRITER_BATCH_BYTES {
            let Some(session_id) = order.pop_front() else {
                break;
            };
            let Some(queue) = queues.get_mut(&session_id) else {
                continue;
            };
            if queue.frames.is_empty() {
                queues.remove(&session_id);
                continue;
            }
            if !queue.credited {
                queue.deficit = queue.deficit.saturating_add(VISIBLE_DRR_QUANTUM);
                queue.credited = true;
            }
            let mut hit_batch_cap = false;
            while let Some(front) = queue.frames.front() {
                let frame_len = front.bytes.len();
                if frame_len > queue.deficit {
                    break;
                }
                if *batch_bytes > 0 && *batch_bytes + frame_len > WRITER_BATCH_BYTES {
                    hit_batch_cap = true;
                    break;
                }
                let frame = queue.frames.pop_front().unwrap();
                queue.deficit -= frame_len;
                *batch_bytes += frame_len;
                batch.push(frame.bytes);
            }
            if queue.frames.is_empty() {
                queues.remove(&session_id);
            } else if hit_batch_cap {
                order.push_front(session_id);
                break;
            } else {
                queue.credited = false;
                order.push_back(session_id);
            }
        }
    }

    /// Pops the next write batch up to [`WRITER_BATCH_BYTES`], strictly
    /// draining `control` first, then `visible` via per-session deficit
    /// round-robin, and `low` only when both higher tiers are empty.
    fn pop_writer_batch(&mut self) -> Vec<Vec<u8>> {
        let mut batch = Vec::new();
        let mut batch_bytes = 0usize;
        if !self.control.is_empty() {
            while let Some(front) = self.control.front() {
                let barrier = front.barrier.clone();
                if let Some((session, barrier_seq)) = barrier {
                    if !self.drain_session_before(
                        &session,
                        barrier_seq,
                        &mut batch,
                        &mut batch_bytes,
                    ) {
                        break;
                    }
                }
                let Some(front) = self.control.front() else {
                    break;
                };
                let frame_len = front.bytes.len();
                if batch_bytes > 0 && batch_bytes + frame_len > WRITER_BATCH_BYTES {
                    break;
                }
                let frame = self.control.pop_front().unwrap();
                batch_bytes += frame_len;
                batch.push(frame.bytes);
            }
            return batch;
        }
        if !self.visible_order.is_empty() {
            Self::pop_drr_tier(
                &mut self.visible,
                &mut self.visible_order,
                &mut batch,
                &mut batch_bytes,
            );
            return batch;
        }
        if !self.low_order.is_empty() {
            Self::pop_drr_tier(
                &mut self.low,
                &mut self.low_order,
                &mut batch,
                &mut batch_bytes,
            );
        }
        batch
    }
}

#[derive(Default)]
struct WriterState {
    queue: WriterQueue,
    writing: bool,
    closed: bool,
}

/// The one app connection.
struct Conn {
    writer_state: Mutex<WriterState>,
    writer_wake: Condvar,
    /// Kept to shut the connection down from any thread, which ends its read
    /// loop as well.
    control: UnixStream,
    closed: AtomicBool,
}

impl Conn {
    fn new(stream: &UnixStream) -> std::io::Result<Arc<Self>> {
        let mut writer_stream = stream.try_clone()?;
        let conn = Arc::new(Self {
            writer_state: Mutex::default(),
            writer_wake: Condvar::new(),
            control: stream.try_clone()?,
            closed: AtomicBool::new(false),
        });
        let writer_conn = conn.clone();
        crate::supervisor::spawn_one_of_many(
            "terminal-host-writer",
            "terminal host writer",
            move || {
                let mut buf = Vec::with_capacity(WRITER_BATCH_BYTES);
                loop {
                    let batch = {
                        let mut state = writer_conn
                            .writer_state
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner);
                        loop {
                            if state.closed {
                                state.writing = false;
                                writer_conn.writer_wake.notify_all();
                                return;
                            }
                            if !state.queue.is_empty() {
                                state.writing = true;
                                break state.queue.pop_writer_batch();
                            }
                            state.writing = false;
                            writer_conn.writer_wake.notify_all();
                            state = writer_conn
                                .writer_wake
                                .wait(state)
                                .unwrap_or_else(PoisonError::into_inner);
                        }
                    };
                    if batch.is_empty() {
                        continue;
                    }
                    buf.clear();
                    for frame in &batch {
                        buf.extend_from_slice(frame);
                    }
                    if let Err(error) = writer_stream.write_all(&buf) {
                        log::debug!(
                            target: "terminal_host",
                            "the app's connection failed while writing: {error}"
                        );
                        writer_conn.close();
                        return;
                    }
                }
            },
        )
        .map_err(std::io::Error::other)?;
        Ok(conn)
    }

    fn send(&self, header: &HostFrame, payload: &[u8]) -> Result<(), String> {
        self.enqueue(header, payload, None)
    }

    fn enqueue(
        &self,
        header: &HostFrame,
        payload: &[u8],
        barrier_session: Option<String>,
    ) -> Result<(), String> {
        if self.closed.load(Ordering::Acquire) {
            return Err("the app's connection is closed".into());
        }
        let bytes = proto::encode_frame(header, payload)
            .map_err(|error| format!("the app's frame could not be encoded: {error}"))?;
        let mut state = self
            .writer_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if state.closed {
            return Err("the app's connection is closed".into());
        }
        state.queue.push_frame(header, bytes, barrier_session);
        self.writer_wake.notify_one();
        Ok(())
    }

    fn reply(&self, id: u64, result: Result<serde_json::Value, String>) {
        self.reply_after_session(id, result, None);
    }

    fn reply_after_session(
        &self,
        id: u64,
        result: Result<serde_json::Value, String>,
        barrier_session: Option<String>,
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
        if let Err(error) = self.enqueue(&frame, &[], barrier_session) {
            log::debug!(target: "terminal_host", "a reply was not delivered: {error}");
        }
    }

    fn set_background_sessions(&self, sessions: &[String]) {
        let mut state = self
            .writer_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        state.queue.set_background(sessions);
    }

    /// Waits (bounded by [`WRITE_DEADLINE`]) for queued frames to be written to
    /// the socket before an intentional shutdown (such as a rejected `Hello` or
    /// `Retire` reply).
    fn flush(&self) {
        let deadline = Instant::now() + WRITE_DEADLINE;
        let mut state = self
            .writer_state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        while !state.closed && (!state.queue.is_empty() || state.writing) {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            state = self
                .writer_wake
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            {
                let mut state = self
                    .writer_state
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                state.closed = true;
                self.writer_wake.notify_all();
            }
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

/// Every session's output goes to whichever app is connected. With none, the
/// engine has detached every session and holds instead of sending, and its
/// reader answers the program's queries. The app answers them otherwise: its
/// views, as they did before the host existed, or the app itself for a
/// request no view there was shown (`HostClient`'s `output`).
fn link_sink(link: Arc<Link>) -> OutputSink {
    OutputSink::from_fn(move |session, data| match data {
        Some(bytes) => link.send(
            &HostFrame::Output {
                session: session.to_owned(),
            },
            bytes,
        ),
        None => link.send(
            &HostFrame::End {
                session: session.to_owned(),
            },
            &[],
        ),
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
    run_id: Option<String>,
    /// Set by the signal hook before it stops the sessions.
    signalled: Arc<AtomicBool>,
}

impl SessionEvents for HostEvents {
    fn loss(&self, loss: TerminalLossPayload) {
        let _ = self.link.send(&HostFrame::Loss { loss }, &[]);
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

    fn sink(&self) -> OutputSink {
        link_sink(self.link.clone())
    }

    fn control(&self, request: Request) -> Result<serde_json::Value, String> {
        match request {
            Request::Spawn { request } => {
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
            Request::Detach { session } => json(engine::detach_session(&self.engine, &session)?),
            Request::DetachAll => json(engine::detach_all(&self.engine)),
            Request::Attach {
                session,
                rows,
                cols,
            } => json(engine::attach_session(
                &self.engine,
                &session,
                rows,
                cols,
                self.sink(),
            )?),
            Request::AttachTracked { run_id, rows, cols } => json(engine::attach_tracked_session(
                &self.engine,
                &run_id,
                rows,
                cols,
                self.sink(),
            )),
            Request::Kill { session } => json(engine::kill_session(&self.engine, &session)?),
            Request::StopAll => json(engine::shutdown_sessions(&self.engine)?),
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
            Request::Forget { session } => json(self.receipts.forget(&session)?),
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
                self.engine.record_agent_meta_local(&session, meta);
                json(())
            }
            Request::OrchestrationSnapshot => json(engine::hosted_session_snapshot(&self.engine)),
            Request::Wakeups { session } => json(engine::reader_wakeups(&self.engine, &session)),
            Request::Size { session } => json(engine::pty_size(&self.engine, &session)?),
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
                json(())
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
                json(())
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
                conn.set_background_sessions(&sessions);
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
                let attach_session = match &request {
                    Request::Attach { session, .. } => Some(session.clone()),
                    _ => None,
                };
                let is_attach_tracked = matches!(&request, Request::AttachTracked { .. });
                let (host, reply_to) = (self.clone(), conn.clone());
                let queued = self.engine.control.spawn(operation, move || {
                    let result = host.control(request);
                    let outcome = result.as_ref().map(|_| ()).map_err(Clone::clone);
                    let barrier = attach_session.or_else(|| {
                        if is_attach_tracked {
                            result
                                .as_ref()
                                .ok()
                                .and_then(|v| v.get("id"))
                                .and_then(|v| v.as_str())
                                .map(str::to_owned)
                        } else {
                            None
                        }
                    });
                    reply_to.reply_after_session(id, result, barrier);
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

/// Serves one connection until it ends.
fn serve_connection(host: Arc<Host>, stream: UnixStream, introducing: Introducing) {
    if let Err(error) = prepare(&stream) {
        log::warn!(target: "terminal_host", "a connection could not be set up: {error}");
        return;
    }
    let conn = match Conn::new(&stream) {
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
        conn.flush();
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

    fn decode_wire_frame(bytes: &[u8]) -> (super::HostFrame, Vec<u8>) {
        let mut cursor = std::io::Cursor::new(bytes);
        let (header, payload) = super::proto::read_frame(&mut cursor)
            .expect("read_frame")
            .expect("frame present");
        let frame = super::proto::decode::<super::HostFrame>(&header).expect("decode HostFrame");
        (frame, payload)
    }

    fn push_test_frame(
        queue: &mut super::WriterQueue,
        frame: &super::HostFrame,
        payload: &[u8],
        barrier: Option<&str>,
    ) {
        let bytes = super::proto::encode_frame(frame, payload).expect("encode_frame");
        queue.push_frame(frame, bytes, barrier.map(str::to_owned));
    }

    /// `HostFrame::Reply` enqueued behind 1 MiB of visible `HostFrame::Output`
    /// is popped first by `pop_writer_batch`, except when pinned behind an
    /// `Attach` barrier for the same session (which drains only that session's
    /// preceding frames, never unrelated sessions' output).
    #[test]
    fn writer_queue_pops_reply_ahead_of_visible_output_unless_pinned_by_session_barrier() {
        let mut queue = super::WriterQueue::default();
        let chunk_16k = vec![b'x'; 16 * 1024];
        for _ in 0..64 {
            push_test_frame(
                &mut queue,
                &super::HostFrame::Output {
                    session: "s-flood".into(),
                },
                &chunk_16k,
                None,
            );
        }
        // Enqueue a normal (barrier-free) Reply behind 1 MiB of visible output.
        push_test_frame(
            &mut queue,
            &super::HostFrame::Reply {
                id: 1,
                ok: Some(serde_json::json!(true)),
                error: None,
            },
            &[],
            None,
        );
        let first_batch = queue.pop_writer_batch();
        assert_eq!(first_batch.len(), 1);
        let (first_frame, _) = decode_wire_frame(&first_batch[0]);
        assert_eq!(
            first_frame,
            super::HostFrame::Reply {
                id: 1,
                ok: Some(serde_json::json!(true)),
                error: None,
            },
            "barrier-free Reply must preempt 1 MiB of visible Output"
        );

        // Now enqueue two replay chunks for `s-attach`, then an Attach-barrier
        // Reply for `s-attach`, then a live chunk for `s-attach` after the reply.
        push_test_frame(
            &mut queue,
            &super::HostFrame::Output {
                session: "s-attach".into(),
            },
            b"replay-1",
            None,
        );
        push_test_frame(
            &mut queue,
            &super::HostFrame::Output {
                session: "s-attach".into(),
            },
            b"replay-2",
            None,
        );
        push_test_frame(
            &mut queue,
            &super::HostFrame::Reply {
                id: 2,
                ok: Some(serde_json::json!(true)),
                error: None,
            },
            &[],
            Some("s-attach"),
        );
        push_test_frame(
            &mut queue,
            &super::HostFrame::Output {
                session: "s-attach".into(),
            },
            b"live-after-attach",
            None,
        );

        let barrier_batch = queue.pop_writer_batch();
        let decoded: Vec<(super::HostFrame, Vec<u8>)> = barrier_batch
            .iter()
            .map(|raw| decode_wire_frame(raw))
            .collect();
        assert_eq!(
            decoded,
            vec![
                (
                    super::HostFrame::Output {
                        session: "s-attach".into()
                    },
                    b"replay-1".to_vec()
                ),
                (
                    super::HostFrame::Output {
                        session: "s-attach".into()
                    },
                    b"replay-2".to_vec()
                ),
                (
                    super::HostFrame::Reply {
                        id: 2,
                        ok: Some(serde_json::json!(true)),
                        error: None,
                    },
                    Vec::new()
                ),
            ],
            "Attach barrier must drain only s-attach's preceding frames ahead of Reply, leaving s-flood and post-barrier output queued"
        );
    }

    /// Two visible sessions enqueueing unequal output volumes alternate fairly
    /// in `pop_writer_batch` via deficit round-robin.
    #[test]
    fn writer_queue_alternates_fairly_between_unequal_visible_sessions() {
        let mut queue = super::WriterQueue::default();
        let heavy_chunk = vec![b'H'; 16 * 1024];
        let small_chunk = vec![b'r'; 512];
        for _ in 0..32 {
            push_test_frame(
                &mut queue,
                &super::HostFrame::Output {
                    session: "s-heavy".into(),
                },
                &heavy_chunk,
                None,
            );
        }
        for _ in 0..64 {
            push_test_frame(
                &mut queue,
                &super::HostFrame::Output {
                    session: "s-repl".into(),
                },
                &small_chunk,
                None,
            );
        }

        let first_batch = queue.pop_writer_batch();
        let mut heavy_seen = 0usize;
        let mut repl_seen = 0usize;
        for raw in &first_batch {
            match decode_wire_frame(raw).0 {
                super::HostFrame::Output { session } if session == "s-heavy" => heavy_seen += 1,
                super::HostFrame::Output { session } if session == "s-repl" => repl_seen += 1,
                other => panic!("unexpected frame in visible batch: {other:?}"),
            }
        }
        assert!(
            heavy_seen > 0 && repl_seen > 0,
            "both sessions must share the first visible batch (heavy={heavy_seen}, repl={repl_seen})"
        );
        let total_bytes: usize = first_batch.iter().map(Vec::len).sum();
        assert!(
            total_bytes <= super::WRITER_BATCH_BYTES,
            "batch exceeded WRITER_BATCH_BYTES: {total_bytes}"
        );
    }

    /// Background (`low`) sessions drain only after `control` and `visible` are
    /// empty, and `Exit` drains its own session's preceding `Output` and `End`
    /// frames first.
    #[test]
    fn writer_queue_drains_low_tier_last_and_preserves_exit_ordering() {
        let mut queue = super::WriterQueue::default();
        queue.set_background(&["s-bg".into()]);
        push_test_frame(
            &mut queue,
            &super::HostFrame::Output {
                session: "s-bg".into(),
            },
            b"bg-1",
            None,
        );
        push_test_frame(
            &mut queue,
            &super::HostFrame::Output {
                session: "s-vis".into(),
            },
            b"vis-1",
            None,
        );
        let vis_batch = queue.pop_writer_batch();
        assert_eq!(
            decode_wire_frame(&vis_batch[0]),
            (
                super::HostFrame::Output {
                    session: "s-vis".into()
                },
                b"vis-1".to_vec()
            )
        );
        let bg_batch = queue.pop_writer_batch();
        assert_eq!(
            decode_wire_frame(&bg_batch[0]),
            (
                super::HostFrame::Output {
                    session: "s-bg".into()
                },
                b"bg-1".to_vec()
            )
        );

        // Per-session Output -> End -> Exit ordering even when Exit is in control.
        push_test_frame(
            &mut queue,
            &super::HostFrame::Output {
                session: "s-exit".into(),
            },
            b"bye",
            None,
        );
        push_test_frame(
            &mut queue,
            &super::HostFrame::End {
                session: "s-exit".into(),
            },
            &[],
            None,
        );
        push_test_frame(
            &mut queue,
            &super::HostFrame::Exit {
                ended: super::WireEnded {
                    payload: stopped_by_host_with_id("s-exit"),
                    ended_by_gitpulse: false,
                    program: "sh".into(),
                    cwd: "/".into(),
                    run_id: None,
                },
            },
            &[],
            None,
        );
        let exit_batch = queue.pop_writer_batch();
        let kinds: Vec<&str> = exit_batch
            .iter()
            .map(|raw| match decode_wire_frame(raw).0 {
                super::HostFrame::Output { .. } => "output",
                super::HostFrame::End { .. } => "end",
                super::HostFrame::Exit { .. } => "exit",
                other => panic!("unexpected frame: {other:?}"),
            })
            .collect();
        assert_eq!(kinds, vec!["output", "end", "exit"]);
    }

    fn stopped_by_host_with_id(id: &str) -> TerminalExitPayload {
        TerminalExitPayload {
            id: id.into(),
            ..stopped_by_host()
        }
    }
}
