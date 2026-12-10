import { KEEP_AWAKE_SUMMARY, PRIVACY_PERMISSIONS_SUMMARY } from "./platformCopy";

/**
 * The Settings modal's category rail.
 *
 * One catalog so the rail, the panel switch and the contract test all derive
 * from the same list: adding a category here and its panel branch is the whole
 * change, and a category without a panel fails the test rather than rendering
 * an empty pane.
 */
export const SETTINGS_RAIL_GROUPS = [
  "Interface",
  "Repository",
  "Agents & Terminal",
  "System",
] as const;

export type SettingsRailGroup = (typeof SETTINGS_RAIL_GROUPS)[number];

export const SETTINGS_SECTION_IDS = [
  "appearance",
  "layout",
  "views",
  "features",
  "mods",
  "keybindings",
  "graph",
  "diff",
  "analysis",
  "hygiene",
  "agents",
  "terminal",
  "profiles",
  "permissions",
  "awake",
  "updates",
] as const;

export type SettingsSectionId = (typeof SETTINGS_SECTION_IDS)[number];

export interface SettingsSection {
  readonly id: SettingsSectionId;
  /** Visual rail group header organizing related sections without changing ids. */
  readonly group: SettingsRailGroup;
  /** Rail entry and panel heading. */
  readonly label: string;
  /** One line under the panel heading saying what the category covers. */
  readonly summary: string;
}

export const SETTINGS_SECTIONS: readonly SettingsSection[] = [
  {
    id: "appearance",
    group: "Interface",
    label: "Appearance",
    summary: "Theme, colors, type, shape, material, motion and density.",
  },
  {
    id: "layout",
    group: "Interface",
    label: "Layout",
    summary: "Which parts of the window frame stay on screen.",
  },
  {
    id: "views",
    group: "Interface",
    label: "Views",
    summary: "Which views the header lists. Hidden ones stay in the command palette.",
  },
  {
    id: "features",
    group: "Interface",
    label: "Features",
    summary: "Turn views, sections and background work off. Unlike Views, this closes every door.",
  },
  {
    id: "mods",
    group: "Interface",
    label: "Mods",
    summary: "Install declarative mods: scoped CSS, palette commands and status-bar slots. A mod stays off until you enable it.",
  },
  {
    id: "keybindings",
    group: "Interface",
    label: "Keybindings",
    summary: "Custom keymaps, Vim triage preset, tmux leader key, and dotfile config export/import.",
  },
  {
    id: "graph",
    group: "Repository",
    label: "Commit graph",
    summary: "Graph width, which refs are drawn and the author gutter.",
  },
  {
    id: "diff",
    group: "Repository",
    label: "Diff & code",
    summary: "How a diff opens, and how code is drawn everywhere.",
  },
  {
    id: "analysis",
    group: "Repository",
    label: "Analysis",
    summary: "Work Waylode may run against the repository itself.",
  },
  {
    id: "hygiene",
    group: "Repository",
    label: "Repository hygiene",
    summary:
      "Defaults every repository inherits, and the scheduled cleaner's own roots, limits and history.",
  },
  {
    id: "agents",
    group: "Agents & Terminal",
    label: "Agents",
    summary:
      "MCP for agents, the Manvi policy connection, local model servers, and installing the DevMap and Manvi CLIs.",
  },
  {
    id: "terminal",
    group: "Agents & Terminal",
    label: "Terminal",
    summary: "Dock placement, fonts, scrollback buffers, input, and WebGL rendering.",
  },
  {
    id: "profiles",
    group: "System",
    label: "Profiles & Sync",
    summary: "Switch workspace presets or export and import portable settings.",
  },
  {
    id: "permissions",
    group: "System",
    label: "Privacy & Permissions",
    summary: PRIVACY_PERMISSIONS_SUMMARY,
  },
  {
    id: "awake",
    group: "System",
    label: "Keep Awake",
    summary: KEEP_AWAKE_SUMMARY,
  },
  {
    id: "updates",
    group: "System",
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
