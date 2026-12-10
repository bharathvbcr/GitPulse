import { get, writable, type Readable } from "svelte/store";
import {
  getTurnCheckpointSettings,
  saveTurnCheckpointSettings,
  type TurnCheckpointSettings,
} from "../diff/turnCheckpoints";
import { isTauri } from "../platform";

export interface TurnCheckpointStoreState {
  enabled: boolean;
  loaded: boolean;
  loading: boolean;
}

const INITIAL_STATE: TurnCheckpointStoreState = {
  enabled: false,
  loaded: false,
  loading: false,
};

const store = writable<TurnCheckpointStoreState>({ ...INITIAL_STATE });
let inFlight: Promise<TurnCheckpointSettings> | null = null;

/**
 * Shared read-only view of `turn_checkpoints.enabled` so toggles in the Turns
 * rail and `Settings -> Agents` stay synchronized immediately after any save.
 */
export const turnCheckpointStore: Readable<TurnCheckpointStoreState> = {
  subscribe: store.subscribe,
};

/**
 * Loads `turn_checkpoints` settings from `tools.json`. Concurrent callers share
 * one in-flight request; outside Tauri (browser preview / SSR) it settles cleanly
 * at the opt-in default (`enabled: false`).
 */
export async function loadTurnCheckpointSettings(
  options: { force?: boolean } = {},
): Promise<TurnCheckpointSettings> {
  const current = get(store);
  if (current.loaded && !options.force) {
    return { enabled: current.enabled };
  }
  if (inFlight) return inFlight;
  if (!isTauri()) {
    store.update((state) => ({ ...state, loaded: true, loading: false }));
    return { enabled: current.enabled };
  }

  store.update((state) => ({ ...state, loading: true }));
  inFlight = (async () => {
    try {
      const settings = await getTurnCheckpointSettings();
      store.set({ enabled: Boolean(settings.enabled), loaded: true, loading: false });
      return { enabled: Boolean(settings.enabled) };
    } catch (err) {
      store.update((state) => ({ ...state, loading: false }));
      throw err;
    } finally {
      inFlight = null;
    }
  })();

  return inFlight;
}

/**
 * Persists `turn_checkpoints.enabled` to `tools.json` and publishes the saved
 * state to every subscriber (both `TurnCheckpointsPanel` and `Settings -> Agents`).
 */
export async function saveTurnCheckpointEnabled(
  enabled: boolean,
): Promise<TurnCheckpointSettings> {
  if (!isTauri()) {
    store.set({ enabled, loaded: true, loading: false });
    return { enabled };
  }
  const saved = await saveTurnCheckpointSettings({ enabled });
  store.set({ enabled: Boolean(saved.enabled), loaded: true, loading: false });
  return { enabled: Boolean(saved.enabled) };
}

/** Test seam: resets the shared store to a known state. */
export function resetTurnCheckpointStoreForTests(
  next?: Partial<TurnCheckpointStoreState>,
): void {
  inFlight = null;
  store.set({ ...INITIAL_STATE, ...next });
}
