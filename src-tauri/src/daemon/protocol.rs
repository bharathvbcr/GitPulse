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

/// Default raw chunk size for `workspace.put_chunk` / `workspace.get_chunk` (512 KiB).
/// Base64-encoded (~683 KiB) + JSON envelope stays well within `MAX_FRAME_BYTES` (2 MiB).
pub const DEFAULT_SYNC_CHUNK_BYTES: usize = 512 * 1024;

/// Maximum raw chunk size accepted by `workspace.put_chunk` / `workspace.get_chunk` (1 MiB).
/// Base64-encoded (~1.33 MiB) + JSON envelope stays strictly within `MAX_FRAME_BYTES` (2 MiB).
pub const MAX_SYNC_CHUNK_BYTES: usize = 1024 * 1024;

/// Default and maximum number of files returned per `workspace.review_page` call.
pub const DEFAULT_REVIEW_PAGE_LIMIT: usize = 500;
pub const MAX_REVIEW_PAGE_LIMIT: usize = 500;

/// Methods advertised by `waylode-daemon/v1`.
pub const SUPPORTED_METHODS: &[&str] = &[
    "daemon.handshake",
    "daemon.ping",
    "daemon.capabilities",
    "daemon.shutdown",
    "workspace.insights",
    "workspace.worktrees",
    "workspace.sync_status",
    "workspace.put_chunk",
    "workspace.get_chunk",
    "workspace.review_page",
    "codeintel.search",
    "codeintel.impact",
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

/// Parameters for `workspace.sync_status`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkspaceSyncStatusParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    /// Optional starting commit OID to detect rebases/divergence and ahead/behind counts.
    #[serde(default)]
    pub base_oid: Option<String>,
}

/// Status of one submodule gitlink (`160000`) entry in the workspace.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SubmoduleGitlinkStatus {
    pub path: String,
    pub mode: String,
    pub recorded_oid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_oid: Option<String>,
    pub dirty: bool,
}

/// Reply returned by `workspace.sync_status`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceSyncStatusResult {
    pub repo_path: String,
    pub head_oid: String,
    pub head_tree: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub dirty: bool,
    pub dirty_files: Vec<String>,
    pub dirty_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_oid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_base: Option<String>,
    pub diverged: bool,
    pub rebase_in_progress: bool,
    pub ahead: u32,
    pub behind: u32,
    #[serde(default)]
    pub submodules: Vec<SubmoduleGitlinkStatus>,
}

/// Parameters for `workspace.put_chunk` (resumable chunked upload framed within `MAX_FRAME_BYTES`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspacePutChunkParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    pub transfer_id: String,
    pub seq: u32,
    pub total_chunks: u32,
    pub offset: u64,
    pub total_bytes: u64,
    pub chunk_sha256: String,
    pub final_sha256: String,
    pub payload_b64: String,
    pub is_last: bool,
}

/// Reply returned by `workspace.put_chunk`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspacePutChunkResult {
    pub transfer_id: String,
    pub seq: u32,
    pub received_bytes: u64,
    pub next_offset: u64,
    pub chunk_sha256: String,
    pub completed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged_path: Option<String>,
}

/// Parameters for `workspace.get_chunk` (resumable chunked download framed within `MAX_FRAME_BYTES`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceGetChunkParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    pub transfer_id: String,
    pub seq: u32,
    pub offset: u64,
    #[serde(default)]
    pub chunk_size: Option<usize>,
    #[serde(default)]
    pub base_oid: Option<String>,
    #[serde(default)]
    pub prepare_snapshot: bool,
}

/// Reply returned by `workspace.get_chunk`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceGetChunkResult {
    pub transfer_id: String,
    pub seq: u32,
    pub total_chunks: u32,
    pub offset: u64,
    pub total_bytes: u64,
    pub chunk_sha256: String,
    pub final_sha256: String,
    pub payload_b64: String,
    pub is_last: bool,
}

/// Submodule gitlink (`160000`) diff entry reported by `workspace.review_page`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SubmoduleGitlinkChange {
    pub path: String,
    pub status: String,
    pub old_mode: String,
    pub new_mode: String,
    pub old_oid: String,
    pub new_oid: String,
}

/// Parameters for `workspace.review_page` (paginated diff inspection past 500 files).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceReviewPageParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    pub base_oid: String,
    pub tip_oid: String,
    #[serde(default)]
    pub offset: usize,
    #[serde(default)]
    pub limit: Option<usize>,
}

/// Reply returned by `workspace.review_page`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceReviewPageResult {
    pub base_oid: String,
    pub tip_oid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge_base: Option<String>,
    pub diverged: bool,
    pub offset: usize,
    pub limit: usize,
    pub files_total: usize,
    pub has_more: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
    pub files: Vec<crate::runner::bundle::ReviewedFile>,
    #[serde(default)]
    pub submodules_changed: Vec<SubmoduleGitlinkChange>,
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
