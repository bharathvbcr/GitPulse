import { writable } from "svelte/store";

// Product learning is independent of optional CLI installation and its config.
export const TOUR_STEPS = [
  "welcome",
  "repository",
  "views",
  "workspace",
  "tasks",
  "agents-setup",
  "permissions",
  "tips",
  "ready",
] as const;
export type TourStepId = (typeof TOUR_STEPS)[number];

/** Compact 4-step opt-in walkthrough launched from the Welcome Launchpad rail. */
export const QUICK_TOUR_STEPS = [
  "repository",
  "views",
  "agents-setup",
  "tips",
] as const;

export type TourProfile = "full" | "quick";

export function tourStepsForProfile(profile: TourProfile): readonly TourStepId[] {
  return profile === "quick" ? QUICK_TOUR_STEPS : TOUR_STEPS;
}

const STORAGE_KEY = "gitpulse.product-tour.v1";
type TourStatus = "active" | "deferred" | "completed";
interface Progress {
  version: 1;
  step: number;
  status: TourStatus;
  profile: TourProfile;
}
interface TourState extends Progress {
  open: boolean;
  error: string | null;
}
type TourStorage = Pick<Storage, "getItem" | "setItem">;

function parseProgress(raw: string | null): Progress {
  // First launch is opt-in so the Welcome Launchpad stays immediately interactive
  // with zero blocking modals.
  const initial: Progress = { version: 1, step: 0, status: "deferred", profile: "full" };
  if (!raw) return initial;
  const value: unknown = JSON.parse(raw);
  if (typeof value !== "object" || !value || !("version" in value) || value.version !== 1) {
    return initial;
  }
  const profile: TourProfile =
    "profile" in value && value.profile === "quick" ? "quick" : "full";
  const steps = tourStepsForProfile(profile);
  if (
    !("step" in value) ||
    typeof value.step !== "number" ||
    !Number.isInteger(value.step) ||
    value.step < 0 ||
    value.step >= steps.length ||
    !("status" in value) ||
    (value.status !== "active" && value.status !== "deferred" && value.status !== "completed")
  ) {
    return initial;
  }
  return { version: 1, step: value.step, status: value.status, profile };
}

export function createProductTour(storage: () => TourStorage) {
  let state: TourState = {
    version: 1,
    step: 0,
    status: "deferred",
    profile: "full",
    open: false,
    error: null,
  };
  let initialized = false;
  const { subscribe, set } = writable(state);
  const publish = (patch: Partial<TourState>) => { state = { ...state, ...patch }; set(state); };
  function save(progress: Progress): boolean {
    try {
      storage().setItem(STORAGE_KEY, JSON.stringify(progress));
      publish({ ...progress, error: null });
      return true;
    } catch {
      publish({ error: "Walkthrough progress couldn't be saved. Try again, or close without saving; it may appear next time Waylode opens." });
      return false;
    }
  }
  function move(delta: number) {
    if (!state.open) return;
    const steps = tourStepsForProfile(state.profile);
    const step = Math.max(0, Math.min(steps.length - 1, state.step + delta));
    publish({ step });
    save({ version: 1, step, status: "active", profile: state.profile });
  }
  return {
    subscribe,
    initialize() {
      if (initialized) return;
      initialized = true;
      try {
        const progress = parseProgress(storage().getItem(STORAGE_KEY));
        publish({ ...progress, open: progress.status === "active" });
      } catch {
        publish({
          open: false,
          error: "Walkthrough progress couldn't be loaded. You can start the walkthrough from the Welcome rail or Settings.",
        });
      }
    },
    open(profile: TourProfile = "full") {
      const steps = tourStepsForProfile(profile);
      const switchingProfile = profile !== state.profile;
      const step =
        switchingProfile || state.status === "completed" || state.step >= steps.length
          ? 0
          : state.step;
      publish({ open: true, step, status: "active", profile });
      save({ version: 1, step, status: "active", profile });
    },
    openQuick() {
      this.open("quick");
    },
    switchToFull() {
      if (!state.open) return;
      const currentStepId = tourStepsForProfile(state.profile)[state.step];
      const fullIndex = Math.max(0, TOUR_STEPS.indexOf(currentStepId));
      publish({ profile: "full", step: fullIndex });
      save({ version: 1, step: fullIndex, status: "active", profile: "full" });
    },
    next() { move(1); },
    back() { move(-1); },
    goTo(stepIndex: number) {
      if (!state.open || !Number.isFinite(stepIndex)) return;
      const steps = tourStepsForProfile(state.profile);
      const step = Math.max(0, Math.min(steps.length - 1, Math.trunc(stepIndex)));
      publish({ step });
      save({ version: 1, step, status: "active", profile: state.profile });
    },
    dismiss() {
      if (!save({ version: 1, step: state.step, status: "deferred", profile: state.profile })) return false;
      publish({ open: false });
      return true;
    },
    finish() {
      const steps = tourStepsForProfile(state.profile);
      if (!state.open || state.step !== steps.length - 1) return false;
      if (!save({ version: 1, step: state.step, status: "completed", profile: state.profile })) return false;
      publish({ open: false });
      return true;
    },
    closeForSession() { publish({ open: false }); },
  };
}

export type ProductTourStore = ReturnType<typeof createProductTour>;
export const productTour = createProductTour(() => window.localStorage);
