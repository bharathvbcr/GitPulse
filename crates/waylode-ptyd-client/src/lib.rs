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
use std::time::Duration;
use tty::{detect_tty_size, RawModeGuard, TtySize, WinchWatcher};
use waylode_ptyd_proto::{
    self as proto, CapabilityFlags, ClientRole, Envelope, Hello, HostFrame, Request,
    MAX_HEADER_BYTES, MAX_PAYLOAD_BYTES, MIN_SUPPORTED_PROTOCOL, PROTOCOL,
};

/// Default SSH `ServerAliveInterval` in seconds.
pub const DEFAULT_SSH_SERVER_ALIVE_INTERVAL_SECS: u16 = 15;
/// Default SSH `ServerAliveCountMax` missed keepalives before disconnect.
pub const DEFAULT_SSH_SERVER_ALIVE_COUNT_MAX: u16 = 3;

/// Bounded exponential backoff policy for SSH transport connection attempts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconnectBackoff {
    /// Maximum total connection attempts (`1` disables retries).
    pub max_attempts: u32,
    /// Initial delay before the first retry.
    pub initial_delay: Duration,
    /// Maximum delay between retries.
    pub max_delay: Duration,
}

impl Default for ReconnectBackoff {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            initial_delay: Duration::from_millis(200),
            max_delay: Duration::from_secs(2),
        }
    }
}

impl ReconnectBackoff {
    /// Returns a policy that performs a single attempt with no retries.
    pub const fn no_retry() -> Self {
        Self {
            max_attempts: 1,
            initial_delay: Duration::ZERO,
            max_delay: Duration::ZERO,
        }
    }

    /// Computes the bounded exponential backoff delay for 0-based `retry_index`.
    pub fn delay_for_retry(&self, retry_index: u32) -> Duration {
        let factor = 1u32.checked_shl(retry_index.min(16)).unwrap_or(u32::MAX);
        self.initial_delay
            .saturating_mul(factor)
            .min(self.max_delay)
    }
}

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
    /// Optional remote `waylode-ptyd` host directory (`--dir <path>`).
    pub remote_dir: Option<String>,
    /// Optional extra arguments passed to `ssh` before `--` and the destination.
    pub ssh_args: Vec<String>,
    /// SSH `ServerAliveInterval` in seconds (`0` omits the option).
    pub server_alive_interval_secs: u16,
    /// SSH `ServerAliveCountMax` count (`0` omits the option).
    pub server_alive_count_max: u16,
    /// Bounded reconnect backoff policy for transient SSH connection failures.
    pub reconnect: ReconnectBackoff,
}

impl SshTarget {
    /// Creates an [`SshTarget`] for `host` with default keepalives, probe paths,
    /// and bounded reconnect backoff.
    pub fn new(host: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            ptyd_path: None,
            remote_dir: None,
            ssh_args: Vec::new(),
            server_alive_interval_secs: DEFAULT_SSH_SERVER_ALIVE_INTERVAL_SECS,
            server_alive_count_max: DEFAULT_SSH_SERVER_ALIVE_COUNT_MAX,
            reconnect: ReconnectBackoff::default(),
        }
    }

    /// Sets the remote `--dir` host directory passed to `waylode-ptyd connect`.
    pub fn with_remote_dir(mut self, dir: impl Into<String>) -> Self {
        self.remote_dir = Some(dir.into());
        self
    }
}

/// Validates an SSH host/destination string to prevent option or control-character injection.
pub fn validate_ssh_host(host: &str) -> Result<&str, String> {
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Err("SSH host must not be empty".to_string());
    }
    if trimmed.starts_with('-') {
        return Err(format!("SSH host must not start with '-': {trimmed:?}"));
    }
    if trimmed
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(format!(
            "SSH host contains whitespace or control characters: {trimmed:?}"
        ));
    }
    Ok(trimmed)
}

/// Builds the argument list for `ssh` with keepalive flags, `--` option
/// termination before the validated host, and the remote `waylode-ptyd connect` command.
pub fn build_ssh_args(target: &SshTarget, remote_cmd: &str) -> Result<Vec<String>, String> {
    let host = validate_ssh_host(&target.host)?;
    let mut args = vec!["-T".to_string()];
    if target.server_alive_interval_secs > 0 {
        args.push("-o".to_string());
        args.push(format!(
            "ServerAliveInterval={}",
            target.server_alive_interval_secs
        ));
    }
    if target.server_alive_count_max > 0 {
        args.push("-o".to_string());
        args.push(format!(
            "ServerAliveCountMax={}",
            target.server_alive_count_max
        ));
    }
    for arg in &target.ssh_args {
        args.push(arg.clone());
    }
    args.push("--".to_string());
    args.push(host.to_string());
    args.push(remote_cmd.to_string());
    Ok(args)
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
    #[cfg(unix)]
    reader_fd: Option<std::os::unix::io::RawFd>,
    pending_read: Vec<u8>,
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
            use std::os::unix::io::AsRawFd;
            use std::os::unix::net::UnixStream;
            let stream = UnixStream::connect(socket_path)?;
            let reader_fd = stream.as_raw_fd();
            let writer_stream = stream.try_clone()?;
            Self::from_fd_stream(
                Box::new(stream),
                Some(reader_fd),
                Box::new(writer_stream),
                None,
                opts,
            )
        }
        #[cfg(not(unix))]
        {
            let _ = (socket_path, opts);
            Err(ClientError::UnsupportedPlatform(
                "local Unix socket transport requires Unix".to_string(),
            ))
        }
    }

    /// Connects to a remote `waylode-ptyd` daemon over `ssh -T ... -- <host> waylode-ptyd connect ...`
    /// with SSH keepalives and bounded reconnect backoff.
    pub fn connect_ssh(target: &SshTarget, opts: &ConnectOptions) -> Result<Self, ClientError> {
        let _ = validate_ssh_host(&target.host).map_err(ClientError::SshSpawn)?;
        let remote_cmd = proto::exec_probe_command_for_capabilities(
            opts.role,
            Some(opts.capabilities),
            target.ptyd_path.as_deref(),
            target.remote_dir.as_deref(),
        )
        .map_err(ClientError::SshSpawn)?;
        let ssh_args = build_ssh_args(target, &remote_cmd).map_err(ClientError::SshSpawn)?;

        let max_attempts = target.reconnect.max_attempts.max(1);
        let mut last_err: Option<ClientError> = None;

        for attempt in 0..max_attempts {
            if attempt > 0 {
                let delay = target.reconnect.delay_for_retry(attempt - 1);
                if !delay.is_zero() {
                    std::thread::sleep(delay);
                }
            }
            match Self::spawn_ssh_once(&target.host, &ssh_args, opts) {
                Ok(client) => return Ok(client),
                Err(err) => {
                    let retryable = matches!(
                        err,
                        ClientError::Io(_) | ClientError::Handshake(_) | ClientError::SshSpawn(_)
                    );
                    last_err = Some(err);
                    if !retryable || attempt + 1 >= max_attempts {
                        break;
                    }
                }
            }
        }

        Err(last_err.unwrap_or_else(|| {
            ClientError::SshSpawn(format!("failed to connect to ssh host {}", target.host))
        }))
    }

    fn spawn_ssh_once(
        host: &str,
        ssh_args: &[String],
        opts: &ConnectOptions,
    ) -> Result<Self, ClientError> {
        let mut cmd = Command::new("ssh");
        cmd.args(ssh_args);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());

        let mut child = cmd
            .spawn()
            .map_err(|e| ClientError::SshSpawn(format!("spawn ssh {host}: {e}")))?;
        let child_stdout = child
            .stdout
            .take()
            .ok_or_else(|| ClientError::SshSpawn("ssh stdout pipe unavailable".to_string()))?;
        let child_stdin = child
            .stdin
            .take()
            .ok_or_else(|| ClientError::SshSpawn("ssh stdin pipe unavailable".to_string()))?;

        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let reader_fd = child_stdout.as_raw_fd();
            Self::from_fd_stream(
                Box::new(child_stdout),
                Some(reader_fd),
                Box::new(child_stdin),
                Some(child),
                opts,
            )
        }
        #[cfg(not(unix))]
        {
            Self::from_stream(
                Box::new(child_stdout),
                Box::new(child_stdin),
                Some(child),
                opts,
            )
        }
    }

    /// Wraps an arbitrary reader/writer pair and performs the `HelloPeer`
    /// protocol & capability negotiation handshake.
    pub fn from_stream(
        reader: Box<dyn Read + Send>,
        writer: Box<dyn Write + Send>,
        child: Option<Child>,
        opts: &ConnectOptions,
    ) -> Result<Self, ClientError> {
        #[cfg(unix)]
        {
            Self::from_fd_stream(reader, None, writer, child, opts)
        }
        #[cfg(not(unix))]
        {
            Self::from_stream_inner(reader, writer, child, opts)
        }
    }

    /// Wraps an fd-backed reader/writer pair on Unix so interactive detach
    /// (`Ctrl-] d`) can immediately unblock `poll(2)` even when the remote
    /// transport is stalled.
    #[cfg(unix)]
    pub fn from_fd_stream(
        reader: Box<dyn Read + Send>,
        reader_fd: Option<std::os::unix::io::RawFd>,
        writer: Box<dyn Write + Send>,
        child: Option<Child>,
        opts: &ConnectOptions,
    ) -> Result<Self, ClientError> {
        let mut client = Self {
            reader: BufReader::new(reader),
            reader_fd,
            pending_read: Vec::new(),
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
        client.perform_handshake(opts)?;
        Ok(client)
    }

    #[cfg(not(unix))]
    fn from_stream_inner(
        reader: Box<dyn Read + Send>,
        writer: Box<dyn Write + Send>,
        child: Option<Child>,
        opts: &ConnectOptions,
    ) -> Result<Self, ClientError> {
        let mut client = Self {
            reader: BufReader::new(reader),
            pending_read: Vec::new(),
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
        client.perform_handshake(opts)?;
        Ok(client)
    }

    fn perform_handshake(&mut self, opts: &ConnectOptions) -> Result<(), ClientError> {
        let id = self.alloc_id();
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
        self.send_frame(&env, b"")?;

        // Read first reply, tolerating leading SSH MOTD banner lines before binary framing.
        let (frame, _payload) = self.read_first_host_frame()?;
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
                self.negotiated_protocol = negotiated;
                self.granted_capabilities = granted;
                self.hello = hello;
                Ok(())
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
        let wake = WakePipe::new();
        let wake_w = wake.as_ref().map(|w| w.write_fd());
        let wake_r = wake.as_ref().map(|w| w.read_fd());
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
                        if let Ok(mut w) = writer.try_lock() {
                            let _ = proto::write_frame(&mut *w, &env, b"");
                        }
                        if let Some(wfd) = wake_w {
                            WakePipe::signal_fd(wfd);
                        }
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
                wake_r,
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
        #[cfg(unix)]
        let wake = WakePipe::new();
        #[cfg(unix)]
        let wake_w = wake.as_ref().map(|w| w.write_fd());
        #[cfg(unix)]
        let wake_r = wake.as_ref().map(|w| w.read_fd());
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
                                if let Ok(mut w) = writer.try_lock() {
                                    let _ = proto::write_frame(&mut *w, &env, b"");
                                }
                                #[cfg(unix)]
                                if let Some(wfd) = wake_w {
                                    WakePipe::signal_fd(wfd);
                                }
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
                #[cfg(unix)]
                wake_r,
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
        #[cfg(unix)] wake_r: Option<std::os::unix::io::RawFd>,
        next_id: &std::sync::atomic::AtomicU64,
        stdout: &mut W,
    ) -> Result<AttachOutcome, ClientError> {
        loop {
            if detached.load(Ordering::Acquire) {
                return Ok(AttachOutcome::Detached);
            }
            let next_frame = {
                #[cfg(unix)]
                {
                    if let Some(rfd) = self.reader_fd {
                        self.read_host_frame_interruptible(rfd, wake_r, detached)?
                    } else {
                        self.read_host_frame()?
                    }
                }
                #[cfg(not(unix))]
                {
                    self.read_host_frame()?
                }
            };
            let Some((frame, payload)) = next_frame else {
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

    fn try_decode_pending_frame(&mut self) -> Result<Option<(HostFrame, Vec<u8>)>, ClientError> {
        if self.pending_read.len() < 4 {
            return Ok(None);
        }
        let hdr_len = u32::from_be_bytes([
            self.pending_read[0],
            self.pending_read[1],
            self.pending_read[2],
            self.pending_read[3],
        ]) as usize;
        if hdr_len > MAX_HEADER_BYTES {
            return Err(ClientError::Protocol(format!(
                "host frame header {hdr_len} exceeds limit {MAX_HEADER_BYTES}"
            )));
        }
        if self.pending_read.len() < 4 + hdr_len + 4 {
            return Ok(None);
        }
        let p_off = 4 + hdr_len;
        let payload_len = u32::from_be_bytes([
            self.pending_read[p_off],
            self.pending_read[p_off + 1],
            self.pending_read[p_off + 2],
            self.pending_read[p_off + 3],
        ]) as usize;
        if payload_len > MAX_PAYLOAD_BYTES {
            return Err(ClientError::Protocol(format!(
                "host frame payload {payload_len} exceeds limit {MAX_PAYLOAD_BYTES}"
            )));
        }
        let total = 8 + hdr_len + payload_len;
        if self.pending_read.len() < total {
            return Ok(None);
        }
        let frame: HostFrame = proto::decode(&self.pending_read[4..4 + hdr_len])
            .map_err(|e| ClientError::Protocol(format!("decode host frame: {e}")))?;
        let payload = self.pending_read[8 + hdr_len..total].to_vec();
        self.pending_read.drain(..total);
        Ok(Some((frame, payload)))
    }

    fn drain_bufreader_into_pending(&mut self) {
        let buffered = self.reader.buffer();
        if !buffered.is_empty() {
            self.pending_read.extend_from_slice(buffered);
            let n = buffered.len();
            self.reader.consume(n);
        }
    }

    #[cfg(unix)]
    fn read_host_frame_interruptible(
        &mut self,
        rfd: std::os::unix::io::RawFd,
        wake_r: Option<std::os::unix::io::RawFd>,
        detached: &AtomicBool,
    ) -> Result<Option<(HostFrame, Vec<u8>)>, ClientError> {
        self.drain_bufreader_into_pending();
        let mut tmp = [0u8; 8192];
        loop {
            if let Some(decoded) = self.try_decode_pending_frame()? {
                return Ok(Some(decoded));
            }
            if detached.load(Ordering::Acquire) {
                return Ok(None);
            }
            let mut pfds = [
                libc::pollfd {
                    fd: rfd,
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: wake_r.unwrap_or(-1),
                    events: if wake_r.is_some() { libc::POLLIN } else { 0 },
                    revents: 0,
                },
            ];
            let nfds: libc::nfds_t = if wake_r.is_some() { 2 } else { 1 };
            // SAFETY: `pfds` contains `nfds` valid file descriptors.
            let rc = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, 50) };
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(ClientError::Io(err));
            }
            if detached.load(Ordering::Acquire) {
                return Ok(None);
            }
            if rc == 0 {
                continue;
            }
            if (pfds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
                // SAFETY: `read` into `tmp` from `rfd` after `poll` reported readiness.
                let n =
                    unsafe { libc::read(rfd, tmp.as_mut_ptr().cast::<libc::c_void>(), tmp.len()) };
                if n < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted
                        || err.kind() == io::ErrorKind::WouldBlock
                    {
                        continue;
                    }
                    return Err(ClientError::Io(err));
                }
                if n == 0 {
                    return Ok(None);
                }
                self.pending_read.extend_from_slice(&tmp[..n as usize]);
            }
        }
    }

    fn read_host_frame(&mut self) -> Result<Option<(HostFrame, Vec<u8>)>, ClientError> {
        if !self.pending_read.is_empty() {
            if let Some(decoded) = self.try_decode_pending_frame()? {
                return Ok(Some(decoded));
            }
            let mut tmp = [0u8; 4096];
            loop {
                let n = self.reader.read(&mut tmp)?;
                if n == 0 {
                    return Ok(None);
                }
                self.pending_read.extend_from_slice(&tmp[..n]);
                if let Some(decoded) = self.try_decode_pending_frame()? {
                    return Ok(Some(decoded));
                }
            }
        }
        let Some((header, payload)) = proto::read_frame(&mut self.reader)? else {
            return Ok(None);
        };
        let frame: HostFrame = proto::decode(&header)
            .map_err(|e| ClientError::Protocol(format!("decode host frame: {e}")))?;
        Ok(Some((frame, payload)))
    }
}

#[cfg(unix)]
struct WakePipe {
    read_fd: std::os::unix::io::RawFd,
    write_fd: std::os::unix::io::RawFd,
}

#[cfg(unix)]
impl WakePipe {
    fn new() -> Option<Self> {
        let mut fds = [-1i32; 2];
        // SAFETY: `pipe` writes two valid fds into `fds` on success.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return None;
        }
        for fd in fds {
            // SAFETY: setting `O_NONBLOCK` on our private self-pipe fds.
            unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFL);
                if flags >= 0 {
                    libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                }
            }
        }
        Some(Self {
            read_fd: fds[0],
            write_fd: fds[1],
        })
    }

    fn read_fd(&self) -> std::os::unix::io::RawFd {
        self.read_fd
    }

    fn write_fd(&self) -> std::os::unix::io::RawFd {
        self.write_fd
    }

    fn signal_fd(write_fd: std::os::unix::io::RawFd) {
        let byte = [1u8; 1];
        // SAFETY: best-effort non-blocking 1-byte wake-up write.
        let _ = unsafe { libc::write(write_fd, byte.as_ptr().cast::<libc::c_void>(), 1) };
    }
}

#[cfg(unix)]
impl Drop for WakePipe {
    fn drop(&mut self) {
        // SAFETY: closing private self-pipe descriptors owned exclusively by `WakePipe`.
        unsafe {
            libc::close(self.read_fd);
            libc::close(self.write_fd);
        }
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

    #[test]
    fn ssh_args_include_keepalives_option_terminator_dir_and_reject_bad_hosts() {
        let target = SshTarget::new("dev@box.example.com").with_remote_dir("/var/run/ptyd");
        let remote_cmd = proto::exec_probe_command_for_capabilities(
            ClientRole::Controller,
            Some(CapabilityFlags::CONTROLLER_ALL),
            target.ptyd_path.as_deref(),
            target.remote_dir.as_deref(),
        )
        .unwrap();
        let args = build_ssh_args(&target, &remote_cmd).unwrap();
        assert_eq!(args[0], "-T");
        assert!(args
            .windows(2)
            .any(|w| w == ["-o", "ServerAliveInterval=15"]));
        assert!(args
            .windows(2)
            .any(|w| w == ["-o", "ServerAliveCountMax=3"]));
        let sep_idx = args
            .iter()
            .position(|a| a == "--")
            .expect("must contain --");
        assert_eq!(args[sep_idx + 1], "dev@box.example.com");
        assert!(args[sep_idx + 2].contains("--dir \"/var/run/ptyd\""));

        for bad_host in ["", "   ", "-oProxyCommand=id", "host name", "host\nfoo"] {
            let bad = SshTarget::new(bad_host);
            assert!(
                build_ssh_args(&bad, "true").is_err(),
                "expected rejection for {bad_host:?}"
            );
        }
    }

    #[test]
    fn reconnect_backoff_grows_exponentially_and_caps_at_max_delay() {
        let policy = ReconnectBackoff {
            max_attempts: 4,
            initial_delay: Duration::from_millis(100),
            max_delay: Duration::from_millis(350),
        };
        assert_eq!(policy.delay_for_retry(0), Duration::from_millis(100));
        assert_eq!(policy.delay_for_retry(1), Duration::from_millis(200));
        assert_eq!(policy.delay_for_retry(2), Duration::from_millis(350));
        assert_eq!(policy.delay_for_retry(10), Duration::from_millis(350));
    }

    #[cfg(unix)]
    #[test]
    fn ctrl_bracket_d_unblocks_stalled_transport_within_one_second() {
        use std::os::unix::io::AsRawFd;
        use std::os::unix::net::UnixStream;
        use std::time::Instant;

        let (client_sock, mut daemon_sock) = UnixStream::pair().unwrap();
        // Daemon answers HelloPeer, then goes completely silent (simulating a stalled SSH pipe)
        // and never replies to Attach or Detach.
        let daemon = std::thread::spawn(move || {
            let mut reader = BufReader::new(daemon_sock.try_clone().unwrap());
            let (hdr, _) = proto::read_frame(&mut reader).unwrap().unwrap();
            let env: Envelope = proto::decode(&hdr).unwrap();
            let reply = HostFrame::<Value, Value, Value>::Reply {
                id: env.id,
                ok: Some(
                    serde_json::to_value(Hello {
                        protocol: PROTOCOL,
                        build: "stalled-host".into(),
                        pid: 77,
                        sessions: 1,
                        negotiated_protocol: Some(PROTOCOL),
                        granted_capabilities: Some(CapabilityFlags::CONTROLLER_ALL),
                    })
                    .unwrap(),
                ),
                error: None,
            };
            proto::write_frame(&mut daemon_sock, &reply, b"").unwrap();
            // Keep socket open without sending anything else while client detaches.
            std::thread::sleep(Duration::from_secs(2));
        });

        let reader_fd = client_sock.as_raw_fd();
        let writer_sock = client_sock.try_clone().unwrap();
        let mut client = PtydClient::from_fd_stream(
            Box::new(client_sock),
            Some(reader_fd),
            Box::new(writer_sock),
            None,
            &ConnectOptions::default(),
        )
        .unwrap();

        let input = vec![DEFAULT_DETACH_PREFIX, b'd'];
        let mut captured_stdout = Vec::new();
        let start = Instant::now();
        let outcome = client
            .attach_with_io(
                "term-stalled",
                &AttachOptions::default(),
                Cursor::new(input),
                &mut captured_stdout,
                None,
            )
            .unwrap();
        let elapsed = start.elapsed();

        assert_eq!(outcome, AttachOutcome::Detached);
        assert!(
            elapsed < Duration::from_secs(1),
            "detach over stalled transport took {elapsed:?} (must be < 1s)"
        );
        drop(client);
        let _ = daemon.join();
    }
}
