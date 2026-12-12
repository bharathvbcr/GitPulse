import { writable } from "svelte/store";

/**
 * Active provenance / MCP inspector tab inside Insights → Pulse, or null when collapsed.
 *
 * Lives outside `PulseView` so Command Palette commands (`insights:fts-search`,
 * `insights:mcp-inspector`) can navigate to Pulse with the requested inspector
 * tab already expanded, even before PulseView has mounted. Not persisted:
 * opening an inspector tool is a navigation choice, not session state.
 */
export type PulseInspectorTab = "fts" | "mcp";

const state = writable<PulseInspectorTab | null>(null);

export const pulseInspector = { subscribe: state.subscribe };

/** Opens Pulse's provenance/MCP inspector on `tab`. */
export function openPulseInspector(tab: PulseInspectorTab): void {
  state.set(tab);
}

/** Toggles `tab`: collapses if already active, otherwise opens on `tab`. */
export function togglePulseInspector(tab: PulseInspectorTab): void {
  state.update((current) => (current === tab ? null : tab));
}

/** Collapses Pulse's provenance/MCP inspector. */
export function closePulseInspector(): void {
  state.set(null);
}

/** Test seam: collapse the inspector back to its default closed state. */
export function resetPulseInspector(): void {
  state.set(null);
}
