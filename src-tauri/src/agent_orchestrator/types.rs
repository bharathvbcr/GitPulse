//! Serializable types for the unified declarative Agent Setup Hub orchestrator.

use crate::agent_connect::AgentCommand;
use serde::{Deserialize, Serialize};

/// Current schema version for `cmd_agent_hub_scan` and `cmd_agent_hub_reconcile`.
pub const ORCHESTRATOR_SCHEMA_VERSION: u32 = 1;

/// All 6 coding agent launchers evaluated and configured through [`super::adapters::AgentAdapter`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentId {
    Claude,
    Antigravity,
    Cursor,
    Codex,
    #[serde(rename = "opencode")]
    OpenCode,
    Grok,
}

impl AgentId {
    /// Deterministic display order matching the Agent Setup Hub matrix.
    pub const ALL: [Self; 6] = [
        Self::Claude,
        Self::Antigravity,
        Self::Cursor,
        Self::Codex,
        Self::OpenCode,
        Self::Grok,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Antigravity => "antigravity",
            Self::Cursor => "cursor",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Grok => "grok",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Antigravity => "Antigravity",
            Self::Cursor => "Cursor",
            Self::Codex => "Codex",
            Self::OpenCode => "OpenCode",
            Self::Grok => "Grok",
        }
    }

    pub fn cli_program(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Antigravity => "agy",
            Self::Cursor => "cursor",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
            Self::Grok => "grok",
        }
    }
}

/// The four explicit reconciliation layers modeled per agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReconciliationLayer {
    /// Helper binary symlinks in `~/.local/bin` and login-shell `PATH` probe.
    Binaries,
    /// Managed plugin installation and sync (Claude `waylode@waylode`,
    /// Antigravity `~/.gemini/config/plugins/waylode`, Cursor local plugin).
    Plugin,
    /// Global MCP registration with automatic duplicate cleanup.
    Mcp,
    /// Optional repo-level `devmap integrate` assets (`AGENTS.md`, `CLAUDE.md`, `.mcp.json`, rules, skills).
    Repo,
}

impl ReconciliationLayer {
    pub const ALL: [Self; 4] = [Self::Binaries, Self::Plugin, Self::Mcp, Self::Repo];
}

/// Strict boundary between machine-wide changes and tracked repository files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeScope {
    Global,
    Repo,
}

/// High-level matrix status for one agent row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRowStatus {
    Ready,
    NeedsSync,
    Conflicted,
    NotDetected,
    CliOnly,
}

/// Tone/status for an individual layer badge cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayerStatus {
    Ready,
    NeedsSync,
    Conflicted,
    Blocked,
    None,
    NotApplicable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerBadge {
    pub status: LayerStatus,
    pub label: String,
    #[serde(default)]
    pub toggleable: bool,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub actionable: bool,
    #[serde(default)]
    pub applicable: bool,
}

impl LayerBadge {
    pub fn none() -> Self {
        Self {
            status: LayerStatus::None,
            label: "None".into(),
            toggleable: false,
            enabled: None,
            actionable: false,
            applicable: false,
        }
    }

    pub fn not_applicable() -> Self {
        Self {
            status: LayerStatus::NotApplicable,
            label: "Not applicable".into(),
            toggleable: false,
            enabled: None,
            actionable: false,
            applicable: false,
        }
    }
}

/// One concrete, previewed operation inside an agent's diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedChange {
    pub id: String,
    pub layer: ReconciliationLayer,
    pub scope: ChangeScope,
    /// File path or command target shown in monospace.
    pub target: String,
    /// Short diff badge, e.g. `+ symlink`, `+ manifest`, `- remove duplicate`, `~ updated`, `+ added`.
    pub badge: String,
    /// Human-readable description of what reconciliation will do.
    pub detail: String,
    /// Whether this change cannot be applied safely without manual user action.
    pub blocked: bool,
    /// Optional shell commands the user can copy for blocked items.
    pub commands: Vec<String>,
}

/// Result of the non-mutating login-shell `PATH` probe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellPathProbe {
    pub ok: bool,
    pub shell_name: String,
    pub local_bin_dir: String,
    pub summary: String,
    /// Copyable export snippet — Waylode never auto-edits shell rc files.
    pub export_command: String,
    pub shadowed_by_cargo: bool,
}

/// Unified row for one coding agent in the Agent Setup Hub matrix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHubRow {
    pub id: AgentId,
    pub label: String,
    pub cli_program: String,
    pub detected: bool,
    pub status: AgentRowStatus,
    pub plugin: LayerBadge,
    pub mcp: LayerBadge,
    pub hooks: LayerBadge,
    pub repo: LayerBadge,
    pub global_changes: Vec<PlannedChange>,
    pub repo_changes: Vec<PlannedChange>,
    pub protected_files: Vec<String>,
    pub notes: Vec<String>,
    pub can_sync: bool,
}

/// Full read-only scan returned by `cmd_agent_hub_scan`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHubScan {
    pub schema_version: u32,
    pub available: bool,
    pub reason: String,
    pub mcp_path: String,
    pub hook_path: String,
    pub repo_path: Option<String>,
    pub shell_path: ShellPathProbe,
    pub agents: Vec<AgentHubRow>,
    pub agent_commands: Vec<AgentCommand>,
    pub total_global_changes: usize,
    pub total_repo_changes: usize,
    pub has_conflicts: bool,
}

/// Per-agent selection passed to `cmd_agent_hub_reconcile`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentReconcileSelection {
    pub agent: AgentId,
    pub layers: Vec<ReconciliationLayer>,
    /// Optional explicit toggle for managed plugin sync (e.g., Antigravity).
    #[serde(default)]
    pub plugin_enabled: Option<bool>,
}

/// Request payload for `cmd_agent_hub_reconcile`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHubReconcileRequest {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub repo_path: Option<String>,
    pub selections: Vec<AgentReconcileSelection>,
}

fn default_schema_version() -> u32 {
    ORCHESTRATOR_SCHEMA_VERSION
}

/// Result of executing one planned operation during reconciliation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReconcileOperationResult {
    pub agent: AgentId,
    pub layer: ReconciliationLayer,
    pub id: String,
    pub ok: bool,
    pub message: String,
}

/// Response payload returned by `cmd_agent_hub_reconcile`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHubReconcileOutcome {
    pub schema_version: u32,
    pub results: Vec<ReconcileOperationResult>,
    /// Fresh post-reconciliation scan verifying the new state.
    pub scan: AgentHubScan,
}

/// User preferences fed into `AgentAdapter::desired_state`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentPreferences {
    pub antigravity_plugin_enabled: bool,
}

impl Default for AgentPreferences {
    fn default() -> Self {
        Self {
            antigravity_plugin_enabled: true,
        }
    }
}

/// Internal detected state returned by `AgentAdapter::detect`.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct DetectedAgentState {
    pub id: AgentId,
    pub cli_program_path: Option<String>,
    pub config_detected: bool,
    pub plugin_installed: bool,
    pub plugin_id: Option<String>,
    pub legacy_plugin_id: Option<String>,
    pub plugin_marker_ok: bool,
    pub plugin_foreign_dir: bool,
    pub mcp_registered: bool,
    pub mcp_current: bool,
    pub mcp_scope: Option<String>,
    pub mcp_different_command: Option<String>,
    pub legacy_mcp_present: bool,
    pub legacy_mcp_scope: Option<String>,
    pub has_coinstalled_devmap: bool,
    pub devmap_dedup_needed: bool,
    pub repo_plan: Option<crate::devmap::IntegrationPlan>,
    pub notes: Vec<String>,
}

/// Internal desired state returned by `AgentAdapter::desired_state`.
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct DesiredAgentState {
    pub id: AgentId,
    pub want_binaries: bool,
    pub prefer_plugin: bool,
    pub plugin_enabled: bool,
    pub want_bare_mcp: bool,
    pub remove_bare_mcp_duplicate: bool,
    pub remove_legacy: bool,
    pub want_repo_integration: bool,
}

/// Internal diff returned by `AgentAdapter::diff`.
#[derive(Debug, Clone)]
pub struct AgentDiff {
    pub id: AgentId,
    pub detected: DetectedAgentState,
    pub desired: DesiredAgentState,
    pub global_changes: Vec<PlannedChange>,
    pub repo_changes: Vec<PlannedChange>,
    pub protected_files: Vec<String>,
    pub notes: Vec<String>,
    pub plugin: LayerBadge,
    pub mcp: LayerBadge,
    pub hooks: LayerBadge,
    pub repo: LayerBadge,
    pub status: AgentRowStatus,
}

/// Post-reconciliation verification result from `AgentAdapter::verify`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentVerification {
    pub id: AgentId,
    pub healthy: bool,
    pub summary: String,
}
