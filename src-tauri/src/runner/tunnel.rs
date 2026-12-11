//! Local client tunnel over strict SSH (`runner::ssh` / `ViaTransport::Ssh`)
//! driving remote `waylode daemon --serve-stdio` sessions with request-ID
//! multiplexing, bounded timeouts, and exponential reconnect on transient drops.

use crate::codeintel::{CodeintelEdge, CodeintelResponse, CodeintelSymbolHit};
use crate::daemon::protocol::{
    DaemonCapabilities, HandshakeResult, MaviFileDiffResult, MaviFingerprintResult, PingResult,
    PtydSessionsResult, RpcError, RpcRequest, RpcResponse, RunnerListSessionsResult,
    RunnerTmuxLivenessResult, WorktreesResult, MAX_FRAME_BYTES, PROTOCOL_VERSION,
};
use crate::engine::process::build_capture_command;
use crate::insights::InsightsSnapshot;
use crate::ndjson::{read_frame, FrameError};
use crate::procguard::{self, Registration};
use crate::runner::error::Code;
use crate::runner::ssh::{classify_failure, scrubbed_env_names};
use crate::runner::transport::via::ViaTransport;
use crate::runner::transport::{apply_no_window, valid_remote_dir, valid_ssh_destination};
use crate::supervisor;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::time::Duration;

/// Default RPC request timeout when callers do not override it.
pub const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(30);

/// Bounded exponential reconnect policy on transient SSH drops.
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

/// Configuration for connecting to a remote host over strict OpenSSH or any
/// validated [`ViaTransport`] jump transport.
#[derive(Debug, Clone)]
pub struct RemoteTunnelConfig {
    /// SSH host alias or `user@host` destination (validated strictly when `via` is `None`).
    pub destination: String,
    /// Optional explicit OpenSSH config file (`-F`).
    pub config_file: Option<PathBuf>,
    /// Optional pinned `known_hosts` file (`UserKnownHostsFile`).
    pub known_hosts_file: Option<PathBuf>,
    /// Optional `ssh` binary path override (applies to `ViaTransport::Ssh` only;
    /// defaults to `transport::default_ssh_path()`).
    pub ssh_binary: Option<PathBuf>,
    /// Optional explicit `--via` jump transport override. When `None`, defaults
    /// to strict [`ViaTransport::Ssh`].
    pub via: Option<ViaTransport>,
    /// Remote `waylode` binary name or path (defaults to `"waylode"`).
    pub remote_binary: String,
    /// Optional remote repository path passed as `--repo <path>`.
    pub remote_repo: Option<String>,
    /// Default RPC timeout.
    pub request_timeout: Duration,
    /// Reconnect policy after transient SSH drops.
    pub reconnect_policy: ReconnectPolicy,
}

impl RemoteTunnelConfig {
    pub fn new(destination: impl Into<String>) -> Self {
        Self {
            destination: destination.into(),
            config_file: None,
            known_hosts_file: None,
            ssh_binary: None,
            via: None,
            remote_binary: "waylode".to_string(),
            remote_repo: None,
            request_timeout: DEFAULT_RPC_TIMEOUT,
            reconnect_policy: ReconnectPolicy::default(),
        }
    }

    /// Constructs a tunnel configuration backed by any validated [`ViaTransport`]
    /// (`ssh`, `fly ssh console`, `wsl.exe`, `kubectl exec`, or `docker exec`).
    pub fn with_via(via: ViaTransport) -> Self {
        let destination = match &via {
            ViaTransport::Ssh { destination, .. } => destination.clone(),
            other => other.kind_name().to_string(),
        };
        Self {
            destination,
            config_file: None,
            known_hosts_file: None,
            ssh_binary: None,
            via: Some(via),
            remote_binary: "waylode".to_string(),
            remote_repo: None,
            request_timeout: DEFAULT_RPC_TIMEOUT,
            reconnect_policy: ReconnectPolicy::default(),
        }
    }

    /// Validates destination, remote binary/repo strings, and the active [`ViaTransport`]
    /// before building any command line.
    pub fn validate(&self) -> Result<(), TunnelError> {
        if self.via.is_none() && !valid_ssh_destination(&self.destination) {
            return Err(TunnelError::Refused {
                code: Code::InvalidConfig,
                message: "invalid SSH destination for remote workspace tunnel".to_string(),
            });
        }
        if self.remote_binary.trim().is_empty()
            || self.remote_binary.contains('\0')
            || self.remote_binary.chars().any(char::is_control)
        {
            return Err(TunnelError::Refused {
                code: Code::InvalidConfig,
                message: "invalid remote waylode binary name".to_string(),
            });
        }
        if let Some(repo) = &self.remote_repo {
            if !valid_remote_dir(repo) {
                return Err(TunnelError::Refused {
                    code: Code::InvalidConfig,
                    message: "invalid remote repository path for --repo".to_string(),
                });
            }
        }
        // Validate transport options (strict SSH known_hosts/config_file or --via variant).
        let via = self.via_transport();
        via.validate().map_err(|r| TunnelError::Refused {
            code: r.code,
            message: r.message,
        })?;
        Ok(())
    }

    /// Returns the effective [`ViaTransport`], defaulting to strict [`ViaTransport::Ssh`].
    pub fn via_transport(&self) -> ViaTransport {
        if let Some(via) = &self.via {
            return via.clone();
        }
        ViaTransport::Ssh {
            destination: self.destination.clone(),
            config_file: self.config_file.clone(),
            known_hosts_file: self.known_hosts_file.clone(),
        }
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
}

/// Errors returned by [`RemoteWorkspaceClient`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TunnelError {
    /// Refused locally or by strict SSH host-key/auth policy (non-transient).
    Refused { code: Code, message: String },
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

/// Live duplex stream pair for a single transport session.
pub struct TransportStream {
    pub writer: Box<dyn Write + Send>,
    pub reader: Box<dyn BufRead + Send>,
    pub close_hook: Option<Box<dyn FnOnce() + Send>>,
    /// Captured stderr tail from the underlying transport child process (e.g. OpenSSH)
    /// used to classify permanent host-key/auth refusals on disconnect.
    pub stderr_tail: Option<Arc<Mutex<String>>>,
}

/// Optional lifecycle observer callbacks attached to [`RemoteWorkspaceClient`]
/// so [`crate::runner::transport::supervisor::MachineSupervisor`] tracks inbound
/// traffic bytes and disconnect classifications.
#[derive(Clone, Default)]
pub struct TunnelObservers {
    pub on_rx_bytes: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    pub on_disconnect: Option<DisconnectObserver>,
}

/// Called with the classified disconnect and the transport's stderr tail.
pub type DisconnectObserver = Arc<dyn Fn(&TunnelError, Option<&str>) + Send + Sync>;

/// Pluggable transport factory so production uses strict SSH while tests can
/// inject deterministic in-process pipes/mocks.
pub trait TunnelTransport: Send + Sync {
    fn open(&self) -> Result<TransportStream, TunnelError>;
}

/// Hardened transport launching `waylode daemon --serve-stdio` over strict
/// `ViaTransport::Ssh` (default) or any other validated [`ViaTransport`] variant.
pub struct SshTunnelTransport {
    config: RemoteTunnelConfig,
}

impl SshTunnelTransport {
    pub fn new(config: RemoteTunnelConfig) -> Result<Self, TunnelError> {
        config.validate()?;
        Ok(Self { config })
    }

    /// Builds the hardened transport command specification without spawning it.
    pub fn command_spec(
        &self,
    ) -> Result<crate::runner::transport::via::TransportCommandSpec, TunnelError> {
        self.config.validate()?;
        let remote_argv = self.config.remote_argv();
        let via = self.config.via_transport();
        let mut spec = via
            .build_pipe_command(&remote_argv)
            .map_err(|r| TunnelError::Refused {
                code: r.code,
                message: r.message,
            })?;
        if matches!(via, ViaTransport::Ssh { .. }) {
            if let Some(ssh) = &self.config.ssh_binary {
                spec.program = ssh.to_string_lossy().into_owned();
            }
        }
        Ok(spec)
    }
}

impl TunnelTransport for SshTunnelTransport {
    fn open(&self) -> Result<TransportStream, TunnelError> {
        let spec = self.command_spec()?;
        let arg_refs: Vec<&str> = spec.args.iter().map(String::as_str).collect();
        let path_var = std::env::var_os("PATH");
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));

        // Use the spawn_seam-compliant builder (`process::build_capture_command`)
        // and scrub all Waylode/GitPulse/session tokens before `procguard::spawn`.
        let mut cmd = build_capture_command(
            &spec.program,
            &arg_refs,
            None,
            &[],
            path_var.as_deref(),
            home.as_deref(),
        );
        apply_no_window(&mut cmd);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        for name in spec
            .scrubbed_env
            .iter()
            .cloned()
            .chain(scrubbed_env_names())
        {
            cmd.env_remove(&name);
        }
        for (name, _) in std::env::vars_os() {
            let lossy = name.to_string_lossy();
            if lossy.starts_with("GITPULSE_") || lossy.starts_with("WAYLODE_") {
                cmd.env_remove(&name);
            }
        }

        let (mut child, registration) = procguard::spawn(
            &mut cmd,
            "waylode-remote-daemon-ssh",
            crate::procguard::Ownership::Owned,
        )
        .map_err(|e| TunnelError::Transport {
            message: format!("failed to spawn strict ssh tunnel: {e}"),
            transient: false,
        })?;

        let Some(stdin) = child.stdin.take() else {
            reap_ssh_child(&mut child, &registration);
            return Err(TunnelError::Transport {
                message: "ssh child stdin unavailable".to_string(),
                transient: false,
            });
        };
        let Some(stdout) = child.stdout.take() else {
            reap_ssh_child(&mut child, &registration);
            return Err(TunnelError::Transport {
                message: "ssh child stdout unavailable".to_string(),
                transient: false,
            });
        };
        let stderr_tail = Arc::new(Mutex::new(String::new()));
        let stderr_done = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
        if let Some(stderr) = child.stderr.take() {
            let tail_sink = Arc::clone(&stderr_tail);
            let done_signal = Arc::clone(&stderr_done);
            let spawned = supervisor::spawn_one_of_many(
                "ssh-tunnel-stderr",
                "ssh tunnel stderr drain",
                move || {
                    use std::io::Read as _;
                    let mut buf = Vec::new();
                    let _ = stderr.take(16 * 1024).read_to_end(&mut buf);
                    let text = crate::runner::ssh::stderr_tail(&buf);
                    *tail_sink.lock().unwrap_or_else(PoisonError::into_inner) = text;
                    let (lock, cvar) = &*done_signal;
                    *lock.lock().unwrap_or_else(PoisonError::into_inner) = true;
                    cvar.notify_all();
                },
            );
            if spawned.is_err() {
                let (lock, cvar) = &*stderr_done;
                *lock.lock().unwrap_or_else(PoisonError::into_inner) = true;
                cvar.notify_all();
            }
        } else {
            let (lock, cvar) = &*stderr_done;
            *lock.lock().unwrap_or_else(PoisonError::into_inner) = true;
            cvar.notify_all();
        }

        let child_slot = Arc::new(Mutex::new(Some((child, registration))));
        let close_slot = Arc::clone(&child_slot);
        let close_done = Arc::clone(&stderr_done);
        let close_hook: Box<dyn FnOnce() + Send> = Box::new(move || {
            if let Some((mut child, registration)) = close_slot
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
            {
                reap_ssh_child(&mut child, &registration);
            }
            let (lock, cvar) = &*close_done;
            let guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
            if !*guard {
                let _ = cvar.wait_timeout(guard, Duration::from_millis(250));
            }
        });

        Ok(TransportStream {
            writer: Box::new(BufWriter::new(stdin)),
            reader: Box::new(BufReader::new(stdout)),
            close_hook: Some(close_hook),
            stderr_tail: Some(stderr_tail),
        })
    }
}

fn reap_ssh_child(child: &mut Child, registration: &Registration) {
    let _ = registration.stop_and_reap(child, Duration::from_millis(500));
}

/// Inspects an OpenSSH stderr snippet and classifies non-transient security/auth refusals.
pub fn classify_ssh_disconnect(stderr: &str) -> TunnelError {
    let refusal = classify_failure(stderr);
    let transient = matches!(refusal.code, Code::RunnerUnreachable);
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

type PendingMap = Arc<Mutex<HashMap<u64, mpsc::SyncSender<Result<Value, TunnelError>>>>>;

struct ActiveSession {
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    pending: PendingMap,
    alive: Arc<AtomicBool>,
    close_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    stderr_tail: Option<Arc<Mutex<String>>>,
    last_disconnect_error: Mutex<Option<TunnelError>>,
}

impl ActiveSession {
    fn run_close_hook(&self) {
        if let Some(hook) = lock(&self.close_hook).take() {
            hook();
        }
    }

    fn read_stderr_tail(&self) -> Option<String> {
        let sink = self.stderr_tail.as_ref()?;
        // Give the background stderr drain thread a brief bounded moment to
        // finish copying after the child process exits.
        for _ in 0..5 {
            let text = lock(sink).clone();
            if !text.trim().is_empty() {
                return Some(text);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let text = lock(sink).clone();
        if text.trim().is_empty() {
            None
        } else {
            Some(text)
        }
    }

    fn disconnect_error_or(&self, fallback: TunnelError) -> TunnelError {
        if let Some(existing) = lock(&self.last_disconnect_error).clone() {
            return existing;
        }
        if let Some(tail) = self.read_stderr_tail() {
            let classified = classify_ssh_disconnect(&tail);
            *lock(&self.last_disconnect_error) = Some(classified.clone());
            return classified;
        }
        fallback
    }

    fn close(&self, error: TunnelError) {
        {
            let mut slot = lock(&self.last_disconnect_error);
            if slot.is_none() {
                *slot = Some(error.clone());
            }
        }
        self.alive.store(false, Ordering::Release);
        self.run_close_hook();
        let waiters: Vec<_> = lock(&self.pending).drain().collect();
        for (_, tx) in waiters {
            let _ = tx.send(Err(error.clone()));
        }
    }
}

/// Snapshot of client connection and reconnect telemetry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelStats {
    pub connected: bool,
    pub reconnect_attempts: u64,
    pub successful_reconnects: u64,
}

/// Multiplexed NDJSON client driving a remote `waylode daemon --serve-stdio`.
pub struct RemoteWorkspaceClient {
    transport: Arc<dyn TunnelTransport>,
    request_timeout: Duration,
    reconnect_policy: ReconnectPolicy,
    observers: TunnelObservers,
    next_id: AtomicU64,
    shutting_down: AtomicBool,
    session: Mutex<Option<Arc<ActiveSession>>>,
    reconnect_lock: Mutex<()>,
    capabilities: Mutex<Option<DaemonCapabilities>>,
    reconnect_attempts: AtomicU64,
    successful_reconnects: AtomicU64,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl RemoteWorkspaceClient {
    /// Connects over strict OpenSSH (or any validated [`ViaTransport`] configured
    /// on `config.via`) using [`RemoteTunnelConfig`] and completes the
    /// `waylode-daemon/v1` handshake.
    pub fn connect_ssh(config: RemoteTunnelConfig) -> Result<Self, TunnelError> {
        Self::connect_ssh_with_observers(config, TunnelObservers::default())
    }

    /// Connects using [`RemoteTunnelConfig`] with optional supervisor observers.
    pub fn connect_ssh_with_observers(
        config: RemoteTunnelConfig,
        observers: TunnelObservers,
    ) -> Result<Self, TunnelError> {
        let timeout = config.request_timeout;
        let policy = config.reconnect_policy.clone();
        let transport = Arc::new(SshTunnelTransport::new(config)?);
        Self::connect_with_transport_and_observers(transport, timeout, policy, observers)
    }

    /// Connects over any validated [`ViaTransport`] jump transport.
    pub fn connect_via(config: RemoteTunnelConfig) -> Result<Self, TunnelError> {
        Self::connect_ssh(config)
    }

    /// Connects using an arbitrary [`TunnelTransport`] (used by tests and custom transports).
    pub fn connect_with_transport(
        transport: Arc<dyn TunnelTransport>,
        request_timeout: Duration,
        reconnect_policy: ReconnectPolicy,
    ) -> Result<Self, TunnelError> {
        Self::connect_with_transport_and_observers(
            transport,
            request_timeout,
            reconnect_policy,
            TunnelObservers::default(),
        )
    }

    /// Connects using an arbitrary [`TunnelTransport`] with RX byte and disconnect observers.
    pub fn connect_with_transport_and_observers(
        transport: Arc<dyn TunnelTransport>,
        request_timeout: Duration,
        reconnect_policy: ReconnectPolicy,
        observers: TunnelObservers,
    ) -> Result<Self, TunnelError> {
        let client = Self {
            transport,
            request_timeout,
            reconnect_policy,
            observers,
            next_id: AtomicU64::new(1),
            shutting_down: AtomicBool::new(false),
            session: Mutex::new(None),
            reconnect_lock: Mutex::new(()),
            capabilities: Mutex::new(None),
            reconnect_attempts: AtomicU64::new(0),
            successful_reconnects: AtomicU64::new(0),
        };
        client.establish_initial()?;
        Ok(client)
    }

    /// Force-closes the currently active stream without shutting down the client
    /// permanently (e.g. when `HeartbeatWatchdog` declares a silent line dead).
    pub fn drop_active_session(&self, reason: TunnelError) {
        if let Some(session) = lock(&self.session).take() {
            session.close(reason);
        }
    }

    fn establish_initial(&self) -> Result<(), TunnelError> {
        let sess = self.open_and_handshake()?;
        *lock(&self.session) = Some(sess);
        Ok(())
    }

    fn open_and_handshake(&self) -> Result<Arc<ActiveSession>, TunnelError> {
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(TunnelError::Closed);
        }
        let stream = self.transport.open()?;
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));
        let session = Arc::new(ActiveSession {
            writer: Arc::new(Mutex::new(stream.writer)),
            pending: Arc::clone(&pending),
            alive: Arc::clone(&alive),
            close_hook: Mutex::new(stream.close_hook),
            stderr_tail: stream.stderr_tail,
            last_disconnect_error: Mutex::new(None),
        });

        let reader_session = Arc::clone(&session);
        let on_rx_bytes = self.observers.on_rx_bytes.clone();
        let on_disconnect = self.observers.on_disconnect.clone();
        let mut reader = stream.reader;
        supervisor::spawn_one_of_many(
            "remote-tunnel-reader",
            "remote workspace tunnel reader",
            move || loop {
                match read_frame(&mut reader, MAX_FRAME_BYTES) {
                    Ok(Some(line)) => {
                        if let Some(cb) = &on_rx_bytes {
                            cb((line.len() + 1) as u64);
                        }
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let Ok(resp) = serde_json::from_str::<RpcResponse>(trimmed) else {
                            continue;
                        };
                        let Some(id) = resp.id.as_u64() else {
                            continue;
                        };
                        let waiter = lock(&reader_session.pending).remove(&id);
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
                    Ok(None) => {
                        reader_session.run_close_hook();
                        let stderr_opt = reader_session.read_stderr_tail();
                        let disconnect_err = match stderr_opt.as_deref() {
                            Some(tail) => classify_ssh_disconnect(tail),
                            None => TunnelError::Transport {
                                message: "remote daemon closed stdout".to_string(),
                                transient: true,
                            },
                        };
                        if let Some(cb) = &on_disconnect {
                            cb(&disconnect_err, stderr_opt.as_deref());
                        }
                        reader_session.close(disconnect_err);
                        break;
                    }
                    Err(err @ (FrameError::TooLong(_) | FrameError::NotUtf8)) => {
                        let _ = err;
                        continue;
                    }
                    Err(FrameError::Io(io_err)) => {
                        reader_session.run_close_hook();
                        let stderr_opt = reader_session.read_stderr_tail();
                        let disconnect_err = match stderr_opt.as_deref() {
                            Some(tail) => classify_ssh_disconnect(tail),
                            None => TunnelError::Transport {
                                message: format!("remote daemon stdout read error: {io_err}"),
                                transient: true,
                            },
                        };
                        if let Some(cb) = &on_disconnect {
                            cb(&disconnect_err, stderr_opt.as_deref());
                        }
                        reader_session.close(disconnect_err);
                        break;
                    }
                }
            },
        )
        .map_err(|e| {
            session.close(TunnelError::Transport {
                message: format!("failed to spawn tunnel reader: {e}"),
                transient: false,
            });
            TunnelError::Transport {
                message: format!("failed to spawn tunnel reader: {e}"),
                transient: false,
            }
        })?;

        let hs_val = match self.call_on_session(
            &session,
            "daemon.handshake",
            json!({
                "client_name": "waylode",
                "client_version": env!("CARGO_PKG_VERSION"),
                "supported_protocols": [PROTOCOL_VERSION],
            }),
            self.request_timeout,
        ) {
            Ok(val) => val,
            Err(TunnelError::Rpc(rpc)) if rpc.kind == "protocol_mismatch" => {
                let err = TunnelError::Protocol(rpc.message);
                if let Some(cb) = &self.observers.on_disconnect {
                    cb(&err, None);
                }
                session.close(err.clone());
                return Err(err);
            }
            Err(err) => {
                session.close(err.clone());
                return Err(err);
            }
        };
        let hs: HandshakeResult = serde_json::from_value(hs_val)
            .map_err(|e| TunnelError::Protocol(format!("invalid handshake reply: {e}")))?;
        if hs.protocol != PROTOCOL_VERSION || !hs.client_accepted {
            let err = TunnelError::Protocol(format!(
                "remote daemon rejected handshake (protocol={})",
                hs.protocol
            ));
            if let Some(cb) = &self.observers.on_disconnect {
                cb(&err, None);
            }
            session.close(err.clone());
            return Err(err);
        }
        *lock(&self.capabilities) = Some(hs.capabilities);
        Ok(session)
    }

    fn current_or_reconnect(&self) -> Result<Arc<ActiveSession>, TunnelError> {
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(TunnelError::Closed);
        }
        if let Some(existing) = lock(&self.session).clone() {
            if existing.alive.load(Ordering::Acquire) {
                return Ok(existing);
            }
        }
        self.reconnect_bounded()
    }

    /// Reconnects using bounded exponential backoff when the underlying session dropped.
    pub fn reconnect(&self) -> Result<(), TunnelError> {
        self.reconnect_bounded().map(|_| ())
    }

    fn reconnect_bounded(&self) -> Result<Arc<ActiveSession>, TunnelError> {
        let _guard = lock(&self.reconnect_lock);
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(TunnelError::Closed);
        }
        if let Some(existing) = lock(&self.session).clone() {
            if existing.alive.load(Ordering::Acquire) {
                return Ok(existing);
            }
        }

        let max_attempts = self.reconnect_policy.max_attempts.max(1);
        let mut last_err = TunnelError::Transport {
            message: "disconnected".to_string(),
            transient: true,
        };

        for attempt in 0..max_attempts {
            if self.shutting_down.load(Ordering::Acquire) {
                return Err(TunnelError::Closed);
            }
            let delay = self.reconnect_policy.delay_for_attempt(attempt);
            if !delay.is_zero() {
                std::thread::sleep(delay);
            }
            if self.shutting_down.load(Ordering::Acquire) {
                return Err(TunnelError::Closed);
            }
            self.reconnect_attempts.fetch_add(1, Ordering::Relaxed);
            match self.open_and_handshake() {
                Ok(new_session) => {
                    *lock(&self.session) = Some(Arc::clone(&new_session));
                    self.successful_reconnects.fetch_add(1, Ordering::Relaxed);
                    return Ok(new_session);
                }
                Err(err) => {
                    let retryable = err.is_transient();
                    last_err = err;
                    if !retryable {
                        return Err(last_err);
                    }
                }
            }
        }

        Err(last_err)
    }

    fn call_on_session(
        &self,
        session: &Arc<ActiveSession>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, TunnelError> {
        if !session.alive.load(Ordering::Acquire) {
            return Err(session.disconnect_error_or(TunnelError::Transport {
                message: "session is disconnected".to_string(),
                transient: true,
            }));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::sync_channel(1);
        lock(&session.pending).insert(id, tx);

        let req = RpcRequest {
            protocol: Some(PROTOCOL_VERSION.to_string()),
            id: Value::from(id),
            method: method.to_string(),
            params,
            timeout_ms: Some(u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX)),
        };
        let encoded = match serde_json::to_string(&req) {
            Ok(s) => s,
            Err(e) => {
                lock(&session.pending).remove(&id);
                return Err(TunnelError::Protocol(format!("serialize request: {e}")));
            }
        };

        let write_res = {
            let mut writer = lock(&session.writer);
            writer
                .write_all(encoded.as_bytes())
                .and_then(|()| writer.write_all(b"\n"))
                .and_then(|()| writer.flush())
        };
        if let Err(err) = write_res {
            lock(&session.pending).remove(&id);
            let transport_err = session.disconnect_error_or(TunnelError::Transport {
                message: format!("write failed: {err}"),
                transient: true,
            });
            session.close(transport_err.clone());
            return Err(transport_err);
        }

        match rx.recv_timeout(timeout) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                lock(&session.pending).remove(&id);
                Err(TunnelError::Timeout {
                    id,
                    method: method.to_string(),
                    timeout,
                })
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                lock(&session.pending).remove(&id);
                Err(session.disconnect_error_or(TunnelError::Transport {
                    message: "tunnel reader disconnected".to_string(),
                    transient: true,
                }))
            }
        }
    }

    /// Sends a multiplexed RPC request, reconnecting transparently if the prior
    /// session dropped or hit a transient write/EOF error before a reply arrived.
    pub fn call(
        &self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, TunnelError> {
        let timeout = timeout.unwrap_or(self.request_timeout);
        let session = self.current_or_reconnect()?;
        match self.call_on_session(&session, method, params.clone(), timeout) {
            Ok(val) => Ok(val),
            Err(err) if err.is_transient() && !self.shutting_down.load(Ordering::Acquire) => {
                let recovered = self.reconnect_bounded()?;
                self.call_on_session(&recovered, method, params, timeout)
            }
            Err(err) => Err(err),
        }
    }

    pub fn cached_capabilities(&self) -> Option<DaemonCapabilities> {
        lock(&self.capabilities).clone()
    }

    pub fn stats(&self) -> TunnelStats {
        let connected = lock(&self.session)
            .as_ref()
            .is_some_and(|s| s.alive.load(Ordering::Acquire));
        TunnelStats {
            connected,
            reconnect_attempts: self.reconnect_attempts.load(Ordering::Relaxed),
            successful_reconnects: self.successful_reconnects.load(Ordering::Relaxed),
        }
    }

    pub fn ping(&self) -> Result<PingResult, TunnelError> {
        let val = self.call("daemon.ping", Value::Null, None)?;
        serde_json::from_value(val)
            .map_err(|e| TunnelError::Protocol(format!("invalid ping reply: {e}")))
    }

    pub fn capabilities(&self) -> Result<DaemonCapabilities, TunnelError> {
        let val = self.call("daemon.capabilities", Value::Null, None)?;
        let caps: DaemonCapabilities = serde_json::from_value(val)
            .map_err(|e| TunnelError::Protocol(format!("invalid capabilities reply: {e}")))?;
        *lock(&self.capabilities) = Some(caps.clone());
        Ok(caps)
    }

    pub fn workspace_insights(&self, repo_path: &str) -> Result<InsightsSnapshot, TunnelError> {
        let val = self.call(
            "workspace.insights",
            json!({ "repo_path": repo_path }),
            None,
        )?;
        serde_json::from_value(val)
            .map_err(|e| TunnelError::Protocol(format!("invalid insights reply: {e}")))
    }

    pub fn workspace_worktrees(&self, repo_path: &str) -> Result<WorktreesResult, TunnelError> {
        let val = self.call(
            "workspace.worktrees",
            json!({ "repo_path": repo_path }),
            None,
        )?;
        serde_json::from_value(val)
            .map_err(|e| TunnelError::Protocol(format!("invalid worktrees reply: {e}")))
    }

    pub fn codeintel_search(
        &self,
        repo_path: &str,
        query: &str,
        token_budget: Option<u32>,
    ) -> Result<CodeintelResponse<CodeintelSymbolHit>, TunnelError> {
        let val = self.call(
            "codeintel.search",
            json!({
                "repo_path": repo_path,
                "query": query,
                "token_budget": token_budget,
            }),
            None,
        )?;
        serde_json::from_value(val)
            .map_err(|e| TunnelError::Protocol(format!("invalid codeintel.search reply: {e}")))
    }

    pub fn codeintel_impact(
        &self,
        repo_path: &str,
        target: &str,
        token_budget: Option<u32>,
    ) -> Result<CodeintelResponse<CodeintelEdge>, TunnelError> {
        let val = self.call(
            "codeintel.impact",
            json!({
                "repo_path": repo_path,
                "target": target,
                "token_budget": token_budget,
            }),
            None,
        )?;
        serde_json::from_value(val)
            .map_err(|e| TunnelError::Protocol(format!("invalid codeintel.impact reply: {e}")))
    }

    pub fn ptyd_list_sessions(&self) -> Result<PtydSessionsResult, TunnelError> {
        let val = self.call("ptyd.list_sessions", Value::Null, None)?;
        serde_json::from_value(val)
            .map_err(|e| TunnelError::Protocol(format!("invalid ptyd.list_sessions reply: {e}")))
    }

    pub fn runner_tmux_liveness(
        &self,
        tmux_binary: Option<&str>,
        socket_name: Option<&str>,
    ) -> Result<RunnerTmuxLivenessResult, TunnelError> {
        let val = self.call(
            "runner.tmux_liveness",
            json!({
                "tmux_binary": tmux_binary,
                "socket_name": socket_name,
            }),
            None,
        )?;
        serde_json::from_value(val)
            .map_err(|e| TunnelError::Protocol(format!("invalid runner.tmux_liveness reply: {e}")))
    }

    pub fn runner_list_sessions(
        &self,
        tmux_binary: Option<&str>,
        socket_name: Option<&str>,
    ) -> Result<RunnerListSessionsResult, TunnelError> {
        let val = self.call(
            "runner.list_sessions",
            json!({
                "tmux_binary": tmux_binary,
                "socket_name": socket_name,
            }),
            None,
        )?;
        serde_json::from_value(val)
            .map_err(|e| TunnelError::Protocol(format!("invalid runner.list_sessions reply: {e}")))
    }

    pub fn mavi_file_diff(
        &self,
        repo_path: &str,
        path: &str,
    ) -> Result<MaviFileDiffResult, TunnelError> {
        let val = self.call(
            "mavi.file_diff",
            json!({
                "repo_path": repo_path,
                "path": path,
            }),
            None,
        )?;
        serde_json::from_value(val)
            .map_err(|e| TunnelError::Protocol(format!("invalid mavi.file_diff reply: {e}")))
    }

    pub fn mavi_fingerprint(&self, repo_path: &str) -> Result<MaviFingerprintResult, TunnelError> {
        let val = self.call("mavi.fingerprint", json!({ "repo_path": repo_path }), None)?;
        serde_json::from_value(val)
            .map_err(|e| TunnelError::Protocol(format!("invalid mavi.fingerprint reply: {e}")))
    }

    /// Gracefully shuts down the remote daemon and closes the SSH tunnel.
    pub fn shutdown(&self) {
        if self.shutting_down.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(session) = lock(&self.session).take() {
            if session.alive.load(Ordering::Acquire) {
                let _ = self.call_on_session(
                    &session,
                    "daemon.shutdown",
                    Value::Null,
                    Duration::from_millis(500),
                );
            }
            session.close(TunnelError::Closed);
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
    use crate::daemon::{serve_streams, DaemonConfig};
    use std::collections::VecDeque;
    use std::io::{self, Read};

    /// Simple in-memory blocking pipe pair using `mpsc` channels so tests never
    /// rely on OS pipe limits or external subprocesses.
    struct ChannelPipeReader {
        rx: mpsc::Receiver<Vec<u8>>,
        buf: VecDeque<u8>,
    }

    impl Read for ChannelPipeReader {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.buf.is_empty() {
                match self.rx.recv() {
                    Ok(chunk) if !chunk.is_empty() => self.buf.extend(chunk),
                    Ok(_) | Err(_) => return Ok(0),
                }
            }
            let n = out.len().min(self.buf.len());
            for byte in out.iter_mut().take(n) {
                *byte = self.buf.pop_front().unwrap();
            }
            Ok(n)
        }
    }

    struct ChannelPipeWriter {
        tx: mpsc::Sender<Vec<u8>>,
    }

    impl Write for ChannelPipeWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.tx
                .send(buf.to_vec())
                .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "peer closed"))?;
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn channel_pipe() -> (ChannelPipeWriter, ChannelPipeReader) {
        let (tx, rx) = mpsc::channel();
        (
            ChannelPipeWriter { tx },
            ChannelPipeReader {
                rx,
                buf: VecDeque::new(),
            },
        )
    }

    /// Mock transport that spins up an in-process `daemon::serve_streams` server
    /// per connection, optionally simulating out-of-order replies, silent hangs,
    /// or transient connection drops.
    struct MockDaemonTransport {
        opens: AtomicU64,
        fail_first_after_handshake: AtomicBool,
        delay_ping_ms: u64,
        out_of_order_replies: bool,
    }

    impl TunnelTransport for MockDaemonTransport {
        fn open(&self) -> Result<TransportStream, TunnelError> {
            let attempt = self.opens.fetch_add(1, Ordering::Relaxed);
            let (c2s_w, c2s_r) = channel_pipe();
            let (s2c_w, s2c_r) = channel_pipe();

            let fail_early = attempt == 0
                && self
                    .fail_first_after_handshake
                    .swap(false, Ordering::AcqRel);
            let delay_ping = self.delay_ping_ms;
            let ooo = self.out_of_order_replies;

            std::thread::spawn(move || {
                if !fail_early && delay_ping == 0 && !ooo {
                    let cfg = DaemonConfig::default();
                    let _ = serve_streams(BufReader::new(c2s_r), BufWriter::new(s2c_w), &cfg);
                    return;
                }

                // Custom mock loop for out-of-order multiplexing, timeout, and drop tests.
                let mut reader = BufReader::new(c2s_r);
                let writer = Arc::new(Mutex::new(BufWriter::new(s2c_w)));
                let cfg = DaemonConfig::default();
                let started = std::time::Instant::now();
                let mut seen_calls = 0usize;

                while let Ok(Some(line)) = read_frame(&mut reader, MAX_FRAME_BYTES) {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let req: RpcRequest = match serde_json::from_str(trimmed) {
                        Ok(r) => r,
                        Err(_) => continue,
                    };
                    seen_calls += 1;

                    // Handshake always answers immediately; subsequent call can drop if configured.
                    if fail_early && seen_calls >= 2 {
                        break; // Drop stream abruptly to trigger transient reconnect!
                    }

                    if req.method == "daemon.ping" && delay_ping > 0 {
                        std::thread::sleep(Duration::from_millis(delay_ping));
                    }

                    if ooo && req.method == "daemon.ping" && req.params["tag"] == "slow" {
                        let w = Arc::clone(&writer);
                        std::thread::spawn(move || {
                            std::thread::sleep(Duration::from_millis(60));
                            let resp = crate::daemon::handlers::dispatch_request(
                                req,
                                &DaemonConfig::default(),
                                started,
                            )
                            .response;
                            let line = serde_json::to_string(&resp).unwrap();
                            let mut guard = w.lock().unwrap();
                            let _ = guard.write_all(line.as_bytes());
                            let _ = guard.write_all(b"\n");
                            let _ = guard.flush();
                        });
                        continue;
                    }

                    let outcome = crate::daemon::handlers::dispatch_request(req, &cfg, started);
                    let line = serde_json::to_string(&outcome.response).unwrap();
                    let mut guard = writer.lock().unwrap();
                    if guard.write_all(line.as_bytes()).is_err()
                        || guard.write_all(b"\n").is_err()
                        || guard.flush().is_err()
                    {
                        break;
                    }
                    if outcome.should_exit {
                        break;
                    }
                }
            });

            Ok(TransportStream {
                writer: Box::new(c2s_w),
                reader: Box::new(BufReader::new(s2c_r)),
                close_hook: None,
                stderr_tail: None,
            })
        }
    }

    #[test]
    fn ssh_transport_command_spec_enforces_strict_host_keys_and_no_tty() {
        let mut cfg = RemoteTunnelConfig::new("buildbox.internal");
        cfg.remote_repo = Some("/srv/repos/app".to_string());
        let transport = SshTunnelTransport::new(cfg).unwrap();
        let spec = transport.command_spec().unwrap();

        assert!(spec.stdio_clean);
        assert!(spec.args.contains(&"-T".to_string()));
        assert!(spec.args.contains(&"StrictHostKeyChecking=yes".to_string()));
        assert!(spec.args.contains(&"BatchMode=yes".to_string()));
        assert!(spec.args.contains(&"ForwardAgent=no".to_string()));
        assert!(spec.args.contains(&"ClearAllForwardings=yes".to_string()));
        let remote_cmd = spec.args.last().unwrap();
        assert!(remote_cmd.contains("'waylode' 'daemon' '--serve-stdio' '--repo' '/srv/repos/app'"));
    }

    #[test]
    fn ssh_tunnel_rejects_unsafe_destination_and_repo() {
        let bad_dest = RemoteTunnelConfig::new("-oProxyCommand=evil");
        assert!(matches!(
            SshTunnelTransport::new(bad_dest),
            Err(TunnelError::Refused {
                code: Code::InvalidConfig,
                ..
            })
        ));

        let mut bad_repo = RemoteTunnelConfig::new("devbox");
        bad_repo.remote_repo = Some("relative/path".to_string());
        assert!(matches!(
            SshTunnelTransport::new(bad_repo),
            Err(TunnelError::Refused {
                code: Code::InvalidConfig,
                ..
            })
        ));
    }

    #[test]
    fn mock_transport_multiplexes_out_of_order_requests_by_id() {
        let transport = Arc::new(MockDaemonTransport {
            opens: AtomicU64::new(0),
            fail_first_after_handshake: AtomicBool::new(false),
            delay_ping_ms: 0,
            out_of_order_replies: true,
        });
        let client = Arc::new(
            RemoteWorkspaceClient::connect_with_transport(
                transport,
                Duration::from_secs(2),
                ReconnectPolicy::default(),
            )
            .unwrap(),
        );

        let c1 = Arc::clone(&client);
        let h_slow = std::thread::spawn(move || {
            c1.call(
                "daemon.ping",
                json!({ "tag": "slow" }),
                Some(Duration::from_secs(2)),
            )
        });
        // Give slow request a brief moment to hit the pipe before fast request.
        std::thread::sleep(Duration::from_millis(10));
        let fast = client
            .call(
                "daemon.capabilities",
                Value::Null,
                Some(Duration::from_secs(2)),
            )
            .unwrap();
        assert_eq!(fast["protocol"], PROTOCOL_VERSION);

        let slow = h_slow.join().unwrap().unwrap();
        assert_eq!(slow["ok"], true);
        client.shutdown();
    }

    #[test]
    fn mock_transport_enforces_request_timeout() {
        let transport = Arc::new(MockDaemonTransport {
            opens: AtomicU64::new(0),
            fail_first_after_handshake: AtomicBool::new(false),
            delay_ping_ms: 250,
            out_of_order_replies: false,
        });
        let client = RemoteWorkspaceClient::connect_with_transport(
            transport,
            Duration::from_secs(5),
            ReconnectPolicy::default(),
        )
        .unwrap();

        let err = client
            .call("daemon.ping", Value::Null, Some(Duration::from_millis(40)))
            .unwrap_err();
        assert!(
            matches!(err, TunnelError::Timeout { ref method, .. } if method == "daemon.ping"),
            "expected timeout, got {err:?}"
        );
        client.shutdown();
    }

    #[test]
    fn mock_transport_recovers_via_bounded_exponential_reconnect_on_transient_drop() {
        let transport = Arc::new(MockDaemonTransport {
            opens: AtomicU64::new(0),
            fail_first_after_handshake: AtomicBool::new(true),
            delay_ping_ms: 0,
            out_of_order_replies: false,
        });
        let policy = ReconnectPolicy {
            max_attempts: 3,
            initial_delay: Duration::from_millis(5),
            max_delay: Duration::from_millis(40),
            multiplier: 2,
        };
        assert_eq!(policy.delay_for_attempt(0), Duration::from_millis(5));
        assert_eq!(policy.delay_for_attempt(1), Duration::from_millis(10));
        assert_eq!(policy.delay_for_attempt(2), Duration::from_millis(20));
        assert_eq!(policy.delay_for_attempt(10), Duration::from_millis(40));

        let client = RemoteWorkspaceClient::connect_with_transport(
            Arc::clone(&transport) as Arc<dyn TunnelTransport>,
            Duration::from_secs(2),
            policy,
        )
        .unwrap();

        // First non-handshake RPC hits the simulated SSH drop and transparently reconnects.
        let ping = client.ping().unwrap();
        assert!(ping.ok);
        assert_eq!(transport.opens.load(Ordering::Relaxed), 2);
        let stats = client.stats();
        assert!(stats.connected);
        assert_eq!(stats.successful_reconnects, 1);

        client.shutdown();
        assert!(!client.stats().connected);
        assert!(matches!(client.ping(), Err(TunnelError::Closed)));
    }

    #[test]
    fn classify_ssh_disconnect_maps_auth_and_host_key_refusals_to_non_transient_refused() {
        let auth = classify_ssh_disconnect("Permission denied (publickey).");
        assert!(
            matches!(
                auth,
                TunnelError::Refused {
                    code: Code::SshAuthFailed,
                    ..
                }
            ),
            "expected SshAuthFailed refusal, got {auth:?}"
        );
        assert!(!auth.is_transient());

        let unknown_key = classify_ssh_disconnect("Host key verification failed.");
        assert!(
            matches!(
                unknown_key,
                TunnelError::Refused {
                    code: Code::HostKeyUnknown,
                    ..
                }
            ),
            "expected HostKeyUnknown refusal, got {unknown_key:?}"
        );
        assert!(!unknown_key.is_transient());

        let changed_key = classify_ssh_disconnect(
            "WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!\nHost key verification failed.",
        );
        assert!(
            matches!(
                changed_key,
                TunnelError::Refused {
                    code: Code::HostKeyChanged,
                    ..
                }
            ),
            "expected HostKeyChanged refusal, got {changed_key:?}"
        );
        assert!(!changed_key.is_transient());

        let transient = classify_ssh_disconnect("Connection reset by peer");
        assert!(
            matches!(
                transient,
                TunnelError::Transport {
                    transient: true,
                    ..
                }
            ),
            "expected transient transport error, got {transient:?}"
        );
        assert!(transient.is_transient());
    }

    #[cfg(unix)]
    #[test]
    fn ssh_tunnel_transport_open_preserves_stderr_tail_and_classifies_auth_denial() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let fake_ssh = dir.path().join("fake-ssh-auth-deny.sh");
        std::fs::write(
            &fake_ssh,
            "#!/bin/sh\necho 'Permission denied (publickey).' >&2\nexit 255\n",
        )
        .unwrap();
        std::fs::set_permissions(&fake_ssh, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mut cfg = RemoteTunnelConfig::new("devbox.internal");
        cfg.ssh_binary = Some(fake_ssh.clone());
        cfg.request_timeout = Duration::from_secs(2);

        // SshTunnelTransport::open preserves `stderr_tail` instead of dropping it.
        let transport = SshTunnelTransport::new(cfg.clone()).unwrap();
        let stream = transport.open().unwrap();
        let tail_slot = stream
            .stderr_tail
            .as_ref()
            .expect("SshTunnelTransport::open must retain stderr_tail");
        if let Some(hook) = stream.close_hook {
            hook();
        }
        let captured = tail_slot.lock().unwrap().clone();
        assert!(
            captured.contains("Permission denied"),
            "expected Permission denied in stderr_tail, got: {captured:?}"
        );

        // RemoteWorkspaceClient::connect_ssh feeds exit stderr into classify_ssh_disconnect,
        // surfacing a non-transient TunnelError::Refused instead of a generic transient EOF.
        let err = RemoteWorkspaceClient::connect_ssh(cfg)
            .err()
            .expect("auth-denied ssh must fail handshake");
        assert!(
            matches!(
                err,
                TunnelError::Refused {
                    code: Code::SshAuthFailed,
                    ..
                }
            ),
            "expected non-transient SshAuthFailed refusal, got {err:?}"
        );
        assert!(!err.is_transient());
    }

    #[test]
    fn ssh_tunnel_transport_accepts_generalized_via_transports_and_keeps_ssh_strict() {
        // Default config uses strict ViaTransport::Ssh.
        let ssh_cfg = RemoteTunnelConfig::new("devbox.example.com");
        let ssh_spec = SshTunnelTransport::new(ssh_cfg)
            .expect("valid ssh transport")
            .command_spec()
            .expect("valid ssh spec");
        assert!(
            ssh_spec.program == "ssh" || ssh_spec.program.ends_with("/ssh"),
            "unexpected ssh program: {}",
            ssh_spec.program
        );
        assert!(ssh_spec
            .args
            .contains(&"StrictHostKeyChecking=yes".to_string()));
        assert!(ssh_spec.args.contains(&"ForwardAgent=no".to_string()));

        // DockerExec variant
        let docker_cfg = RemoteTunnelConfig::with_via(ViaTransport::DockerExec {
            container: "dev-container".into(),
            user: Some("vscode".into()),
            workdir: None,
        });
        let docker_spec = SshTunnelTransport::new(docker_cfg)
            .expect("valid docker transport")
            .command_spec()
            .expect("valid docker spec");
        assert_eq!(docker_spec.program, "docker");
        assert_eq!(docker_spec.args[0], "exec");

        // KubectlExec variant
        let kube_cfg = RemoteTunnelConfig::with_via(ViaTransport::KubectlExec {
            pod: "api-pod".into(),
            namespace: Some("staging".into()),
            container: None,
            context: None,
        });
        let kube_spec = SshTunnelTransport::new(kube_cfg)
            .expect("valid kubectl transport")
            .command_spec()
            .expect("valid kubectl spec");
        assert_eq!(kube_spec.program, "kubectl");
        assert!(kube_spec.args.contains(&"exec".to_string()));

        // Wsl variant
        let wsl_cfg = RemoteTunnelConfig::with_via(ViaTransport::Wsl {
            distro: "Ubuntu-24.04".into(),
            user: None,
        });
        let wsl_spec = SshTunnelTransport::new(wsl_cfg)
            .expect("valid wsl transport")
            .command_spec()
            .expect("valid wsl spec");
        assert_eq!(wsl_spec.program, "wsl.exe");

        // FlySshConsole variant
        let fly_cfg = RemoteTunnelConfig::with_via(ViaTransport::FlySshConsole {
            app: "my-fly-app".into(),
            machine_id: None,
            region: None,
        });
        let fly_spec = SshTunnelTransport::new(fly_cfg)
            .expect("valid fly transport")
            .command_spec()
            .expect("valid fly spec");
        assert_eq!(fly_spec.program, "fly");
    }

    #[test]
    fn tunnel_observers_receive_rx_bytes_and_classified_stderr_on_disconnect() {
        use crate::runner::transport::supervisor::DisconnectCause;

        struct StderrDropTransport {
            stderr: String,
            fail_on_second_read: AtomicBool,
        }

        impl TunnelTransport for StderrDropTransport {
            fn open(&self) -> Result<TransportStream, TunnelError> {
                let (c2s_w, c2s_r) = channel_pipe();
                let (s2c_w, s2c_r) = channel_pipe();
                let fail = self.fail_on_second_read.swap(false, Ordering::AcqRel);
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(c2s_r);
                    let mut writer = BufWriter::new(s2c_w);
                    let cfg = DaemonConfig::default();
                    let started = std::time::Instant::now();
                    let mut calls = 0usize;
                    while let Ok(Some(line)) = read_frame(&mut reader, MAX_FRAME_BYTES) {
                        let req: RpcRequest = match serde_json::from_str(line.trim()) {
                            Ok(r) => r,
                            Err(_) => continue,
                        };
                        calls += 1;
                        if fail && calls >= 2 {
                            break;
                        }
                        let out = crate::daemon::handlers::dispatch_request(req, &cfg, started);
                        let raw = serde_json::to_string(&out.response).unwrap();
                        let _ = writer.write_all(raw.as_bytes());
                        let _ = writer.write_all(b"\n");
                        let _ = writer.flush();
                    }
                });
                Ok(TransportStream {
                    reader: Box::new(BufReader::new(s2c_r)),
                    writer: Box::new(BufWriter::new(c2s_w)),
                    close_hook: None,
                    stderr_tail: Some(Arc::new(Mutex::new(self.stderr.clone()))),
                })
            }
        }

        let rx_total = Arc::new(AtomicU64::new(0));
        let rx_cb = Arc::clone(&rx_total);
        let seen_cause = Arc::new(Mutex::new(None));
        let cause_cb = Arc::clone(&seen_cause);

        let transport = Arc::new(StderrDropTransport {
            stderr: "Host key verification failed.\n".into(),
            fail_on_second_read: AtomicBool::new(true),
        });
        let client = RemoteWorkspaceClient::connect_with_transport_and_observers(
            transport,
            Duration::from_secs(2),
            ReconnectPolicy {
                max_attempts: 0,
                ..ReconnectPolicy::default()
            },
            TunnelObservers {
                on_rx_bytes: Some(Arc::new(move |n| {
                    rx_cb.fetch_add(n, Ordering::Relaxed);
                })),
                on_disconnect: Some(Arc::new(move |err, stderr| {
                    let cause =
                        crate::runner::control_plane::disconnect_cause_from_error(err, stderr);
                    *cause_cb.lock().unwrap() = Some(cause);
                })),
            },
        )
        .unwrap();

        assert!(
            rx_total.load(Ordering::Relaxed) > 0,
            "handshake reply should report positive RX bytes"
        );
        let _ = client.ping();
        // Give reader thread a moment to fire on_disconnect if needed.
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(
            *seen_cause.lock().unwrap(),
            Some(DisconnectCause::HostKeyRejected)
        );
        client.shutdown();
    }
}
