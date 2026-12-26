// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The editor's commands and the chords they answer to.
 *
 * VS Code's chords, except where the app already uses one: ⌘L sends the
 * selection to an agent and ⌘⇧K fetches (from the native menu, so the editor
 * could not even take it back), so Select line and Delete line have their own.
 */

export type EditorCommand =
  | "suggest"
  | "indent"
  | "outdent"
  | "line-comment"
  | "block-comment"
  | "move-up"
  | "move-down"
  | "copy-up"
  | "copy-down"
  | "delete-line"
  | "select-line"
  | "join-lines"
  | "trim-whitespace"
  | "tab-moves-focus";

export interface CommandSpec {
  id: EditorCommand;
  label: string;
  /** Mac notation; `shortcutTextLabel` rewrites it for the host. Empty when there is none. */
  keys: string;
}

export const EDITOR_COMMANDS: readonly CommandSpec[] = [
  { id: "suggest", label: "Show suggestions", keys: "⌃Space" },
  { id: "line-comment", label: "Toggle line comment", keys: "⌘/" },
  { id: "block-comment", label: "Toggle block comment", keys: "⌥⇧A" },
  { id: "indent", label: "Indent lines", keys: "⌘]" },
  { id: "outdent", label: "Outdent lines", keys: "⌘[" },
  { id: "move-up", label: "Move line up", keys: "⌥↑" },
  { id: "move-down", label: "Move line down", keys: "⌥↓" },
  { id: "copy-up", label: "Copy line up", keys: "⌥⇧↑" },
  { id: "copy-down", label: "Copy line down", keys: "⌥⇧↓" },
  { id: "select-line", label: "Select line", keys: "⌥⇧L" },
  { id: "delete-line", label: "Delete line", keys: "⌘⇧⌫" },
  { id: "join-lines", label: "Join lines", keys: "⌃J" },
  { id: "trim-whitespace", label: "Trim trailing whitespace", keys: "" },
  { id: "tab-moves-focus", label: "Tab moves focus", keys: "⌃M" },
];

type KeyInput = Pick<KeyboardEvent, "key" | "code" | "metaKey" | "ctrlKey" | "altKey" | "shiftKey">;

export function commandForKey(pressed: KeyInput, macos: boolean): EditorCommand | null {
  const { key, code, altKey: alt, shiftKey: shift, metaKey: meta, ctrlKey: ctrl } = pressed;
  const primary = macos ? meta && !ctrl : ctrl && !meta;
  const control = ctrl && !meta;
  if (primary && !alt) {
    // `/` is a shifted key on many layouts, so Shift is not looked at.
    if (key === "/") return "line-comment";
    if (!shift && (key === "]" || code === "BracketRight")) return "indent";
    if (!shift && (key === "[" || code === "BracketLeft")) return "outdent";
    if (shift && key === "Backspace") return "delete-line";
  }
  if (control && !alt && !shift) {
    if (code === "Space") return "suggest";
    if (code === "KeyJ") return "join-lines";
    if (code === "KeyM") return "tab-moves-focus";
  }
  if (alt && !meta && !ctrl) {
    if (key === "ArrowUp") return shift ? "copy-up" : "move-up";
    if (key === "ArrowDown") return shift ? "copy-down" : "move-down";
    // Option types a character on a Mac, so letters are read by their key.
    if (shift && code === "KeyA") return "block-comment";
    if (shift && code === "KeyL") return "select-line";
    // Control+Space may belong to the Mac's input menu; this is VS Code's other one.
    if (key === "Escape") return "suggest";
  }
  return null;
}
