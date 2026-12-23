// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Single canonical coordinator for onboarding overlay visibility.
 *
 * Enforces strict mutual exclusion across the four onboarding surfaces so at
 * most one surface renders at a time and zero `LAYERS.TOUR` overlays remain
 * mounted behind `SetupWizard`'s scrim:
 *
 *   1. `setup-wizard`   (`onboardingStore.wizard.open`)
 *   2. `product-tour`   (`productTour.open`)
 *   3. `first-run-card` (`onboardingStore.showFirstRunCard`)
 *   4. `coach-mark`     (`!interfaceStore.seenCoachMarks[id]`)
 *   5. `none`
 *
 * Kept free of any `.svelte` imports so `ProductTour.svelte` and
 * `SetupWizard.svelte` stay lazy-loaded outside the main entry chunk.
 */
import { derived, type Readable } from "svelte/store";
import { onboardingStore, type SetupWizardState } from "./onboardingStore";
import { productTour, type ProductTourStore } from "./productTour";
import { interfaceStore, type InterfacePrefs } from "../stores/interfaceStore";

export type OnboardingSurface =
  | "setup-wizard"
  | "product-tour"
  | "first-run-card"
  | "coach-mark"
  | "none";

export const PRIMARY_COACH_MARK_ID = "coach-palette";

export interface OnboardingSurfaceInput {
  wizardOpen: boolean;
  tourOpen: boolean;
  firstRunCardEligible: boolean;
  coachMarkEligible: boolean;
}

/**
 * Resolves the single onboarding surface permitted to render for a given
 * snapshot of overlay states, following strict priority order.
 */
export function resolveOnboardingSurface(input: OnboardingSurfaceInput): OnboardingSurface {
  if (input.wizardOpen) return "setup-wizard";
  if (input.tourOpen) return "product-tour";
  if (input.firstRunCardEligible) return "first-run-card";
  if (input.coachMarkEligible) return "coach-mark";
  return "none";
}

export interface OnboardingCoordinatorDeps {
  wizard: Readable<Pick<SetupWizardState, "open">>;
  tour: Readable<{ open: boolean }>;
  showFirstRunCard: Readable<boolean>;
  interfaceState: Readable<Pick<InterfacePrefs, "seenCoachMarks">>;
  coachMarkId?: string;
}

/**
 * Builds a derived store emitting the single active `OnboardingSurface` for
 * the supplied stores. Used by the app singleton and by isolated tests/harnesses.
 */
export function createOnboardingCoordinator(
  deps: OnboardingCoordinatorDeps,
): Readable<OnboardingSurface> {
  const coachMarkId = deps.coachMarkId ?? PRIMARY_COACH_MARK_ID;
  return derived(
    [deps.wizard, deps.tour, deps.showFirstRunCard, deps.interfaceState],
    ([$wizard, $tour, $showFirstRunCard, $interfaceState]) =>
      resolveOnboardingSurface({
        wizardOpen: $wizard.open,
        tourOpen: $tour.open,
        firstRunCardEligible: $showFirstRunCard,
        coachMarkEligible: !Boolean($interfaceState.seenCoachMarks?.[coachMarkId]),
      }),
  );
}

/** Canonical app-wide store for the active onboarding surface. */
export const activeOnboardingSurface: Readable<OnboardingSurface> = createOnboardingCoordinator({
  wizard: onboardingStore.wizard,
  tour: productTour,
  showFirstRunCard: onboardingStore.showFirstRunCard,
  interfaceState: interfaceStore,
  coachMarkId: PRIMARY_COACH_MARK_ID,
});

/**
 * Returns the coordinator store for `ProductTourGate.svelte`.
 *
 * Production uses the singleton `productTour` (and therefore reads
 * `activeOnboardingSurface` directly); harnesses that inject a fixture tour
 * store still route through the same priority rules.
 */
export function surfaceForProductTour(tour: ProductTourStore): Readable<OnboardingSurface> {
  if (tour === productTour) return activeOnboardingSurface;
  return createOnboardingCoordinator({
    wizard: onboardingStore.wizard,
    tour,
    showFirstRunCard: onboardingStore.showFirstRunCard,
    interfaceState: interfaceStore,
    coachMarkId: PRIMARY_COACH_MARK_ID,
  });
}

/**
 * Returns the coordinator store for a `CoachMark` instance.
 *
 * The primary `"coach-palette"` mark reads `activeOnboardingSurface` directly;
 * any other coach mark ID evaluates against the same higher-priority gates
 * (`setup-wizard`, `product-tour`, `first-run-card`) plus its own `seenCoachMarks` entry.
 */
export function surfaceForCoachMark(id: string): Readable<OnboardingSurface> {
  if (id === PRIMARY_COACH_MARK_ID) return activeOnboardingSurface;
  return createOnboardingCoordinator({
    wizard: onboardingStore.wizard,
    tour: productTour,
    showFirstRunCard: onboardingStore.showFirstRunCard,
    interfaceState: interfaceStore,
    coachMarkId: id,
  });
}
