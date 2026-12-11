import { derived, type Readable } from "svelte/store";
import { interfaceStore } from "../stores/interfaceStore";
import { onboardingStore } from "./onboardingStore";
import { productTour } from "./productTour";

/**
 * Surfaces that share `LAYERS.TOUR` (or supersede it while open).
 * Precedence: `SetupWizard` > `ProductTour` > `$showFirstRunCard` > `CoachMark`.
 */
export type TourLayerOwner = "wizard" | "tour" | "first-run-card" | "coach-mark" | null;

export const DEFAULT_COACH_MARK_ID = "coach-palette";

export interface TourLayerInputs {
  wizardOpen: boolean;
  tourOpen: boolean;
  showFirstRunCard: boolean;
  coachMarkSeen: boolean;
}

/**
 * Resolves which single onboarding surface may own `LAYERS.TOUR` right now so
 * competing cards never stack in opposite corners on first run.
 */
export function resolveTourLayerOwner(inputs: TourLayerInputs): TourLayerOwner {
  if (inputs.wizardOpen) return "wizard";
  if (inputs.tourOpen) return "tour";
  if (inputs.showFirstRunCard) return "first-run-card";
  if (!inputs.coachMarkSeen) return "coach-mark";
  return null;
}

/**
 * Factory for testing `activeTourLayerOwner` against isolated stores.
 */
export function createActiveTourLayerOwner(
  stores: {
    wizard: Readable<{ open: boolean }>;
    tour: Readable<{ open: boolean }>;
    showFirstRunCard: Readable<boolean>;
    interfacePrefs: Readable<{ seenCoachMarks?: Record<string, boolean> }>;
  },
  coachMarkId: string = DEFAULT_COACH_MARK_ID,
): Readable<TourLayerOwner> {
  return derived(
    [stores.wizard, stores.tour, stores.showFirstRunCard, stores.interfacePrefs],
    ([$wizard, $tour, $showFirstRunCard, $interfacePrefs]) =>
      resolveTourLayerOwner({
        wizardOpen: Boolean($wizard.open),
        tourOpen: Boolean($tour.open),
        showFirstRunCard: Boolean($showFirstRunCard),
        coachMarkSeen: Boolean($interfacePrefs.seenCoachMarks?.[coachMarkId]),
      }),
  );
}

/**
 * App-wide derived owner of `LAYERS.TOUR`.
 */
export const activeTourLayerOwner = createActiveTourLayerOwner({
  wizard: onboardingStore.wizard,
  tour: productTour,
  showFirstRunCard: onboardingStore.showFirstRunCard,
  interfacePrefs: interfaceStore,
});
