import { describe, expect, it, vi } from "vitest";
import { get, writable } from "svelte/store";
import { createProductTour } from "./productTour";
import {
  createOnboardingCoordinator,
  QUICK_START_STORAGE_KEY,
} from "./onboardingCoordinator";
import type { SetupWizardState } from "./onboardingStore";
import type { ToolConfigView } from "./externalTools";
import type { ToastItem } from "../stores/toastStore";

function makeFixture(options?: {
  savedQuickStart?: string | null;
  savedTour?: string | null;
  storageThrows?: boolean;
}) {
  const store = new Map<string, string>();
  if (options?.savedQuickStart != null) {
    store.set(QUICK_START_STORAGE_KEY, options.savedQuickStart);
  }
  let savedTour = options?.savedTour ?? null;

  const quickStartStorage = {
    getItem: (key: string) => {
      if (options?.storageThrows) throw new Error("storage denied");
      return store.get(key) ?? null;
    },
    setItem: (key: string, value: string) => {
      if (options?.storageThrows) throw new Error("storage quota");
      store.set(key, value);
    },
  };

  const tourStorage = {
    getItem: () => savedTour,
    setItem: (_key: string, value: string) => {
      savedTour = value;
    },
  };

  const tour = createProductTour(() => tourStorage);
  const wizard = writable<SetupWizardState>({
    open: false,
    tool: "devmap",
    step: "explain",
    focusToolOnly: false,
    preset: "devmap",
  });
  const config = writable<ToolConfigView | null>(null);
  const toasts = writable<ToastItem[]>([]);
  const syncDismissed = vi.fn(async () => {});
  const syncCompleted = vi.fn(async () => {});

  const coordinator = createOnboardingCoordinator({
    storage: () => quickStartStorage,
    tour,
    wizard,
    config,
    toasts,
    openWizard: (tool = "devmap", step = "explain") =>
      wizard.set({
        open: true,
        tool,
        step,
        focusToolOnly: false,
        preset: "devmap",
      }),
    closeWizard: () => wizard.update((w) => ({ ...w, open: false })),
    syncDismissed,
    syncCompleted,
  });

  return {
    coordinator,
    tour,
    wizard,
    config,
    toasts,
    store,
    syncDismissed,
    syncCompleted,
  };
}

describe("onboardingCoordinator", () => {
  it("opens quick-start on first launch without opening the 9-step tour", () => {
    const { coordinator, tour } = makeFixture();
    tour.initialize({ autoOpen: false });
    coordinator.initialize();

    expect(get(coordinator.activeSurface)).toBe("quick-start");
    expect(get(coordinator.quickStart).open).toBe(true);
    expect(get(tour).open).toBe(false);
    expect(get(coordinator.canShowCoachMark)).toBe(false);
    coordinator.dispose();
  });

  it("hides quick-start when ProductTour opens directly or via coordinator", () => {
    const { coordinator, tour } = makeFixture();
    tour.initialize({ autoOpen: false });
    coordinator.initialize();
    expect(get(coordinator.activeSurface)).toBe("quick-start");

    // Direct tour.open() (e.g. from SettingsModal replayWalkthrough)
    tour.open();
    expect(get(coordinator.activeSurface)).toBe("product-tour");
    expect(get(coordinator.quickStart).open).toBe(false);
    expect(get(tour).open).toBe(true);
    expect(get(coordinator.canShowCoachMark)).toBe(false);

    // Closing the tour clears activeSurface and does not re-pop quick-start.
    tour.dismiss();
    expect(get(coordinator.activeSurface)).toBeNull();
    expect(get(coordinator.quickStart).open).toBe(false);
    expect(get(coordinator.canShowCoachMark)).toBe(true);
    coordinator.dispose();
  });

  it("hides quick-start and closes ProductTour when SetupWizard opens", () => {
    const { coordinator, tour, wizard } = makeFixture();
    tour.initialize({ autoOpen: false });
    coordinator.initialize();

    coordinator.openSetupWizard("devmap", "explain");
    expect(get(coordinator.activeSurface)).toBe("setup-wizard");
    expect(get(coordinator.quickStart).open).toBe(false);
    expect(get(wizard).open).toBe(true);

    // Switching from SetupWizard to ProductTour closes SetupWizard.
    coordinator.openProductTour();
    expect(get(coordinator.activeSurface)).toBe("product-tour");
    expect(get(wizard).open).toBe(false);
    expect(get(tour).open).toBe(true);

    // Opening SetupWizard while ProductTour is open closes ProductTour.
    coordinator.openSetupWizard("manvi", "connect");
    expect(get(coordinator.activeSurface)).toBe("setup-wizard");
    expect(get(tour).open).toBe(false);
    expect(get(wizard).open).toBe(true);
    coordinator.dispose();
  });

  it("suppresses floating CoachMark hints whenever any toast is visible", () => {
    const { coordinator, toasts } = makeFixture();
    coordinator.initialize({ autoOpenQuickStart: false });
    expect(get(coordinator.activeSurface)).toBeNull();
    expect(get(coordinator.canShowCoachMark)).toBe(true);

    toasts.set([
      {
        id: "t-1",
        kind: "error",
        message: "Crash report failed",
        createdAt: Date.now(),
      },
    ]);
    expect(get(coordinator.hasVisibleToasts)).toBe(true);
    expect(get(coordinator.canShowCoachMark)).toBe(false);

    toasts.set([]);
    expect(get(coordinator.hasVisibleToasts)).toBe(false);
    expect(get(coordinator.canShowCoachMark)).toBe(true);
    coordinator.dispose();
  });

  it("persists dismissal in versioned storage and syncs with onboardingStore", () => {
    const { coordinator, store, syncDismissed } = makeFixture();
    coordinator.initialize();
    expect(get(coordinator.quickStart).open).toBe(true);

    coordinator.dismissQuickStart();
    expect(get(coordinator.quickStart).open).toBe(false);
    expect(get(coordinator.quickStart).status).toBe("dismissed");
    expect(get(coordinator.activeSurface)).toBeNull();
    expect(syncDismissed).toHaveBeenCalledTimes(1);

    const saved = JSON.parse(store.get(QUICK_START_STORAGE_KEY) ?? "{}");
    expect(saved).toEqual({
      version: 1,
      status: "dismissed",
      completedSteps: [],
    });

    // Reloading with the same saved preference stays dismissed.
    const reloaded = makeFixture({
      savedQuickStart: store.get(QUICK_START_STORAGE_KEY),
    });
    reloaded.coordinator.initialize();
    expect(get(reloaded.coordinator.quickStart).open).toBe(false);
    expect(get(reloaded.coordinator.activeSurface)).toBeNull();
    reloaded.coordinator.dispose();
    coordinator.dispose();
  });

  it("auto-completes quick-start when all 3 steps finish and syncs completion", () => {
    const { coordinator, store, syncCompleted } = makeFixture();
    coordinator.initialize();

    coordinator.completeQuickStartStep("repository");
    expect(get(coordinator.quickStart).completedSteps).toEqual(["repository"]);
    expect(get(coordinator.quickStart).open).toBe(true);

    coordinator.completeQuickStartStep("palette");
    expect(get(coordinator.quickStart).completedSteps).toEqual([
      "repository",
      "palette",
    ]);

    coordinator.completeQuickStartStep("tools");
    expect(get(coordinator.quickStart).status).toBe("completed");
    expect(get(coordinator.quickStart).open).toBe(false);
    expect(get(coordinator.activeSurface)).toBeNull();
    expect(syncCompleted).toHaveBeenCalledTimes(1);
    expect(JSON.parse(store.get(QUICK_START_STORAGE_KEY) ?? "{}")).toEqual({
      version: 1,
      status: "completed",
      completedSteps: ["repository", "palette", "tools"],
    });
    coordinator.dispose();
  });

  it("synchronizes existing onboardingStore dismissed/completed config into quick-start", () => {
    const { coordinator, config } = makeFixture();
    coordinator.initialize();
    expect(get(coordinator.quickStart).open).toBe(true);

    config.set({
      path: "/tmp/tools.toml",
      stale: [],
      config: {
        version: 1,
        devmap: {},
        manvi: {},
        onboarding: {
          dismissed: true,
          skipped_tools: [],
        },
      },
    });

    expect(get(coordinator.quickStart).status).toBe("dismissed");
    expect(get(coordinator.quickStart).open).toBe(false);
    expect(get(coordinator.activeSurface)).toBeNull();
    coordinator.dispose();
  });

  it("recovers safely from corrupt or unavailable storage", () => {
    const corrupt = makeFixture({ savedQuickStart: '{"version":99}' });
    corrupt.coordinator.initialize();
    expect(get(corrupt.coordinator.quickStart).status).toBe("active");
    expect(get(corrupt.coordinator.quickStart).open).toBe(true);
    corrupt.coordinator.dispose();

    const denied = makeFixture({ storageThrows: true });
    denied.coordinator.initialize();
    expect(get(denied.coordinator.quickStart).open).toBe(true);
    expect(get(denied.coordinator.quickStart).error).toContain("couldn't be loaded");
    denied.coordinator.dismissQuickStart();
    expect(get(denied.coordinator.quickStart).open).toBe(false);
    denied.coordinator.dispose();
  });
});
