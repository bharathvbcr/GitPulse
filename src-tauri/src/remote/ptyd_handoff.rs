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

use crate::remote::pty_gate::LossyPtyStreamBuffer;
#[cfg(unix)]
use crate::terminal::host::proto::{self, Envelope, Hello, HostFrame, Request, PROTOCOL};
#[cfg(unix)]
use crate::terminal::{TranscriptRead, MAX_TRANSCRIPT_TAIL_BYTES};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
#[cfg(unix)]
use std::io::BufReader;
#[cfg(unix)]
use std::net::Shutdown;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
#[cfg(unix)]
use std::time::Instant;
use waylode_protocol::wire::ControlPlaneEvent;

/// Mirrors `HANDOFF_GRACE` in `src-tauri/src/terminal/host/server.rs`.
pub const HANDOFF_GRACE: Duration = Duration::from_millis(250);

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

#[derive(Default)]
struct DaemonPtydState {
    desktop_active: bool,
    #[cfg(unix)]
    link: Option<UnixStream>,
    #[cfg(unix)]
    next_id: u64,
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

    /// Marks Desktop as disconnected so the daemon may attach to `ptyd` to keep
    /// sessions alive past `ptyd`'s 30s idle exit and stream read-only PTY data.
    pub fn on_desktop_disconnected(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.desktop_active = false;
    }

    /// Connects the daemon to `ptyd-v<P>.sock` and performs `Request::Hello`.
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
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.desktop_active {
            // Desktop arrived while we were handshaking — release immediately!
            let _ = stream.shutdown(Shutdown::Both);
            return Err("desktop took over waylode-ptyd while daemon was attaching".into());
        }
        guard.link = Some(stream);
        guard.next_id = 2;
        Ok(hello)
    }

    /// Handles `TakeoverPtyd` from Desktop:
    /// 1. Marks Desktop as active so daemon will not reconnect.
    /// 2. Best-effort sends `Request::DetachAll` on the daemon's `ptyd` socket.
    /// 3. Immediately calls `shutdown(Shutdown::Both)` and drops the socket so
    ///    `ptyd` observes FIN right away and begins its post-FIN drain.
    #[cfg(unix)]
    pub fn handle_takeover(&self, _req: TakeoverPtydRequest) -> TakeoverAck {
        let (prior, detach_id) = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.desktop_active = true;
            let id = guard.next_id.max(2);
            guard.next_id = id + 1;
            (guard.link.take(), id)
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

        TakeoverAck {
            released_prior_link,
            handoff_grace_ms: HANDOFF_GRACE.as_millis() as u64,
            detach_warning,
        }
    }

    /// Reads bounded scrollback for `session_key` from `waylode-ptyd` via `Request::Transcript`
    /// and returns a `ControlPlaneEvent::PtySnapshot` ready for the Noise tunnel.
    ///
    /// Fails closed when Desktop currently owns `waylode-ptyd` or the daemon is not attached,
    /// preserving single-client socket ownership.
    #[cfg(unix)]
    pub fn fetch_transcript_snapshot(
        &self,
        session_key: &str,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<ControlPlaneEvent, String> {
        self.fetch_transcript_snapshot_for_run(session_key, None, max_bytes, timeout)
    }

    /// Reads bounded scrollback for `session_key` bound to an optional `expected_run_id`
    /// so reused terminal IDs cannot serve stale transcript data from a prior run.
    #[cfg(unix)]
    pub fn fetch_transcript_snapshot_for_run(
        &self,
        session_key: &str,
        expected_run_id: Option<String>,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<ControlPlaneEvent, String> {
        let clamped_max = max_bytes.clamp(1, MAX_TRANSCRIPT_TAIL_BYTES);
        let val = self.send_ptyd_request(
            Request::Transcript {
                session: session_key.to_string(),
                max_bytes: clamped_max,
                redact: false,
                run_id: expected_run_id,
            },
            &[],
            timeout,
        )?;
        let read: TranscriptRead =
            serde_json::from_value(val).map_err(|e| format!("parse TranscriptRead: {e}"))?;
        match read {
            TranscriptRead::Found(tail) => Ok(ControlPlaneEvent::PtySnapshot {
                session_key: session_key.to_string(),
                data_b64: tail.data_b64,
                truncated: tail.truncated,
                cols: 0,
                rows: 0,
            }),
            TranscriptRead::Missing => Ok(ControlPlaneEvent::PtySnapshot {
                session_key: session_key.to_string(),
                data_b64: String::new(),
                truncated: false,
                cols: 0,
                rows: 0,
            }),
            TranscriptRead::Unreadable { reason }
            | TranscriptRead::Reused { reason }
            | TranscriptRead::Unavailable { reason } => Err(reason),
        }
    }

    /// Writes already-authorized PTY input bytes (validated by [`PtyInputGate`]) to
    /// `waylode-ptyd` via `Request::Write`. Refuses if Desktop currently owns `ptyd`.
    #[cfg(unix)]
    pub fn write_validated_pty_input(
        &self,
        session_key: &str,
        authorized_bytes: &[u8],
        timeout: Duration,
    ) -> Result<(), String> {
        if authorized_bytes.is_empty() {
            return Err("refusing empty PTY write".into());
        }
        let _ = self.send_ptyd_request(
            Request::Write {
                session: session_key.to_string(),
            },
            authorized_bytes,
            timeout,
        )?;
        Ok(())
    }

    /// Sends an authorized `Request::Resize` to `waylode-ptyd`. Refuses zero dimensions
    /// or when Desktop currently owns `ptyd`.
    #[cfg(unix)]
    pub fn resize_pty(
        &self,
        session_key: &str,
        cols: u16,
        rows: u16,
        timeout: Duration,
    ) -> Result<(), String> {
        if cols == 0 || rows == 0 {
            return Err("invalid zero PTY dimensions".into());
        }
        let _ = self.send_ptyd_request(
            Request::Resize {
                session: session_key.to_string(),
                rows,
                cols,
            },
            &[],
            timeout,
        )?;
        Ok(())
    }

    #[cfg(unix)]
    fn send_ptyd_request(
        &self,
        request: Request,
        payload: &[u8],
        timeout: Duration,
    ) -> Result<serde_json::Value, String> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.desktop_active {
            return Err("desktop currently owns waylode-ptyd; daemon bridge inactive".into());
        }
        let req_id = guard.next_id.max(2);
        guard.next_id = req_id + 1;
        let stream = guard
            .link
            .as_mut()
            .ok_or_else(|| "daemon is not attached to waylode-ptyd".to_string())?;
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));

        let envelope = Envelope {
            id: req_id,
            request,
        };
        proto::write_frame(stream, &envelope, payload)
            .map_err(|e| format!("write ptyd request: {e}"))?;

        let mut reader = BufReader::new(
            stream
                .try_clone()
                .map_err(|e| format!("clone ptyd stream: {e}"))?,
        );
        loop {
            let Some((header, _frame_payload)) =
                proto::read_frame(&mut reader).map_err(|e| format!("read ptyd reply: {e}"))?
            else {
                return Err("unexpected EOF while awaiting ptyd reply".into());
            };
            let frame: HostFrame =
                proto::decode(&header).map_err(|e| format!("decode ptyd reply: {e}"))?;
            match frame {
                HostFrame::Reply {
                    id,
                    ok,
                    error: None,
                } if id == req_id => {
                    return Ok(ok.unwrap_or(serde_json::Value::Null));
                }
                HostFrame::Reply {
                    id,
                    error: Some(reason),
                    ..
                } if id == req_id => {
                    return Err(reason);
                }
                // Skip interleaved asynchronous frames (Output/Notice/Exit) while awaiting our reply.
                _ => continue,
            }
        }
    }
}

/// Drains queued `<= 16 KiB` chunks from a [`LossyPtyStreamBuffer`] into outbound
/// `ControlPlaneEvent::PtyOutput` frames (`FrameClass::Pty`) without stalling `waylode-ptyd`.
pub fn drain_lossy_pty_output(
    session_key: &str,
    buffer: &mut LossyPtyStreamBuffer,
    next_chunk_seq: &mut u64,
) -> Vec<ControlPlaneEvent> {
    let mut events = Vec::with_capacity(buffer.len());
    while let Some(chunk) = buffer.pop() {
        let seq = *next_chunk_seq;
        *next_chunk_seq = next_chunk_seq.saturating_add(1);
        events.push(ControlPlaneEvent::PtyOutput {
            session_key: session_key.to_string(),
            chunk_seq: seq,
            data_b64: base64::engine::general_purpose::STANDARD.encode(&chunk),
        });
    }
    events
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
