// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { KEEP_AWAKE_SUMMARY, PRIVACY_PERMISSIONS_SUMMARY } from "./platformCopy";

/**
 * The Settings modal's category rail.
 *
 * One catalog so the rail, the panel switch and the contract test all derive
 * from the same list: adding a category here and its panel branch is the whole
 * change, and a category without a panel fails the test rather than rendering
 * an empty pane.
 */
export const SETTINGS_SECTION_IDS = [
  "appearance",
  "layout",
  "views",
  "features",
  "mods",
  "extensions",
  "terminal",
  "profiles",
  "graph",
  "diff",
  "analysis",
  "keybindings",
  "agents",
  "integrations",
  "permissions",
  "hygiene",
  "awake",
  "updates",
] as const;

export type SettingsSectionId = (typeof SETTINGS_SECTION_IDS)[number];

export interface SettingsSection {
  readonly id: SettingsSectionId;
  /** Rail entry and panel heading. */
  readonly label: string;
  /** One line under the panel heading saying what the category covers. */
  readonly summary: string;
}

export const SETTINGS_SECTIONS: readonly SettingsSection[] = [
  {
    id: "appearance",
    label: "Appearance",
    summary: "Theme, colors, type, shape, material, motion and density.",
  },
  {
    id: "layout",
    label: "Layout",
    summary: "Which parts of the window frame stay on screen.",
  },
  {
    id: "views",
    label: "Views",
    summary: "Which views the header lists. Hidden ones stay in the command palette.",
  },
  {
    id: "features",
    label: "Features",
    summary: "Turn views, sections and background work off. Unlike Views, this closes every door.",
  },
  {
    id: "mods",
    label: "Mods",
    summary: "Install declarative mods: scoped CSS, palette commands and status-bar slots. A mod stays off until you enable it.",
  },
  {
    id: "extensions",
    label: "VS Code extensions",
    summary: "Themes, snippets and language settings from .vsix files. Waylode does not run extension code.",
  },
  {
    id: "terminal",
    label: "Terminal",
    summary: "Dock placement, fonts, scrollback buffers, input, and WebGL rendering.",
  },
  {
    id: "profiles",
    label: "Profiles & Sync",
    summary: "Switch workspace presets, sync settings through a folder, or export and import them.",
  },
  {
    id: "graph",
    label: "Commit graph",
    summary: "Graph width, which refs are drawn and the author gutter.",
  },
  {
    id: "diff",
    label: "Diff & code",
    summary: "How a diff opens, and how code is drawn everywhere.",
  },
  {
    id: "analysis",
    label: "Analysis",
    summary: "Work Waylode may run against the repository itself.",
  },
  {
    id: "keybindings",
    label: "Keybindings",
    summary: "Custom keymaps, Vim triage preset, tmux leader key, and dotfile config export/import.",
  },
  {
    id: "agents",
    label: "Agents",
    summary:
      "MCP for agents, the Manvi policy connection, local model servers, and installing the DevMap and Manvi CLIs.",
  },
  {
    id: "integrations",
    label: "Integrations",
    summary: "Tokens for GitLab, Bitbucket, Linear and Jira, kept in the system's credential store.",
  },
  {
    id: "permissions",
    label: "Privacy & Permissions",
    summary: PRIVACY_PERMISSIONS_SUMMARY,
  },
  {
    id: "hygiene",
    label: "Repository hygiene",
    summary:
      "Defaults every repository inherits, and the scheduled cleaner's own roots, limits and history.",
  },
  {
    id: "awake",
    label: "Keep Awake",
    summary: KEEP_AWAKE_SUMMARY,
  },
  {
    id: "updates",
    label: "Updates",
    summary: "Whether Waylode checks its own repository for releases.",
  },
];

export function isSettingsSectionId(value: unknown): value is SettingsSectionId {
  return (
    typeof value === "string" &&
    (SETTINGS_SECTION_IDS as readonly string[]).includes(value)
  );
}
