//! Local client tunnel over strict SSH (`runner::ssh` / `ViaTransport::Ssh`)
//! driving remote `waylode daemon --serve-stdio` sessions with request-ID
//! multiplexing, bounded timeouts, and exponential reconnect on transient drops.

use crate::codeintel::{CodeintelEdge, CodeintelResponse, CodeintelSymbolHit};
use crate::daemon::protocol::{
    DaemonCapabilities, HandshakeResult, PingResult, PtydSessionsResult, RpcError, RpcRequest,
    RpcResponse, WorkspaceGetChunkParams, WorkspaceGetChunkResult, WorkspacePutChunkParams,
    WorkspacePutChunkResult, WorkspaceReviewPageParams, WorkspaceReviewPageResult,
    WorkspaceSyncStatusResult, WorktreesResult, DEFAULT_SYNC_CHUNK_BYTES, MAX_FRAME_BYTES,
    MAX_SYNC_CHUNK_BYTES, PROTOCOL_VERSION,
};
use crate::daemon::sync::{refuse_unsafe_file_target, sha256_file};
use crate::engine::process::build_capture_command;
use crate::insights::InsightsSnapshot;
use crate::ndjson::{read_frame, FrameError};
use crate::procguard::{self, Registration};
use crate::runner::error::Code;
use crate::runner::ssh::{classify_failure, scrubbed_env_names, sh_quote};
use crate::runner::transport::remote_ops::{normalize_sha256_hex, sha256_hex};
use crate::runner::transport::via::ViaTransport;
use crate::runner::transport::{apply_no_window, valid_remote_dir, valid_ssh_destination};
use crate::supervisor;
use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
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
        if let Some(ssh) = &self.config.ssh_binary {
            spec.program = ssh.to_string_lossy().into_owned();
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

        // Verify the process didn't fail synchronously (e.g. missing key/host error)
        // by checking `try_wait` briefly if desired; handshake will also catch immediate EOF.
        let _ = (stderr_tail, sh_quote);

        Ok(TransportStream {
            writer: Box::new(BufWriter::new(stdin)),
            reader: Box::new(BufReader::new(stdout)),
            close_hook: Some(close_hook),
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
}

impl ActiveSession {
    fn close(&self, error: TunnelError) {
        self.alive.store(false, Ordering::Release);
        if let Some(hook) = lock(&self.close_hook).take() {
            hook();
        }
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

/// Summary of a completed resumable download via `workspace.get_chunk`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamDownloadResult {
    pub transfer_id: String,
    pub total_bytes: u64,
    pub total_chunks: u32,
    pub verified_sha256: String,
    pub path: PathBuf,
}

/// Multiplexed NDJSON client driving a remote `waylode daemon --serve-stdio`.
pub struct RemoteWorkspaceClient {
    transport: Arc<dyn TunnelTransport>,
    request_timeout: Duration,
    reconnect_policy: ReconnectPolicy,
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
    /// the `waylode-daemon/v1` handshake.
    pub fn connect_ssh(config: RemoteTunnelConfig) -> Result<Self, TunnelError> {
        let timeout = config.request_timeout;
        let policy = config.reconnect_policy.clone();
        let transport = Arc::new(SshTunnelTransport::new(config)?);
        Self::connect_with_transport(transport, timeout, policy)
    }

    /// Connects using an arbitrary [`TunnelTransport`] (used by tests and custom transports).
    pub fn connect_with_transport(
        transport: Arc<dyn TunnelTransport>,
        request_timeout: Duration,
        reconnect_policy: ReconnectPolicy,
    ) -> Result<Self, TunnelError> {
        let client = Self {
            transport,
            request_timeout,
            reconnect_policy,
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
        });

        let reader_session = Arc::clone(&session);
        let mut reader = stream.reader;
        supervisor::spawn_one_of_many(
            "remote-tunnel-reader",
            "remote workspace tunnel reader",
            move || loop {
                match read_frame(&mut reader, MAX_FRAME_BYTES) {
                    Ok(Some(line)) => {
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
                        reader_session.close(TunnelError::Transport {
                            message: "remote daemon closed stdout".to_string(),
                            transient: true,
                        });
                        break;
                    }
                    Err(err @ (FrameError::TooLong(_) | FrameError::NotUtf8)) => {
                        let _ = err;
                        continue;
                    }
                    Err(FrameError::Io(io_err)) => {
                        reader_session.close(TunnelError::Transport {
                            message: format!("remote daemon stdout read error: {io_err}"),
                            transient: true,
                        });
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
            return Err(TunnelError::Transport {
                message: "session is disconnected".to_string(),
                transient: true,
            });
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
            let transport_err = TunnelError::Transport {
                message: format!("write failed: {err}"),
                transient: true,
            };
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
                Err(TunnelError::Transport {
                    message: "tunnel reader disconnected".to_string(),
                    transient: true,
                })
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

    /// Queries live dirty-tree, HEAD, rebase, divergence, and `160000` submodule gitlink status.
    pub fn workspace_sync_status(
        &self,
        repo_path: &str,
        base_oid: Option<&str>,
    ) -> Result<WorkspaceSyncStatusResult, TunnelError> {
        let val = self.call(
            "workspace.sync_status",
            json!({
                "repo_path": repo_path,
                "base_oid": base_oid,
            }),
            None,
        )?;
        serde_json::from_value(val)
            .map_err(|e| TunnelError::Protocol(format!("invalid workspace.sync_status reply: {e}")))
    }

    /// Sends one chunk of a resumable upload framed inside `MAX_FRAME_BYTES`.
    pub fn workspace_put_chunk(
        &self,
        params: &WorkspacePutChunkParams,
    ) -> Result<WorkspacePutChunkResult, TunnelError> {
        let payload = serde_json::to_value(params)
            .map_err(|e| TunnelError::Protocol(format!("serialize put_chunk: {e}")))?;
        let val = self.call("workspace.put_chunk", payload, None)?;
        serde_json::from_value(val)
            .map_err(|e| TunnelError::Protocol(format!("invalid workspace.put_chunk reply: {e}")))
    }

    /// Fetches one chunk of a resumable download framed inside `MAX_FRAME_BYTES`.
    pub fn workspace_get_chunk(
        &self,
        params: &WorkspaceGetChunkParams,
    ) -> Result<WorkspaceGetChunkResult, TunnelError> {
        let payload = serde_json::to_value(params)
            .map_err(|e| TunnelError::Protocol(format!("serialize get_chunk: {e}")))?;
        let val = self.call("workspace.get_chunk", payload, None)?;
        serde_json::from_value(val)
            .map_err(|e| TunnelError::Protocol(format!("invalid workspace.get_chunk reply: {e}")))
    }

    /// Fetches one paginated diff page past 500 entries with divergence and submodule metadata.
    pub fn workspace_review_page(
        &self,
        params: &WorkspaceReviewPageParams,
    ) -> Result<WorkspaceReviewPageResult, TunnelError> {
        let payload = serde_json::to_value(params)
            .map_err(|e| TunnelError::Protocol(format!("serialize review_page: {e}")))?;
        let val = self.call("workspace.review_page", payload, None)?;
        serde_json::from_value(val)
            .map_err(|e| TunnelError::Protocol(format!("invalid workspace.review_page reply: {e}")))
    }

    /// Streams an arbitrarily large payload (including > 64 MiB deltas) in resumable chunks
    /// framed within `MAX_FRAME_BYTES`, with per-chunk and end-to-end SHA-256 verification
    /// and automatic `ReconnectPolicy` recovery on transient SSH drops.
    pub fn upload_stream_resumable(
        &self,
        repo_path: &str,
        transfer_id: &str,
        reader: &mut dyn Read,
        total_bytes: u64,
        final_sha256: &str,
        chunk_size: usize,
    ) -> Result<WorkspacePutChunkResult, TunnelError> {
        let expected_final =
            normalize_sha256_hex(final_sha256).map_err(|e| TunnelError::Protocol(e.message))?;
        let effective_chunk = if chunk_size == 0 {
            DEFAULT_SYNC_CHUNK_BYTES
        } else {
            chunk_size.clamp(1024, MAX_SYNC_CHUNK_BYTES)
        };
        let total_chunks = if total_bytes == 0 {
            1u32
        } else {
            total_bytes.div_ceil(effective_chunk as u64) as u32
        };

        let mut buf = vec![0u8; effective_chunk];
        let mut offset = 0u64;
        let mut seq = 0u32;
        let mut last_result: Option<WorkspacePutChunkResult> = None;

        if total_bytes == 0 {
            let chunk_sha = sha256_hex(&[]);
            let res = self.workspace_put_chunk(&WorkspacePutChunkParams {
                repo_path: Some(repo_path.to_string()),
                transfer_id: transfer_id.to_string(),
                seq: 0,
                total_chunks: 1,
                offset: 0,
                total_bytes: 0,
                chunk_sha256: chunk_sha,
                final_sha256: expected_final,
                payload_b64: String::new(),
                is_last: true,
            })?;
            return Ok(res);
        }

        while offset < total_bytes {
            let want = ((total_bytes - offset) as usize).min(effective_chunk);
            let mut filled = 0usize;
            while filled < want {
                let n =
                    reader
                        .read(&mut buf[filled..want])
                        .map_err(|e| TunnelError::Transport {
                            message: format!("failed to read upload stream: {e}"),
                            transient: false,
                        })?;
                if n == 0 {
                    return Err(TunnelError::Protocol(format!(
                        "unexpected EOF in upload stream at offset {} (expected {total_bytes})",
                        offset + filled as u64
                    )));
                }
                filled += n;
            }

            let slice = &buf[..filled];
            let chunk_sha = sha256_hex(slice);
            let is_last = offset + filled as u64 >= total_bytes;
            let params = WorkspacePutChunkParams {
                repo_path: Some(repo_path.to_string()),
                transfer_id: transfer_id.to_string(),
                seq,
                total_chunks,
                offset,
                total_bytes,
                chunk_sha256: chunk_sha.clone(),
                final_sha256: expected_final.clone(),
                payload_b64: STANDARD.encode(slice),
                is_last,
            };

            let ack = self.workspace_put_chunk(&params)?;
            if ack.chunk_sha256 != chunk_sha {
                return Err(TunnelError::Protocol(format!(
                    "chunk {seq} ack SHA-256 mismatch: expected {chunk_sha}, got {}",
                    ack.chunk_sha256
                )));
            }
            offset += filled as u64;
            seq += 1;
            last_result = Some(ack);
        }

        last_result.ok_or_else(|| TunnelError::Protocol("no chunks uploaded".to_string()))
    }

    /// Streams a local file to the remote daemon via [`Self::upload_stream_resumable`],
    /// computing its SHA-256 without loading the file into memory.
    pub fn upload_file_resumable(
        &self,
        repo_path: &str,
        transfer_id: &str,
        source_path: &Path,
        chunk_size: usize,
    ) -> Result<WorkspacePutChunkResult, TunnelError> {
        let (final_sha, total_bytes) = sha256_file(source_path).map_err(|e| {
            TunnelError::Protocol(format!("failed to hash local upload file: {}", e.message))
        })?;
        let mut file = fs::File::open(source_path).map_err(|e| TunnelError::Transport {
            message: format!("failed to open local upload file: {e}"),
            transient: false,
        })?;
        self.upload_stream_resumable(
            repo_path,
            transfer_id,
            &mut file,
            total_bytes,
            &final_sha,
            chunk_size,
        )
    }

    /// Downloads a staged transfer or live workspace snapshot in resumable chunks within
    /// `MAX_FRAME_BYTES`, verifying per-chunk and final SHA-256 into a `0600` temp file with
    /// pre-open symlink/FIFO guards before atomic rename into `dest_path`.
    pub fn download_stream_resumable(
        &self,
        repo_path: &str,
        transfer_id: &str,
        base_oid: Option<&str>,
        prepare_snapshot: bool,
        dest_path: &Path,
        chunk_size: usize,
    ) -> Result<StreamDownloadResult, TunnelError> {
        refuse_unsafe_file_target(dest_path).map_err(|e| TunnelError::Protocol(e.message))?;
        let effective_chunk = if chunk_size == 0 {
            DEFAULT_SYNC_CHUNK_BYTES
        } else {
            chunk_size.clamp(1024, MAX_SYNC_CHUNK_BYTES)
        };
        let parent = dest_path.parent().ok_or_else(|| {
            TunnelError::Protocol("download destination has no parent dir".into())
        })?;
        let file_name = dest_path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| TunnelError::Protocol("download destination has invalid name".into()))?;
        let temp_path = parent.join(format!(".{file_name}.{transfer_id}.part"));
        refuse_unsafe_file_target(&temp_path).map_err(|e| TunnelError::Protocol(e.message))?;

        let mut opts = OpenOptions::new();
        opts.create(true).truncate(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o600);
        }
        let mut file = opts.open(&temp_path).map_err(|e| TunnelError::Transport {
            message: format!("failed to create local download temp file: {e}"),
            transient: false,
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        }

        let mut hasher = Sha256::new();
        let mut offset = 0u64;
        let mut seq = 0u32;
        let mut expected_final_sha: Option<String> = None;
        let mut total_bytes = 0u64;
        let mut total_chunks = 0u32;

        loop {
            let chunk = self.workspace_get_chunk(&WorkspaceGetChunkParams {
                repo_path: Some(repo_path.to_string()),
                transfer_id: transfer_id.to_string(),
                seq,
                offset,
                chunk_size: Some(effective_chunk),
                base_oid: base_oid.map(str::to_string),
                prepare_snapshot: prepare_snapshot && seq == 0,
            })?;

            let decoded = STANDARD.decode(&chunk.payload_b64).map_err(|_| {
                let _ = fs::remove_file(&temp_path);
                TunnelError::Protocol("invalid base64 in workspace.get_chunk reply".into())
            })?;
            let actual_chunk_sha = sha256_hex(&decoded);
            if actual_chunk_sha != chunk.chunk_sha256 {
                let _ = fs::remove_file(&temp_path);
                return Err(TunnelError::Protocol(format!(
                    "download chunk {seq} SHA-256 mismatch: expected {}, got {actual_chunk_sha}",
                    chunk.chunk_sha256
                )));
            }
            if let Some(ref prev_sha) = expected_final_sha {
                if prev_sha != &chunk.final_sha256 {
                    let _ = fs::remove_file(&temp_path);
                    return Err(TunnelError::Protocol(
                        "remote final_sha256 changed mid-download".into(),
                    ));
                }
            } else {
                expected_final_sha = Some(chunk.final_sha256.clone());
                total_bytes = chunk.total_bytes;
                total_chunks = chunk.total_chunks;
            }

            hasher.update(&decoded);
            file.write_all(&decoded).map_err(|e| {
                let _ = fs::remove_file(&temp_path);
                TunnelError::Transport {
                    message: format!("failed writing downloaded chunk: {e}"),
                    transient: false,
                }
            })?;
            offset = offset.saturating_add(decoded.len() as u64);
            seq += 1;

            if chunk.is_last {
                break;
            }
        }

        file.flush().map_err(|e| {
            let _ = fs::remove_file(&temp_path);
            TunnelError::Transport {
                message: format!("failed flushing downloaded file: {e}"),
                transient: false,
            }
        })?;
        drop(file);

        let digest = hasher.finalize();
        let mut actual_final_sha = String::with_capacity(64);
        for b in digest {
            actual_final_sha.push_str(&format!("{b:02x}"));
        }
        let expected_final = expected_final_sha.unwrap_or_default();
        if offset != total_bytes || actual_final_sha != expected_final {
            let _ = fs::remove_file(&temp_path);
            return Err(TunnelError::Protocol(format!(
                "download final SHA-256/size mismatch: expected {expected_final} ({total_bytes}B), \
                 got {actual_final_sha} ({offset}B)"
            )));
        }

        refuse_unsafe_file_target(dest_path).map_err(|e| TunnelError::Protocol(e.message))?;
        fs::rename(&temp_path, dest_path).map_err(|e| {
            let _ = fs::remove_file(&temp_path);
            TunnelError::Transport {
                message: format!("failed atomic rename of downloaded file: {e}"),
                transient: false,
            }
        })?;

        Ok(StreamDownloadResult {
            transfer_id: transfer_id.to_string(),
            total_bytes,
            total_chunks,
            verified_sha256: actual_final_sha,
            path: dest_path.to_path_buf(),
        })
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
}
