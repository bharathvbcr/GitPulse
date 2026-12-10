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
    "codeintel.status",
    "codeintel.search",
    "codeintel.impact",
    "codeintel.dependencies",
    "codeintel.trace",
    "codeintel.neighbors",
    "codeintel.dead_symbols",
    "codeintel.clones",
    "codeintel.explore",
    "codeintel.affected_tests",
    "codeintel.ask_evidence",
    "codeintel.suspects",
    "codeintel.blast",
    "workbench.add_task",
    "workbench.import_tasks",
    "workbench.list_tasks",
    "workbench.get_task",
    "workbench.complete_task",
    "workbench.delete_task",
    "workbench.merge_tasks",
    "workbench.board_view",
    "workbench.run_task_id",
    "ledger.query_page",
    "provenance.search",
    "broker.stats",
    "ptyd.list_sessions",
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
    #[serde(default)]
    pub neighborhood: bool,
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

/// Parameters for `codeintel.dependencies`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelDependenciesParams {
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

/// Parameters for `codeintel.trace`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelTraceParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub token_budget: Option<u32>,
    #[serde(default)]
    pub min_rung: Option<String>,
    #[serde(default)]
    pub max_depth: Option<usize>,
    #[serde(default)]
    pub min_confidence: Option<f32>,
}

/// Parameters for `codeintel.neighbors` and `codeintel.affected_tests`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelTargetsParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    pub targets: Vec<String>,
    #[serde(default)]
    pub token_budget: Option<u32>,
    #[serde(default)]
    pub max_depth: Option<usize>,
    #[serde(default)]
    pub min_confidence: Option<f32>,
}

/// Parameters for `codeintel.dead_symbols` and `codeintel.clones`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CodeintelBudgetParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub token_budget: Option<u32>,
}

/// Parameters for `codeintel.explore`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelExploreParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    pub query: String,
    #[serde(default)]
    pub token_budget: Option<u32>,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub max_depth: Option<usize>,
    #[serde(default)]
    pub min_confidence: Option<f32>,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub kinds: Vec<String>,
}

/// Parameters for `codeintel.ask_evidence`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelAskEvidenceParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    pub query: String,
    #[serde(default)]
    pub token_budget: Option<u32>,
    #[serde(default)]
    pub min_confidence: Option<f32>,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub languages: Vec<String>,
}

/// Parameters for `codeintel.suspects`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeintelSuspectsParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    pub symptom: String,
    pub since: String,
    #[serde(default)]
    pub depth: Option<u32>,
}

/// Parameters for `codeintel.blast`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CodeintelBlastParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub since: Option<String>,
    #[serde(default)]
    pub at: Option<String>,
    #[serde(default)]
    pub depth: Option<u32>,
}

/// Parameters for `workbench.add_task`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkbenchAddTaskParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    pub key: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub priority: Option<u8>,
    #[serde(default)]
    pub severity: Option<String>,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub owner: Option<String>,
    #[serde(default)]
    pub due: Option<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub acceptance_criteria: Vec<String>,
    #[serde(default)]
    pub planned_files: Vec<String>,
    #[serde(default)]
    pub repositories: Vec<String>,
    #[serde(default)]
    pub logs: Option<String>,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub overwrite: bool,
    #[serde(default)]
    pub reviewed_related: Vec<String>,
    #[serde(default)]
    pub expected_revision: Option<i64>,
    #[serde(default)]
    pub subtasks: Option<Vec<String>>,
}

/// Parameters for `workbench.import_tasks`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkbenchImportTasksParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub tasks_dir: Option<String>,
    #[serde(default)]
    pub replace: bool,
}

/// Parameters for `workbench.list_tasks`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkbenchListTasksParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub limit: Option<u64>,
    #[serde(default)]
    pub cursor: Option<String>,
}

/// Parameters for `workbench.get_task`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkbenchGetTaskParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    pub task_id: String,
}

/// Parameters for `workbench.complete_task`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkbenchCompleteTaskParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    pub task_id: String,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub expected_revision: Option<i64>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,
}

/// Parameters for `workbench.delete_task`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkbenchDeleteTaskParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    pub task_id: String,
    #[serde(default)]
    pub expected_revision: Option<i64>,
    pub reason: String,
    #[serde(default)]
    pub even_if_running: bool,
    #[serde(default)]
    pub request_id: Option<String>,
}

/// One task reference in `workbench.merge_tasks`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkbenchMergeTarget {
    pub task_id: String,
    #[serde(default)]
    pub expected_revision: Option<i64>,
}

/// Parameters for `workbench.merge_tasks`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkbenchMergeTasksParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    pub into: WorkbenchMergeTarget,
    pub sources: Vec<WorkbenchMergeTarget>,
    pub reason: String,
    #[serde(default)]
    pub even_if_running: bool,
}

/// Parameters for `workbench.board_view`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkbenchBoardViewParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub task_id: Option<String>,
}

/// Parameters for `workbench.run_task_id`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkbenchRunTaskIdParams {
    pub run_id: String,
}

/// Parameters for `ledger.query_page`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LedgerQueryPageParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    #[serde(default)]
    pub after: i64,
    #[serde(default)]
    pub before: Option<i64>,
    #[serde(default)]
    pub limit: u32,
    #[serde(default)]
    pub descending: bool,
    #[serde(default)]
    pub since_ts: Option<String>,
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub object: Option<String>,
    #[serde(default)]
    pub worktree_path: Option<String>,
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub after_ref: Option<String>,
    #[serde(default)]
    pub caveat: Option<String>,
}

/// Parameters for `provenance.search`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProvenanceSearchParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    pub query: String,
    #[serde(default)]
    pub limit: Option<usize>,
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
