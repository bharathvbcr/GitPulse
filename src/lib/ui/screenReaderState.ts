// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Native OS screen reader state and pure resolution helpers.
 *
 * Kept separate from `screenReader.ts` so `transparencyPreference.ts` can
 * update `osScreenReaderState` without creating a circular module dependency
 * with `interfaceStore.ts`.
 */
import { writable } from "svelte/store";

/** User-configured app-wide screen reader mode. */
export type ScreenReaderMode = "auto" | "on" | "off";

/** Native OS screen reader state reported by the desktop bridge. */
export type ScreenReaderState = "active" | "inactive" | "unknown";

export const SCREEN_READER_ATTRIBUTE = "data-screen-reader";

/** Last screen reader state reported by the native OS accessibility bridge. */
export const osScreenReaderState = writable<ScreenReaderState>("inactive");

/** Updates the native OS screen reader state (called by the accessibility bridge). */
export function setOsScreenReaderState(state: ScreenReaderState): void {
  osScreenReaderState.set(state);
}

/**
 * Pure resolution from user mode, OS detection state, and legacy boolean flag.
 *
 * - `"on"` always activates screen reader mode.
 * - `"off"` always disables screen reader mode, even if an OS screen reader is active.
 * - `"auto"` activates when the OS reports `"active"` (or if the legacy
 *   `terminalScreenReader` boolean was explicitly flipped on in memory).
 */
export function resolveScreenReaderActive(
  mode: ScreenReaderMode,
  osState: ScreenReaderState,
  legacyTerminalFlag = false,
): boolean {
  if (mode === "on") return true;
  if (mode === "off") return false;
  return osState === "active" || legacyTerminalFlag;
}

/** Stamps or removes `data-screen-reader="on"` on `<html>`. */
export function applyScreenReaderAttribute(
  active: boolean,
  target?: { setAttribute(name: string, value: string): void; removeAttribute(name: string): void } | null,
): void {
  const root = target ?? (typeof document !== "undefined" ? document.documentElement : null);
  if (!root) return;
  if (active) root.setAttribute(SCREEN_READER_ATTRIBUTE, "on");
  else root.removeAttribute(SCREEN_READER_ATTRIBUTE);
}
