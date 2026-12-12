/**
 * Unified Agent Readiness IPC contract and pure display/decision helpers.
 *
 * Mirrors `src-tauri/src/agent_readiness.rs` field for field so every surface
 * (`ProductTour`, `SetupWizard`, `SettingsModal`, `DockAgentsSection`) renders
 * status from one shared backend readiness snapshot.
 */
import { invoke } from "../ipc/invoke";
import type { IntegrationPlan } from "../codeintel/types";
import type { ConnectPlan, ConnectResult as ActionResult } from "./agentConnect";
import type { SessionKind } from "../terminal/tabs";

export const AGENT_READINESS_CHANGED_EVENT = "waylode:agent-readiness-changed";

export type ReadinessStatus = "ready" | "warning" | "error" | "not_configured";
export type ProbeStatus = "pass" | "warn" | "error" | "skipped";

export interface ProbeCheck {
  status: ProbeStatus;
  summary: string;
  detail: string;
  remediation_commands: string[];
}

export interface PathProbeResult {
  status: ProbeStatus;
  summary: string;
  detail: string;
  remediation_commands: string[];
  local_bin_on_path: boolean | null;
  shadowing_binaries: string[];
  shell_name: string | null;
}

export interface ReadinessProbes {
  path_probe: PathProbeResult;
  mcp_probe: ProbeCheck;
}

export interface HostReadiness {
  key: string;
  label: string;
  program: string;
  installed: boolean;
  resolved_path: string | null;
  mcp_supported: boolean;
  mcp_registered: boolean | null;
  launcher_kind: string | null;
  install_hint: string;
}

export interface RepoIntegrationSummary {
  repo_path: string;
  available: boolean;
  reason: string | null;
  plans: IntegrationPlan[];
}

export interface AgentReadinessSnapshot {
  checked_at_ms: number;
  overall: ReadinessStatus;
  machine_ready: boolean;
  hosts: HostReadiness[];
  connect_plan: ConnectPlan;
  probes: ReadinessProbes;
  repo_integration: RepoIntegrationSummary | null;
}

export interface AgentReadinessApplyOutcome {
  results: ActionResult[];
  snapshot: AgentReadinessSnapshot;
}

export function getAgentReadinessStatus(
  repoPath?: string | null,
  refresh = false,
): Promise<AgentReadinessSnapshot> {
  return invoke<AgentReadinessSnapshot>("cmd_agent_readiness_status", {
    repoPath: repoPath ?? null,
    refresh,
  });
}

export function applyAgentReadinessStage1(
  repoPath?: string | null,
): Promise<AgentReadinessApplyOutcome> {
  return invoke<AgentReadinessApplyOutcome>("cmd_agent_readiness_apply_stage1", {
    repoPath: repoPath ?? null,
  });
}

/** True only when Stage 1 is complete and bounded PATH + MCP health probes pass. */
export function isMachineReady(snapshot: AgentReadinessSnapshot | null): boolean {
  return Boolean(snapshot?.machine_ready);
}

/** Maps a dock launcher kind (`claude`, `codex`, `agy`, `manvi`, `grok`) to its host readiness row. */
export function hostReadinessForLauncher(
  snapshot: AgentReadinessSnapshot | null,
  kind: SessionKind,
): HostReadiness | null {
  if (!snapshot) return null;
  return snapshot.hosts.find((host) => host.launcher_kind === kind) ?? null;
}

/**
 * Returns `true` / `false` when readiness has probed the launcher's CLI,
 * or `null` before the first snapshot arrives (so dock launchers do not
 * falsely flash "Not installed" on initial render).
 */
export function isLauncherInstalled(
  snapshot: AgentReadinessSnapshot | null,
  kind: SessionKind,
): boolean | null {
  const host = hostReadinessForLauncher(snapshot, kind);
  return host ? host.installed : null;
}

export function probeTone(status: ProbeStatus): "ok" | "warn" | "danger" | "neutral" {
  switch (status) {
    case "pass":
      return "ok";
    case "warn":
      return "warn";
    case "error":
      return "danger";
    default:
      return "neutral";
  }
}

export function readinessTone(status: ReadinessStatus): "ok" | "warn" | "danger" | "neutral" {
  switch (status) {
    case "ready":
      return "ok";
    case "warning":
      return "warn";
    case "error":
      return "danger";
    default:
      return "neutral";
  }
}

export function readinessLabel(status: ReadinessStatus): string {
  switch (status) {
    case "ready":
      return "Ready";
    case "warning":
      return "Needs attention";
    case "error":
      return "Check failed";
    default:
      return "Not connected";
  }
}

export function readinessSummaryText(snapshot: AgentReadinessSnapshot): string {
  if (snapshot.machine_ready) {
    const installedCount = snapshot.hosts.filter((h) => h.installed).length;
    return `Connected and verified (${installedCount} agent CLI${installedCount === 1 ? "" : "s"} detected).`;
  }
  if (!snapshot.connect_plan.available) {
    return snapshot.connect_plan.reason || "Waylode's bundled agent binaries were not found.";
  }
  if (snapshot.probes.mcp_probe.status === "error") {
    return snapshot.probes.mcp_probe.summary;
  }
  const todo = snapshot.connect_plan.actions.filter((a) => a.state === "todo").length;
  if (todo > 0) {
    return `${todo} machine-wide setup step${todo === 1 ? "" : "s"} remaining. Previewed before writing.`;
  }
  if (snapshot.probes.path_probe.status !== "pass") {
    return snapshot.probes.path_probe.summary;
  }
  return "Some items need attention (see checks below).";
}
