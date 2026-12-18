/**
 * In-app install / probe for the `devmap` and `manvi` CLIs.
 *
 * Mirrors the Rust `tool_install` module. Precedence: env → saved config →
 * PATH. Install uses a four-rung ladder (PATH → prebuilt → toolchain remote →
 * local checkout).
 */
import { invoke, type IpcErrorKind } from "../ipc/invoke";
import { requestRepositoryTrust } from "../repos/repositoryTrust";
import { autoInit } from "../codeintel/autoInit";
import { boundText } from "../codeintel/walkIncomplete";
import type { RepoMapFailure } from "../codeintel/types";
import {
  confirmAndRunMutationPlan,
  type MutationPlan,
} from "./mutationPlan";
import type { askConfirm } from "../stores/modalStore";

/**
 * A failure message has to fit the Map status strip.
 *
 * Shorter than the codeintel prose budget on purpose: this one sits on a
 * single status line rather than in a panel, and its content is raw stderr.
 */
const MAP_FAILURE_MAX_CHARS = 240;

export type ExternalTool = "devmap" | "manvi";

export type DevcouncilInAppPreset = "devmap" | "analysis";

export type ToolLookup =
  | "explicit_env"
  | "saved_config"
  | "path_search"
  | "missing"
  | "explicit_missing";

export type InstallRung =
  | "already_on_path"
  | "prebuilt_release"
  | "toolchain_remote"
  | "local_checkout";

export interface RungStatus {
  rung: InstallRung;
  available: boolean;
  block: string | null;
  command: string | null;
  cost: string;
}

export interface ToolStatus {
  tool: ExternalTool;
  installed: boolean;
  path: string | null;
  lookup: ToolLookup;
  version: string | null;
  reason: string | null;
  source_checkout: string | null;
  install_ready: boolean;
  install_block: string | null;
  install_command: string;
  selected_rung?: InstallRung | null;
  ladder?: RungStatus[];
  stale_config?: string | null;
  disabled?: boolean;
}

export interface ToolsStatus {
  devmap: ToolStatus;
  manvi: ToolStatus;
}

export interface InstallOutcome {
  tool: ExternalTool;
  ok: boolean;
  binary: string | null;
  lookup: ToolLookup | null;
  version: string | null;
  source_used: string | null;
  command: string;
  exit_code: number | null;
  stdout: string;
  stderr: string;
  timed_out: boolean;
  cancelled: boolean;
  reason: string | null;
  /** What `reason` is when the UI acts on it; set by the backend, never read out of `reason`. */
  reason_kind?: IpcErrorKind | null;
  rung?: InstallRung | null;
}

export type SharedCheckoutGuardMode = "off" | "ask" | "enforce";

export interface ToolConfigView {
  config: {
    version: number;
    devmap: { source_root?: string | null; binary?: string | null; disabled?: boolean };
    manvi: { source_root?: string | null; binary?: string | null; disabled?: boolean };
    onboarding: {
      completed_at?: string | null;
      skipped_tools: string[];
      dismissed: boolean;
    };
    shared_checkout_guard?: SharedCheckoutGuardMode;
  };
  path: string;
  stale: Array<{ field: string; path: string; reason: string; detail: string }>;
}

export interface PreflightReport {
  tool: ExternalTool;
  ok: boolean;
  requirements: Array<{
    name: string;
    found: boolean;
    path: string | null;
    version: string | null;
    satisfies: boolean;
    note: string | null;
  }>;
  estimate: string;
}

export interface VerifyReport {
  tool: ExternalTool;
  ok: boolean;
  binary: string | null;
  detail: string;
  store_schema?: number;
  expected_store_schema?: number;
  code_graph_schema?: number;
  expected_code_graph_schema?: number;
  manvi_protocol?: number;
  manvi_posture?: string;
}

/** Rate-limited progress event from `tool-install-progress`. */
export interface ToolInstallProgress {
  tool: string;
  line: string;
  rung?: string;
}

export interface LadderAssessment {
  tool: ExternalTool;
  selected: InstallRung | null;
  rungs: RungStatus[];
}

/**
 * Probe both tools.
 *
 * Also the app's one signal that devmap became available. Per-repository
 * initialization skips whatever needs devmap when the binary is absent and
 * remembers that skip, so every repository opened before an install would stay
 * absent from the workspace registry until its tab set changed. Every install
 * path and every surface that cares about the tools ends up here, so this is
 * the one place that can un-stick them — and it covers an install made in a
 * terminal, which no in-app callback would see.
 *
 * Only a *present* devmap notifies: if it is still missing nothing has
 * changed, and re-running initialization on every probe would be pure cost.
 */
export async function getExternalToolsStatus(): Promise<ToolsStatus> {
  const status = await invoke<ToolsStatus>("cmd_external_tools_status");
  if (status?.devmap?.installed) autoInit.onToolsChanged();
  return status;
}

export function bestInstallRung(ladder: LadderAssessment | null): InstallRung | null {
  if (!ladder) return null;
  const available = ladder.rungs.find((r) => r.available && r.rung !== "already_on_path");
  return available?.rung ?? null;
}

export function previewExternalToolInstallPlan(
  tool: ExternalTool,
  rung?: InstallRung | null,
  preset?: DevcouncilInAppPreset | null,
): Promise<MutationPlan> {
  return invoke<MutationPlan>("cmd_external_tool_install_plan", {
    tool,
    rung: rung ?? null,
    ...(preset ? { preset } : {}),
  });
}

export async function installExternalTool(
  tool: ExternalTool,
  rung?: InstallRung | null,
  preset?: DevcouncilInAppPreset | null,
  planId?: string | null,
): Promise<InstallOutcome> {
  const payload = {
    tool,
    rung: rung ?? null,
    ...(preset ? { preset } : {}),
    ...(planId ? { planId } : {}),
  };
  const outcome = await invoke<InstallOutcome>("cmd_external_tool_install", payload);
  if (!outcome.ok && outcome.rung === "local_checkout" && outcome.source_used &&
      outcome.reason_kind === "repository_trust_required") {
    if (!(await requestRepositoryTrust(outcome.source_used, "Trust and Install"))) {
      return { ...outcome, cancelled: true, reason: "Repository trust was declined" };
    }
    // The previous plan_id was atomically consumed by the rejected attempt, so
    // request a fresh single-use token bound to local_checkout for this retry.
    const retryPlan = await previewExternalToolInstallPlan(tool, "local_checkout", preset);
    return invoke<InstallOutcome>("cmd_external_tool_install", {
      tool,
      rung: "local_checkout",
      ...(preset ? { preset } : {}),
      planId: retryPlan.plan_id,
    });
  }
  return outcome;
}

function cancelledInstallOutcome(tool: ExternalTool, rung?: InstallRung | null): InstallOutcome {
  return {
    tool,
    ok: false,
    binary: null,
    lookup: null,
    version: null,
    source_used: null,
    command: "",
    exit_code: null,
    stdout: "",
    stderr: "",
    timed_out: false,
    cancelled: true,
    reason: "Install canceled.",
    rung: rung ?? null,
  };
}

/**
 * Preview an external tool installation, show every target binary path,
 * command, and `tools.json` update in `askConfirm`, and submit the single-use
 * `plan_id` only after approval.
 */
export async function confirmAndInstallExternalTool(
  tool: ExternalTool,
  rung?: InstallRung | null,
  preset?: DevcouncilInAppPreset | null,
  deps?: {
    askConfirm?: typeof askConfirm;
    preview?: typeof previewExternalToolInstallPlan;
    install?: typeof installExternalTool;
    maxRefreshRetries?: number;
  },
): Promise<InstallOutcome> {
  const preview = deps?.preview ?? previewExternalToolInstallPlan;
  const install = deps?.install ?? installExternalTool;
  const title =
    tool === "devmap" && preset === "analysis"
      ? "Install DevCouncil Analysis suite?"
      : `Install ${tool}?`;

  const outcome = await confirmAndRunMutationPlan({
    title,
    confirmLabel: "Install",
    fetchPlan: () => preview(tool, rung, preset),
    execute: (planId) => install(tool, rung, preset, planId),
    askConfirm: deps?.askConfirm,
    maxRefreshRetries: deps?.maxRefreshRetries,
  });

  if (outcome.status === "cancelled") {
    return cancelledInstallOutcome(tool, rung);
  }
  return outcome.result;
}

export function cancelExternalToolInstall(): Promise<void> {
  return invoke("cmd_external_tool_install_cancel");
}

export function uninstallExternalTool(tool: ExternalTool): Promise<string> {
  return invoke<string>("cmd_external_tool_uninstall", { tool });
}

export function setExternalToolDisabled(
  tool: ExternalTool,
  disabled: boolean,
): Promise<ToolConfigView> {
  return invoke<ToolConfigView>("cmd_external_tool_set_disabled", { tool, disabled });
}

export function getToolConfig(): Promise<ToolConfigView> {
  return invoke<ToolConfigView>("cmd_tool_config_get");
}

export function saveToolConfig(config: ToolConfigView["config"]): Promise<ToolConfigView> {
  return invoke<ToolConfigView>("cmd_tool_config_save", { config });
}

export function getToolLadder(tool: ExternalTool): Promise<LadderAssessment> {
  return invoke<LadderAssessment>("cmd_tool_ladder", { tool });
}

export function getToolPreflight(tool: ExternalTool): Promise<PreflightReport> {
  return invoke<PreflightReport>("cmd_tool_preflight", { tool });
}

export function verifyTool(tool: ExternalTool): Promise<VerifyReport> {
  return invoke<VerifyReport>("cmd_tool_verify", { tool });
}

export function cloneToolSource(
  tool: ExternalTool,
  parentDir: string,
): Promise<{ tool: ExternalTool; ok: boolean; path: string | null; reason: string | null }> {
  return invoke("cmd_onboarding_clone_source", { tool, parentDir });
}

export function refreshToolCapability(): Promise<void> {
  return invoke("cmd_tool_capability_refresh");
}

/** One-line status for a tool row. */
export function toolStatusSummary(status: ToolStatus): string {
  if (status.disabled && status.lookup !== "explicit_env") {
    return status.reason ?? "Disabled in Waylode settings";
  }
  if (status.lookup === "explicit_missing") {
    return status.reason ?? "Configured path is missing";
  }
  if (status.stale_config) {
    return `Stale saved path: ${status.stale_config}`;
  }
  if (status.installed) {
    const where = status.path ?? "unknown path";
    const ver = status.version ? ` · ${status.version}` : "";
    const via = status.lookup === "saved_config" ? " (saved config)" : "";
    return `${where}${via}${ver}`;
  }
  return status.reason ?? `${status.tool} is not installed`;
}

export function installButtonLabel(status: ToolStatus): string {
  if (status.installed) return `Update ${status.tool}`;
  return `Install ${status.tool}`;
}

/** Map failure modes that need different user actions. */
export type MapFailureMode = "no_cli" | "no_sqlite_store" | "no_json_artifact" | "other";

/**
 * Which of the map's failure modes this is, from the reason the backend
 * reports (`RepoMapLoad.failure`, set by `load_repo_map` in
 * src-tauri/src/devmap/repo_map.rs) and never from the wording of a message.
 * A refusal before any file was looked at (not a repository) carries no
 * failure, and is shown with its own reason.
 */
export function classifyMapFailure(input: {
  cliAvailable: boolean | null;
  /**
   * The status probe was deferred under load (`DevmapCliStatus.deferral`): it
   * did not run, so the tool is not known to be absent.
   */
  cliDeferred?: boolean;
  mapAvailable: boolean | null;
  mapFailure?: RepoMapFailure | null;
}): MapFailureMode {
  if (input.cliAvailable === false && input.cliDeferred !== true) return "no_cli";
  if (input.mapAvailable !== false) return "other";
  switch (input.mapFailure) {
    case "no_sqlite_store":
      return "no_sqlite_store";
    case "map_artifact_failed":
      return "no_json_artifact";
    default:
      return "other";
  }
}

export function mapFailureMessage(mode: MapFailureMode, fallback?: string | null): string {
  switch (mode) {
    case "no_cli":
      return "The code map tool is not installed — run Setup to install it.";
    case "no_sqlite_store":
      return "No code map yet — click Build to index this repository.";
    case "no_json_artifact":
      return "No code map overview yet — click Build to generate it.";
    default:
      // The fallback is the build's own stderr — a process's output, with no
      // length anyone controls. Every other branch here is a fixed sentence;
      // this one could put a whole failed build log into a status strip.
      return fallback ? boundText(fallback, MAP_FAILURE_MAX_CHARS) : "Map unavailable";
  }
}
