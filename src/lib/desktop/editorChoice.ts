// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Which external editor "Open in editor" hands a file to.
 *
 * Mirrors `EditorChoice` in `src-tauri/src/desktop/editor.rs`
 * (`#[serde(rename_all = "snake_case")]`), supporting the 11 named editor
 * presets plus `{"custom": "<template>"}` with `{file}`, `{line}`, `{col}`, `{repo}`.
 */
export type EditorPreset =
  | "auto"
  | "vscode"
  | "antigravity"
  | "cursor"
  | "zed"
  | "neovim"
  | "helix"
  | "emacs"
  | "jetbrains"
  | "sublime"
  | "windsurf";

/** A type alias rather than an interface, so scripts/enum-variant-contract.test.ts can resolve it as the `Custom` payload variant. */
export type CustomEditorChoice = {
  custom: string;
};

export type EditorChoice = EditorPreset | CustomEditorChoice;

export type EditorSegmentValue = EditorPreset | "custom";

/** The first installed of the configured auto-discovery order. */
export const DEFAULT_EDITOR_CHOICE: EditorChoice = "auto";

/** The named presets in the order Settings lists them. */
export const EDITOR_CHOICES: readonly { value: EditorPreset; label: string }[] = [
  { value: "auto", label: "Auto" },
  { value: "vscode", label: "VS Code" },
  { value: "antigravity", label: "Antigravity IDE" },
  { value: "cursor", label: "Cursor" },
  { value: "zed", label: "Zed" },
  { value: "neovim", label: "Neovim" },
  { value: "helix", label: "Helix" },
  { value: "emacs", label: "Emacs" },
  { value: "jetbrains", label: "JetBrains" },
  { value: "sublime", label: "Sublime" },
  { value: "windsurf", label: "Windsurf" },
];

/** Settings segmented/selector options including the custom `$EDITOR` template mode. */
export const EDITOR_SEGMENT_OPTIONS: readonly { value: EditorSegmentValue; label: string }[] = [
  ...EDITOR_CHOICES,
  { value: "custom", label: "Custom command…" },
];

export function isCustomEditorChoice(value: unknown): value is CustomEditorChoice {
  if (!value || typeof value !== "object" || Array.isArray(value)) return false;
  const keys = Object.keys(value);
  if (keys.length !== 1 || keys[0] !== "custom") return false;
  const raw = (value as { custom: unknown }).custom;
  return typeof raw === "string" && raw.trim().length > 0;
}

export function isEditorPreset(value: unknown): value is EditorPreset {
  return typeof value === "string" && EDITOR_CHOICES.some((choice) => choice.value === value);
}

export function isEditorChoice(value: unknown): value is EditorChoice {
  return isEditorPreset(value) || isCustomEditorChoice(value);
}

export function normalizeEditorChoice(value: unknown): EditorChoice {
  if (isEditorPreset(value)) return value;
  if (isCustomEditorChoice(value)) return { custom: value.custom.trim() };
  return DEFAULT_EDITOR_CHOICE;
}
