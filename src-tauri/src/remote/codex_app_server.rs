// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Codex Tier 1 `codex app-server` JSON-RPC stdio adapter inside `wayloded`.
//!
//! Hosting `codex app-server` threads directly in `wayloded` gives Codex the
//! highest-fidelity control-plane channel of any harness (Opus §4):
//! - **Item-ID-bound approvals with no hook timeout:** server→client JSON-RPC
//!   requests (`item/commandExecution/requestApproval`,
//!   `item/fileChange/requestApproval`) stay open until resolved.
//! - **True idle wake & active steering:** `turn/start` wakes an idle thread
//!   cleanly; `turn/interrupt` stops an active turn.
//! - **Strict remote safety invariants:**
//!   1. Remote callers may NEVER set or relax `approval_policy` or
//!      `sandbox_mode` (any attempt is refused loudly before hitting stdin).
//!   2. Approval decisions accept ONLY `AllowOnce` / `Deny` / `DenyAndInterrupt`
//!      (never `updatedInput` or `updatedPermissions`, Opus P0-4).
//!   3. Waylode never mutates Codex's trust store.

use crate::procguard::{self, Registration};
use crate::supervisor;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::io::BufRead;
use std::path::PathBuf;
use std::process::{Child, ChildStderr, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::process::ChildStdin;
use tokio::sync::{mpsc, oneshot};
use waylode_protocol::canonical::{canonical_json_string, hex_encode};
use waylode_protocol::wire::ApprovalDecisionKind;

fn sha256_hex(bytes: &[u8]) -> String {
    hex_encode(&Sha256::digest(bytes))
}

/// Forbidden parameter keys that remote callers must NEVER supply or relax.
const FORBIDDEN_REMOTE_POLICY_KEYS: &[&str] = &[
    "approval_policy",
    "approvalPolicy",
    "approvalsReviewer",
    "approvals_reviewer",
    "askForApproval",
    "ask_for_approval",
    "sandbox_mode",
    "sandboxMode",
    "sandbox",
    "sandbox_policy",
    "sandboxPolicy",
    "bypassApprovals",
    "bypass_approvals",
    "dangerouslyBypassApprovalsAndSandbox",
];

/// Host-owned Codex approval policy (immutable from remote).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CodexApprovalPolicy {
    Untrusted,
    OnRequest,
    OnFailure,
    Never,
}

impl CodexApprovalPolicy {
    pub fn as_wire_str(self) -> &'static str {
        match self {
            CodexApprovalPolicy::Untrusted => "untrusted",
            CodexApprovalPolicy::OnRequest => "on-request",
            CodexApprovalPolicy::OnFailure => "on-failure",
            CodexApprovalPolicy::Never => "never",
        }
    }

    /// Higher number = stricter policy.
    fn strictness_rank(self) -> u8 {
        match self {
            CodexApprovalPolicy::Untrusted => 3,
            CodexApprovalPolicy::OnRequest => 2,
            CodexApprovalPolicy::OnFailure => 1,
            CodexApprovalPolicy::Never => 0,
        }
    }

    pub fn is_relaxation_from(self, current: CodexApprovalPolicy) -> bool {
        self.strictness_rank() < current.strictness_rank()
    }
}

/// Host-owned Codex sandbox mode (immutable from remote).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CodexSandboxMode {
    ReadOnly,
    WorkspaceWrite,
    DangerFullAccess,
}

impl CodexSandboxMode {
    pub fn as_wire_str(self) -> &'static str {
        match self {
            CodexSandboxMode::ReadOnly => "read-only",
            CodexSandboxMode::WorkspaceWrite => "workspace-write",
            CodexSandboxMode::DangerFullAccess => "danger-full-access",
        }
    }

    /// The tagged `SandboxPolicy` that `turn/start` takes as `sandboxPolicy`;
    /// only `thread/start` and `thread/resume` take the plain mode as `sandbox`.
    fn as_turn_policy(self) -> Value {
        json!({ "type": match self {
            CodexSandboxMode::ReadOnly => "readOnly",
            CodexSandboxMode::WorkspaceWrite => "workspaceWrite",
            CodexSandboxMode::DangerFullAccess => "dangerFullAccess",
        } })
    }

    fn strictness_rank(self) -> u8 {
        match self {
            CodexSandboxMode::ReadOnly => 2,
            CodexSandboxMode::WorkspaceWrite => 1,
            CodexSandboxMode::DangerFullAccess => 0,
        }
    }

    pub fn is_relaxation_from(self, current: CodexSandboxMode) -> bool {
        self.strictness_rank() < current.strictness_rank()
    }
}

/// Structured user input item for Codex `turn/start`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexTurnInput {
    Text { text: String },
    LocalImage { path: String },
    ImageUrl { url: String },
}

impl CodexTurnInput {
    pub fn to_json_value(&self) -> Value {
        match self {
            Self::Text { text } => json!({ "type": "text", "text": text }),
            Self::LocalImage { path } => json!({ "type": "localImage", "path": path }),
            Self::ImageUrl { url } => json!({ "type": "image", "url": url }),
        }
    }
}

/// Host-owned per-turn overrides for Codex `turn/start`.
///
/// Constructed exclusively by the local host (never from `remote_extra_params`),
/// allowing live mode and model switches without weakening remote safety invariants.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodexTurnOverrides {
    pub model: Option<String>,
    pub approval_policy: Option<CodexApprovalPolicy>,
    pub sandbox_mode: Option<CodexSandboxMode>,
    pub person_reviews: Option<bool>,
}

/// Launch specification for a `codex app-server` child process.
#[derive(Debug, Clone)]
pub struct CodexLaunchConfig {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// `program` is ssh and Codex runs on its host: `cwd` is a directory there,
    /// and the child is given only the environment ssh needs
    /// ([`crate::runner::ssh::confine_env`]), whatever `env` holds.
    pub confine_ssh_env: bool,
    pub approval_policy: CodexApprovalPolicy,
    pub sandbox_mode: CodexSandboxMode,
    pub rpc_timeout: Duration,
    /// Set for the child, after `env_remove`.
    pub env: Vec<(OsString, OsString)>,
    /// Inherited variables the child is not given.
    pub env_remove: Vec<String>,
    /// Host guidance for the agent, sent when a thread starts or resumes.
    pub developer_instructions: Option<String>,
    /// Name the person as the reviewer of approvals. Otherwise Codex's own
    /// configuration picks, which may be its classifier.
    pub person_reviews: bool,
}

impl CodexLaunchConfig {
    pub fn default_for_repo(cwd: impl Into<PathBuf>) -> Self {
        Self {
            program: PathBuf::from("codex"),
            args: vec!["app-server".to_string()],
            cwd: cwd.into(),
            confine_ssh_env: false,
            approval_policy: CodexApprovalPolicy::OnRequest,
            sandbox_mode: CodexSandboxMode::WorkspaceWrite,
            rpc_timeout: Duration::from_secs(15),
            env: Vec::new(),
            env_remove: Vec::new(),
            developer_instructions: None,
            person_reviews: true,
        }
    }

    /// Attaches environment overrides and session-scoped `GIT_CONFIG_*` entries
    /// (such as `core.hooksPath` for `LocalPrePushGate`) onto `self.env`,
    /// preserving any `GIT_CONFIG_*` entries already present.
    pub fn apply_env_and_git_config(
        &mut self,
        env_overrides: &[(String, String)],
        git_config_entries: &[(String, String)],
    ) {
        for (key, value) in env_overrides {
            if let Some((_, existing)) = self.env.iter_mut().find(|(k, _)| k == key.as_str()) {
                *existing = OsString::from(value);
            } else {
                self.env.push((OsString::from(key), OsString::from(value)));
            }
        }
        if git_config_entries.is_empty() {
            return;
        }
        let mut count: usize = self
            .env
            .iter()
            .rev()
            .find(|(k, _)| k == "GIT_CONFIG_COUNT")
            .map(|(_, v)| v.clone())
            // Inherited settings are numbered too, and stay.
            .or_else(|| {
                (!self
                    .env_remove
                    .iter()
                    .any(|name| name == "GIT_CONFIG_COUNT"))
                .then(|| std::env::var_os("GIT_CONFIG_COUNT"))
                .flatten()
            })
            .and_then(|count| count.to_str()?.parse().ok())
            .unwrap_or(0);
        for (key, value) in git_config_entries {
            self.env.push((
                OsString::from(format!("GIT_CONFIG_KEY_{count}")),
                OsString::from(key),
            ));
            self.env.push((
                OsString::from(format!("GIT_CONFIG_VALUE_{count}")),
                OsString::from(value),
            ));
            count += 1;
        }
        if let Some((_, existing)) = self.env.iter_mut().find(|(k, _)| k == "GIT_CONFIG_COUNT") {
            *existing = OsString::from(count.to_string());
        } else {
            self.env.push((
                OsString::from("GIT_CONFIG_COUNT"),
                OsString::from(count.to_string()),
            ));
        }
    }
}

/// Pending item-ID-bound approval request pushed by `codex app-server`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexApprovalRequest {
    pub rpc_id: Value,
    pub item_id: String,
    pub thread_id: String,
    pub turn_id: String,
    pub method: String,
    pub summary: String,
    /// Canonical JSON bytes of the server's approval params (rendered & hashed
    /// on mobile per Opus M1/M3).
    pub canonical_bytes: String,
    pub input_sha256: String,
    /// This client's number for the request, from 1. An agent may ask twice
    /// under one item id; the number says which is being answered.
    #[serde(default)]
    pub serial: u64,
}

/// Server notification emitted by `codex app-server`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexNotification {
    pub method: String,
    pub params: Value,
}

/// Errors from the Codex Tier 1 `app-server` adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodexError {
    SpawnFailed(String),
    Io(String),
    RpcTimeout(String),
    RpcError { code: i64, message: String },
    PolicyRelaxationForbidden { field: String },
    ApprovalNotFoundOrResolved { item_id: String },
    Closed,
}

impl std::fmt::Display for CodexError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CodexError::SpawnFailed(m) => write!(f, "failed to spawn codex app-server: {m}"),
            CodexError::Io(m) => write!(f, "codex app-server stdio error: {m}"),
            CodexError::RpcTimeout(m) => write!(f, "codex app-server RPC timeout: {m}"),
            CodexError::RpcError { code, message } => {
                write!(f, "codex app-server RPC error ({code}): {message}")
            }
            CodexError::PolicyRelaxationForbidden { field } => write!(
                f,
                "remote attempt to set or relax Codex policy field '{field}' is strictly forbidden"
            ),
            CodexError::ApprovalNotFoundOrResolved { item_id } => {
                write!(
                    f,
                    "Codex approval item '{item_id}' not found or already resolved"
                )
            }
            CodexError::Closed => write!(f, "codex app-server connection closed"),
        }
    }
}

impl std::error::Error for CodexError {}

/// Recursively inspects a JSON object supplied by a remote caller and rejects
/// ANY key that attempts to specify or relax `approval_policy` or `sandbox_mode`.
pub fn reject_remote_policy_overrides(value: &Value) -> Result<(), CodexError> {
    match value {
        Value::Object(map) => {
            for (k, v) in map {
                if FORBIDDEN_REMOTE_POLICY_KEYS
                    .iter()
                    .any(|forbidden| k.eq_ignore_ascii_case(forbidden))
                {
                    return Err(CodexError::PolicyRelaxationForbidden { field: k.clone() });
                }
                reject_remote_policy_overrides(v)?;
            }
            Ok(())
        }
        Value::Array(items) => {
            for item in items {
                reject_remote_policy_overrides(item)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Explicitly refuses any remote policy change request that would relax
/// `approval_policy` or `sandbox_mode` (or attempts any remote override at all).
pub fn refuse_remote_policy_change(
    current_approval: CodexApprovalPolicy,
    requested_approval: Option<CodexApprovalPolicy>,
    current_sandbox: CodexSandboxMode,
    requested_sandbox: Option<CodexSandboxMode>,
) -> Result<(), CodexError> {
    if let Some(next) = requested_approval {
        if next != current_approval || next.is_relaxation_from(current_approval) {
            return Err(CodexError::PolicyRelaxationForbidden {
                field: format!(
                    "approval_policy ({} -> {})",
                    current_approval.as_wire_str(),
                    next.as_wire_str()
                ),
            });
        }
    }
    if let Some(next) = requested_sandbox {
        if next != current_sandbox || next.is_relaxation_from(current_sandbox) {
            return Err(CodexError::PolicyRelaxationForbidden {
                field: format!(
                    "sandbox_mode ({} -> {})",
                    current_sandbox.as_wire_str(),
                    next.as_wire_str()
                ),
            });
        }
    }
    Ok(())
}

impl Drop for CodexAppServerClient {
    fn drop(&mut self) {
        let child = self
            .child
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((mut child, registration)) = child {
            reap(&mut child, &registration);
        }
    }
}

/// Stops the child's whole process group and reaps it.
fn reap(child: &mut Child, registration: &Registration) {
    let _ = registration.stop_and_reap(child, Duration::ZERO);
}

/// In-flight JSON-RPC calls, keyed by request id, each waiting for its reply.
type PendingCalls = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, CodexError>>>>>;

const MAX_PENDING_APPROVALS: usize = 256;

#[derive(Debug, Default)]
struct PendingApprovals {
    entries: HashMap<String, CodexApprovalRequest>,
    order: VecDeque<String>,
    numbered: u64,
}

impl PendingApprovals {
    /// Holds `req` under its item id, and answers it with its number.
    fn insert_bounded(&mut self, mut req: CodexApprovalRequest) -> CodexApprovalRequest {
        self.numbered += 1;
        req.serial = self.numbered;
        if !self.entries.contains_key(&req.item_id) {
            while self.entries.len() >= MAX_PENDING_APPROVALS {
                let Some(oldest) = self.order.pop_front() else {
                    break;
                };
                self.entries.remove(&oldest);
            }
            self.order.push_back(req.item_id.clone());
        }
        self.entries.insert(req.item_id.clone(), req.clone());
        req
    }

    fn remove(&mut self, item_id: &str) -> Option<CodexApprovalRequest> {
        let removed = self.entries.remove(item_id);
        if removed.is_some() {
            self.order.retain(|id| id != item_id);
        }
        removed
    }

    fn values_cloned(&self) -> Vec<CodexApprovalRequest> {
        self.entries.values().cloned().collect()
    }
}

/// Active `codex app-server` JSON-RPC stdio client owned by `wayloded`.
pub struct CodexAppServerClient {
    config: CodexLaunchConfig,
    child: Mutex<Option<(Child, Registration)>>,
    stdin: Arc<tokio::sync::Mutex<ChildStdin>>,
    next_id: AtomicU64,
    pending_calls: PendingCalls,
    pending_approvals: Arc<Mutex<PendingApprovals>>,
    approvals_rx: tokio::sync::Mutex<mpsc::Receiver<CodexApprovalRequest>>,
    notifications_rx: tokio::sync::Mutex<mpsc::Receiver<CodexNotification>>,
}

impl CodexAppServerClient {
    /// The command [`Self::spawn`] runs. Its builds take the build leases a
    /// terminal agent's take.
    pub(super) fn launch_command(config: &CodexLaunchConfig) -> Command {
        let mut cmd = Command::new(&config.program);
        cmd.args(&config.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Over ssh it carries what the host says of a start it refused
            // ([`Self::take_stderr`]).
            .stderr(if config.confine_ssh_env {
                Stdio::piped()
            } else {
                Stdio::null()
            });
        crate::engine::process::look_on_path_alone(&mut cmd);
        for name in &config.env_remove {
            cmd.env_remove(name);
        }
        for (name, value) in &config.env {
            cmd.env(name, value);
        }
        // Last, both: the clearing leaves nothing set above to reach the host
        // through `SendEnv`, and the leases go in front of the PATH set above.
        if config.confine_ssh_env {
            crate::runner::ssh::confine_env(&mut cmd);
        } else {
            cmd.current_dir(&config.cwd);
            crate::sysload::lease::apply_agent_launch_env(&mut cmd);
        }
        cmd
    }

    /// Spawns `codex app-server` (or configured mock binary) with piped stdio
    /// and starts the background NDJSON JSON-RPC reader task.
    pub fn spawn(config: CodexLaunchConfig) -> Result<Self, CodexError> {
        let mut cmd = Self::launch_command(&config);
        // Started through procguard, like every long-lived child: trust
        // admission, its own process group, and the quit sweep.
        let (mut child, registration) = procguard::spawn(
            &mut cmd,
            "codex app-server",
            crate::procguard::Ownership::Owned,
        )
        .map_err(|e| CodexError::SpawnFailed(format!("{}: {e}", config.program.display())))?;
        let Some(stdin) = child.stdin.take() else {
            reap(&mut child, &registration);
            return Err(CodexError::SpawnFailed("child stdin unavailable".into()));
        };
        let Some(stdout) = child.stdout.take() else {
            reap(&mut child, &registration);
            return Err(CodexError::SpawnFailed("child stdout unavailable".into()));
        };
        let stdin = match ChildStdin::from_std(stdin) {
            Ok(stdin) => stdin,
            Err(e) => {
                reap(&mut child, &registration);
                return Err(CodexError::SpawnFailed(format!("child stdin: {e}")));
            }
        };

        let pending_calls: PendingCalls = Arc::new(Mutex::new(HashMap::new()));
        let pending_approvals: Arc<Mutex<PendingApprovals>> =
            Arc::new(Mutex::new(PendingApprovals::default()));
        let (approvals_tx, approvals_rx) = mpsc::channel(128);
        let (notifications_tx, notifications_rx) = mpsc::channel(256);

        let calls_reader = Arc::clone(&pending_calls);
        let approvals_reader = Arc::clone(&pending_approvals);

        let reader = move || {
            let lines = std::io::BufReader::new(stdout).lines();
            for line in lines {
                let Ok(line) = line else { break };
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };

                let has_method = msg.get("method").and_then(Value::as_str).is_some();
                let has_id = msg.get("id").is_some();

                if has_method && has_id {
                    // Server -> client request (e.g. item-ID-bound approval request).
                    let method = msg["method"].as_str().unwrap_or_default().to_string();
                    let rpc_id = msg["id"].clone();
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    if is_approval_method(&method) {
                        let req = parse_approval_request(rpc_id, method, params);
                        let req = approvals_reader
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .insert_bounded(req);
                        let _ = approvals_tx.blocking_send(req);
                    }
                } else if has_id {
                    // Response to our client -> server request.
                    if let Some(id_u64) = msg.get("id").and_then(Value::as_u64) {
                        let waiter = calls_reader
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .remove(&id_u64);
                        if let Some(tx) = waiter {
                            if let Some(err) = msg.get("error") {
                                let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
                                let message = err
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .unwrap_or("unknown rpc error")
                                    .to_string();
                                let _ = tx.send(Err(CodexError::RpcError { code, message }));
                            } else {
                                let result = msg.get("result").cloned().unwrap_or(Value::Null);
                                let _ = tx.send(Ok(result));
                            }
                        }
                    }
                } else if has_method {
                    // Server notification (turn/started, turn/completed, etc.).
                    let method = msg["method"].as_str().unwrap_or_default().to_string();
                    let params = msg.get("params").cloned().unwrap_or(Value::Null);
                    let _ = notifications_tx.blocking_send(CodexNotification { method, params });
                }
            }

            // Fail any remaining pending callers on EOF.
            let drained: Vec<_> = calls_reader
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .drain()
                .collect();
            for (_, tx) in drained {
                let _ = tx.send(Err(CodexError::Closed));
            }
        };
        if let Err(e) = supervisor::spawn_one_of_many(
            "codex-app-server-reader",
            "codex app-server reader",
            reader,
        ) {
            reap(&mut child, &registration);
            return Err(CodexError::SpawnFailed(format!("reader thread: {e}")));
        }

        Ok(Self {
            config,
            child: Mutex::new(Some((child, registration))),
            stdin: Arc::new(tokio::sync::Mutex::new(stdin)),
            next_id: AtomicU64::new(1),
            pending_calls,
            pending_approvals,
            approvals_rx: tokio::sync::Mutex::new(approvals_rx),
            notifications_rx: tokio::sync::Mutex::new(notifications_rx),
        })
    }

    pub fn approval_policy(&self) -> CodexApprovalPolicy {
        self.config.approval_policy
    }

    pub fn sandbox_mode(&self) -> CodexSandboxMode {
        self.config.sandbox_mode
    }

    /// Performs the JSON-RPC `initialize` handshake + `initialized` notification.
    pub async fn initialize(&self) -> Result<Value, CodexError> {
        let resp = self
            .call(
                "initialize",
                json!({
                    "clientInfo": {
                        "name": "wayloded",
                        "version": env!("CARGO_PKG_VERSION"),
                    }
                }),
            )
            .await?;
        self.send_json(&json!({
            "jsonrpc": "2.0",
            "method": "initialized",
            "params": {}
        }))
        .await?;
        Ok(resp)
    }

    /// Starts a new Codex thread using ONLY the host-configured, immutable
    /// `approval_policy` and `sandbox_mode`.
    pub async fn thread_start(&self) -> Result<String, CodexError> {
        self.thread_start_with_options(None).await
    }

    /// Starts a new Codex thread with an optional host-selected model, keeping
    /// `approval_policy` and `sandbox_mode` strictly host-owned.
    pub async fn thread_start_with_options(
        &self,
        model: Option<&str>,
    ) -> Result<String, CodexError> {
        let result = self
            .call("thread/start", self.thread_params(model).into())
            .await?;
        extract_id(&result, &["threadId", "thread_id", "id"])
            .ok_or_else(|| CodexError::Io(format!("thread/start missing threadId: {result}")))
    }

    /// What a thread is started or resumed with. The policy fields come only
    /// from the host's launch configuration.
    fn thread_params(&self, model: Option<&str>) -> serde_json::Map<String, Value> {
        let mut params = serde_json::Map::new();
        params.insert("cwd".into(), json!(self.config.cwd.to_string_lossy()));
        params.insert(
            "approvalPolicy".into(),
            json!(self.config.approval_policy.as_wire_str()),
        );
        params.insert(
            "sandbox".into(),
            json!(self.config.sandbox_mode.as_wire_str()),
        );
        if self.config.person_reviews {
            params.insert("approvalsReviewer".into(), json!("user"));
        }
        if let Some(model) = model.map(str::trim).filter(|s| !s.is_empty()) {
            params.insert("model".into(), json!(model));
        }
        if let Some(text) = &self.config.developer_instructions {
            params.insert("developerInstructions".into(), json!(text));
        }
        params
    }

    /// Resumes an existing Codex thread by `thread_id` under the host's
    /// immutable `approval_policy` and `sandbox_mode`.
    pub async fn thread_resume(&self, thread_id: &str) -> Result<String, CodexError> {
        self.thread_resume_with_options(thread_id, None).await
    }

    /// [`Self::thread_resume`] with an optional host-selected model. Without
    /// one the thread keeps the model it was saved with.
    pub async fn thread_resume_with_options(
        &self,
        thread_id: &str,
        model: Option<&str>,
    ) -> Result<String, CodexError> {
        let mut params = self.thread_params(model);
        params.insert("threadId".into(), json!(thread_id));
        let result = self.call("thread/resume", params.into()).await?;
        Ok(extract_id(&result, &["threadId", "thread_id", "id"])
            .unwrap_or_else(|| thread_id.to_string()))
    }

    /// Starts a new turn on `thread_id` — wakes an idle thread cleanly (**true
    /// idle wake**) or steers an existing thread.
    ///
    /// Strictly refuses any `remote_extra_params` attempting to set or relax
    /// `approval_policy` or `sandbox_mode`.
    pub async fn turn_start(
        &self,
        thread_id: &str,
        prompt: &str,
        remote_extra_params: Option<&Value>,
    ) -> Result<String, CodexError> {
        let inputs = [CodexTurnInput::Text {
            text: prompt.to_owned(),
        }];
        self.turn_start_with_inputs(thread_id, &inputs, None, remote_extra_params)
            .await
    }

    /// Starts a new turn on `thread_id` with structured `input` items (`text`,
    /// `localImage`, or inline `image` data URLs) and optional host-owned
    /// per-turn `model`, `approvalPolicy`, and `sandbox` overrides.
    ///
    /// Strictly refuses any `remote_extra_params` attempting to set or relax
    /// `approval_policy` or `sandbox_mode`.
    pub async fn turn_start_with_inputs(
        &self,
        thread_id: &str,
        inputs: &[CodexTurnInput],
        host_overrides: Option<&CodexTurnOverrides>,
        remote_extra_params: Option<&Value>,
    ) -> Result<String, CodexError> {
        let mut params = serde_json::Map::new();
        if let Some(extra) = remote_extra_params {
            reject_remote_policy_overrides(extra)?;
            if let Some(obj) = extra.as_object() {
                for (k, v) in obj {
                    params.insert(k.clone(), v.clone());
                }
            }
        }
        if let Some(overrides) = host_overrides {
            if let Some(model) = overrides
                .model
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                params.insert("model".into(), json!(model));
            }
            if let Some(policy) = overrides.approval_policy {
                params.insert("approvalPolicy".into(), json!(policy.as_wire_str()));
            }
            if let Some(sandbox) = overrides.sandbox_mode {
                params.insert("sandbox".into(), json!(sandbox.as_wire_str()));
                params.insert("sandboxPolicy".into(), sandbox.as_turn_policy());
            }
            if let Some(true) = overrides.person_reviews {
                params.insert("approvalsReviewer".into(), json!("user"));
            }
        }
        params.insert("threadId".into(), json!(thread_id));
        let input_values: Vec<Value> = inputs.iter().map(CodexTurnInput::to_json_value).collect();
        params.insert("input".into(), Value::Array(input_values));

        let result = self.call("turn/start", Value::Object(params)).await?;
        extract_id(&result, &["turnId", "turn_id", "id"])
            .ok_or_else(|| CodexError::Io(format!("turn/start missing turnId: {result}")))
    }

    /// Steers an in-flight turn on `thread_id` by appending user input to
    /// `expected_turn_id` without interrupting the active turn.
    pub async fn turn_steer(
        &self,
        thread_id: &str,
        expected_turn_id: &str,
        prompt: &str,
    ) -> Result<Value, CodexError> {
        if expected_turn_id.trim().is_empty() {
            return Err(CodexError::Io(
                "turn/steer requires an active turnId".into(),
            ));
        }
        self.call(
            "turn/steer",
            json!({
                "threadId": thread_id,
                "expectedTurnId": expected_turn_id,
                "input": [{ "type": "text", "text": prompt }],
            }),
        )
        .await
    }

    /// Interrupts an in-flight turn on `thread_id`.
    pub async fn turn_interrupt(
        &self,
        thread_id: &str,
        turn_id: &str,
    ) -> Result<Value, CodexError> {
        self.call(
            "turn/interrupt",
            json!({
                "threadId": thread_id,
                "turnId": turn_id,
            }),
        )
        .await
    }

    /// Receives the next item-ID-bound approval request pushed by `codex app-server`.
    pub async fn next_approval_request(&self) -> Option<CodexApprovalRequest> {
        self.approvals_rx.lock().await.recv().await
    }

    /// Receives the next server notification (`turn/started`, `turn/completed`, etc.).
    pub async fn next_notification(&self) -> Option<CodexNotification> {
        self.notifications_rx.lock().await.recv().await
    }

    /// Lists all currently pending item-ID-bound approvals (for `inbox.snapshot`).
    pub fn open_approvals(&self) -> Vec<CodexApprovalRequest> {
        self.pending_approvals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values_cloned()
    }

    /// Resolves a pending item-ID-bound approval request using ONLY the minimal
    /// Opus P0-4 decision surface (`AllowOnce` -> `"accept"`, `Deny` -> `"decline"`,
    /// `DenyAndInterrupt` -> `"cancel"`). Never sends `updatedInput` or
    /// `updatedPermissions`.
    pub async fn resolve_approval(
        &self,
        item_id: &str,
        serial: u64,
        decision: ApprovalDecisionKind,
    ) -> Result<(), CodexError> {
        let req = {
            let mut held = self
                .pending_approvals
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let same = held
                .entries
                .get(item_id)
                .is_some_and(|req| req.serial == serial);
            same.then(|| held.remove(item_id))
                .flatten()
                .ok_or_else(|| CodexError::ApprovalNotFoundOrResolved {
                    item_id: item_id.to_string(),
                })?
        };

        let wire_decision = match decision {
            ApprovalDecisionKind::AllowOnce => "accept",
            ApprovalDecisionKind::Deny => "decline",
            ApprovalDecisionKind::DenyAndInterrupt => "cancel",
        };

        let response = json!({
            "jsonrpc": "2.0",
            "id": req.rpc_id,
            "result": {
                "decision": wire_decision,
            }
        });
        self.send_json(&response).await
    }

    /// The stderr of a child that runs over ssh, once. It is for the caller to
    /// read: left alone, it would fill up and hold the child.
    pub(crate) fn take_stderr(&self) -> Option<ChildStderr> {
        self.child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
            .and_then(|(child, _)| child.stderr.take())
    }

    /// The child's pid, which is also its process group, while it is unreaped.
    pub(crate) fn pid(&self) -> Option<u32> {
        self.child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .and_then(|(_, registration)| registration.pid())
    }

    /// How the child ended, once: `None` while it runs, and after its end has
    /// been told. Never blocks and never stops anything.
    pub(crate) fn poll_exit(&self) -> Option<std::io::Result<ExitStatus>> {
        let mut held = self
            .child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (child, registration) = held.as_mut()?;
        let ended = registration.poll(|| child.try_wait()).transpose()?;
        // Reaped, or lost track of: either way there is nothing left to stop.
        held.take();
        Some(ended)
    }

    /// Terminates the child `codex app-server` cleanly.
    pub async fn shutdown(&self) {
        let child = self
            .child
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((mut child, registration)) = child {
            reap(&mut child, &registration);
        }
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value, CodexError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending_calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, tx);

        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(err) = self.send_json(&req).await {
            self.pending_calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&id);
            return Err(err);
        }

        match tokio::time::timeout(self.config.rpc_timeout, rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(CodexError::Closed),
            Err(_) => {
                self.pending_calls
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&id);
                Err(CodexError::RpcTimeout(method.to_string()))
            }
        }
    }

    async fn send_json(&self, value: &Value) -> Result<(), CodexError> {
        let mut line = serde_json::to_string(value).map_err(|e| CodexError::Io(e.to_string()))?;
        line.push('\n');
        let mut stdin = self.stdin.lock().await;
        stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| CodexError::Io(e.to_string()))?;
        stdin
            .flush()
            .await
            .map_err(|e| CodexError::Io(e.to_string()))
    }
}

fn is_approval_method(method: &str) -> bool {
    matches!(
        method,
        "item/commandExecution/requestApproval"
            | "item/fileChange/requestApproval"
            | "execCommandApproval"
            | "applyPatchApproval"
    )
}

fn parse_approval_request(rpc_id: Value, method: String, params: Value) -> CodexApprovalRequest {
    let item_id = extract_id(&params, &["itemId", "item_id", "callId", "id"])
        .unwrap_or_else(|| format!("rpc-{}", rpc_id));
    let thread_id = extract_id(&params, &["threadId", "thread_id"]).unwrap_or_default();
    let turn_id = extract_id(&params, &["turnId", "turn_id"]).unwrap_or_default();
    let summary = params
        .get("command")
        .and_then(Value::as_str)
        .or_else(|| params.get("reason").and_then(Value::as_str))
        .unwrap_or(&method)
        .to_string();
    let canonical_bytes = canonical_json_string(&params).unwrap_or_default();
    let input_sha256 = if canonical_bytes.is_empty() {
        String::new()
    } else {
        sha256_hex(canonical_bytes.as_bytes())
    };

    CodexApprovalRequest {
        rpc_id,
        item_id,
        thread_id,
        turn_id,
        method,
        summary,
        canonical_bytes,
        input_sha256,
        serial: 0,
    }
}

fn extract_id(value: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(s) = value.get(*key).and_then(Value::as_str) {
            if !s.is_empty() {
                return Some(s.to_string());
            }
        }
    }
    if let Some(nested) = value.get("thread").or_else(|| value.get("turn")) {
        for key in keys {
            if let Some(s) = nested.get(*key).and_then(Value::as_str) {
                if !s.is_empty() {
                    return Some(s.to_string());
                }
            }
        }
    }
    None
}
