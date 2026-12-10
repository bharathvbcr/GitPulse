import { get, writable } from "svelte/store";
import { interfaceStore } from "../stores/interfaceStore";

export type FleetTab = "repositories" | "diagnostics";
export type HostDiagnosticsTarget = "host-load" | "terminal-incidents";

const activeTab = writable<FleetTab>("repositories");
const focusTarget = writable<HostDiagnosticsTarget | null>(null);

/** Active tab inside the workspace-scoped Fleet surface. */
export const fleetTab = { subscribe: activeTab.subscribe };

/** Pending section to scroll/focus inside Fleet -> Host Diagnostics. */
export const hostDiagnosticsFocus = { subscribe: focusTarget.subscribe };

export function setFleetTab(tab: FleetTab): void {
  activeTab.set(tab);
}

/**
 * Opens the workspace-scoped Fleet surface directly on the Host Diagnostics
 * tab, optionally focusing a specific diagnostic section. Works with zero
 * repositories open.
 */
export function openHostDiagnostics(target: HostDiagnosticsTarget | null = null): void {
  activeTab.set("diagnostics");
  focusTarget.set(target);
  interfaceStore.setGlobalSurface("fleet");
}

/** Consumes the pending focus target, if it still matches `expected`. */
export function consumeHostDiagnosticsFocus(expected: HostDiagnosticsTarget): boolean {
  if (get(focusTarget) !== expected) return false;
  focusTarget.set(null);
  return true;
}
