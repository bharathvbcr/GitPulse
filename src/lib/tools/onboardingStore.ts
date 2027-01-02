// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
import {
  cancelRuntimeDepInstall,
  getRuntimeDeps,
  isRuntimeDepId,
  runRuntimeDepInstall,
  withStatus,
  type RuntimeDepId,
  type RuntimeDepsPreflightReport,
} from "./onboardingPreflight";

import { getDevcouncilSuite } from "../codeintel/client";
import type { SuiteReport } from "../codeintel/types";
import type { DevcouncilPreset } from "./devcouncilInstall";
import { formatError } from "../ui/formatError";
import { describeError } from "../ui/copy/describeFailure";

export type WizardStep = "explain" | "source" | "preflight" | "install" | "verify" | "connect" | "done";

export type WizardLoadPhase = "idle" | "loading" | "ready" | "error";

export type WizardLoadDomain = "status" | "suite" | "config" | "ladder";

export interface WizardDomainLoadState {
  phase: WizardLoadPhase;
  error: string | null;
}

export type WizardLoadState = Record<WizardLoadDomain, WizardDomainLoadState>;

const LOAD_DOMAIN_ORDER: readonly WizardLoadDomain[] = ["status", "suite", "config", "ladder"];

function initialWizardLoadState(): WizardLoadState {
  return {
    status: { phase: "idle", error: null },
    suite: { phase: "idle", error: null },
    config: { phase: "idle", error: null },
    ladder: { phase: "idle", error: null },
  };
}

export interface StackInstallFailure {
  tool: ExternalTool;
  reason: string;
}

export interface StackInstallState {
  active: boolean;
  currentLabel: string | null;
  completed: ExternalTool[];
  failures: StackInstallFailure[];
}

export interface SetupWizardState {
  open: boolean;
  tool: ExternalTool;
  step: WizardStep;
  focusToolOnly: boolean;
  /** DevCouncil component subset. Ignored when `tool` is `manvi`. */
  preset: DevcouncilPreset;
}

/** One install of a program in "Other tools Waylode can use". */
export interface RuntimeInstallState {
  /** The program last installed, whose row shows the rest. */
  dep: RuntimeDepId | null;
  active: boolean;
  /** The installer's newest output line. */
  line: string | null;
  /** How the last one ended, when there is something to say. */
  message: string | null;
  failed: boolean;
}

const NO_RUNTIME_INSTALL: RuntimeInstallState = {
  dep: null,
  active: false,
  line: null,
  message: null,
  failed: false,
};

const wizard = writable<SetupWizardState>({
  open: false,
  tool: "devmap",
  step: "explain",
  focusToolOnly: false,
  preset: "devmap",
});

const status = writable<ToolsStatus | null>(null);
const config = writable<ToolConfigView | null>(null);
/** Per-domain read lifecycle so concurrent wizard reads cannot clobber each other. */
const wizardLoadState = writable<WizardLoadState>(initialWizardLoadState());
/** Derived summary of active domain read errors for callers that display a single message. */
const loadError = derived(wizardLoadState, ($loadState): string | null => {
  const errors = LOAD_DOMAIN_ORDER
    .map((domain) => $loadState[domain].error)
    .filter((err): err is string => Boolean(err));
  if (errors.length === 0) return null;
  return Array.from(new Set(errors)).join(" ");
});
const installing = writable<ExternalTool | null>(null);
const lastOutcome = writable<InstallOutcome | null>(null);
const progressLine = writable<string | null>(null);
const preflight = writable<PreflightReport | null>(null);
const ladder = writable<LadderAssessment | null>(null);
const verifyByTool = writable<Record<ExternalTool, VerifyReport | null>>({
  devmap: null,
  manvi: null,
});
const verify = derived([verifyByTool, wizard], ([$verifyByTool, $wizard]) => $verifyByTool[$wizard.tool]);
/** DevCouncil suite component inventory (devmap, dcstore, dcverify, dcgrep, manvi). */
const suite = writable<SuiteReport | null>(null);
const stackInstall = writable<StackInstallState>({
  active: false,
  currentLabel: null,
  completed: [],
  failures: [],
});
/** True while a verify run is out, so the button can say so and not stack runs. */
const verifying = writable<boolean>(false);
/**
 * Why the last wizard action (verify, cancel, finish) failed. Separate from
 * `loadError`, which is about reads: an action that threw used to vanish, so
 * the wizard looked like it had done nothing.
 */
const actionError = writable<string | null>(null);

/** Null until "Other tools Waylode can use" is opened: nothing is probed before. */
const runtimeDeps = writable<RuntimeDepsPreflightReport | null>(null);
const runtimeDepsLoading = writable<boolean>(false);
const runtimeDepsError = writable<string | null>(null);
const runtimeInstall = writable<RuntimeInstallState>(NO_RUNTIME_INSTALL);

// Single in-flight/settled registration: concurrent callers share one
// listen() so a second open before the first await resolves cannot leak.
let progressListener: Promise<UnlistenFn> | null = null;
// Per-domain tickets bumped on every read so a superseded reply for any
// domain is dropped instead of overwriting newer state or errors.
const domainTickets: Record<WizardLoadDomain, number> = {
  status: 0,
  suite: 0,
  config: 0,
  ladder: 0,
};

function setDomainLoadState(domain: WizardLoadDomain, next: WizardDomainLoadState): void {
  wizardLoadState.update((current) => ({ ...current, [domain]: next }));
}

export const onboardingStore = {
  wizard,
  status,
  suite,
  stackInstall,
  config,
  wizardLoadState,
  loadError,
  installing,
  lastOutcome,
  progressLine,
  preflight,
  ladder,
  verifyByTool,
  verify,
  verifying,
  actionError,
  runtimeDeps,
  runtimeDepsLoading,
  runtimeDepsError,
  runtimeInstall,
  /** True when either tool is missing and onboarding was not dismissed. */
  showFirstRunCard: derived([status, config], ([$status, $config]) => {
    if (!$status || !$config) return false;
    if ($config.config.onboarding.dismissed) return false;
    if ($config.config.onboarding.completed_at) return false;
    return !$status.devmap.installed || !$status.manvi.installed;
  }),
};

/** Resets all wizard read domains to `idle` and invalidates in-flight tickets. */
export function resetWizardLoadState(): void {
  for (const domain of LOAD_DOMAIN_ORDER) {
    domainTickets[domain] += 1;
  }
  wizardLoadState.set(initialWizardLoadState());
}

export async function refreshToolsStatus(): Promise<ToolsStatus | null> {
  const ticket = ++domainTickets.status;
  setDomainLoadState("status", { phase: "loading", error: null });
  try {
    await refreshToolCapability();
    if (ticket !== domainTickets.status) return null;
    const next = await getExternalToolsStatus();
    if (ticket !== domainTickets.status) return null;
    status.set(next);
    setDomainLoadState("status", { phase: "ready", error: null });
    return next;
  } catch (e) {
    if (ticket === domainTickets.status) {
      setDomainLoadState("status", { phase: "error", error: describeError(e, "setup") });
    }
    return null;
  }
}

let toolsStatusFirstRead: Promise<ToolsStatus | null> | null = null;

/**
 * The tools status for a surface that only needs it to exist: one read for
 * every caller, attempted once. A failed read is not retried from here (its
 * error is in `wizardLoadState.status` / `loadError`); `refreshToolsStatus` is
 * what asks again.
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
  const ticket = ++domainTickets.suite;
  setDomainLoadState("suite", { phase: "loading", error: null });
  try {
    const next = await getDevcouncilSuite(repoPath);
    if (ticket !== domainTickets.suite) return null;
    suite.set(next);
    setDomainLoadState("suite", { phase: "ready", error: null });
    return next;
  } catch (e) {
    if (ticket === domainTickets.suite) {
      setDomainLoadState("suite", { phase: "error", error: describeError(e, "setup") });
    }
    return null;
  }
}

/** Seeds tool config from a pre-fetched `cmd_boot_snapshot` payload. */
export function seedToolConfig(next: ToolConfigView): void {
  domainTickets.config += 1;
  config.set(next);
  setDomainLoadState("config", { phase: "ready", error: null });
}

export async function refreshToolConfig(): Promise<ToolConfigView | null> {
  const ticket = ++domainTickets.config;
  setDomainLoadState("config", { phase: "loading", error: null });
  try {
    const next = await getToolConfig();
    if (ticket !== domainTickets.config) return null;
    config.set(next);
    setDomainLoadState("config", { phase: "ready", error: null });
    return next;
  } catch (e) {
    if (ticket === domainTickets.config) {
      setDomainLoadState("config", { phase: "error", error: describeError(e, "setup") });
    }
    return null;
  }
}

/**
 * What is saved now, for a save that sends the whole file back: the copy from
 * startup may hold values an organization policy had locked then. Null when it
 * cannot be read. The store is left alone, so a failed save changes nothing.
 */
async function savedToolConfig(): Promise<ToolConfigView["config"] | null> {
  try {
    return (await getToolConfig())?.config ?? null;
  } catch {
    return null;
  }
}

interface WizardLoadRequest {
  domains: readonly WizardLoadDomain[];
  tool?: ExternalTool;
  repoPath?: string | null;
}

/**
 * Runs a coordinated set of wizard domain reads in parallel so each domain
 * advances its own ticket and phase without clobbering sibling domains.
 */
async function coordinateWizardLoad(request: WizardLoadRequest): Promise<void> {
  const tasks: Promise<unknown>[] = [];
  for (const domain of request.domains) {
    if (domain === "status") {
      tasks.push(refreshToolsStatus());
    } else if (domain === "suite") {
      tasks.push(refreshSuiteStatus(request.repoPath ?? null));
    } else if (domain === "config") {
      tasks.push(refreshToolConfig());
    } else if (domain === "ladder" && request.tool) {
      tasks.push(loadLadderAndPreflight(request.tool));
    }
  }
  await Promise.all(tasks);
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
  void coordinateWizardLoad({
    domains: ["status", "suite", "config", "ladder"],
    tool,
  });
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
  void coordinateWizardLoad({
    domains: ["ladder"],
    tool,
  });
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
  void coordinateWizardLoad({
    domains: ["status", "suite", "config", "ladder"],
    tool,
  });
}

async function loadLadderAndPreflight(tool: ExternalTool): Promise<void> {
  const ticket = ++domainTickets.ladder;
  ladder.set(null);
  preflight.set(null);
  // Only the ladder domain transitions to loading; errors on sibling domains
  // stay intact until those domains are retried.
  setDomainLoadState("ladder", { phase: "loading", error: null });
  try {
    const nextLadder = await getToolLadder(tool);
    if (ticket !== domainTickets.ladder) return;
    ladder.set(nextLadder);
    const nextPreflight = await getToolPreflight(tool);
    if (ticket !== domainTickets.ladder) return;
    preflight.set(nextPreflight);
    setDomainLoadState("ladder", { phase: "ready", error: null });
  } catch (e) {
    if (ticket === domainTickets.ladder) {
      setDomainLoadState("ladder", { phase: "error", error: describeError(e, "setup") });
    }
  }
}

function ensureProgressListener(): Promise<UnlistenFn> {
  if (!progressListener) {
    progressListener = listen<ToolInstallProgress>("tool-install-progress", (event) => {
      const { tool, line } = event.payload;
      if (isRuntimeDepId(tool)) {
        // Every window hears every line: one that isn't about the install shown here is dropped.
        runtimeInstall.update((state) => (state.active && state.dep === tool ? { ...state, line } : state));
        return;
      }
      progressLine.set(line);
    }).catch((e) => {
      // A failed registration must be retryable, not cached forever.
      progressListener = null;
      throw e;
    });
  }
  return progressListener;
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
    const w = get(wizard);
    const refreshDomains: WizardLoadDomain[] =
      w.open && w.tool === tool ? ["status", "suite", "ladder"] : ["status", "suite"];
    await coordinateWizardLoad({ domains: refreshDomains, tool });
    if (outcome.ok) {
      const report = await verifyTool(tool);
      verifyByTool.update((current) => ({ ...current, [tool]: report }));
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
 * Installs any missing DevCouncil components (`devmap` by default, or the
 * optional `analysis` suite when explicitly requested and `analysis_install_ready`
 * is true) and Manvi sequentially from Waylode setup.
 *
 * Non-cancellation failures are isolated per tool so a DevCouncil install
 * failure never prevents Manvi from installing; user cancellation still stops
 * the remaining stack immediately.
 */
export async function runInstallStack(
  options?: { devcouncilPreset?: DevcouncilInAppPreset },
): Promise<boolean> {
  if (get(stackInstall).active || get(installing)) return false;
  stackInstall.set({
    active: true,
    currentLabel: "Checking installed tools…",
    completed: [],
    failures: [],
  });

  try {
    const currentStatus = get(status) ?? (await refreshToolsStatus());
    const currentSuite = get(suite) ?? (await refreshSuiteStatus());
    const analysisReady = Boolean(currentStatus?.devmap?.analysis_install_ready);
    const preset: DevcouncilInAppPreset =
      options?.devcouncilPreset === "analysis" && analysisReady ? "analysis" : "devmap";
    const needDevcouncil = needsDevcouncilComponents(currentStatus, currentSuite, preset);
    const needManvi = !currentStatus?.manvi?.installed;

    if (!needDevcouncil && !needManvi) {
      await runVerify("devmap");
      await runVerify("manvi");
      stackInstall.set({
        active: false,
        currentLabel: null,
        completed: ["devmap", "manvi"],
        failures: [],
      });
      return true;
    }

    const completed: ExternalTool[] = [];
    const failures: StackInstallFailure[] = [];
    const installOne = async (
      tool: ExternalTool,
      label: string,
      toolPreset?: DevcouncilInAppPreset,
    ): Promise<"ok" | "failed" | "cancelled"> => {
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
        failures.push({ tool, reason });
        stackInstall.update((s) => ({ ...s, failures: [...failures] }));
        return outcome?.cancelled ? "cancelled" : "failed";
      }
      completed.push(tool);
      stackInstall.update((s) => ({ ...s, completed: [...completed] }));
      return "ok";
    };

    let cancelled = false;
    if (needDevcouncil) {
      const label =
        preset === "analysis"
          ? "Installing DevCouncil Analysis suite (DevMap, dcstore, dcverify, dcgrep, dcredact)…"
          : "Installing DevMap…";
      const result = await installOne("devmap", label, preset);
      if (result === "cancelled") {
        cancelled = true;
      }
    } else {
      stackInstall.update((s) => ({ ...s, currentLabel: "Verifying DevMap…" }));
      await runVerify("devmap");
      completed.push("devmap");
      stackInstall.update((s) => ({ ...s, completed: [...completed] }));
    }

    if (needManvi && !cancelled) {
      await installOne("manvi", "Installing Manvi (manvi)…");
    } else if (!needManvi && !cancelled) {
      stackInstall.update((s) => ({ ...s, currentLabel: "Verifying Manvi (manvi)…" }));
      await runVerify("manvi");
      completed.push("manvi");
      stackInstall.update((s) => ({ ...s, completed: [...completed] }));
    }

    await coordinateWizardLoad({ domains: ["status", "suite"] });
    return failures.length === 0;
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

/** Looks for the ordinary programs Waylode can use. Called when the person opens the list. */
export async function loadRuntimeDeps(): Promise<void> {
  if (get(runtimeDepsLoading)) return;
  runtimeDepsLoading.set(true);
  runtimeDepsError.set(null);
  try {
    runtimeDeps.set(await getRuntimeDeps());
  } catch (e) {
    runtimeDepsError.set(describeError(e, "setup"));
  } finally {
    runtimeDepsLoading.set(false);
  }
}

/** Installs one of them. The backend asks first, in a dialog the system draws. */
export async function runRuntimeInstall(dep: RuntimeDepId): Promise<void> {
  if (get(runtimeInstall).active || get(installing) || get(stackInstall).active) return;
  runtimeInstall.set({ ...NO_RUNTIME_INSTALL, dep, active: true });
  await ensureProgressListener().catch(() => {});
  try {
    const outcome = await runRuntimeDepInstall(dep);
    runtimeDeps.update((report) => withStatus(report, outcome.status));
    runtimeInstall.set({
      ...NO_RUNTIME_INSTALL,
      dep,
      message: outcome.reason,
      failed: outcome.result === "failed",
    });
  } catch (e) {
    runtimeInstall.set({ ...NO_RUNTIME_INSTALL, dep, message: describeError(e, "setup"), failed: true });
  }
}

export async function cancelRuntimeInstall(): Promise<void> {
  try {
    await cancelRuntimeDepInstall();
  } catch (e) {
    runtimeInstall.update((state) => ({
      ...state,
      message: `Couldn't cancel the install. ${formatError(e)}`,
      failed: true,
    }));
  }
}

export async function dismissFirstRun(): Promise<boolean> {
  actionError.set(null);
  const base = (await savedToolConfig()) ?? get(config)?.config ?? null;
  const current = base ?? {
    version: 1,
    devmap: {},
    manvi: {},
    onboarding: { skipped_tools: [], dismissed: false },
  };
  try {
    const next = await saveToolConfig({
      ...current,
      onboarding: {
        ...current.onboarding,
        dismissed: true,
        skipped_tools: current.onboarding.skipped_tools ?? [],
      },
    }, base);
    config.set(next);
    return true;
  } catch (e) {
    actionError.set(formatError(e));
    return false;
  }
}

/**
 * Records that setup finished. Throws when it could not: an unreadable saved
 * configuration used to return quietly, so the wizard closed having recorded
 * nothing and the first-run card came back on the next launch.
 */
export async function markOnboardingComplete() {
  const current = (await savedToolConfig()) ?? get(config)?.config;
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
  }, current);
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

/**
 * Evaluates verification across multiple tools (e.g. after Quick Install).
 * Fails if any checked tool failed verification, passes only when every
 * checked tool has a passing report, and returns skipped otherwise.
 */
export function setupStackOutcome(
  reports: Record<ExternalTool, VerifyReport | null>,
  tools: ExternalTool[],
): "passed" | "failed" | "skipped" {
  if (tools.length === 0) return "skipped";
  let allPassed = true;
  for (const tool of tools) {
    const result = setupOutcome(reports[tool] ?? null, tool);
    if (result === "failed") return "failed";
    if (result !== "passed") allPassed = false;
  }
  return allPassed ? "passed" : "skipped";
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
    const report = await verifyTool(tool);
    verifyByTool.update((current) => ({ ...current, [tool]: report }));
  } catch (e) {
    verifyByTool.update((current) => ({ ...current, [tool]: null }));
    actionError.set(`Verify couldn't run: ${formatError(e)}`);
  } finally {
    verifying.set(false);
  }
}

/** Clones a tool's source; always answers a line the wizard can show. */
export async function cloneSource(tool: ExternalTool, parentDir: string): Promise<string> {
  try {
    const result = await cloneToolSource(tool, parentDir);
    if (result.ok) {
      const w = get(wizard);
      const refreshDomains: WizardLoadDomain[] =
        w.open && w.tool === tool ? ["status", "config", "ladder"] : ["status", "config"];
      await coordinateWizardLoad({ domains: refreshDomains, tool });
      return `Cloned to ${result.path}`;
    }
    return result.reason ?? "Clone failed";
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
