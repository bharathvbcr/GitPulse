import { describe, expect, it } from "vitest";
import { get, writable } from "svelte/store";
import {
  canShowCoachMark,
  createOnboardingCoordinator,
  PALETTE_COACH_MARK_ID,
  resolveOnboardingOverlaySlot,
} from "./onboardingCoordinator";

describe("onboardingCoordinator", () => {
  it("enforces setupWizard > productTour > coachMark priority", () => {
    const wizard = writable({ open: false });
    const tour = writable({ open: false });
    const interfacePrefs = writable<{ seenCoachMarks: Record<string, boolean> }>({
      seenCoachMarks: {},
    });

    const coordinator = createOnboardingCoordinator({ wizard, tour, interfacePrefs });

    // Only coachMark eligible when neither wizard nor tour is open.
    expect(get(coordinator).activeSlot).toBe("coachMark");

    // ProductTour suppresses coachMark.
    tour.set({ open: true });
    expect(get(coordinator).activeSlot).toBe("productTour");
    expect(canShowCoachMark(get(coordinator).activeSlot, {}, PALETTE_COACH_MARK_ID)).toBe(false);

    // SetupWizard suppresses both ProductTour and coachMark.
    wizard.set({ open: true });
    expect(get(coordinator).activeSlot).toBe("setupWizard");
    expect(canShowCoachMark(get(coordinator).activeSlot, {}, PALETTE_COACH_MARK_ID)).toBe(false);

    // Closing SetupWizard returns the slot to ProductTour while it is open.
    wizard.set({ open: false });
    expect(get(coordinator).activeSlot).toBe("productTour");

    // Closing ProductTour returns the slot to coachMark if unseen.
    tour.set({ open: false });
    expect(get(coordinator).activeSlot).toBe("coachMark");
    expect(canShowCoachMark(get(coordinator).activeSlot, {}, PALETTE_COACH_MARK_ID)).toBe(true);
  });

  it("hides an active CoachMark when SetupWizard opens and restores when it closes", () => {
    const wizard = writable({ open: false });
    const tour = writable({ open: false });
    const interfacePrefs = writable<{ seenCoachMarks: Record<string, boolean> }>({
      seenCoachMarks: {},
    });
    const coordinator = createOnboardingCoordinator({ wizard, tour, interfacePrefs });

    expect(canShowCoachMark(get(coordinator).activeSlot, get(interfacePrefs).seenCoachMarks, PALETTE_COACH_MARK_ID)).toBe(true);

    wizard.set({ open: true });
    expect(get(coordinator).activeSlot).toBe("setupWizard");
    expect(canShowCoachMark(get(coordinator).activeSlot, get(interfacePrefs).seenCoachMarks, PALETTE_COACH_MARK_ID)).toBe(false);

    wizard.set({ open: false });
    expect(get(coordinator).activeSlot).toBe("coachMark");
    expect(canShowCoachMark(get(coordinator).activeSlot, get(interfacePrefs).seenCoachMarks, PALETTE_COACH_MARK_ID)).toBe(true);
  });

  it("returns null once coach-palette is seen and no modal overlay is active", () => {
    const wizard = writable({ open: false });
    const tour = writable({ open: false });
    const interfacePrefs = writable<{ seenCoachMarks: Record<string, boolean> }>({
      seenCoachMarks: { [PALETTE_COACH_MARK_ID]: true },
    });
    const coordinator = createOnboardingCoordinator({ wizard, tour, interfacePrefs });

    expect(get(coordinator).activeSlot).toBe(null);
    expect(canShowCoachMark(get(coordinator).activeSlot, get(interfacePrefs).seenCoachMarks, PALETTE_COACH_MARK_ID)).toBe(false);
    // Unrelated unseen coach marks remain eligible when no overlay is active.
    expect(canShowCoachMark(get(coordinator).activeSlot, get(interfacePrefs).seenCoachMarks, "coach-other")).toBe(true);
  });

  it("resolves slot deterministically from raw flags", () => {
    expect(resolveOnboardingOverlaySlot(true, true, {})).toBe("setupWizard");
    expect(resolveOnboardingOverlaySlot(false, true, {})).toBe("productTour");
    expect(resolveOnboardingOverlaySlot(false, false, {})).toBe("coachMark");
    expect(resolveOnboardingOverlaySlot(false, false, { [PALETTE_COACH_MARK_ID]: true })).toBe(null);
  });
});
