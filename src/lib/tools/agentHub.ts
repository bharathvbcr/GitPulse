/**
 * Frontend IPC client and pure helpers for the unified declarative
 * Agent Setup Hub orchestrator (`cmd_agent_hub_scan`, `cmd_agent_hub_reconcile`).
 */
import { invoke } from "../ipc/invoke";
import { buildSetupPrompt, type AgentCommand, type ConnectPlan } from "./agentConnect";

export const ORCHESTRATOR_SCHEMA_VERSION = 1;

export type AgentId = "claude" | "antigravity" | "cursor" | "codex" | "opencode" | "grok";

export type ReconciliationLayer = "binaries" | "plugin" | "mcp" | "repo";

export type ChangeScope = "global" | "repo";

export type AgentRowStatus = "ready" | "needs_sync" | "conflicted" | "not_detected" | "cli_only";

export type LayerStatus = "ready" | "needs_sync" | "conflicted" | "blocked" | "none" | "not_applicable";

export interface LayerBadge {
  status: LayerStatus;
  label: string;
  toggleable: boolean;
  enabled: boolean | null;
  actionable: boolean;
  applicable: boolean;
}

export interface PlannedChange {
  id: string;
  layer: ReconciliationLayer;
  scope: ChangeScope;
  target: string;
  badge: string;
  detail: string;
  blocked: boolean;
  commands: string[];
}

export interface ShellPathProbe {
  ok: boolean;
  shell_name: string;
  local_bin_dir: string;
  summary: string;
  export_command: string;
  shadowed_by_cargo: boolean;
}

export interface AgentHubRow {
  id: AgentId;
  label: string;
  cli_program: string;
  detected: boolean;
  status: AgentRowStatus;
  plugin: LayerBadge;
  mcp: LayerBadge;
  hooks: LayerBadge;
  repo: LayerBadge;
  global_changes: PlannedChange[];
  repo_changes: PlannedChange[];
  protected_files: string[];
  notes: string[];
  can_sync: boolean;
}

export interface AgentHubScan {
  schema_version: number;
  available: boolean;
  reason: string;
  mcp_path: string;
  hook_path: string;
  repo_path: string | null;
  shell_path: ShellPathProbe;
  agents: AgentHubRow[];
  agent_commands: AgentCommand[];
  total_global_changes: number;
  total_repo_changes: number;
  has_conflicts: boolean;
}

export interface AgentReconcileSelection {
  agent: AgentId;
  layers: ReconciliationLayer[];
  plugin_enabled?: boolean | null;
}

export interface AgentHubReconcileRequest {
  schema_version: number;
  repo_path: string | null;
  selections: AgentReconcileSelection[];
}

export interface ReconcileOperationResult {
  agent: AgentId;
  layer: ReconciliationLayer;
  id: string;
  ok: boolean;
  message: string;
}

export interface AgentHubReconcileOutcome {
  schema_version: number;
  results: ReconcileOperationResult[];
  scan: AgentHubScan;
}

export function scanAgentHub(repoPath: string | null = null): Promise<AgentHubScan> {
  return invoke<AgentHubScan>("cmd_agent_hub_scan", { repoPath });
}

export function reconcileAgentHub(
  request: AgentHubReconcileRequest,
): Promise<AgentHubReconcileOutcome> {
  return invoke<AgentHubReconcileOutcome>("cmd_agent_hub_reconcile", { request });
}

/** Whether Sync all agents has actionable work to apply. */
export function canSyncAll(scan: AgentHubScan | null): boolean {
  if (!scan || !scan.available) return false;
  return scan.agents.some((row) => row.can_sync);
}

/** Builds per-agent selections for Sync all agents, respecting per-agent layer opt-outs. */
export function buildSyncAllSelections(
  scan: AgentHubScan,
  includeGlobalByAgent: Partial<Record<AgentId, boolean>> = {},
  includeRepoByAgent: Partial<Record<AgentId, boolean>> = {},
): AgentReconcileSelection[] {
  const selections: AgentReconcileSelection[] = [];
  for (const row of scan.agents) {
    const includeGlobal = includeGlobalByAgent[row.id] ?? true;
    const includeRepo = includeRepoByAgent[row.id] ?? true;
    const layers = new Set<ReconciliationLayer>();
    if (includeGlobal) {
      for (const change of row.global_changes) {
        if (!change.blocked) layers.add(change.layer);
      }
    }
    if (includeRepo) {
      for (const change of row.repo_changes) {
        if (!change.blocked) layers.add(change.layer);
      }
    }
    if (layers.size > 0) {
      selections.push({
        agent: row.id,
        layers: [...layers],
        plugin_enabled: row.id === "antigravity" ? (row.plugin.enabled ?? true) : null,
      });
    }
  }
  return selections;
}

/** Builds a selection for a single agent respecting the user's Global/Repo toggles. */
export function buildAgentSelection(
  row: AgentHubRow,
  includeGlobal: boolean,
  includeRepo: boolean,
): AgentReconcileSelection | null {
  const layers = new Set<ReconciliationLayer>();
  if (includeGlobal) {
    for (const change of row.global_changes) {
      if (!change.blocked) layers.add(change.layer);
    }
  }
  if (includeRepo) {
    for (const change of row.repo_changes) {
      if (!change.blocked) layers.add(change.layer);
    }
  }
  if (layers.size === 0) return null;
  return {
    agent: row.id,
    layers: [...layers],
    plugin_enabled: row.id === "antigravity" ? (row.plugin.enabled ?? true) : null,
  };
}

/**
 * Confirmation message that strictly separates Global machine changes from
 * tracked Repository changes before any file or CLI registration is written.
 */
export function buildGroupedConfirmText(
  scan: AgentHubScan,
  selections: AgentReconcileSelection[],
): string {
  const globalLines: string[] = [];
  const repoLines: string[] = [];

  for (const sel of selections) {
    const row = scan.agents.find((a) => a.id === sel.agent);
    if (!row) continue;
    const layerSet = new Set(sel.layers);
    for (const change of row.global_changes) {
      if (!change.blocked && layerSet.has(change.layer)) {
        globalLines.push(`- [${row.label}] ${change.target} (${change.badge})`);
      }
    }
    for (const change of row.repo_changes) {
      if (!change.blocked && layerSet.has(change.layer)) {
        repoLines.push(`- [${row.label}] ${change.target} (${change.badge})`);
      }
    }
  }

  const sections: string[] = [];
  if (globalLines.length > 0) {
    sections.push(
      `Global machine changes (${globalLines.length}):`,
      ...globalLines,
    );
  }
  if (repoLines.length > 0) {
    if (sections.length > 0) sections.push("");
    sections.push(
      `Repository changes — visible in git status (${repoLines.length}):`,
      ...repoLines,
    );
  }
  if (sections.length === 0) {
    return "No pending changes selected.";
  }
  sections.push(
    "",
    "User-authored files and foreign symlinks are never overwritten. Shell rc files are never edited.",
  );
  return sections.join("\n");
}

/** Builds host-specific MCP JSON manifest for manual copy in air-gapped environments. */
export function buildHostMcpConfig(
  host: "cursor" | "antigravity" | "opencode",
  binaryPath: string,
): string {
  if (!binaryPath) return "";
  if (host === "opencode") {
    return `${JSON.stringify({ mcp: { waylode: { type: "local", command: [binaryPath] } } }, null, 2)}\n`;
  }
  return `${JSON.stringify({ mcpServers: { waylode: { type: "stdio", command: binaryPath } } }, null, 2)}\n`;
}

/** Builds a self-contained setup prompt from an AgentHubScan for air-gapped or custom CLAUDE_CONFIG_DIR setups. */
export function buildHubSetupPrompt(scan: AgentHubScan, windows = false): string {
  const plan: ConnectPlan = {
    available: scan.available,
    reason: scan.reason,
    mcp_path: scan.mcp_path,
    hook_path: scan.hook_path,
    agents_found: scan.agents.filter((a) => a.detected).map((a) => a.id),
    agent_commands: scan.agent_commands,
    actions: [],
  };
  return buildSetupPrompt(plan, windows);
}
