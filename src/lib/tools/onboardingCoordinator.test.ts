import { describe, expect, it, vi } from "vitest";
import { get, writable } from "svelte/store";
import { createOnboardingCoordinator } from "./onboardingCoordinator";
import { createProductTour, TOUR_STEPS } from "./productTour";

function createTestCoordinator(initialSavedTour: string | null = null) {
  let saved = initialSavedTour;
  const storage = {
    getItem: () => saved,
    setItem: (_key: string, value: string) => {
      saved = value;
    },
  };
  const tour = createProductTour(() => storage);
  const wizard = writable({ open: false });
  const firstRunCard = writable(false);
  const interfacePrefs = writable<{ seenCoachMarks: Record<string, boolean> }>({
    seenCoachMarks: {},
  });
  const dismissCoachMark = vi.fn((id: string) => {
    interfacePrefs.update((prefs) => ({
      seenCoachMarks: { ...prefs.seenCoachMarks, [id]: true },
    }));
  });
  const resetCoachMarks = vi.fn(() => {
    interfacePrefs.set({ seenCoachMarks: {} });
  });
  const dismissToolFirstRun = vi.fn(async () => {
    firstRunCard.set(false);
  });
  const resetToolOnboarding = vi.fn(async () => {
    firstRunCard.set(true);
  });

  const coordinator = createOnboardingCoordinator({
    tour,
    wizard,
    firstRunCard,
    interfacePrefs,
    dismissCoachMark,
    resetCoachMarks,
    dismissToolFirstRun,
    resetToolOnboarding,
  });

  return {
    coordinator,
    tour,
    wizard,
    firstRunCard,
    interfacePrefs,
    dismissCoachMark,
    resetCoachMarks,
    dismissToolFirstRun,
    resetToolOnboarding,
    readSavedTour: () => saved,
  };
}

describe("onboardingCoordinator", () => {
  it("resolves active surfaces with deterministic priority: setup-wizard > product-tour > welcome > first-run-card > coach-mark", () => {
    const ctx = createTestCoordinator();
    ctx.tour.initialize({ autoOpenOnFirstLaunch: false });

    // Clean launch on gp-welcome: welcome wins, coach-mark and first-run-card stay hidden.
    ctx.coordinator.setWelcomeActive(true);
    ctx.firstRunCard.set(true);
    expect(get(ctx.coordinator).activeSurface).toBe("welcome");
    expect(get(ctx.coordinator).canShowFirstRunCard).toBe(false);
    expect(get(ctx.coordinator).canShowCoachMark).toBe(false);

    // Opening ProductTour takes priority over welcome, first-run-card, and coach-mark.
    ctx.tour.open();
    expect(get(ctx.coordinator).activeSurface).toBe("product-tour");
    expect(get(ctx.coordinator).canShowFirstRunCard).toBe(false);
    expect(get(ctx.coordinator).canShowCoachMark).toBe(false);

    // Opening SetupWizard takes priority over ProductTour.
    ctx.wizard.set({ open: true });
    expect(get(ctx.coordinator).activeSurface).toBe("setup-wizard");
    expect(get(ctx.coordinator).canShowFirstRunCard).toBe(false);
    expect(get(ctx.coordinator).canShowCoachMark).toBe(false);

    // Closing SetupWizard and ProductTour after opening a repository surfaces first-run-card alone.
    ctx.wizard.set({ open: false });
    ctx.tour.dismiss();
    ctx.coordinator.setWelcomeActive(false);
    expect(get(ctx.coordinator).activeSurface).toBe("first-run-card");
    expect(get(ctx.coordinator).canShowFirstRunCard).toBe(true);
    expect(get(ctx.coordinator).canShowCoachMark).toBe(false);

    // Dismissing first-run-card surfaces coach-mark alone.
    ctx.firstRunCard.set(false);
    expect(get(ctx.coordinator).activeSurface).toBe("coach-mark");
    expect(get(ctx.coordinator).canShowFirstRunCard).toBe(false);
    expect(get(ctx.coordinator).canShowCoachMark).toBe(true);

    // Dismissing coach-palette clears activeSurface.
    ctx.dismissCoachMark("coach-palette");
    expect(get(ctx.coordinator).activeSurface).toBeNull();
    expect(get(ctx.coordinator).canShowCoachMark).toBe(true);

    ctx.coordinator.destroy();
  });

  it("marks coach-palette as seen when reaching step 8 (tips) of ProductTour", () => {
    const ctx = createTestCoordinator();
    ctx.tour.initialize({ autoOpenOnFirstLaunch: false });
    ctx.tour.open();

    const tipsIndex = TOUR_STEPS.indexOf("tips");
    ctx.tour.goTo(tipsIndex - 1);
    expect(ctx.dismissCoachMark).not.toHaveBeenCalled();

    ctx.tour.goTo(tipsIndex);
    expect(ctx.dismissCoachMark).toHaveBeenCalledWith("coach-palette");
    expect(get(ctx.interfacePrefs).seenCoachMarks["coach-palette"]).toBe(true);

    ctx.coordinator.destroy();
  });

  it("marks coach-palette as seen when finishing ProductTour", () => {
    const ctx = createTestCoordinator();
    ctx.tour.initialize({ autoOpenOnFirstLaunch: false });
    ctx.tour.open();
    ctx.tour.goTo(TOUR_STEPS.length - 1);
    expect(ctx.dismissCoachMark).not.toHaveBeenCalled();

    expect(ctx.tour.finish()).toBe(true);
    expect(ctx.dismissCoachMark).toHaveBeenCalledWith("coach-palette");

    ctx.coordinator.destroy();
  });

  it("resets tour progress, coach marks, and tools.json onboarding state together", async () => {
    const ctx = createTestCoordinator();
    ctx.tour.initialize({ autoOpenOnFirstLaunch: false });
    ctx.tour.open();
    ctx.tour.goTo(TOUR_STEPS.length - 1);
    expect(ctx.tour.finish()).toBe(true);
    expect(get(ctx.interfacePrefs).seenCoachMarks["coach-palette"]).toBe(true);

    await ctx.coordinator.resetAllOnboarding();

    expect(get(ctx.tour).open).toBe(false);
    expect(get(ctx.tour).step).toBe(0);
    expect(get(ctx.tour).status).toBe("deferred");
    expect(JSON.parse(ctx.readSavedTour() ?? "{}")).toEqual({
      version: 1,
      step: 0,
      status: "deferred",
    });
    expect(ctx.resetCoachMarks).toHaveBeenCalledTimes(1);
    expect(get(ctx.interfacePrefs).seenCoachMarks).toEqual({});
    expect(ctx.resetToolOnboarding).toHaveBeenCalledTimes(1);
    expect(get(ctx.firstRunCard)).toBe(true);

    ctx.coordinator.destroy();
  });

  it("stops and rejects resetAllOnboarding when tour.reset() returns false", async () => {
    const ctx = createTestCoordinator();
    const brokenTour = {
      subscribe: ctx.tour.subscribe,
      reset: () => false,
    };
    const coordinator = createOnboardingCoordinator({
      tour: brokenTour,
      wizard: ctx.wizard,
      firstRunCard: ctx.firstRunCard,
      interfacePrefs: ctx.interfacePrefs,
      dismissCoachMark: ctx.dismissCoachMark,
      resetCoachMarks: ctx.resetCoachMarks,
      dismissToolFirstRun: ctx.dismissToolFirstRun,
      resetToolOnboarding: ctx.resetToolOnboarding,
    });

    await expect(coordinator.resetAllOnboarding()).rejects.toThrow(
      "Couldn't reset the guided walkthrough progress.",
    );
    expect(ctx.resetToolOnboarding).not.toHaveBeenCalled();
    expect(ctx.resetCoachMarks).not.toHaveBeenCalled();

    coordinator.destroy();
    ctx.coordinator.destroy();
  });

  it("propagates tool-config reset failures without clearing coach marks", async () => {
    const ctx = createTestCoordinator();
    ctx.resetToolOnboarding.mockRejectedValueOnce(new Error("tools.json locked"));

    await expect(ctx.coordinator.resetAllOnboarding()).rejects.toThrow("tools.json locked");
    expect(ctx.resetCoachMarks).not.toHaveBeenCalled();

    ctx.coordinator.destroy();
  });
});
