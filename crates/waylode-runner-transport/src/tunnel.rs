//! Per-machine async Tokio SSH tunnel actor driving remote
//! `waylode daemon --serve-stdio` (`waylode-daemon/v1`) sessions with:
//!
//! - Request-ID multiplexed NDJSON RPC over a single `tokio::select!` task per machine
//! - Bounded async stderr capture (up to 16 KiB) with `AuthDenied` / `HostKeyRejected` classification
//! - `HeartbeatWatchdog` keepalive (`daemon.ping` at 15s) and silent-line reaping (60s)
//! - Exact `tokio::time::sleep_until` reconnect deadlines (`0ms`, `250ms`, `500ms`, …, `2m -> 5m -> 10m`)
//! - Async interactive sign-in orchestration via [`build_interactive_signin_command`]
//! - `procguard`-compatible child ownership and clean reaping on drop/shutdown

use crate::protocol::{
    HandshakeResult, RpcError, RpcRequest, RpcResponse, MAX_FRAME_BYTES, PROTOCOL_VERSION,
};
use crate::ssh_policy::{
    classify_ssh_stderr, format_known_hosts_option, scrubbed_env_names_from, sh_quote_posix,
    stderr_tail, valid_remote_dir, valid_ssh_destination, validate_local_config_path, RefusalCode,
    RemotePosture, TransportCommandSpec, HARD_SSH_OPTIONS, KEEPALIVE_SSH_OPTIONS,
    MAX_STDERR_CAPTURE_BYTES, UNIX_SSH_PATH, WINDOWS_OPENSSH_PATH,
};
use crate::supervisor::{
    build_interactive_signin_command, classify_disconnect, DisconnectCause, HeartbeatVerdict,
    InteractiveSignInSpec, MachineConnectionState, MachineStatusSnapshot,
    MachineSupervisorRegistry, ReconnectDecision,
};
use serde::de::DeserializeOwned;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt,
};
use tokio::sync::{mpsc, oneshot};

/// Callback invoked whenever a supervised machine changes connection state.
pub type MachineStateListener = Arc<dyn Fn(MachineStatusSnapshot) + Send + Sync>;

/// Monotonic/wall millisecond clock used by [`RemoteWorkspaceClient`] and [`MachineSupervisor`].
pub type TunnelClock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// Default RPC request timeout when callers do not override it.
pub const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(30);

/// Timeout used for keepalive `daemon.ping` probes issued by the heartbeat watchdog.
const KEEPALIVE_PING_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum time the actor waits for remaining stderr bytes after stdout EOF.
const STDERR_DRAIN_WAIT: Duration = Duration::from_millis(80);

fn system_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn fallback_runtime_handle() -> tokio::runtime::Handle {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        return handle;
    }
    static FALLBACK_RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    FALLBACK_RT
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("waylode-runner-transport")
                .enable_all()
                .build()
                .expect("failed to build fallback Tokio runtime for waylode-runner-transport")
        })
        .handle()
        .clone()
}

/// Bounded exponential reconnect policy (retained for backwards compatibility).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconnectPolicy {
    pub max_attempts: usize,
    pub initial_delay: Duration,
    pub max_delay: Duration,
    pub multiplier: u32,
}

impl Default for ReconnectPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 4,
            initial_delay: Duration::from_millis(200),
            max_delay: Duration::from_secs(5),
            multiplier: 2,
        }
    }
}

impl ReconnectPolicy {
    /// Computes the delay before `attempt` (0-indexed), capped at `max_delay`.
    pub fn delay_for_attempt(&self, attempt: usize) -> Duration {
        if self.initial_delay.is_zero() {
            return Duration::ZERO;
        }
        let mult = u64::from(self.multiplier.max(1));
        let mut factor = 1u64;
        for _ in 0..attempt {
            factor = factor.saturating_mul(mult).min(1_000_000);
        }
        let ms = (self.initial_delay.as_millis() as u64).saturating_mul(factor);
        Duration::from_millis(ms).min(self.max_delay)
    }
}

/// Configuration for connecting to a remote host over strict OpenSSH.
#[derive(Debug, Clone)]
pub struct RemoteTunnelConfig {
    /// SSH host alias or `user@host` destination (validated strictly).
    pub destination: String,
    /// Optional explicit OpenSSH config file (`-F`).
    pub config_file: Option<PathBuf>,
    /// Optional pinned `known_hosts` file (`UserKnownHostsFile`).
    pub known_hosts_file: Option<PathBuf>,
    /// Optional `ssh` binary path override.
    pub ssh_binary: Option<PathBuf>,
    /// Optional existing private `0700` control socket directory (reused with `ControlMaster=no`).
    pub control_dir: Option<PathBuf>,
    /// Remote `waylode` binary name or path (defaults to `"waylode"`).
    pub remote_binary: String,
    /// Optional remote repository path passed as `--repo <path>`.
    pub remote_repo: Option<String>,
    /// Default RPC timeout.
    pub request_timeout: Duration,
    /// Reconnect policy (legacy field; actor uses `MachineSupervisor` ladders).
    pub reconnect_policy: ReconnectPolicy,
}

impl RemoteTunnelConfig {
    pub fn new(destination: impl Into<String>) -> Self {
        Self {
            destination: destination.into(),
            config_file: None,
            known_hosts_file: None,
            ssh_binary: None,
            control_dir: None,
            remote_binary: "waylode".to_string(),
            remote_repo: None,
            request_timeout: DEFAULT_RPC_TIMEOUT,
            reconnect_policy: ReconnectPolicy::default(),
        }
    }

    /// Validates destination, remote binary/repo strings, and SSH config/known_hosts
    /// before building any command line.
    pub fn validate(&self) -> Result<(), TunnelError> {
        if !valid_ssh_destination(&self.destination) {
            return Err(TunnelError::Refused {
                code: RefusalCode::InvalidConfig,
                message: "invalid SSH destination for remote workspace tunnel".to_string(),
            });
        }
        if self.remote_binary.trim().is_empty()
            || self.remote_binary.contains('\0')
            || self.remote_binary.chars().any(char::is_control)
        {
            return Err(TunnelError::Refused {
                code: RefusalCode::InvalidConfig,
                message: "invalid remote waylode binary name".to_string(),
            });
        }
        if let Some(repo) = &self.remote_repo {
            if !valid_remote_dir(repo) {
                return Err(TunnelError::Refused {
                    code: RefusalCode::InvalidConfig,
                    message: "invalid remote repository path for --repo".to_string(),
                });
            }
        }
        if let Some(cfg) = &self.config_file {
            validate_local_config_path(cfg).map_err(|r| TunnelError::Refused {
                code: r.code,
                message: r.message,
            })?;
        }
        if let Some(kh) = &self.known_hosts_file {
            format_known_hosts_option(kh).map_err(|r| TunnelError::Refused {
                code: r.code,
                message: r.message,
            })?;
        }
        Ok(())
    }

    /// Builds the remote command argv (`waylode daemon --serve-stdio [--repo <path>]`).
    pub fn remote_argv(&self) -> Vec<String> {
        let mut argv = vec![
            self.remote_binary.clone(),
            "daemon".to_string(),
            "--serve-stdio".to_string(),
        ];
        if let Some(repo) = &self.remote_repo {
            argv.push("--repo".to_string());
            argv.push(repo.clone());
        }
        argv
    }

    /// Builds the strict OpenSSH [`TransportCommandSpec`] with `BatchMode=yes`,
    /// `ControlMaster=no`, `HARD_SSH_OPTIONS`, `KEEPALIVE_SSH_OPTIONS`, and
    /// scrubbed `GITPULSE_*`/`WAYLODE_*` environment names.
    pub fn build_ssh_command_spec(&self) -> Result<TransportCommandSpec, TunnelError> {
        self.validate()?;
        let program = self
            .ssh_binary
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| {
                if cfg!(windows) {
                    WINDOWS_OPENSSH_PATH.to_string()
                } else {
                    UNIX_SSH_PATH.to_string()
                }
            });

        let mut args: Vec<String> = Vec::new();
        if let Some(cfg) = &self.config_file {
            args.push("-F".to_string());
            args.push(cfg.to_string_lossy().into_owned());
        }
        if let Some(kh) = &self.known_hosts_file {
            let opt = format_known_hosts_option(kh).map_err(|r| TunnelError::Refused {
                code: r.code,
                message: r.message,
            })?;
            args.push("-o".to_string());
            args.push(opt);
        }
        for opt in HARD_SSH_OPTIONS {
            args.push("-o".to_string());
            args.push(opt.to_string());
        }
        for opt in KEEPALIVE_SSH_OPTIONS {
            args.push("-o".to_string());
            args.push(opt.to_string());
        }
        args.push("-o".to_string());
        args.push("BatchMode=yes".to_string());
        // Hard invariant: background tunnels NEVER create a ControlMaster socket.
        args.push("-o".to_string());
        args.push("ControlMaster=no".to_string());
        if let Some(dir) = &self.control_dir {
            args.push("-o".to_string());
            args.push(format!("ControlPath={}/%C", dir.display()));
        }
        args.push("-T".to_string());
        args.push("--".to_string());
        args.push(self.destination.clone());
        let remote_cmd = self
            .remote_argv()
            .iter()
            .map(|tok| sh_quote_posix(tok))
            .collect::<Vec<_>>()
            .join(" ");
        args.push(remote_cmd);

        Ok(TransportCommandSpec {
            program,
            args,
            stdio_clean: true,
            scrubbed_env: scrubbed_env_names_from(std::env::vars_os().map(|(k, _)| k)),
            windows_no_window: true,
        })
    }
}

/// Errors returned by [`RemoteWorkspaceClient`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelError {
    /// Refused locally or by strict SSH host-key/auth policy (non-transient).
    Refused { code: RefusalCode, message: String },
    /// Transport connection or write/read failed (may be transient).
    Transport { message: String, transient: bool },
    /// Protocol or handshake failure.
    Protocol(String),
    /// Remote RPC returned an application/protocol error.
    Rpc(RpcError),
    /// Request timed out waiting for a reply.
    Timeout {
        id: u64,
        method: String,
        timeout: Duration,
    },
    /// Client was explicitly shut down.
    Closed,
}

impl TunnelError {
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            Self::Transport {
                transient: true,
                ..
            }
        )
    }
}

impl std::fmt::Display for TunnelError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused { code, message } => write!(f, "[{}] {message}", code.as_str()),
            Self::Transport { message, .. } => write!(f, "tunnel transport error: {message}"),
            Self::Protocol(msg) => write!(f, "tunnel protocol error: {msg}"),
            Self::Rpc(err) => write!(f, "remote RPC error ({}): {}", err.kind, err.message),
            Self::Timeout {
                id,
                method,
                timeout,
            } => write!(
                f,
                "remote RPC '{method}' (id={id}) timed out after {}ms",
                timeout.as_millis()
            ),
            Self::Closed => write!(f, "remote workspace tunnel is closed"),
        }
    }
}

impl std::error::Error for TunnelError {}

/// Inspects an OpenSSH stderr snippet and classifies non-transient security/auth refusals.
pub fn classify_ssh_disconnect(stderr: &str) -> TunnelError {
    let refusal = classify_ssh_stderr(stderr);
    let transient = matches!(refusal.code, RefusalCode::RunnerUnreachable);
    if transient {
        TunnelError::Transport {
            message: refusal.message,
            transient: true,
        }
    } else {
        TunnelError::Refused {
            code: refusal.code,
            message: refusal.message,
        }
    }
}

/// Maps a [`TunnelError`] onto the [`DisconnectCause`] expected by [`MachineSupervisor`].
pub fn disconnect_cause_for_error(error: &TunnelError) -> DisconnectCause {
    match error {
        TunnelError::Refused { code, message } => match code {
            RefusalCode::SshAuthFailed => {
                if message
                    .to_ascii_lowercase()
                    .contains("too many authentication failures")
                {
                    DisconnectCause::TooManyAuthFailures
                } else {
                    DisconnectCause::AuthDenied
                }
            }
            RefusalCode::HostKeyUnknown
            | RefusalCode::HostKeyChanged
            | RefusalCode::HostKeyAlgorithm => DisconnectCause::HostKeyRejected,
            _ => classify_disconnect(message, None),
        },
        TunnelError::Protocol(_) => DisconnectCause::ProtocolMismatch,
        TunnelError::Transport { message, .. } => classify_disconnect(message, None),
        TunnelError::Rpc(_) | TunnelError::Timeout { .. } | TunnelError::Closed => {
            DisconnectCause::NetworkDrop
        }
    }
}

// ---------------------------------------------------------------------------
// Async & Procguard-owned transport streams
// ---------------------------------------------------------------------------

/// Live async duplex stream pair for a single transport session.
pub struct AsyncTransportStream {
    pub writer: Box<dyn AsyncWrite + Unpin + Send>,
    pub reader: Box<dyn AsyncBufRead + Unpin + Send>,
    pub stderr: Option<Box<dyn AsyncRead + Unpin + Send>>,
    pub close_hook: Option<Box<dyn FnOnce() + Send>>,
}

/// Pluggable async transport factory (production uses [`SshTunnelTransport`]
/// backed by `procguard`, while unit tests inject `tokio::io::duplex` streams).
pub trait AsyncTunnelTransport: Send + Sync {
    fn open_async(&self) -> Result<AsyncTransportStream, TunnelError>;
}

/// Synchronous duplex stream pair (backwards-compatible adapter for legacy
/// sync test transports).
pub struct TransportStream {
    pub writer: Box<dyn Write + Send>,
    pub reader: Box<dyn BufRead + Send>,
    pub close_hook: Option<Box<dyn FnOnce() + Send>>,
    pub stderr_tail: Option<Arc<Mutex<String>>>,
}

/// Legacy synchronous transport trait bridged onto [`AsyncTunnelTransport`].
pub trait TunnelTransport: Send + Sync {
    fn open(&self) -> Result<TransportStream, TunnelError>;
}

struct SyncTransportAdapter {
    inner: Arc<dyn TunnelTransport>,
    runtime: tokio::runtime::Handle,
}

impl AsyncTunnelTransport for SyncTransportAdapter {
    fn open_async(&self) -> Result<AsyncTransportStream, TunnelError> {
        let stream = self.inner.open()?;
        let (mut writer_tx, writer_rx) = tokio::io::duplex(64 * 1024);
        let (reader_tx, reader_rx) = tokio::io::duplex(64 * 1024);

        let mut sync_writer = stream.writer;
        self.runtime.spawn_blocking(move || {
            let mut rx = tokio_util_sync_reader(writer_rx);
            let mut buf = [0u8; 8192];
            loop {
                match rx.read_chunk(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if sync_writer.write_all(&buf[..n]).is_err() || sync_writer.flush().is_err()
                        {
                            break;
                        }
                    }
                }
            }
        });

        let mut sync_reader = stream.reader;
        self.runtime.spawn_blocking(move || {
            let mut tx = reader_tx;
            let mut line = String::new();
            loop {
                line.clear();
                match sync_reader.read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        if tokio::runtime::Handle::current()
                            .block_on(tx.write_all(line.as_bytes()))
                            .is_err()
                        {
                            break;
                        }
                    }
                }
            }
        });

        let stderr_async: Option<Box<dyn AsyncRead + Unpin + Send>> =
            stream.stderr_tail.map(|tail_arc| {
                let (mut tx, rx) = tokio::io::duplex(16 * 1024);
                self.runtime.spawn(async move {
                    // Poll briefly for tail populated by legacy sync test streams.
                    for _ in 0..8 {
                        let text = lock(&tail_arc).clone();
                        if !text.is_empty() {
                            let _ = tx.write_all(text.as_bytes()).await;
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                });
                Box::new(rx) as Box<dyn AsyncRead + Unpin + Send>
            });

        // Touch writer_tx so type inference sees AsyncWrite.
        let _ = &mut writer_tx;

        Ok(AsyncTransportStream {
            writer: Box::new(writer_tx),
            reader: Box::new(tokio::io::BufReader::new(reader_rx)),
            stderr: stderr_async,
            close_hook: stream.close_hook,
        })
    }
}

struct BlockingDuplexReader {
    rx: tokio::io::DuplexStream,
}

fn tokio_util_sync_reader(rx: tokio::io::DuplexStream) -> BlockingDuplexReader {
    BlockingDuplexReader { rx }
}

impl BlockingDuplexReader {
    fn read_chunk(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        tokio::runtime::Handle::current().block_on(self.rx.read(buf))
    }
}

/// Child process handles returned by a [`ProcessSpawner`] (such as Waylode's
/// `procguard::spawn` wrapper).
pub struct SpawnedProcess {
    pub stdin: std::process::ChildStdin,
    pub stdout: std::process::ChildStdout,
    pub stderr: Option<std::process::ChildStderr>,
    /// Hook invoked on drop/shutdown/reap (calls `procguard::Registration::stop_and_reap`).
    pub reap_hook: Box<dyn FnOnce() + Send>,
}

/// Process spawner seam so `waylode-runner-transport` never calls
/// `std::process::Command::new` directly and always preserves `procguard`
/// child ownership and reaping.
pub trait ProcessSpawner: Send + Sync {
    fn spawn_pipe(&self, spec: &TransportCommandSpec) -> Result<SpawnedProcess, TunnelError>;
}

/// Strict OpenSSH transport launching `waylode daemon --serve-stdio` through
/// an injected `procguard`-backed [`ProcessSpawner`].
pub struct SshTunnelTransport {
    config: RemoteTunnelConfig,
    spawner: Arc<dyn ProcessSpawner>,
    runtime: tokio::runtime::Handle,
}

impl SshTunnelTransport {
    pub fn new(
        config: RemoteTunnelConfig,
        spawner: Arc<dyn ProcessSpawner>,
    ) -> Result<Self, TunnelError> {
        config.validate()?;
        Ok(Self {
            config,
            spawner,
            runtime: fallback_runtime_handle(),
        })
    }

    pub fn with_runtime(
        config: RemoteTunnelConfig,
        spawner: Arc<dyn ProcessSpawner>,
        runtime: tokio::runtime::Handle,
    ) -> Result<Self, TunnelError> {
        config.validate()?;
        Ok(Self {
            config,
            spawner,
            runtime,
        })
    }

    /// Builds the hardened SSH command specification without spawning it.
    pub fn command_spec(&self) -> Result<TransportCommandSpec, TunnelError> {
        self.config.build_ssh_command_spec()
    }
}

impl AsyncTunnelTransport for SshTunnelTransport {
    fn open_async(&self) -> Result<AsyncTransportStream, TunnelError> {
        let spec = self.command_spec()?;
        let spawned = self.spawner.spawn_pipe(&spec)?;

        #[cfg(unix)]
        {
            let _enter = self.runtime.enter();
            let stdin = tokio::process::ChildStdin::from_std(spawned.stdin).map_err(|e| {
                TunnelError::Transport {
                    message: format!("failed to wrap ssh stdin as async pipe: {e}"),
                    transient: false,
                }
            })?;
            let stdout = tokio::process::ChildStdout::from_std(spawned.stdout).map_err(|e| {
                TunnelError::Transport {
                    message: format!("failed to wrap ssh stdout as async pipe: {e}"),
                    transient: false,
                }
            })?;
            let stderr = match spawned.stderr {
                Some(se) => Some(Box::new(tokio::process::ChildStderr::from_std(se).map_err(
                    |e| TunnelError::Transport {
                        message: format!("failed to wrap ssh stderr as async pipe: {e}"),
                        transient: false,
                    },
                )?) as Box<dyn AsyncRead + Unpin + Send>),
                None => None,
            };
            Ok(AsyncTransportStream {
                writer: Box::new(stdin),
                reader: Box::new(tokio::io::BufReader::new(stdout)),
                stderr,
                close_hook: Some(spawned.reap_hook),
            })
        }

        #[cfg(not(unix))]
        {
            use std::io::Read as _;
            let (writer_tx, writer_rx) = tokio::io::duplex(64 * 1024);
            let (reader_tx, reader_rx) = tokio::io::duplex(64 * 1024);
            let mut stdin = spawned.stdin;
            self.runtime.spawn_blocking(move || {
                let mut rx = tokio_util_sync_reader(writer_rx);
                let mut buf = [0u8; 8192];
                loop {
                    match rx.read_chunk(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if stdin.write_all(&buf[..n]).is_err() || stdin.flush().is_err() {
                                break;
                            }
                        }
                    }
                }
            });
            let mut stdout = spawned.stdout;
            self.runtime.spawn_blocking(move || {
                let mut tx = reader_tx;
                let mut buf = [0u8; 8192];
                loop {
                    match stdout.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if tokio::runtime::Handle::current()
                                .block_on(tx.write_all(&buf[..n]))
                                .is_err()
                            {
                                break;
                            }
                        }
                    }
                }
            });
            let stderr_async = spawned.stderr.map(|mut se| {
                let (mut tx, rx) = tokio::io::duplex(MAX_STDERR_CAPTURE_BYTES);
                self.runtime.spawn_blocking(move || {
                    let mut buf = Vec::new();
                    let _ = se
                        .take(MAX_STDERR_CAPTURE_BYTES as u64)
                        .read_to_end(&mut buf);
                    let _ = tokio::runtime::Handle::current().block_on(tx.write_all(&buf));
                });
                Box::new(rx) as Box<dyn AsyncRead + Unpin + Send>
            });
            Ok(AsyncTransportStream {
                writer: Box::new(writer_tx),
                reader: Box::new(tokio::io::BufReader::new(reader_rx)),
                stderr: stderr_async,
                close_hook: Some(spawned.reap_hook),
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Interactive sign-in orchestration
// ---------------------------------------------------------------------------

/// Request parameters for starting an interactive `ControlMaster` sign-in PTY.
#[derive(Debug, Clone)]
pub struct InteractiveSignInRequest {
    pub ssh_program: PathBuf,
    pub destination: String,
    pub control_dir_base: PathBuf,
    pub config_file: Option<PathBuf>,
    pub known_hosts_file: Option<PathBuf>,
}

/// Handle returned by [`InteractiveSignInLauncher::spawn_signin_pty`].
pub struct SignInPtyHandle {
    /// Visible terminal/PTY identifier to mount in the UI.
    pub pty_id: String,
    /// Fires with the PTY's exit code (if known) when the interactive sign-in completes.
    pub exit_rx: oneshot::Receiver<Option<i32>>,
}

/// Launcher seam that spawns a user-visible PTY for an [`InteractiveSignInSpec`].
pub trait InteractiveSignInLauncher: Send + Sync {
    fn spawn_signin_pty(
        &self,
        machine_id: &str,
        spec: InteractiveSignInSpec,
    ) -> Result<SignInPtyHandle, TunnelError>;
}

// ---------------------------------------------------------------------------
// Async Tokio per-machine supervisor actor
// ---------------------------------------------------------------------------

/// Snapshot of client connection and reconnect telemetry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelStats {
    pub connected: bool,
    pub reconnect_attempts: u64,
    pub successful_reconnects: u64,
}

enum ActorCommand {
    Call {
        method: String,
        params: Value,
        timeout: Duration,
        reply: oneshot::Sender<Result<Value, TunnelError>>,
    },
    ReconnectNow {
        reply: oneshot::Sender<Result<(), TunnelError>>,
    },
    SignInCompleted {
        exit_code: Option<i32>,
    },
    PollHeartbeat {
        now_ms: u64,
        reply: oneshot::Sender<(HeartbeatVerdict, Option<ReconnectDecision>)>,
    },
    TryReconnectIfDue {
        reply: oneshot::Sender<Result<bool, TunnelError>>,
    },
    Shutdown {
        reply: oneshot::Sender<()>,
    },
}

struct ActiveAsyncSession {
    writer: Box<dyn AsyncWrite + Unpin + Send>,
    reader: Box<dyn AsyncBufRead + Unpin + Send>,
    stderr: Option<Box<dyn AsyncRead + Unpin + Send>>,
    stderr_buf: Vec<u8>,
    pending: HashMap<u64, oneshot::Sender<Result<Value, TunnelError>>>,
    close_hook: Option<Box<dyn FnOnce() + Send>>,
}

impl ActiveAsyncSession {
    async fn drain_stderr_tail(&mut self) -> String {
        if let Some(mut se) = self.stderr.take() {
            let remaining = MAX_STDERR_CAPTURE_BYTES.saturating_sub(self.stderr_buf.len());
            if remaining > 0 {
                let mut tmp = vec![0u8; remaining.min(4096)];
                let deadline = tokio::time::Instant::now() + STDERR_DRAIN_WAIT;
                while self.stderr_buf.len() < MAX_STDERR_CAPTURE_BYTES {
                    let now = tokio::time::Instant::now();
                    if now >= deadline {
                        break;
                    }
                    match tokio::time::timeout(deadline - now, se.read(&mut tmp)).await {
                        Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
                        Ok(Ok(n)) => {
                            let take = n.min(MAX_STDERR_CAPTURE_BYTES - self.stderr_buf.len());
                            self.stderr_buf.extend_from_slice(&tmp[..take]);
                        }
                    }
                }
            }
        }
        stderr_tail(&self.stderr_buf)
    }

    fn close_and_fail_pending(&mut self, error: TunnelError) {
        if let Some(hook) = self.close_hook.take() {
            hook();
        }
        for (_, tx) in self.pending.drain() {
            let _ = tx.send(Err(error.clone()));
        }
    }
}

struct ActorState {
    transport: Arc<dyn AsyncTunnelTransport>,
    request_timeout: Duration,
    machine_id: String,
    posture: RemotePosture,
    supervisor_registry: Arc<Mutex<MachineSupervisorRegistry>>,
    state_listener: Option<MachineStateListener>,
    clock: TunnelClock,
    next_id: Arc<AtomicU64>,
    connected_flag: Arc<AtomicBool>,
    reconnect_attempts: Arc<AtomicU64>,
    successful_reconnects: Arc<AtomicU64>,
    capabilities: Arc<Mutex<Option<Value>>>,
    session: Option<ActiveAsyncSession>,
}

impl ActorState {
    fn now_ms(&self) -> u64 {
        (self.clock)()
    }

    fn notify_snapshot(&self, snap: MachineStatusSnapshot) {
        if let Some(listener) = &self.state_listener {
            listener(snap);
        }
    }

    fn record_begin_connect(&self) {
        let now = self.now_ms();
        let snap = {
            let mut reg = lock(&self.supervisor_registry);
            let sup = reg.ensure_machine(&self.machine_id, self.posture, now);
            sup.begin_connect(now);
            sup.snapshot(now)
        };
        self.notify_snapshot(snap);
    }

    fn record_connected(&self) {
        self.connected_flag.store(true, Ordering::Release);
        let now = self.now_ms();
        let snap = {
            let mut reg = lock(&self.supervisor_registry);
            let sup = reg.ensure_machine(&self.machine_id, self.posture, now);
            sup.on_connected(now);
            sup.snapshot(now)
        };
        self.notify_snapshot(snap);
    }

    fn record_disconnect(&self, cause: DisconnectCause) -> ReconnectDecision {
        self.connected_flag.store(false, Ordering::Release);
        let now = self.now_ms();
        let (decision, snap) = {
            let mut reg = lock(&self.supervisor_registry);
            let sup = reg.ensure_machine(&self.machine_id, self.posture, now);
            let decision = sup.on_disconnect(cause, now);
            (decision, sup.snapshot(now))
        };
        self.notify_snapshot(snap);
        decision
    }

    fn observe_rx_bytes(&self, bytes: u64) {
        let now = self.now_ms();
        let mut reg = lock(&self.supervisor_registry);
        reg.ensure_machine(&self.machine_id, self.posture, now)
            .observe_rx_bytes(bytes, now);
    }

    fn next_retry_delay(&self) -> Option<Duration> {
        let now = self.now_ms();
        let reg = lock(&self.supervisor_registry);
        let sup = reg.get(&self.machine_id)?;
        if sup.state() == MachineConnectionState::Connected {
            return None;
        }
        let target = sup.next_retry_at_ms()?;
        Some(Duration::from_millis(target.saturating_sub(now)))
    }

    fn next_heartbeat_delay(&self) -> Option<Duration> {
        let now = self.now_ms();
        let reg = lock(&self.supervisor_registry);
        let sup = reg.get(&self.machine_id)?;
        let deadline = sup.next_heartbeat_deadline_ms()?;
        Some(Duration::from_millis(deadline.saturating_sub(now)))
    }

    async fn open_and_handshake(&mut self) -> Result<ActiveAsyncSession, TunnelError> {
        let stream = self.transport.open_async()?;
        let mut sess = ActiveAsyncSession {
            writer: stream.writer,
            reader: stream.reader,
            stderr: stream.stderr,
            stderr_buf: Vec::new(),
            pending: HashMap::new(),
            close_hook: stream.close_hook,
        };

        let hs_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let hs_req = RpcRequest {
            protocol: Some(PROTOCOL_VERSION.to_string()),
            id: Value::from(hs_id),
            method: "daemon.handshake".to_string(),
            params: json!({
                "client_name": "waylode",
                "client_version": env!("CARGO_PKG_VERSION"),
                "supported_protocols": [PROTOCOL_VERSION],
            }),
            timeout_ms: Some(u64::try_from(self.request_timeout.as_millis()).unwrap_or(u64::MAX)),
        };
        let encoded = serde_json::to_string(&hs_req)
            .map_err(|e| TunnelError::Protocol(format!("serialize handshake: {e}")))?;

        if let Err(io_err) = write_ndjson_frame(&mut sess.writer, &encoded).await {
            let tail = sess.drain_stderr_tail().await;
            let err = if !tail.is_empty() {
                classify_ssh_disconnect(&tail)
            } else {
                TunnelError::Transport {
                    message: format!("handshake write failed: {io_err}"),
                    transient: true,
                }
            };
            sess.close_and_fail_pending(err.clone());
            return Err(err);
        }

        let deadline = tokio::time::Instant::now() + self.request_timeout;
        let hs_val = loop {
            let now = tokio::time::Instant::now();
            if now >= deadline {
                let err = TunnelError::Timeout {
                    id: hs_id,
                    method: "daemon.handshake".to_string(),
                    timeout: self.request_timeout,
                };
                sess.close_and_fail_pending(err.clone());
                return Err(err);
            }
            let remaining = deadline - now;
            let mut line_buf = Vec::new();
            let read_res = tokio::time::timeout(
                remaining,
                read_bounded_line(&mut sess.reader, &mut line_buf),
            )
            .await;
            match read_res {
                Err(_) => {
                    let err = TunnelError::Timeout {
                        id: hs_id,
                        method: "daemon.handshake".to_string(),
                        timeout: self.request_timeout,
                    };
                    sess.close_and_fail_pending(err.clone());
                    return Err(err);
                }
                Ok(Ok(0)) => {
                    let tail = sess.drain_stderr_tail().await;
                    let err = if !tail.is_empty() {
                        classify_ssh_disconnect(&tail)
                    } else {
                        TunnelError::Transport {
                            message: "remote daemon closed stdout".to_string(),
                            transient: true,
                        }
                    };
                    sess.close_and_fail_pending(err.clone());
                    return Err(err);
                }
                Ok(Err(io_err)) => {
                    let tail = sess.drain_stderr_tail().await;
                    let err = if !tail.is_empty() {
                        classify_ssh_disconnect(&tail)
                    } else {
                        TunnelError::Transport {
                            message: format!("remote daemon stdout read error: {io_err}"),
                            transient: true,
                        }
                    };
                    sess.close_and_fail_pending(err.clone());
                    return Err(err);
                }
                Ok(Ok(n)) => {
                    self.observe_rx_bytes(n as u64);
                    let Ok(text) = std::str::from_utf8(&line_buf) else {
                        continue;
                    };
                    let trimmed = text.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let Ok(resp) = serde_json::from_str::<RpcResponse>(trimmed) else {
                        continue;
                    };
                    if resp.id.as_u64() != Some(hs_id) {
                        continue;
                    }
                    if resp.protocol != PROTOCOL_VERSION {
                        let err = TunnelError::Protocol(format!(
                            "unexpected protocol '{}' from remote daemon",
                            resp.protocol
                        ));
                        sess.close_and_fail_pending(err.clone());
                        return Err(err);
                    }
                    if let Some(rpc_err) = resp.error {
                        let err = TunnelError::Rpc(rpc_err);
                        sess.close_and_fail_pending(err.clone());
                        return Err(err);
                    }
                    break resp.result.unwrap_or(Value::Null);
                }
            }
        };

        let hs: HandshakeResult = serde_json::from_value(hs_val).map_err(|e| {
            let err = TunnelError::Protocol(format!("invalid handshake reply: {e}"));
            sess.close_and_fail_pending(err.clone());
            err
        })?;
        if hs.protocol != PROTOCOL_VERSION || !hs.client_accepted {
            let err = TunnelError::Protocol(format!(
                "remote daemon rejected handshake (protocol={})",
                hs.protocol
            ));
            sess.close_and_fail_pending(err.clone());
            return Err(err);
        }
        *lock(&self.capabilities) = Some(hs.capabilities);
        Ok(sess)
    }

    async fn attempt_connect(&mut self, is_reconnect: bool) -> Result<(), TunnelError> {
        self.record_begin_connect();
        if is_reconnect {
            self.reconnect_attempts.fetch_add(1, Ordering::Relaxed);
        }
        match self.open_and_handshake().await {
            Ok(sess) => {
                self.session = Some(sess);
                if is_reconnect {
                    self.successful_reconnects.fetch_add(1, Ordering::Relaxed);
                }
                self.record_connected();
                Ok(())
            }
            Err(err) => {
                let cause = disconnect_cause_for_error(&err);
                self.record_disconnect(cause);
                Err(err)
            }
        }
    }

    async fn handle_session_drop(&mut self, fallback_msg: String) {
        let Some(mut sess) = self.session.take() else {
            return;
        };
        let tail = sess.drain_stderr_tail().await;
        let err = if !tail.is_empty() {
            classify_ssh_disconnect(&tail)
        } else {
            TunnelError::Transport {
                message: fallback_msg,
                transient: true,
            }
        };
        sess.close_and_fail_pending(err.clone());
        let cause = disconnect_cause_for_error(&err);
        self.record_disconnect(cause);
    }

    async fn dispatch_rpc(
        &mut self,
        method: String,
        params: Value,
        timeout: Duration,
        reply: oneshot::Sender<Result<Value, TunnelError>>,
    ) {
        if self.session.is_none() {
            let now = self.now_ms();
            let (state, retry_due, last_cause) = {
                let mut reg = lock(&self.supervisor_registry);
                let sup = reg.ensure_machine(&self.machine_id, self.posture, now);
                let snap = sup.snapshot(now);
                (snap.state, sup.retry_due(now), snap.last_disconnect_cause)
            };
            if state == MachineConnectionState::NeedsUpdate
                || last_cause == Some(DisconnectCause::HostKeyRejected)
            {
                let _ = reply.send(Err(TunnelError::Protocol(format!(
                    "automatic tunnel reconnect halted (state={state:?}, cause={last_cause:?})"
                ))));
                return;
            }
            if state == MachineConnectionState::NeedsLogin && !retry_due {
                let _ = reply.send(Err(TunnelError::Refused {
                    code: RefusalCode::SshAuthFailed,
                    message:
                        "SSH authentication requires sign-in; waiting for anti-fail2ban backoff"
                            .to_string(),
                }));
                return;
            }
            if !retry_due {
                let wait_ms = self.next_retry_delay().map_or(0, |d| d.as_millis() as u64);
                let _ = reply.send(Err(TunnelError::Transport {
                    message: format!("supervisor backoff active; next retry in {wait_ms}ms"),
                    transient: true,
                }));
                return;
            }
            if let Err(err) = self.attempt_connect(true).await {
                let _ = reply.send(Err(err));
                return;
            }
        }

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = RpcRequest {
            protocol: Some(PROTOCOL_VERSION.to_string()),
            id: Value::from(id),
            method,
            params,
            timeout_ms: Some(u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX)),
        };
        let encoded = match serde_json::to_string(&req) {
            Ok(s) => s,
            Err(e) => {
                let _ = reply.send(Err(TunnelError::Protocol(format!(
                    "serialize request: {e}"
                ))));
                return;
            }
        };

        let write_err = {
            let sess = self.session.as_mut().expect("session verified above");
            sess.pending.insert(id, reply);
            write_ndjson_frame(&mut sess.writer, &encoded).await.err()
        };

        if let Some(io_err) = write_err {
            self.handle_session_drop(format!("write failed: {io_err}"))
                .await;
        }
    }

    async fn send_keepalive_ping(&mut self) {
        let Some(sess) = self.session.as_mut() else {
            return;
        };
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let req = RpcRequest {
            protocol: Some(PROTOCOL_VERSION.to_string()),
            id: Value::from(id),
            method: "daemon.ping".to_string(),
            params: Value::Null,
            timeout_ms: Some(KEEPALIVE_PING_TIMEOUT.as_millis() as u64),
        };
        if let Ok(encoded) = serde_json::to_string(&req) {
            if let Err(io_err) = write_ndjson_frame(&mut sess.writer, &encoded).await {
                self.handle_session_drop(format!("keepalive write failed: {io_err}"))
                    .await;
            }
        }
    }

    async fn run_heartbeat_check(
        &mut self,
        now_ms: u64,
    ) -> (HeartbeatVerdict, Option<ReconnectDecision>) {
        let (verdict, decision, snap_if_dead) = {
            let mut reg = lock(&self.supervisor_registry);
            let sup = reg.ensure_machine(&self.machine_id, self.posture, now_ms);
            let (verdict, decision) = sup.poll_heartbeat(now_ms);
            let snap = decision.as_ref().map(|_| sup.snapshot(now_ms));
            (verdict, decision, snap)
        };
        match verdict {
            HeartbeatVerdict::Healthy => {}
            HeartbeatVerdict::SendKeepalive => {
                self.send_keepalive_ping().await;
            }
            HeartbeatVerdict::SilentLineDead { silent_for_ms } => {
                self.connected_flag.store(false, Ordering::Release);
                if let Some(mut stale) = self.session.take() {
                    stale.close_and_fail_pending(TunnelError::Transport {
                        message: format!("silent line timeout after {silent_for_ms}ms"),
                        transient: true,
                    });
                }
                if let Some(snap) = snap_if_dead {
                    self.notify_snapshot(snap);
                }
            }
        }
        (verdict, decision)
    }

    async fn run(mut self, mut cmd_rx: mpsc::Receiver<ActorCommand>) {
        let mut line_buf = Vec::with_capacity(4096);
        let mut stderr_chunk = [0u8; 1024];

        loop {
            if self.session.is_some() {
                let hb_delay = self
                    .next_heartbeat_delay()
                    .unwrap_or(Duration::from_secs(15));
                let hb_sleep = tokio::time::sleep_until(tokio::time::Instant::now() + hb_delay);
                tokio::pin!(hb_sleep);

                let has_stderr = self.session.as_ref().is_some_and(|s| {
                    s.stderr.is_some() && s.stderr_buf.len() < MAX_STDERR_CAPTURE_BYTES
                });

                enum ConnectedEvent {
                    Command(Option<ActorCommand>),
                    Stdout(std::io::Result<usize>),
                    Stderr(std::io::Result<usize>),
                    HeartbeatDue,
                }

                let event = {
                    let sess = self.session.as_mut().expect("session is Some");
                    tokio::select! {
                        cmd = cmd_rx.recv() => ConnectedEvent::Command(cmd),
                        res = read_bounded_line(&mut sess.reader, &mut line_buf) => ConnectedEvent::Stdout(res),
                        res = async {
                            match sess.stderr.as_mut() {
                                Some(se) => se.read(&mut stderr_chunk).await,
                                None => std::future::pending().await,
                            }
                        }, if has_stderr => ConnectedEvent::Stderr(res),
                        () = &mut hb_sleep => ConnectedEvent::HeartbeatDue,
                    }
                };

                match event {
                    ConnectedEvent::Command(None) => {
                        if let Some(mut sess) = self.session.take() {
                            sess.close_and_fail_pending(TunnelError::Closed);
                        }
                        self.connected_flag.store(false, Ordering::Release);
                        break;
                    }
                    ConnectedEvent::Command(Some(cmd)) => {
                        if self.handle_command(cmd).await {
                            break;
                        }
                    }
                    ConnectedEvent::Stdout(Ok(0)) => {
                        self.handle_session_drop("remote daemon closed stdout".to_string())
                            .await;
                    }
                    ConnectedEvent::Stdout(Err(io_err)) => {
                        self.handle_session_drop(format!(
                            "remote daemon stdout read error: {io_err}"
                        ))
                        .await;
                    }
                    ConnectedEvent::Stdout(Ok(n)) => {
                        self.observe_rx_bytes(n as u64);
                        if let Ok(text) = std::str::from_utf8(&line_buf) {
                            let trimmed = text.trim();
                            if !trimmed.is_empty() {
                                if let Ok(resp) = serde_json::from_str::<RpcResponse>(trimmed) {
                                    if let Some(id) = resp.id.as_u64() {
                                        let waiter = self
                                            .session
                                            .as_mut()
                                            .and_then(|s| s.pending.remove(&id));
                                        if let Some(tx) = waiter {
                                            let outcome = if resp.protocol != PROTOCOL_VERSION {
                                                Err(TunnelError::Protocol(format!(
                                                    "unexpected protocol '{}' from remote daemon",
                                                    resp.protocol
                                                )))
                                            } else if let Some(err) = resp.error {
                                                Err(TunnelError::Rpc(err))
                                            } else {
                                                Ok(resp.result.unwrap_or(Value::Null))
                                            };
                                            let _ = tx.send(outcome);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    ConnectedEvent::Stderr(Ok(0)) | ConnectedEvent::Stderr(Err(_)) => {
                        if let Some(sess) = self.session.as_mut() {
                            sess.stderr = None;
                        }
                    }
                    ConnectedEvent::Stderr(Ok(n)) => {
                        if let Some(sess) = self.session.as_mut() {
                            let take = n.min(
                                MAX_STDERR_CAPTURE_BYTES.saturating_sub(sess.stderr_buf.len()),
                            );
                            sess.stderr_buf.extend_from_slice(&stderr_chunk[..take]);
                            if sess.stderr_buf.len() >= MAX_STDERR_CAPTURE_BYTES {
                                sess.stderr = None;
                            }
                        }
                    }
                    ConnectedEvent::HeartbeatDue => {
                        let now = self.now_ms();
                        let _ = self.run_heartbeat_check(now).await;
                    }
                }
            } else {
                // Disconnected state: sleep until exact `next_retry_at_ms` deadline
                // (or wait indefinitely for commands if halted on NeedsUpdate / HostKeyRejected).
                let retry_delay = self.next_retry_delay();
                enum DisconnectedEvent {
                    Command(Option<ActorCommand>),
                    RetryDue,
                }
                let event = match retry_delay {
                    Some(delay) => {
                        let retry_sleep =
                            tokio::time::sleep_until(tokio::time::Instant::now() + delay);
                        tokio::pin!(retry_sleep);
                        tokio::select! {
                            cmd = cmd_rx.recv() => DisconnectedEvent::Command(cmd),
                            () = &mut retry_sleep => DisconnectedEvent::RetryDue,
                        }
                    }
                    None => DisconnectedEvent::Command(cmd_rx.recv().await),
                };

                match event {
                    DisconnectedEvent::Command(None) => break,
                    DisconnectedEvent::Command(Some(cmd)) => {
                        if self.handle_command(cmd).await {
                            break;
                        }
                    }
                    DisconnectedEvent::RetryDue => {
                        if let Err(err) = self.attempt_connect(true).await {
                            log::debug!(
                                target: "runner",
                                "async supervisor reconnect attempt failed for {}: {err}",
                                self.machine_id
                            );
                        }
                    }
                }
            }
        }
    }

    /// Handles an inbound [`ActorCommand`]. Returns `true` when the actor should exit.
    async fn handle_command(&mut self, cmd: ActorCommand) -> bool {
        match cmd {
            ActorCommand::Call {
                method,
                params,
                timeout,
                reply,
            } => {
                self.dispatch_rpc(method, params, timeout, reply).await;
                false
            }
            ActorCommand::ReconnectNow { reply } => {
                if self.session.is_some() {
                    let _ = reply.send(Ok(()));
                    return false;
                }
                let res = self.attempt_connect(true).await;
                let _ = reply.send(res);
                false
            }
            ActorCommand::SignInCompleted { exit_code } => {
                log::debug!(
                    target: "runner",
                    "interactive sign-in completed for {} (exit_code={exit_code:?}); resuming connection",
                    self.machine_id
                );
                let now = self.now_ms();
                let snap = {
                    let mut reg = lock(&self.supervisor_registry);
                    let sup = reg.ensure_machine(&self.machine_id, self.posture, now);
                    sup.on_interactive_signin_completed(now);
                    sup.snapshot(now)
                };
                self.notify_snapshot(snap);
                if self.session.is_none() {
                    let _ = self.attempt_connect(true).await;
                }
                false
            }
            ActorCommand::PollHeartbeat { now_ms, reply } => {
                let out = self.run_heartbeat_check(now_ms).await;
                let _ = reply.send(out);
                false
            }
            ActorCommand::TryReconnectIfDue { reply } => {
                if self.session.is_some() {
                    let _ = reply.send(Ok(false));
                    return false;
                }
                let now = self.now_ms();
                let due = {
                    let mut reg = lock(&self.supervisor_registry);
                    let sup = reg.ensure_machine(&self.machine_id, self.posture, now);
                    sup.state() != MachineConnectionState::Connected && sup.retry_due(now)
                };
                if !due {
                    let _ = reply.send(Ok(false));
                    return false;
                }
                let res = self.attempt_connect(true).await.map(|()| true);
                let _ = reply.send(res);
                false
            }
            ActorCommand::Shutdown { reply } => {
                if let Some(mut sess) = self.session.take() {
                    let id = self.next_id.fetch_add(1, Ordering::Relaxed);
                    let req = RpcRequest {
                        protocol: Some(PROTOCOL_VERSION.to_string()),
                        id: Value::from(id),
                        method: "daemon.shutdown".to_string(),
                        params: Value::Null,
                        timeout_ms: Some(500),
                    };
                    if let Ok(encoded) = serde_json::to_string(&req) {
                        let _ = tokio::time::timeout(
                            Duration::from_millis(200),
                            write_ndjson_frame(&mut sess.writer, &encoded),
                        )
                        .await;
                    }
                    sess.close_and_fail_pending(TunnelError::Closed);
                }
                self.connected_flag.store(false, Ordering::Release);
                let _ = reply.send(());
                true
            }
        }
    }
}

async fn write_ndjson_frame<W: AsyncWrite + Unpin + ?Sized>(
    writer: &mut W,
    encoded: &str,
) -> std::io::Result<()> {
    writer.write_all(encoded.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await
}

async fn read_bounded_line<R: AsyncBufRead + Unpin + ?Sized>(
    reader: &mut R,
    buf: &mut Vec<u8>,
) -> std::io::Result<usize> {
    buf.clear();
    let mut total = 0usize;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(total);
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let chunk = &available[..=pos];
            if total.saturating_add(chunk.len()) <= MAX_FRAME_BYTES {
                buf.extend_from_slice(chunk);
            }
            total = total.saturating_add(chunk.len());
            reader.consume(pos + 1);
            return Ok(total);
        }
        let len = available.len();
        if total.saturating_add(len) <= MAX_FRAME_BYTES {
            buf.extend_from_slice(available);
        }
        total = total.saturating_add(len);
        reader.consume(len);
    }
}

// ---------------------------------------------------------------------------
// Public RemoteWorkspaceClient handle
// ---------------------------------------------------------------------------

/// Multiplexed NDJSON client driving a remote `waylode daemon --serve-stdio`
/// through a per-machine async Tokio supervisor actor.
pub struct RemoteWorkspaceClient {
    runtime: tokio::runtime::Handle,
    cmd_tx: mpsc::Sender<ActorCommand>,
    request_timeout: Duration,
    machine_id: String,
    posture: RemotePosture,
    supervisor_registry: Arc<Mutex<MachineSupervisorRegistry>>,
    clock: TunnelClock,
    shutting_down: AtomicBool,
    connected_flag: Arc<AtomicBool>,
    reconnect_attempts: Arc<AtomicU64>,
    successful_reconnects: Arc<AtomicU64>,
    capabilities: Arc<Mutex<Option<Value>>>,
}

impl RemoteWorkspaceClient {
    /// Connects over strict OpenSSH using [`RemoteTunnelConfig`] and an
    /// injected `procguard`-backed [`ProcessSpawner`].
    pub fn connect_ssh_supervised(
        config: RemoteTunnelConfig,
        spawner: Arc<dyn ProcessSpawner>,
        machine_id: impl Into<String>,
        posture: RemotePosture,
        supervisor_registry: Arc<Mutex<MachineSupervisorRegistry>>,
        state_listener: Option<MachineStateListener>,
    ) -> Result<Self, TunnelError> {
        let timeout = config.request_timeout;
        let runtime = fallback_runtime_handle();
        let transport = Arc::new(SshTunnelTransport::with_runtime(
            config,
            spawner,
            runtime.clone(),
        )?);
        Self::connect_async_supervised_with_clock(
            transport,
            timeout,
            machine_id,
            posture,
            supervisor_registry,
            state_listener,
            Arc::new(system_now_ms),
            runtime,
        )
    }

    /// Connects using a legacy synchronous [`TunnelTransport`] (used by tests).
    pub fn connect_supervised_with_clock(
        transport: Arc<dyn TunnelTransport>,
        request_timeout: Duration,
        machine_id: impl Into<String>,
        posture: RemotePosture,
        supervisor_registry: Arc<Mutex<MachineSupervisorRegistry>>,
        state_listener: Option<MachineStateListener>,
        clock: TunnelClock,
    ) -> Result<Self, TunnelError> {
        let runtime = fallback_runtime_handle();
        let adapted: Arc<dyn AsyncTunnelTransport> = Arc::new(SyncTransportAdapter {
            inner: transport,
            runtime: runtime.clone(),
        });
        Self::connect_async_supervised_with_clock(
            adapted,
            request_timeout,
            machine_id,
            posture,
            supervisor_registry,
            state_listener,
            clock,
            runtime,
        )
    }

    /// Connects asynchronously using an [`AsyncTunnelTransport`] and spawns the
    /// per-machine Tokio actor on the current Tokio runtime.
    #[allow(clippy::too_many_arguments)]
    pub async fn connect_async(
        transport: Arc<dyn AsyncTunnelTransport>,
        request_timeout: Duration,
        machine_id: impl Into<String>,
        posture: RemotePosture,
        supervisor_registry: Arc<Mutex<MachineSupervisorRegistry>>,
        state_listener: Option<MachineStateListener>,
        clock: TunnelClock,
    ) -> Result<Self, TunnelError> {
        let runtime = tokio::runtime::Handle::current();
        Self::spawn_actor_async(
            transport,
            request_timeout,
            machine_id.into(),
            posture,
            supervisor_registry,
            state_listener,
            clock,
            runtime,
            true,
        )
        .await
    }

    /// Spawns a supervised per-machine actor that begins connecting in the
    /// background (or immediately fails/schedules backoff) without failing
    /// construction when the initial connect attempt fails.
    #[allow(clippy::too_many_arguments)]
    pub async fn spawn_supervised_actor(
        transport: Arc<dyn AsyncTunnelTransport>,
        request_timeout: Duration,
        machine_id: impl Into<String>,
        posture: RemotePosture,
        supervisor_registry: Arc<Mutex<MachineSupervisorRegistry>>,
        state_listener: Option<MachineStateListener>,
        clock: TunnelClock,
    ) -> Self {
        let runtime = tokio::runtime::Handle::current();
        Self::spawn_actor_async(
            transport,
            request_timeout,
            machine_id.into(),
            posture,
            supervisor_registry,
            state_listener,
            clock,
            runtime,
            false,
        )
        .await
        .expect("non-strict actor spawn never returns Err")
    }

    #[allow(clippy::too_many_arguments)]
    pub fn connect_async_supervised_with_clock(
        transport: Arc<dyn AsyncTunnelTransport>,
        request_timeout: Duration,
        machine_id: impl Into<String>,
        posture: RemotePosture,
        supervisor_registry: Arc<Mutex<MachineSupervisorRegistry>>,
        state_listener: Option<MachineStateListener>,
        clock: TunnelClock,
        runtime: tokio::runtime::Handle,
    ) -> Result<Self, TunnelError> {
        let mid = machine_id.into();
        let rt = runtime.clone();
        rt.block_on(Self::spawn_actor_async(
            transport,
            request_timeout,
            mid,
            posture,
            supervisor_registry,
            state_listener,
            clock,
            runtime,
            true,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    async fn spawn_actor_async(
        transport: Arc<dyn AsyncTunnelTransport>,
        request_timeout: Duration,
        machine_id: String,
        posture: RemotePosture,
        supervisor_registry: Arc<Mutex<MachineSupervisorRegistry>>,
        state_listener: Option<MachineStateListener>,
        clock: TunnelClock,
        runtime: tokio::runtime::Handle,
        fail_on_initial_error: bool,
    ) -> Result<Self, TunnelError> {
        let next_id = Arc::new(AtomicU64::new(1));
        let connected_flag = Arc::new(AtomicBool::new(false));
        let reconnect_attempts = Arc::new(AtomicU64::new(0));
        let successful_reconnects = Arc::new(AtomicU64::new(0));
        let capabilities = Arc::new(Mutex::new(None));

        let mut actor = ActorState {
            transport,
            request_timeout,
            machine_id: machine_id.clone(),
            posture,
            supervisor_registry: Arc::clone(&supervisor_registry),
            state_listener,
            clock: Arc::clone(&clock),
            next_id,
            connected_flag: Arc::clone(&connected_flag),
            reconnect_attempts: Arc::clone(&reconnect_attempts),
            successful_reconnects: Arc::clone(&successful_reconnects),
            capabilities: Arc::clone(&capabilities),
            session: None,
        };

        let initial_res = actor.attempt_connect(false).await;
        if let Err(err) = initial_res {
            if fail_on_initial_error {
                return Err(err);
            }
        }

        let (cmd_tx, cmd_rx) = mpsc::channel(64);
        runtime.spawn(actor.run(cmd_rx));

        Ok(Self {
            runtime,
            cmd_tx,
            request_timeout,
            machine_id,
            posture,
            supervisor_registry,
            clock,
            shutting_down: AtomicBool::new(false),
            connected_flag,
            reconnect_attempts,
            successful_reconnects,
            capabilities,
        })
    }

    /// Returns the current [`MachineStatusSnapshot`] from the supervisor registry.
    pub fn machine_snapshot(&self) -> MachineStatusSnapshot {
        let now = (self.clock)();
        let mut reg = lock(&self.supervisor_registry);
        reg.ensure_machine(&self.machine_id, self.posture, now)
            .snapshot(now)
    }

    pub fn stats(&self) -> TunnelStats {
        TunnelStats {
            connected: self.connected_flag.load(Ordering::Acquire),
            reconnect_attempts: self.reconnect_attempts.load(Ordering::Relaxed),
            successful_reconnects: self.successful_reconnects.load(Ordering::Relaxed),
        }
    }

    pub fn cached_capabilities(&self) -> Option<Value> {
        lock(&self.capabilities).clone()
    }

    /// Sends a multiplexed RPC request asynchronously through the machine actor.
    pub async fn call_async(
        &self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, TunnelError> {
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(TunnelError::Closed);
        }
        let timeout = timeout.unwrap_or(self.request_timeout);
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .send(ActorCommand::Call {
                method: method.to_string(),
                params,
                timeout,
                reply: reply_tx,
            })
            .await
            .map_err(|_| TunnelError::Closed)?;

        match tokio::time::timeout(timeout, reply_rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(TunnelError::Transport {
                message: "tunnel actor disconnected".to_string(),
                transient: true,
            }),
            Err(_) => Err(TunnelError::Timeout {
                id: 0,
                method: method.to_string(),
                timeout,
            }),
        }
    }

    /// Synchronous wrapper around [`Self::call_async`].
    pub fn call(
        &self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, TunnelError> {
        self.runtime
            .block_on(self.call_async(method, params, timeout))
    }

    /// Deserializes a typed RPC response from [`Self::call`].
    pub fn call_typed<T: DeserializeOwned>(
        &self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<T, TunnelError> {
        let val = self.call(method, params, timeout)?;
        serde_json::from_value(val)
            .map_err(|e| TunnelError::Protocol(format!("invalid {method} reply: {e}")))
    }

    /// Sends `daemon.ping` asynchronously.
    pub async fn ping_async(&self) -> Result<Value, TunnelError> {
        self.call_async("daemon.ping", Value::Null, None).await
    }

    /// Sends `daemon.ping` synchronously.
    pub fn ping(&self) -> Result<Value, TunnelError> {
        self.call("daemon.ping", Value::Null, None)
    }

    /// Triggers an immediate reconnect attempt on the machine actor.
    pub async fn reconnect_async(&self) -> Result<(), TunnelError> {
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(TunnelError::Closed);
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .send(ActorCommand::ReconnectNow { reply: reply_tx })
            .await
            .map_err(|_| TunnelError::Closed)?;
        reply_rx.await.map_err(|_| TunnelError::Closed)?
    }

    pub fn reconnect(&self) -> Result<(), TunnelError> {
        self.runtime.block_on(self.reconnect_async())
    }

    /// Attempts a reconnect if the supervisor reports a retry is due.
    pub fn try_reconnect_if_due(&self) -> Result<bool, TunnelError> {
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(TunnelError::Closed);
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        self.runtime.block_on(async {
            self.cmd_tx
                .send(ActorCommand::TryReconnectIfDue { reply: reply_tx })
                .await
                .map_err(|_| TunnelError::Closed)?;
            reply_rx.await.map_err(|_| TunnelError::Closed)?
        })
    }

    /// Polls the silent-line watchdog at `now_ms`.
    pub fn poll_heartbeat(&self, now_ms: u64) -> (HeartbeatVerdict, Option<ReconnectDecision>) {
        if self.shutting_down.load(Ordering::Acquire) {
            return (HeartbeatVerdict::Healthy, None);
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        self.runtime
            .block_on(async {
                self.cmd_tx
                    .send(ActorCommand::PollHeartbeat {
                        now_ms,
                        reply: reply_tx,
                    })
                    .await
                    .ok()?;
                reply_rx.await.ok()
            })
            .unwrap_or((HeartbeatVerdict::Healthy, None))
    }

    pub fn poll_heartbeat_now(&self) -> (HeartbeatVerdict, Option<ReconnectDecision>) {
        self.poll_heartbeat((self.clock)())
    }

    /// Invokes [`build_interactive_signin_command`], spawns a user-visible PTY
    /// via `launcher`, and watches for PTY exit on the Tokio runtime to notify
    /// the machine actor and immediately resume connection attempts.
    pub async fn start_interactive_signin(
        &self,
        req: &InteractiveSignInRequest,
        launcher: &dyn InteractiveSignInLauncher,
    ) -> Result<String, TunnelError> {
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(TunnelError::Closed);
        }
        let spec = build_interactive_signin_command(
            &req.ssh_program,
            &req.destination,
            &req.control_dir_base,
            req.config_file.as_deref(),
            req.known_hosts_file.as_deref(),
        )
        .map_err(|r| TunnelError::Refused {
            code: r.code,
            message: r.message,
        })?;

        let handle = launcher.spawn_signin_pty(&self.machine_id, spec)?;
        let pty_id = handle.pty_id;
        let exit_rx = handle.exit_rx;
        let cmd_tx = self.cmd_tx.clone();
        self.runtime.spawn(async move {
            let exit_code = exit_rx.await.ok().flatten();
            let _ = cmd_tx
                .send(ActorCommand::SignInCompleted { exit_code })
                .await;
        });
        Ok(pty_id)
    }

    /// Notifies the machine actor that an external interactive sign-in PTY exited.
    pub fn notify_signin_completed(&self, exit_code: Option<i32>) {
        if self.shutting_down.load(Ordering::Acquire) {
            return;
        }
        let _ = self
            .cmd_tx
            .try_send(ActorCommand::SignInCompleted { exit_code });
    }

    /// Gracefully shuts down the actor, remote daemon, and SSH child process.
    pub async fn shutdown_async(&self) {
        if self.shutting_down.swap(true, Ordering::AcqRel) {
            return;
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(ActorCommand::Shutdown { reply: reply_tx })
            .await
            .is_ok()
        {
            let _ = tokio::time::timeout(Duration::from_secs(2), reply_rx).await;
        }
    }

    pub fn shutdown(&self) {
        if self.shutting_down.swap(true, Ordering::AcqRel) {
            return;
        }
        let (reply_tx, reply_rx) = oneshot::channel();
        let tx = self.cmd_tx.clone();
        if tokio::runtime::Handle::try_current().is_ok() {
            // Avoid nested `block_on` if dropped inside an async context.
            let _ = tx.try_send(ActorCommand::Shutdown { reply: reply_tx });
        } else {
            self.runtime.block_on(async {
                if tx
                    .send(ActorCommand::Shutdown { reply: reply_tx })
                    .await
                    .is_ok()
                {
                    let _ = tokio::time::timeout(Duration::from_secs(2), reply_rx).await;
                }
            });
        }
    }
}

impl Drop for RemoteWorkspaceClient {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn handshake_ok_line(id: u64) -> String {
        format!(
            "{}\n",
            json!({
                "protocol": PROTOCOL_VERSION,
                "id": id,
                "result": {
                    "protocol": PROTOCOL_VERSION,
                    "client_accepted": true,
                    "capabilities": { "ptyd": true }
                }
            })
        )
    }

    fn ping_ok_line(id: u64) -> String {
        format!(
            "{}\n",
            json!({
                "protocol": PROTOCOL_VERSION,
                "id": id,
                "result": { "ok": true }
            })
        )
    }

    fn spawn_mock_daemon_server(
        mut server_rx: tokio::io::DuplexStream,
        mut server_tx: tokio::io::DuplexStream,
        silent_after_handshake: bool,
    ) {
        tokio::spawn(async move {
            let mut reader = tokio::io::BufReader::new(&mut server_rx);
            let mut line = String::new();
            while let Ok(n) = reader.read_line(&mut line).await {
                if n == 0 {
                    break;
                }
                let trimmed = line.trim();
                if let Ok(req) = serde_json::from_str::<RpcRequest>(trimmed) {
                    let id = req.id.as_u64().unwrap_or(1);
                    if req.method == "daemon.handshake" {
                        let _ = server_tx.write_all(handshake_ok_line(id).as_bytes()).await;
                        if silent_after_handshake {
                            // Keep stream open without sending any bytes to trigger SilentLineDead.
                            std::future::pending::<()>().await;
                        }
                    } else if req.method == "daemon.ping" {
                        let _ = server_tx.write_all(ping_ok_line(id).as_bytes()).await;
                    } else if req.method == "daemon.shutdown" {
                        break;
                    }
                }
                line.clear();
            }
        });
    }

    fn tokio_virtual_clock(base: tokio::time::Instant) -> TunnelClock {
        Arc::new(move || {
            let elapsed = tokio::time::Instant::now().saturating_duration_since(base);
            1_000u64.saturating_add(u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        })
    }

    #[test]
    fn ssh_command_spec_enforces_hardening_and_control_master_no() {
        let mut cfg = RemoteTunnelConfig::new("buildbox.internal");
        cfg.remote_repo = Some("/srv/repo".to_string());
        let spec = cfg.build_ssh_command_spec().unwrap();
        let has_opt = |opt: &str| spec.args.windows(2).any(|w| w[0] == "-o" && w[1] == opt);
        assert!(has_opt("StrictHostKeyChecking=yes"));
        assert!(has_opt("ForwardAgent=no"));
        assert!(has_opt("ForwardX11=no"));
        assert!(has_opt("ClearAllForwardings=yes"));
        assert!(has_opt("PermitLocalCommand=no"));
        assert!(has_opt("BatchMode=yes"));
        assert!(has_opt("ControlMaster=no"));
        assert!(!has_opt("ControlMaster=yes"));
        assert!(spec.args.contains(&"--".to_string()));

        let bad_dest = RemoteTunnelConfig::new("-oProxyCommand=evil");
        assert!(matches!(
            bad_dest.validate(),
            Err(TunnelError::Refused {
                code: RefusalCode::InvalidConfig,
                ..
            })
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn exact_backoff_firing_at_0ms_250ms_500ms() {
        struct CountingFailTransport {
            attempts: Arc<AtomicUsize>,
            succeed_on: usize,
        }
        impl AsyncTunnelTransport for CountingFailTransport {
            fn open_async(&self) -> Result<AsyncTransportStream, TunnelError> {
                let n = self.attempts.fetch_add(1, Ordering::SeqCst) + 1;
                if n < self.succeed_on {
                    return Err(TunnelError::Transport {
                        message: "connection reset by peer".to_string(),
                        transient: true,
                    });
                }
                let (c_w, s_r) = tokio::io::duplex(16 * 1024);
                let (s_w, c_r) = tokio::io::duplex(16 * 1024);
                spawn_mock_daemon_server(s_r, s_w, false);
                Ok(AsyncTransportStream {
                    writer: Box::new(c_w),
                    reader: Box::new(tokio::io::BufReader::new(c_r)),
                    stderr: None,
                    close_hook: None,
                })
            }
        }

        let base = tokio::time::Instant::now();
        let clock = tokio_virtual_clock(base);
        let attempts = Arc::new(AtomicUsize::new(0));
        let transport = Arc::new(CountingFailTransport {
            attempts: Arc::clone(&attempts),
            succeed_on: 4, // 1 initial fail -> 0ms fast retry (2) -> 250ms (3) -> 500ms (4, succeeds!)
        });
        let reg = Arc::new(Mutex::new(MachineSupervisorRegistry::new()));

        let client = RemoteWorkspaceClient::spawn_supervised_actor(
            transport,
            Duration::from_secs(5),
            "m-backoff",
            RemotePosture::Ungated,
            Arc::clone(&reg),
            None,
            clock,
        )
        .await;

        // Initial attempt (1) failed -> fast retry scheduled at 0ms.
        assert_eq!(attempts.load(Ordering::SeqCst), 1);

        // Yield at t=0ms -> fast retry (attempt 2) fires immediately, fails, schedules 250ms.
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(1)).await;
        tokio::task::yield_now().await;
        assert_eq!(attempts.load(Ordering::SeqCst), 2);

        // At t=240ms (before 250ms): attempt 3 has NOT fired yet.
        tokio::time::advance(Duration::from_millis(239)).await;
        tokio::task::yield_now().await;
        assert_eq!(attempts.load(Ordering::SeqCst), 2);

        // At t=251ms: attempt 3 fires, fails, schedules 500ms.
        tokio::time::advance(Duration::from_millis(15)).await;
        tokio::task::yield_now().await;
        assert_eq!(attempts.load(Ordering::SeqCst), 3);

        // At t=251+480ms (before 500ms): attempt 4 has NOT fired yet.
        tokio::time::advance(Duration::from_millis(480)).await;
        tokio::task::yield_now().await;
        assert_eq!(attempts.load(Ordering::SeqCst), 3);

        // Cross 500ms -> attempt 4 fires and connects!
        tokio::time::advance(Duration::from_millis(25)).await;
        tokio::task::yield_now().await;
        assert_eq!(attempts.load(Ordering::SeqCst), 4);
        assert_eq!(
            client.machine_snapshot().state,
            MachineConnectionState::Connected
        );
        assert!(client.stats().connected);
        client.shutdown_async().await;
    }

    #[tokio::test(start_paused = true)]
    async fn bounded_stderr_classifies_auth_denied_and_host_key_rejected() {
        struct StderrEofTransport {
            stderr_msg: &'static str,
        }
        impl AsyncTunnelTransport for StderrEofTransport {
            fn open_async(&self) -> Result<AsyncTransportStream, TunnelError> {
                let (c_w, _s_r) = tokio::io::duplex(1024);
                let (_s_w, c_r) = tokio::io::duplex(1024); // immediate EOF on stdout
                let (mut se_w, se_r) = tokio::io::duplex(4096);
                let msg = self.stderr_msg;
                tokio::spawn(async move {
                    let _ = se_w.write_all(msg.as_bytes()).await;
                    let _ = se_w.shutdown().await;
                });
                Ok(AsyncTransportStream {
                    writer: Box::new(c_w),
                    reader: Box::new(tokio::io::BufReader::new(c_r)),
                    stderr: Some(Box::new(se_r)),
                    close_hook: None,
                })
            }
        }

        // 1. AuthDenied -> Refused(SshAuthFailed), NeedsLogin, 2m anti-fail2ban backoff.
        let base = tokio::time::Instant::now();
        let reg1 = Arc::new(Mutex::new(MachineSupervisorRegistry::new()));
        let err1 = RemoteWorkspaceClient::connect_async(
            Arc::new(StderrEofTransport {
                stderr_msg: "user@box: Permission denied (publickey,keyboard-interactive).\n",
            }),
            Duration::from_secs(5),
            "m-auth",
            RemotePosture::Ungated,
            Arc::clone(&reg1),
            None,
            tokio_virtual_clock(base),
        )
        .await
        .err()
        .expect("auth denied must fail");
        assert!(matches!(
            err1,
            TunnelError::Refused {
                code: RefusalCode::SshAuthFailed,
                ..
            }
        ));
        let snap1 = lock(&reg1).snapshot("m-auth", 1_000).unwrap();
        assert_eq!(snap1.state, MachineConnectionState::NeedsLogin);
        assert_eq!(
            snap1.last_disconnect_cause,
            Some(DisconnectCause::AuthDenied)
        );
        assert_eq!(snap1.next_retry_after_ms, Some(120_000));

        // 2. HostKeyRejected -> Refused(HostKeyChanged), Unreachable, retries halted (None).
        let reg2 = Arc::new(Mutex::new(MachineSupervisorRegistry::new()));
        let err2 = RemoteWorkspaceClient::connect_async(
            Arc::new(StderrEofTransport {
                stderr_msg: "@@@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @@@\n",
            }),
            Duration::from_secs(5),
            "m-hostkey",
            RemotePosture::Ungated,
            Arc::clone(&reg2),
            None,
            tokio_virtual_clock(base),
        )
        .await
        .err()
        .expect("host key changed must fail");
        assert!(matches!(
            err2,
            TunnelError::Refused {
                code: RefusalCode::HostKeyChanged,
                ..
            }
        ));
        let snap2 = lock(&reg2).snapshot("m-hostkey", 1_000).unwrap();
        assert_eq!(snap2.state, MachineConnectionState::Unreachable);
        assert_eq!(
            snap2.last_disconnect_cause,
            Some(DisconnectCause::HostKeyRejected)
        );
        assert_eq!(snap2.next_retry_after_ms, None);
    }

    #[tokio::test(start_paused = true)]
    async fn silent_line_dead_reaps_child_and_transitions_to_unreachable() {
        struct SilentLineTransport {
            reaped: Arc<AtomicBool>,
            opens: Arc<AtomicUsize>,
        }
        impl AsyncTunnelTransport for SilentLineTransport {
            fn open_async(&self) -> Result<AsyncTransportStream, TunnelError> {
                let n = self.opens.fetch_add(1, Ordering::SeqCst);
                if n > 0 {
                    // Fail reconnect so we can inspect the SilentLineTimeout state cleanly.
                    return Err(TunnelError::Refused {
                        code: RefusalCode::HostKeyUnknown,
                        message: "Host key verification failed.".to_string(),
                    });
                }
                let (c_w, s_r) = tokio::io::duplex(16 * 1024);
                let (s_w, c_r) = tokio::io::duplex(16 * 1024);
                spawn_mock_daemon_server(s_r, s_w, true);
                let reaped = Arc::clone(&self.reaped);
                Ok(AsyncTransportStream {
                    writer: Box::new(c_w),
                    reader: Box::new(tokio::io::BufReader::new(c_r)),
                    stderr: None,
                    close_hook: Some(Box::new(move || {
                        reaped.store(true, Ordering::SeqCst);
                    })),
                })
            }
        }

        let base = tokio::time::Instant::now();
        let reaped = Arc::new(AtomicBool::new(false));
        let opens = Arc::new(AtomicUsize::new(0));
        let observed = Arc::new(Mutex::new(Vec::<MachineConnectionState>::new()));
        let obs_clone = Arc::clone(&observed);
        let reg = Arc::new(Mutex::new(MachineSupervisorRegistry::new()));

        let client = RemoteWorkspaceClient::connect_async(
            Arc::new(SilentLineTransport {
                reaped: Arc::clone(&reaped),
                opens: Arc::clone(&opens),
            }),
            Duration::from_secs(5),
            "m-silent",
            RemotePosture::Ungated,
            Arc::clone(&reg),
            Some(Arc::new(move |snap| {
                lock(&obs_clone).push(snap.state);
            })),
            tokio_virtual_clock(base),
        )
        .await
        .unwrap();

        assert_eq!(
            client.machine_snapshot().state,
            MachineConnectionState::Connected
        );
        assert!(!reaped.load(Ordering::SeqCst));

        // Advance past 15s (keepalive ping sent, daemon silent) and past 60s (SilentLineDead).
        tokio::time::advance(Duration::from_secs(61)).await;
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(10)).await;
        tokio::task::yield_now().await;

        assert!(
            reaped.load(Ordering::SeqCst),
            "SilentLineDead must invoke close_hook to reap stale SSH child"
        );
        assert!(
            lock(&observed).contains(&MachineConnectionState::Unreachable),
            "state listener must observe Unreachable after SilentLineDead"
        );
        client.shutdown_async().await;
    }

    #[cfg(unix)]
    #[tokio::test(start_paused = true)]
    async fn interactive_signin_spawns_pty_and_resumes_connection_on_exit() {
        struct AuthThenSuccessTransport {
            signed_in: Arc<AtomicBool>,
        }
        impl AsyncTunnelTransport for AuthThenSuccessTransport {
            fn open_async(&self) -> Result<AsyncTransportStream, TunnelError> {
                if !self.signed_in.load(Ordering::SeqCst) {
                    return Err(TunnelError::Refused {
                        code: RefusalCode::SshAuthFailed,
                        message: "Permission denied (publickey).".to_string(),
                    });
                }
                let (c_w, s_r) = tokio::io::duplex(16 * 1024);
                let (s_w, c_r) = tokio::io::duplex(16 * 1024);
                spawn_mock_daemon_server(s_r, s_w, false);
                Ok(AsyncTransportStream {
                    writer: Box::new(c_w),
                    reader: Box::new(tokio::io::BufReader::new(c_r)),
                    stderr: None,
                    close_hook: None,
                })
            }
        }

        struct FakeSignInLauncher {
            exit_tx_slot: Mutex<Option<oneshot::Sender<Option<i32>>>>,
            captured_spec: Mutex<Option<InteractiveSignInSpec>>,
        }
        impl InteractiveSignInLauncher for FakeSignInLauncher {
            fn spawn_signin_pty(
                &self,
                _machine_id: &str,
                spec: InteractiveSignInSpec,
            ) -> Result<SignInPtyHandle, TunnelError> {
                *lock(&self.captured_spec) = Some(spec);
                let (tx, rx) = oneshot::channel();
                *lock(&self.exit_tx_slot) = Some(tx);
                Ok(SignInPtyHandle {
                    pty_id: "pty-signin-1".to_string(),
                    exit_rx: rx,
                })
            }
        }

        let base = tokio::time::Instant::now();
        let signed_in = Arc::new(AtomicBool::new(false));
        let reg = Arc::new(Mutex::new(MachineSupervisorRegistry::new()));
        let client = RemoteWorkspaceClient::spawn_supervised_actor(
            Arc::new(AuthThenSuccessTransport {
                signed_in: Arc::clone(&signed_in),
            }),
            Duration::from_secs(5),
            "m-signin",
            RemotePosture::Ungated,
            Arc::clone(&reg),
            None,
            tokio_virtual_clock(base),
        )
        .await;

        assert_eq!(
            client.machine_snapshot().state,
            MachineConnectionState::NeedsLogin
        );

        let tmp = tempfile::Builder::new()
            .prefix("gp")
            .tempdir_in("/tmp")
            .unwrap();
        let launcher = FakeSignInLauncher {
            exit_tx_slot: Mutex::new(None),
            captured_spec: Mutex::new(None),
        };
        let pty_id = client
            .start_interactive_signin(
                &InteractiveSignInRequest {
                    ssh_program: PathBuf::from("/usr/bin/ssh"),
                    destination: "devbox".to_string(),
                    control_dir_base: tmp.path().to_path_buf(),
                    config_file: None,
                    known_hosts_file: None,
                },
                &launcher,
            )
            .await
            .unwrap();
        assert_eq!(pty_id, "pty-signin-1");
        let spec = lock(&launcher.captured_spec).clone().unwrap();
        assert!(spec
            .argv
            .windows(2)
            .any(|w| w[0] == "-o" && w[1] == "ControlMaster=yes"));
        assert!(spec
            .argv
            .windows(2)
            .any(|w| w[0] == "-o" && w[1] == "BatchMode=no"));

        // User completes sign-in -> PTY exits with 0 -> actor immediately connects!
        signed_in.store(true, Ordering::SeqCst);
        let exit_tx = lock(&launcher.exit_tx_slot).take().unwrap();
        let _ = exit_tx.send(Some(0));
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(10)).await;
        tokio::task::yield_now().await;

        assert_eq!(
            client.machine_snapshot().state,
            MachineConnectionState::Connected
        );
        assert!(client.ping_async().await.is_ok());
        client.shutdown_async().await;
    }

    #[tokio::test(start_paused = true)]
    async fn multiplexes_twelve_concurrent_machine_actors_on_one_runtime() {
        struct OkTransport;
        impl AsyncTunnelTransport for OkTransport {
            fn open_async(&self) -> Result<AsyncTransportStream, TunnelError> {
                let (c_w, s_r) = tokio::io::duplex(16 * 1024);
                let (s_w, c_r) = tokio::io::duplex(16 * 1024);
                spawn_mock_daemon_server(s_r, s_w, false);
                Ok(AsyncTransportStream {
                    writer: Box::new(c_w),
                    reader: Box::new(tokio::io::BufReader::new(c_r)),
                    stderr: None,
                    close_hook: None,
                })
            }
        }

        let base = tokio::time::Instant::now();
        let reg = Arc::new(Mutex::new(MachineSupervisorRegistry::new()));
        let mut clients = Vec::new();
        for idx in 0..12 {
            let client = RemoteWorkspaceClient::connect_async(
                Arc::new(OkTransport),
                Duration::from_secs(5),
                format!("machine-{idx}"),
                RemotePosture::Ungated,
                Arc::clone(&reg),
                None,
                tokio_virtual_clock(base),
            )
            .await
            .unwrap();
            clients.push(client);
        }

        for client in &clients {
            assert_eq!(
                client.machine_snapshot().state,
                MachineConnectionState::Connected
            );
            assert!(client.ping_async().await.is_ok());
        }
        for client in clients {
            client.shutdown_async().await;
        }
    }
}
