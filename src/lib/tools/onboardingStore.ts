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
  type OnboardingStateConfig,
  type OnboardingTourStatus,
  type PreflightReport,
  type ToolConfigView,
  type ToolsStatus,
  type ToolInstallProgress,
  type VerifyReport,
} from "./externalTools";

import { getDevcouncilSuite } from "../codeintel/client";
import type { SuiteReport } from "../codeintel/types";
import type { DevcouncilPreset } from "./devcouncilInstall";
import { formatError } from "../ui/formatError";
import { describeError } from "../ui/copy/describeFailure";
import { isTauri } from "../platform";
import { interfaceStore } from "../stores/interfaceStore";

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

// Single in-flight/settled registration: concurrent callers share one
// listen() so a second open before the first await resolves cannot leak.
let progressListener: Promise<UnlistenFn> | null = null;
// Bumped on every ladder/preflight load so a reply for a tool the user has
// since switched away from is dropped instead of installed against.
let ladderTicket = 0;

const LEGACY_TOUR_STORAGE_KEY = "gitpulse.product-tour.v1";
const LEGACY_INTERFACE_PREFS_KEY = "gitpulse_interface_prefs";
const FALLBACK_ONBOARDING_KEY = "waylode.onboarding.fallback.v1";
const MAX_TOUR_STEP_INDEX = 8;

const DEFAULT_ONBOARDING: OnboardingStateConfig = {
  completed_at: null,
  skipped_tools: [],
  dismissed: false,
  tour_step: null,
  tour_status: null,
  seen_coach_marks: {},
};

const onboardingLoaded = writable<boolean>(false);
const fallbackOnboarding = writable<OnboardingStateConfig | null>(null);
const tourOpen = writable<boolean>(false);

type OnboardingSyncListener = (state: OnboardingStateConfig) => void;
const syncListeners = new Set<OnboardingSyncListener>();

function notifyOnboardingSync(state: OnboardingStateConfig) {
  for (const listener of syncListeners) listener(state);
}

/** Subscribes to authoritative onboarding state updates loaded from tools.json (or fallback). */
export function registerOnboardingSyncListener(listener: OnboardingSyncListener): () => void {
  syncListeners.add(listener);
  const current = get(config)?.config.onboarding ?? get(fallbackOnboarding);
  if (current && get(onboardingLoaded)) listener(current);
  return () => syncListeners.delete(listener);
}

export function setTourOpen(open: boolean): void {
  tourOpen.set(open);
}

function getBrowserStorage(): Storage | null {
  try {
    return typeof window !== "undefined" && window.localStorage ? window.localStorage : null;
  } catch {
    return null;
  }
}

function isValidTourStatus(value: unknown): value is OnboardingTourStatus {
  return value === "active" || value === "deferred" || value === "completed";
}

function sanitizeCoachMarksRecord(value: unknown): Record<string, boolean> {
  if (!value || typeof value !== "object" || Array.isArray(value)) return {};
  const out: Record<string, boolean> = {};
  for (const [k, v] of Object.entries(value as Record<string, unknown>)) {
    if (v === true) out[k] = true;
  }
  return out;
}

/**
 * Pure one-time merge of legacy `gitpulse.product-tour.v1` and
 * `gitpulse_interface_prefs.seenCoachMarks` into `OnboardingStateConfig` when
 * the unified fields are absent. Idempotent: existing values in `tools.json`
 * are never overwritten by `localStorage`.
 */
export function mergeLegacyOnboardingState(
  current: OnboardingStateConfig,
  storage: Pick<Storage, "getItem"> | null = getBrowserStorage(),
): { onboarding: OnboardingStateConfig; changed: boolean } {
  const existingSeen = sanitizeCoachMarksRecord(current.seen_coach_marks);
  const next: OnboardingStateConfig = {
    completed_at: current.completed_at ?? null,
    skipped_tools: Array.isArray(current.skipped_tools) ? [...current.skipped_tools] : [],
    dismissed: Boolean(current.dismissed),
    tour_step: typeof current.tour_step === "number" ? current.tour_step : null,
    tour_status: isValidTourStatus(current.tour_status) ? current.tour_status : null,
    seen_coach_marks: existingSeen,
  };
  let changed = false;

  if (!storage) return { onboarding: next, changed };

  if (next.tour_status == null && next.tour_step == null) {
    try {
      const rawTour = storage.getItem(LEGACY_TOUR_STORAGE_KEY);
      if (rawTour) {
        const parsed: unknown = JSON.parse(rawTour);
        if (
          parsed &&
          typeof parsed === "object" &&
          "version" in parsed &&
          parsed.version === 1 &&
          "step" in parsed &&
          typeof parsed.step === "number" &&
          Number.isInteger(parsed.step) &&
          parsed.step >= 0 &&
          parsed.step <= MAX_TOUR_STEP_INDEX &&
          "status" in parsed &&
          isValidTourStatus(parsed.status)
        ) {
          next.tour_step = parsed.step;
          next.tour_status = parsed.status;
          changed = true;
        }
      }
    } catch {
      // Ignore corrupt legacy localStorage data.
    }
  }

  if (Object.keys(existingSeen).length === 0) {
    try {
      const rawPrefs = storage.getItem(LEGACY_INTERFACE_PREFS_KEY);
      if (rawPrefs) {
        const parsed: unknown = JSON.parse(rawPrefs);
        if (parsed && typeof parsed === "object" && "seenCoachMarks" in parsed) {
          const legacySeen = sanitizeCoachMarksRecord(
            (parsed as { seenCoachMarks?: unknown }).seenCoachMarks,
          );
          if (Object.keys(legacySeen).length > 0) {
            next.seen_coach_marks = legacySeen;
            changed = true;
          }
        }
      }
    } catch {
      // Ignore corrupt legacy localStorage data.
    }
  }

  return { onboarding: next, changed };
}

function readFallbackOnboarding(storage: Pick<Storage, "getItem"> | null = getBrowserStorage()): OnboardingStateConfig {
  if (!storage) return { ...DEFAULT_ONBOARDING, skipped_tools: [], seen_coach_marks: {} };
  try {
    const raw = storage.getItem(FALLBACK_ONBOARDING_KEY);
    if (raw) {
      const parsed = JSON.parse(raw) as Partial<OnboardingStateConfig>;
      return {
        completed_at: typeof parsed.completed_at === "string" ? parsed.completed_at : null,
        skipped_tools: Array.isArray(parsed.skipped_tools)
          ? parsed.skipped_tools.filter((v): v is string => typeof v === "string")
          : [],
        dismissed: Boolean(parsed.dismissed),
        tour_step: typeof parsed.tour_step === "number" ? parsed.tour_step : null,
        tour_status: isValidTourStatus(parsed.tour_status) ? parsed.tour_status : null,
        seen_coach_marks: sanitizeCoachMarksRecord(parsed.seen_coach_marks),
      };
    }
  } catch {
    // Fall through to legacy merge.
  }
  return mergeLegacyOnboardingState(DEFAULT_ONBOARDING, storage).onboarding;
}

function writeFallbackOnboarding(
  state: OnboardingStateConfig,
  storage: Pick<Storage, "setItem"> | null = getBrowserStorage(),
): void {
  fallbackOnboarding.set(state);
  if (!storage) return;
  try {
    storage.setItem(FALLBACK_ONBOARDING_KEY, JSON.stringify(state));
  } catch {
    // Ignore storage quota errors in fallback mode.
  }
}

const onboarding = derived([config, fallbackOnboarding], ([$config, $fallback]): OnboardingStateConfig => {
  const source = $config?.config.onboarding ?? $fallback;
  if (!source) return DEFAULT_ONBOARDING;
  return {
    completed_at: source.completed_at ?? null,
    skipped_tools: source.skipped_tools ?? [],
    dismissed: Boolean(source.dismissed),
    tour_step: source.tour_step ?? null,
    tour_status: source.tour_status ?? null,
    seen_coach_marks: source.seen_coach_marks ?? {},
  };
});

const seenCoachMarks = derived(onboarding, ($onboarding) => $onboarding.seen_coach_marks ?? {});

/** True when the welcome screen "Get started" checklist should render. */
const showWelcomeChecklist = derived(
  [onboarding, onboardingLoaded],
  ([$onboarding, $loaded]) => {
    if (!$loaded && isTauri()) return false;
    if ($onboarding.dismissed) return false;
    if ($onboarding.completed_at) return false;
    return true;
  },
);

/**
 * Overlay coordinator for LAYERS.TOUR: CoachMark may only render when
 * onboarding state has hydrated (in Tauri) and neither SetupWizard nor
 * ProductTour is open.
 */
const canShowCoachMark = derived(
  [wizard, tourOpen, onboardingLoaded],
  ([$wizard, $tourOpen, $loaded]) => !$wizard.open && !$tourOpen && ($loaded || !isTauri()),
);

export const onboardingStore = {
  wizard,
  status,
  suite,
  stackInstall,
  config,
  onboarding,
  onboardingLoaded,
  seenCoachMarks,
  tourOpen,
  canShowCoachMark,
  showWelcomeChecklist,
  loadError,
  installing,
  lastOutcome,
  progressLine,
  preflight,
  ladder,
  verify,
  verifying,
  actionError,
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

let hydrationPromise: Promise<OnboardingStateConfig> | null = null;

/**
 * Loads unified onboarding state asynchronously from Rust `tools.json` without
 * blocking first paint, running a one-time idempotent migration of legacy
 * `localStorage` walkthrough and coach-mark state when the new fields are absent.
 * Falls back gracefully to `localStorage`/in-memory state in non-Tauri browsers.
 */
export function hydrateOnboarding(
  storage: Pick<Storage, "getItem" | "setItem"> | null = getBrowserStorage(),
): Promise<OnboardingStateConfig> {
  if (hydrationPromise) return hydrationPromise;
  hydrationPromise = (async () => {
    try {
      const view = await getToolConfig();
      const { onboarding: merged, changed } = mergeLegacyOnboardingState(
        view.config.onboarding,
        storage,
      );
      if (changed) {
        try {
          const saved = await saveToolConfig({
            ...view.config,
            onboarding: merged,
          });
          config.set(saved);
          onboardingLoaded.set(true);
          notifyOnboardingSync(saved.config.onboarding);
          return saved.config.onboarding;
        } catch {
          // If saving migration fails, still apply merged state in memory.
          config.set({ ...view, config: { ...view.config, onboarding: merged } });
          onboardingLoaded.set(true);
          notifyOnboardingSync(merged);
          return merged;
        }
      }
      config.set(view);
      onboardingLoaded.set(true);
      notifyOnboardingSync(view.config.onboarding);
      return view.config.onboarding;
    } catch {
      const fallback = readFallbackOnboarding(storage);
      fallbackOnboarding.set(fallback);
      onboardingLoaded.set(true);
      notifyOnboardingSync(fallback);
      return fallback;
    }
  })();
  return hydrationPromise;
}

/** Test seam: reset one-time hydration and fallback state. */
export function resetOnboardingHydrationForTests(): void {
  hydrationPromise = null;
  onboardingLoaded.set(false);
  fallbackOnboarding.set(null);
  tourOpen.set(false);
}

/**
 * Updates unified onboarding fields in Rust `tools.json` via `cmd_tool_config_save`,
 * falling back to `localStorage`/in-memory persistence when Tauri IPC is unavailable.
 */
export async function updateOnboardingState(
  patch: Partial<OnboardingStateConfig>,
): Promise<boolean> {
  const current = get(config)?.config ?? (await refreshToolConfig())?.config;
  if (current) {
    try {
      const nextOnboarding: OnboardingStateConfig = {
        ...current.onboarding,
        ...patch,
        skipped_tools: patch.skipped_tools ?? current.onboarding.skipped_tools ?? [],
        seen_coach_marks: patch.seen_coach_marks ?? current.onboarding.seen_coach_marks ?? {},
      };
      const next = await saveToolConfig({
        ...current,
        onboarding: nextOnboarding,
      });
      config.set(next);
      onboardingLoaded.set(true);
      return true;
    } catch {
      return false;
    }
  }
  if (!isTauri()) {
    const base = get(fallbackOnboarding) ?? readFallbackOnboarding();
    const nextOnboarding: OnboardingStateConfig = {
      ...base,
      ...patch,
      skipped_tools: patch.skipped_tools ?? base.skipped_tools ?? [],
      seen_coach_marks: patch.seen_coach_marks ?? base.seen_coach_marks ?? {},
    };
    writeFallbackOnboarding(nextOnboarding);
    onboardingLoaded.set(true);
    return true;
  }
  return false;
}

export function saveTourProgress(
  step: number,
  tourStatus: OnboardingTourStatus,
): Promise<boolean> {
  return updateOnboardingState({
    tour_step: step,
    tour_status: tourStatus,
  });
}

export async function dismissCoachMark(id: string): Promise<void> {
  const currentSeen = get(seenCoachMarks);
  const nextSeen = { ...currentSeen, [id]: true };
  interfaceStore.dismissCoachMark(id);
  await updateOnboardingState({ seen_coach_marks: nextSeen });
}

/**
 * Resets all onboarding state (walkthrough progress, seen coach marks, welcome
 * checklist dismissal, and setup completion) in `tools.json` in a single save,
 * and clears legacy `localStorage` keys so old state cannot re-migrate.
 */
export async function resetAllOnboarding(): Promise<boolean> {
  const resetState: OnboardingStateConfig = {
    completed_at: null,
    skipped_tools: [],
    dismissed: false,
    tour_step: null,
    tour_status: null,
    seen_coach_marks: {},
  };

  let saved = false;
  const current = get(config)?.config ?? (await refreshToolConfig())?.config;
  if (current) {
    try {
      const next = await saveToolConfig({
        ...current,
        onboarding: resetState,
      });
      config.set(next);
      onboardingLoaded.set(true);
      saved = true;
    } catch {
      return false;
    }
  } else if (!isTauri()) {
    writeFallbackOnboarding(resetState);
    onboardingLoaded.set(true);
    saved = true;
  }

  if (saved) {
    const storage = getBrowserStorage();
    try {
      storage?.removeItem(LEGACY_TOUR_STORAGE_KEY);
    } catch {
      // Ignore storage errors.
    }
    interfaceStore.resetCoachMarks();
    notifyOnboardingSync(resetState);
  }
  return saved;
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
      progressLine.set(event.payload.line);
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
