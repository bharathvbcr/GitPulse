//! Open Agent Client Protocol (ACP) stdio JSON-RPC 2.0 client adapter.
//!
//! Speaks ACP over newline-delimited JSON-RPC 2.0 stdio:
//! - Spawns agent CLIs strictly through `crate::engine::process::build_capture_command`
//!   and `crate::procguard::spawn` so every subprocess inherits Waylode's
//!   pinned git environment, extended PATH, and process-group teardown.
//! - Supports `initialize`, `session/new`, `session/prompt`, streaming
//!   `session/update` notifications, `session/request_permission` fail-closed
//!   callbacks, and `session/cancel`.
//! - Enforces bounded NDJSON line reading (`MAX_ACP_LINE_BYTES`), bounded
//!   channels, bounded pending approvals, and fail-closed permission resolution
//!   (timeouts, dropped handlers, errors, or cancellations NEVER auto-allow).

pub mod protocol;

use crate::procguard::{self, Registration};
use protocol::{
    encode_error_response, encode_notification, encode_request, encode_response,
    parse_incoming_frame, AcpClientCapabilities, AcpClientInfo, AcpMcpServer,
    AcpPermissionDecision, CancelSessionParams, ContentBlock, IncomingFrame, InitializeParams,
    InitializeResult, NewSessionParams, NewSessionResult, PermissionOutcome, PromptParams,
    PromptResult, RequestPermissionParams, SessionUpdateNotification, ACP_PROTOCOL_VERSION,
    MAX_ACP_LINE_BYTES, MAX_PENDING_PERMISSIONS,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::future::Future;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::process::ChildStdin;
use tokio::sync::{mpsc, oneshot};

/// Default timeout for synchronous JSON-RPC calls (`initialize`, `session/new`).
pub const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(30);
/// Default timeout for `session/prompt` turns.
pub const DEFAULT_PROMPT_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// Default timeout waiting for an interactive permission decision before failing closed.
pub const DEFAULT_PERMISSION_TIMEOUT: Duration = Duration::from_secs(5 * 60);

const MAX_STDERR_LINES: usize = 200;

/// Launch specification for an ACP-capable agent subprocess.
#[derive(Debug, Clone)]
pub struct AcpLaunchConfig {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: BTreeMap<String, String>,
    pub rpc_timeout: Duration,
    pub prompt_timeout: Duration,
    pub permission_timeout: Duration,
    pub client_info: AcpClientInfo,
    pub client_capabilities: AcpClientCapabilities,
}

impl AcpLaunchConfig {
    pub fn new(program: impl Into<String>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: cwd.into(),
            env: BTreeMap::new(),
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
            prompt_timeout: DEFAULT_PROMPT_TIMEOUT,
            permission_timeout: DEFAULT_PERMISSION_TIMEOUT,
            client_info: AcpClientInfo::default(),
            client_capabilities: AcpClientCapabilities::default(),
        }
    }
}

/// Errors emitted by the ACP client adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AcpError {
    SpawnFailed(String),
    Io(String),
    RpcTimeout(String),
    RpcError { code: i64, message: String },
    InvalidFrame(String),
    PermissionNotFound { request_id: String },
    Closed,
}

impl std::fmt::Display for AcpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SpawnFailed(msg) => write!(f, "failed to spawn ACP agent: {msg}"),
            Self::Io(msg) => write!(f, "ACP stdio error: {msg}"),
            Self::RpcTimeout(method) => write!(f, "ACP RPC timeout waiting for '{method}'"),
            Self::RpcError { code, message } => write!(f, "ACP RPC error ({code}): {message}"),
            Self::InvalidFrame(msg) => write!(f, "invalid ACP frame: {msg}"),
            Self::PermissionNotFound { request_id } => {
                write!(
                    f,
                    "ACP permission request '{request_id}' not found or already resolved"
                )
            }
            Self::Closed => write!(f, "ACP transport closed"),
        }
    }
}

impl std::error::Error for AcpError {}

/// Pending `session/request_permission` request held for manual or callback resolution.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpPendingPermission {
    pub request_id: String,
    pub rpc_id: Value,
    pub params: RequestPermissionParams,
}

/// Events emitted from the ACP agent stream for consumers (UI, Mavi, tests).
#[derive(Debug, Clone, PartialEq)]
pub enum AcpEvent {
    SessionUpdate(SessionUpdateNotification),
    PermissionRequest(AcpPendingPermission),
    DiagnosticLine(String),
    StderrLine(String),
    Closed,
}

/// Async callback invoked for incoming `session/request_permission` requests.
///
/// Must explicitly return `AcpPermissionDecision::SelectOption { .. }` to allow;
/// any timeout, `Deny`, or `Cancel` fails closed.
pub type PermissionCallback = Arc<
    dyn Fn(RequestPermissionParams) -> Pin<Box<dyn Future<Output = AcpPermissionDecision> + Send>>
        + Send
        + Sync,
>;

type PendingCalls = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, AcpError>>>>>;

#[derive(Default)]
struct PendingPermissions {
    entries: HashMap<String, AcpPendingPermission>,
    order: VecDeque<String>,
}

impl PendingPermissions {
    fn insert_bounded(&mut self, req: AcpPendingPermission) {
        if !self.entries.contains_key(&req.request_id) {
            while self.entries.len() >= MAX_PENDING_PERMISSIONS {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                self.entries.remove(&oldest);
            }
            self.order.push_back(req.request_id.clone());
        }
        self.entries.insert(req.request_id.clone(), req);
    }

    fn remove(&mut self, request_id: &str) -> Option<AcpPendingPermission> {
        let removed = self.entries.remove(request_id);
        if removed.is_some() {
            self.order.retain(|id| id != request_id);
        }
        removed
    }

    fn drain_session(&mut self, session_id: &str) -> Vec<AcpPendingPermission> {
        let matching: Vec<String> = self
            .entries
            .iter()
            .filter(|(_, p)| p.params.session_id == session_id)
            .map(|(k, _)| k.clone())
            .collect();
        let mut out = Vec::with_capacity(matching.len());
        for id in matching {
            if let Some(item) = self.remove(&id) {
                out.push(item);
            }
        }
        out
    }

    fn drain_all(&mut self) -> Vec<AcpPendingPermission> {
        self.order.clear();
        self.entries.drain().map(|(_, v)| v).collect()
    }
}

/// Lifecycle phase of an ACP session for safe peer wake injection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcpSessionPhase {
    Ready,
    Idle,
    Working,
    Approval,
    Ended,
}

#[derive(Debug, Clone)]
struct AcpBusRegistration {
    peer_id: String,
    session_id: String,
    session_key: String,
    repo_root: Option<PathBuf>,
}

static ACP_SESSION_REGISTRY: OnceLock<Mutex<HashMap<String, Weak<AcpShared>>>> = OnceLock::new();

fn acp_registry() -> &'static Mutex<HashMap<String, Weak<AcpShared>>> {
    ACP_SESSION_REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Derives a deterministic, mailbox-safe session key (`[A-Za-z0-9._-]`, 1..=128
/// bytes, no leading `.` or `..`) for an ACP session id.
pub fn sanitize_acp_session_key(session_id: &str) -> String {
    let mut out = String::from("acp-");
    for ch in session_id.chars() {
        if out.len() >= 128 {
            break;
        }
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.len() <= 4 {
        out.push_str("session");
    }
    out
}

/// Returns the canonical `agent_bus` peer id for an ACP session.
pub fn peer_id_for_session(session_id: &str) -> String {
    format!("acp:{session_id}")
}

type BoxedWriter = Pin<Box<dyn AsyncWrite + Send>>;

struct AcpShared {
    config: AcpLaunchConfig,
    writer: Arc<tokio::sync::Mutex<BoxedWriter>>,
    next_id: AtomicU64,
    closed: AtomicBool,
    pending_calls: PendingCalls,
    pending_permissions: Arc<Mutex<PendingPermissions>>,
    events_tx: mpsc::Sender<AcpEvent>,
    permission_callback: Mutex<Option<PermissionCallback>>,
    stderr_tail: Mutex<VecDeque<String>>,
    phase: Mutex<AcpSessionPhase>,
    active_prompts: AtomicUsize,
    bus_registration: Mutex<Option<AcpBusRegistration>>,
    runtime_handle: Option<tokio::runtime::Handle>,
}

impl AcpShared {
    fn set_phase(&self, next: AcpSessionPhase) {
        let mut phase = self
            .phase
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if *phase == AcpSessionPhase::Ended && next != AcpSessionPhase::Ended {
            return;
        }
        *phase = next;
    }

    fn current_phase(&self) -> AcpSessionPhase {
        *self
            .phase
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn deregister_bus(&self) {
        let reg = self
            .bus_registration
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let Some(reg) = reg else {
            return;
        };
        if let Ok(mut map) = acp_registry().lock() {
            map.remove(&reg.peer_id);
        }
        if let Some(root) = reg.repo_root.as_deref() {
            if crate::repository_trust::require(root).is_ok() {
                let _ = crate::engine::agent_bus::deregister_peer(
                    &root.to_string_lossy(),
                    &reg.peer_id,
                );
            }
        }
    }

    fn restore_phase_after_approval(&self) {
        if self.closed.load(Ordering::Acquire) {
            self.set_phase(AcpSessionPhase::Ended);
            return;
        }
        let has_pending = !self
            .pending_permissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .is_empty();
        if has_pending {
            self.set_phase(AcpSessionPhase::Approval);
        } else if self.active_prompts.load(Ordering::Acquire) > 0 {
            self.set_phase(AcpSessionPhase::Working);
        } else {
            self.set_phase(AcpSessionPhase::Idle);
        }
    }
    async fn send_json(&self, value: &Value) -> Result<(), AcpError> {
        if self.closed.load(Ordering::Acquire) {
            return Err(AcpError::Closed);
        }
        let mut line = serde_json::to_string(value).map_err(|e| AcpError::Io(e.to_string()))?;
        line.push('\n');
        let mut writer = self.writer.lock().await;
        writer
            .write_all(line.as_bytes())
            .await
            .map_err(|e| AcpError::Io(e.to_string()))?;
        writer
            .flush()
            .await
            .map_err(|e| AcpError::Io(e.to_string()))
    }

    async fn call(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, AcpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending_calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, tx);

        let frame = encode_request(id, method, params);
        if let Err(err) = self.send_json(&frame).await {
            self.pending_calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&id);
            return Err(err);
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(AcpError::Closed),
            Err(_) => {
                self.pending_calls
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&id);
                Err(AcpError::RpcTimeout(method.to_string()))
            }
        }
    }

    fn push_stderr(&self, line: &str) {
        let redacted: String = dc_redact::redact_secrets(line).chars().take(2000).collect();
        let mut tail = self
            .stderr_tail
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if tail.len() >= MAX_STDERR_LINES {
            tail.pop_front();
        }
        tail.push_back(redacted.clone());
        drop(tail);
        let _ = self.events_tx.try_send(AcpEvent::StderrLine(redacted));
    }

    fn handle_incoming_line(self: &Arc<Self>, line: &str) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        let frame = match parse_incoming_frame(trimmed) {
            Ok(frame) => frame,
            Err(_) => {
                let redacted = dc_redact::redact_secrets(trimmed);
                let _ = self.events_tx.try_send(AcpEvent::DiagnosticLine(redacted));
                return;
            }
        };

        match frame {
            IncomingFrame::Response { id, result } => {
                let waiter = self
                    .pending_calls
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&id);
                if let Some(tx) = waiter {
                    let mapped =
                        result.map_err(|(code, message)| AcpError::RpcError { code, message });
                    let _ = tx.send(mapped);
                }
            }
            IncomingFrame::Notification { method, params } => {
                if method == "session/update" {
                    if let Ok(update) = serde_json::from_value::<SessionUpdateNotification>(params)
                    {
                        let _ = self.events_tx.try_send(AcpEvent::SessionUpdate(update));
                    }
                }
            }
            IncomingFrame::ServerRequest { id, method, params } => {
                if method == "session/request_permission" {
                    let parsed = match serde_json::from_value::<RequestPermissionParams>(params) {
                        Ok(p) => p,
                        Err(e) => {
                            let me = Arc::clone(self);
                            let err_frame = encode_error_response(
                                &id,
                                -32602,
                                &format!("invalid request_permission params: {e}"),
                            );
                            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                                handle.spawn(async move {
                                    let _ = me.send_json(&err_frame).await;
                                });
                            }
                            return;
                        }
                    };
                    let request_id = if !parsed.tool_call.tool_call_id.is_empty() {
                        parsed.tool_call.tool_call_id.clone()
                    } else {
                        format!("acp-perm-{id}")
                    };
                    let pending = AcpPendingPermission {
                        request_id: request_id.clone(),
                        rpc_id: id.clone(),
                        params: parsed.clone(),
                    };
                    let callback = self
                        .permission_callback
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone();

                    if let Some(cb) = callback {
                        // Drive the fail-closed callback on Tokio with bounded timeout.
                        let me = Arc::clone(self);
                        let timeout = self.config.permission_timeout;
                        let options = parsed.options.clone();
                        let fut = cb(parsed);
                        if let Ok(handle) = tokio::runtime::Handle::try_current() {
                            self.set_phase(AcpSessionPhase::Approval);
                            handle.spawn(async move {
                                let outcome = match tokio::time::timeout(timeout, fut).await {
                                    Ok(decision) => decision.into_outcome(&options),
                                    // Fail closed on timeout: NEVER auto-allow!
                                    Err(_) => PermissionOutcome::Cancelled,
                                };
                                let frame = encode_response(&id, json!({ "outcome": outcome }));
                                let _ = me.send_json(&frame).await;
                                me.restore_phase_after_approval();
                            });
                        } else {
                            // No runtime available: fail closed immediately.
                            self.set_phase(AcpSessionPhase::Approval);
                            self.pending_permissions
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .insert_bounded(pending.clone());
                            let _ = self
                                .events_tx
                                .try_send(AcpEvent::PermissionRequest(pending));
                        }
                    } else {
                        self.set_phase(AcpSessionPhase::Approval);
                        self.pending_permissions
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .insert_bounded(pending.clone());
                        let _ = self
                            .events_tx
                            .try_send(AcpEvent::PermissionRequest(pending));
                    }
                } else {
                    // Unknown server->client request: respond with JSON-RPC MethodNotFound.
                    let me = Arc::clone(self);
                    let err_frame = encode_error_response(
                        &id,
                        -32601,
                        &format!("unsupported method: {method}"),
                    );
                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn(async move {
                            let _ = me.send_json(&err_frame).await;
                        });
                    }
                }
            }
        }
    }

    fn finish_eof(self: &Arc<Self>) {
        self.closed.store(true, Ordering::Release);
        self.set_phase(AcpSessionPhase::Ended);
        self.deregister_bus();
        let calls: Vec<_> = self
            .pending_calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
            .collect();
        for (_, tx) in calls {
            let _ = tx.send(Err(AcpError::Closed));
        }
        let _ = self
            .pending_permissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain_all();
        let _ = self.events_tx.try_send(AcpEvent::Closed);
    }
}

/// Active Open Agent Client Protocol (ACP) stdio JSON-RPC 2.0 client.
pub struct AcpClient {
    shared: Arc<AcpShared>,
    child: Mutex<Option<(Child, Registration)>>,
    events_rx: tokio::sync::Mutex<mpsc::Receiver<AcpEvent>>,
}

impl Drop for AcpClient {
    fn drop(&mut self) {
        self.shared.closed.store(true, Ordering::Release);
        self.shared.set_phase(AcpSessionPhase::Ended);
        self.shared.deregister_bus();
        let child = self
            .child
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((mut child, registration)) = child {
            let _ = registration.stop_and_reap(&mut child, Duration::ZERO);
        }
    }
}

impl AcpClient {
    /// Spawns an ACP agent child process strictly via
    /// `crate::engine::process::build_capture_command` and `procguard::spawn`.
    pub fn spawn(
        config: AcpLaunchConfig,
        permission_callback: Option<PermissionCallback>,
    ) -> Result<Self, AcpError> {
        let arg_refs: Vec<&str> = config.args.iter().map(String::as_str).collect();
        let extra_env: Vec<(&str, &str)> = config
            .env
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let path_var = std::env::var_os("PATH");
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));

        let mut cmd = crate::engine::process::build_capture_command(
            &config.program,
            &arg_refs,
            Some(&config.cwd),
            &extra_env,
            path_var.as_deref(),
            home.as_deref(),
        );
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let (mut child, registration) =
            procguard::spawn(&mut cmd, "acp agent", crate::procguard::Ownership::Owned)
                .map_err(|e| AcpError::SpawnFailed(format!("{}: {e}", config.program)))?;

        let Some(stdin) = child.stdin.take() else {
            let _ = registration.stop_and_reap(&mut child, Duration::ZERO);
            return Err(AcpError::SpawnFailed("child stdin unavailable".into()));
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = registration.stop_and_reap(&mut child, Duration::ZERO);
            return Err(AcpError::SpawnFailed("child stdout unavailable".into()));
        };
        let stderr = child.stderr.take();

        let stdin = match ChildStdin::from_std(stdin) {
            Ok(s) => s,
            Err(e) => {
                let _ = registration.stop_and_reap(&mut child, Duration::ZERO);
                return Err(AcpError::SpawnFailed(format!("child stdin: {e}")));
            }
        };

        let (events_tx, events_rx) = mpsc::channel(256);
        let runtime_handle = tokio::runtime::Handle::try_current().ok();
        let shared = Arc::new(AcpShared {
            config,
            writer: Arc::new(tokio::sync::Mutex::new(Box::pin(stdin))),
            next_id: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            pending_calls: Arc::new(Mutex::new(HashMap::new())),
            pending_permissions: Arc::new(Mutex::new(PendingPermissions::default())),
            events_tx,
            permission_callback: Mutex::new(permission_callback),
            stderr_tail: Mutex::new(VecDeque::new()),
            phase: Mutex::new(AcpSessionPhase::Ready),
            active_prompts: AtomicUsize::new(0),
            bus_registration: Mutex::new(None),
            runtime_handle: runtime_handle.clone(),
        });

        let out_shared = Arc::clone(&shared);
        if let Err(e) = crate::supervisor::spawn_one_of_many("acp-stdout", "acp", move || {
            let _guard = runtime_handle.as_ref().map(|h| h.enter());
            read_bounded_sync_lines(stdout, MAX_ACP_LINE_BYTES, |line| {
                out_shared.handle_incoming_line(&line);
            });
            out_shared.finish_eof();
        }) {
            let _ = registration.stop_and_reap(&mut child, Duration::ZERO);
            return Err(AcpError::SpawnFailed(format!("stdout reader: {e}")));
        }

        if let Some(stderr) = stderr {
            let err_shared = Arc::clone(&shared);
            let _ = crate::supervisor::spawn_one_of_many("acp-stderr", "acp", move || {
                read_bounded_sync_lines(stderr, 64 * 1024, |line| {
                    err_shared.push_stderr(&line);
                });
            });
        }

        Ok(Self {
            shared,
            child: Mutex::new(Some((child, registration))),
            events_rx: tokio::sync::Mutex::new(events_rx),
        })
    }

    /// Installs or replaces the permission callback after construction.
    pub fn set_permission_callback(&self, cb: Option<PermissionCallback>) {
        *self
            .shared
            .permission_callback
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = cb;
    }

    /// Performs the ACP `initialize` handshake.
    pub async fn initialize(&self) -> Result<InitializeResult, AcpError> {
        let params = InitializeParams {
            protocol_version: ACP_PROTOCOL_VERSION,
            client_capabilities: self.shared.config.client_capabilities.clone(),
            client_info: self.shared.config.client_info.clone(),
        };
        let params_val =
            serde_json::to_value(params).map_err(|e| AcpError::InvalidFrame(e.to_string()))?;
        let raw = self
            .shared
            .call("initialize", params_val, self.shared.config.rpc_timeout)
            .await?;
        serde_json::from_value::<InitializeResult>(raw)
            .map_err(|e| AcpError::InvalidFrame(format!("initialize result: {e}")))
    }

    /// Opens a new ACP session in `cwd` (`session/new`) and registers the live
    /// thread on `agent_bus` when `cwd` belongs to a trusted git repository.
    pub async fn new_session(
        &self,
        cwd: impl Into<String>,
        mcp_servers: Vec<AcpMcpServer>,
    ) -> Result<NewSessionResult, AcpError> {
        let cwd_str = cwd.into();
        let params = NewSessionParams {
            cwd: cwd_str.clone(),
            mcp_servers,
        };
        let params_val =
            serde_json::to_value(params).map_err(|e| AcpError::InvalidFrame(e.to_string()))?;
        let raw = self
            .shared
            .call("session/new", params_val, self.shared.config.rpc_timeout)
            .await?;
        let res = serde_json::from_value::<NewSessionResult>(raw)
            .map_err(|e| AcpError::InvalidFrame(format!("session/new result: {e}")))?;

        self.register_session_on_bus(&res.session_id, &cwd_str);
        Ok(res)
    }

    fn register_session_on_bus(&self, session_id: &str, cwd: &str) {
        let peer_id = peer_id_for_session(session_id);
        let session_key = sanitize_acp_session_key(session_id);
        let repo_root = crate::engine::find_git_root(Path::new(cwd));

        if let Some(root) = repo_root.as_deref() {
            if crate::repository_trust::require(root).is_ok() {
                let root_str = root.to_string_lossy().into_owned();
                let _ = crate::engine::agent_bus::upsert_peer(
                    &root_str,
                    crate::engine::agent_bus::PeerUpsert {
                        peer_id: Some(peer_id.clone()),
                        provider: "acp".to_owned(),
                        surface: "acp".to_owned(),
                        worktree_path: root_str.clone(),
                        provider_session_id: Some(session_key.clone()),
                        turn_state: Some("idle".to_owned()),
                        auto_wake: Some(true),
                        ..Default::default()
                    },
                );
            }
        }

        // Replace any prior registration on this client cleanly.
        self.shared.deregister_bus();
        *self
            .shared
            .bus_registration
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(AcpBusRegistration {
            peer_id: peer_id.clone(),
            session_id: session_id.to_owned(),
            session_key,
            repo_root,
        });
        if let Ok(mut map) = acp_registry().lock() {
            map.retain(|_, w| w.strong_count() > 0);
            map.insert(peer_id, Arc::downgrade(&self.shared));
        }
        self.shared.set_phase(AcpSessionPhase::Idle);
    }

    /// Returns the current lifecycle phase of this ACP session.
    pub fn phase(&self) -> AcpSessionPhase {
        self.shared.current_phase()
    }

    /// Sends a structured `session/prompt` turn and awaits its completion.
    pub async fn prompt(
        &self,
        session_id: impl Into<String>,
        prompt: Vec<ContentBlock>,
    ) -> Result<PromptResult, AcpError> {
        struct PromptPhaseGuard(Arc<AcpShared>);
        impl Drop for PromptPhaseGuard {
            fn drop(&mut self) {
                let prev = self.0.active_prompts.fetch_sub(1, Ordering::AcqRel);
                if prev <= 1 {
                    self.0.restore_phase_after_approval();
                }
            }
        }

        self.shared.active_prompts.fetch_add(1, Ordering::AcqRel);
        self.shared.set_phase(AcpSessionPhase::Working);
        let _guard = PromptPhaseGuard(Arc::clone(&self.shared));

        let params = PromptParams {
            session_id: session_id.into(),
            prompt,
        };
        let params_val =
            serde_json::to_value(params).map_err(|e| AcpError::InvalidFrame(e.to_string()))?;
        let raw = self
            .shared
            .call(
                "session/prompt",
                params_val,
                self.shared.config.prompt_timeout,
            )
            .await?;
        serde_json::from_value::<PromptResult>(raw)
            .map_err(|e| AcpError::InvalidFrame(format!("session/prompt result: {e}")))
    }

    /// Sends a `session/cancel` notification for `session_id` and fails closed
    /// any pending permission requests belonging to that session.
    pub async fn cancel(&self, session_id: impl Into<String>) -> Result<(), AcpError> {
        let session_id = session_id.into();
        let pending = self
            .shared
            .pending_permissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain_session(&session_id);
        for req in pending {
            let frame = encode_response(
                &req.rpc_id,
                json!({ "outcome": PermissionOutcome::Cancelled }),
            );
            let _ = self.shared.send_json(&frame).await;
        }
        let params = CancelSessionParams { session_id };
        let params_val =
            serde_json::to_value(params).map_err(|e| AcpError::InvalidFrame(e.to_string()))?;
        let frame = encode_notification("session/cancel", params_val);
        self.shared.send_json(&frame).await
    }

    /// Manually resolves a queued `session/request_permission` request (when no
    /// automatic callback was installed).
    pub async fn resolve_permission(
        &self,
        request_id: &str,
        decision: AcpPermissionDecision,
    ) -> Result<PermissionOutcome, AcpError> {
        let req = self
            .shared
            .pending_permissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(request_id)
            .ok_or_else(|| AcpError::PermissionNotFound {
                request_id: request_id.to_string(),
            })?;
        let outcome = decision.into_outcome(&req.params.options);
        let frame = encode_response(&req.rpc_id, json!({ "outcome": outcome }));
        self.shared.send_json(&frame).await?;
        self.shared.restore_phase_after_approval();
        Ok(outcome)
    }

    /// Receives the next ACP event (`SessionUpdate`, `PermissionRequest`,
    /// `DiagnosticLine`, `StderrLine`, or `Closed`).
    pub async fn next_event(&self) -> Option<AcpEvent> {
        self.events_rx.lock().await.recv().await
    }

    /// Lists currently queued manual permission requests.
    pub fn open_permissions(&self) -> Vec<AcpPendingPermission> {
        self.shared
            .pending_permissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .values()
            .cloned()
            .collect()
    }

    /// Recent redacted stderr tail lines.
    pub fn stderr_tail(&self) -> Vec<String> {
        self.shared
            .stderr_tail
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .cloned()
            .collect()
    }

    /// Shuts down the ACP child process (if spawned) and closes pending calls.
    pub async fn shutdown(&self) {
        self.shared.closed.store(true, Ordering::Release);
        let pending = self
            .shared
            .pending_permissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain_all();
        for req in pending {
            let _ = req;
        }
        let child = self
            .child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((mut child, registration)) = child {
            let _ = registration.stop_and_reap(&mut child, Duration::ZERO);
        }
        self.shared.finish_eof();
    }
}

/// Claims the next wakeable mailbox envelope for a registered live ACP session
/// and injects it via `session/prompt` ONLY when the session phase is `Ready`
/// or `Idle` (never interrupting `Working` or `Approval`).
///
/// Returns `Ok(true)` if an envelope was claimed and dispatched, `Ok(false)` if
/// the peer is not registered, busy (`Working`/`Approval`), closed, or has no
/// wakeable pending envelope.
pub fn wake_registered_peer(peer_id: &str) -> Result<bool, String> {
    let mailbox = crate::agent_mailbox::Mailbox::at_default().map_err(|e| e.to_string())?;
    wake_registered_peer_with_mailbox(peer_id, &mailbox)
}

/// Variant of [`wake_registered_peer`] accepting an explicit [`crate::agent_mailbox::Mailbox`]
/// (used by tests and callers with a custom mailbox root).
pub(crate) fn wake_registered_peer_with_mailbox(
    peer_id: &str,
    mailbox: &crate::agent_mailbox::Mailbox,
) -> Result<bool, String> {
    let shared = {
        let mut map = acp_registry()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.retain(|_, w| w.strong_count() > 0);
        let Some(weak) = map.get(peer_id) else {
            return Ok(false);
        };
        let Some(arc) = weak.upgrade() else {
            map.remove(peer_id);
            return Ok(false);
        };
        arc
    };

    if shared.closed.load(Ordering::Acquire) {
        return Ok(false);
    }

    // Enforce idle/ready guardrail: never interrupt Working, Approval, or Ended.
    {
        let phase = shared.current_phase();
        let has_pending_perm = !shared
            .pending_permissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entries
            .is_empty();
        if !matches!(phase, AcpSessionPhase::Ready | AcpSessionPhase::Idle)
            || has_pending_perm
            || shared.active_prompts.load(Ordering::Acquire) > 0
        {
            return Ok(false);
        }
    }

    let reg = shared
        .bus_registration
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let Some(reg) = reg else {
        return Ok(false);
    };

    let Some(handle) = shared
        .runtime_handle
        .clone()
        .or_else(|| tokio::runtime::Handle::try_current().ok())
    else {
        return Err("no Tokio runtime handle available for ACP wake".into());
    };

    let Some(envelope) = mailbox
        .try_claim_batch_filtered(
            &reg.session_key,
            1,
            SystemTime::now(),
            crate::hooks::deliver::wake_filter,
        )
        .map_err(|e| e.to_string())?
        .pop()
    else {
        return Ok(false);
    };

    let formatted =
        crate::hooks::deliver::render_message(&envelope, reg.repo_root.as_deref(), Some(peer_id));
    let params = PromptParams {
        session_id: reg.session_id.clone(),
        prompt: vec![ContentBlock::text(formatted)],
    };
    let params_val =
        serde_json::to_value(params).map_err(|e| format!("encode ACP wake prompt: {e}"))?;

    // Mark Working synchronously before spawning so concurrent wakes cannot double-inject.
    shared.active_prompts.fetch_add(1, Ordering::AcqRel);
    shared.set_phase(AcpSessionPhase::Working);
    crate::hooks::deliver::acknowledge_read(&envelope, reg.repo_root.as_deref(), Some(peer_id));

    let wake_shared = Arc::clone(&shared);
    handle.spawn(async move {
        let timeout = wake_shared.config.prompt_timeout;
        let _ = wake_shared
            .call("session/prompt", params_val, timeout)
            .await;
        let prev = wake_shared.active_prompts.fetch_sub(1, Ordering::AcqRel);
        if prev <= 1 {
            wake_shared.restore_phase_after_approval();
        }
    });

    Ok(true)
}

/// Reads newline-delimited frames synchronously with a strict per-line byte ceiling.
fn read_bounded_sync_lines(reader: impl Read, max_bytes: usize, mut on_line: impl FnMut(String)) {
    let mut reader = BufReader::with_capacity(64 * 1024, reader);
    let mut buf = Vec::new();
    let mut overflow = false;
    loop {
        let available = match reader.fill_buf() {
            Ok([]) => break,
            Ok(bytes) => bytes,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let (chunk, found) = match available.iter().position(|b| *b == b'\n') {
            Some(at) => (&available[..at], true),
            None => (available, false),
        };
        if overflow || buf.len() + chunk.len() > max_bytes {
            overflow = true;
            buf.clear();
        } else {
            buf.extend_from_slice(chunk);
        }
        let used = chunk.len() + usize::from(found);
        reader.consume(used);
        if found {
            if !overflow {
                let line = String::from_utf8_lossy(&buf)
                    .trim_end_matches('\r')
                    .to_owned();
                if !line.trim().is_empty() {
                    on_line(line);
                }
            }
            overflow = false;
            buf.clear();
        }
    }
    if !overflow && !buf.is_empty() {
        let line = String::from_utf8_lossy(&buf).into_owned();
        if !line.trim().is_empty() {
            on_line(line);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{PermissionOption, PermissionOptionKind, SessionUpdate, StopReason};
    use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWriteExt, BufReader};

    /// Reads newline-delimited frames asynchronously with a strict per-line byte ceiling.
    async fn read_bounded_async_lines<R: AsyncRead + Unpin>(
        reader: R,
        max_bytes: usize,
        mut on_line: impl FnMut(String),
    ) {
        let mut reader = BufReader::with_capacity(64 * 1024, reader);
        let mut buf = Vec::new();
        let mut overflow = false;
        loop {
            let available = match reader.fill_buf().await {
                Ok([]) => break,
                Ok(bytes) => bytes,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            let (chunk, found) = match available.iter().position(|b| *b == b'\n') {
                Some(at) => (&available[..at], true),
                None => (available, false),
            };
            if overflow || buf.len() + chunk.len() > max_bytes {
                overflow = true;
                buf.clear();
            } else {
                buf.extend_from_slice(chunk);
            }
            let used = chunk.len() + usize::from(found);
            reader.consume(used);
            if found {
                if !overflow {
                    let line = String::from_utf8_lossy(&buf)
                        .trim_end_matches('\r')
                        .to_owned();
                    if !line.trim().is_empty() {
                        on_line(line);
                    }
                }
                overflow = false;
                buf.clear();
            }
        }
        if !overflow && !buf.is_empty() {
            let line = String::from_utf8_lossy(&buf).into_owned();
            if !line.trim().is_empty() {
                on_line(line);
            }
        }
    }

    impl AcpClient {
        /// Creates an [`AcpClient`] over arbitrary async stdio streams, for
        /// deterministic mock-stdio tests without spawning a subprocess. It lives
        /// with the tests because its reader is a bare `tokio::spawn`, which
        /// production code may not start (`tests/supervised_threads.rs`).
        fn from_io<R, W>(
            reader: R,
            writer: W,
            config: AcpLaunchConfig,
            permission_callback: Option<PermissionCallback>,
        ) -> Self
        where
            R: AsyncRead + Unpin + Send + 'static,
            W: AsyncWrite + Unpin + Send + 'static,
        {
            let (events_tx, events_rx) = mpsc::channel(256);
            let runtime_handle = tokio::runtime::Handle::try_current().ok();
            let shared = Arc::new(AcpShared {
                config,
                writer: Arc::new(tokio::sync::Mutex::new(Box::pin(writer))),
                next_id: AtomicU64::new(1),
                closed: AtomicBool::new(false),
                pending_calls: Arc::new(Mutex::new(HashMap::new())),
                pending_permissions: Arc::new(Mutex::new(PendingPermissions::default())),
                events_tx,
                permission_callback: Mutex::new(permission_callback),
                stderr_tail: Mutex::new(VecDeque::new()),
                phase: Mutex::new(AcpSessionPhase::Ready),
                active_prompts: AtomicUsize::new(0),
                bus_registration: Mutex::new(None),
                runtime_handle,
            });

            let task_shared = Arc::clone(&shared);
            tokio::spawn(async move {
                read_bounded_async_lines(reader, MAX_ACP_LINE_BYTES, |line| {
                    task_shared.handle_incoming_line(&line);
                })
                .await;
                task_shared.finish_eof();
            });

            Self {
                shared,
                child: Mutex::new(None),
                events_rx: tokio::sync::Mutex::new(events_rx),
            }
        }
    }

    fn test_config() -> AcpLaunchConfig {
        let mut cfg = AcpLaunchConfig::new("mock-acp", "/tmp");
        cfg.rpc_timeout = Duration::from_secs(2);
        cfg.prompt_timeout = Duration::from_secs(2);
        cfg.permission_timeout = Duration::from_millis(80);
        cfg
    }

    #[tokio::test]
    async fn handshake_new_session_and_streaming_prompt_work_end_to_end() {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);

        let client = AcpClient::from_io(client_read, client_write, test_config(), None);

        let server_task = tokio::spawn(async move {
            let mut lines = BufReader::new(server_read).lines();

            // 1. initialize
            let init_req: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(init_req["method"], "initialize");
            assert_eq!(init_req["params"]["protocolVersion"], ACP_PROTOCOL_VERSION);
            let resp = json!({
                "jsonrpc": "2.0",
                "id": init_req["id"],
                "result": {
                    "protocolVersion": ACP_PROTOCOL_VERSION,
                    "agentInfo": { "name": "mock-opencode", "version": "1.0.0" },
                    "agentCapabilities": { "loadSession": true }
                }
            });
            server_write
                .write_all(format!("{resp}\n").as_bytes())
                .await
                .unwrap();

            // 2. session/new
            let new_req: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(new_req["method"], "session/new");
            let resp = json!({
                "jsonrpc": "2.0",
                "id": new_req["id"],
                "result": { "sessionId": "sess-42" }
            });
            server_write
                .write_all(format!("{resp}\n").as_bytes())
                .await
                .unwrap();

            // 3. session/prompt -> stream chunks + tool call -> prompt response
            let prompt_req: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(prompt_req["method"], "session/prompt");
            assert_eq!(prompt_req["params"]["sessionId"], "sess-42");

            let updates = [
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "sess-42",
                        "update": {
                            "sessionUpdate": "agent_thought_chunk",
                            "content": { "type": "text", "text": "thinking..." }
                        }
                    }
                }),
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "sess-42",
                        "update": {
                            "sessionUpdate": "tool_call",
                            "toolCallId": "tc-1",
                            "title": "Read src/main.rs",
                            "kind": "read",
                            "status": "in_progress",
                            "locations": [{ "path": "src/main.rs", "line": 12 }]
                        }
                    }
                }),
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "sess-42",
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": { "type": "text", "text": "Done!" }
                        }
                    }
                }),
            ];
            for u in updates {
                server_write
                    .write_all(format!("{u}\n").as_bytes())
                    .await
                    .unwrap();
            }

            let done = json!({
                "jsonrpc": "2.0",
                "id": prompt_req["id"],
                "result": { "stopReason": "end_turn", "totalCostUsd": 0.04 }
            });
            server_write
                .write_all(format!("{done}\n").as_bytes())
                .await
                .unwrap();
        });

        let init = client.initialize().await.expect("initialize");
        assert_eq!(init.protocol_version, ACP_PROTOCOL_VERSION);

        let session = client
            .new_session("/tmp/repo", vec![])
            .await
            .expect("session/new");
        assert_eq!(session.session_id, "sess-42");

        let result = client
            .prompt("sess-42", vec![ContentBlock::text("Explain main.rs")])
            .await
            .expect("session/prompt");
        assert_eq!(result.stop_reason, StopReason::EndTurn);
        assert_eq!(result.total_cost_usd, Some(0.04));

        let mut seen_updates = Vec::new();
        while let Some(ev) = tokio::time::timeout(Duration::from_millis(200), client.next_event())
            .await
            .ok()
            .flatten()
        {
            if let AcpEvent::SessionUpdate(u) = ev {
                seen_updates.push(u.update);
                if seen_updates.len() == 3 {
                    break;
                }
            }
        }
        assert_eq!(seen_updates.len(), 3);
        assert!(matches!(
            &seen_updates[0],
            SessionUpdate::AgentThoughtChunk { content: ContentBlock::Text { text } } if text == "thinking..."
        ));
        assert!(matches!(
            &seen_updates[1],
            SessionUpdate::ToolCall { tool_call_id, .. } if tool_call_id == "tc-1"
        ));
        assert!(matches!(
            &seen_updates[2],
            SessionUpdate::AgentMessageChunk { content: ContentBlock::Text { text } } if text == "Done!"
        ));

        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn permission_callback_allows_denies_and_fails_closed_on_timeout() {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);

        // Callback approves tool_call_id "tc-allow", denies "tc-deny", and sleeps past timeout on "tc-timeout".
        let cb: PermissionCallback = Arc::new(|req| {
            Box::pin(async move {
                match req.tool_call.tool_call_id.as_str() {
                    "tc-allow" => AcpPermissionDecision::SelectOption {
                        option_id: "allow-once".into(),
                    },
                    "tc-deny" => AcpPermissionDecision::Deny,
                    _ => {
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        // Even if it returned SelectOption later, timeout must already have cancelled.
                        AcpPermissionDecision::SelectOption {
                            option_id: "allow-once".into(),
                        }
                    }
                }
            })
        });

        let client = AcpClient::from_io(client_read, client_write, test_config(), Some(cb));

        let send_perm = |id: u64, tc_id: &str| {
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "session/request_permission",
                "params": {
                    "sessionId": "sess-1",
                    "toolCall": { "toolCallId": tc_id, "title": "Run shell", "kind": "execute" },
                    "options": [
                        { "optionId": "allow-once", "name": "Allow once", "kind": "allow_once" },
                        { "optionId": "reject-once", "name": "Reject", "kind": "reject_once" }
                    ]
                }
            })
        };

        let mut lines = BufReader::new(server_read).lines();

        // 1. Explicit allow
        server_write
            .write_all(format!("{}\n", send_perm(10, "tc-allow")).as_bytes())
            .await
            .unwrap();
        let resp1: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(resp1["id"], 10);
        assert_eq!(resp1["result"]["outcome"]["outcome"], "selected");
        assert_eq!(resp1["result"]["outcome"]["optionId"], "allow-once");

        // 2. Explicit deny picks reject_once
        server_write
            .write_all(format!("{}\n", send_perm(11, "tc-deny")).as_bytes())
            .await
            .unwrap();
        let resp2: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(resp2["id"], 11);
        assert_eq!(resp2["result"]["outcome"]["outcome"], "selected");
        assert_eq!(resp2["result"]["outcome"]["optionId"], "reject-once");

        // 3. Timeout fails closed to "cancelled" (NEVER auto-allows!)
        server_write
            .write_all(format!("{}\n", send_perm(12, "tc-timeout")).as_bytes())
            .await
            .unwrap();
        let resp3: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(resp3["id"], 12);
        assert_eq!(resp3["result"]["outcome"]["outcome"], "cancelled");

        drop(client);
    }

    #[tokio::test]
    async fn cancel_sends_notification_and_cancels_pending_manual_permissions() {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let (client_read, client_write) = tokio::io::split(client_io);
        let (server_read, mut server_write) = tokio::io::split(server_io);

        let client = AcpClient::from_io(client_read, client_write, test_config(), None);
        let mut lines = BufReader::new(server_read).lines();

        let perm = json!({
            "jsonrpc": "2.0",
            "id": 99,
            "method": "session/request_permission",
            "params": {
                "sessionId": "sess-cancel",
                "toolCall": { "toolCallId": "tc-pending", "title": "Write file" },
                "options": [
                    { "optionId": "allow-once", "name": "Allow", "kind": "allow_once" }
                ]
            }
        });
        server_write
            .write_all(format!("{perm}\n").as_bytes())
            .await
            .unwrap();

        let ev = tokio::time::timeout(Duration::from_secs(1), client.next_event())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(ev, AcpEvent::PermissionRequest(p) if p.request_id == "tc-pending"));
        assert_eq!(client.open_permissions().len(), 1);

        client.cancel("sess-cancel").await.expect("cancel");
        assert_eq!(client.open_permissions().len(), 0);

        // Server receives cancelled permission response followed by session/cancel notification.
        let r1: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(r1["id"], 99);
        assert_eq!(r1["result"]["outcome"]["outcome"], "cancelled");

        let r2: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(r2["method"], "session/cancel");
        assert_eq!(r2["params"]["sessionId"], "sess-cancel");
    }

    #[test]
    fn unknown_option_id_fails_closed_to_cancelled() {
        let options = vec![PermissionOption {
            option_id: "allow-once".into(),
            name: "Allow once".into(),
            kind: PermissionOptionKind::AllowOnce,
        }];
        let outcome = AcpPermissionDecision::SelectOption {
            option_id: "forged-option".into(),
        }
        .into_outcome(&options);
        assert_eq!(outcome, PermissionOutcome::Cancelled);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn spawn_uses_capture_command_seam_and_speaks_stdio() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let script = temp.path().join("mock-acp.sh");
        std::fs::write(
            &script,
            r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentInfo":{"name":"sh-acp"}}}\n'
      ;;
    *'"method":"session/new"'*)
      printf '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"sh-sess-1"}}\n'
      ;;
    *'"method":"session/prompt"'*)
      printf '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"sh-sess-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hello from spawn"}}}}\n'
      printf '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}\n'
      ;;
  esac
done
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

        let cfg = AcpLaunchConfig::new(script.to_string_lossy().into_owned(), temp.path());
        let client = AcpClient::spawn(cfg, None).expect("spawn mock ACP");
        let init = client.initialize().await.expect("initialize");
        assert_eq!(init.protocol_version, 1);
        let sess = client
            .new_session(temp.path().to_string_lossy().into_owned(), vec![])
            .await
            .expect("session/new");
        assert_eq!(sess.session_id, "sh-sess-1");
        let res = client
            .prompt("sh-sess-1", vec![ContentBlock::text("hi")])
            .await
            .expect("prompt");
        assert_eq!(res.stop_reason, StopReason::EndTurn);
        client.shutdown().await;
    }

    #[tokio::test]
    async fn acp_session_registers_on_bus_wakes_only_when_idle_and_deregisters_on_drop() {
        let repo_dir = crate::codeintel::tests::repo_with_one_generation();
        let repo = repo_dir.path().to_string_lossy().into_owned();
        crate::test_support::trust_repo(repo_dir.path());

        let mb_dir = tempfile::tempdir().unwrap();
        let mailbox = crate::agent_mailbox::Mailbox::new(mb_dir.path().join("mailbox"));

        let (client_to_server, server_from_client) = tokio::io::duplex(16 * 1024);
        let (mut server_to_client, client_from_server) = tokio::io::duplex(16 * 1024);
        let mut server_lines = BufReader::new(server_from_client).lines();

        let client = AcpClient::from_io(client_from_server, client_to_server, test_config(), None);

        let session_id = "acp-live-42";
        let peer_id = peer_id_for_session(session_id);
        let session_key = sanitize_acp_session_key(session_id);
        assert!(crate::agent_mailbox::is_valid_session_key(&session_key));

        let repo_for_new = repo.clone();
        let new_fut = client.new_session(repo_for_new, vec![]);
        let server_new = async {
            let line = server_lines.next_line().await.unwrap().unwrap();
            let req: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(req["method"], "session/new");
            let resp = encode_response(&req["id"], json!({ "sessionId": session_id }));
            server_to_client
                .write_all(format!("{resp}\n").as_bytes())
                .await
                .unwrap();
        };
        let (sess_res, ()) = tokio::join!(new_fut, server_new);
        assert_eq!(sess_res.unwrap().session_id, session_id);
        assert_eq!(client.phase(), AcpSessionPhase::Idle);

        // Verify agent_bus registration exists.
        let peers = crate::engine::agent_bus::list_stored_peers(&repo).unwrap();
        assert!(
            peers.iter().any(|p| p.peer_id == peer_id
                && p.provider == "acp"
                && p.provider_session_id.as_deref() == Some(session_key.as_str())),
            "expected ACP peer {peer_id} on agent_bus, got {peers:?}"
        );

        // Deposit a wakeable peer envelope into the ACP session mailbox.
        mailbox
            .deposit_with_provenance(
                &session_key,
                "acp-wake-1",
                "check build logs",
                crate::agent_mailbox::EnvelopeProvenance::PeerAgent {
                    msg_id: "acp-wake-1".into(),
                    from_peer: "claude:lead".into(),
                    provider: "claude".into(),
                    branch: "main".into(),
                    thread_key: "thr-acp".into(),
                    hop: 1,
                    max_hops: 6,
                    truncated_in_bus: false,
                    repo_root: repo.clone(),
                },
                SystemTime::now(),
            )
            .unwrap();

        // While in Approval phase (pending permission), wake MUST NOT interrupt.
        let perm_req = json!({
            "jsonrpc": "2.0",
            "id": 77,
            "method": "session/request_permission",
            "params": {
                "sessionId": session_id,
                "toolCall": { "toolCallId": "tc-approval", "title": "Run tool" },
                "options": [{ "optionId": "allow", "name": "Allow", "kind": "allow_once" }]
            }
        });
        server_to_client
            .write_all(format!("{perm_req}\n").as_bytes())
            .await
            .unwrap();
        let ev = tokio::time::timeout(Duration::from_secs(2), client.next_event())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(ev, AcpEvent::PermissionRequest(_)));
        assert_eq!(client.phase(), AcpSessionPhase::Approval);
        assert_eq!(
            wake_registered_peer_with_mailbox(&peer_id, &mailbox).unwrap(),
            false,
            "ACP wake must never interrupt Approval phase"
        );
        assert_eq!(mailbox.pending(&session_key), 1);

        // Resolve permission -> returns to Idle.
        client
            .resolve_permission("tc-approval", AcpPermissionDecision::Cancel)
            .await
            .unwrap();
        let _perm_reply = server_lines.next_line().await.unwrap().unwrap();
        assert_eq!(client.phase(), AcpSessionPhase::Idle);

        // Now wake injects session/prompt over ACP stdio.
        assert_eq!(
            wake_registered_peer_with_mailbox(&peer_id, &mailbox).unwrap(),
            true
        );
        assert_eq!(client.phase(), AcpSessionPhase::Working);
        let prompt_line = tokio::time::timeout(Duration::from_secs(2), server_lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let prompt_req: Value = serde_json::from_str(&prompt_line).unwrap();
        assert_eq!(prompt_req["method"], "session/prompt");
        assert_eq!(prompt_req["params"]["sessionId"], session_id);
        let injected_text = prompt_req["params"]["prompt"][0]["text"].as_str().unwrap();
        assert!(
            injected_text.contains("check build logs"),
            "expected injected prompt to contain envelope body, got {injected_text}"
        );

        // While Working, a second wake MUST NOT interrupt.
        assert_eq!(
            wake_registered_peer_with_mailbox(&peer_id, &mailbox).unwrap(),
            false,
            "ACP wake must never interrupt Working phase"
        );

        // Dropping client deregisters peer from agent_bus.
        drop(client);
        let remaining = crate::engine::agent_bus::list_stored_peers(&repo).unwrap();
        assert!(
            !remaining.iter().any(|p| p.peer_id == peer_id),
            "expected ACP peer {peer_id} to be deregistered on drop"
        );
    }
}
