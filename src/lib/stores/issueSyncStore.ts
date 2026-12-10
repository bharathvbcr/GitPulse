import { writable } from "svelte/store";
import type { SyncTrackerKind } from "../workbench/githubSync";

export interface IssueSyncDrawerRequest {
  tab: "inbound" | "outbound";
  tracker: "all" | SyncTrackerKind;
  taskId?: string | null;
  nonce: number;
}

const { subscribe, set } = writable<IssueSyncDrawerRequest | null>(null);
let nextNonce = 0;

export const issueSyncDrawerStore = {
  subscribe,
  requestOpen(options: {
    tab?: "inbound" | "outbound";
    tracker?: "all" | SyncTrackerKind;
    taskId?: string | null;
  } = {}) {
    nextNonce += 1;
    set({
      tab: options.tab ?? "inbound",
      tracker: options.tracker ?? "all",
      taskId: options.taskId ?? null,
      nonce: nextNonce,
    });
  },
  clear() {
    set(null);
  },
};
