//! Direct Rust client for the `waylode-ptyd` Unix-socket binary frame protocol.
//!
//! Frame layout matches `src-tauri/src/terminal/host/proto.rs` (`PROTOCOL = 6`):
//! `[4-byte BE header_len][JSON header][4-byte BE payload_len][raw payload bytes]`.
//! Output and keystrokes travel as raw binary payloads with no JSON IPC or
//! base64 encoding.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(unix)]
use std::os::unix::net::UnixStream;

/// Protocol version spoken by `waylode-ptyd` (`src-tauri/src/terminal/host/proto.rs:28`).
pub const PROTOCOL: u32 = 6;
/// Maximum JSON header size (`proto.rs:33`).
pub const MAX_HEADER_BYTES: usize = 512 * 1024;
/// Maximum raw binary payload size (`proto.rs:37`).
pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024;

/// Default socket filename for a given protocol version (`host/mod.rs:48`).
pub fn socket_name(protocol: u32) -> String {
    format!("ptyd-v{protocol}.sock")
}

/// Resolves the `waylode-ptyd` socket path inside a host directory.
pub fn socket_path_in(dir: &Path) -> PathBuf {
    dir.join(socket_name(PROTOCOL))
}

/// Client → `waylode-ptyd` request header (`proto.rs:48`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum Request {
    Hello {
        protocol: u32,
        build: String,
    },
    Retire,
    List,
    Spawn {
        request: SpawnRequest,
    },
    Attach {
        session: String,
        rows: u16,
        cols: u16,
    },
    Write {
        session: String,
    },
    Resize {
        session: String,
        rows: u16,
        cols: u16,
    },
    Ack {
        session: String,
        bytes: usize,
    },
    Detach {
        session: String,
    },
    Kill {
        session: String,
    },
}

/// Where a spawned PTY starts (`src-tauri/src/terminal/mod.rs:4557`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Place {
    Repo {
        repo_path: String,
        start_dir: Option<String>,
    },
    Task {
        cwd: String,
    },
}

/// `SpawnRequest` wire shape matching `src-tauri/src/terminal/mod.rs:4591` (Protocol 6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnRequest {
    pub session_id: String,
    pub place: Place,
    pub rows: u16,
    pub cols: u16,
    pub program: Option<String>,
    pub args: Option<Vec<String>>,
    pub env: Option<HashMap<String, String>>,
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_launcher: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_hash_hex: Option<String>,
}

/// Envelope carrying a correlation ID alongside the flattened request (`proto.rs:164`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    pub id: u64,
    #[serde(flatten)]
    pub request: Request,
}

/// `waylode-ptyd` → client frame header (`proto.rs:173`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum HostFrame {
    Reply {
        id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ok: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    Output {
        session: String,
    },
    End {
        session: String,
    },
    Loss {
        loss: Value,
    },
    Notice {
        notice: Value,
    },
    ScanDrops {
        dropped: u64,
    },
    Exit {
        ended: Value,
    },
}

/// Answer to [`Request::Hello`] (`proto.rs:206`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloReply {
    pub protocol: u32,
    pub build: String,
    pub pid: u32,
    pub sessions: usize,
}

/// Minimal session listing entry returned by [`Request::List`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionListing {
    pub id: String,
    #[serde(default)]
    pub program: String,
    #[serde(default)]
    pub cwd: String,
    #[serde(default)]
    pub rows: u16,
    #[serde(default)]
    pub cols: u16,
}

/// Events emitted asynchronously by `waylode-ptyd` on the stream.
#[derive(Debug, Clone)]
pub enum PtyEvent {
    Output {
        session: String,
        bytes: Vec<u8>,
        received_at: Instant,
    },
    End {
        session: String,
    },
    Loss(Value),
    Notice(Value),
    ScanDrops(u64),
    Exit(Value),
    Disconnected(String),
}

/// Writes one length-prefixed binary frame atomically (`proto.rs:361`).
pub fn write_frame(
    out: &mut impl Write,
    header: &impl Serialize,
    payload: &[u8],
) -> io::Result<()> {
    let header_bytes = serde_json::to_vec(header).map_err(io::Error::other)?;
    if header_bytes.len() > MAX_HEADER_BYTES || payload.len() > MAX_PAYLOAD_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "ptyd frame of {} + {} bytes exceeds protocol bounds",
                header_bytes.len(),
                payload.len()
            ),
        ));
    }
    let mut frame = Vec::with_capacity(8 + header_bytes.len() + payload.len());
    frame.extend_from_slice(&(header_bytes.len() as u32).to_be_bytes());
    frame.extend_from_slice(&header_bytes);
    frame.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    frame.extend_from_slice(payload);
    out.write_all(&frame)?;
    out.flush()
}

/// Reads one length-prefixed binary frame (`proto.rs:388`).
/// Returns `Ok(None)` on a clean EOF between frames.
pub fn read_frame(input: &mut impl Read) -> io::Result<Option<(Vec<u8>, Vec<u8>)>> {
    let mut len_buf = [0u8; 4];
    if !read_exact_or_eof(input, &mut len_buf)? {
        return Ok(None);
    }
    let header_len = u32::from_be_bytes(len_buf) as usize;
    if header_len == 0 || header_len > MAX_HEADER_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("ptyd header length {header_len} is out of bounds"),
        ));
    }
    let mut header = vec![0u8; header_len];
    input.read_exact(&mut header)?;
    input.read_exact(&mut len_buf)?;
    let payload_len = u32::from_be_bytes(len_buf) as usize;
    if payload_len > MAX_PAYLOAD_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("ptyd payload length {payload_len} is out of bounds"),
        ));
    }
    let mut payload = vec![0u8; payload_len];
    input.read_exact(&mut payload)?;
    Ok(Some((header, payload)))
}

fn read_exact_or_eof(input: &mut impl Read, buf: &mut [u8]) -> io::Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        match input.read(&mut buf[filled..]) {
            Ok(0) if filled == 0 => return Ok(false),
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => filled += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(true)
}

#[cfg(unix)]
type PendingMap = HashMap<u64, mpsc::Sender<Result<Value, String>>>;

/// Direct Unix-socket client for `waylode-ptyd`.
#[cfg(unix)]
pub struct PtydClient {
    writer: Mutex<UnixStream>,
    next_id: AtomicU64,
    pending: Arc<Mutex<PendingMap>>,
    closed: Arc<AtomicBool>,
    events_rx: Mutex<mpsc::Receiver<PtyEvent>>,
    call_timeout: Duration,
}

#[cfg(unix)]
impl PtydClient {
    /// Connects to a `waylode-ptyd` Unix socket and spawns the frame reader thread.
    pub fn connect(socket_path: &Path) -> io::Result<Self> {
        let stream = UnixStream::connect(socket_path)?;
        let reader_stream = stream.try_clone()?;
        let pending: Arc<Mutex<PendingMap>> = Arc::new(Mutex::new(HashMap::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let (events_tx, events_rx) = mpsc::channel();

        let reader_pending = Arc::clone(&pending);
        let reader_closed = Arc::clone(&closed);
        std::thread::Builder::new()
            .name("waylode-gpui-ptyd-reader".into())
            .spawn(move || {
                let mut reader = BufReader::new(reader_stream);
                let reason = loop {
                    match read_frame(&mut reader) {
                        Ok(Some((header, payload))) => {
                            let received_at = Instant::now();
                            match serde_json::from_slice::<HostFrame>(&header) {
                                Ok(HostFrame::Reply { id, ok, error }) => {
                                    let waiter = reader_pending
                                        .lock()
                                        .unwrap_or_else(|p| p.into_inner())
                                        .remove(&id);
                                    if let Some(tx) = waiter {
                                        let result = match (ok, error) {
                                            (Some(val), None) => Ok(val),
                                            (None, None) => Ok(Value::Null),
                                            (_, Some(err)) => Err(err),
                                        };
                                        let _ = tx.send(result);
                                    }
                                }
                                Ok(HostFrame::Output { session }) => {
                                    let _ = events_tx.send(PtyEvent::Output {
                                        session,
                                        bytes: payload,
                                        received_at,
                                    });
                                }
                                Ok(HostFrame::End { session }) => {
                                    let _ = events_tx.send(PtyEvent::End { session });
                                }
                                Ok(HostFrame::Loss { loss }) => {
                                    let _ = events_tx.send(PtyEvent::Loss(loss));
                                }
                                Ok(HostFrame::Notice { notice }) => {
                                    let _ = events_tx.send(PtyEvent::Notice(notice));
                                }
                                Ok(HostFrame::ScanDrops { dropped }) => {
                                    let _ = events_tx.send(PtyEvent::ScanDrops(dropped));
                                }
                                Ok(HostFrame::Exit { ended }) => {
                                    let _ = events_tx.send(PtyEvent::Exit(ended));
                                }
                                Err(err) => {
                                    break format!("invalid ptyd frame header: {err}");
                                }
                            }
                        }
                        Ok(None) => break "ptyd closed connection".to_owned(),
                        Err(err) => break format!("ptyd read error: {err}"),
                    }
                };
                reader_closed.store(true, Ordering::Release);
                let mut map = reader_pending.lock().unwrap_or_else(|p| p.into_inner());
                for (_, tx) in map.drain() {
                    let _ = tx.send(Err(reason.clone()));
                }
                let _ = events_tx.send(PtyEvent::Disconnected(reason));
            })?;

        Ok(Self {
            writer: Mutex::new(stream),
            next_id: AtomicU64::new(1),
            pending,
            closed,
            events_rx: Mutex::new(events_rx),
            call_timeout: Duration::from_secs(10),
        })
    }

    /// Returns whether the socket connection has closed.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Drains all currently queued events without blocking.
    pub fn drain_events(&self) -> Vec<PtyEvent> {
        let rx = self.events_rx.lock().unwrap_or_else(|p| p.into_inner());
        let mut out = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            out.push(ev);
        }
        out
    }

    /// Waits up to `timeout` for the next event.
    pub fn recv_event_timeout(&self, timeout: Duration) -> Option<PtyEvent> {
        let rx = self.events_rx.lock().unwrap_or_else(|p| p.into_inner());
        rx.recv_timeout(timeout).ok()
    }

    fn call(&self, request: Request, payload: &[u8]) -> io::Result<Value> {
        if self.is_closed() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "ptyd connection is closed",
            ));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        self.pending
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id, tx);

        let envelope = Envelope { id, request };
        let write_result = {
            let mut stream = self.writer.lock().unwrap_or_else(|p| p.into_inner());
            write_frame(&mut *stream, &envelope, payload)
        };
        if let Err(err) = write_result {
            self.pending
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(&id);
            return Err(err);
        }

        match rx.recv_timeout(self.call_timeout) {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(msg)) => Err(io::Error::other(msg)),
            Err(_) => {
                self.pending
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .remove(&id);
                Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "timed out waiting for ptyd reply",
                ))
            }
        }
    }

    /// Performs the protocol 6 `Hello` handshake.
    pub fn hello(&self, build: &str) -> io::Result<HelloReply> {
        let val = self.call(
            Request::Hello {
                protocol: PROTOCOL,
                build: build.to_owned(),
            },
            &[],
        )?;
        serde_json::from_value(val).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    /// Lists live sessions hosted by `waylode-ptyd`.
    pub fn list(&self) -> io::Result<Vec<SessionListing>> {
        let val = self.call(Request::List, &[])?;
        serde_json::from_value(val).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    /// Attaches to an existing session at `(rows, cols)` geometry.
    pub fn attach(&self, session: &str, rows: u16, cols: u16) -> io::Result<Value> {
        self.call(
            Request::Attach {
                session: session.to_owned(),
                rows,
                cols,
            },
            &[],
        )
    }

    /// Spawns a new session on `waylode-ptyd`.
    pub fn spawn(&self, request: SpawnRequest) -> io::Result<Value> {
        self.call(Request::Spawn { request }, &[])
    }

    /// Sends raw keystroke bytes to `session` as a binary payload (no base64).
    pub fn write(&self, session: &str, bytes: &[u8]) -> io::Result<()> {
        for chunk in bytes.chunks(MAX_PAYLOAD_BYTES) {
            self.call(
                Request::Write {
                    session: session.to_owned(),
                },
                chunk,
            )?;
        }
        Ok(())
    }

    /// Resizes `session` to `(rows, cols)`.
    pub fn resize(&self, session: &str, rows: u16, cols: u16) -> io::Result<()> {
        self.call(
            Request::Resize {
                session: session.to_owned(),
                rows,
                cols,
            },
            &[],
        )?;
        Ok(())
    }

    /// Acknowledges `bytes` painted for flow-control credit replenishment.
    pub fn ack(&self, session: &str, bytes: usize) -> io::Result<()> {
        if bytes == 0 {
            return Ok(());
        }
        self.call(
            Request::Ack {
                session: session.to_owned(),
                bytes,
            },
            &[],
        )?;
        Ok(())
    }

    /// Detaches from `session` without killing the PTY child.
    pub fn detach(&self, session: &str) -> io::Result<()> {
        self.call(
            Request::Detach {
                session: session.to_owned(),
            },
            &[],
        )?;
        Ok(())
    }

    /// Kills `session` on the host.
    pub fn kill(&self, session: &str) -> io::Result<()> {
        self.call(
            Request::Kill {
                session: session.to_owned(),
            },
            &[],
        )?;
        Ok(())
    }
}
