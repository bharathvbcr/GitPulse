/**
 * Shared reactive store for the opt-in `turn_checkpoints.enabled` setting.
 *
 * Both Settings -> Agents (`TurnCheckpointsSetting.svelte`) and the Diff
 * Turns rail (`TurnCheckpointsPanel.svelte`) read and toggle this setting,
 * so keeping one store prevents the two surfaces from drifting out of sync.
 */
import { writable } from "svelte/store";
import {
  getTurnCheckpointSettings,
  saveTurnCheckpointSettings,
  type TurnCheckpointSettings,
} from "../diff/turnCheckpoints";

export interface TurnCheckpointSettingsState {
  enabled: boolean;
  loaded: boolean;
  loading: boolean;
  saving: boolean;
  error: string | null;
}

const initialState: TurnCheckpointSettingsState = {
  enabled: false,
  loaded: false,
  loading: false,
  saving: false,
  error: null,
};

export const turnCheckpointSettingsStore = writable<TurnCheckpointSettingsState>(initialState);

let inFlightLoad: Promise<TurnCheckpointSettings | null> | null = null;

export async function loadTurnCheckpointSettings(force = false): Promise<TurnCheckpointSettings | null> {
  if (inFlightLoad && !force) return inFlightLoad;
  turnCheckpointSettingsStore.update((state) => ({
    ...state,
    loading: true,
    error: null,
  }));
  const req = getTurnCheckpointSettings()
    .then((settings) => {
      turnCheckpointSettingsStore.set({
        enabled: settings.enabled,
        loaded: true,
        loading: false,
        saving: false,
        error: null,
      });
      return settings;
    })
    .catch((err: unknown) => {
      const message = err instanceof Error ? err.message : String(err);
      turnCheckpointSettingsStore.update((state) => ({
        ...state,
        loading: false,
        error: message,
      }));
      return null;
    })
    .finally(() => {
      if (inFlightLoad === req) inFlightLoad = null;
    });
  inFlightLoad = req;
  return req;
}

export async function setTurnCheckpointEnabled(enabled: boolean): Promise<TurnCheckpointSettings> {
  turnCheckpointSettingsStore.update((state) => ({
    ...state,
    saving: true,
    error: null,
  }));
  try {
    const saved = await saveTurnCheckpointSettings({ enabled });
    turnCheckpointSettingsStore.set({
      enabled: saved.enabled,
      loaded: true,
      loading: false,
      saving: false,
      error: null,
    });
    return saved;
  } catch (err: unknown) {
    const message = err instanceof Error ? err.message : String(err);
    turnCheckpointSettingsStore.update((state) => ({
      ...state,
      saving: false,
      error: message,
    }));
    throw err;
  }
}

export function resetTurnCheckpointSettingsStore(): void {
  inFlightLoad = null;
  turnCheckpointSettingsStore.set(initialState);
}
