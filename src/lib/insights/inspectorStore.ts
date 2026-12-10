import { writable } from "svelte/store";

export type InsightsInspectorTab = "fts" | "mcp";

export interface InsightsInspectorState {
  open: boolean;
  tab: InsightsInspectorTab;
}

const INITIAL_STATE: InsightsInspectorState = {
  open: false,
  tab: "fts",
};

const state = writable<InsightsInspectorState>(INITIAL_STATE);

/** Read-only subscription for the on-demand Session Search & MCP Inspector drawer. */
export const insightsInspectorState = { subscribe: state.subscribe };

export function openInsightsInspector(tab: InsightsInspectorTab = "fts"): void {
  state.set({ open: true, tab });
}

export function closeInsightsInspector(): void {
  state.update((current) => (current.open ? { ...current, open: false } : current));
}
