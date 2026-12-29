// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * App-wide screen reader mode reactive store.
 *
 * Combines the user's `screenReaderMode` preference (`"auto"` | `"on"` | `"off"`)
 * with the native OS screen reader state reported by
 * `src-tauri/src/desktop/accessibility.rs`.
 */
import { derived } from "svelte/store";
import { interfaceStore } from "../stores/interfaceStore";
import {
  SCREEN_READER_ATTRIBUTE,
  applyScreenReaderAttribute,
  osScreenReaderState,
  resolveScreenReaderActive,
  setOsScreenReaderState,
  type ScreenReaderMode,
  type ScreenReaderState,
} from "./screenReaderState";

export {
  SCREEN_READER_ATTRIBUTE,
  applyScreenReaderAttribute,
  osScreenReaderState,
  resolveScreenReaderActive,
  setOsScreenReaderState,
  type ScreenReaderMode,
  type ScreenReaderState,
};

/** Effective app-wide screen reader state derived from user preference and OS detection. */
export const screenReaderActive = derived(
  [interfaceStore, osScreenReaderState],
  ([$prefs, $os]) => resolveScreenReaderActive($prefs.screenReaderMode, $os, $prefs.terminalScreenReader),
);
