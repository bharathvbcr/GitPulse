import { writable } from "svelte/store";

/**
 * Monotonic token incremented whenever an explicit user action opens the
 * terminal dock (e.g., pressing the dock.toggle shortcut or clicking the
 * status-bar terminal pill). Passive initial mounts and background spawns do
 * not bump this counter, so they refit the terminal without stealing keyboard
 * focus from top-level page navigation.
 */
export const terminalDockFocusRequest = writable(0);

let lastConsumedToken = 0;

/** Requests that the visible terminal dock transfer focus to its active session. */
export function requestTerminalDockFocus(): void {
  terminalDockFocusRequest.update((n) => n + 1);
}

/**
 * Consumes a pending dock focus token exactly once, even if `TerminalPanel`
 * mounts lazily after `requestTerminalDockFocus()` already fired.
 */
export function consumeTerminalDockFocus(token: number): boolean {
  if (token <= lastConsumedToken) return false;
  lastConsumedToken = token;
  return true;
}
