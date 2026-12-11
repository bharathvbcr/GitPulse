/**
 * Frontend coordinator for onboarding surfaces.
 *
 * Ensures at most one onboarding surface renders on `LAYERS.TOUR` at any time
 * with deterministic priority (`setup-wizard` > `product-tour` > `welcome` >
 * `first-run-card` > `coach-mark`), synchronizes cross-store milestones, and
 * provides a unified reset action for Settings.
 */
import { derived, get, writable, type Readable } from "svelte/store";
import { interfaceStore } from "../stores/interfaceStore";
import { dismissFirstRun, onboardingStore, resetToolOnboarding } from "./onboardingStore";
import { productTour, TOUR_STEPS, type ProductTourStore } from "./productTour";

export type OnboardingSurface =
  | "setup-wizard"
  | "product-tour"
  | "welcome"
  | "first-run-card"
  | "coach-mark";

export interface OnboardingCoordinatorState {
  activeSurface: OnboardingSurface | null;
  canShowFirstRunCard: boolean;
  canShowCoachMark: boolean;
  welcomeActive: boolean;
  setupWizardOpen: boolean;
  productTourOpen: boolean;
}

export interface OnboardingCoordinatorDeps {
  tour: Pick<ProductTourStore, "subscribe" | "reset">;
  wizard: Readable<{ open: boolean }>;
  firstRunCard: Readable<boolean>;
  interfacePrefs: Readable<{ seenCoachMarks: Record<string, boolean> }>;
  dismissCoachMark: (id: string) => void;
  resetCoachMarks: () => void;
  dismissToolFirstRun: () => Promise<void>;
  resetToolOnboarding: () => Promise<void>;
}

const PALETTE_COACH_MARK_ID = "coach-palette";
const TIPS_STEP_INDEX = TOUR_STEPS.indexOf("tips");

export function createOnboardingCoordinator(deps?: Partial<OnboardingCoordinatorDeps>) {
  const tour = deps?.tour ?? productTour;
  const wizard = deps?.wizard ?? onboardingStore.wizard;
  const firstRunCard = deps?.firstRunCard ?? onboardingStore.showFirstRunCard;
  const interfacePrefs = deps?.interfacePrefs ?? interfaceStore;
  const dismissCoachMark = deps?.dismissCoachMark ?? interfaceStore.dismissCoachMark;
  const resetCoachMarks = deps?.resetCoachMarks ?? interfaceStore.resetCoachMarks;
  const dismissToolFirstRun = deps?.dismissToolFirstRun ?? dismissFirstRun;
  const resetToolState = deps?.resetToolOnboarding ?? resetToolOnboarding;

  const welcomeActive = writable(false);

  function syncTourMilestone(tourState: { open: boolean; step: number; status: string }) {
    const reachedTips = tourState.open && tourState.step === TIPS_STEP_INDEX;
    const completed = tourState.status === "completed";
    if (!reachedTips && !completed) return;
    if (!get(interfacePrefs).seenCoachMarks?.[PALETTE_COACH_MARK_ID]) {
      dismissCoachMark(PALETTE_COACH_MARK_ID);
    }
  }

  const unsubscribeTour = tour.subscribe((tourState) => {
    syncTourMilestone(tourState);
  });

  const state = derived(
    [wizard, tour, welcomeActive, firstRunCard, interfacePrefs],
    ([$wizard, $tour, $welcomeActive, $firstRunCard, $interfacePrefs]): OnboardingCoordinatorState => {
      const setupWizardOpen = Boolean($wizard.open);
      const productTourOpen = Boolean($tour.open);
      const paletteCoachMarkEligible = !$interfacePrefs.seenCoachMarks?.[PALETTE_COACH_MARK_ID];

      const activeSurface: OnboardingSurface | null = setupWizardOpen
        ? "setup-wizard"
        : productTourOpen
          ? "product-tour"
          : $welcomeActive
            ? "welcome"
            : $firstRunCard
              ? "first-run-card"
              : paletteCoachMarkEligible
                ? "coach-mark"
                : null;

      return {
        activeSurface,
        canShowFirstRunCard: activeSurface === "first-run-card",
        canShowCoachMark: activeSurface === "coach-mark" || activeSurface === null,
        welcomeActive: $welcomeActive,
        setupWizardOpen,
        productTourOpen,
      };
    },
  );

  return {
    subscribe: state.subscribe,
    setWelcomeActive(active: boolean) {
      welcomeActive.set(active);
    },
    syncTourMilestone,
    dismissFirstRunCard() {
      return dismissToolFirstRun();
    },
    async resetAllOnboarding() {
      // Reset the tour first so its completion subscriber cannot immediately
      // re-dismiss `coach-palette` when coach marks are cleared next.
      if (!tour.reset()) {
        throw new Error("Couldn't reset the guided walkthrough progress.");
      }
      await resetToolState();
      resetCoachMarks();
    },
    destroy() {
      unsubscribeTour();
    },
  };
}

export const onboardingCoordinator = createOnboardingCoordinator();
