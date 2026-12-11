import { describe, expect, it } from "vitest";
import { get, writable } from "svelte/store";
import {
  createActiveTourLayerOwner,
  DEFAULT_COACH_MARK_ID,
  resolveTourLayerOwner,
} from "./tourLayer";

describe("resolveTourLayerOwner", () => {
  it("enforces SetupWizard > ProductTour > showFirstRunCard > CoachMark precedence", () => {
    expect(
      resolveTourLayerOwner({
        wizardOpen: true,
        tourOpen: true,
        showFirstRunCard: true,
        coachMarkSeen: false,
      }),
    ).toBe("wizard");

    expect(
      resolveTourLayerOwner({
        wizardOpen: false,
        tourOpen: true,
        showFirstRunCard: true,
        coachMarkSeen: false,
      }),
    ).toBe("tour");

    expect(
      resolveTourLayerOwner({
        wizardOpen: false,
        tourOpen: false,
        showFirstRunCard: true,
        coachMarkSeen: false,
      }),
    ).toBe("first-run-card");

    expect(
      resolveTourLayerOwner({
        wizardOpen: false,
        tourOpen: false,
        showFirstRunCard: false,
        coachMarkSeen: false,
      }),
    ).toBe("coach-mark");

    expect(
      resolveTourLayerOwner({
        wizardOpen: false,
        tourOpen: false,
        showFirstRunCard: false,
        coachMarkSeen: true,
      }),
    ).toBeNull();
  });
});

describe("createActiveTourLayerOwner", () => {
  it("reactively transitions ownership as each onboarding surface closes", () => {
    const wizard = writable({ open: true });
    const tour = writable({ open: true });
    const showFirstRunCard = writable(true);
    const interfacePrefs = writable<{ seenCoachMarks: Record<string, boolean> }>({
      seenCoachMarks: {},
    });

    const owner = createActiveTourLayerOwner({
      wizard,
      tour,
      showFirstRunCard,
      interfacePrefs,
    });

    expect(get(owner)).toBe("wizard");

    wizard.set({ open: false });
    expect(get(owner)).toBe("tour");

    tour.set({ open: false });
    expect(get(owner)).toBe("first-run-card");

    showFirstRunCard.set(false);
    expect(get(owner)).toBe("coach-mark");

    interfacePrefs.set({ seenCoachMarks: { [DEFAULT_COACH_MARK_ID]: true } });
    expect(get(owner)).toBeNull();
  });
});
