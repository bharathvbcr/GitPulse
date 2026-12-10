/**
 * Shared Svelte store for the opt-in turn checkpoint capture toggle
 * (`turn_checkpoints.enabled` in `tools.json`).
 *
 * Both `SettingsModal` (`TurnCheckpointsSetting.svelte`) and the Diff rail
 * (`TurnCheckpointsPanel.svelte`) subscribe here so flipping the switch in
 * either place persists through `cmd_turn_checkpoint_settings_save` and updates
 * the other view immediately.
 */
import { writable } from "svelte/store";
import { isTauri } from "../platform";
import {
  getTurnCheckpointSettings,
  saveTurnCheckpointSettings,
  type TurnCheckpointSettings,
} from "../diff/turnCheckpoints";

export interface TurnCheckpointsState {
  enabled: boolean;
  loaded: boolean;
}

const DEFAULT_STATE: TurnCheckpointsState = {
  enabled: false,
  loaded: false,
};

const store = writable<TurnCheckpointsState>(DEFAULT_STATE);

let loaded = false;
let inFlight: Promise<TurnCheckpointsState> | null = null;
let snapshot: TurnCheckpointsState = DEFAULT_STATE;

store.subscribe((value) => {
  snapshot = value;
});

function adopt(settings: TurnCheckpointSettings | null | undefined): TurnCheckpointsState {
  return {
    enabled: settings?.enabled === true,
    loaded: true,
  };
}

export async function loadTurnCheckpointSettings(): Promise<TurnCheckpointsState> {
  if (loaded) return snapshot;
  if (inFlight) return inFlight;
  if (!isTauri()) {
    const next: TurnCheckpointsState = { ...snapshot, loaded: true };
    store.set(next);
    loaded = true;
    return next;
  }
  inFlight = getTurnCheckpointSettings()
    .then((settings) => {
      const next = adopt(settings);
      store.set(next);
      loaded = true;
      return next;
    })
    .catch(() => snapshot)
    .finally(() => {
      inFlight = null;
    });
  return inFlight;
}

export async function setTurnCheckpointsEnabled(enabled: boolean): Promise<TurnCheckpointsState> {
  if (!isTauri()) {
    const next: TurnCheckpointsState = { enabled, loaded: true };
    store.set(next);
    loaded = true;
    return next;
  }
  const saved = await saveTurnCheckpointSettings({ enabled });
  const next = adopt(saved);
  store.set(next);
  loaded = true;
  return next;
}

export function resetTurnCheckpointsStoreForTests(): void {
  loaded = false;
  inFlight = null;
  store.set(DEFAULT_STATE);
}

export const turnCheckpointsStore = {
  subscribe: store.subscribe,
};
