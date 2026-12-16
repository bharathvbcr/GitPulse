//! Lightweight synchronous Unix-socket client for `waylode-ptyd`.
//!
//! Designed for headless tools and standalone panes (such as the GPUI terminal
//! pane) with zero `waylode_lib`, Tauri, GUI, or async runtime dependencies.
//! Speaks protocol [`PROTOCOL`] over `waylode-ptyd`'s `--dir` socket
//! (`ptyd-v6.sock`).

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

pub use waylode_ptyd_proto::{
    self, lock_name, socket_name, socket_protocol, Hello, Retired, WireNotice, MAX_HEADER_BYTES,
    MAX_PAYLOAD_BYTES, PROTOCOL,
};

/// Default request timeout for ordinary control operations.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
/// Default timeout for `Spawn` (which checks repository trust and forks).
pub const SPAWN_TIMEOUT: Duration = Duration::from_secs(30);
/// Default capacity for the bounded [`HostEvent`] channel.
pub const DEFAULT_EVENT_QUEUE_CAPACITY: usize = 1024;

/// Concrete wire request type used by this client.
pub type ClientRequest = waylode_ptyd_proto::Request<SpawnRequest, serde_json::Value>;
/// Concrete request envelope used by this client.
pub type ClientEnvelope = waylode_ptyd_proto::Envelope<SpawnRequest, serde_json::Value>;
/// Concrete host frame type decoded by this client.
pub type ClientHostFrame = waylode_ptyd_proto::HostFrame<TerminalLossPayload, TerminalExitPayload>;
/// Concrete `Spawn` reply type.
pub type SpawnReply = waylode_ptyd_proto::SpawnReply<TerminalSpawned>;
/// Concrete `Exit` payload type.
pub type WireEnded = waylode_ptyd_proto::WireEnded<TerminalExitPayload>;

/// Where a session starts (matches `terminal::Place` on the wire).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Place {
    /// `start_dir` (relative, `None` for the root) inside `repo_path`.
    Repo {
        repo_path: String,
        start_dir: Option<String>,
    },
    /// A task attempt's working directory.
    Task { cwd: String },
}

/// Request payload for `Request::Spawn` (matches `terminal::SpawnRequest` on
/// protocol 6).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<serde_json::Value>,
}

impl SpawnRequest {
    /// Builds a minimal `SpawnRequest` with default optional fields unset.
    pub fn new(session_id: impl Into<String>, place: Place, rows: u16, cols: u16) -> Self {
        Self {
            session_id: session_id.into(),
            place,
            rows,
            cols,
            program: None,
            args: None,
            env: None,
            run_id: None,
            parent_session_id: None,
            child_launcher: None,
            child_title: None,
            token_hash_hex: None,
            isolation: None,
        }
    }
}

/// Session identity returned by `Spawn` and `Attach`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSpawned {
    pub id: String,
    pub shell: String,
    pub cwd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<serde_json::Value>,
}

/// A live or ending session reported by `List`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalListing {
    pub id: String,
    pub shell: String,
    pub cwd: String,
    pub repo: String,
    pub launcher: Option<String>,
    pub run_id: Option<String>,
    pub detached: bool,
    #[serde(default)]
    pub ending: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub quiet_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub protected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<serde_json::Value>,
}

/// Output-loss notification payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalLossPayload {
    pub id: String,
    pub message: String,
}

/// Exit status payload carried inside [`WireEnded`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalExitPayload {
    pub id: String,
    pub exit_code: Option<i32>,
    pub signal: String,
    pub error: Option<String>,
    pub reaped: bool,
    pub ended_by_gitpulse: bool,
}

/// Saved transcript response (matches `terminal::TranscriptRead`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum TranscriptRead {
    Found(TranscriptTail),
    Missing,
    Unreadable { reason: String },
    Reused { reason: String },
    Unavailable { reason: String },
}

/// Saved transcript tail (matches `terminal::TranscriptTail`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptTail {
    pub data_b64: String,
    pub bytes: usize,
    pub retained: u64,
    #[serde(default)]
    pub total_bytes: u64,
    pub truncated: bool,
    pub rotated: bool,
    pub clipped: bool,
    pub gap_markers: u32,
    pub unrecorded_bytes: u64,
    pub redacted: bool,
    pub live: bool,
    pub settled: bool,
    pub recording_error: Option<String>,
    pub run_id: Option<String>,
}

/// Streamed non-reply frames pushed by `waylode-ptyd`.
#[derive(Debug, Clone, PartialEq)]
pub enum HostEvent {
    Output { session: String, data: Vec<u8> },
    End { session: String },
    Loss(TerminalLossPayload),
    Notice(WireNotice),
    ScanDrops { dropped: u64 },
    Exit(WireEnded),
    Disconnected { error: Option<String> },
}

/// Errors returned by [`PtydClient`].
#[derive(Debug)]
pub enum ClientError {
    Io(io::Error),
    ProtocolMismatch { client: u32, host: u32 },
    HostError(String),
    Decode(String),
    Timeout,
    Closed,
    UnsupportedPlatform,
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "waylode-ptyd I/O error: {e}"),
            Self::ProtocolMismatch { client, host } => {
                write!(
                    f,
                    "waylode-ptyd protocol mismatch: client speaks {client}, host speaks {host}"
                )
            }
            Self::HostError(msg) => write!(f, "waylode-ptyd error: {msg}"),
            Self::Decode(msg) => write!(f, "waylode-ptyd decode error: {msg}"),
            Self::Timeout => write!(f, "waylode-ptyd request timed out"),
            Self::Closed => write!(f, "waylode-ptyd connection closed"),
            Self::UnsupportedPlatform => {
                write!(
                    f,
                    "waylode-ptyd Unix-socket client requires a Unix platform"
                )
            }
        }
    }
}

impl std::error::Error for ClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for ClientError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

/// Connection configuration targeting a `waylode-ptyd --dir <dir>` host.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// Host directory containing `ptyd-v{PROTOCOL}.sock`.
    pub dir: PathBuf,
    /// Build identifier sent in [`waylode_ptyd_proto::Request::Hello`].
    pub build: String,
    /// Timeout for ordinary request/reply calls.
    pub timeout: Duration,
    /// Maximum number of unread [`HostEvent`]s buffered before the reader
    /// closes the connection to prevent unbounded memory growth.
    pub event_queue_capacity: usize,
}

impl ClientConfig {
    /// Creates a config for an isolated `--dir` host directory.
    pub fn for_dir(dir: impl Into<PathBuf>, build: impl Into<String>) -> Self {
        Self {
            dir: dir.into(),
            build: build.into(),
            timeout: DEFAULT_TIMEOUT,
            event_queue_capacity: DEFAULT_EVENT_QUEUE_CAPACITY,
        }
    }

    /// Resolves the versioned socket path inside `dir`.
    pub fn socket_path(&self) -> PathBuf {
        self.dir.join(socket_name(PROTOCOL))
    }
}

#[cfg(unix)]
mod unix_impl {
    use super::*;
    use std::io::{BufReader, Read, Write};
    use std::net::Shutdown;
    use std::os::unix::net::UnixStream;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
    use std::thread::{self, JoinHandle};
    use std::time::Instant;

    /// Wraps a `UnixStream` so every `read` and `write` shares one overall
    /// deadline instead of resetting the kernel timeout on each syscall.
    struct DeadlineStream<'a> {
        stream: &'a mut UnixStream,
        deadline: Instant,
    }

    impl<'a> DeadlineStream<'a> {
        fn remaining(&self) -> io::Result<Duration> {
            let rem = self.deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "waylode-ptyd deadline exceeded",
                ));
            }
            Ok(rem)
        }
    }

    impl Read for DeadlineStream<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let rem = self.remaining()?;
            self.stream.set_read_timeout(Some(rem))?;
            self.stream.read(buf)
        }
    }

    impl Write for DeadlineStream<'_> {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let rem = self.remaining()?;
            self.stream.set_write_timeout(Some(rem))?;
            self.stream.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.stream.flush()
        }
    }

    type ReplySender = mpsc::SyncSender<Result<serde_json::Value, ClientError>>;

    fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(PoisonError::into_inner)
    }

    struct Inner {
        writer: Mutex<UnixStream>,
        control: UnixStream,
        next_id: AtomicU64,
        pending: Mutex<HashMap<u64, ReplySender>>,
        closed: AtomicBool,
    }

    impl Inner {
        fn close(&self) {
            if !self.closed.swap(true, Ordering::AcqRel) {
                let _ = self.control.shutdown(Shutdown::Both);
            }
            let waiters = std::mem::take(&mut *lock(&self.pending));
            for (_, tx) in waiters {
                let _ = tx.send(Err(ClientError::Closed));
            }
        }
    }

    /// Synchronous Unix-socket client for a single `waylode-ptyd` connection.
    ///
    /// A single lightweight reader thread demultiplexes `Reply` frames to
    /// waiting callers and forwards streaming frames (`Output`, `End`, `Loss`,
    /// `Notice`, `ScanDrops`, `Exit`) to the returned `mpsc::Receiver<HostEvent>`.
    pub struct PtydClient {
        inner: Arc<Inner>,
        hello: Hello,
        timeout: Duration,
        reader: Option<JoinHandle<()>>,
    }

    impl PtydClient {
        /// Connects to a `waylode-ptyd` host serving `dir`, performs the
        /// `Hello` handshake, and returns `(client, events)`.
        pub fn connect_dir(
            dir: impl AsRef<Path>,
            build: impl Into<String>,
        ) -> Result<(Self, mpsc::Receiver<HostEvent>), ClientError> {
            Self::connect(ClientConfig::for_dir(dir.as_ref(), build))
        }

        /// Connects using `config`, performs the `Hello` handshake, and
        /// returns `(client, events)`.
        pub fn connect(
            config: ClientConfig,
        ) -> Result<(Self, mpsc::Receiver<HostEvent>), ClientError> {
            let socket = config.socket_path();
            Self::connect_socket_with_capacity(
                &socket,
                config.build,
                config.timeout,
                config.event_queue_capacity,
            )
        }

        /// Connects directly to `socket`, performs the `Hello` handshake, and
        /// returns `(client, events)`.
        pub fn connect_socket(
            socket: &Path,
            build: impl Into<String>,
            timeout: Duration,
        ) -> Result<(Self, mpsc::Receiver<HostEvent>), ClientError> {
            Self::connect_socket_with_capacity(socket, build, timeout, DEFAULT_EVENT_QUEUE_CAPACITY)
        }

        fn connect_socket_with_capacity(
            socket: &Path,
            build: impl Into<String>,
            timeout: Duration,
            event_queue_capacity: usize,
        ) -> Result<(Self, mpsc::Receiver<HostEvent>), ClientError> {
            let stream = UnixStream::connect(socket)?;
            stream.set_nonblocking(false)?;
            stream.set_write_timeout(Some(timeout))?;

            let writer = stream.try_clone()?;
            let control = stream.try_clone()?;
            let inner = Arc::new(Inner {
                writer: Mutex::new(writer),
                control,
                next_id: AtomicU64::new(1),
                pending: Mutex::default(),
                closed: AtomicBool::new(false),
            });

            let (events_tx, events_rx) = mpsc::sync_channel(event_queue_capacity.max(1));
            let reader_inner = Arc::clone(&inner);
            let reader = thread::Builder::new()
                .name("waylode-ptyd-client-reader".into())
                .spawn(move || reader_loop(stream, reader_inner, events_tx))?;

            let mut client = Self {
                inner,
                hello: Hello {
                    protocol: 0,
                    build: String::new(),
                    pid: 0,
                    sessions: 0,
                },
                timeout,
                reader: Some(reader),
            };

            let hello: Hello = client.call_with_timeout(
                ClientRequest::Hello {
                    protocol: PROTOCOL,
                    build: build.into(),
                },
                &[],
                timeout,
            )?;

            if hello.protocol != PROTOCOL {
                client.close();
                return Err(ClientError::ProtocolMismatch {
                    client: PROTOCOL,
                    host: hello.protocol,
                });
            }

            client.hello = hello;
            Ok((client, events_rx))
        }

        /// Sends a one-shot `Retire` request to the host serving `dir`.
        ///
        /// `waylode-ptyd` accepts `Retire` only as the first frame of a fresh
        /// connection (never after `Hello`), so this opens a dedicated
        /// short-lived connection and returns the host's [`Retired`] reply.
        pub fn retire_dir(dir: impl AsRef<Path>) -> Result<Retired, ClientError> {
            let socket = dir.as_ref().join(socket_name(PROTOCOL));
            Self::retire_socket(&socket, DEFAULT_TIMEOUT)
        }

        /// Sends a one-shot `Retire` request directly to `socket`, enforcing
        /// one overall deadline across the write and complete reply read.
        pub fn retire_socket(socket: &Path, timeout: Duration) -> Result<Retired, ClientError> {
            let deadline = Instant::now() + timeout;
            let mut stream = UnixStream::connect(socket)?;
            stream.set_nonblocking(false)?;
            let mut bounded = DeadlineStream {
                stream: &mut stream,
                deadline,
            };

            let envelope = ClientEnvelope {
                id: 1,
                request: ClientRequest::Retire,
            };
            let map_timeout = |err: io::Error| match err.kind() {
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => ClientError::Timeout,
                _ => ClientError::Io(err),
            };
            waylode_ptyd_proto::write_frame(&mut bounded, &envelope, &[]).map_err(map_timeout)?;

            let Some((header, _)) =
                waylode_ptyd_proto::read_frame(&mut bounded).map_err(map_timeout)?
            else {
                return Err(ClientError::Closed);
            };
            let frame: ClientHostFrame = waylode_ptyd_proto::decode(&header)?;
            match frame {
                ClientHostFrame::Reply {
                    id: 1,
                    ok: Some(value),
                    error: None,
                } => serde_json::from_value(value).map_err(|e| ClientError::Decode(e.to_string())),
                ClientHostFrame::Reply {
                    error: Some(err), ..
                } => Err(ClientError::HostError(err)),
                other => Err(ClientError::Decode(format!(
                    "unexpected reply to retire: {other:?}"
                ))),
            }
        }

        /// The [`Hello`] reply received during connection setup.
        pub fn hello(&self) -> &Hello {
            &self.hello
        }

        /// Spawns a new PTY session in the host.
        pub fn spawn(&self, request: SpawnRequest) -> Result<SpawnReply, ClientError> {
            self.call_with_timeout(
                ClientRequest::Spawn { request },
                &[],
                self.timeout.max(SPAWN_TIMEOUT),
            )
        }

        /// Attaches a view to an existing session.
        pub fn attach(
            &self,
            session: impl Into<String>,
            rows: u16,
            cols: u16,
        ) -> Result<TerminalSpawned, ClientError> {
            self.call(
                ClientRequest::Attach {
                    session: session.into(),
                    rows,
                    cols,
                },
                &[],
            )
        }

        /// Writes raw input bytes to a session's PTY.
        pub fn write(&self, session: impl Into<String>, bytes: &[u8]) -> Result<(), ClientError> {
            let _: serde_json::Value = self.call(
                ClientRequest::Write {
                    session: session.into(),
                },
                bytes,
            )?;
            Ok(())
        }

        /// Resizes a session's PTY.
        pub fn resize(
            &self,
            session: impl Into<String>,
            rows: u16,
            cols: u16,
        ) -> Result<(), ClientError> {
            let _: serde_json::Value = self.call(
                ClientRequest::Resize {
                    session: session.into(),
                    rows,
                    cols,
                },
                &[],
            )?;
            Ok(())
        }

        /// Acknowledges `bytes` of output consumed by the view (flow control).
        pub fn ack(&self, session: impl Into<String>, bytes: usize) -> Result<(), ClientError> {
            let _: serde_json::Value = self.call(
                ClientRequest::Ack {
                    session: session.into(),
                    bytes,
                },
                &[],
            )?;
            Ok(())
        }

        /// Detaches the current view from `session` without killing its PTY.
        pub fn detach(&self, session: impl Into<String>) -> Result<bool, ClientError> {
            self.call(
                ClientRequest::Detach {
                    session: session.into(),
                },
                &[],
            )
        }

        /// Lists all live and ending sessions held by the host.
        pub fn list(&self) -> Result<Vec<TerminalListing>, ClientError> {
            self.call(ClientRequest::List, &[])
        }

        /// Kills a session held by the host.
        pub fn kill(&self, session: impl Into<String>) -> Result<(), ClientError> {
            let _: serde_json::Value = self.call(
                ClientRequest::Kill {
                    session: session.into(),
                },
                &[],
            )?;
            Ok(())
        }

        /// Reads the saved transcript tail for `session` without attaching.
        pub fn transcript(
            &self,
            session: impl Into<String>,
            max_bytes: usize,
            redact: bool,
            run_id: Option<String>,
        ) -> Result<TranscriptRead, ClientError> {
            self.call(
                ClientRequest::Transcript {
                    session: session.into(),
                    max_bytes,
                    redact,
                    run_id,
                },
                &[],
            )
        }

        /// Shuts down the socket connection and joins the reader thread.
        pub fn close(&mut self) {
            self.inner.close();
            if let Some(handle) = self.reader.take() {
                let _ = handle.join();
            }
        }

        fn call<T: DeserializeOwned>(
            &self,
            request: ClientRequest,
            payload: &[u8],
        ) -> Result<T, ClientError> {
            self.call_with_timeout(request, payload, self.timeout)
        }

        fn call_with_timeout<T: DeserializeOwned>(
            &self,
            request: ClientRequest,
            payload: &[u8],
            timeout: Duration,
        ) -> Result<T, ClientError> {
            if self.inner.closed.load(Ordering::Acquire) {
                return Err(ClientError::Closed);
            }
            let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
            let (tx, rx) = mpsc::sync_channel(1);
            lock(&self.inner.pending).insert(id, tx);

            let write_result = {
                let mut writer = lock(&self.inner.writer);
                waylode_ptyd_proto::write_frame(
                    &mut *writer,
                    &ClientEnvelope { id, request },
                    payload,
                )
            };
            if let Err(err) = write_result {
                lock(&self.inner.pending).remove(&id);
                // `write_frame` returns `InvalidInput` before writing any bytes
                // to the socket when a header or payload exceeds protocol
                // bounds. Contain that rejection to this call so unrelated
                // sessions on the same connection stay usable.
                if err.kind() != io::ErrorKind::InvalidInput {
                    self.inner.close();
                }
                return Err(ClientError::Io(err));
            }

            let value = match rx.recv_timeout(timeout) {
                Ok(Ok(val)) => val,
                Ok(Err(err)) => return Err(err),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    lock(&self.inner.pending).remove(&id);
                    return Err(ClientError::Timeout);
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(ClientError::Closed),
            };

            serde_json::from_value(value).map_err(|e| ClientError::Decode(e.to_string()))
        }
    }

    impl Drop for PtydClient {
        fn drop(&mut self) {
            self.close();
        }
    }

    fn reader_loop(stream: UnixStream, inner: Arc<Inner>, events: mpsc::SyncSender<HostEvent>) {
        let mut reader = BufReader::new(stream);
        let mut disconnect_error = None;

        loop {
            let (header, payload) = match waylode_ptyd_proto::read_frame(&mut reader) {
                Ok(Some(frame)) => frame,
                Ok(None) => break,
                Err(err) => {
                    if !inner.closed.load(Ordering::Acquire) {
                        disconnect_error = Some(err.to_string());
                    }
                    break;
                }
            };

            let frame: ClientHostFrame = match waylode_ptyd_proto::decode(&header) {
                Ok(frame) => frame,
                Err(err) => {
                    disconnect_error = Some(err.to_string());
                    break;
                }
            };

            let event = match frame {
                ClientHostFrame::Reply { id, ok, error } => {
                    if let Some(waiter) = lock(&inner.pending).remove(&id) {
                        let result = match (ok, error) {
                            (Some(val), None) => Ok(val),
                            (None, Some(err)) => Err(ClientError::HostError(err)),
                            (None, None) => Ok(serde_json::Value::Null),
                            (Some(_), Some(err)) => Err(ClientError::HostError(err)),
                        };
                        let _ = waiter.send(result);
                    }
                    continue;
                }
                ClientHostFrame::Output { session } => HostEvent::Output {
                    session,
                    data: payload,
                },
                ClientHostFrame::End { session } => HostEvent::End { session },
                ClientHostFrame::Loss { loss } => HostEvent::Loss(loss),
                ClientHostFrame::Notice { notice } => HostEvent::Notice(notice),
                ClientHostFrame::ScanDrops { dropped } => HostEvent::ScanDrops { dropped },
                ClientHostFrame::Exit { ended } => HostEvent::Exit(ended),
            };

            // Never block the sole reader thread on a full event queue (which
            // would stall reply delivery). On overflow, close the connection so
            // pending callers wake up cleanly and the consumer knows to
            // reconnect and reattach.
            if let Err(mpsc::TrySendError::Full(_)) = events.try_send(event) {
                disconnect_error = Some("event queue overflow".into());
                break;
            }
        }

        inner.close();
        let _ = events.try_send(HostEvent::Disconnected {
            error: disconnect_error,
        });
    }
}

#[cfg(unix)]
pub use unix_impl::PtydClient;

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::io::BufReader;
    use std::os::unix::net::UnixListener;
    use std::thread;

    fn short_tempdir() -> tempfile::TempDir {
        let base = std::env::temp_dir().canonicalize().unwrap();
        tempfile::Builder::new()
            .prefix("pc")
            .tempdir_in(base)
            .unwrap()
    }

    #[test]
    fn mock_host_exercises_all_requests_and_frame_streaming() {
        let dir = short_tempdir();
        let sock_path = dir.path().join(socket_name(PROTOCOL));
        let listener = UnixListener::bind(&sock_path).unwrap();

        let server = thread::spawn(move || {
            // Connection 1: interactive session lifecycle.
            let (stream, _) = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);

            while let Ok(Some((header, payload))) = waylode_ptyd_proto::read_frame(&mut reader) {
                let env: ClientEnvelope = waylode_ptyd_proto::decode(&header).unwrap();
                let reply = match env.request {
                    ClientRequest::Hello { protocol, build } => {
                        assert_eq!(protocol, PROTOCOL);
                        assert_eq!(build, "test-build");
                        serde_json::to_value(Hello {
                            protocol: PROTOCOL,
                            build: "host-build".into(),
                            pid: 1234,
                            sessions: 0,
                        })
                        .unwrap()
                    }
                    ClientRequest::Spawn { request } => {
                        assert_eq!(request.session_id, "term-1");
                        assert_eq!(request.rows, 24);
                        assert_eq!(request.cols, 80);
                        // Push streaming Output + Notice + Loss + ScanDrops frames before replying.
                        waylode_ptyd_proto::write_frame(
                            &mut writer,
                            &ClientHostFrame::Output {
                                session: "term-1".into(),
                            },
                            b"hello\r\n",
                        )
                        .unwrap();
                        waylode_ptyd_proto::write_frame(
                            &mut writer,
                            &ClientHostFrame::Notice {
                                notice: WireNotice {
                                    key: "term-1".into(),
                                    label: "Shell".into(),
                                    place: None,
                                    event: None,
                                    detail: Some("bell".into()),
                                    is_agent: false,
                                    channel: "bell".into(),
                                    subject: None,
                                    subagent: false,
                                    agent_id: None,
                                },
                            },
                            &[],
                        )
                        .unwrap();
                        waylode_ptyd_proto::write_frame(
                            &mut writer,
                            &ClientHostFrame::Loss {
                                loss: TerminalLossPayload {
                                    id: "term-1".into(),
                                    message: "skipped".into(),
                                },
                            },
                            &[],
                        )
                        .unwrap();
                        waylode_ptyd_proto::write_frame(
                            &mut writer,
                            &ClientHostFrame::ScanDrops { dropped: 3 },
                            &[],
                        )
                        .unwrap();
                        serde_json::to_value(SpawnReply {
                            spawned: TerminalSpawned {
                                id: "term-1".into(),
                                shell: "/bin/sh".into(),
                                cwd: "/tmp".into(),
                                isolation: None,
                            },
                            process: Some((999, "birth".into())),
                            process_error: None,
                        })
                        .unwrap()
                    }
                    ClientRequest::Write { session } => {
                        assert_eq!(session, "term-1");
                        assert_eq!(payload, b"ls\n\xff");
                        serde_json::Value::Null
                    }
                    ClientRequest::Resize {
                        session,
                        rows,
                        cols,
                    } => {
                        assert_eq!((session.as_str(), rows, cols), ("term-1", 40, 120));
                        serde_json::Value::Null
                    }
                    ClientRequest::Ack { session, bytes } => {
                        assert_eq!((session.as_str(), bytes), ("term-1", 7));
                        serde_json::Value::Null
                    }
                    ClientRequest::Detach { session } => {
                        assert_eq!(session, "term-1");
                        serde_json::json!(true)
                    }
                    ClientRequest::Attach {
                        session,
                        rows,
                        cols,
                    } => {
                        assert_eq!((session.as_str(), rows, cols), ("term-1", 40, 120));
                        serde_json::to_value(TerminalSpawned {
                            id: "term-1".into(),
                            shell: "/bin/sh".into(),
                            cwd: "/tmp".into(),
                            isolation: None,
                        })
                        .unwrap()
                    }
                    ClientRequest::List => serde_json::to_value(vec![TerminalListing {
                        id: "term-1".into(),
                        shell: "/bin/sh".into(),
                        cwd: "/tmp".into(),
                        repo: "/tmp".into(),
                        launcher: None,
                        run_id: None,
                        detached: false,
                        ending: false,
                        parent_session_id: None,
                        title: Some("sh".into()),
                        name: None,
                        quiet_ms: Some(10),
                        protected: false,
                        isolation: None,
                    }])
                    .unwrap(),
                    ClientRequest::Transcript {
                        session,
                        max_bytes,
                        redact,
                        run_id,
                    } => {
                        assert_eq!(session, "term-1");
                        assert_eq!(max_bytes, 4096);
                        assert!(redact);
                        assert_eq!(run_id.as_deref(), Some("run-1"));
                        serde_json::to_value(TranscriptRead::Found(TranscriptTail {
                            data_b64: "aGVsbG8=".into(),
                            bytes: 5,
                            retained: 5,
                            total_bytes: 5,
                            truncated: false,
                            rotated: false,
                            clipped: false,
                            gap_markers: 0,
                            unrecorded_bytes: 0,
                            redacted: true,
                            live: true,
                            settled: true,
                            recording_error: None,
                            run_id: Some("run-1".into()),
                        }))
                        .unwrap()
                    }
                    ClientRequest::Kill { session } => {
                        assert_eq!(session, "term-1");
                        waylode_ptyd_proto::write_frame(
                            &mut writer,
                            &ClientHostFrame::End {
                                session: "term-1".into(),
                            },
                            &[],
                        )
                        .unwrap();
                        waylode_ptyd_proto::write_frame(
                            &mut writer,
                            &ClientHostFrame::Exit {
                                ended: WireEnded {
                                    payload: TerminalExitPayload {
                                        id: "term-1".into(),
                                        exit_code: Some(0),
                                        signal: String::new(),
                                        error: None,
                                        reaped: true,
                                        ended_by_gitpulse: true,
                                    },
                                    ended_by_gitpulse: true,
                                    program: "/bin/sh".into(),
                                    cwd: "/tmp".into(),
                                    run_id: None,
                                },
                            },
                            &[],
                        )
                        .unwrap();
                        serde_json::Value::Null
                    }
                    other => panic!("unexpected request: {other:?}"),
                };
                waylode_ptyd_proto::write_frame(
                    &mut writer,
                    &ClientHostFrame::Reply {
                        id: env.id,
                        ok: Some(reply),
                        error: None,
                    },
                    &[],
                )
                .unwrap();
            }

            // Connection 2: one-shot Retire.
            let (mut stream, _) = listener.accept().unwrap();
            let (header, _) = waylode_ptyd_proto::read_frame(&mut stream)
                .unwrap()
                .unwrap();
            let env: ClientEnvelope = waylode_ptyd_proto::decode(&header).unwrap();
            assert_eq!(env.request, ClientRequest::Retire);
            waylode_ptyd_proto::write_frame(
                &mut stream,
                &ClientHostFrame::Reply {
                    id: env.id,
                    ok: Some(
                        serde_json::to_value(Retired {
                            retired: true,
                            sessions: 0,
                        })
                        .unwrap(),
                    ),
                    error: None,
                },
                &[],
            )
            .unwrap();
        });

        let (mut client, events) = PtydClient::connect_dir(dir.path(), "test-build").unwrap();
        assert_eq!(client.hello().protocol, PROTOCOL);
        assert_eq!(client.hello().pid, 1234);

        let spawned = client
            .spawn(SpawnRequest::new(
                "term-1",
                Place::Task { cwd: "/tmp".into() },
                24,
                80,
            ))
            .unwrap();
        assert_eq!(spawned.spawned.id, "term-1");

        client.write("term-1", b"ls\n\xff").unwrap();
        client.resize("term-1", 40, 120).unwrap();
        client.ack("term-1", 7).unwrap();
        assert!(client.detach("term-1").unwrap());
        let attached = client.attach("term-1", 40, 120).unwrap();
        assert_eq!(attached.id, "term-1");

        let listed = client.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, "term-1");

        let transcript = client
            .transcript("term-1", 4096, true, Some("run-1".into()))
            .unwrap();
        assert!(matches!(transcript, TranscriptRead::Found(t) if t.bytes == 5 && t.redacted));

        client.kill("term-1").unwrap();
        client.close();

        // Collect all streamed events in order.
        let streamed: Vec<HostEvent> = events.try_iter().collect();
        assert!(matches!(
            &streamed[0],
            HostEvent::Output { session, data } if session == "term-1" && data == b"hello\r\n"
        ));
        assert!(matches!(&streamed[1], HostEvent::Notice(n) if n.channel == "bell"));
        assert!(matches!(&streamed[2], HostEvent::Loss(l) if l.id == "term-1"));
        assert!(matches!(&streamed[3], HostEvent::ScanDrops { dropped: 3 }));
        assert!(matches!(&streamed[4], HostEvent::End { session } if session == "term-1"));
        assert!(matches!(&streamed[5], HostEvent::Exit(e) if e.payload.exit_code == Some(0)));
        assert!(matches!(
            streamed.last(),
            Some(HostEvent::Disconnected { error: None })
        ));

        let retired = PtydClient::retire_dir(dir.path()).unwrap();
        assert_eq!(
            retired,
            Retired {
                retired: true,
                sessions: 0
            }
        );

        server.join().unwrap();
    }

    #[test]
    fn protocol_mismatch_is_reported() {
        let dir = short_tempdir();
        let sock_path = dir.path().join(socket_name(PROTOCOL));
        let listener = UnixListener::bind(&sock_path).unwrap();

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (header, _) = waylode_ptyd_proto::read_frame(&mut stream)
                .unwrap()
                .unwrap();
            let env: ClientEnvelope = waylode_ptyd_proto::decode(&header).unwrap();
            waylode_ptyd_proto::write_frame(
                &mut stream,
                &ClientHostFrame::Reply {
                    id: env.id,
                    ok: Some(
                        serde_json::to_value(Hello {
                            protocol: PROTOCOL + 1,
                            build: "future".into(),
                            pid: 1,
                            sessions: 0,
                        })
                        .unwrap(),
                    ),
                    error: None,
                },
                &[],
            )
            .unwrap();
        });

        let err = match PtydClient::connect_dir(dir.path(), "test-build") {
            Ok(_) => panic!("expected protocol mismatch"),
            Err(err) => err,
        };
        assert!(matches!(
            err,
            ClientError::ProtocolMismatch {
                client: PROTOCOL,
                host
            } if host == PROTOCOL + 1
        ));

        server.join().unwrap();
    }

    #[test]
    fn oversized_write_does_not_close_connection() {
        let dir = short_tempdir();
        let sock_path = dir.path().join(socket_name(PROTOCOL));
        let listener = UnixListener::bind(&sock_path).unwrap();

        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            while let Some((header, _)) = waylode_ptyd_proto::read_frame(&mut reader).unwrap() {
                let env: ClientEnvelope = waylode_ptyd_proto::decode(&header).unwrap();
                let ok = match env.request {
                    ClientRequest::Hello { .. } => serde_json::to_value(Hello {
                        protocol: PROTOCOL,
                        build: "mock".into(),
                        pid: 1,
                        sessions: 0,
                    })
                    .unwrap(),
                    ClientRequest::List => serde_json::json!([]),
                    other => panic!("unexpected request: {other:?}"),
                };
                waylode_ptyd_proto::write_frame(
                    &mut writer,
                    &ClientHostFrame::Reply {
                        id: env.id,
                        ok: Some(ok),
                        error: None,
                    },
                    &[],
                )
                .unwrap();
            }
        });

        let (mut client, _events) = PtydClient::connect_dir(dir.path(), "test-build").unwrap();
        let oversized = vec![b'x'; MAX_PAYLOAD_BYTES + 1];
        let err = client.write("term-1", &oversized).unwrap_err();
        assert!(matches!(err, ClientError::Io(e) if e.kind() == io::ErrorKind::InvalidInput));

        // The connection must remain usable for subsequent requests.
        assert!(client.list().unwrap().is_empty());
        client.close();
        server.join().unwrap();
    }

    #[test]
    fn retire_socket_enforces_single_overall_deadline() {
        use std::io::Write;
        use std::time::Instant;

        let dir = short_tempdir();
        let sock_path = dir.path().join(socket_name(PROTOCOL));
        let listener = UnixListener::bind(&sock_path).unwrap();

        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = waylode_ptyd_proto::read_frame(&mut stream);
            // Dribble 1 byte every 50 ms so each individual socket read would
            // succeed under a per-read timeout of 120 ms, while the full frame
            // exceeds the single overall deadline.
            for _ in 0..8 {
                thread::sleep(Duration::from_millis(50));
                if stream.write_all(&[0u8]).is_err() {
                    break;
                }
            }
        });

        let start = Instant::now();
        let err = PtydClient::retire_socket(&sock_path, Duration::from_millis(120)).unwrap_err();
        let elapsed = start.elapsed();
        assert!(matches!(err, ClientError::Timeout), "got {err:?}");
        assert!(
            elapsed < Duration::from_millis(350),
            "retire_socket exceeded overall deadline: {elapsed:?}"
        );

        server.join().unwrap();
    }

    #[test]
    fn event_queue_overflow_closes_without_blocking_reader() {
        let dir = short_tempdir();
        let sock_path = dir.path().join(socket_name(PROTOCOL));
        let listener = UnixListener::bind(&sock_path).unwrap();

        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut writer = stream.try_clone().unwrap();
            let mut reader = BufReader::new(stream);
            let (header, _) = waylode_ptyd_proto::read_frame(&mut reader)
                .unwrap()
                .unwrap();
            let env: ClientEnvelope = waylode_ptyd_proto::decode(&header).unwrap();
            waylode_ptyd_proto::write_frame(
                &mut writer,
                &ClientHostFrame::Reply {
                    id: env.id,
                    ok: Some(
                        serde_json::to_value(Hello {
                            protocol: PROTOCOL,
                            build: "mock".into(),
                            pid: 1,
                            sessions: 1,
                        })
                        .unwrap(),
                    ),
                    error: None,
                },
                &[],
            )
            .unwrap();

            // Push more output frames than the configured capacity (2) without
            // the client draining events.
            for _ in 0..5 {
                if waylode_ptyd_proto::write_frame(
                    &mut writer,
                    &ClientHostFrame::Output {
                        session: "term-1".into(),
                    },
                    b"chunk",
                )
                .is_err()
                {
                    break;
                }
            }
        });

        let mut cfg = ClientConfig::for_dir(dir.path(), "test-build");
        cfg.event_queue_capacity = 2;
        let (mut client, events) = PtydClient::connect(cfg).unwrap();

        // Wait until the reader exits on overflow and closes the connection.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !matches!(client.list(), Err(ClientError::Closed)) {
            assert!(
                std::time::Instant::now() < deadline,
                "reader did not close connection on event queue overflow"
            );
            thread::sleep(Duration::from_millis(10));
        }

        // Only the bounded number of events were buffered before closing.
        let buffered: Vec<HostEvent> = events.try_iter().collect();
        assert_eq!(buffered.len(), 2);

        client.close();
        server.join().unwrap();
    }
}
