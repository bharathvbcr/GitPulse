//! Reusable interactive PTY client library for `waylode-ptyd`.
//!
//! Built on [`waylode_ptyd_proto`] with zero Tauri, GUI, or async runtime
//! dependencies. Supports both local Unix sockets and remote SSH exec pipes
//! (`ssh -T <host> waylode-ptyd connect ...`) with identical protocol
//! negotiation, session listing, raw-mode TTY attachment, `SIGWINCH` resize
//! forwarding, and clean detach sequences.

#![deny(missing_docs)]

pub mod detach;
pub mod tty;

use detach::{DetachDetector, DEFAULT_DETACH_PREFIX};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tty::{detect_tty_size, RawModeGuard, TtySize, WinchWatcher};
use waylode_ptyd_proto::{
    self as proto, CapabilityFlags, ClientRole, Envelope, Hello, HostFrame, Request,
    MIN_SUPPORTED_PROTOCOL, PROTOCOL,
};

/// Errors returned by [`PtydClient`].
#[derive(Debug)]
pub enum ClientError {
    /// Underlying I/O failure.
    Io(io::Error),
    /// Wire framing or JSON decode failure.
    Protocol(String),
    /// The remote `waylode-ptyd` daemon rejected a request.
    Rejected(String),
    /// Handshake failed or protocol version incompatible.
    Handshake(String),
    /// Failed to spawn the `ssh` transport subprocess.
    SshSpawn(String),
    /// Local Unix sockets are not supported on this platform.
    UnsupportedPlatform(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "I/O error: {e}"),
            Self::Protocol(msg) => write!(f, "protocol error: {msg}"),
            Self::Rejected(msg) => write!(f, "daemon rejected request: {msg}"),
            Self::Handshake(msg) => write!(f, "handshake failed: {msg}"),
            Self::SshSpawn(msg) => write!(f, "failed to launch ssh transport: {msg}"),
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

/// SSH target configuration for remote `waylode-ptyd connect` pipes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshTarget {
    /// SSH destination (`user@host`, `~/.ssh/config` alias, or hostname).
    pub host: String,
    /// Optional remote `waylode-ptyd` binary path hint.
    pub ptyd_path: Option<String>,
    /// Optional extra arguments passed to `ssh` before the destination.
    pub ssh_args: Vec<String>,
}

impl SshTarget {
    /// Creates an [`SshTarget`] for `host` with default probe paths.
    pub fn new(host: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            ptyd_path: None,
            ssh_args: Vec::new(),
        }
    }
}

/// Transport endpoint for connecting to `waylode-ptyd`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// Local Unix domain socket path (e.g. `.../pty-host/ptyd-v6.sock`).
    LocalSocket(PathBuf),
    /// Remote `waylode-ptyd connect` over an `ssh -T` exec pipe.
    Ssh(SshTarget),
}

/// Handshake options for [`PtydClient::connect`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectOptions {
    /// Connection role (`Controller` for interactive attach, `Observer` for read-only).
    pub role: ClientRole,
    /// Capability mask requested during `HelloPeer` and advertised to `waylode-ptyd connect`.
    pub capabilities: CapabilityFlags,
    /// Client build string advertised in `HelloPeer`.
    pub build: String,
    /// Minimum protocol version accepted by this client.
    pub min_protocol: u32,
    /// Maximum protocol version spoken by this client.
    pub max_protocol: u32,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        Self {
            role: ClientRole::Controller,
            capabilities: CapabilityFlags::CONTROLLER_ALL,
            build: format!("waylode-ptyd-client-{}", env!("CARGO_PKG_VERSION")),
            min_protocol: MIN_SUPPORTED_PROTOCOL,
            max_protocol: PROTOCOL,
        }
    }
}

impl ConnectOptions {
    /// Options for a read-only observer client.
    pub fn read_only() -> Self {
        Self {
            role: ClientRole::Observer,
            capabilities: CapabilityFlags::READ_ONLY,
            ..Self::default()
        }
    }
}

/// Summary of a live `waylode-ptyd` terminal session returned by [`PtydClient::list_sessions`].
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
}

/// Options governing [`PtydClient::attach_interactive`] and [`PtydClient::attach_with_io`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachOptions {
    /// Detach escape prefix byte (default: `Ctrl-]` / `0x1d`).
    pub detach_prefix: u8,
    /// When true, stdin keystrokes and `SIGWINCH` resizes are not forwarded.
    pub read_only: bool,
    /// Explicit initial terminal size (defaults to [`detect_tty_size`]).
    pub initial_size: Option<TtySize>,
}

impl Default for AttachOptions {
    fn default() -> Self {
        Self {
            detach_prefix: DEFAULT_DETACH_PREFIX,
            read_only: false,
            initial_size: None,
        }
    }
}

/// Reason an interactive attach loop terminated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachOutcome {
    /// User pressed the detach escape sequence (`Ctrl-] d` / `Ctrl-] .`).
    Detached,
    /// The remote PTY session ended (`End` or `Exit` frame).
    SessionEnded,
    /// The underlying socket or SSH pipe closed.
    ConnectionClosed,
}

/// Probes `dir` for the highest supported `ptyd-v{N}.sock` socket in
/// `MIN_SUPPORTED_PROTOCOL..=PROTOCOL`.
pub fn discover_local_socket(dir: &Path) -> Option<PathBuf> {
    for proto_ver in (MIN_SUPPORTED_PROTOCOL..=PROTOCOL).rev() {
        let candidate = dir.join(format!("ptyd-v{proto_ver}.sock"));
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

/// Interactive client for local or remote `waylode-ptyd` daemons.
pub struct PtydClient {
    reader: BufReader<Box<dyn Read + Send>>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    child: Option<Child>,
    next_id: u64,
    hello: Hello,
    negotiated_protocol: u32,
    granted_capabilities: CapabilityFlags,
    role: ClientRole,
}

impl PtydClient {
    /// Connects to either a local Unix socket or a remote SSH `waylode-ptyd connect` pipe.
    pub fn connect(endpoint: &Endpoint, opts: &ConnectOptions) -> Result<Self, ClientError> {
        match endpoint {
            Endpoint::LocalSocket(path) => Self::connect_local(path, opts),
            Endpoint::Ssh(target) => Self::connect_ssh(target, opts),
        }
    }

    /// Connects to a local `waylode-ptyd` Unix socket.
    pub fn connect_local(socket_path: &Path, opts: &ConnectOptions) -> Result<Self, ClientError> {
        #[cfg(unix)]
        {
            use std::os::unix::net::UnixStream;
            let stream = UnixStream::connect(socket_path)?;
            let writer_stream = stream.try_clone()?;
            Self::from_stream(Box::new(stream), Box::new(writer_stream), None, opts)
        }
        #[cfg(not(unix))]
        {
            let _ = (socket_path, opts);
            Err(ClientError::UnsupportedPlatform(
                "local Unix socket transport requires Unix".to_string(),
            ))
        }
    }

    /// Connects to a remote `waylode-ptyd` daemon over `ssh -T <host> waylode-ptyd connect ...`.
    // Standalone client crate has no dependency on `waylode_lib::procguard`.
    #[allow(clippy::disallowed_methods)]
    pub fn connect_ssh(target: &SshTarget, opts: &ConnectOptions) -> Result<Self, ClientError> {
        let remote_cmd = proto::exec_probe_command_for_capabilities(
            opts.role,
            Some(opts.capabilities),
            target.ptyd_path.as_deref(),
        )
        .map_err(ClientError::SshSpawn)?;

        let mut cmd = Command::new("ssh");
        cmd.arg("-T");
        for arg in &target.ssh_args {
            cmd.arg(arg);
        }
        cmd.arg(&target.host).arg(&remote_cmd);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());

        let mut child = cmd
            .spawn()
            .map_err(|e| ClientError::SshSpawn(format!("spawn ssh {}: {e}", target.host)))?;
        let child_stdout = child
            .stdout
            .take()
            .ok_or_else(|| ClientError::SshSpawn("ssh stdout pipe unavailable".to_string()))?;
        let child_stdin = child
            .stdin
            .take()
            .ok_or_else(|| ClientError::SshSpawn("ssh stdin pipe unavailable".to_string()))?;

        Self::from_stream(
            Box::new(child_stdout),
            Box::new(child_stdin),
            Some(child),
            opts,
        )
    }

    /// Wraps an arbitrary reader/writer pair and performs the `HelloPeer`
    /// protocol & capability negotiation handshake.
    pub fn from_stream(
        reader: Box<dyn Read + Send>,
        writer: Box<dyn Write + Send>,
        child: Option<Child>,
        opts: &ConnectOptions,
    ) -> Result<Self, ClientError> {
        let mut client = Self {
            reader: BufReader::new(reader),
            writer: Arc::new(Mutex::new(writer)),
            child,
            next_id: 1,
            hello: Hello {
                protocol: 0,
                build: String::new(),
                pid: 0,
                sessions: 0,
                negotiated_protocol: None,
                granted_capabilities: None,
            },
            negotiated_protocol: 0,
            granted_capabilities: CapabilityFlags::NONE,
            role: opts.role,
        };

        let id = client.alloc_id();
        let env = Envelope::<Value, Value> {
            id,
            request: Request::HelloPeer {
                protocol: opts.max_protocol,
                build: opts.build.clone(),
                role: opts.role,
                min_protocol: Some(opts.min_protocol),
                max_protocol: Some(opts.max_protocol),
                capabilities: Some(opts.capabilities),
            },
        };
        client.send_frame(&env, b"")?;

        // Read first reply, tolerating leading SSH MOTD banner lines before binary framing.
        let (frame, _payload) = client.read_first_host_frame()?;
        match frame {
            HostFrame::Reply {
                id: reply_id,
                ok: Some(val),
                error: None,
            } if reply_id == id => {
                let hello: Hello = serde_json::from_value(val).map_err(|e| {
                    ClientError::Handshake(format!("malformed HelloPeer reply: {e}"))
                })?;
                let negotiated = hello.negotiated_protocol.unwrap_or(hello.protocol);
                if negotiated < opts.min_protocol || negotiated > opts.max_protocol {
                    return Err(ClientError::Handshake(format!(
                        "daemon protocol {negotiated} outside supported range {}..={}",
                        opts.min_protocol, opts.max_protocol
                    )));
                }
                let granted = hello
                    .granted_capabilities
                    .unwrap_or_else(|| CapabilityFlags::for_role(opts.role));
                client.negotiated_protocol = negotiated;
                client.granted_capabilities = granted;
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

    /// Returns the negotiated wire protocol version.
    pub fn negotiated_protocol(&self) -> u32 {
        self.negotiated_protocol
    }

    /// Returns the capability mask granted by the daemon.
    pub fn granted_capabilities(&self) -> CapabilityFlags {
        self.granted_capabilities
    }

    /// Lists live terminal sessions held by the daemon.
    pub fn list_sessions(&mut self) -> Result<Vec<SessionSummary>, ClientError> {
        let val = self.call(Request::List, b"")?;
        serde_json::from_value(val)
            .map_err(|e| ClientError::Protocol(format!("decode session list: {e}")))
    }

    /// Sends a single request and waits for its matching [`HostFrame::Reply`],
    /// discarding any unrelated asynchronous event frames while waiting.
    pub fn call(&mut self, request: Request, payload: &[u8]) -> Result<Value, ClientError> {
        let id = self.alloc_id();
        let env = Envelope { id, request };
        self.send_frame(&env, payload)?;
        loop {
            let Some((frame, _)) = self.read_host_frame()? else {
                return Err(ClientError::Protocol(
                    "connection closed while awaiting reply".to_string(),
                ));
            };
            if let HostFrame::Reply {
                id: reply_id,
                ok,
                error,
            } = frame
            {
                if reply_id == id {
                    if let Some(err) = error {
                        return Err(ClientError::Rejected(err));
                    }
                    return Ok(ok.unwrap_or(Value::Null));
                }
            }
        }
    }

    /// Attaches interactively to `session` using the process's real stdin/stdout,
    /// entering raw terminal mode and forwarding `SIGWINCH` resizes.
    ///
    /// Terminal state is unconditionally restored when this method returns.
    pub fn attach_interactive(
        &mut self,
        session: &str,
        opts: &AttachOptions,
    ) -> Result<AttachOutcome, ClientError> {
        let _raw_guard = RawModeGuard::enter()?;
        let winch = WinchWatcher::install();
        let size = opts.initial_size.unwrap_or_else(detect_tty_size);
        let attach_opts = AttachOptions {
            initial_size: Some(size),
            ..opts.clone()
        };

        #[cfg(unix)]
        {
            self.attach_unix_tty(session, &attach_opts, &winch)
        }
        #[cfg(not(unix))]
        {
            self.attach_with_io(
                session,
                &attach_opts,
                io::stdin(),
                io::stdout(),
                Some(&winch),
            )
        }
    }

    #[cfg(unix)]
    fn attach_unix_tty(
        &mut self,
        session: &str,
        opts: &AttachOptions,
        winch: &WinchWatcher,
    ) -> Result<AttachOutcome, ClientError> {
        let size = opts.initial_size.unwrap_or_else(detect_tty_size);
        let can_write = !opts.read_only && self.granted_capabilities.can_write_input();
        let can_resize = !opts.read_only && self.granted_capabilities.has_full_control();
        let send_ack =
            self.role == ClientRole::Controller && self.granted_capabilities.has_full_control();

        let attach_id = self.alloc_id();
        self.send_frame(
            &Envelope {
                id: attach_id,
                request: Request::Attach {
                    session: session.to_string(),
                    rows: size.rows,
                    cols: size.cols,
                },
            },
            b"",
        )?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_for_input = stop.clone();
        let detached = Arc::new(AtomicBool::new(false));
        let detached_for_input = detached.clone();
        let writer = self.writer.clone();
        let session_owned = session.to_string();
        let detach_prefix = opts.detach_prefix;
        let next_id = Arc::new(std::sync::atomic::AtomicU64::new(self.next_id));
        let next_id_for_input = next_id.clone();

        std::thread::scope(|scope| {
            let input_handle = scope.spawn(move || -> Result<(), ClientError> {
                let mut detector = DetachDetector::new(detach_prefix);
                let mut buf = [0u8; 4096];
                while !stop_for_input.load(Ordering::Acquire) {
                    if can_resize {
                        if let Some(new_size) = winch.take_resized() {
                            let id = next_id_for_input.fetch_add(1, Ordering::AcqRel);
                            let env = Envelope::<Value, Value> {
                                id,
                                request: Request::Resize {
                                    session: session_owned.clone(),
                                    rows: new_size.rows,
                                    cols: new_size.cols,
                                },
                            };
                            let mut w = writer.lock().unwrap_or_else(|e| e.into_inner());
                            let _ = proto::write_frame(&mut *w, &env, b"");
                        }
                    }

                    let mut pfd = libc::pollfd {
                        fd: libc::STDIN_FILENO,
                        events: libc::POLLIN,
                        revents: 0,
                    };
                    // SAFETY: `poll` on a single valid `pollfd` with 50ms timeout.
                    let rc = unsafe { libc::poll(&mut pfd, 1, 50) };
                    if rc < 0 {
                        let err = io::Error::last_os_error();
                        if err.kind() == io::ErrorKind::Interrupted {
                            continue;
                        }
                        break;
                    }
                    if rc == 0 || (pfd.revents & (libc::POLLIN | libc::POLLHUP)) == 0 {
                        continue;
                    }
                    // SAFETY: `read` into `buf` from `STDIN_FILENO`.
                    let n = unsafe {
                        libc::read(
                            libc::STDIN_FILENO,
                            buf.as_mut_ptr().cast::<libc::c_void>(),
                            buf.len(),
                        )
                    };
                    if n <= 0 {
                        break;
                    }
                    let feed = detector.feed(&buf[..n as usize]);
                    if can_write && !feed.forward.is_empty() {
                        let id = next_id_for_input.fetch_add(1, Ordering::AcqRel);
                        let env = Envelope::<Value, Value> {
                            id,
                            request: Request::Write {
                                session: session_owned.clone(),
                                flags: 0,
                            },
                        };
                        let mut w = writer.lock().unwrap_or_else(|e| e.into_inner());
                        proto::write_frame(&mut *w, &env, &feed.forward)?;
                    }
                    if feed.detached {
                        detached_for_input.store(true, Ordering::Release);
                        stop_for_input.store(true, Ordering::Release);
                        let id = next_id_for_input.fetch_add(1, Ordering::AcqRel);
                        let env = Envelope::<Value, Value> {
                            id,
                            request: Request::Detach {
                                session: session_owned.clone(),
                            },
                        };
                        let mut w = writer.lock().unwrap_or_else(|e| e.into_inner());
                        let _ = proto::write_frame(&mut *w, &env, b"");
                        break;
                    }
                }
                Ok(())
            });

            let mut stdout = io::stdout();
            let outcome = self.pump_output_loop(
                session,
                attach_id,
                send_ack,
                &stop,
                &detached,
                &next_id,
                &mut stdout,
            );
            stop.store(true, Ordering::Release);
            let _ = input_handle.join();
            self.next_id = next_id.load(Ordering::Acquire);
            outcome
        })
    }

    /// Runs the interactive attach loop over arbitrary `stdin_reader` and
    /// `stdout_writer` streams (used on non-Unix platforms and in unit/integration tests).
    pub fn attach_with_io<R, W>(
        &mut self,
        session: &str,
        opts: &AttachOptions,
        mut stdin_reader: R,
        mut stdout_writer: W,
        winch: Option<&WinchWatcher>,
    ) -> Result<AttachOutcome, ClientError>
    where
        R: Read + Send,
        W: Write,
    {
        let size = opts.initial_size.unwrap_or_else(detect_tty_size);
        let can_write = !opts.read_only && self.granted_capabilities.can_write_input();
        let can_resize = !opts.read_only && self.granted_capabilities.has_full_control();
        let send_ack =
            self.role == ClientRole::Controller && self.granted_capabilities.has_full_control();

        let attach_id = self.alloc_id();
        self.send_frame(
            &Envelope {
                id: attach_id,
                request: Request::Attach {
                    session: session.to_string(),
                    rows: size.rows,
                    cols: size.cols,
                },
            },
            b"",
        )?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_for_input = stop.clone();
        let detached = Arc::new(AtomicBool::new(false));
        let detached_for_input = detached.clone();
        let writer = self.writer.clone();
        let session_owned = session.to_string();
        let detach_prefix = opts.detach_prefix;
        let next_id = Arc::new(std::sync::atomic::AtomicU64::new(self.next_id));
        let next_id_for_input = next_id.clone();

        std::thread::scope(|scope| {
            let input_handle = scope.spawn(move || -> Result<(), ClientError> {
                let mut detector = DetachDetector::new(detach_prefix);
                let mut buf = [0u8; 4096];
                while !stop_for_input.load(Ordering::Acquire) {
                    if can_resize {
                        if let Some(new_size) = winch.and_then(WinchWatcher::take_resized) {
                            let id = next_id_for_input.fetch_add(1, Ordering::AcqRel);
                            let env = Envelope::<Value, Value> {
                                id,
                                request: Request::Resize {
                                    session: session_owned.clone(),
                                    rows: new_size.rows,
                                    cols: new_size.cols,
                                },
                            };
                            let mut w = writer.lock().unwrap_or_else(|e| e.into_inner());
                            let _ = proto::write_frame(&mut *w, &env, b"");
                        }
                    }
                    match stdin_reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            let feed = detector.feed(&buf[..n]);
                            if can_write && !feed.forward.is_empty() {
                                let id = next_id_for_input.fetch_add(1, Ordering::AcqRel);
                                let env = Envelope::<Value, Value> {
                                    id,
                                    request: Request::Write {
                                        session: session_owned.clone(),
                                        flags: 0,
                                    },
                                };
                                let mut w = writer.lock().unwrap_or_else(|e| e.into_inner());
                                proto::write_frame(&mut *w, &env, &feed.forward)?;
                            }
                            if feed.detached {
                                detached_for_input.store(true, Ordering::Release);
                                stop_for_input.store(true, Ordering::Release);
                                let id = next_id_for_input.fetch_add(1, Ordering::AcqRel);
                                let env = Envelope::<Value, Value> {
                                    id,
                                    request: Request::Detach {
                                        session: session_owned.clone(),
                                    },
                                };
                                let mut w = writer.lock().unwrap_or_else(|e| e.into_inner());
                                let _ = proto::write_frame(&mut *w, &env, b"");
                                break;
                            }
                        }
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                Ok(())
            });

            let outcome = self.pump_output_loop(
                session,
                attach_id,
                send_ack,
                &stop,
                &detached,
                &next_id,
                &mut stdout_writer,
            );
            stop.store(true, Ordering::Release);
            let _ = input_handle.join();
            self.next_id = next_id.load(Ordering::Acquire);
            outcome
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn pump_output_loop<W: Write>(
        &mut self,
        session: &str,
        attach_id: u64,
        send_ack: bool,
        stop: &AtomicBool,
        detached: &AtomicBool,
        next_id: &std::sync::atomic::AtomicU64,
        stdout: &mut W,
    ) -> Result<AttachOutcome, ClientError> {
        loop {
            if detached.load(Ordering::Acquire) {
                return Ok(AttachOutcome::Detached);
            }
            let Some((frame, payload)) = self.read_host_frame()? else {
                return Ok(if detached.load(Ordering::Acquire) {
                    AttachOutcome::Detached
                } else {
                    AttachOutcome::ConnectionClosed
                });
            };
            match frame {
                HostFrame::Reply {
                    id,
                    error: Some(err),
                    ..
                } if id == attach_id => {
                    return Err(ClientError::Rejected(err));
                }
                HostFrame::Output { session: s } if s == session => {
                    if !payload.is_empty() {
                        stdout.write_all(&payload)?;
                        stdout.flush()?;
                        if send_ack {
                            let id = next_id.fetch_add(1, Ordering::AcqRel);
                            let ack = Envelope::<Value, Value> {
                                id,
                                request: Request::Ack {
                                    session: session.to_string(),
                                    bytes: payload.len(),
                                },
                            };
                            let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
                            let _ = proto::write_frame(&mut *w, &ack, b"");
                        }
                    }
                }
                HostFrame::End { session: s } if s == session => {
                    stop.store(true, Ordering::Release);
                    return Ok(AttachOutcome::SessionEnded);
                }
                HostFrame::Exit { ended } => {
                    let matches = ended
                        .pointer("/payload/id")
                        .and_then(Value::as_str)
                        .is_some_and(|id| id == session);
                    if matches {
                        stop.store(true, Ordering::Release);
                        return Ok(AttachOutcome::SessionEnded);
                    }
                }
                _ => {
                    if detached.load(Ordering::Acquire) {
                        return Ok(AttachOutcome::Detached);
                    }
                }
            }
        }
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    fn send_frame(&self, env: &Envelope, payload: &[u8]) -> Result<(), ClientError> {
        let mut w = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        proto::write_frame(&mut *w, env, payload)?;
        Ok(())
    }

    fn read_first_host_frame(&mut self) -> Result<(HostFrame, Vec<u8>), ClientError> {
        let mut skipped_bytes = 0usize;
        let mut skipped_lines = 0usize;
        let mut line_buf = Vec::new();

        loop {
            let available = self.reader.fill_buf()?;
            if available.is_empty() {
                return Err(ClientError::Handshake(
                    "daemon closed connection before replying to HelloPeer".to_string(),
                ));
            }
            if available[0] == 0x00 {
                let Some((header, payload)) = proto::read_frame(&mut self.reader)? else {
                    return Err(ClientError::Handshake(
                        "unexpected EOF reading HelloPeer reply".to_string(),
                    ));
                };
                let frame: HostFrame = proto::decode(&header)
                    .map_err(|e| ClientError::Protocol(format!("decode host frame: {e}")))?;
                return Ok((frame, payload));
            }
            // Skip any leading SSH MOTD banner line before the binary stream starts.
            line_buf.clear();
            let n = self.reader.read_until(b'\n', &mut line_buf)?;
            if n == 0 {
                return Err(ClientError::Handshake(
                    "EOF while skipping SSH banner before HelloPeer reply".to_string(),
                ));
            }
            skipped_bytes = skipped_bytes.saturating_add(n);
            skipped_lines = skipped_lines.saturating_add(1);
            if skipped_lines > proto::MAX_MOTD_SKIP_LINES
                || skipped_bytes >= proto::MAX_MOTD_SKIP_BYTES
            {
                return Err(ClientError::Handshake(
                    "SSH banner exceeded MOTD skip limit without a waylode-ptyd frame".to_string(),
                ));
            }
        }
    }

    fn read_host_frame(&mut self) -> Result<Option<(HostFrame, Vec<u8>)>, ClientError> {
        let Some((header, payload)) = proto::read_frame(&mut self.reader)? else {
            return Ok(None);
        };
        let frame: HostFrame = proto::decode(&header)
            .map_err(|e| ClientError::Protocol(format!("decode host frame: {e}")))?;
        Ok(Some((frame, payload)))
    }
}

impl Drop for PtydClient {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[cfg(unix)]
    #[test]
    fn client_negotiates_lists_and_attaches_with_clean_detach_over_unix_stream() {
        use std::os::unix::net::UnixStream;

        let (client_sock, mut daemon_sock) = UnixStream::pair().unwrap();
        let daemon = std::thread::spawn(move || {
            let mut reader = BufReader::new(daemon_sock.try_clone().unwrap());
            let mut saw_write = Vec::new();
            let mut saw_detach = false;
            while let Some((hdr, payload)) = proto::read_frame(&mut reader).unwrap() {
                let env: Envelope = proto::decode(&hdr).unwrap();
                match env.request {
                    Request::HelloPeer {
                        min_protocol,
                        max_protocol,
                        capabilities,
                        ..
                    } => {
                        assert_eq!(min_protocol, Some(MIN_SUPPORTED_PROTOCOL));
                        assert_eq!(max_protocol, Some(PROTOCOL));
                        assert_eq!(capabilities, Some(CapabilityFlags::CONTROLLER_ALL));
                        let reply = HostFrame::<Value, Value, Value>::Reply {
                            id: env.id,
                            ok: Some(
                                serde_json::to_value(Hello {
                                    protocol: PROTOCOL,
                                    build: "test-host".into(),
                                    pid: 99,
                                    sessions: 1,
                                    negotiated_protocol: Some(PROTOCOL),
                                    granted_capabilities: Some(CapabilityFlags::CONTROLLER_ALL),
                                })
                                .unwrap(),
                            ),
                            error: None,
                        };
                        // Prefix with an SSH MOTD banner line to verify MOTD skipping.
                        daemon_sock
                            .write_all(b"Welcome to remote devbox\n")
                            .unwrap();
                        proto::write_frame(&mut daemon_sock, &reply, b"").unwrap();
                    }
                    Request::List => {
                        let reply = HostFrame::<Value, Value, Value>::Reply {
                            id: env.id,
                            ok: Some(serde_json::json!([
                                {"id": "term-1", "shell": "/bin/zsh", "cwd": "/tmp"}
                            ])),
                            error: None,
                        };
                        proto::write_frame(&mut daemon_sock, &reply, b"").unwrap();
                    }
                    Request::Attach { session, .. } => {
                        let reply = HostFrame::<Value, Value, Value>::Reply {
                            id: env.id,
                            ok: Some(serde_json::json!({"id": session})),
                            error: None,
                        };
                        proto::write_frame(&mut daemon_sock, &reply, b"").unwrap();
                        let out = HostFrame::<Value, Value, Value>::Output { session };
                        proto::write_frame(&mut daemon_sock, &out, b"prompt$ ").unwrap();
                    }
                    Request::Write { session, .. } => {
                        saw_write.extend_from_slice(&payload);
                        let reply = HostFrame::<Value, Value, Value>::Reply {
                            id: env.id,
                            ok: Some(Value::Null),
                            error: None,
                        };
                        proto::write_frame(&mut daemon_sock, &reply, b"").unwrap();
                        let echo = HostFrame::<Value, Value, Value>::Output { session };
                        proto::write_frame(&mut daemon_sock, &echo, &payload).unwrap();
                    }
                    Request::Ack { .. } => {
                        let reply = HostFrame::<Value, Value, Value>::Reply {
                            id: env.id,
                            ok: Some(Value::Null),
                            error: None,
                        };
                        proto::write_frame(&mut daemon_sock, &reply, b"").unwrap();
                    }
                    Request::Detach { .. } => {
                        saw_detach = true;
                        let reply = HostFrame::<Value, Value, Value>::Reply {
                            id: env.id,
                            ok: Some(serde_json::json!(true)),
                            error: None,
                        };
                        proto::write_frame(&mut daemon_sock, &reply, b"").unwrap();
                        break;
                    }
                    _ => {}
                }
            }
            (saw_write, saw_detach)
        });

        let writer_sock = client_sock.try_clone().unwrap();
        let mut client = PtydClient::from_stream(
            Box::new(client_sock),
            Box::new(writer_sock),
            None,
            &ConnectOptions::default(),
        )
        .unwrap();

        assert_eq!(client.negotiated_protocol(), PROTOCOL);
        assert_eq!(
            client.granted_capabilities(),
            CapabilityFlags::CONTROLLER_ALL
        );

        let sessions = client.list_sessions().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].id, "term-1");

        // Feed keystrokes followed by Ctrl-] d to detach cleanly.
        let mut input = b"hi\n".to_vec();
        input.push(DEFAULT_DETACH_PREFIX);
        input.push(b'd');
        let mut captured_stdout = Vec::new();
        let outcome = client
            .attach_with_io(
                "term-1",
                &AttachOptions::default(),
                Cursor::new(input),
                &mut captured_stdout,
                None,
            )
            .unwrap();

        assert_eq!(outcome, AttachOutcome::Detached);
        let (saw_write, saw_detach) = daemon.join().unwrap();
        assert_eq!(saw_write, b"hi\n");
        assert!(saw_detach);
        assert!(String::from_utf8_lossy(&captured_stdout).contains("prompt$ "));
    }
}
