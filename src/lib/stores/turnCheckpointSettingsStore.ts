/**
 * Shared reactive store for `turn_checkpoints` settings so Settings -> Agents
 * and the Turns rail header stay synchronized without redundant IPC fetches.
 */
import { writable } from "svelte/store";
import {
  getTurnCheckpointSettings,
  saveTurnCheckpointSettings,
  type TurnCheckpointSettingsSaveParams,
  type TurnCheckpointSettingsView,
} from "../diff/turnCheckpoints";

export interface TurnCheckpointSettingsState {
  repoPath: string | null;
  view: TurnCheckpointSettingsView | null;
  loading: boolean;
  saving: boolean;
  error: string | null;
}

const initialState: TurnCheckpointSettingsState = {
  repoPath: null,
  view: null,
  loading: false,
  saving: false,
  error: null,
};

export const turnCheckpointSettingsStore = writable<TurnCheckpointSettingsState>(initialState);

let latestRequestId = 0;

export async function refreshTurnCheckpointSettings(
  repoPath: string | null,
): Promise<TurnCheckpointSettingsView | null> {
  const reqId = ++latestRequestId;
  turnCheckpointSettingsStore.update((state) => ({
    ...state,
    repoPath,
    loading: true,
    error: null,
  }));
  try {
    const view = await getTurnCheckpointSettings(repoPath);
    if (reqId === latestRequestId) {
      turnCheckpointSettingsStore.set({
        repoPath,
        view,
        loading: false,
        saving: false,
        error: null,
      });
    }
    return view;
  } catch (err) {
    if (reqId === latestRequestId) {
      turnCheckpointSettingsStore.update((state) => ({
        ...state,
        loading: false,
        error: err instanceof Error ? err.message : String(err),
      }));
    }
    throw err;
  }
}

export async function updateTurnCheckpointSettings(
  params: TurnCheckpointSettingsSaveParams,
): Promise<TurnCheckpointSettingsView> {
  const reqId = ++latestRequestId;
  turnCheckpointSettingsStore.update((state) => ({
    ...state,
    saving: true,
    error: null,
  }));
  try {
    const view = await saveTurnCheckpointSettings(params);
    if (reqId === latestRequestId) {
      turnCheckpointSettingsStore.set({
        repoPath: params.repoPath ?? null,
        view,
        loading: false,
        saving: false,
        error: null,
      });
    }
    return view;
  } catch (err) {
    if (reqId === latestRequestId) {
      turnCheckpointSettingsStore.update((state) => ({
        ...state,
        saving: false,
        error: err instanceof Error ? err.message : String(err),
      }));
    }
    throw err;
  }
}
