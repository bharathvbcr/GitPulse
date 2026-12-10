//! Versioned NDJSON JSON-RPC protocol (`waylode-daemon/v1`) for headless
//! remote workspace serving over stdin/stdout.

use crate::procguard::sandbox::SandboxSupport;
use crate::terminal::TerminalListing;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Wire protocol identifier exchanged during handshake and on every frame.
pub const PROTOCOL_VERSION: &str = "waylode-daemon/v1";

/// Maximum byte length for one NDJSON frame (2 MiB).
pub const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;

/// Default per-RPC timeout in milliseconds when the caller omits `timeout_ms`.
pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;

/// Minimum allowed caller-specified timeout in milliseconds.
pub const MIN_TIMEOUT_MS: u64 = 100;

/// Maximum allowed caller-specified timeout in milliseconds.
pub const MAX_TIMEOUT_MS: u64 = 120_000;

/// Methods advertised by `waylode-daemon/v1`.
pub const SUPPORTED_METHODS: &[&str] = &[
    "daemon.handshake",
    "daemon.ping",
    "daemon.capabilities",
    "daemon.shutdown",
    "workspace.insights",
    "workspace.worktrees",
    "codeintel.search",
    "codeintel.impact",
    "ptyd.list_sessions",
    "routines.list",
    "routines.put",
    "routines.delete",
    "routines.run_now",
    "routines.status",
];

/// Inbound NDJSON JSON-RPC request frame.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RpcRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(default)]
    pub id: Value,
    pub method: String,
    #[serde(default)]
    pub params: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

/// Outbound NDJSON JSON-RPC response frame.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RpcResponse {
    pub protocol: String,
    pub id: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

impl RpcResponse {
    pub fn ok(id: Value, result: Value) -> Self {
        Self {
            protocol: PROTOCOL_VERSION.to_string(),
            id,
            result: Some(result),
            error: None,
        }
    }

    pub fn err(id: Value, error: RpcError) -> Self {
        Self {
            protocol: PROTOCOL_VERSION.to_string(),
            id,
            result: None,
            error: Some(error),
        }
    }
}

/// Structured JSON-RPC error payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RpcError {
    pub code: i64,
    pub kind: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    pub fn parse_error(message: impl Into<String>) -> Self {
        Self {
            code: -32700,
            kind: "parse_error".to_string(),
            message: message.into(),
            data: None,
        }
    }

    pub fn frame_too_large(max_bytes: usize) -> Self {
        Self {
            code: -32600,
            kind: "frame_too_large".to_string(),
            message: format!("NDJSON frame exceeded maximum allowed size of {max_bytes} bytes"),
            data: Some(serde_json::json!({ "max_bytes": max_bytes })),
        }
    }

    pub fn invalid_utf8() -> Self {
        Self {
            code: -32600,
            kind: "invalid_utf8".to_string(),
            message: "NDJSON frame is not valid UTF-8".to_string(),
            data: None,
        }
    }

    pub fn protocol_mismatch(got: &str) -> Self {
        Self {
            code: -32600,
            kind: "protocol_mismatch".to_string(),
            message: format!("unsupported protocol '{got}'; expected '{PROTOCOL_VERSION}'"),
            data: Some(serde_json::json!({
                "expected": PROTOCOL_VERSION,
                "got": got,
            })),
        }
    }

    pub fn method_not_found(method: &str) -> Self {
        Self {
            code: -32601,
            kind: "method_not_found".to_string(),
            message: format!("unknown RPC method '{method}'"),
            data: None,
        }
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self {
            code: -32602,
            kind: "invalid_params".to_string(),
            message: message.into(),
            data: None,
        }
    }

    pub fn path_traversal_refused(message: impl Into<String>) -> Self {
        Self {
            code: -32602,
            kind: "path_traversal_refused".to_string(),
            message: message.into(),
            data: None,
        }
    }

    pub fn trust_required(message: impl Into<String>, data: Option<Value>) -> Self {
        Self {
            code: -32001,
            kind: "repository_trust_required".to_string(),
            message: message.into(),
            data,
        }
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            code: -32000,
            kind: "internal_error".to_string(),
            message: message.into(),
            data: None,
        }
    }
}

/// Optional parameters for `daemon.handshake`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HandshakeParams {
    #[serde(default)]
    pub client_name: Option<String>,
    #[serde(default)]
    pub client_version: Option<String>,
    #[serde(default)]
    pub supported_protocols: Vec<String>,
}

/// Reply returned by `daemon.handshake`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandshakeResult {
    pub protocol: String,
    pub client_accepted: bool,
    pub capabilities: DaemonCapabilities,
}

/// Reply returned by `daemon.ping`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PingResult {
    pub ok: bool,
    pub protocol: String,
    pub version: String,
    pub uptime_ms: u64,
    pub timestamp_ms: u64,
}

/// Availability status for a companion CLI tool on the daemon host.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolAvailability {
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Availability status for `waylode-ptyd` on the daemon host.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PtydAvailability {
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socket_dir: Option<String>,
    pub socket_exists: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Compact CPU and memory pressure summary for the daemon host.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HostPressureSummary {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pressure_level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_avg: Option<[f64; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_total_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cores_logical: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_total_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mem_used_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_disk_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_disk_bytes: Option<u64>,
    pub source: String,
}

/// Host platform, pressure, and feature capabilities exposed by `daemon.capabilities`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonCapabilities {
    pub protocol: String,
    pub version: String,
    pub os: String,
    pub arch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_repo: Option<String>,
    pub methods: Vec<String>,
    pub pressure: HostPressureSummary,
    pub devmap: ToolAvailability,
    pub ptyd: PtydAvailability,
    pub sandbox: SandboxSupport,
}

/// Parameters for `workspace.insights` and `workspace.worktrees`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RepoParams {
    #[serde(default)]
    pub repo_path: Option<String>,
}

/// Reply returned by `workspace.worktrees`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreesResult {
    pub repo_path: String,
    pub count: usize,
    pub worktrees: Vec<crate::engine::worktree::WorktreeInfo>,
}

/// Parameters for `codeintel.search`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelSearchParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    pub query: String,
    #[serde(default)]
    pub token_budget: Option<u32>,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub kinds: Vec<String>,
    #[serde(default)]
    pub verify_freshness: bool,
}

/// Parameters for `codeintel.impact`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelImpactParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    pub target: String,
    #[serde(default)]
    pub token_budget: Option<u32>,
    #[serde(default)]
    pub min_rung: Option<String>,
    #[serde(default)]
    pub max_depth: Option<usize>,
    #[serde(default)]
    pub min_confidence: Option<f32>,
}

/// Legacy `ptyd` host summary for `ptyd.list_sessions`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LegacyPtydSummary {
    pub protocol: u32,
    pub socket: String,
    pub status: String,
}

/// Reply returned by `ptyd.list_sessions`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PtydSessionsResult {
    pub available: bool,
    pub occupied: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socket_path: Option<String>,
    pub sessions: Vec<TerminalListing>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub legacy_hosts: Vec<LegacyPtydSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Clamps caller-supplied `timeout_ms` into `[MIN_TIMEOUT_MS, MAX_TIMEOUT_MS]`.
pub fn clamp_timeout_ms(timeout_ms: Option<u64>) -> std::time::Duration {
    let ms = timeout_ms
        .unwrap_or(DEFAULT_TIMEOUT_MS)
        .clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS);
    std::time::Duration::from_millis(ms)
}

/// Optional GitHub PR/event trigger filter matching Conductor v0.87.0 filters.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitHubTriggerFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
}

/// Stored routine definition returned by `routines.list` and `routines.put`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoutineRecord {
    pub id: String,
    pub name: String,
    pub repo_path: String,
    pub schedule_kind: String,
    pub cron_expr: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub github_filter: Option<GitHubTriggerFilter>,
    pub prompt: String,
    pub provider: String,
    pub worktree: bool,
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_run_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub revision: i64,
}

/// Synced run log record for a routine execution.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoutineRunRecord {
    pub id: String,
    pub routine_id: String,
    pub routine_name: String,
    pub repo_path: String,
    pub trigger_source: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workbench_task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workbench_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    pub started_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<i64>,
}

/// OS background service health for `launchd` (macOS) or `systemd --user` (Linux).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoutineServiceStatus {
    pub platform: String,
    pub manager: String,
    pub installed: bool,
    pub running: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_path: Option<String>,
    pub lock_held: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Parameters for `routines.list`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RoutinesListParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub include_runs: bool,
    #[serde(default)]
    pub run_limit: Option<usize>,
}

/// Reply returned by `routines.list`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutinesListResult {
    pub repo_path: String,
    pub routines: Vec<RoutineRecord>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<RoutineRunRecord>,
}

/// Parameters for `routines.put`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutinesPutParams {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default = "default_schedule_kind")]
    pub schedule_kind: String,
    #[serde(default = "default_cron_expr")]
    pub cron_expr: String,
    #[serde(default)]
    pub github_filter: Option<GitHubTriggerFilter>,
    pub prompt: String,
    #[serde(default = "default_provider")]
    pub provider: String,
    #[serde(default = "default_true")]
    pub worktree: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

fn default_schedule_kind() -> String {
    "cron".to_string()
}

fn default_cron_expr() -> String {
    "@daily".to_string()
}

fn default_provider() -> String {
    "claude".to_string()
}

fn default_true() -> bool {
    true
}

/// Parameters for `routines.delete`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutinesDeleteParams {
    pub id: String,
    #[serde(default)]
    pub repo_path: Option<String>,
}

/// Parameters for `routines.run_now`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutinesRunNowParams {
    pub id: String,
    #[serde(default)]
    pub repo_path: Option<String>,
}

/// Parameters for `routines.status`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RoutinesStatusParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub run_limit: Option<usize>,
}

/// Reply returned by `routines.status`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoutinesStatusResult {
    pub repo_path: String,
    pub service: RoutineServiceStatus,
    pub routine_count: usize,
    pub enabled_count: usize,
    pub active_runs: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_wake_at: Option<i64>,
    pub recent_runs: Vec<RoutineRunRecord>,
}
