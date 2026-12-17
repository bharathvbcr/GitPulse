/**
 * Which external editor "Open in editor" hands a file to.
 *
 * Mirrors `EditorChoice` in `src-tauri/src/desktop/editor.rs`
 * (`#[serde(rename_all = "snake_case")]`), supporting the 11 named editor
 * presets plus `"custom"`, which selects the backend-approved template in
 * `ToolConfig` (never a raw command string over IPC).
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

export type EditorChoice = EditorPreset | "custom";

export type EditorSegmentValue = EditorChoice;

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

/** Settings selector options including the backend-approved custom editor mode. */
export const EDITOR_SEGMENT_OPTIONS: readonly { value: EditorSegmentValue; label: string }[] = [
  ...EDITOR_CHOICES,
  { value: "custom", label: "Custom command…" },
];

export function isEditorPreset(value: unknown): value is EditorPreset {
  return typeof value === "string" && EDITOR_CHOICES.some((choice) => choice.value === value);
}

export function isEditorChoice(value: unknown): value is EditorChoice {
  return isEditorPreset(value) || value === "custom";
}

export function normalizeEditorChoice(value: unknown): EditorChoice {
  if (isEditorChoice(value)) return value;
  return DEFAULT_EDITOR_CHOICE;
}
