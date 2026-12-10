//! `waylode-ptyd` single-client takeover handoff (Opus R5).
//!
//! `waylode-ptyd` enforces strictly **one** connected app at a time
//! (`LinkState::current` in `terminal/host/server.rs`). Its `HANDOFF_GRACE`
//! (`250ms`) is a *post-FIN drain*, not a dual-client takeover window: if
//! Desktop sends `Request::Hello` before the daemon's connection has closed and
//! drained, `ptyd` refuses with `"Another Waylode window is connected to this
//! terminal host."`.
//!
//! Therefore the takeover sequence is:
//! 1. Desktop sends `TakeoverPtyd` to `wayloded --relay`.
//! 2. Daemon detaches (`DetachAll`, best-effort) and immediately shuts down &
//!    closes its `ptyd` Unix socket, returning [`TakeoverAck`].
//! 3. Desktop waits out the post-FIN drain (`HANDOFF_GRACE = 250ms` default)
//!    and runs bounded retry `Request::Hello` until `ptyd` accepts the new link.

#[cfg(unix)]
use crate::remote::pty_gate::LossyPtyStreamBuffer;
#[cfg(unix)]
use crate::terminal::host::proto::{self, Envelope, Hello, HostFrame, Request, PROTOCOL};
#[cfg(unix)]
use crate::terminal::{TerminalSpawned, TranscriptRead, MAX_TRANSCRIPT_TAIL_BYTES};
#[cfg(unix)]
use base64::Engine as _;
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::collections::HashMap;
#[cfg(unix)]
use std::io::BufReader;
#[cfg(unix)]
use std::net::Shutdown;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::path::Path;
#[cfg(unix)]
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
#[cfg(unix)]
use std::thread::JoinHandle;
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;
#[cfg(unix)]
use waylode_protocol::wire::ControlPlaneEvent;

/// Mirrors `HANDOFF_GRACE` in `src-tauri/src/terminal/host/server.rs`.
pub const HANDOFF_GRACE: Duration = Duration::from_millis(250);

/// Default per-session ring capacity (in `<= 16 KiB` chunks) for [`LossyPtyStreamBuffer`].
#[cfg(unix)]
pub const DEFAULT_PTY_STREAM_BUFFER_CHUNKS: usize = 64;

/// Default maximum transcript history bytes replayed when attaching a mobile drawer.
#[cfg(unix)]
pub const DEFAULT_MOBILE_HISTORY_BYTES: usize = 64 * 1024;

/// Callback invoked whenever a `<= 16 KiB` PTY output chunk is drained for the Noise `IK` tunnel.
#[cfg(unix)]
pub type PtyOutputEmitter = Arc<dyn Fn(ControlPlaneEvent) + Send + Sync>;

/// Result of attaching a mobile viewer to a live `waylode-ptyd` session.
#[cfg(unix)]
#[derive(Debug, Clone)]
pub struct PtyAttachResult {
    pub spawned: TerminalSpawned,
    pub transcript: Option<TranscriptRead>,
    /// Bounded `<= 16 KiB` history chunks replayed from `Request::Transcript` via `LossyPtyStreamBuffer`.
    pub history_events: Vec<ControlPlaneEvent>,
}

/// Default bounded retry policy for Desktop `Request::Hello` after `TakeoverPtyd`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HandoffRetryPolicy {
    /// Delay after daemon closes its socket to let `ptyd` drain FIN before
    /// the first `Hello` attempt. Default is [`HANDOFF_GRACE`] (`250ms`).
    pub post_fin_drain: Duration,
    /// Pause between retries when `ptyd` replies that the prior link is still
    /// draining.
    pub retry_interval: Duration,
    /// Maximum number of `Hello` attempts.
    pub max_attempts: usize,
    /// Hard wall-clock ceiling for the entire takeover + `Hello` sequence.
    pub total_deadline: Duration,
    /// Per-attempt socket read/write timeout.
    pub io_timeout: Duration,
}

impl Default for HandoffRetryPolicy {
    fn default() -> Self {
        Self {
            post_fin_drain: HANDOFF_GRACE,
            retry_interval: Duration::from_millis(50),
            max_attempts: 20,
            total_deadline: Duration::from_secs(3),
            io_timeout: Duration::from_secs(2),
        }
    }
}

/// Control-plane message sent by Desktop to ask `wayloded --relay` to release
/// its `waylode-ptyd` socket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakeoverPtydRequest {
    pub desktop_pid: u32,
}

/// Daemon's acknowledgement that it has detached and closed its `ptyd` socket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakeoverAck {
    pub released_prior_link: bool,
    pub handoff_grace_ms: u64,
    pub detach_warning: Option<String>,
}

/// Daemon-side holder of the single `waylode-ptyd` link when Desktop is closed.
#[derive(Default)]
pub struct PtydHandoffCoordinator {
    state: Arc<Mutex<DaemonPtydState>>,
}

#[cfg(unix)]
struct SessionStreamState {
    buffer: LossyPtyStreamBuffer,
    next_chunk_seq: u64,
}

#[cfg(unix)]
impl SessionStreamState {
    fn new(max_chunks: usize) -> Self {
        Self {
            buffer: LossyPtyStreamBuffer::new(max_chunks),
            next_chunk_seq: 1,
        }
    }

    fn drain_events(&mut self, session_key: &str) -> Vec<ControlPlaneEvent> {
        let mut events = Vec::new();
        while let Some(chunk) = self.buffer.pop() {
            let chunk_seq = self.next_chunk_seq;
            self.next_chunk_seq = self.next_chunk_seq.saturating_add(1);
            events.push(ControlPlaneEvent::PtyOutput {
                session_key: session_key.to_string(),
                chunk_seq,
                data_b64: base64::engine::general_purpose::STANDARD.encode(chunk),
            });
        }
        events
    }
}

#[cfg(unix)]
type PendingReplyMap = HashMap<u64, mpsc::Sender<Result<serde_json::Value, String>>>;

#[derive(Default)]
struct DaemonPtydState {
    desktop_active: bool,
    #[cfg(unix)]
    link: Option<UnixStream>,
    #[cfg(unix)]
    next_id: u64,
    #[cfg(unix)]
    pending_replies: PendingReplyMap,
    #[cfg(unix)]
    streams: HashMap<String, SessionStreamState>,
    #[cfg(unix)]
    output_emitter: Option<PtyOutputEmitter>,
    #[cfg(unix)]
    reader_handle: Option<JoinHandle<()>>,
}

impl PtydHandoffCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_desktop_active(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .desktop_active
    }

    #[cfg(unix)]
    pub fn holds_ptyd_link(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .link
            .is_some()
    }

    /// Registers a sink callback that receives `ControlPlaneEvent::PtyOutput` chunks
    /// drained from each session's [`LossyPtyStreamBuffer`] for transmission over the
    /// Noise `IK` tunnel.
    #[cfg(unix)]
    pub fn set_pty_output_emitter(&self, emitter: Option<PtyOutputEmitter>) {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .output_emitter = emitter;
    }

    /// Drains any buffered `<= 16 KiB` chunks for `session` from its [`LossyPtyStreamBuffer`]
    /// into wire [`ControlPlaneEvent::PtyOutput`] frames.
    #[cfg(unix)]
    pub fn drain_pty_output_events(&self, session: &str) -> Vec<ControlPlaneEvent> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .streams
            .get_mut(session)
            .map(|s| s.drain_events(session))
            .unwrap_or_default()
    }

    /// Marks Desktop as disconnected so the daemon may attach to `ptyd` to keep
    /// sessions alive past `ptyd`'s 30s idle exit and stream read-only PTY data.
    pub fn on_desktop_disconnected(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.desktop_active = false;
    }

    /// Connects the daemon to `ptyd-v<P>.sock` and performs `Request::Hello`,
    /// then spawns a background reader thread to multiplex `HostFrame::Reply` and
    /// `HostFrame::Output` through [`LossyPtyStreamBuffer`].
    /// Refuses if Desktop currently owns `ptyd`.
    #[cfg(unix)]
    pub fn daemon_attach_ptyd(
        &self,
        socket_path: &Path,
        build_version: &str,
        timeout: Duration,
    ) -> Result<Hello, String> {
        {
            let guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.desktop_active {
                return Err("desktop currently owns waylode-ptyd; daemon will not compete".into());
            }
            if guard.link.is_some() {
                return Err("daemon already holds a waylode-ptyd link".into());
            }
        }

        let (stream, hello) = connect_and_hello_once(socket_path, build_version, timeout)?;
        let reader_stream = stream
            .try_clone()
            .map_err(|e| format!("clone ptyd stream for reader: {e}"))?;

        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.desktop_active {
            // Desktop arrived while we were handshaking — release immediately!
            let _ = stream.shutdown(Shutdown::Both);
            drop(reader_stream);
            return Err("desktop took over waylode-ptyd while daemon was attaching".into());
        }
        guard.link = Some(stream);
        guard.next_id = 2;
        guard.pending_replies.clear();

        let shared_state = Arc::clone(&self.state);
        let handle = std::thread::Builder::new()
            .name("wayloded-ptyd-reader".into())
            .spawn(move || run_ptyd_reader_loop(reader_stream, shared_state))
            .map_err(|e| format!("spawn ptyd reader thread: {e}"))?;
        guard.reader_handle = Some(handle);
        Ok(hello)
    }

    /// Sends a request over the daemon's active `waylode-ptyd` socket and waits
    /// up to `timeout` for its correlated [`HostFrame::Reply`].
    #[cfg(unix)]
    fn send_ptyd_request(
        &self,
        request: Request,
        payload: &[u8],
        timeout: Duration,
    ) -> Result<serde_json::Value, String> {
        let (tx, rx) = mpsc::channel();
        let req_id = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.desktop_active {
                return Err("desktop currently owns waylode-ptyd".into());
            }
            let id = guard.next_id.max(2);
            guard.next_id = id + 1;
            let Some(stream) = guard.link.as_mut() else {
                return Err("daemon is not connected to waylode-ptyd".into());
            };
            let _ = stream.set_write_timeout(Some(timeout));
            let envelope = Envelope { id, request };
            if let Err(err) = proto::write_frame(stream, &envelope, payload) {
                return Err(format!("write ptyd request {id}: {err}"));
            }
            guard.pending_replies.insert(id, tx);
            id
        };

        match rx.recv_timeout(timeout) {
            Ok(reply) => reply,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                self.state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .pending_replies
                    .remove(&req_id);
                Err(format!(
                    "timed out waiting for ptyd reply to request {req_id}"
                ))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                Err("waylode-ptyd link closed before reply arrived".into())
            }
        }
    }

    /// Fetches recent saved scrollback history from `waylode-ptyd` via `Request::Transcript`.
    #[cfg(unix)]
    pub fn fetch_transcript(
        &self,
        session: &str,
        max_bytes: usize,
        redact: bool,
        timeout: Duration,
    ) -> Result<TranscriptRead, String> {
        let bounded = max_bytes.clamp(1, MAX_TRANSCRIPT_TAIL_BYTES);
        let value = self.send_ptyd_request(
            Request::Transcript {
                session: session.to_string(),
                max_bytes: bounded,
                redact,
                run_id: None,
            },
            &[],
            timeout,
        )?;
        serde_json::from_value(value).map_err(|e| format!("parse TranscriptRead reply: {e}"))
    }

    /// Attaches a mobile viewer to `session` on `waylode-ptyd`:
    /// 1. Fetches recent transcript history via `Request::Transcript` and chunks it
    ///    through [`LossyPtyStreamBuffer`] (`<= 16 KiB` cap).
    /// 2. Sends `Request::Attach { session, rows, cols }` so `waylode-ptyd` resizes
    ///    and begins streaming live `HostFrame::Output` chunks.
    #[cfg(unix)]
    pub fn attach_session(
        &self,
        session: &str,
        rows: u16,
        cols: u16,
        max_history_bytes: Option<usize>,
        timeout: Duration,
    ) -> Result<PtyAttachResult, String> {
        let history_limit = max_history_bytes
            .unwrap_or(DEFAULT_MOBILE_HISTORY_BYTES)
            .clamp(1, MAX_TRANSCRIPT_TAIL_BYTES);
        let transcript = self
            .fetch_transcript(session, history_limit, false, timeout)
            .ok();

        let (history_events, emitter) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let stream_state = guard
                .streams
                .entry(session.to_string())
                .or_insert_with(|| SessionStreamState::new(DEFAULT_PTY_STREAM_BUFFER_CHUNKS));
            if let Some(TranscriptRead::Found(tail)) = &transcript {
                if let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(&tail.data_b64) {
                    stream_state.buffer.push(&raw);
                }
            }
            let events = stream_state.drain_events(session);
            (events, guard.output_emitter.clone())
        };

        if let Some(emit) = emitter {
            for ev in &history_events {
                emit(ev.clone());
            }
        }

        let attach_val = self.send_ptyd_request(
            Request::Attach {
                session: session.to_string(),
                rows,
                cols,
            },
            &[],
            timeout,
        )?;
        let spawned: TerminalSpawned =
            serde_json::from_value(attach_val).map_err(|e| format!("parse Attach reply: {e}"))?;

        Ok(PtyAttachResult {
            spawned,
            transcript,
            history_events,
        })
    }

    /// Detaches a mobile viewer from `session` on `waylode-ptyd` and clears its stream buffer.
    #[cfg(unix)]
    pub fn detach_session(&self, session: &str, timeout: Duration) -> Result<(), String> {
        let _ = self.send_ptyd_request(
            Request::Detach {
                session: session.to_string(),
            },
            &[],
            timeout,
        )?;
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .streams
            .remove(session);
        Ok(())
    }

    /// Resizes an attached PTY session via `Request::Resize`.
    #[cfg(unix)]
    pub fn resize_session(
        &self,
        session: &str,
        rows: u16,
        cols: u16,
        timeout: Duration,
    ) -> Result<(), String> {
        self.send_ptyd_request(
            Request::Resize {
                session: session.to_string(),
                rows,
                cols,
            },
            &[],
            timeout,
        )
        .map(|_| ())
    }

    /// Writes gate-verified input bytes to a live PTY session via `Request::Write`.
    #[cfg(unix)]
    pub fn write_session(
        &self,
        session: &str,
        bytes: &[u8],
        timeout: Duration,
    ) -> Result<(), String> {
        if bytes.is_empty() {
            return Ok(());
        }
        self.send_ptyd_request(
            Request::Write {
                session: session.to_string(),
            },
            bytes,
            timeout,
        )
        .map(|_| ())
    }

    /// Handles `TakeoverPtyd` from Desktop:
    /// 1. Marks Desktop as active so daemon will not reconnect.
    /// 2. Best-effort sends `Request::DetachAll` on the daemon's `ptyd` socket.
    /// 3. Immediately calls `shutdown(Shutdown::Both)` and drops the socket so
    ///    `ptyd` observes FIN right away and begins its post-FIN drain.
    #[cfg(unix)]
    pub fn handle_takeover(&self, _req: TakeoverPtydRequest) -> TakeoverAck {
        let (prior, detach_id, reader_handle) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.desktop_active = true;
            let id = guard.next_id.max(2);
            guard.next_id = id + 1;
            guard.pending_replies.clear();
            guard.streams.clear();
            (guard.link.take(), id, guard.reader_handle.take())
        };

        let mut detach_warning = None;
        let released_prior_link = if let Some(mut stream) = prior {
            let _ = stream.set_write_timeout(Some(Duration::from_millis(50)));
            let envelope = Envelope {
                id: detach_id,
                request: Request::DetachAll,
            };
            if let Err(err) = proto::write_frame(&mut stream, &envelope, &[]) {
                detach_warning = Some(format!("best-effort DetachAll write failed: {err}"));
            }
            let _ = stream.shutdown(Shutdown::Both);
            drop(stream);
            true
        } else {
            false
        };

        if let Some(handle) = reader_handle {
            let _ = handle.join();
        }

        TakeoverAck {
            released_prior_link,
            handoff_grace_ms: HANDOFF_GRACE.as_millis() as u64,
            detach_warning,
        }
    }
}

#[cfg(unix)]
fn run_ptyd_reader_loop(reader_stream: UnixStream, state: Arc<Mutex<DaemonPtydState>>) {
    let mut reader = BufReader::new(reader_stream);
    loop {
        let frame_res = proto::read_frame(&mut reader);
        let Ok(Some((header, payload))) = frame_res else {
            break;
        };
        let Ok(frame) = proto::decode::<HostFrame>(&header) else {
            continue;
        };
        match frame {
            HostFrame::Reply { id, ok, error } => {
                let waiter = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .pending_replies
                    .remove(&id);
                if let Some(tx) = waiter {
                    let reply = match (ok, error) {
                        (Some(val), None) => Ok(val),
                        (None, None) => Ok(serde_json::Value::Null),
                        (_, Some(err)) => Err(err),
                    };
                    let _ = tx.send(reply);
                }
            }
            HostFrame::Output { session } => {
                let ack_bytes = payload.len();
                let (events_to_emit, emitter) = {
                    let mut guard = state
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    {
                        let stream_state =
                            guard.streams.entry(session.clone()).or_insert_with(|| {
                                SessionStreamState::new(DEFAULT_PTY_STREAM_BUFFER_CHUNKS)
                            });
                        stream_state.buffer.push(&payload);
                    }

                    // Best-effort flow-control ack so waylode-ptyd never stalls on our window.
                    if ack_bytes > 0 {
                        let ack_id = guard.next_id.max(2);
                        guard.next_id = ack_id + 1;
                        if let Some(link) = guard.link.as_mut() {
                            let _ = link.set_write_timeout(Some(Duration::from_millis(50)));
                            let ack = Envelope {
                                id: ack_id,
                                request: Request::Ack {
                                    session: session.clone(),
                                    bytes: ack_bytes,
                                },
                            };
                            let _ = proto::write_frame(link, &ack, &[]);
                        }
                    }

                    let emitter = guard.output_emitter.clone();
                    if let Some(emitter) = emitter {
                        let events = guard
                            .streams
                            .get_mut(&session)
                            .map(|s| s.drain_events(&session))
                            .unwrap_or_default();
                        (events, Some(emitter))
                    } else {
                        (Vec::new(), None)
                    }
                };
                if let Some(emit) = emitter {
                    for event in events_to_emit {
                        emit(event);
                    }
                }
            }
            HostFrame::End { .. }
            | HostFrame::Loss { .. }
            | HostFrame::Notice { .. }
            | HostFrame::ScanDrops { .. }
            | HostFrame::Exit { .. } => {}
        }
    }

    // Wake any remaining waiters if the socket closed unexpectedly.
    state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .pending_replies
        .clear();
}

/// Successful result of Desktop taking over `waylode-ptyd` from the daemon.
#[cfg(unix)]
#[derive(Debug)]
pub struct TakeoverConnectResult {
    pub stream: UnixStream,
    pub hello: Hello,
    /// Number of `Hello` attempts needed (1 = first try succeeded; >1 = retried
    /// through a post-FIN drain race).
    pub attempts: usize,
    pub elapsed: Duration,
}

/// Executes the full Opus R5 Desktop takeover sequence:
/// 1. Invokes `request_takeover` (`TakeoverPtyd` over `control-plane.sock` or
///    in-process coordinator) so the daemon detaches and closes its `ptyd` link.
/// 2. Waits `policy.post_fin_drain` (default `HANDOFF_GRACE = 250ms`) for
///    `ptyd` to finish its post-FIN drain.
/// 3. Runs bounded retry `Request::Hello` against `socket_path`, retrying any
///    `"Another Waylode window is connected"` (older hosts: `GitPulse`) / drain-window refusal until
///    accepted or limits expire.
#[cfg(unix)]
pub fn desktop_takeover_and_connect(
    socket_path: &Path,
    build_version: &str,
    policy: HandoffRetryPolicy,
    request_takeover: impl FnOnce() -> Result<TakeoverAck, String>,
) -> Result<TakeoverConnectResult, String> {
    let started = Instant::now();
    let ack = request_takeover()?;

    if ack.released_prior_link && !policy.post_fin_drain.is_zero() {
        std::thread::sleep(policy.post_fin_drain);
    }

    let deadline = started + policy.total_deadline;
    let max_attempts = policy.max_attempts.max(1);
    let mut last_error = String::new();

    for attempt in 1..=max_attempts {
        match connect_and_hello_once(socket_path, build_version, policy.io_timeout) {
            Ok((stream, hello)) => {
                return Ok(TakeoverConnectResult {
                    stream,
                    hello,
                    attempts: attempt,
                    elapsed: started.elapsed(),
                });
            }
            Err(err) => {
                let retryable = is_drain_race_error(&err);
                last_error = err;
                if !retryable || attempt == max_attempts || Instant::now() >= deadline {
                    break;
                }
                let remaining = deadline.saturating_duration_since(Instant::now());
                std::thread::sleep(policy.retry_interval.min(remaining));
            }
        }
    }

    Err(format!(
        "desktop ptyd takeover failed after bounded retries ({last_error})"
    ))
}

/// Returns true when a `Hello` failure reflects the `ptyd` post-FIN drain race
/// rather than a permanent protocol mismatch or missing socket.
pub fn is_drain_race_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    lower.contains("another waylode window is connected")
        || lower.contains("another gitpulse window is connected")
        || lower.contains("already connected")
        || lower.contains("unexpected eof")
        || lower.contains("connection reset")
        || lower.contains("broken pipe")
}

/// Connects to `socket_path`, sends `Request::Hello`, and validates the reply.
#[cfg(unix)]
pub fn connect_and_hello_once(
    socket_path: &Path,
    build_version: &str,
    timeout: Duration,
) -> Result<(UnixStream, Hello), String> {
    let mut stream = UnixStream::connect(socket_path)
        .map_err(|e| format!("connect {}: {e}", socket_path.display()))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| format!("set read timeout: {e}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| format!("set write timeout: {e}"))?;

    let envelope = Envelope {
        id: 1,
        request: Request::Hello {
            protocol: PROTOCOL,
            build: build_version.to_string(),
        },
    };
    proto::write_frame(&mut stream, &envelope, &[])
        .map_err(|e| format!("write hello frame: {e}"))?;

    let mut reader = BufReader::new(
        stream
            .try_clone()
            .map_err(|e| format!("clone ptyd stream: {e}"))?,
    );
    let Some((header, _payload)) =
        proto::read_frame(&mut reader).map_err(|e| format!("read hello reply: {e}"))?
    else {
        return Err("unexpected EOF while awaiting ptyd hello reply".into());
    };
    let frame: HostFrame =
        proto::decode(&header).map_err(|e| format!("decode hello reply: {e}"))?;
    match frame {
        HostFrame::Reply {
            id: 1,
            ok: Some(val),
            error: None,
        } => {
            let hello: Hello =
                serde_json::from_value(val).map_err(|e| format!("parse Hello payload: {e}"))?;
            if hello.protocol != PROTOCOL {
                return Err(format!(
                    "ptyd protocol mismatch: expected {PROTOCOL}, got {}",
                    hello.protocol
                ));
            }
            let _ = stream.set_read_timeout(None);
            Ok((stream, hello))
        }
        HostFrame::Reply {
            error: Some(reason),
            ..
        } => Err(reason),
        other => Err(format!("unexpected ptyd frame during hello: {other:?}")),
    }
}
