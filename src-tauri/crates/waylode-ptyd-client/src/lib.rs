//! Lightweight Unix-socket client for `waylode-ptyd`.
//!
//! Built directly on [`waylode_ptyd_proto`] with zero `waylode_lib`, Tauri,
//! GUI, or async runtime dependencies. Supports both [`ClientRole::Controller`]
//! handshakes (for isolated `--dir` interactive tests) and
//! [`ClientRole::Observer`] handshakes (for mirroring live agent sessions from
//! the default `pty-host` socket alongside the shipping Tauri app).

#![deny(missing_docs)]

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::VecDeque;
use std::fmt;
use std::io::{self, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;
use waylode_ptyd_proto::{
    self as proto, socket_name, CapabilityFlags, ClientRole, Envelope, Hello, HostFrame, Request,
    PROTOCOL,
};

/// Errors returned by [`PtydClient`].
#[derive(Debug)]
pub enum ClientError {
    /// Underlying socket or stream I/O failure.
    Io(io::Error),
    /// Wire framing or JSON decode failure.
    Protocol(String),
    /// The `waylode-ptyd` daemon rejected a request.
    Rejected(String),
    /// Handshake failed or protocol version mismatch.
    Handshake(String),
    /// Local Unix sockets are unavailable on this platform.
    UnsupportedPlatform(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "I/O error: {err}"),
            Self::Protocol(msg) => write!(f, "protocol error: {msg}"),
            Self::Rejected(msg) => write!(f, "daemon rejected request: {msg}"),
            Self::Handshake(msg) => write!(f, "handshake failed: {msg}"),
            Self::UnsupportedPlatform(msg) => write!(f, "unsupported platform: {msg}"),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<io::Error> for ClientError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

/// Handshake and socket options for [`PtydClient`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectOptions {
    /// Connection role (`Controller` or `Observer`).
    pub role: ClientRole,
    /// Requested capability mask sent in [`Request::HelloPeer`].
    pub capabilities: CapabilityFlags,
    /// Client build string advertised in [`Request::HelloPeer`].
    pub build: String,
    /// Wire protocol version to advertise (defaults to [`PROTOCOL`]).
    pub protocol: u32,
    /// Optional socket read timeout.
    pub read_timeout: Option<Duration>,
    /// Optional socket write timeout.
    pub write_timeout: Option<Duration>,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        Self::controller()
    }
}

impl ConnectOptions {
    /// Options for a [`ClientRole::Controller`] connection with full control
    /// (for isolated `--dir` interactive tests).
    pub fn controller() -> Self {
        Self {
            role: ClientRole::Controller,
            capabilities: CapabilityFlags::CONTROLLER_ALL,
            build: format!("waylode-ptyd-client-{}", env!("CARGO_PKG_VERSION")),
            protocol: PROTOCOL,
            read_timeout: None,
            write_timeout: None,
        }
    }

    /// Options for a read-only [`ClientRole::Observer`] connection (for live
    /// mirroring alongside the shipping Tauri controller).
    pub fn observer() -> Self {
        Self {
            role: ClientRole::Observer,
            capabilities: CapabilityFlags::READ_ONLY,
            build: format!("waylode-ptyd-client-{}", env!("CARGO_PKG_VERSION")),
            protocol: PROTOCOL,
            read_timeout: None,
            write_timeout: None,
        }
    }
}

/// Summary of a live `waylode-ptyd` terminal session returned by
/// [`PtydClient::list_sessions`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSummary {
    /// Session identifier (e.g. `term-1-a`).
    pub id: String,
    /// Shell or program running in the session.
    #[serde(default)]
    pub shell: String,
    /// Working directory of the session.
    #[serde(default)]
    pub cwd: String,
    /// Optional tracked run identifier.
    #[serde(default)]
    pub run_id: Option<String>,
    /// Optional session title.
    #[serde(default)]
    pub title: Option<String>,
    /// Whether no controller view is currently attached.
    #[serde(default)]
    pub detached: bool,
    /// Whether the session is shutting down.
    #[serde(default)]
    pub ending: bool,
}

/// Returns the `ptyd-v{PROTOCOL}.sock` path inside `dir` if it exists.
pub fn discover_socket(dir: &Path) -> Option<PathBuf> {
    let candidate = dir.join(socket_name(PROTOCOL));
    candidate.exists().then_some(candidate)
}

/// Lightweight synchronous Unix-socket client for `waylode-ptyd`.
pub struct PtydClient {
    reader: BufReader<Box<dyn Read + Send>>,
    writer: Box<dyn Write + Send>,
    next_id: u64,
    hello: Hello,
    role: ClientRole,
    granted_capabilities: CapabilityFlags,
    buffered_events: VecDeque<(HostFrame, Vec<u8>)>,
}

impl PtydClient {
    /// Connects to a `waylode-ptyd` Unix socket at `socket_path` and performs
    /// the [`Request::HelloPeer`] handshake.
    pub fn connect_unix(socket_path: &Path, opts: &ConnectOptions) -> Result<Self, ClientError> {
        #[cfg(unix)]
        {
            use std::os::unix::net::UnixStream;
            let stream = UnixStream::connect(socket_path)?;
            if let Some(timeout) = opts.read_timeout {
                stream.set_read_timeout(Some(timeout))?;
            }
            if let Some(timeout) = opts.write_timeout {
                stream.set_write_timeout(Some(timeout))?;
            }
            let writer_stream = stream.try_clone()?;
            Self::from_stream(Box::new(stream), Box::new(writer_stream), opts)
        }
        #[cfg(not(unix))]
        {
            let _ = (socket_path, opts);
            Err(ClientError::UnsupportedPlatform(
                "local Unix socket transport requires Unix".to_string(),
            ))
        }
    }

    /// Connects to the `ptyd-v{PROTOCOL}.sock` socket inside `dir`.
    pub fn connect_dir(dir: &Path, opts: &ConnectOptions) -> Result<Self, ClientError> {
        let socket_path = dir.join(socket_name(opts.protocol));
        Self::connect_unix(&socket_path, opts)
    }

    /// Wraps an arbitrary reader/writer pair and performs the
    /// [`Request::HelloPeer`] handshake.
    pub fn from_stream(
        reader: Box<dyn Read + Send>,
        writer: Box<dyn Write + Send>,
        opts: &ConnectOptions,
    ) -> Result<Self, ClientError> {
        let mut client = Self {
            reader: BufReader::new(reader),
            writer,
            next_id: 1,
            hello: Hello {
                protocol: 0,
                build: String::new(),
                pid: 0,
                sessions: 0,
                role: None,
                granted_capabilities: None,
            },
            role: opts.role,
            granted_capabilities: CapabilityFlags::NONE,
            buffered_events: VecDeque::new(),
        };

        let id = client.alloc_id();
        let env = Envelope::<Value, Value> {
            id,
            request: Request::HelloPeer {
                protocol: opts.protocol,
                build: opts.build.clone(),
                role: opts.role,
                capabilities: Some(opts.capabilities),
            },
        };
        proto::write_frame(&mut client.writer, &env, b"")?;

        let Some((frame, _payload)) = client.read_wire_frame()? else {
            return Err(ClientError::Handshake(
                "daemon closed connection before replying to HelloPeer".to_string(),
            ));
        };
        match frame {
            HostFrame::Reply {
                id: reply_id,
                ok: Some(val),
                error: None,
            } if reply_id == id => {
                let hello: Hello = serde_json::from_value(val).map_err(|err| {
                    ClientError::Handshake(format!("malformed HelloPeer reply: {err}"))
                })?;
                if hello.protocol != opts.protocol {
                    return Err(ClientError::Handshake(format!(
                        "daemon speaks protocol {}, expected {}",
                        hello.protocol, opts.protocol
                    )));
                }
                client.role = hello.role.unwrap_or(opts.role);
                client.granted_capabilities = hello
                    .granted_capabilities
                    .unwrap_or_else(|| CapabilityFlags::for_role(client.role));
                client.hello = hello;
                Ok(client)
            }
            HostFrame::Reply {
                error: Some(err), ..
            } => Err(ClientError::Handshake(err)),
            other => Err(ClientError::Handshake(format!(
                "unexpected handshake frame: {other:?}"
            ))),
        }
    }

    /// Returns the [`Hello`] metadata returned by the daemon.
    pub fn hello(&self) -> &Hello {
        &self.hello
    }

    /// Returns the active [`ClientRole`] assigned by the daemon.
    pub fn role(&self) -> ClientRole {
        self.role
    }

    /// Returns the [`CapabilityFlags`] granted by the daemon.
    pub fn granted_capabilities(&self) -> CapabilityFlags {
        self.granted_capabilities
    }

    /// Sends a request and waits for its matching [`HostFrame::Reply`].
    ///
    /// Any asynchronous frames (`Output`, `End`, `Loss`, `Notice`, `Exit`)
    /// received while awaiting the reply are buffered and returned by
    /// subsequent [`PtydClient::read_frame`] calls in FIFO order.
    pub fn call(&mut self, request: Request, payload: &[u8]) -> Result<Value, ClientError> {
        let id = self.alloc_id();
        let env = Envelope { id, request };
        proto::write_frame(&mut self.writer, &env, payload)?;
        loop {
            let Some((frame, frame_payload)) = self.read_wire_frame()? else {
                return Err(ClientError::Protocol(
                    "connection closed while awaiting reply".to_string(),
                ));
            };
            match frame {
                HostFrame::Reply {
                    id: reply_id,
                    ok,
                    error,
                } if reply_id == id => {
                    if let Some(err) = error {
                        return Err(ClientError::Rejected(err));
                    }
                    return Ok(ok.unwrap_or(Value::Null));
                }
                other => {
                    self.buffered_events.push_back((other, frame_payload));
                }
            }
        }
    }

    /// Reads the next [`HostFrame`] and raw payload, draining any events
    /// buffered during earlier [`PtydClient::call`] round-trips first.
    pub fn read_frame(&mut self) -> Result<Option<(HostFrame, Vec<u8>)>, ClientError> {
        if let Some(buffered) = self.buffered_events.pop_front() {
            return Ok(Some(buffered));
        }
        self.read_wire_frame()
    }

    /// Lists live terminal sessions held by the daemon.
    pub fn list_sessions(&mut self) -> Result<Vec<SessionSummary>, ClientError> {
        let val = self.call(Request::List, b"")?;
        serde_json::from_value(val)
            .map_err(|err| ClientError::Protocol(format!("decode session list: {err}")))
    }

    /// Attaches to `session` (non-resizing for [`ClientRole::Observer`]).
    pub fn attach(&mut self, session: &str, rows: u16, cols: u16) -> Result<Value, ClientError> {
        self.call(
            Request::Attach {
                session: session.to_owned(),
                rows,
                cols,
            },
            b"",
        )
    }

    /// Detaches from `session` (controller only).
    pub fn detach(&mut self, session: &str) -> Result<bool, ClientError> {
        let val = self.call(
            Request::Detach {
                session: session.to_owned(),
            },
            b"",
        )?;
        serde_json::from_value(val)
            .map_err(|err| ClientError::Protocol(format!("decode detach reply: {err}")))
    }

    /// Reads the newest `max_bytes` of `session`'s saved transcript.
    pub fn transcript(
        &mut self,
        session: &str,
        max_bytes: usize,
        redact: bool,
        run_id: Option<String>,
    ) -> Result<Value, ClientError> {
        self.call(
            Request::Transcript {
                session: session.to_owned(),
                max_bytes,
                redact,
                run_id,
            },
            b"",
        )
    }

    /// Queries the telemetry snapshot for `session`.
    pub fn telemetry(&mut self, session: &str) -> Result<Value, ClientError> {
        self.call(
            Request::Telemetry {
                session: session.to_owned(),
            },
            b"",
        )
    }

    /// Queries runtime context for `session`.
    pub fn context(&mut self, session: &str) -> Result<Value, ClientError> {
        self.call(
            Request::Context {
                session: session.to_owned(),
            },
            b"",
        )
    }

    /// Writes raw input bytes to `session` (controller only).
    pub fn write_input(&mut self, session: &str, data: &[u8]) -> Result<(), ClientError> {
        self.call(
            Request::Write {
                session: session.to_owned(),
            },
            data,
        )?;
        Ok(())
    }

    /// Resizes `session` to `(rows, cols)` (controller only).
    pub fn resize(&mut self, session: &str, rows: u16, cols: u16) -> Result<(), ClientError> {
        self.call(
            Request::Resize {
                session: session.to_owned(),
                rows,
                cols,
            },
            b"",
        )?;
        Ok(())
    }

    /// Acknowledges painted output bytes for `session` (controller only).
    pub fn ack(&mut self, session: &str, bytes: usize) -> Result<(), ClientError> {
        self.call(
            Request::Ack {
                session: session.to_owned(),
                bytes,
            },
            b"",
        )?;
        Ok(())
    }

    /// Spawns a new session with a JSON spawn payload (controller only).
    pub fn spawn(&mut self, request: Value) -> Result<Value, ClientError> {
        self.call(Request::Spawn { request }, b"")
    }

    /// Terminates `session` (controller only).
    pub fn kill(&mut self, session: &str) -> Result<(), ClientError> {
        self.call(
            Request::Kill {
                session: session.to_owned(),
            },
            b"",
        )?;
        Ok(())
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    fn read_wire_frame(&mut self) -> Result<Option<(HostFrame, Vec<u8>)>, ClientError> {
        let Some((header, payload)) = proto::read_frame(&mut self.reader)? else {
            return Ok(None);
        };
        let frame: HostFrame = proto::decode(&header)
            .map_err(|err| ClientError::Protocol(format!("decode host frame: {err}")))?;
        Ok(Some((frame, payload)))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::net::UnixStream;
    use std::thread;

    fn mock_peer_pair() -> (UnixStream, UnixStream) {
        UnixStream::pair().expect("unix stream pair")
    }

    #[test]
    fn observer_handshake_and_buffered_output_events_work() {
        let (client_sock, mut server_sock) = mock_peer_pair();
        let server = thread::spawn(move || {
            let (hdr, _) = proto::read_frame(&mut server_sock).unwrap().unwrap();
            let env: Envelope = proto::decode(&hdr).unwrap();
            assert_eq!(
                env.request,
                Request::HelloPeer {
                    protocol: PROTOCOL,
                    build: ConnectOptions::observer().build,
                    role: ClientRole::Observer,
                    capabilities: Some(CapabilityFlags::READ_ONLY),
                }
            );
            proto::write_frame(
                &mut server_sock,
                &HostFrame::<Value, Value, Value>::Reply {
                    id: env.id,
                    ok: Some(
                        serde_json::to_value(Hello {
                            protocol: PROTOCOL,
                            build: "test-host".into(),
                            pid: 42,
                            sessions: 1,
                            role: Some(ClientRole::Observer),
                            granted_capabilities: Some(CapabilityFlags::READ_ONLY),
                        })
                        .unwrap(),
                    ),
                    error: None,
                },
                b"",
            )
            .unwrap();

            // Receive Attach request, send replay Output BEFORE Reply.
            let (hdr, _) = proto::read_frame(&mut server_sock).unwrap().unwrap();
            let attach_env: Envelope = proto::decode(&hdr).unwrap();
            assert!(matches!(attach_env.request, Request::Attach { .. }));
            proto::write_frame(
                &mut server_sock,
                &HostFrame::<Value, Value, Value>::Output {
                    session: "term-1".into(),
                },
                b"hello from pty",
            )
            .unwrap();
            proto::write_frame(
                &mut server_sock,
                &HostFrame::<Value, Value, Value>::Reply {
                    id: attach_env.id,
                    ok: Some(serde_json::json!({"id": "term-1"})),
                    error: None,
                },
                b"",
            )
            .unwrap();
        });

        let writer = client_sock.try_clone().unwrap();
        let mut client = PtydClient::from_stream(
            Box::new(client_sock),
            Box::new(writer),
            &ConnectOptions::observer(),
        )
        .unwrap();
        assert_eq!(client.role(), ClientRole::Observer);
        assert_eq!(client.granted_capabilities(), CapabilityFlags::READ_ONLY);
        assert_eq!(client.hello().pid, 42);

        let reply = client.attach("term-1", 24, 80).unwrap();
        assert_eq!(reply["id"], "term-1");

        // The Output frame that arrived before the Attach reply must be preserved.
        let (frame, payload) = client.read_frame().unwrap().unwrap();
        assert_eq!(
            frame,
            HostFrame::Output {
                session: "term-1".into()
            }
        );
        assert_eq!(payload, b"hello from pty");
        server.join().unwrap();
    }

    #[test]
    fn controller_handshake_and_rejection_errors_propagate() {
        let (client_sock, mut server_sock) = mock_peer_pair();
        let server = thread::spawn(move || {
            let (hdr, _) = proto::read_frame(&mut server_sock).unwrap().unwrap();
            let env: Envelope = proto::decode(&hdr).unwrap();
            assert!(matches!(
                env.request,
                Request::HelloPeer {
                    role: ClientRole::Controller,
                    ..
                }
            ));
            proto::write_frame(
                &mut server_sock,
                &HostFrame::<Value, Value, Value>::Reply {
                    id: env.id,
                    ok: Some(
                        serde_json::to_value(Hello {
                            protocol: PROTOCOL,
                            build: "test-host".into(),
                            pid: 99,
                            sessions: 0,
                            role: Some(ClientRole::Controller),
                            granted_capabilities: Some(CapabilityFlags::CONTROLLER_ALL),
                        })
                        .unwrap(),
                    ),
                    error: None,
                },
                b"",
            )
            .unwrap();

            let (hdr, _) = proto::read_frame(&mut server_sock).unwrap().unwrap();
            let req: Envelope = proto::decode(&hdr).unwrap();
            proto::write_frame(
                &mut server_sock,
                &HostFrame::<Value, Value, Value>::Reply {
                    id: req.id,
                    ok: None,
                    error: Some("denied".into()),
                },
                b"",
            )
            .unwrap();
        });

        let writer = client_sock.try_clone().unwrap();
        let mut client = PtydClient::from_stream(
            Box::new(client_sock),
            Box::new(writer),
            &ConnectOptions::controller(),
        )
        .unwrap();
        assert_eq!(client.role(), ClientRole::Controller);
        assert_eq!(
            client.granted_capabilities(),
            CapabilityFlags::CONTROLLER_ALL
        );

        let err = client.kill("missing").unwrap_err();
        assert!(matches!(err, ClientError::Rejected(msg) if msg == "denied"));
        server.join().unwrap();
    }
}
