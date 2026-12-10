import { writable, type Readable } from "svelte/store";
import {
  getTurnCheckpointSettings,
  saveTurnCheckpointSettings,
  type TurnCheckpointSettingsView,
} from "../diff/turnCheckpoints";
import { formatError } from "../ui/formatError";

export interface TurnCheckpointSettingsState {
  loaded: boolean;
  loading: boolean;
  saving: boolean;
  enabled: boolean;
  captureSupported: boolean;
  error: string | null;
}

const INITIAL_STATE: TurnCheckpointSettingsState = {
  loaded: false,
  loading: false,
  saving: false,
  enabled: false,
  captureSupported: true,
  error: null,
};

const store = writable<TurnCheckpointSettingsState>({ ...INITIAL_STATE });

let inFlightLoad: Promise<TurnCheckpointSettingsView | null> | null = null;

/**
 * Shared host-wide Turn Checkpoints settings store so toggles in the Diff rail
 * Turns tab and **Settings → Agents** stay synchronized.
 */
export const turnCheckpointSettingsStore: Readable<TurnCheckpointSettingsState> = {
  subscribe: store.subscribe,
};

export async function loadTurnCheckpointSettings(
  force = false,
): Promise<TurnCheckpointSettingsView | null> {
  let current: TurnCheckpointSettingsState = INITIAL_STATE;
  store.subscribe((value) => {
    current = value;
  })();

  if (current.loaded && !force) {
    return { enabled: current.enabled, capture_supported: current.captureSupported };
  }
  if (inFlightLoad && !force) return inFlightLoad;

  store.update((state) => ({ ...state, loading: true, error: null }));
  const request = getTurnCheckpointSettings()
    .then((view) => {
      store.update((state) => ({
        ...state,
        loaded: true,
        loading: false,
        enabled: Boolean(view.enabled),
        captureSupported: Boolean(view.capture_supported),
        error: null,
      }));
      return view;
    })
    .catch((err) => {
      store.update((state) => ({
        ...state,
        loading: false,
        error: formatError(err),
      }));
      return null;
    })
    .finally(() => {
      if (inFlightLoad === request) inFlightLoad = null;
    });

  inFlightLoad = request;
  return request;
}

export async function setTurnCheckpointCaptureEnabled(
  enabled: boolean,
): Promise<TurnCheckpointSettingsView> {
  store.update((state) => ({ ...state, saving: true, error: null }));
  try {
    const saved = await saveTurnCheckpointSettings(enabled);
    store.update((state) => ({
      ...state,
      loaded: true,
      saving: false,
      enabled: Boolean(saved.enabled),
      captureSupported: Boolean(saved.capture_supported),
      error: null,
    }));
    return saved;
  } catch (err) {
    const message = formatError(err);
    store.update((state) => ({
      ...state,
      saving: false,
      error: message,
    }));
    throw err;
  }
}

export function resetTurnCheckpointSettingsStore(): void {
  inFlightLoad = null;
  store.set({ ...INITIAL_STATE });
}
