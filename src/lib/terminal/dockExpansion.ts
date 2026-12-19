// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { writable } from "svelte/store";

/**
 * Whether the terminal dock is expanded over the whole view column.
 *
 * `App` binds `TerminalDock` to it and hides the view while an open dock is
 * expanded. It lives here rather than in `App` so that something outside the
 * workspace column (the sidebar's Graph view) can bring the view back when it
 * shows something there: a pick that changes a diff nobody can see is a pick
 * that did nothing.
 */
export const terminalDockExpanded = writable(false);

/** Shrinks an expanded dock back to its docked height so the view under it shows. */
export function revealViewUnderDock(): void {
  terminalDockExpanded.set(false);
}
