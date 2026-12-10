//! Multi-client `waylode-ptyd` peer connection coordinator for `wayloded --relay`.
//!
//! `waylode-ptyd` supports **1 primary controller + N concurrent observers/controllers**
//! (`terminal/host/server.rs`), so the legacy single-client `TakeoverPtyd` RPC
//! and 250ms post-FIN drain retry loop are deleted.
//!
//! - `wayloded --relay` connects directly as a concurrent [`ClientRole::Observer`]
//!   peer, subscribing to coalesced `TranscriptAdvanced` push notifications and
//!   fetching host-redacted `TranscriptRange` chunks without competing with
//!   Desktop or altering PTY dimensions.
//! - Desktop connects directly as [`ClientRole::Controller`] at any time with
//!   zero takeover handoff or drain wait.

use crate::remote::pty_gate::LossyPtyStreamBuffer;
#[cfg(unix)]
use crate::terminal::host::proto::{
    self, ClientRole, Envelope, Hello, HostFrame, Request, TranscriptRangeRead,
    TranscriptSubscriptionAck, PROTOCOL,
};
#[cfg(unix)]
use crate::terminal::{TerminalListing, TranscriptRead, MAX_TRANSCRIPT_TAIL_BYTES};
use base64::Engine as _;
#[cfg(unix)]
use std::collections::{BTreeSet, HashMap};
#[cfg(unix)]
use std::io::BufReader;
#[cfg(unix)]
use std::net::Shutdown;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(unix)]
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
#[cfg(unix)]
use std::thread::JoinHandle;
#[cfg(unix)]
use std::time::{Duration, Instant};
use waylode_protocol::wire::ControlPlaneEvent;

/// Coordinates `wayloded --relay`'s concurrent [`ClientRole::Observer`] link to
/// `waylode-ptyd`. Desktop attaches directly as [`ClientRole::Controller`]
/// without ever asking the daemon to disconnect.
#[derive(Default)]
pub struct PtydPeerCoordinator {
    #[cfg_attr(not(unix), allow(dead_code))]
    state: Arc<Mutex<DaemonPeerState>>,
}

#[derive(Default)]
struct DaemonPeerState {
    #[cfg(unix)]
    link: Option<UnixStream>,
    #[cfg(unix)]
    role: ClientRole,
    #[cfg(unix)]
    socket_path: Option<PathBuf>,
    #[cfg(unix)]
    build_version: String,
}

impl PtydPeerCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(unix)]
    pub fn configure_socket(&self, socket_path: PathBuf, build_version: impl Into<String>) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.socket_path = Some(socket_path);
        guard.build_version = build_version.into();
    }

    #[cfg(unix)]
    pub fn socket_path(&self) -> Option<PathBuf> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .socket_path
            .clone()
    }

    #[cfg(unix)]
    pub fn holds_ptyd_link(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .link
            .is_some()
    }

    #[cfg(unix)]
    pub fn peer_role(&self) -> ClientRole {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .role
    }

    /// Attaches `wayloded --relay` directly to `waylode-ptyd` as a concurrent
    /// [`ClientRole::Observer`] peer (safe even while Desktop is connected as
    /// the primary controller).
    #[cfg(unix)]
    pub fn daemon_attach_observer(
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
            if guard.link.is_some() {
                return Err("daemon already holds a waylode-ptyd peer link".into());
            }
        }

        let (stream, hello) =
            connect_peer_once(socket_path, build_version, ClientRole::Observer, timeout)?;
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.link = Some(stream);
        guard.role = ClientRole::Observer;
        guard.socket_path = Some(socket_path.to_path_buf());
        guard.build_version = build_version.to_string();
        Ok(hello)
    }

    /// Closes the daemon's observer link when `wayloded --relay` shuts down.
    #[cfg(unix)]
    pub fn disconnect(&self) {
        let prior = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .link
            .take();
        if let Some(stream) = prior {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    #[cfg(unix)]
    fn endpoint_info(&self) -> Result<(PathBuf, String), String> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let socket = guard
            .socket_path
            .clone()
            .ok_or_else(|| "waylode-ptyd socket is not configured".to_string())?;
        let build = if guard.build_version.is_empty() {
            env!("CARGO_PKG_VERSION").to_string()
        } else {
            guard.build_version.clone()
        };
        Ok((socket, build))
    }

    /// Lists all live PTY sessions currently hosted by `waylode-ptyd` using a
    /// read-only [`ClientRole::Observer`] RPC.
    #[cfg(unix)]
    pub fn list_sessions(&self, timeout: Duration) -> Result<Vec<TerminalListing>, String> {
        let (socket, build) = self.endpoint_info()?;
        let val = send_one_rpc(
            &socket,
            &build,
            ClientRole::Observer,
            Request::List,
            &[],
            timeout,
        )?;
        serde_json::from_value(val).map_err(|e| format!("decode ptyd list reply: {e}"))
    }

    /// Reads the host-redacted transcript range strictly after `after_offset`
    /// (or the initial seed window when `after_offset` is `None`) via a
    /// read-only [`ClientRole::Observer`] RPC. Fails closed if the host does
    /// not mark the range redacted.
    #[cfg(unix)]
    pub fn redacted_transcript_range(
        &self,
        session_key: &str,
        after_offset: Option<u64>,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<super::pty_stream::PtyRangeChunk, String> {
        if session_key.trim().is_empty() {
            return Err("session_key must not be empty".into());
        }
        let (socket, build) = self.endpoint_info()?;
        let val = send_one_rpc(
            &socket,
            &build,
            ClientRole::Observer,
            Request::TranscriptRange {
                session: session_key.to_string(),
                from_offset: after_offset,
                max_bytes,
                redact: true,
                run_id: None,
            },
            &[],
            timeout,
        )?;
        let read: TranscriptRangeRead = serde_json::from_value(val)
            .map_err(|e| format!("decode ptyd transcript_range reply: {e}"))?;
        super::pty_stream::range_from_read(read)
    }

    /// Opens a persistent [`TranscriptPushObserver`] against the configured
    /// `waylode-ptyd` socket.
    #[cfg(unix)]
    pub fn open_transcript_observer(
        &self,
        timeout: Duration,
    ) -> Result<TranscriptPushObserver, String> {
        let (socket, build) = self.endpoint_info()?;
        TranscriptPushObserver::connect(&socket, &build, timeout)
    }
}

/// Push notification emitted by `waylode-ptyd` when a subscribed session's
/// transcript advances on disk.
#[cfg(unix)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptAdvanceEvent {
    pub session: String,
    pub offset: u64,
}

#[cfg(unix)]
type PendingRpcReplies = Arc<Mutex<HashMap<u64, mpsc::Sender<Result<serde_json::Value, String>>>>>;

/// Persistent [`ClientRole::Observer`] connection to `waylode-ptyd` that
/// manages `SubscribeTranscript` / `UnsubscribeTranscript` RPCs and surfaces
/// coalesced `HostFrame::TranscriptAdvanced` push notifications.
#[cfg(unix)]
pub struct TranscriptPushObserver {
    writer: Mutex<UnixStream>,
    next_id: AtomicU64,
    pending: PendingRpcReplies,
    subscribed: Mutex<BTreeSet<String>>,
    advances: mpsc::Receiver<TranscriptAdvanceEvent>,
    reader_thread: Option<JoinHandle<()>>,
}

#[cfg(unix)]
impl TranscriptPushObserver {
    pub fn connect(
        socket_path: &Path,
        build_version: &str,
        timeout: Duration,
    ) -> Result<Self, String> {
        let (stream, _hello) =
            connect_peer_once(socket_path, build_version, ClientRole::Observer, timeout)?;
        let reader_stream = stream
            .try_clone()
            .map_err(|e| format!("clone observer stream: {e}"))?;
        let pending: PendingRpcReplies = Arc::new(Mutex::new(HashMap::new()));
        let (adv_tx, adv_rx) = mpsc::channel();
        let pending_reader = Arc::clone(&pending);

        let reader_thread = std::thread::Builder::new()
            .name("waylode-ptyd-transcript-observer".into())
            .spawn(move || {
                let mut reader = BufReader::new(reader_stream);
                while let Ok(Some((header, _payload))) = proto::read_frame(&mut reader) {
                    let Ok(frame) = proto::decode::<HostFrame>(&header) else {
                        continue;
                    };
                    match frame {
                        HostFrame::TranscriptAdvanced { session, offset } => {
                            if adv_tx
                                .send(TranscriptAdvanceEvent { session, offset })
                                .is_err()
                            {
                                break;
                            }
                        }
                        HostFrame::Reply { id, ok, error } => {
                            let waiter = pending_reader
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .remove(&id);
                            if let Some(tx) = waiter {
                                let res = match error {
                                    Some(err) => Err(err),
                                    None => Ok(ok.unwrap_or(serde_json::Value::Null)),
                                };
                                let _ = tx.send(res);
                            }
                        }
                        _ => {}
                    }
                }
                // Wake any blocked callers on disconnect.
                let waiters: Vec<_> = pending_reader
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .drain()
                    .map(|(_, tx)| tx)
                    .collect();
                for tx in waiters {
                    let _ = tx.send(Err("transcript observer disconnected".into()));
                }
            })
            .map_err(|e| format!("spawn transcript observer thread: {e}"))?;

        Ok(Self {
            writer: Mutex::new(stream),
            next_id: AtomicU64::new(2),
            pending,
            subscribed: Mutex::new(BTreeSet::new()),
            advances: adv_rx,
            reader_thread: Some(reader_thread),
        })
    }

    fn rpc(&self, request: Request, timeout: Duration) -> Result<serde_json::Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, tx);

        let write_result = {
            let mut stream = self
                .writer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = stream.set_write_timeout(Some(timeout));
            proto::write_frame(&mut *stream, &Envelope { id, request }, &[])
        };
        if let Err(err) = write_result {
            self.pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&id);
            return Err(format!("write observer rpc frame: {err}"));
        }

        match rx.recv_timeout(timeout) {
            Ok(res) => res,
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&id);
                Err("timed out waiting for ptyd observer reply".into())
            }
        }
    }

    pub fn subscribe(
        &self,
        session: &str,
        timeout: Duration,
    ) -> Result<TranscriptSubscriptionAck, String> {
        let val = self.rpc(
            Request::SubscribeTranscript {
                session: session.to_string(),
            },
            timeout,
        )?;
        let ack: TranscriptSubscriptionAck = serde_json::from_value(val)
            .map_err(|e| format!("decode subscribe_transcript reply: {e}"))?;
        self.subscribed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(session.to_string());
        Ok(ack)
    }

    pub fn unsubscribe(&self, session: &str, timeout: Duration) -> Result<(), String> {
        let res = self.rpc(
            Request::UnsubscribeTranscript {
                session: session.to_string(),
            },
            timeout,
        );
        // Always clear local subscription state, even on ambiguous RPC failures
        // such as a timeout, so a later `sync_subscriptions` that desires this
        // session will re-subscribe instead of assuming pushes remain active.
        self.subscribed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session);
        res.map(|_| ())
    }

    /// Synchronizes active subscriptions with `desired`.
    pub fn sync_subscriptions(
        &self,
        desired: &BTreeSet<String>,
        timeout: Duration,
    ) -> Result<(), String> {
        let current = self
            .subscribed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for session in current.difference(desired) {
            self.unsubscribe(session, timeout)?;
        }
        for session in desired.difference(&current) {
            self.subscribe(session, timeout)?;
        }
        Ok(())
    }

    pub fn try_recv(&self) -> Result<TranscriptAdvanceEvent, mpsc::TryRecvError> {
        self.advances.try_recv()
    }

    pub fn recv_timeout(
        &self,
        timeout: Duration,
    ) -> Result<TranscriptAdvanceEvent, mpsc::RecvTimeoutError> {
        self.advances.recv_timeout(timeout)
    }
}

#[cfg(unix)]
impl Drop for TranscriptPushObserver {
    fn drop(&mut self) {
        if let Ok(stream) = self.writer.lock() {
            let _ = stream.shutdown(Shutdown::Both);
        }
        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
    }
}

/// Remote PTY bridge for `wayloded --relay` (session-scoped PTY unlock): bounded
/// snapshots, gate-authorized input and resize, each sent over a short-lived
/// peer connection so the daemon never competes with Desktop for `waylode-ptyd`.
impl PtydPeerCoordinator {
    /// Reads bounded scrollback for `session_key` from `waylode-ptyd` via `Request::Transcript`
    /// and returns a `ControlPlaneEvent::PtySnapshot` ready for the Noise tunnel.
    ///
    /// Reads as a [`ClientRole::Observer`] peer, so `waylode-ptyd` always redacts
    /// the tail; fails closed when the `waylode-ptyd` socket is not configured.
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
            ClientRole::Observer,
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
    /// `waylode-ptyd` via `Request::Write` as a [`ClientRole::Controller`] peer.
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
            ClientRole::Controller,
            Request::Write {
                session: session_key.to_string(),
            },
            authorized_bytes,
            timeout,
        )?;
        Ok(())
    }

    /// Sends an authorized `Request::Resize` to `waylode-ptyd` as a
    /// [`ClientRole::Controller`] peer. Refuses zero dimensions.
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
            ClientRole::Controller,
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

    /// Sends one request to `waylode-ptyd` as a short-lived peer with `role`.
    /// Observer reads are always host-redacted; writes and resizes need a
    /// [`ClientRole::Controller`] peer because `ptyd` refuses them from
    /// observers.
    #[cfg(unix)]
    fn send_ptyd_request(
        &self,
        role: ClientRole,
        request: Request,
        payload: &[u8],
        timeout: Duration,
    ) -> Result<serde_json::Value, String> {
        let (socket, build) = self.endpoint_info()?;
        send_one_rpc(&socket, &build, role, request, payload, timeout)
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

/// Opens a short-lived peer connection with `role`, sends one RPC request, and
/// returns its decoded JSON `ok` payload.
#[cfg(unix)]
fn send_one_rpc(
    socket_path: &Path,
    build_version: &str,
    role: ClientRole,
    request: Request,
    payload: &[u8],
    timeout: Duration,
) -> Result<serde_json::Value, String> {
    let (mut stream, _hello) = connect_peer_once(socket_path, build_version, role, timeout)?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| format!("set read timeout: {e}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| format!("set write timeout: {e}"))?;

    let envelope = Envelope { id: 2, request };
    proto::write_frame(&mut stream, &envelope, payload)
        .map_err(|e| format!("write ptyd rpc frame: {e}"))?;

    let mut reader = BufReader::new(
        stream
            .try_clone()
            .map_err(|e| format!("clone ptyd stream: {e}"))?,
    );
    loop {
        let Some((header, _payload)) =
            proto::read_frame(&mut reader).map_err(|e| format!("read ptyd rpc reply: {e}"))?
        else {
            return Err("unexpected EOF while awaiting ptyd rpc reply".into());
        };
        let frame: HostFrame =
            proto::decode(&header).map_err(|e| format!("decode ptyd rpc reply: {e}"))?;
        match frame {
            HostFrame::Reply {
                id: 2,
                ok,
                error: None,
            } => {
                let _ = stream.shutdown(Shutdown::Both);
                return Ok(ok.unwrap_or(serde_json::Value::Null));
            }
            HostFrame::Reply {
                id: 2,
                error: Some(reason),
                ..
            } => {
                let _ = stream.shutdown(Shutdown::Both);
                return Err(reason);
            }
            _ => continue,
        }
    }
}

/// Successful result of a direct multi-client peer connection to `waylode-ptyd`.
#[cfg(unix)]
#[derive(Debug)]
pub struct PeerConnectResult {
    pub stream: UnixStream,
    pub hello: Hello,
    pub role: ClientRole,
    pub elapsed: Duration,
}

/// Connects Desktop directly to `waylode-ptyd` as [`ClientRole::Controller`]
/// without any takeover RPC or post-FIN drain wait.
#[cfg(unix)]
pub fn connect_desktop_controller(
    socket_path: &Path,
    build_version: &str,
    timeout: Duration,
) -> Result<PeerConnectResult, String> {
    let started = Instant::now();
    let (stream, hello) =
        connect_peer_once(socket_path, build_version, ClientRole::Controller, timeout)?;
    Ok(PeerConnectResult {
        stream,
        hello,
        role: ClientRole::Controller,
        elapsed: started.elapsed(),
    })
}

/// Connects to `socket_path` as a concurrent [`ClientRole::Observer`] peer.
/// Preserved as the helper used by `wayloded` session listing.
#[cfg(unix)]
pub fn connect_and_hello_once(
    socket_path: &Path,
    build_version: &str,
    timeout: Duration,
) -> Result<(UnixStream, Hello), String> {
    connect_peer_once(socket_path, build_version, ClientRole::Observer, timeout)
}

/// Connects to `socket_path`, sends `Request::HelloPeer` with the requested
/// [`ClientRole`], and validates the [`Hello`] reply.
#[cfg(unix)]
pub fn connect_peer_once(
    socket_path: &Path,
    build_version: &str,
    role: ClientRole,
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
        request: Request::HelloPeer {
            protocol: PROTOCOL,
            build: build_version.to_string(),
            role,
        },
    };
    proto::write_frame(&mut stream, &envelope, &[])
        .map_err(|e| format!("write hello_peer frame: {e}"))?;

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
