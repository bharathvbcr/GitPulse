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
use std::path::PathBuf;
use std::pin::Pin;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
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
    /// Optional Waylode isolation spec applied before spawning the ACP binary.
    /// Under `Contained` posture, `AcpClient::spawn` wraps the binary with
    /// `isolation::os_sandbox::wrap_command` and strips host credential/socket
    /// variables, failing closed if the OS sandbox binary is unavailable.
    pub isolation: Option<crate::isolation::policy::IsolationSpawnSpec>,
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
            isolation: None,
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
}

impl AcpShared {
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
                            handle.spawn(async move {
                                let outcome = match tokio::time::timeout(timeout, fut).await {
                                    Ok(decision) => decision.into_outcome(&options),
                                    // Fail closed on timeout: NEVER auto-allow!
                                    Err(_) => PermissionOutcome::Cancelled,
                                };
                                let frame = encode_response(&id, json!({ "outcome": outcome }));
                                let _ = me.send_json(&frame).await;
                            });
                        } else {
                            // No runtime available: fail closed immediately.
                            self.pending_permissions
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .insert_bounded(pending.clone());
                            let _ = self
                                .events_tx
                                .try_send(AcpEvent::PermissionRequest(pending));
                        }
                    } else {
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

/// Builds the `std::process::Command` for an ACP child process, wrapping it in
/// Waylode's OS sandbox (`isolation::os_sandbox::wrap_command_with_binary_check`)
/// and stripping host credential/socket variables whenever `config.isolation`
/// requests a non-`Native` posture.
fn build_acp_command_with_binary_check<F>(
    config: &AcpLaunchConfig,
    binary_exists: F,
) -> Result<std::process::Command, AcpError>
where
    F: Fn(&str) -> bool,
{
    let path_var = std::env::var_os("PATH");
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));

    if let Some(spec) = &config.isolation {
        if spec.posture != crate::isolation::policy::IsolationPosture::Native {
            let extended_path =
                crate::engine::process::extended_child_path(path_var.as_deref(), home.as_deref());
            let resolved_program = crate::engine::process::resolve_spawn_program_with(
                &config.program,
                extended_path.as_deref().or(path_var.as_deref()),
                home.as_deref(),
            );
            let wrapped = crate::isolation::os_sandbox::wrap_command_with_binary_check(
                &resolved_program,
                &config.args,
                spec,
                binary_exists,
            )
            .map_err(AcpError::SpawnFailed)?;

            let raw_env: Vec<(String, String)> = config
                .env
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            let mut sanitized_env =
                crate::isolation::os_sandbox::sanitized_os_sandbox_env(&raw_env, spec.egress.mode);
            sanitized_env.extend(wrapped.env);
            let extra_env_refs: Vec<(&str, &str)> = sanitized_env
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let wrapped_arg_refs: Vec<&str> = wrapped.args.iter().map(String::as_str).collect();

            let mut cmd = crate::engine::process::build_capture_command(
                &wrapped.program,
                &wrapped_arg_refs,
                Some(&config.cwd),
                &extra_env_refs,
                path_var.as_deref(),
                home.as_deref(),
            );
            for removed in wrapped.env_remove {
                cmd.env_remove(removed);
            }
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            return Ok(cmd);
        }
    }

    let arg_refs: Vec<&str> = config.args.iter().map(String::as_str).collect();
    let extra_env: Vec<(&str, &str)> = config
        .env
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();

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
    Ok(cmd)
}

impl AcpClient {
    /// Spawns an ACP agent child process strictly via
    /// `crate::engine::process::build_capture_command` and `procguard::spawn`.
    /// When `config.isolation` specifies a non-`Native` posture, the binary is
    /// wrapped in `isolation::os_sandbox::wrap_command` with host credential
    /// and socket variables stripped, failing closed if the OS sandbox binary
    /// is absent.
    pub fn spawn(
        config: AcpLaunchConfig,
        permission_callback: Option<PermissionCallback>,
    ) -> Result<Self, AcpError> {
        let mut cmd = build_acp_command_with_binary_check(&config, |bin| {
            std::path::Path::new(bin).is_file()
        })?;
        for name in [
            crate::hooks::lease_env::BIN_ENV,
            crate::hooks::lease_env::LEGACY_BIN_ENV,
        ] {
            if !config.env.contains_key(name) {
                cmd.env_remove(name);
            }
        }
        Self::spawn_command(config, cmd, permission_callback)
    }

    /// Spawns a pre-built `Command` (local binary or SSH transport wrapper)
    /// speaking ACP JSON-RPC 2.0 over stdio.
    pub fn spawn_command(
        config: AcpLaunchConfig,
        mut cmd: std::process::Command,
        permission_callback: Option<PermissionCallback>,
    ) -> Result<Self, AcpError> {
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
        });

        let out_shared = Arc::clone(&shared);
        let runtime_handle = tokio::runtime::Handle::try_current().ok();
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

    /// Opens a new ACP session in `cwd` (`session/new`).
    pub async fn new_session(
        &self,
        cwd: impl Into<String>,
        mcp_servers: Vec<AcpMcpServer>,
    ) -> Result<NewSessionResult, AcpError> {
        let params = NewSessionParams {
            cwd: cwd.into(),
            mcp_servers,
        };
        let params_val =
            serde_json::to_value(params).map_err(|e| AcpError::InvalidFrame(e.to_string()))?;
        let raw = self
            .shared
            .call("session/new", params_val, self.shared.config.rpc_timeout)
            .await?;
        serde_json::from_value::<NewSessionResult>(raw)
            .map_err(|e| AcpError::InvalidFrame(format!("session/new result: {e}")))
    }

    /// Sends a structured `session/prompt` turn and awaits its completion.
    pub async fn prompt(
        &self,
        session_id: impl Into<String>,
        prompt: Vec<ContentBlock>,
    ) -> Result<PromptResult, AcpError> {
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

    /// Non-blocking check for the child's exit code once its stream closes.
    pub fn try_exit_code(&self) -> Option<i32> {
        let mut guard = self
            .child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (child, _) = guard.as_mut()?;
        child.try_wait().ok().flatten().and_then(|s| s.code())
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

    #[test]
    fn contained_acp_wraps_with_os_sandbox_and_strips_host_credential_sockets() {
        // Named only by the macOS and Linux arms below.
        #[cfg_attr(
            not(any(target_os = "macos", target_os = "linux")),
            allow(unused_imports)
        )]
        use crate::isolation::os_sandbox::{
            LINUX_BWRAP, MACOS_SANDBOX_EXEC, SANDBOX_STRIPPED_ENV_VARS,
        };
        use crate::isolation::policy::{
            EgressPolicy, IsolationPosture, IsolationSpawnSpec, ResourceLimits, SandboxOwner,
        };

        let temp = tempfile::tempdir().unwrap();
        let mut cfg = AcpLaunchConfig::new("/usr/local/bin/custom-acp", temp.path());
        cfg.args = vec!["--stdio".into()];
        cfg.env
            .insert("SSH_AUTH_SOCK".into(), "/tmp/agent.sock".into());
        cfg.env
            .insert("DOCKER_HOST".into(), "unix:///var/run/docker.sock".into());
        cfg.env.insert("CUSTOM_SAFE".into(), "1".into());
        cfg.isolation = Some(IsolationSpawnSpec {
            posture: IsolationPosture::Contained,
            owner: if cfg!(target_os = "macos") {
                SandboxOwner::WaylodeSeatbelt
            } else {
                SandboxOwner::WaylodeBwrap
            },
            runtime: Default::default(),
            egress: EgressPolicy::default(),
            limits: ResourceLimits::default(),
            repo_root: Some(temp.path().to_string_lossy().into_owned()),
            git_common_dir: None,
            deny_read: vec![],
            deny_write: vec![],
            allow_write: vec![],
            claude_settings_json: None,
            devcontainer_path: None,
            lane_id: None,
            provider: Some("acp".into()),
            egress_proxy_addr: None,
            degraded_reason: None,
            reject_degraded_isolation: false,
        });

        let built = build_acp_command_with_binary_check(&cfg, |_| true);
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let err = built.unwrap_err();
            assert!(err.to_string().contains("Fail-closed"), "{err}");
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        {
            let cmd = built.expect("contained ACP command should wrap cleanly");
            let expected_prog = if cfg!(target_os = "macos") {
                MACOS_SANDBOX_EXEC
            } else {
                LINUX_BWRAP
            };
            assert_eq!(cmd.get_program().to_string_lossy(), expected_prog);
            let args: Vec<String> = cmd
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            assert!(
                args.iter().any(|a| a.ends_with("custom-acp")),
                "wrapped args should include ACP binary: {args:?}"
            );
            assert!(args.iter().any(|a| a == "--stdio"), "{args:?}");

            let envs: Vec<(String, Option<String>)> = cmd
                .get_envs()
                .map(|(k, v)| {
                    (
                        k.to_string_lossy().into_owned(),
                        v.map(|val| val.to_string_lossy().into_owned()),
                    )
                })
                .collect();
            for stripped in SANDBOX_STRIPPED_ENV_VARS {
                assert!(
                    envs.iter().any(|(k, v)| k == stripped && v.is_none()),
                    "expected {stripped} to be explicitly removed from child env: {envs:?}"
                );
            }
            assert!(
                envs.iter()
                    .any(|(k, v)| k == "CUSTOM_SAFE" && v.as_deref() == Some("1")),
                "non-sensitive env var should be preserved"
            );
        }
    }

    #[test]
    fn contained_acp_fails_closed_when_os_sandbox_binary_is_absent() {
        use crate::isolation::policy::{
            EgressPolicy, IsolationPosture, IsolationSpawnSpec, ResourceLimits, SandboxOwner,
        };

        let temp = tempfile::tempdir().unwrap();
        let mut cfg = AcpLaunchConfig::new("/usr/local/bin/custom-acp", temp.path());
        cfg.isolation = Some(IsolationSpawnSpec {
            posture: IsolationPosture::Contained,
            owner: if cfg!(target_os = "macos") {
                SandboxOwner::WaylodeSeatbelt
            } else {
                SandboxOwner::WaylodeBwrap
            },
            runtime: Default::default(),
            egress: EgressPolicy::default(),
            limits: ResourceLimits::default(),
            repo_root: Some(temp.path().to_string_lossy().into_owned()),
            git_common_dir: None,
            deny_read: vec![],
            deny_write: vec![],
            allow_write: vec![],
            claude_settings_json: None,
            devcontainer_path: None,
            lane_id: None,
            provider: Some("acp".into()),
            egress_proxy_addr: None,
            degraded_reason: None,
            reject_degraded_isolation: false,
        });

        let err = build_acp_command_with_binary_check(&cfg, |_| false)
            .expect_err("missing OS sandbox binary must fail closed");
        assert!(
            matches!(err, AcpError::SpawnFailed(ref msg) if msg.contains("Fail-closed")),
            "expected fail-closed SpawnFailed error, got {err:?}"
        );
    }
}
