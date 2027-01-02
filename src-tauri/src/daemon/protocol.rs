// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Versioned NDJSON JSON-RPC protocol (`waylode-daemon/v1`) for headless
//! remote workspace serving over stdin/stdout.

use crate::desktop::updater::{ApplySwapOutcome, BusyWorkloadSnapshot, StagedUpdate};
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
    "daemon.workload_status",
    "daemon.drain_and_shutdown",
    "daemon.shutdown",
    "updater.apply_staged",
    "workspace.insights",
    "workspace.worktrees",
    "codeintel.search",
    "codeintel.impact",
    "ptyd.list_sessions",
    "best_of_n.list",
    "best_of_n.compare",
    "campaign.create",
    "campaign.list",
    "campaign.status",
    "campaign.start",
    "campaign.resume",
    "campaign.cancel",
    "campaign.land",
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

    /// An action only a person takes, in the app. Retrying cannot change it.
    pub fn person_only(message: impl Into<String>) -> Self {
        Self {
            code: -32002,
            kind: "person_only".to_string(),
            message: message.into(),
            data: None,
        }
    }

    /// Daemon is draining in-flight work or applying a staged suite update.
    pub fn daemon_draining(message: impl Into<String>) -> Self {
        Self {
            code: -32003,
            kind: "daemon_draining".to_string(),
            message: message.into(),
            data: None,
        }
    }

    /// Update was deferred because active host or daemon workloads are present.
    pub fn deferred_busy(
        message: impl Into<String>,
        defer_reasons: Vec<String>,
        workload: BusyWorkloadSnapshot,
    ) -> Self {
        Self {
            code: -32004,
            kind: "deferred_busy".to_string(),
            message: message.into(),
            data: Some(serde_json::json!({
                "defer_reasons": defer_reasons,
                "workload": workload,
            })),
        }
    }

    /// Enterprise policy forbids applying updates (or failed validation).
    pub fn disabled_by_policy(message: impl Into<String>) -> Self {
        Self {
            code: -32005,
            kind: "disabled_by_policy".to_string(),
            message: message.into(),
            data: None,
        }
    }

    /// Post-swap health verification failed and backups were restored.
    pub fn swap_rolled_back(reason: String, rollback_succeeded: bool) -> Self {
        Self {
            code: -32006,
            kind: "swap_rolled_back".to_string(),
            message: format!(
                "post-swap health check failed ({reason}); rollback_succeeded={rollback_succeeded}"
            ),
            data: Some(serde_json::json!({
                "reason": reason,
                "rollback_succeeded": rollback_succeeded,
            })),
        }
    }

    /// Method is not supported over the active transport (e.g. `--serve-stdio`).
    pub fn unsupported_transport(message: impl Into<String>) -> Self {
        Self {
            code: -32007,
            kind: "unsupported_transport".to_string(),
            message: message.into(),
            data: None,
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

/// Parameters for `best_of_n.compare`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BestOfNRaceParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    pub race_id: String,
}

/// Parameters for `campaign.create`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CampaignCreateParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    pub title: String,
    pub max_parallel: usize,
    pub nodes: Vec<crate::campaigns::CampaignNodeSpec>,
}

/// Parameters for `campaign.status`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CampaignStatusParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    pub campaign_id: String,
}

/// Parameters for `campaign.start` and `campaign.resume`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CampaignStartParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    pub campaign_id: String,
    pub agreed: crate::campaigns::AgreedCampaign,
    #[serde(default)]
    pub acknowledged: Option<bool>,
}

/// Parameters for `campaign.cancel`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CampaignCancelParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    pub campaign_id: String,
    #[serde(default)]
    pub node_id: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

/// Parameters for `campaign.land`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CampaignLandParams {
    #[serde(default)]
    pub repo_path: Option<String>,
    pub campaign_id: String,
    #[serde(default)]
    pub acknowledged: Option<bool>,
}

/// Internal lifecycle phase of a running `wayloded` RPC server.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DaemonLifecyclePhase {
    Running,
    Draining,
    ApplyingUpdate,
}

/// Reply returned by `daemon.workload_status`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DaemonWorkloadStatusResult {
    pub version: String,
    pub pid: u32,
    pub phase: DaemonLifecyclePhase,
    pub active_rpcs: usize,
    pub workload: BusyWorkloadSnapshot,
    pub ready_for_update: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub defer_reasons: Vec<String>,
}

/// Optional parameters for `daemon.drain_and_shutdown`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DrainAndShutdownParams {
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

/// Reply returned by `daemon.drain_and_shutdown`. `drained` is false when the
/// time ran out first; the daemon stops either way.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DrainAndShutdownResult {
    pub ok: bool,
    pub drained: bool,
    pub shutting_down: bool,
    pub remaining_active_rpcs: usize,
    pub remaining_git_mutations: usize,
    pub remaining_campaigns: usize,
}

/// Parameters for `updater.apply_staged`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdaterApplyStagedParams {
    pub staged: StagedUpdate,
    pub install_target: String,
    #[serde(default)]
    pub force: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pubkey_override: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drain_timeout_ms: Option<u64>,
}

/// Reply returned by `updater.apply_staged` before `wayloded` releases its
/// listening socket and re-execs onto the newly swapped binary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UpdaterApplyStagedResult {
    /// The daemon's process, which an in-place restart keeps.
    pub pid: u32,
    pub outcome: ApplySwapOutcome,
    pub restarting: bool,
    pub restart_mode: String,
}

/// Clamps caller-supplied `timeout_ms` into `[MIN_TIMEOUT_MS, MAX_TIMEOUT_MS]`.
pub fn clamp_timeout_ms(timeout_ms: Option<u64>) -> std::time::Duration {
    let ms = timeout_ms
        .unwrap_or(DEFAULT_TIMEOUT_MS)
        .clamp(MIN_TIMEOUT_MS, MAX_TIMEOUT_MS);
    std::time::Duration::from_millis(ms)
}
