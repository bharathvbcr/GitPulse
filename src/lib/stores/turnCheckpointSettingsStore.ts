/**
 * Shared reactive store for the per-repository turn checkpoint capture policy
 * (`cmd_turn_checkpoint_policy` / `cmd_turn_checkpoint_policy_save`) so the
 * Turns rail header pill and its quick-toggle popover reuse one fetch.
 */
import { writable } from "svelte/store";
import {
  getTurnCheckpointPolicy,
  saveTurnCheckpointPolicy,
  type SaveTurnCheckpointPolicyInput,
  type TurnCheckpointPolicyView,
} from "../diff/turnCheckpoints";

export interface TurnCheckpointSettingsState {
  repoPath: string | null;
  view: TurnCheckpointPolicyView | null;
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
): Promise<TurnCheckpointPolicyView | null> {
  const reqId = ++latestRequestId;
  turnCheckpointSettingsStore.update((state) => ({
    ...state,
    repoPath,
    loading: true,
    error: null,
  }));
  try {
    const view = await getTurnCheckpointPolicy(repoPath);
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
  params: SaveTurnCheckpointPolicyInput,
): Promise<TurnCheckpointPolicyView> {
  const reqId = ++latestRequestId;
  turnCheckpointSettingsStore.update((state) => ({
    ...state,
    saving: true,
    error: null,
  }));
  try {
    const view = await saveTurnCheckpointPolicy(params);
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
