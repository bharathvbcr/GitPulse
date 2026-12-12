//! Local client tunnel over strict SSH (`runner::ssh` / `ViaTransport::Ssh`)
//! driving remote `waylode daemon --serve-stdio` sessions with request-ID
//! multiplexing, bounded timeouts, and exponential reconnect on transient drops.

use crate::codeintel::{CodeintelEdge, CodeintelResponse, CodeintelSymbolHit};
use crate::daemon::protocol::{
    DaemonCapabilities, HandshakeResult, PingResult, PtydSessionsResult, RpcError, RpcRequest,
    RpcResponse, WorktreesResult, MAX_FRAME_BYTES, PROTOCOL_VERSION,
};
use crate::engine::process::build_capture_command;
use crate::insights::InsightsSnapshot;
use crate::ndjson::{read_frame, FrameError};
use crate::procguard::{self, Registration};
use crate::runner::error::Code;
use crate::runner::ssh::{classify_failure, scrubbed_env_names};
use crate::runner::transport::supervisor::{
    classify_disconnect, DisconnectCause, HeartbeatVerdict, MachineConnectionState,
    MachineStatusSnapshot, MachineSupervisorRegistry, ReconnectDecision,
};
use crate::runner::transport::via::ViaTransport;
use crate::runner::transport::{
    apply_no_window, valid_remote_dir, valid_ssh_destination, RemotePosture,
};
use crate::supervisor;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Callback invoked whenever a supervised machine changes connection state.
pub type MachineStateListener = Arc<dyn Fn(MachineStatusSnapshot) + Send + Sync>;

/// Monotonic/wall millisecond clock used by [`RemoteWorkspaceClient`] and [`MachineSupervisor`].
pub type TunnelClock = Arc<dyn Fn() -> u64 + Send + Sync>;

fn system_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Timeout used for keepalive `daemon.ping` probes issued by the heartbeat watchdog.
const KEEPALIVE_PING_TIMEOUT: Duration = Duration::from_secs(5);

/// Maximum time the reader waits for the stderr drain thread to flush after EOF/early exit.
const STDERR_DRAIN_WAIT: Duration = Duration::from_millis(80);

/// Maximum backoff delay an inline RPC call will wait before deferring retry to `tick_once`.
const MAX_INLINE_BACKOFF: Duration = Duration::from_secs(1);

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

/// Configuration for connecting to a remote host over strict OpenSSH.
#[derive(Debug, Clone)]
pub struct RemoteTunnelConfig {
    /// SSH host alias or `user@host` destination (validated strictly).
    pub destination: String,
    /// Optional explicit OpenSSH config file (`-F`).
    pub config_file: Option<PathBuf>,
    /// Optional pinned `known_hosts` file (`UserKnownHostsFile`).
    pub known_hosts_file: Option<PathBuf>,
    /// Optional `ssh` binary path override (defaults to `transport::default_ssh_path()`).
    pub ssh_binary: Option<PathBuf>,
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
        // Validate strict SSH transport options (known_hosts, config_file, etc.).
        let via = self.via_transport();
        via.validate().map_err(|r| TunnelError::Refused {
            code: r.code,
            message: r.message,
        })?;
        Ok(())
    }

    fn via_transport(&self) -> ViaTransport {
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
    /// Bounded tail of SSH stderr drained in the background, used to classify
    /// auth and host-key refusals on early exit or reader EOF.
    pub stderr_tail: Option<Arc<Mutex<String>>>,
}

/// Pluggable transport factory so production uses strict SSH while tests can
/// inject deterministic in-process pipes/mocks.
pub trait TunnelTransport: Send + Sync {
    fn open(&self) -> Result<TransportStream, TunnelError>;
}

/// Strict OpenSSH transport launching `waylode daemon --serve-stdio` over `ViaTransport::Ssh`.
pub struct SshTunnelTransport {
    config: RemoteTunnelConfig,
}

impl SshTunnelTransport {
    pub fn new(config: RemoteTunnelConfig) -> Result<Self, TunnelError> {
        config.validate()?;
        Ok(Self { config })
    }

    /// Builds the hardened SSH command specification without spawning it.
    pub fn command_spec(
        &self,
    ) -> Result<crate::runner::transport::via::TransportCommandSpec, TunnelError> {
        self.config.validate()?;
        let remote_argv = self.config.remote_argv();
        let mut spec = self
            .config
            .via_transport()
            .build_pipe_command(&remote_argv)
            .map_err(|r| TunnelError::Refused {
                code: r.code,
                message: r.message,
            })?;
        // Hard invariant: background tunnels NEVER spawn a ControlMaster socket.
        // Insert `-o ControlMaster=no` before `--` so OpenSSH applies it before the destination.
        if !spec.args.iter().any(|a| a == "ControlMaster=no") {
            if let Some(sep) = spec.args.iter().position(|a| a == "--") {
                spec.args.insert(sep, "ControlMaster=no".to_string());
                spec.args.insert(sep, "-o".to_string());
            } else {
                spec.args.insert(0, "ControlMaster=no".to_string());
                spec.args.insert(0, "-o".to_string());
            }
        }
        if let Some(ssh) = &self.config.ssh_binary {
            spec.program = ssh.to_string_lossy().into_owned();
        }
        Ok(spec)
    }
}

fn read_stderr_tail_bounded(stderr_tail: &Option<Arc<Mutex<String>>>) -> String {
    let Some(tail_arc) = stderr_tail else {
        return String::new();
    };
    let current = lock(tail_arc).clone();
    if !current.is_empty() {
        return current;
    }
    // Give the stderr drain thread a short window to flush after child exit/EOF.
    let deadline = std::time::Instant::now() + STDERR_DRAIN_WAIT;
    while std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
        let text = lock(tail_arc).clone();
        if !text.is_empty() {
            return text;
        }
    }
    lock(tail_arc).clone()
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
        if let Some(stderr) = child.stderr.take() {
            let tail_sink = Arc::clone(&stderr_tail);
            let _ = supervisor::spawn_one_of_many(
                "ssh-tunnel-stderr",
                "ssh tunnel stderr drain",
                move || {
                    use std::io::Read as _;
                    let mut buf = Vec::new();
                    let _ = stderr.take(16 * 1024).read_to_end(&mut buf);
                    let text = crate::runner::ssh::stderr_tail(&buf);
                    *tail_sink.lock().unwrap_or_else(PoisonError::into_inner) = text;
                },
            );
        }

        // If the SSH child exited synchronously (e.g. immediate host-key/auth
        // refusal or invalid binary), classify its stderr_tail right away so
        // non-transient refusals surface as TunnelError::Refused.
        if let Ok(Some(status)) = child.try_wait() {
            let tail = read_stderr_tail_bounded(&Some(Arc::clone(&stderr_tail)));
            reap_ssh_child(&mut child, &registration);
            if !tail.is_empty() {
                return Err(classify_ssh_disconnect(&tail));
            }
            return Err(TunnelError::Transport {
                message: format!("ssh tunnel exited immediately with {status}"),
                transient: true,
            });
        }

        let child_slot = Arc::new(Mutex::new(Some((child, registration))));
        let close_slot = Arc::clone(&child_slot);
        let close_hook: Box<dyn FnOnce() + Send> = Box::new(move || {
            if let Some((mut child, registration)) = close_slot
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
            {
                reap_ssh_child(&mut child, &registration);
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

/// Maps a [`TunnelError`] onto the [`DisconnectCause`] expected by [`MachineSupervisor`].
pub fn disconnect_cause_for_error(error: &TunnelError) -> DisconnectCause {
    match error {
        TunnelError::Refused { code, message } => match code {
            Code::SshAuthFailed => {
                if message
                    .to_ascii_lowercase()
                    .contains("too many authentication failures")
                {
                    DisconnectCause::TooManyAuthFailures
                } else {
                    DisconnectCause::AuthDenied
                }
            }
            Code::HostKeyUnknown | Code::HostKeyChanged | Code::HostKeyAlgorithm => {
                DisconnectCause::HostKeyRejected
            }
            _ => classify_disconnect(message, None),
        },
        TunnelError::Protocol(_) => DisconnectCause::ProtocolMismatch,
        TunnelError::Transport { message, .. } => classify_disconnect(message, None),
        TunnelError::Rpc(_) | TunnelError::Timeout { .. } | TunnelError::Closed => {
            DisconnectCause::NetworkDrop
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
    close_error: Mutex<Option<TunnelError>>,
}

impl ActiveSession {
    fn close(&self, error: TunnelError) {
        {
            let mut slot = lock(&self.close_error);
            if slot.is_none() {
                *slot = Some(error.clone());
            }
        }
        self.alive.store(false, Ordering::Release);
        if let Some(hook) = lock(&self.close_hook).take() {
            hook();
        }
        let waiters: Vec<_> = lock(&self.pending).drain().collect();
        for (_, tx) in waiters {
            let _ = tx.send(Err(error.clone()));
        }
    }

    fn disconnect_error(&self, fallback: TunnelError) -> TunnelError {
        if let Some(err) = lock(&self.close_error).clone() {
            return err;
        }
        let tail = read_stderr_tail_bounded(&self.stderr_tail);
        if !tail.is_empty() {
            return classify_ssh_disconnect(&tail);
        }
        fallback
    }
}

/// Snapshot of client connection and reconnect telemetry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TunnelStats {
    pub connected: bool,
    pub reconnect_attempts: u64,
    pub successful_reconnects: u64,
}

/// Multiplexed NDJSON client driving a remote `waylode daemon --serve-stdio`
/// under a [`MachineSupervisor`] in [`MachineSupervisorRegistry`].
pub struct RemoteWorkspaceClient {
    transport: Arc<dyn TunnelTransport>,
    request_timeout: Duration,
    machine_id: String,
    posture: RemotePosture,
    supervisor_registry: Arc<Mutex<MachineSupervisorRegistry>>,
    state_listener: Option<MachineStateListener>,
    clock: TunnelClock,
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
    /// Connects over strict OpenSSH using [`RemoteTunnelConfig`] and completes
    /// the `waylode-daemon/v1` handshake using an internal supervisor registry.
    pub fn connect_ssh(config: RemoteTunnelConfig) -> Result<Self, TunnelError> {
        let machine_id = config.destination.clone();
        let registry = Arc::new(Mutex::new(MachineSupervisorRegistry::new()));
        Self::connect_ssh_supervised(config, machine_id, RemotePosture::Ungated, registry, None)
    }

    /// Connects over strict OpenSSH using [`RemoteTunnelConfig`] supervised by
    /// a shared [`MachineSupervisorRegistry`].
    pub fn connect_ssh_supervised(
        config: RemoteTunnelConfig,
        machine_id: impl Into<String>,
        posture: RemotePosture,
        supervisor_registry: Arc<Mutex<MachineSupervisorRegistry>>,
        state_listener: Option<MachineStateListener>,
    ) -> Result<Self, TunnelError> {
        let timeout = config.request_timeout;
        let transport = Arc::new(SshTunnelTransport::new(config)?);
        Self::connect_supervised(
            transport,
            timeout,
            machine_id,
            posture,
            supervisor_registry,
            state_listener,
        )
    }

    /// Connects using an arbitrary [`TunnelTransport`] with an internal
    /// [`MachineSupervisorRegistry`] (used by tests and custom transports).
    pub fn connect_with_transport(
        transport: Arc<dyn TunnelTransport>,
        request_timeout: Duration,
        _reconnect_policy: ReconnectPolicy,
    ) -> Result<Self, TunnelError> {
        let registry = Arc::new(Mutex::new(MachineSupervisorRegistry::new()));
        Self::connect_supervised(
            transport,
            request_timeout,
            "default",
            RemotePosture::Ungated,
            registry,
            None,
        )
    }

    /// Connects using an arbitrary [`TunnelTransport`] supervised by a shared
    /// [`MachineSupervisorRegistry`] and optional state-change listener.
    pub fn connect_supervised(
        transport: Arc<dyn TunnelTransport>,
        request_timeout: Duration,
        machine_id: impl Into<String>,
        posture: RemotePosture,
        supervisor_registry: Arc<Mutex<MachineSupervisorRegistry>>,
        state_listener: Option<MachineStateListener>,
    ) -> Result<Self, TunnelError> {
        Self::connect_supervised_with_clock(
            transport,
            request_timeout,
            machine_id,
            posture,
            supervisor_registry,
            state_listener,
            Arc::new(system_now_ms),
        )
    }

    /// Connects using an arbitrary [`TunnelTransport`], shared supervisor registry,
    /// and injected millisecond clock (enables deterministic watchdog/backoff tests).
    pub fn connect_supervised_with_clock(
        transport: Arc<dyn TunnelTransport>,
        request_timeout: Duration,
        machine_id: impl Into<String>,
        posture: RemotePosture,
        supervisor_registry: Arc<Mutex<MachineSupervisorRegistry>>,
        state_listener: Option<MachineStateListener>,
        clock: TunnelClock,
    ) -> Result<Self, TunnelError> {
        let client = Self {
            transport,
            request_timeout,
            machine_id: machine_id.into(),
            posture,
            supervisor_registry,
            state_listener,
            clock,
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

    fn now_ms(&self) -> u64 {
        (self.clock)()
    }

    fn notify_snapshot(&self, snapshot: MachineStatusSnapshot) {
        if let Some(listener) = &self.state_listener {
            listener(snapshot);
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

    /// Returns the current [`MachineStatusSnapshot`] from the supervisor registry.
    pub fn machine_snapshot(&self) -> MachineStatusSnapshot {
        let now = self.now_ms();
        let mut reg = lock(&self.supervisor_registry);
        reg.ensure_machine(&self.machine_id, self.posture, now)
            .snapshot(now)
    }

    fn establish_initial(&self) -> Result<(), TunnelError> {
        self.record_begin_connect();
        match self.open_and_handshake() {
            Ok(sess) => {
                *lock(&self.session) = Some(sess);
                self.record_connected();
                Ok(())
            }
            Err(err) => {
                self.record_disconnect(disconnect_cause_for_error(&err));
                Err(err)
            }
        }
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
            stderr_tail: stream.stderr_tail.clone(),
            close_error: Mutex::new(None),
        });

        let reader_session = Arc::clone(&session);
        let mut reader = stream.reader;
        let stderr_tail = stream.stderr_tail;
        let reader_registry = Arc::clone(&self.supervisor_registry);
        let reader_machine_id = self.machine_id.clone();
        let reader_posture = self.posture;
        let reader_clock = Arc::clone(&self.clock);
        let reader_listener = self.state_listener.clone();

        supervisor::spawn_one_of_many(
            "remote-tunnel-reader",
            "remote workspace tunnel reader",
            move || loop {
                match read_frame(&mut reader, MAX_FRAME_BYTES) {
                    Ok(Some(line)) => {
                        let rx_bytes = (line.len().saturating_add(1)) as u64;
                        let now = (reader_clock)();
                        {
                            let mut reg = lock(&reader_registry);
                            reg.ensure_machine(&reader_machine_id, reader_posture, now)
                                .observe_rx_bytes(rx_bytes, now);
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
                        let tail = read_stderr_tail_bounded(&stderr_tail);
                        let err = if !tail.is_empty() {
                            classify_ssh_disconnect(&tail)
                        } else {
                            TunnelError::Transport {
                                message: "remote daemon closed stdout".to_string(),
                                transient: true,
                            }
                        };
                        let was_alive = reader_session.alive.load(Ordering::Acquire);
                        reader_session.close(err.clone());
                        if was_alive {
                            let now = (reader_clock)();
                            let cause = disconnect_cause_for_error(&err);
                            let snap = {
                                let mut reg = lock(&reader_registry);
                                let sup =
                                    reg.ensure_machine(&reader_machine_id, reader_posture, now);
                                // Avoid double-counting if already transitioned off Connected.
                                if sup.state() == MachineConnectionState::Connected {
                                    sup.on_disconnect(cause, now);
                                }
                                sup.snapshot(now)
                            };
                            if let Some(listener) = &reader_listener {
                                listener(snap);
                            }
                        }
                        break;
                    }
                    Err(err @ (FrameError::TooLong(_) | FrameError::NotUtf8)) => {
                        let _ = err;
                        continue;
                    }
                    Err(FrameError::Io(io_err)) => {
                        let tail = read_stderr_tail_bounded(&stderr_tail);
                        let err = if !tail.is_empty() {
                            classify_ssh_disconnect(&tail)
                        } else {
                            TunnelError::Transport {
                                message: format!("remote daemon stdout read error: {io_err}"),
                                transient: true,
                            }
                        };
                        let was_alive = reader_session.alive.load(Ordering::Acquire);
                        reader_session.close(err.clone());
                        if was_alive {
                            let now = (reader_clock)();
                            let cause = disconnect_cause_for_error(&err);
                            let snap = {
                                let mut reg = lock(&reader_registry);
                                let sup =
                                    reg.ensure_machine(&reader_machine_id, reader_posture, now);
                                if sup.state() == MachineConnectionState::Connected {
                                    sup.on_disconnect(cause, now);
                                }
                                sup.snapshot(now)
                            };
                            if let Some(listener) = &reader_listener {
                                listener(snap);
                            }
                        }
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

        let hs_val = self.call_on_session(
            &session,
            "daemon.handshake",
            json!({
                "client_name": "waylode",
                "client_version": env!("CARGO_PKG_VERSION"),
                "supported_protocols": [PROTOCOL_VERSION],
            }),
            self.request_timeout,
        )?;
        let hs: HandshakeResult = serde_json::from_value(hs_val)
            .map_err(|e| TunnelError::Protocol(format!("invalid handshake reply: {e}")))?;
        if hs.protocol != PROTOCOL_VERSION || !hs.client_accepted {
            session.close(TunnelError::Protocol("handshake rejected".to_string()));
            return Err(TunnelError::Protocol(format!(
                "remote daemon rejected handshake (protocol={})",
                hs.protocol
            )));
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
        self.reconnect_supervised(true)
    }

    /// Reconnects using [`MachineSupervisor`] decisions from the shared registry.
    pub fn reconnect(&self) -> Result<(), TunnelError> {
        self.reconnect_supervised(true).map(|_| ())
    }

    /// Attempts a single reconnect if the machine supervisor reports a retry is
    /// due at the current clock timestamp. Returns `Ok(true)` if reconnected,
    /// `Ok(false)` if already connected or backoff/halt says not due yet.
    pub fn try_reconnect_if_due(&self) -> Result<bool, TunnelError> {
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(TunnelError::Closed);
        }
        if let Some(existing) = lock(&self.session).clone() {
            if existing.alive.load(Ordering::Acquire) {
                return Ok(false);
            }
        }
        let now = self.now_ms();
        let due = {
            let mut reg = lock(&self.supervisor_registry);
            let sup = reg.ensure_machine(&self.machine_id, self.posture, now);
            // Respect NeedsUpdate (ProtocolMismatch) and HostKeyRejected:
            // retry_due() is always false when next_retry_at_ms is None.
            sup.state() != MachineConnectionState::Connected && sup.retry_due(now)
        };
        if !due {
            return Ok(false);
        }
        self.reconnect_supervised(false).map(|_| true)
    }

    /// Polls the silent-line [`HeartbeatWatchdog`] using the client's clock.
    pub fn poll_heartbeat_now(&self) -> (HeartbeatVerdict, Option<ReconnectDecision>) {
        self.poll_heartbeat(self.now_ms())
    }

    /// Polls the silent-line [`HeartbeatWatchdog`] at `now_ms`.
    /// - `SendKeepalive`: issues a bounded `daemon.ping` so inbound reply bytes
    ///   refresh `observe_rx_bytes`.
    /// - `SilentLineDead`: closes and reaps the stale SSH child process and
    ///   notifies the state listener of the transition to `Unreachable`.
    pub fn poll_heartbeat(&self, now_ms: u64) -> (HeartbeatVerdict, Option<ReconnectDecision>) {
        if self.shutting_down.load(Ordering::Acquire) {
            return (HeartbeatVerdict::Healthy, None);
        }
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
                if let Some(session) = lock(&self.session).clone() {
                    if session.alive.load(Ordering::Acquire) {
                        let _ = self.call_on_session(
                            &session,
                            "daemon.ping",
                            Value::Null,
                            KEEPALIVE_PING_TIMEOUT,
                        );
                    }
                }
            }
            HeartbeatVerdict::SilentLineDead { silent_for_ms } => {
                if let Some(stale) = lock(&self.session).take() {
                    stale.close(TunnelError::Transport {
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

    fn reconnect_supervised(
        &self,
        allow_inline_wait: bool,
    ) -> Result<Arc<ActiveSession>, TunnelError> {
        let _guard = lock(&self.reconnect_lock);
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(TunnelError::Closed);
        }
        if let Some(existing) = lock(&self.session).clone() {
            if existing.alive.load(Ordering::Acquire) {
                return Ok(existing);
            }
        }

        // Check supervisor state before attempting a new tunnel open.
        let now = self.now_ms();
        let (state, retry_after_ms, retry_due, last_cause) = {
            let mut reg = lock(&self.supervisor_registry);
            let sup = reg.ensure_machine(&self.machine_id, self.posture, now);
            let snap = sup.snapshot(now);
            (
                snap.state,
                snap.next_retry_after_ms,
                sup.retry_due(now),
                snap.last_disconnect_cause,
            )
        };

        // Respect NeedsUpdate (ProtocolMismatch) and HostKeyRejected: halt auto-retries.
        if state == MachineConnectionState::NeedsUpdate
            || last_cause == Some(DisconnectCause::HostKeyRejected)
        {
            return Err(TunnelError::Protocol(format!(
                "automatic tunnel reconnect halted (state={state:?}, cause={last_cause:?})"
            )));
        }

        // Never fast-retry or block inline on anti-fail2ban NeedsLogin backoff.
        if state == MachineConnectionState::NeedsLogin && !retry_due {
            return Err(TunnelError::Refused {
                code: Code::SshAuthFailed,
                message: "SSH authentication requires sign-in; waiting for anti-fail2ban backoff"
                    .to_string(),
            });
        }

        if let Some(wait_ms) = retry_after_ms {
            if wait_ms > 0 {
                let wait = Duration::from_millis(wait_ms);
                if !allow_inline_wait || wait > MAX_INLINE_BACKOFF {
                    return Err(TunnelError::Transport {
                        message: format!(
                            "supervisor backoff active; next retry in {}ms",
                            wait.as_millis()
                        ),
                        transient: true,
                    });
                }
                std::thread::sleep(wait);
                if self.shutting_down.load(Ordering::Acquire) {
                    return Err(TunnelError::Closed);
                }
            }
        }

        self.record_begin_connect();
        self.reconnect_attempts.fetch_add(1, Ordering::Relaxed);
        match self.open_and_handshake() {
            Ok(new_session) => {
                *lock(&self.session) = Some(Arc::clone(&new_session));
                self.successful_reconnects.fetch_add(1, Ordering::Relaxed);
                self.record_connected();
                Ok(new_session)
            }
            Err(err) => {
                let cause = disconnect_cause_for_error(&err);
                let _decision = self.record_disconnect(cause);
                Err(err)
            }
        }
    }

    fn call_on_session(
        &self,
        session: &Arc<ActiveSession>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, TunnelError> {
        if !session.alive.load(Ordering::Acquire) {
            return Err(session.disconnect_error(TunnelError::Transport {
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
            let transport_err = session.disconnect_error(TunnelError::Transport {
                message: format!("write failed: {err}"),
                transient: true,
            });
            let was_alive = session.alive.load(Ordering::Acquire);
            session.close(transport_err.clone());
            if was_alive {
                let now = self.now_ms();
                let cause = disconnect_cause_for_error(&transport_err);
                let snap = {
                    let mut reg = lock(&self.supervisor_registry);
                    let sup = reg.ensure_machine(&self.machine_id, self.posture, now);
                    if sup.state() == MachineConnectionState::Connected {
                        sup.on_disconnect(cause, now);
                        Some(sup.snapshot(now))
                    } else {
                        None
                    }
                };
                if let Some(snap) = snap {
                    self.notify_snapshot(snap);
                }
            }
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
                Err(session.disconnect_error(TunnelError::Transport {
                    message: "tunnel reader disconnected".to_string(),
                    transient: true,
                }))
            }
        }
    }

    /// Sends a multiplexed RPC request, reconnecting transparently via
    /// [`MachineSupervisor`] if the prior session dropped or hit a transient
    /// write/EOF error before a reply arrived.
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
                let recovered = self.reconnect_supervised(true)?;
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
        assert!(spec.args.contains(&"ControlMaster=no".to_string()));
        assert!(!spec.args.contains(&"ControlMaster=yes".to_string()));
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
    fn eof_with_stderr_tail_classifies_auth_and_hostkey_refusals_and_updates_supervisor() {
        struct ImmediateEofTransport {
            stderr: String,
        }
        impl TunnelTransport for ImmediateEofTransport {
            fn open(&self) -> Result<TransportStream, TunnelError> {
                let (c2s_w, _c2s_r) = channel_pipe();
                let (s2c_w, s2c_r) = channel_pipe();
                drop(s2c_w); // Immediate EOF on stdout.
                Ok(TransportStream {
                    writer: Box::new(c2s_w),
                    reader: Box::new(BufReader::new(s2c_r)),
                    close_hook: None,
                    stderr_tail: Some(Arc::new(Mutex::new(self.stderr.clone()))),
                })
            }
        }

        // 1. Permission denied -> TunnelError::Refused(SshAuthFailed) + NeedsLogin with anti-fail2ban backoff.
        let reg = Arc::new(Mutex::new(MachineSupervisorRegistry::new()));
        let auth_transport = Arc::new(ImmediateEofTransport {
            stderr: "user@devbox: Permission denied (publickey).".to_string(),
        });
        let err = RemoteWorkspaceClient::connect_supervised(
            auth_transport,
            Duration::from_secs(2),
            "r-auth",
            RemotePosture::Ungated,
            Arc::clone(&reg),
            None,
        )
        .err()
        .expect("auth refusal must fail connect");
        assert!(
            matches!(
                err,
                TunnelError::Refused {
                    code: Code::SshAuthFailed,
                    ..
                }
            ),
            "expected Refused(SshAuthFailed), got {err:?}"
        );
        let snap = reg
            .lock()
            .unwrap()
            .snapshot("r-auth", system_now_ms())
            .unwrap();
        assert_eq!(snap.state, MachineConnectionState::NeedsLogin);
        assert_eq!(
            snap.last_disconnect_cause,
            Some(DisconnectCause::AuthDenied)
        );
        assert!(snap.next_retry_after_ms.is_some());

        // 2. Host key changed -> TunnelError::Refused(HostKeyChanged) + Unreachable with halted retries.
        let hk_transport = Arc::new(ImmediateEofTransport {
            stderr: "@@ WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED! @@\nHost key verification failed.".to_string(),
        });
        let err = RemoteWorkspaceClient::connect_supervised(
            hk_transport,
            Duration::from_secs(2),
            "r-hk",
            RemotePosture::Ungated,
            Arc::clone(&reg),
            None,
        )
        .err()
        .expect("host key refusal must fail connect");
        assert!(
            matches!(
                err,
                TunnelError::Refused {
                    code: Code::HostKeyChanged | Code::HostKeyUnknown,
                    ..
                }
            ),
            "expected Refused(HostKey*), got {err:?}"
        );
        let snap = reg
            .lock()
            .unwrap()
            .snapshot("r-hk", system_now_ms())
            .unwrap();
        assert_eq!(snap.state, MachineConnectionState::Unreachable);
        assert_eq!(
            snap.last_disconnect_cause,
            Some(DisconnectCause::HostKeyRejected)
        );
        assert_eq!(snap.next_retry_after_ms, None);
    }

    #[test]
    fn heartbeat_watchdog_tracks_rx_bytes_and_closes_stale_session_at_60s_silence() {
        let closed_count = Arc::new(AtomicU64::new(0));
        struct TrackedCloseTransport {
            closed_count: Arc<AtomicU64>,
        }
        impl TunnelTransport for TrackedCloseTransport {
            fn open(&self) -> Result<TransportStream, TunnelError> {
                let (c2s_w, c2s_r) = channel_pipe();
                let (s2c_w, s2c_r) = channel_pipe();
                std::thread::spawn(move || {
                    let cfg = DaemonConfig::default();
                    let _ = serve_streams(BufReader::new(c2s_r), BufWriter::new(s2c_w), &cfg);
                });
                let counter = Arc::clone(&self.closed_count);
                Ok(TransportStream {
                    writer: Box::new(c2s_w),
                    reader: Box::new(BufReader::new(s2c_r)),
                    close_hook: Some(Box::new(move || {
                        counter.fetch_add(1, Ordering::SeqCst);
                    })),
                    stderr_tail: None,
                })
            }
        }

        let now = Arc::new(AtomicU64::new(10_000));
        let clock: TunnelClock = {
            let now = Arc::clone(&now);
            Arc::new(move || now.load(Ordering::SeqCst))
        };
        let reg = Arc::new(Mutex::new(MachineSupervisorRegistry::new()));
        let events: Arc<Mutex<Vec<MachineConnectionState>>> = Arc::new(Mutex::new(Vec::new()));
        let listener: MachineStateListener = {
            let events = Arc::clone(&events);
            Arc::new(move |snap| {
                events.lock().unwrap().push(snap.state);
            })
        };

        let client = RemoteWorkspaceClient::connect_supervised_with_clock(
            Arc::new(TrackedCloseTransport {
                closed_count: Arc::clone(&closed_count),
            }),
            Duration::from_secs(2),
            "m-hb",
            RemotePosture::Ungated,
            Arc::clone(&reg),
            Some(listener),
            clock,
        )
        .unwrap();

        // Handshake inbound bytes were observed.
        let snap = client.machine_snapshot();
        assert_eq!(snap.state, MachineConnectionState::Connected);
        assert!(snap.total_rx_bytes > 0);

        // At +15s: watchdog requests keepalive ping, reply bytes arrive and refresh last_rx.
        now.store(25_000, Ordering::SeqCst);
        let (verdict, dec) = client.poll_heartbeat(25_000);
        assert_eq!(verdict, HeartbeatVerdict::SendKeepalive);
        assert!(dec.is_none());
        assert!(client.stats().connected);

        // Advance 60s past the last rx (25_000 + 60_000 = 85_000) without any traffic -> SilentLineDead!
        now.store(85_000, Ordering::SeqCst);
        let (verdict, dec) = client.poll_heartbeat(85_000);
        assert!(matches!(
            verdict,
            HeartbeatVerdict::SilentLineDead {
                silent_for_ms: 60_000
            }
        ));
        let dec = dec.expect("silent line dead returns reconnect decision");
        assert_eq!(dec.cause, DisconnectCause::SilentLineTimeout);
        assert_eq!(dec.state, MachineConnectionState::Unreachable);
        assert!(!client.stats().connected);
        assert_eq!(closed_count.load(Ordering::SeqCst), 1);
        assert_eq!(
            client.machine_snapshot().state,
            MachineConnectionState::Unreachable
        );
        assert!(events
            .lock()
            .unwrap()
            .contains(&MachineConnectionState::Unreachable));

        // Supervisor scheduled immediate fast retry at 85_000 -> try_reconnect_if_due recovers.
        assert!(client.try_reconnect_if_due().unwrap());
        assert_eq!(
            client.machine_snapshot().state,
            MachineConnectionState::Connected
        );
        client.shutdown();
    }

    #[test]
    fn needs_update_protocol_mismatch_halts_automatic_retries() {
        let reg = Arc::new(Mutex::new(MachineSupervisorRegistry::new()));
        let transport = Arc::new(MockDaemonTransport {
            opens: AtomicU64::new(0),
            fail_first_after_handshake: AtomicBool::new(false),
            delay_ping_ms: 0,
            out_of_order_replies: false,
        });
        let client = RemoteWorkspaceClient::connect_supervised(
            Arc::clone(&transport) as Arc<dyn TunnelTransport>,
            Duration::from_secs(2),
            "m-proto",
            RemotePosture::Ungated,
            Arc::clone(&reg),
            None,
        )
        .unwrap();

        // Simulate protocol mismatch disconnect and drop active session.
        if let Some(sess) = lock(&client.session).take() {
            sess.close(TunnelError::Protocol("protocol mismatch".into()));
        }
        client.record_disconnect(DisconnectCause::ProtocolMismatch);
        assert_eq!(
            client.machine_snapshot().state,
            MachineConnectionState::NeedsUpdate
        );

        // Automatic retry must remain halted.
        assert!(!client.try_reconnect_if_due().unwrap());
        assert!(matches!(client.reconnect(), Err(TunnelError::Protocol(_))));
        assert_eq!(transport.opens.load(Ordering::Relaxed), 1);
        client.shutdown();
    }
}
