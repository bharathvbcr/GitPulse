// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { get, writable } from "svelte/store";
import { render } from "svelte/server";
import {
  activeOnboardingSurface,
  createOnboardingCoordinator,
  PRIMARY_COACH_MARK_ID,
  resolveOnboardingSurface,
  type OnboardingSurface,
} from "./onboardingCoordinator";
import { createProductTour, productTour, TOUR_STEPS } from "./productTour";
import {
  closeSetupWizard,
  dismissFirstRun,
  onboardingStore,
  openSetupWizard,
} from "./onboardingStore";
import { interfaceStore } from "../stores/interfaceStore";
import { resetHostPlatformForTests } from "../stores/platformStore";
import CoachMark from "../components/CoachMark.svelte";
import type { ToolConfigView, ToolsStatus } from "./externalTools";

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn().mockResolvedValue(() => {}),
}));

const { saveToolConfigMock } = vi.hoisted(() => ({
  saveToolConfigMock: vi.fn(),
}));

vi.mock("./externalTools", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./externalTools")>();
  return {
    ...actual,
    refreshToolCapability: vi.fn().mockResolvedValue(undefined),
    getExternalToolsStatus: vi.fn().mockResolvedValue(null),
    getToolConfig: vi.fn().mockResolvedValue(null),
    getToolLadder: vi.fn().mockResolvedValue({ tool: "devmap", rungs: [] }),
    getToolPreflight: vi.fn().mockResolvedValue({ tool: "devmap", ok: true, requirements: [] }),
    saveToolConfig: (...args: unknown[]) => saveToolConfigMock(...args),
  };
});

vi.mock("../codeintel/client", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../codeintel/client")>();
  return {
    ...actual,
    getDevcouncilSuite: vi.fn().mockResolvedValue(null),
  };
});

const here = dirname(fileURLToPath(import.meta.url));
const readSrc = (rel: string) => readFileSync(join(here, "..", "..", rel), "utf8");

function missingToolsStatus(): ToolsStatus {
  const missing = {
    installed: false,
    binary: null,
    version: null,
    lookup: null,
    install_ready: true,
    analysis_install_ready: false,
    source_checkout: null,
  };
  return {
    devmap: { ...missing },
    manvi: { ...missing },
  } as unknown as ToolsStatus;
}

function cleanToolConfig(): ToolConfigView {
  return {
    path: "/tmp/tools.toml",
    config: {
      version: 1,
      devmap: {},
      manvi: {},
      onboarding: { skipped_tools: [], dismissed: false },
    },
  } as unknown as ToolConfigView;
}

function renderPaletteCoachMark(): string {
  resetHostPlatformForTests({
    os: "macos",
    dock_hiding: true,
    browser_sessions: true,
    native_material: false,
    liquid_glass: false,
    high_refresh: false,
  });
  return render(CoachMark, {
    props: {
      id: PRIMARY_COACH_MARK_ID,
      title: "Command palette",
      description: "Press ⌘K anytime to search files.",
      shortcut: "⌘K",
      class: "bottom-10 right-6",
    },
  }).body;
}

describe("onboarding overlay coordinator", () => {
  beforeEach(() => {
    saveToolConfigMock.mockReset();
    closeSetupWizard();
    productTour.closeForSession();
    onboardingStore.status.set(null);
    onboardingStore.config.set(null);
    onboardingStore.actionError.set(null);
    interfaceStore.resetCoachMarks();
  });

  afterEach(() => {
    closeSetupWizard();
    productTour.closeForSession();
    onboardingStore.status.set(null);
    onboardingStore.config.set(null);
    onboardingStore.actionError.set(null);
    interfaceStore.resetCoachMarks();
    resetHostPlatformForTests();
  });

  it("enforces strict priority order: setup-wizard > product-tour > first-run-card > coach-mark > none", () => {
    const cases: Array<[Parameters<typeof resolveOnboardingSurface>[0], OnboardingSurface]> = [
      [{ wizardOpen: true, tourOpen: true, firstRunCardEligible: true, coachMarkEligible: true }, "setup-wizard"],
      [{ wizardOpen: true, tourOpen: false, firstRunCardEligible: false, coachMarkEligible: false }, "setup-wizard"],
      [{ wizardOpen: false, tourOpen: true, firstRunCardEligible: true, coachMarkEligible: true }, "product-tour"],
      [{ wizardOpen: false, tourOpen: false, firstRunCardEligible: true, coachMarkEligible: true }, "first-run-card"],
      [{ wizardOpen: false, tourOpen: false, firstRunCardEligible: false, coachMarkEligible: true }, "coach-mark"],
      [{ wizardOpen: false, tourOpen: false, firstRunCardEligible: false, coachMarkEligible: false }, "none"],
    ];
    for (const [input, expected] of cases) {
      expect(resolveOnboardingSurface(input)).toBe(expected);
    }
  });

  it("prevents the 3-overlay collision on clean first repository open and progresses one surface at a time", async () => {
    let savedTour: string | null = null;
    const storage = {
      getItem: () => savedTour,
      setItem: (_key: string, value: string) => {
        savedTour = value;
      },
    };
    const tour = createProductTour(() => storage);
    const wizard = writable({ open: false });
    const showFirstRunCard = writable(true);
    const interfaceState = writable<{ seenCoachMarks: Record<string, boolean> }>({
      seenCoachMarks: {},
    });

    const surface = createOnboardingCoordinator({
      wizard,
      tour,
      showFirstRunCard,
      interfaceState,
    });

    // Clean first launch: tour initializes open, tools are missing, coach mark is unseen.
    tour.initialize();
    expect(get(tour).open).toBe(true);
    expect(get(surface)).toBe("product-tour");

    // Opening SetupWizard from the tour yields to setup-wizard immediately.
    wizard.set({ open: true });
    expect(get(surface)).toBe("setup-wizard");

    // Closing SetupWizard returns control to the next eligible surface in priority order.
    wizard.set({ open: false });
    expect(get(surface)).toBe("product-tour");

    // Dismissing ProductTour reveals first-run-card next when tools are missing.
    expect(tour.dismiss()).toBe(true);
    expect(get(surface)).toBe("first-run-card");

    // Opening SetupWizard from first-run-card hides first-run-card behind the scrim.
    wizard.set({ open: true });
    expect(get(surface)).toBe("setup-wizard");
    wizard.set({ open: false });
    expect(get(surface)).toBe("first-run-card");

    // Dismissing first-run-card reveals coach-mark next when unseen.
    showFirstRunCard.set(false);
    expect(get(surface)).toBe("coach-mark");

    // Dismissing coach-mark clears all onboarding overlays.
    interfaceState.set({ seenCoachMarks: { [PRIMARY_COACH_MARK_ID]: true } });
    expect(get(surface)).toBe("none");
  });

  it("also advances to first-run-card after finishing ProductTour", () => {
    let savedTour: string | null = null;
    const storage = {
      getItem: () => savedTour,
      setItem: (_key: string, value: string) => {
        savedTour = value;
      },
    };
    const tour = createProductTour(() => storage);
    const wizard = writable({ open: false });
    const showFirstRunCard = writable(true);
    const interfaceState = writable<{ seenCoachMarks: Record<string, boolean> }>({
      seenCoachMarks: {},
    });
    const surface = createOnboardingCoordinator({
      wizard,
      tour,
      showFirstRunCard,
      interfaceState,
    });

    tour.initialize();
    for (let i = 1; i < TOUR_STEPS.length; i++) tour.next();
    expect(get(surface)).toBe("product-tour");
    expect(tour.finish()).toBe(true);
    expect(get(surface)).toBe("first-run-card");
  });

  it("unmounts CoachMark while ProductTour, first-run-card, or SetupWizard owns the active surface", () => {
    // 1. ProductTour active + tools missing + coach mark unseen -> CoachMark MUST NOT render.
    onboardingStore.status.set(missingToolsStatus());
    onboardingStore.config.set(cleanToolConfig());
    productTour.open();
    expect(get(activeOnboardingSurface)).toBe("product-tour");
    expect(renderPaletteCoachMark()).not.toContain('role="tooltip"');

    // 2. SetupWizard active -> CoachMark MUST NOT render behind the scrim.
    openSetupWizard("devmap", "explain");
    expect(get(activeOnboardingSurface)).toBe("setup-wizard");
    expect(renderPaletteCoachMark()).not.toContain('role="tooltip"');

    // 3. SetupWizard closed, ProductTour closed, first-run-card active -> CoachMark MUST NOT render.
    closeSetupWizard();
    productTour.closeForSession();
    expect(get(activeOnboardingSurface)).toBe("first-run-card");
    expect(renderPaletteCoachMark()).not.toContain('role="tooltip"');

    // 4. First-run card dismissed -> CoachMark now owns the active surface and renders.
    onboardingStore.config.set({
      ...cleanToolConfig(),
      config: {
        ...cleanToolConfig().config,
        onboarding: { skipped_tools: [], dismissed: true },
      },
    } as ToolConfigView);
    expect(get(activeOnboardingSurface)).toBe("coach-mark");
    expect(renderPaletteCoachMark()).toContain('role="tooltip"');

    // 5. CoachMark dismissed -> none active, CoachMark unmounts.
    interfaceStore.dismissCoachMark(PRIMARY_COACH_MARK_ID);
    expect(get(activeOnboardingSurface)).toBe("none");
    expect(renderPaletteCoachMark()).not.toContain('role="tooltip"');
  });

  it("fails closed without falling through when productTour.dismiss() fails to persist", () => {
    const tour = createProductTour(() => ({
      getItem: () => null,
      setItem: () => {
        throw new Error("quota exceeded");
      },
    }));
    const wizard = writable({ open: false });
    const showFirstRunCard = writable(true);
    const interfaceState = writable<{ seenCoachMarks: Record<string, boolean> }>({
      seenCoachMarks: {},
    });
    const surface = createOnboardingCoordinator({
      wizard,
      tour,
      showFirstRunCard,
      interfaceState,
    });

    tour.initialize();
    expect(get(surface)).toBe("product-tour");
    expect(tour.dismiss()).toBe(false);
    expect(get(tour).error).toContain("couldn't be saved");
    expect(get(surface)).toBe("product-tour");
  });

  it("fails closed without falling through when dismissFirstRun() fails to persist", async () => {
    onboardingStore.status.set(missingToolsStatus());
    onboardingStore.config.set(cleanToolConfig());
    saveToolConfigMock.mockRejectedValueOnce(new Error("disk full"));

    expect(get(activeOnboardingSurface)).toBe("first-run-card");
    await expect(dismissFirstRun()).resolves.toBe(false);
    expect(get(onboardingStore.actionError)).toContain("disk full");
    expect(get(activeOnboardingSurface)).toBe("first-run-card");
    expect(renderPaletteCoachMark()).not.toContain('role="tooltip"');
  });

  it("gates App.svelte, ProductTourGate.svelte, CoachMark.svelte, and ProductTour.svelte through the single coordinator", () => {
    const app = readSrc("App.svelte");
    const gate = readSrc("lib/components/onboarding/ProductTourGate.svelte");
    const coach = readSrc("lib/components/CoachMark.svelte");
    const tour = readSrc("lib/components/onboarding/ProductTour.svelte");
    const coordinator = readSrc("lib/tools/onboardingCoordinator.ts");

    // App.svelte gates the first-run card on activeOnboardingSurface while preserving preset picker & Connect agent.
    expect(app).toContain('activeOnboardingSurface');
    expect(app).toContain('{#if $activeOnboardingSurface === "first-run-card"}');
    expect(app).not.toContain("{#if $showFirstRunCard}");
    expect(app).toContain("loadWorkspacePresetPicker");
    expect(app).toContain('openSetupWizard("devmap", "connect")');

    // ProductTourGate.svelte gates lazy-loading ProductTour on the coordinator, keeping ProductTour.svelte lazy.
    expect(gate).toContain("surfaceForProductTour");
    expect(gate).toContain('{#if $activeSurface === "product-tour"}');
    expect(gate).not.toContain("{#if $tour.open}");

    // CoachMark.svelte gates rendering on the coordinator rather than reading peer flags ad hoc.
    expect(coach).toContain("surfaceForCoachMark");
    expect(coach).toContain('{#if $activeSurface === "coach-mark"}');
    expect(coach).not.toContain("{#if !isSeen}");

    // Mid-tour, tool setup must not defer the tour: the coordinator hides it behind the wizard and restores it.
    // Only the final step's button leaves the tour.
    const agentsSection = tour.slice(
      tour.indexOf('{:else if step === "agents-setup"}'),
      tour.indexOf('{:else if step === "permissions"}'),
    );
    expect(agentsSection).toContain('onclick={onTools}>Set up optional tools</button>');
    expect(agentsSection).toContain('onclick={onTools}>Advanced setup…</button>');
    expect(agentsSection).not.toContain("onclick={leaveForTools}");

    // Coordinator must never statically import ProductTour.svelte or SetupWizard.svelte.
    expect(coordinator).not.toMatch(/^\s*import\s+[^;]*ProductTour\.svelte/m);
    expect(coordinator).not.toMatch(/^\s*import\s+[^;]*SetupWizard\.svelte/m);
  });
});
