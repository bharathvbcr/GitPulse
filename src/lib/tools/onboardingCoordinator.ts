/**
 * Centralized onboarding surface coordinator.
 *
 * Enforces mutual exclusion across all onboarding surfaces (`quick-start`,
 * `product-tour`, `setup-wizard`, `coach-mark`), suppresses floating hints
 * whenever any toast notification is visible, and persists 3-step quick-start
 * progress in a single versioned preference key synchronized with
 * `onboardingStore`.
 */
import { derived, get, writable, type Readable } from "svelte/store";
import { productTour, type ProductTourStore } from "./productTour";
import {
  closeSetupWizard,
  dismissFirstRun,
  markOnboardingComplete,
  onboardingStore,
  openSetupWizard as openSetupWizardStore,
  type WizardStep,
} from "./onboardingStore";
import type { ExternalTool } from "./externalTools";
import { toastStore, type ToastItem } from "../stores/toastStore";

export type OnboardingSurface =
  | "quick-start"
  | "product-tour"
  | "setup-wizard"
  | "coach-mark"
  | null;

export const QUICK_START_STEPS = ["repository", "palette", "tools"] as const;
export type QuickStartStepId = (typeof QUICK_START_STEPS)[number];

export type QuickStartStatus = "active" | "dismissed" | "completed";

export interface QuickStartProgress {
  version: 1;
  status: QuickStartStatus;
  completedSteps: QuickStartStepId[];
}

export interface QuickStartState extends QuickStartProgress {
  open: boolean;
  error: string | null;
}

export const QUICK_START_STORAGE_KEY = "waylode.quick-start.v1";

type PreferenceStorage = Pick<Storage, "getItem" | "setItem">;

interface CoordinatorDeps {
  storage: () => PreferenceStorage;
  tour: ProductTourStore;
  wizard: typeof onboardingStore.wizard;
  config: typeof onboardingStore.config;
  toasts: Readable<ToastItem[]>;
  openWizard: (tool?: ExternalTool, step?: WizardStep) => void;
  closeWizard: () => void;
  syncDismissed: () => Promise<void>;
  syncCompleted: () => Promise<void>;
}

const VALID_STEPS = new Set<string>(QUICK_START_STEPS);

function defaultProgress(): QuickStartProgress {
  return { version: 1, status: "active", completedSteps: [] };
}

function parseQuickStartProgress(raw: string | null): QuickStartProgress {
  if (!raw) return defaultProgress();
  const parsed: unknown = JSON.parse(raw);
  if (
    typeof parsed !== "object" ||
    parsed === null ||
    !("version" in parsed) ||
    parsed.version !== 1 ||
    !("status" in parsed) ||
    (parsed.status !== "active" &&
      parsed.status !== "dismissed" &&
      parsed.status !== "completed")
  ) {
    return defaultProgress();
  }
  const rawSteps =
    "completedSteps" in parsed && Array.isArray(parsed.completedSteps)
      ? parsed.completedSteps
      : [];
  const completedSteps: QuickStartStepId[] = [];
  for (const step of rawSteps) {
    if (
      typeof step === "string" &&
      VALID_STEPS.has(step) &&
      !completedSteps.includes(step as QuickStartStepId)
    ) {
      completedSteps.push(step as QuickStartStepId);
    }
  }
  return {
    version: 1,
    status: parsed.status,
    completedSteps,
  };
}

export function createOnboardingCoordinator(deps: CoordinatorDeps) {
  let initialized = false;
  let quickStartState: QuickStartState = {
    ...defaultProgress(),
    open: false,
    error: null,
  };

  const quickStart = writable<QuickStartState>(quickStartState);
  const activeSurface = writable<OnboardingSurface>(null);

  const hasVisibleToasts = derived(deps.toasts, ($toasts) => $toasts.length > 0);
  const canShowCoachMark = derived(
    [activeSurface, hasVisibleToasts],
    ([$activeSurface, $hasToasts]) => $activeSurface === null && !$hasToasts,
  );

  function publishQuickStart(patch: Partial<QuickStartState>) {
    quickStartState = { ...quickStartState, ...patch };
    quickStart.set(quickStartState);
  }

  function saveProgress(progress: QuickStartProgress): boolean {
    try {
      deps.storage().setItem(QUICK_START_STORAGE_KEY, JSON.stringify(progress));
      publishQuickStart({ ...progress, error: null });
      return true;
    } catch {
      publishQuickStart({
        ...progress,
        error: "Quick Start preference couldn't be saved for future launches.",
      });
      return false;
    }
  }

  function hideQuickStart() {
    if (quickStartState.open) {
      publishQuickStart({ open: false });
    }
    if (get(activeSurface) === "quick-start") {
      activeSurface.set(null);
    }
  }

  // Reactive arbitration: any caller opening ProductTour (Settings, Help menu,
  // Command Palette, Welcome card, or QuickStartDrawer) automatically yields
  // QuickStartDrawer and closes SetupWizard so two surfaces never stack.
  const unsubTour = deps.tour.subscribe(($tour) => {
    if ($tour.open) {
      if (quickStartState.open) publishQuickStart({ open: false });
      if (get(deps.wizard).open) deps.closeWizard();
      if (get(activeSurface) !== "product-tour") activeSurface.set("product-tour");
    } else if (get(activeSurface) === "product-tour") {
      activeSurface.set(get(deps.wizard).open ? "setup-wizard" : null);
    }
  });

  // Reactive arbitration: any caller opening SetupWizard (Settings, MissingToolNotice,
  // RepoMapPanel, QuickStartDrawer, or menu) automatically yields QuickStartDrawer
  // and closes ProductTour so two surfaces never stack.
  const unsubWizard = deps.wizard.subscribe(($wizard) => {
    if ($wizard.open) {
      if (quickStartState.open) publishQuickStart({ open: false });
      if (get(deps.tour).open) deps.tour.closeForSession();
      if (get(activeSurface) !== "setup-wizard") activeSurface.set("setup-wizard");
    } else if (get(activeSurface) === "setup-wizard") {
      activeSurface.set(get(deps.tour).open ? "product-tour" : null);
    }
  });

  // Synchronize tool-config onboarding flags into quick-start state so returning
  // users who already dismissed or finished tool setup stay dismissed here too.
  const unsubConfig = deps.config.subscribe(($config) => {
    const onboarding = $config?.config.onboarding;
    if (!onboarding) return;
    if (onboarding.completed_at && quickStartState.status !== "completed") {
      saveProgress({
        version: 1,
        status: "completed",
        completedSteps: [...QUICK_START_STEPS],
      });
      hideQuickStart();
    } else if (onboarding.dismissed && quickStartState.status === "active") {
      saveProgress({
        version: 1,
        status: "dismissed",
        completedSteps: quickStartState.completedSteps,
      });
      hideQuickStart();
    }
  });

  return {
    activeSurface: { subscribe: activeSurface.subscribe },
    quickStart: { subscribe: quickStart.subscribe },
    hasVisibleToasts,
    canShowCoachMark,

    initialize(options?: { autoOpenQuickStart?: boolean }) {
      if (initialized) return;
      initialized = true;
      const autoOpen = options?.autoOpenQuickStart ?? true;

      let progress: QuickStartProgress;
      let loadError: string | null = null;
      try {
        progress = parseQuickStartProgress(deps.storage().getItem(QUICK_START_STORAGE_KEY));
      } catch {
        progress = defaultProgress();
        loadError = "Quick Start progress couldn't be loaded.";
      }

      // Honor onboardingStore config if already loaded before initialize().
      const onboarding = get(deps.config)?.config.onboarding;
      if (onboarding?.completed_at) {
        progress = { version: 1, status: "completed", completedSteps: [...QUICK_START_STEPS] };
      } else if (onboarding?.dismissed && progress.status === "active") {
        progress = { ...progress, status: "dismissed" };
      }

      const anotherSurfaceOpen = get(deps.tour).open || get(deps.wizard).open;
      const shouldOpen = autoOpen && progress.status === "active" && !anotherSurfaceOpen;

      publishQuickStart({ ...progress, open: shouldOpen, error: loadError });
      if (shouldOpen) {
        activeSurface.set("quick-start");
      } else if (get(deps.tour).open) {
        activeSurface.set("product-tour");
      } else if (get(deps.wizard).open) {
        activeSurface.set("setup-wizard");
      }
    },

    openQuickStart() {
      if (get(deps.tour).open) deps.tour.closeForSession();
      if (get(deps.wizard).open) deps.closeWizard();
      publishQuickStart({ open: true });
      activeSurface.set("quick-start");
    },

    dismissQuickStart() {
      saveProgress({
        version: 1,
        status: "dismissed",
        completedSteps: quickStartState.completedSteps,
      });
      hideQuickStart();
      void deps.syncDismissed().catch(() => {});
    },

    completeQuickStart() {
      saveProgress({
        version: 1,
        status: "completed",
        completedSteps: [...QUICK_START_STEPS],
      });
      hideQuickStart();
      void deps.syncCompleted().catch(() => {});
    },

    completeQuickStartStep(step: QuickStartStepId) {
      if (quickStartState.completedSteps.includes(step)) return;
      const completedSteps = [...quickStartState.completedSteps, step];
      const allDone = QUICK_START_STEPS.every((id) => completedSteps.includes(id));
      const status: QuickStartStatus = allDone ? "completed" : quickStartState.status;
      saveProgress({ version: 1, status, completedSteps });
      if (allDone) {
        hideQuickStart();
        void deps.syncCompleted().catch(() => {});
      }
    },

    openProductTour() {
      hideQuickStart();
      if (get(deps.wizard).open) deps.closeWizard();
      deps.tour.open();
      activeSurface.set("product-tour");
    },

    openSetupWizard(tool: ExternalTool = "devmap", step: WizardStep = "explain") {
      hideQuickStart();
      if (get(deps.tour).open) deps.tour.closeForSession();
      deps.openWizard(tool, step);
      activeSurface.set("setup-wizard");
    },

    dispose() {
      unsubTour();
      unsubWizard();
      unsubConfig();
    },

    resetForTests() {
      initialized = false;
      quickStartState = { ...defaultProgress(), open: false, error: null };
      quickStart.set(quickStartState);
      activeSurface.set(null);
    },
  };
}

export type OnboardingCoordinator = ReturnType<typeof createOnboardingCoordinator>;

export const onboardingCoordinator = createOnboardingCoordinator({
  storage: () => window.localStorage,
  tour: productTour,
  wizard: onboardingStore.wizard,
  config: onboardingStore.config,
  toasts: toastStore,
  openWizard: openSetupWizardStore,
  closeWizard: closeSetupWizard,
  syncDismissed: dismissFirstRun,
  syncCompleted: markOnboardingComplete,
});
