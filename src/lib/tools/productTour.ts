import { writable } from "svelte/store";

// Product learning is independent of optional CLI installation and its config.
export const QUICKSTART_STEPS = ["mode", "repository", "palette"] as const;
export const EXTENDED_TOUR_STEPS = [
  "views",
  "workspace",
  "tasks",
  "agents-setup",
  "permissions",
  "ready",
] as const;
export const TOUR_STEPS = [...QUICKSTART_STEPS, ...EXTENDED_TOUR_STEPS] as const;

export type QuickstartStepId = (typeof QUICKSTART_STEPS)[number];
export type ExtendedTourStepId = (typeof EXTENDED_TOUR_STEPS)[number];
export type TourStepId = (typeof TOUR_STEPS)[number];
export type TourMode = "quickstart" | "full";

export function stepsForMode(mode: TourMode): readonly TourStepId[] {
  return mode === "quickstart" ? QUICKSTART_STEPS : TOUR_STEPS;
}

const STORAGE_KEY = "gitpulse.product-tour.v1";
type TourStatus = "active" | "deferred" | "completed";
interface Progress { version: 1; step: number; status: TourStatus; mode: TourMode }
export interface ProductTourState extends Progress { open: boolean; error: string | null }
type TourStorage = Pick<Storage, "getItem" | "setItem">;

function parseProgress(raw: string | null): Progress {
  const initial: Progress = { version: 1, step: 0, status: "active", mode: "quickstart" };
  if (!raw) return initial;
  const value: unknown = JSON.parse(raw);
  if (typeof value !== "object" || !value || !("version" in value) || value.version !== 1 ||
      !("step" in value) || typeof value.step !== "number" || !Number.isInteger(value.step) ||
      !("status" in value) ||
      (value.status !== "active" && value.status !== "deferred" && value.status !== "completed")) return initial;
  const rawMode = "mode" in value ? value.mode : undefined;
  if (rawMode !== undefined && rawMode !== "quickstart" && rawMode !== "full") return initial;
  const mode: TourMode = rawMode ?? (value.step < QUICKSTART_STEPS.length ? "quickstart" : "full");
  const maxSteps = stepsForMode(mode).length;
  if (value.step < 0 || value.step >= maxSteps) return initial;
  return { version: 1, step: value.step, status: value.status, mode };
}

export function createProductTour(storage: () => TourStorage) {
  let state: ProductTourState = { version: 1, step: 0, status: "active", mode: "quickstart", open: false, error: null };
  let initialized = false;
  const { subscribe, set } = writable(state);
  const publish = (patch: Partial<ProductTourState>) => { state = { ...state, ...patch }; set(state); };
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
    const maxIndex = stepsForMode(state.mode).length - 1;
    const step = Math.max(0, Math.min(maxIndex, state.step + delta));
    publish({ step });
    save({ version: 1, step, status: "active", mode: state.mode });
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
    open(mode: TourMode = "full") {
      const maxIndex = stepsForMode(mode).length - 1;
      const step = state.status === "completed" ? 0 : Math.min(state.step, maxIndex);
      publish({ open: true, step, status: "active", mode });
      save({ version: 1, step, status: "active", mode });
    },
    next() { move(1); },
    back() { move(-1); },
    goTo(stepIndex: number) {
      if (!state.open || !Number.isFinite(stepIndex)) return;
      const maxIndex = stepsForMode(state.mode).length - 1;
      const step = Math.max(0, Math.min(maxIndex, Math.trunc(stepIndex)));
      publish({ step });
      save({ version: 1, step, status: "active", mode: state.mode });
    },
    dismiss() {
      if (!save({ version: 1, step: state.step, status: "deferred", mode: state.mode })) return false;
      publish({ open: false });
      return true;
    },
    finish() {
      const maxIndex = stepsForMode(state.mode).length - 1;
      if (!state.open || state.step !== maxIndex) return false;
      if (!save({ version: 1, step: state.step, status: "completed", mode: state.mode })) return false;
      publish({ open: false });
      return true;
    },
    closeForSession() { publish({ open: false }); },
  };
}

export type ProductTourStore = ReturnType<typeof createProductTour>;
export const productTour = createProductTour(() => window.localStorage);
