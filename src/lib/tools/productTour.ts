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

const STORAGE_KEY = "gitpulse.product-tour.v1";
type TourStatus = "active" | "deferred" | "completed";
interface Progress { version: 1; step: number; status: TourStatus }
interface TourState extends Progress { open: boolean; error: string | null }
type TourStorage = Pick<Storage, "getItem" | "setItem">;

function parseProgress(raw: string | null): Progress | null {
  if (!raw) return null;
  const value: unknown = JSON.parse(raw);
  if (typeof value !== "object" || !value || !("version" in value) || value.version !== 1 ||
      !("step" in value) || typeof value.step !== "number" || !Number.isInteger(value.step) ||
      value.step < 0 || value.step >= TOUR_STEPS.length || !("status" in value) ||
      (value.status !== "active" && value.status !== "deferred" && value.status !== "completed")) return null;
  return { version: 1, step: value.step, status: value.status };
}

export function createProductTour(storage: () => TourStorage) {
  let state: TourState = { version: 1, step: 0, status: "active", open: false, error: null };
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
    const step = Math.max(0, Math.min(TOUR_STEPS.length - 1, state.step + delta));
    publish({ step });
    save({ version: 1, step, status: "active" });
  }
  return {
    subscribe,
    initialize(options?: { autoOpenOnFirstLaunch?: boolean }) {
      if (initialized) return;
      initialized = true;
      const autoOpenOnFirstLaunch = options?.autoOpenOnFirstLaunch ?? true;
      try {
        const parsed = parseProgress(storage().getItem(STORAGE_KEY));
        if (!parsed) {
          publish({
            version: 1,
            step: 0,
            status: autoOpenOnFirstLaunch ? "active" : "deferred",
            open: autoOpenOnFirstLaunch,
          });
          return;
        }
        publish({ ...parsed, open: parsed.status === "active" });
      } catch {
        publish({
          open: autoOpenOnFirstLaunch,
          error: "Walkthrough progress couldn't be loaded. You can continue from the beginning.",
        });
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
    reset() {
      if (!save({ version: 1, step: 0, status: "deferred" })) return false;
      publish({ open: false, step: 0, status: "deferred" });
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
export const productTour = createProductTour(() => window.localStorage);
