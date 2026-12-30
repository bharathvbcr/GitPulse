// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * In-app install / probe for the `devmap` and `manvi` CLIs.
 *
 * Mirrors the Rust `tool_install` module. Precedence: env → saved config →
 * PATH. Install uses a three-rung ladder (PATH → prebuilt release →
 * local checkout).
 */
import { invoke, type IpcErrorKind } from "../ipc/invoke";
import { requestRepositoryTrust } from "../repos/repositoryTrust";
import { autoInit } from "../codeintel/autoInit";
import { boundText } from "../codeintel/walkIncomplete";
import type { RepoMapFailure } from "../codeintel/types";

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
  /** Whether the optional DevCouncil analysis suite can be installed in-app. */
  analysis_install_ready?: boolean;
  analysis_install_block?: string | null;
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
export type PostLandRestackMode = "off" | "suggest" | "auto";

/** `agent_starts` in `tools.json`. */
export interface AgentStartsBlock {
  hold_to_caller?: boolean;
  limits?: boolean;
  per_minute?: number | null;
  per_task?: number | null;
  depth?: number | null;
  checks_per_card?: number | null;
}

/** The numbers used while `limits` is on and none are set; `AgentStartSettings` has the same. */
const START_LIMITS = { per_minute: 6, per_task: 8, depth: 2, checks_per_card: 3 } as const;
type StartLimit = keyof typeof START_LIMITS;

/**
 * What `agent_starts` amounts to, read as the backend reads it
 * (`tool_config::AgentStartSettings`): a block that is there and has a value of
 * the wrong type counts as on. Holding agents to their caller is on unless the
 * file says `false`; the limits are off unless it says `true`. `block` is what to change and save.
 */
export function agentStarts(config: ToolConfigView["config"] | undefined): {
  holdToCaller: boolean;
  limited: boolean;
  /** The limits in force, or the ones that would be. */
  numbers: Record<StartLimit, number>;
  unreadable: boolean;
  block: AgentStartsBlock;
} {
  const raw: unknown = config?.agent_starts;
  if (raw === undefined || raw === null) {
    return { holdToCaller: true, limited: false, numbers: START_LIMITS, unreadable: false, block: {} };
  }
  const block = raw as AgentStartsBlock;
  const flag = (value: unknown) => value === undefined || typeof value === "boolean";
  const count = (value: unknown) =>
    value === undefined || value === null || (Number.isInteger(value) && Number(value) >= 0 && Number(value) < 2 ** 32);
  const names = Object.keys(START_LIMITS) as StartLimit[];
  const readable =
    typeof raw === "object" &&
    !Array.isArray(raw) &&
    flag(block.hold_to_caller) &&
    flag(block.limits) &&
    names.every((name) => count(block[name]));
  if (!readable) {
    return {
      holdToCaller: true,
      limited: true,
      numbers: START_LIMITS,
      unreadable: true,
      block: { hold_to_caller: true, limits: true },
    };
  }
  const numbers = { ...START_LIMITS } as Record<StartLimit, number>;
  for (const name of names) numbers[name] = Math.min(100, Math.max(1, block[name] ?? START_LIMITS[name]));
  return { holdToCaller: block.hold_to_caller !== false, limited: block.limits === true, numbers, unreadable: false, block };
}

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
    cross_worktree_claim_guard?: SharedCheckoutGuardMode;
    turn_checkpoints?: { enabled: boolean };
    /** What the CI watch follows beyond tasks' branches; absent is off. */
    ci_watch?: { mavi_branches?: boolean };
    /** Whether Waylode's Cursor plugin judges shell commands; absent is off. */
    cursor_command_gate?: boolean;
    /** Whether races, campaigns and Codex threads are checked against other agents' work; absent is off. */
    launch_guard?: boolean;
    /** What agents may start on their own; absent holds them to the one that starts them, without limits. Read with `agentStarts`. */
    agent_starts?: AgentStartsBlock;
    /** Whether pull requests offer a review by Manvi; absent is off. */
    manvi_pr_review?: boolean;
    /** Whether a Mavi thread continues by itself after a usage limit; absent is off. */
    continue_after_usage_limit?: boolean;
    /** Whether saved agent conversations are read into a searchable index; absent is off. */
    mavi_conversation_index?: boolean;
    /** Whether Mavi offers threads that Manvi runs; absent is off. */
    mavi_manvi_threads?: boolean;
    /** Whether Codex and custom agents may run on ssh hosts; absent is off. */
    mavi_remote_agents?: boolean;
    /** Whether chats may list and show files of an ssh host's folder; absent is off. */
    mavi_remote_files?: boolean;
    /** Whether a commit in an agent terminal gets a local session note; absent is off. */
    agent_git_wrapper?: boolean;
    /** Whether Mavi may reconnect MCP servers and reload plugins; absent is off. */
    mavi_mcp_actions?: boolean;
    /** Whether Mavi's `/` menu lists the home folder's commands and skills; absent is off. */
    mavi_user_commands?: boolean;
    /** Which tool families agents are given; the page changes only `delegation`. */
    mcp?: { delegation?: boolean; [family: string]: boolean | undefined };
    land_queue?: {
      speculative_train_enabled: boolean;
      speculative_train_depth: number;
      speculative_lookahead: boolean;
      post_land_restack?: PostLandRestackMode;
      /** Merges and restacks settle conflicts by rule; absent is off. */
      auto_resolve_conflicts?: boolean;
    };
  };
  path: string;
  stale: Array<{ field: string; path: string; reason: string; detail: string }>;
  /** Why `auto_resolve_conflicts` has no effect in this run, whatever is saved. */
  auto_resolve_unavailable?: string | null;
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
  contract_package_version?: string;
  expected_contract_package_version?: string;
  contract_manifest_digest?: string;
  expected_contract_manifest_digest?: string;
  contract_compatibility_warning?: string;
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

export async function installExternalTool(
  tool: ExternalTool,
  rung?: InstallRung | null,
  preset?: DevcouncilInAppPreset | null,
): Promise<InstallOutcome> {
  const payload = {
    tool,
    rung: rung ?? null,
    ...(preset ? { preset } : {}),
  };
  const outcome = await invoke<InstallOutcome>("cmd_external_tool_install", payload);
  if (!outcome.ok && outcome.rung === "local_checkout" && outcome.source_used &&
      outcome.reason_kind === "repository_trust_required") {
    if (!(await requestRepositoryTrust(outcome.source_used, "Trust and Install"))) {
      return { ...outcome, cancelled: true, reason: "Repository trust was declined" };
    }
    // Retry this explicit install once. Changed source identity is rechecked
    // natively and cannot silently trigger another grant or an endless retry.
    return invoke<InstallOutcome>("cmd_external_tool_install", {
      tool,
      rung: "local_checkout",
      ...(preset ? { preset } : {}),
    });
  }
  return outcome;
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

/**
 * `base` is the config `config` was made from. Rust then leaves the settings an
 * organization can lock as the person has them, unless `config` changed them.
 */
export function saveToolConfig(
  config: ToolConfigView["config"],
  base: ToolConfigView["config"] | null,
): Promise<ToolConfigView> {
  return invoke<ToolConfigView>("cmd_tool_config_save", { config, base });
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

/**
 * Why no ready-made download is offered, for a row that can be installed another
 * way. A row that cannot be installed at all shows it in `install_block`.
 */
export function prebuiltNote(status: ToolStatus): string | null {
  if (!status.install_ready) return null;
  return status.ladder?.find((r) => r.rung === "prebuilt_release" && !r.available)?.block ?? null;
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
