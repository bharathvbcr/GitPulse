/**
 * Single canonical onboarding coordinator store.
 *
 * Arbitrates overlay visibility across all four onboarding surfaces in strict
 * priority order so fresh launches display at most one onboarding surface at
 * any time:
 *
 *   1. SetupWizard       ("setup-wizard")
 *   2. ProductTourGate   ("product-tour")
 *   3. showFirstRunCard  ("first-run-card", with WorkspacePresetPicker)
 *   4. CoachMark         ("coach-mark")
 *
 * Dismissing or finishing the active surface automatically reveals the next
 * eligible surface in priority order.
 */
import { derived, type Readable } from "svelte/store";
import { onboardingStore } from "./onboardingStore";
import { productTour } from "./productTour";
import { interfaceStore } from "../stores/interfaceStore";

export type OnboardingSurface =
  | "setup-wizard"
  | "product-tour"
  | "first-run-card"
  | "coach-mark"
  | null;

export const COACH_PALETTE_ID = "coach-palette";

export interface OnboardingCoordinatorInputs {
  setupWizardOpen: Readable<boolean>;
  productTourOpen: Readable<boolean>;
  firstRunCardEligible: Readable<boolean>;
  coachMarkEligible: Readable<boolean>;
}

/**
 * Resolves the single active onboarding surface in priority order:
 * `SetupWizard` > `ProductTourGate` > `showFirstRunCard` > `CoachMark`.
 */
export function selectActiveOnboardingSurface(flags: {
  setupWizardOpen: boolean;
  productTourOpen: boolean;
  firstRunCardEligible: boolean;
  coachMarkEligible: boolean;
}): OnboardingSurface {
  if (flags.setupWizardOpen) return "setup-wizard";
  if (flags.productTourOpen) return "product-tour";
  if (flags.firstRunCardEligible) return "first-run-card";
  if (flags.coachMarkEligible) return "coach-mark";
  return null;
}

/** Creates an onboarding coordinator store from explicit input stores (for app & tests). */
export function createOnboardingCoordinator(
  inputs: OnboardingCoordinatorInputs,
): Readable<OnboardingSurface> {
  return derived(
    [
      inputs.setupWizardOpen,
      inputs.productTourOpen,
      inputs.firstRunCardEligible,
      inputs.coachMarkEligible,
    ],
    ([$setupWizardOpen, $productTourOpen, $firstRunCardEligible, $coachMarkEligible]) =>
      selectActiveOnboardingSurface({
        setupWizardOpen: $setupWizardOpen,
        productTourOpen: $productTourOpen,
        firstRunCardEligible: $firstRunCardEligible,
        coachMarkEligible: $coachMarkEligible,
      }),
  );
}

/** Canonical app-wide active onboarding surface. */
export const activeOnboardingSurface: Readable<OnboardingSurface> = createOnboardingCoordinator({
  setupWizardOpen: derived(onboardingStore.wizard, ($w) => $w.open),
  productTourOpen: derived(productTour, ($t) => $t.open),
  firstRunCardEligible: onboardingStore.showFirstRunCard,
  coachMarkEligible: derived(
    interfaceStore,
    ($prefs) => !Boolean($prefs.seenCoachMarks?.[COACH_PALETTE_ID]),
  ),
});
