/**
 * Single-slot coordinator for `LAYERS.TOUR` onboarding overlays.
 *
 * Enforces mutual suppression across SetupWizard, ProductTour (quickstart and
 * extended walkthrough), and CoachMark with strict priority:
 *   setupWizard > productTour > coachMark
 *
 * At most one onboarding overlay surface owns the slot at any instant.
 */
import { derived, type Readable } from "svelte/store";
import { interfaceStore, type InterfacePrefs } from "../stores/interfaceStore";
import { onboardingStore, type SetupWizardState } from "./onboardingStore";
import { productTour, type ProductTourState } from "./productTour";

export type OnboardingOverlaySlot = "setupWizard" | "productTour" | "coachMark" | null;

/** Coach mark id covered by Quickstart Step 3 (Command palette). */
export const PALETTE_COACH_MARK_ID = "coach-palette";

export interface OnboardingCoordinatorState {
  /** Which overlay currently owns the single onboarding slot, if any. */
  readonly activeSlot: OnboardingOverlaySlot;
}

export interface OnboardingCoordinatorDeps {
  readonly wizard: Readable<Pick<SetupWizardState, "open">>;
  readonly tour: Readable<Pick<ProductTourState, "open">>;
  readonly interfacePrefs: Readable<Pick<InterfacePrefs, "seenCoachMarks">>;
}

/**
 * Pure priority rule for the single `LAYERS.TOUR` onboarding slot:
 * `setupWizard > productTour > coachMark`.
 */
export function resolveOnboardingOverlaySlot(
  wizardOpen: boolean,
  tourOpen: boolean,
  seenCoachMarks: Record<string, boolean> | undefined,
): OnboardingOverlaySlot {
  if (wizardOpen) return "setupWizard";
  if (tourOpen) return "productTour";
  if (!seenCoachMarks?.[PALETTE_COACH_MARK_ID]) return "coachMark";
  return null;
}

/**
 * True when a specific coach mark may render: no higher-priority onboarding
 * overlay (`setupWizard` or `productTour`) is active, and this mark has not
 * already been seen or suppressed.
 */
export function canShowCoachMark(
  activeSlot: OnboardingOverlaySlot,
  seenCoachMarks: Record<string, boolean> | undefined,
  id: string,
): boolean {
  if (activeSlot === "setupWizard" || activeSlot === "productTour") return false;
  return !seenCoachMarks?.[id];
}

export function createOnboardingCoordinator(
  deps: OnboardingCoordinatorDeps,
): Readable<OnboardingCoordinatorState> {
  return derived(
    [deps.wizard, deps.tour, deps.interfacePrefs],
    ([$wizard, $tour, $interfacePrefs]) => ({
      activeSlot: resolveOnboardingOverlaySlot(
        $wizard.open,
        $tour.open,
        $interfacePrefs.seenCoachMarks,
      ),
    }),
  );
}

export const onboardingCoordinator = createOnboardingCoordinator({
  wizard: onboardingStore.wizard,
  tour: productTour,
  interfacePrefs: interfaceStore,
});
