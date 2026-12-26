// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Mac notation; `shortcutTextLabel` rewrites it for the host. The same keys VS Code steps through changes with. */
export const NEXT_CHANGE_KEYS = "⌥F5";
export const PREVIOUS_CHANGE_KEYS = "⌥⇧F5";

type KeyInput = Pick<KeyboardEvent, "key" | "metaKey" | "ctrlKey" | "altKey" | "shiftKey">;

/** Which way a key steps through the changes, or null when it does not. */
export function changeStepForKey(event: KeyInput): 1 | -1 | null {
  if (event.key !== "F5" || !event.altKey || event.metaKey || event.ctrlKey) return null;
  return event.shiftKey ? -1 : 1;
}
