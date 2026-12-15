import { readFileSync } from "node:fs";
import { afterEach, describe, expect, it } from "vitest";
import { get, writable } from "svelte/store";
import { render } from "svelte/server";
import {
  COACH_PALETTE_ID,
  activeOnboardingSurface,
  createOnboardingCoordinator,
  selectActiveOnboardingSurface,
} from "./onboardingCoordinator";
import CoachMark from "../components/CoachMark.svelte";
import ProductTourGate from "../components/onboarding/ProductTourGate.svelte";
import SetupWizard from "../components/onboarding/SetupWizard.svelte";
import { createProductTour } from "./productTour";
import { onboardingStore } from "./onboardingStore";
import { interfaceStore } from "../stores/interfaceStore";

function memoryStorage() {
  const map = new Map<string, string>();
  return {
    getItem: (k: string) => map.get(k) ?? null,
    setItem: (k: string, v: string) => {
      map.set(k, v);
    },
  };
}

afterEach(() => {
  onboardingStore.wizard.set({
    open: false,
    tool: "devmap",
    step: "explain",
    focusToolOnly: false,
    preset: "devmap",
  });
  onboardingStore.status.set(null);
  onboardingStore.config.set(null);
  interfaceStore.reset();
});

describe("onboardingCoordinator", () => {
  it("enforces strict priority order and reveals the next eligible surface as each is dismissed", () => {
    const setupWizardOpen = writable(true);
    const productTourOpen = writable(true);
    const firstRunCardEligible = writable(true);
    const coachMarkEligible = writable(true);

    const active = createOnboardingCoordinator({
      setupWizardOpen,
      productTourOpen,
      firstRunCardEligible,
      coachMarkEligible,
    });

    // Fresh state with all 4 eligible: only SetupWizard is active.
    expect(get(active)).toBe("setup-wizard");

    // Dismiss SetupWizard -> ProductTourGate becomes active.
    setupWizardOpen.set(false);
    expect(get(active)).toBe("product-tour");

    // Dismiss ProductTourGate -> showFirstRunCard becomes active.
    productTourOpen.set(false);
    expect(get(active)).toBe("first-run-card");

    // Dismiss showFirstRunCard -> CoachMark becomes active.
    firstRunCardEligible.set(false);
    expect(get(active)).toBe("coach-mark");

    // Dismiss CoachMark -> no onboarding surface active.
    coachMarkEligible.set(false);
    expect(get(active)).toBeNull();
  });

  it("renders at most one of the four onboarding surfaces at any point in fresh state", () => {
    const tour = createProductTour(memoryStorage);
    tour.initialize();
    expect(get(tour).open).toBe(true);

    onboardingStore.wizard.set({
      open: true,
      tool: "devmap",
      step: "explain",
      focusToolOnly: false,
      preset: "devmap",
    });

    const visibleSurfaces = (active: ReturnType<typeof selectActiveOnboardingSurface>) => {
      const wizardHtml = active === "setup-wizard" ? render(SetupWizard).body : "";
      const tourHtml = render(ProductTourGate, {
        props: {
          tour,
          suppressed: active !== "product-tour",
          onOpenRepository: () => {},
          onSettings: () => {},
          onTools: () => {},
          onTasks: () => {},
          onView: () => {},
          onFleet: () => {},
          onAgents: () => {},
          onToggleTerminal: () => {},
          onPalette: () => {},
          onShortcuts: () => {},
          onPermissions: () => {},
          onAgentSettings: () => {},
          repositoryPath: null,
          activeView: "work",
          repositoryVisible: true,
          tasksOpen: false,
          settingsOpen: false,
          fleetOpen: false,
          agentsOpen: false,
          terminalOpen: false,
        },
      }).body;
      const firstRunVisible = active === "first-run-card";
      const coachHtml = render(CoachMark, {
        props: {
          id: COACH_PALETTE_ID,
          title: "Command palette",
          description: "Press ⌘K anytime",
          shortcut: "⌘K",
          suppressed: active !== "coach-mark",
        },
      }).body;

      const tourContent = tourHtml.replace(/<!--[\s\S]*?-->/g, "").trim();
      return {
        setupWizard: wizardHtml.includes('role="dialog"'),
        productTour: tourContent.length > 0,
        firstRunCard: firstRunVisible,
        coachMark: coachHtml.includes('role="tooltip"'),
      };
    };

    // 1. SetupWizard active -> only SetupWizard visible
    const step1 = visibleSurfaces("setup-wizard");
    expect(step1.setupWizard).toBe(true);
    expect(step1.productTour).toBe(false);
    expect(step1.firstRunCard).toBe(false);
    expect(step1.coachMark).toBe(false);

    // 2. ProductTour active -> CoachMark and FirstRunCard suppressed
    const step2 = visibleSurfaces("product-tour");
    expect(step2.setupWizard).toBe(false);
    expect(step2.firstRunCard).toBe(false);
    expect(step2.coachMark).toBe(false);

    // 3. FirstRunCard active -> others suppressed
    const step3 = visibleSurfaces("first-run-card");
    expect(step3.setupWizard).toBe(false);
    expect(step3.productTour).toBe(false);
    expect(step3.firstRunCard).toBe(true);
    expect(step3.coachMark).toBe(false);

    // 4. CoachMark active -> only CoachMark visible
    const step4 = visibleSurfaces("coach-mark");
    expect(step4.setupWizard).toBe(false);
    expect(step4.productTour).toBe(false);
    expect(step4.firstRunCard).toBe(false);
    expect(step4.coachMark).toBe(true);

    // Dismissing coach mark suppresses it permanently.
    interfaceStore.dismissCoachMark(COACH_PALETTE_ID);
    const step5 = visibleSurfaces("coach-mark");
    expect(step5.coachMark).toBe(false);
  });

  it("exposes the singleton activeOnboardingSurface and App.svelte wires all four surfaces to it", () => {
    expect(get(activeOnboardingSurface)).not.toBeUndefined();
    const appSource = readFileSync(new URL("../../App.svelte", import.meta.url), "utf8");
    expect(appSource).toContain('suppressed={$activeOnboardingSurface !== "coach-mark"}');
    expect(appSource).toContain('{#if $activeOnboardingSurface === "first-run-card"}');
    expect(appSource).toContain('suppressed={$activeOnboardingSurface !== "product-tour"}');
    expect(appSource).toContain('{#if setupWizardMounted && $activeOnboardingSurface === "setup-wizard"}');
  });
});
