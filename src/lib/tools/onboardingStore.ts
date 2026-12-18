/**
 * Shared store for external-tool status, setup wizard, and install progress.
 */
import { writable, derived, get } from "svelte/store";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import {
  bestInstallRung,
  cancelExternalToolInstall,
  cloneToolSource,
  getExternalToolsStatus,
  getToolConfig,
  getToolLadder,
  getToolPreflight,
  installExternalTool,
  refreshToolCapability,
  saveToolConfig,
  verifyTool,
  type DevcouncilInAppPreset,
  type ExternalTool,
  type InstallOutcome,
  type InstallRung,
  type LadderAssessment,
  type PreflightReport,
  type ToolConfigView,
  type ToolsStatus,
  type ToolInstallProgress,
  type VerifyReport,
} from "./externalTools";

import { getDevcouncilSuite } from "../codeintel/client";
import type { SuiteReport } from "../codeintel/types";
import type { DevcouncilPreset } from "./devcouncilInstall";
import {
  cancelRuntimeDepInstall,
  getRuntimeDepInstallPlan,
  getRuntimeDepsPreflight,
  runRuntimeDepInstall,
  type RuntimeDepId,
  type RuntimeDepInstallOutcome,
  type RuntimeDepInstallPlan,
  type RuntimeDepsPreflightReport,
} from "./onboardingPreflight";
import { formatError } from "../ui/formatError";
import { describeError } from "../ui/copy/describeFailure";

export type WizardStep = "explain" | "source" | "preflight" | "install" | "verify" | "connect" | "done";

export interface StackInstallState {
  active: boolean;
  currentLabel: string | null;
  completed: ExternalTool[];
  failed: { tool: ExternalTool; reason: string } | null;
}

export interface SetupWizardState {
  open: boolean;
  tool: ExternalTool;
  step: WizardStep;
  focusToolOnly: boolean;
  /** DevCouncil component subset. Ignored when `tool` is `manvi`. */
  preset: DevcouncilPreset;
}

const wizard = writable<SetupWizardState>({
  open: false,
  tool: "devmap",
  step: "explain",
  focusToolOnly: false,
  preset: "devmap",
});

const status = writable<ToolsStatus | null>(null);
const config = writable<ToolConfigView | null>(null);
const loadError = writable<string | null>(null);
const installing = writable<ExternalTool | null>(null);
const lastOutcome = writable<InstallOutcome | null>(null);
const progressLine = writable<string | null>(null);
const preflight = writable<PreflightReport | null>(null);
const ladder = writable<LadderAssessment | null>(null);
const verify = writable<VerifyReport | null>(null);
/** DevCouncil suite component inventory (devmap, dcstore, dcverify, dcgrep, manvi). */
const suite = writable<SuiteReport | null>(null);
const stackInstall = writable<StackInstallState>({
  active: false,
  currentLabel: null,
  completed: [],
  failed: null,
});
/** True while a verify run is out, so the button can say so and not stack runs. */
const verifying = writable<boolean>(false);
/**
 * Why the last wizard action (verify, cancel, finish) failed. Separate from
 * `loadError`, which is about reads: an action that threw used to vanish, so
 * the wizard looked like it had done nothing.
 */
const actionError = writable<string | null>(null);

/** Unified runtime dependency preflight state (git, gh, cargo, go, cc, bwrap, claude, codex). */
const runtimeDeps = writable<RuntimeDepsPreflightReport | null>(null);
const runtimeDepsLoading = writable<boolean>(false);
const runtimeDepsError = writable<string | null>(null);
const runtimeInstallPlan = writable<RuntimeDepInstallPlan | null>(null);
const runtimePlanLoading = writable<RuntimeDepId | null>(null);
const runtimeInstalling = writable<RuntimeDepId | null>(null);
const runtimeProgressLine = writable<string | null>(null);
const runtimeLastOutcome = writable<RuntimeDepInstallOutcome | null>(null);

// Single in-flight/settled registration: concurrent callers share one
// listen() so a second open before the first await resolves cannot leak.
let progressListener: Promise<UnlistenFn> | null = null;
// Bumped on every ladder/preflight load so a reply for a tool the user has
// since switched away from is dropped instead of installed against.
let ladderTicket = 0;

export const onboardingStore = {
  wizard,
  status,
  suite,
  stackInstall,
  config,
  loadError,
  installing,
  lastOutcome,
  progressLine,
  preflight,
  ladder,
  verify,
  verifying,
  actionError,
  runtimeDeps,
  runtimeDepsLoading,
  runtimeDepsError,
  runtimeInstallPlan,
  runtimePlanLoading,
  runtimeInstalling,
  runtimeProgressLine,
  runtimeLastOutcome,
  /** True when either tool is missing and onboarding was not dismissed. */
  showFirstRunCard: derived([status, config], ([$status, $config]) => {
    if (!$status || !$config) return false;
    if ($config.config.onboarding.dismissed) return false;
    if ($config.config.onboarding.completed_at) return false;
    return !$status.devmap.installed || !$status.manvi.installed;
  }),
};

export async function refreshToolsStatus(): Promise<ToolsStatus | null> {
  try {
    await refreshToolCapability();
    const next = await getExternalToolsStatus();
    status.set(next);
    loadError.set(null);
    return next;
  } catch (e) {
    loadError.set(describeError(e, "setup"));
    return null;
  }
}

let toolsStatusFirstRead: Promise<ToolsStatus | null> | null = null;

/**
 * The tools status for a surface that only needs it to exist: one read for
 * every caller, attempted once. A failed read is not retried from here (its
 * error is in `loadError`); `refreshToolsStatus` is what asks again.
 */
export function ensureToolsStatus(): Promise<ToolsStatus | null> {
  const known = get(status);
  if (known) return Promise.resolve(known);
  toolsStatusFirstRead ??= refreshToolsStatus();
  return toolsStatusFirstRead;
}

/** Test seam: forget the once-only first read. */
export function resetEnsureToolsStatus(): void {
  toolsStatusFirstRead = null;
}

export async function refreshSuiteStatus(repoPath: string | null = null): Promise<SuiteReport | null> {
  try {
    const next = await getDevcouncilSuite(repoPath);
    suite.set(next);
    return next;
  } catch {
    return null;
  }
}

export async function refreshToolConfig(): Promise<ToolConfigView | null> {
  try {
    const next = await getToolConfig();
    config.set(next);
    return next;
  } catch (e) {
    loadError.set(describeError(e, "setup"));
    return null;
  }
}

export function openSetupWizard(tool: ExternalTool = "devmap", step: WizardStep = "explain") {
  wizard.set({
    open: true,
    tool,
    step,
    focusToolOnly: tool !== "devmap" || step !== "explain",
    preset: "devmap",
  });
  actionError.set(null);
  void ensureProgressListener().catch(() => {});
  void refreshToolsStatus();
  void refreshSuiteStatus();
  void refreshToolConfig();
  void loadLadderAndPreflight(tool);
  void refreshRuntimeDepsPreflight();
}

export function closeSetupWizard() {
  wizard.update((w) => ({ ...w, open: false }));
}

export function setWizardStep(step: WizardStep) {
  actionError.set(null);
  wizard.update((w) => ({ ...w, step }));
}

export function setWizardTool(tool: ExternalTool) {
  actionError.set(null);
  wizard.update((w) => ({ ...w, tool, preset: tool === "devmap" ? w.preset : "devmap" }));
  void loadLadderAndPreflight(tool);
}

export function setWizardPreset(preset: DevcouncilPreset) {
  wizard.update((w) => ({ ...w, preset }));
}

/**
 * Re-runs everything the wizard reads, for the Retry beside a failed read.
 * Without it a failed ladder or preflight left the Check step on "Checking…"
 * and the Install step on an empty rung list, with nothing to press.
 */
export function retryWizardLoad(tool: ExternalTool) {
  void refreshToolsStatus();
  void refreshSuiteStatus();
  void refreshToolConfig();
  void loadLadderAndPreflight(tool);
  void refreshRuntimeDepsPreflight();
}

async function loadLadderAndPreflight(tool: ExternalTool) {
  const ticket = ++ladderTicket;
  ladder.set(null);
  preflight.set(null);
  // This attempt supersedes any earlier failure, including one for the tool
  // the user has just switched away from.
  loadError.set(null);
  try {
    const nextLadder = await getToolLadder(tool);
    if (ticket !== ladderTicket) return;
    ladder.set(nextLadder);
    const nextPreflight = await getToolPreflight(tool);
    if (ticket !== ladderTicket) return;
    preflight.set(nextPreflight);
  } catch (e) {
    if (ticket === ladderTicket) loadError.set(describeError(e, "setup"));
  }
}

function ensureProgressListener(): Promise<UnlistenFn> {
  if (!progressListener) {
    progressListener = listen<ToolInstallProgress>("tool-install-progress", (event) => {
      const activeRuntime = get(runtimeInstalling);
      if (activeRuntime && event.payload.tool === activeRuntime) {
        runtimeProgressLine.set(event.payload.line);
      } else {
        progressLine.set(event.payload.line);
      }
    }).catch((e) => {
      // A failed registration must be retryable, not cached forever.
      progressListener = null;
      throw e;
    });
  }
  return progressListener;
}

/** Re-probe all unified runtime dependencies (git, gh, cargo, c_compiler, go, bwrap, claude, codex). */
export async function refreshRuntimeDepsPreflight(): Promise<RuntimeDepsPreflightReport | null> {
  runtimeDepsLoading.set(true);
  try {
    const report = await getRuntimeDepsPreflight();
    if (report && Array.isArray(report.dependencies)) {
      runtimeDeps.set(report);
      runtimeDepsError.set(null);
      return report;
    }
    return null;
  } catch (e) {
    runtimeDepsError.set(describeError(e, "setup"));
    return null;
  } finally {
    runtimeDepsLoading.set(false);
  }
}

/** Load the dry-run install plan for `dep` without running any subprocess. */
export async function previewRuntimeDepInstall(
  dep: RuntimeDepId,
): Promise<RuntimeDepInstallPlan | null> {
  runtimePlanLoading.set(dep);
  actionError.set(null);
  try {
    const plan = await getRuntimeDepInstallPlan(dep);
    runtimeInstallPlan.set(plan);
    return plan;
  } catch (e) {
    actionError.set(`Couldn't preview install command: ${formatError(e)}`);
    return null;
  } finally {
    runtimePlanLoading.set(null);
  }
}

/** Collapse the inline dry-run install preview panel. */
export function closeRuntimeDepPreview() {
  runtimeInstallPlan.set(null);
}

/**
 * Execute the confirmed install plan for `dep`, streaming progress over
 * `tool-install-progress` and automatically re-probing runtime and ExternalTool
 * readiness once the installer exits.
 */
export async function confirmRuntimeDepInstall(
  dep: RuntimeDepId,
): Promise<RuntimeDepInstallOutcome | null> {
  if (get(runtimeInstalling) || get(installing)) return null;
  runtimeInstalling.set(dep);
  runtimeProgressLine.set(null);
  runtimeLastOutcome.set(null);
  actionError.set(null);
  await ensureProgressListener().catch(() => {});
  try {
    const outcome = await runRuntimeDepInstall(dep, true);
    runtimeLastOutcome.set(outcome);
    if (outcome.ok) {
      runtimeInstallPlan.set(null);
    }
    // Invalidate tool capability cache and re-probe both runtime catalog and ExternalTool status.
    await refreshToolsStatus();
    await refreshRuntimeDepsPreflight();
    const w = get(wizard);
    if (w.open) {
      void loadLadderAndPreflight(w.tool);
    }
    return outcome;
  } catch (e) {
    actionError.set(describeError(e, "setup"));
    return null;
  } finally {
    runtimeInstalling.set(null);
  }
}

/** Cancel any in-flight runtime dependency install. */
export async function cancelRuntimeDepInstallAction() {
  actionError.set(null);
  try {
    await cancelRuntimeDepInstall();
  } catch (e) {
    actionError.set(`Couldn't cancel the install. ${formatError(e)}`);
  }
}

export async function runInstall(
  tool: ExternalTool,
  rung?: InstallRung | null,
  preset?: DevcouncilInAppPreset | null,
): Promise<InstallOutcome | null> {
  if (get(installing)) return null;
  installing.set(tool);
  lastOutcome.set(null);
  progressLine.set(null);
  await ensureProgressListener().catch(() => {});
  try {
    const outcome = await installExternalTool(tool, rung, preset);
    lastOutcome.set(outcome);
    await refreshToolsStatus();
    void refreshSuiteStatus();
    const w = get(wizard);
    if (w.open && w.tool === tool) {
      void loadLadderAndPreflight(tool);
    }
    if (outcome.ok) {
      verify.set(await verifyTool(tool));
    }
    return outcome;
  } catch (e) {
    const failedOutcome: InstallOutcome = {
      tool,
      ok: false,
      binary: null,
      lookup: null,
      version: null,
      source_used: null,
      command: "",
      exit_code: null,
      stdout: "",
      stderr: describeError(e, "setup"),
      timed_out: false,
      cancelled: false,
      reason: describeError(e, "setup"),
    };
    lastOutcome.set(failedOutcome);
    return failedOutcome;
  } finally {
    installing.set(null);
  }
}

function needsDevcouncilComponents(
  currentStatus: ToolsStatus | null,
  currentSuite: SuiteReport | null,
  preset: DevcouncilInAppPreset,
): boolean {
  if (!currentStatus?.devmap?.installed) return true;
  if (preset !== "analysis") return false;
  const components = currentSuite?.suite?.components ?? [];
  return ["dcstore", "dcverify", "dcgrep"].some((id) => {
    const entry = components.find((c) => c.id === id);
    return entry ? !entry.installed : true;
  });
}

/**
 * Installs any missing DevCouncil components (Analysis suite by default) and Manvi
 * sequentially from Waylode setup, updating progress and running verification.
 */
export async function runInstallStack(
  options?: { devcouncilPreset?: DevcouncilInAppPreset },
): Promise<boolean> {
  if (get(installing)) return false;
  const preset = options?.devcouncilPreset ?? "analysis";
  stackInstall.set({
    active: true,
    currentLabel: "Checking installed tools…",
    completed: [],
    failed: null,
  });

  try {
    const currentStatus = get(status) ?? (await refreshToolsStatus());
    const currentSuite = get(suite) ?? (await refreshSuiteStatus());
    const needDevcouncil = needsDevcouncilComponents(currentStatus, currentSuite, preset);
    const needManvi = !currentStatus?.manvi?.installed;

    if (!needDevcouncil && !needManvi) {
      await runVerify("devmap");
      await runVerify("manvi");
      stackInstall.set({
        active: false,
        currentLabel: null,
        completed: ["devmap", "manvi"],
        failed: null,
      });
      return true;
    }

    const completed: ExternalTool[] = [];
    const installOne = async (
      tool: ExternalTool,
      label: string,
      toolPreset?: DevcouncilInAppPreset,
    ): Promise<boolean> => {
      stackInstall.update((s) => ({ ...s, currentLabel: label }));
      let rung: InstallRung | null = null;
      try {
        rung = bestInstallRung(await getToolLadder(tool));
      } catch {
        rung = null;
      }
      const outcome = await runInstall(tool, rung, toolPreset);
      if (!outcome?.ok) {
        const reason = outcome?.cancelled
          ? "Cancelled."
          : (outcome?.reason ?? (outcome?.stderr || `Couldn't install ${tool}.`));
        stackInstall.update((s) => ({ ...s, failed: { tool, reason } }));
        return false;
      }
      completed.push(tool);
      stackInstall.update((s) => ({ ...s, completed: [...completed] }));
      return true;
    };

    if (needDevcouncil) {
      const label =
        preset === "analysis"
          ? "Installing DevCouncil Analysis suite (DevMap, dcstore, dcverify, dcgrep)…"
          : "Installing DevMap…";
      if (!(await installOne("devmap", label, preset))) {
        return false;
      }
    }

    if (needManvi) {
      if (!(await installOne("manvi", "Installing Manvi (manvi)…"))) {
        return false;
      }
    }

    await refreshToolsStatus();
    await refreshSuiteStatus();
    return true;
  } finally {
    stackInstall.update((s) => ({ ...s, active: false, currentLabel: null }));
  }
}

export async function cancelInstall() {
  actionError.set(null);
  try {
    await cancelExternalToolInstall();
  } catch (e) {
    actionError.set(`Couldn't cancel the install. ${formatError(e)}`);
  }
}

export async function dismissFirstRun() {
  const current = get(config)?.config ?? {
    version: 1,
    devmap: {},
    manvi: {},
    onboarding: { skipped_tools: [], dismissed: false },
  };
  const next = await saveToolConfig({
    ...current,
    onboarding: {
      ...current.onboarding,
      dismissed: true,
      skipped_tools: current.onboarding.skipped_tools ?? [],
    },
  });
  config.set(next);
}

/**
 * Records that setup finished. Throws when it could not: an unreadable saved
 * configuration used to return quietly, so the wizard closed having recorded
 * nothing and the first-run card came back on the next launch.
 */
export async function markOnboardingComplete() {
  const current = get(config)?.config ?? (await refreshToolConfig())?.config;
  if (!current) {
    throw new Error("Tool configuration is not loaded yet, so setup completion couldn't be recorded.");
  }
  const next = await saveToolConfig({
    ...current,
    onboarding: {
      ...current.onboarding,
      completed_at: new Date().toISOString(),
      dismissed: true,
      skipped_tools: current.onboarding.skipped_tools ?? [],
    },
  });
  config.set(next);
}

/**
 * What the last step may claim. "Setup complete" used to print whether or not
 * anything was installed or verify had passed; only a passing verify for this
 * tool earns it.
 */
export function setupOutcome(report: VerifyReport | null, tool: ExternalTool): "passed" | "failed" | "skipped" {
  if (!report || report.tool !== tool) return "skipped";
  return report.ok ? "passed" : "failed";
}

/** Completes setup and closes the wizard; stays open and says why when it cannot. */
export async function finishSetup(): Promise<boolean> {
  actionError.set(null);
  try {
    await markOnboardingComplete();
  } catch (e) {
    actionError.set(formatError(e));
    return false;
  }
  closeSetupWizard();
  return true;
}

export async function runVerify(tool: ExternalTool) {
  if (get(verifying)) return;
  verifying.set(true);
  actionError.set(null);
  try {
    verify.set(await verifyTool(tool));
  } catch (e) {
    actionError.set(`Verify couldn't run: ${formatError(e)}`);
  } finally {
    verifying.set(false);
  }
}

/** Clones a tool's source; always answers a line the wizard can show. */
export async function cloneSource(tool: ExternalTool, parentDir: string): Promise<string> {
  try {
    const result = await cloneToolSource(tool, parentDir);
    return result.ok ? `Cloned to ${result.path}` : (result.reason ?? "Clone failed");
  } catch (e) {
    return `Clone failed: ${formatError(e)}`;
  }
}

export type { DevcouncilPreset };

if (import.meta.hot) {
  import.meta.hot.dispose(() => {
    void progressListener?.then((unlisten) => unlisten()).catch(() => {});
    progressListener = null;
  });
}
