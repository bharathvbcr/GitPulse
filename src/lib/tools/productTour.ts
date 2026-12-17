import { writable } from "svelte/store";

// Product learning is independent of optional CLI installation and its config.
export const TOUR_STEPS = [
  "repository",
  "workspace",
  "agents-setup",
  "ready",
] as const;
export type TourStepId = (typeof TOUR_STEPS)[number];

const STORAGE_KEY = "gitpulse.product-tour.v1";
const V1_STEP_COUNT = 9;
type TourStatus = "active" | "deferred" | "completed";
interface Progress { version: 2; step: number; status: TourStatus }
interface TourState extends Progress { open: boolean; error: string | null }
type TourStorage = Pick<Storage, "getItem" | "setItem">;

function isTourStatus(value: unknown): value is TourStatus {
  return value === "active" || value === "deferred" || value === "completed";
}

function migrateV1Step(v1Step: number): number {
  if (v1Step <= 1) return 0; // welcome, repository -> repository
  if (v1Step <= 4) return 1; // views, workspace, tasks -> workspace
  if (v1Step <= 7) return 2; // agents-setup, permissions, tips -> agents-setup
  return TOUR_STEPS.length - 1; // ready -> ready
}

function parseProgress(raw: string | null): Progress {
  const initial: Progress = { version: 2, step: 0, status: "active" };
  if (raw === null || raw === "") return initial;
  const value: unknown = JSON.parse(raw);
  if (typeof value !== "object" || !value || Array.isArray(value)) {
    throw new Error("Walkthrough progress payload must be an object.");
  }
  const record = value as Record<string, unknown>;
  if (!isTourStatus(record.status)) {
    throw new Error("Walkthrough progress has an unknown status.");
  }
  if (typeof record.step !== "number" || !Number.isInteger(record.step)) {
    throw new Error("Walkthrough progress has a non-integer step.");
  }
  if (record.version === 2) {
    if (record.step < 0 || record.step >= TOUR_STEPS.length) {
      throw new Error("Walkthrough progress step is out of range.");
    }
    return { version: 2, step: record.step, status: record.status };
  }
  if (record.version === 1) {
    if (record.step < 0 || record.step >= V1_STEP_COUNT) {
      throw new Error("Legacy walkthrough progress step is out of range.");
    }
    if (record.status === "completed") {
      return { version: 2, step: TOUR_STEPS.length - 1, status: "completed" };
    }
    return { version: 2, step: migrateV1Step(record.step), status: record.status };
  }
  throw new Error("Walkthrough progress has an unsupported schema version.");
}

export function createProductTour(storage: () => TourStorage) {
  let state: TourState = { version: 2, step: 0, status: "active", open: false, error: null };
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
    save({ version: 2, step, status: "active" });
  }
  return {
    subscribe,
    initialize() {
      if (initialized) return;
      initialized = true;
      try {
        const progress = parseProgress(storage().getItem(STORAGE_KEY));
        publish({ ...progress, open: progress.status === "active", error: null });
      } catch {
        publish({ version: 2, step: 0, status: "active", open: true, error: "Walkthrough progress couldn't be loaded. You can continue from the beginning." });
      }
    },
    open() {
      publish({ open: true, step: state.status === "completed" ? 0 : state.step, status: "active" });
      save({ version: 2, step: state.step, status: "active" });
    },
    next() { move(1); },
    back() { move(-1); },
    goTo(stepIndex: number) {
      if (!state.open || !Number.isFinite(stepIndex)) return;
      const step = Math.max(0, Math.min(TOUR_STEPS.length - 1, Math.trunc(stepIndex)));
      publish({ step });
      save({ version: 2, step, status: "active" });
    },
    dismiss() {
      if (!save({ version: 2, step: state.step, status: "deferred" })) return false;
      publish({ open: false });
      return true;
    },
    finish() {
      if (!state.open || state.step !== TOUR_STEPS.length - 1) return false;
      if (!save({ version: 2, step: state.step, status: "completed" })) return false;
      publish({ open: false });
      return true;
    },
    closeForSession() { publish({ open: false }); },
  };
}

export type ProductTourStore = ReturnType<typeof createProductTour>;
export const productTour = createProductTour(() => window.localStorage);
