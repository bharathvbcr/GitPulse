import { writable } from "svelte/store";
import type { OnboardingStateConfig, OnboardingTourStatus } from "./externalTools";
import { saveTourProgress, setTourOpen } from "./onboardingStore";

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

const STORAGE_KEY = "gitpulse.product-tour.v1";
type TourStatus = OnboardingTourStatus;
interface Progress { version: 1; step: number; status: TourStatus }
interface TourState extends Progress { open: boolean; error: string | null }
type TourStorage = Pick<Storage, "getItem" | "setItem">;

interface CreateProductTourOptions {
  /** Optional async persistence adapter (e.g. Rust `tools.json` via `onboardingStore`). */
  persist?: (progress: { step: number; status: TourStatus }) => Promise<boolean>;
  /** Called whenever `open` transitions so overlay coordinators stay in sync. */
  onOpenChange?: (open: boolean) => void;
}

function parseProgress(raw: string | null): Progress {
  const initial: Progress = { version: 1, step: 0, status: "active" };
  if (!raw) return initial;
  const value: unknown = JSON.parse(raw);
  if (typeof value !== "object" || !value || !("version" in value) || value.version !== 1 ||
      !("step" in value) || typeof value.step !== "number" || !Number.isInteger(value.step) ||
      value.step < 0 || value.step >= TOUR_STEPS.length || !("status" in value) ||
      (value.status !== "active" && value.status !== "deferred" && value.status !== "completed")) return initial;
  return { version: 1, step: value.step, status: value.status };
}

function clampStep(step: number | null | undefined): number {
  if (typeof step !== "number" || !Number.isFinite(step)) return 0;
  return Math.max(0, Math.min(TOUR_STEPS.length - 1, Math.trunc(step)));
}

export function createProductTour(
  storage: () => TourStorage,
  options?: CreateProductTourOptions,
) {
  let state: TourState = { version: 1, step: 0, status: "active", open: false, error: null };
  let initialized = false;
  const { subscribe, set } = writable(state);
  const publish = (patch: Partial<TourState>) => {
    const prevOpen = state.open;
    state = { ...state, ...patch };
    set(state);
    if (state.open !== prevOpen) options?.onOpenChange?.(state.open);
  };
  function save(progress: Progress): boolean {
    if (options?.persist) {
      publish({ ...progress, error: null });
      void options.persist({ step: progress.step, status: progress.status }).then((ok) => {
        if (!ok) {
          publish({ error: "Walkthrough progress couldn't be saved. Try again, or close without saving; it may appear next time Waylode opens." });
        }
      });
      return true;
    }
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
    const step = Math.max(0, Math.min(TOUR_STEPS.length - 1, state.step + delta));
    publish({ step });
    save({ version: 1, step, status: "active" });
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
        publish({ open: true, error: "Walkthrough progress couldn't be loaded. You can continue from the beginning." });
      }
    },
    /** Applies authoritative walkthrough state hydrated from Rust `tools.json`. */
    syncFromOnboarding(onboarding: Pick<OnboardingStateConfig, "tour_step" | "tour_status"> | null) {
      initialized = true;
      const tourStatus = onboarding?.tour_status;
      if (tourStatus === "active" || tourStatus === "deferred" || tourStatus === "completed") {
        publish({
          version: 1,
          step: clampStep(onboarding?.tour_step),
          status: tourStatus,
          open: tourStatus === "active",
          error: null,
        });
      } else {
        // Fresh or reset profile: keep gp-welcome unobstructed until the user starts the tour.
        publish({ version: 1, step: 0, status: "active", open: false, error: null });
      }
    },
    open() {
      publish({ open: true, step: state.status === "completed" ? 0 : state.step, status: "active" });
      save({ version: 1, step: state.step, status: "active" });
    },
    next() { move(1); },
    back() { move(-1); },
    goTo(stepIndex: number) {
      if (!state.open || !Number.isFinite(stepIndex)) return;
      const step = Math.max(0, Math.min(TOUR_STEPS.length - 1, Math.trunc(stepIndex)));
      publish({ step });
      save({ version: 1, step, status: "active" });
    },
    dismiss() {
      if (!save({ version: 1, step: state.step, status: "deferred" })) return false;
      publish({ open: false });
      return true;
    },
    finish() {
      if (!state.open || state.step !== TOUR_STEPS.length - 1) return false;
      if (!save({ version: 1, step: state.step, status: "completed" })) return false;
      publish({ open: false });
      return true;
    },
    closeForSession() { publish({ open: false }); },
  };
}

export type ProductTourStore = ReturnType<typeof createProductTour>;
export const productTour = createProductTour(() => window.localStorage, {
  persist: ({ step, status }) => saveTourProgress(step, status),
  onOpenChange: (open) => setTourOpen(open),
});
