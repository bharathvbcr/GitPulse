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
  "terminal",
  "profiles",
  "graph",
  "diff",
  "analysis",
  "keybindings",
  "agents",
  "system",
  "permissions",
  "hygiene",
  "awake",
  "updates",
] as const;

export type SettingsSectionId = (typeof SETTINGS_SECTION_IDS)[number];

export type SettingsClusterId = "interface" | "workspace" | "agents" | "system";

export interface SettingsCluster {
  readonly id: SettingsClusterId;
  /** Non-interactive rail group heading. */
  readonly label: string;
}

export const SETTINGS_CLUSTERS: readonly SettingsCluster[] = [
  { id: "interface", label: "Interface" },
  { id: "workspace", label: "Workspace" },
  { id: "agents", label: "Agents & AI" },
  { id: "system", label: "System" },
];

export interface SettingsSection {
  readonly id: SettingsSectionId;
  /** Rail cluster that groups this category. */
  readonly cluster: SettingsClusterId;
  /** Rail entry and panel heading. */
  readonly label: string;
  /** One line under the panel heading saying what the category covers. */
  readonly summary: string;
}

export const SETTINGS_SECTIONS: readonly SettingsSection[] = [
  {
    id: "appearance",
    cluster: "interface",
    label: "Appearance",
    summary: "Theme, colors, type, shape, material, motion and density.",
  },
  {
    id: "layout",
    cluster: "interface",
    label: "Layout",
    summary: "Which parts of the window frame stay on screen.",
  },
  {
    id: "views",
    cluster: "interface",
    label: "Views",
    summary: "Which views the header lists. Hidden ones stay in the command palette.",
  },
  {
    id: "features",
    cluster: "interface",
    label: "Features",
    summary: "Turn views, sections and background work off. Unlike Views, this closes every door.",
  },
  {
    id: "mods",
    cluster: "interface",
    label: "Mods",
    summary: "Install declarative mods: scoped CSS, palette commands and status-bar slots. A mod stays off until you enable it.",
  },
  {
    id: "terminal",
    cluster: "workspace",
    label: "Terminal",
    summary: "Dock placement, fonts, scrollback buffers, input, and WebGL rendering.",
  },
  {
    id: "profiles",
    cluster: "workspace",
    label: "Profiles & sync",
    summary: "Switch workspace presets or export and import portable settings.",
  },
  {
    id: "graph",
    cluster: "workspace",
    label: "Commit graph",
    summary: "Graph width, which refs are drawn and the author gutter.",
  },
  {
    id: "diff",
    cluster: "workspace",
    label: "Diff & code",
    summary: "How a diff opens, and how code is drawn everywhere.",
  },
  {
    id: "analysis",
    cluster: "workspace",
    label: "Analysis",
    summary: "Work Waylode may run against the repository itself.",
  },
  {
    id: "keybindings",
    cluster: "workspace",
    label: "Keybindings",
    summary: "Custom keymaps, Vim triage preset, tmux leader key, and dotfile config export/import.",
  },
  {
    id: "agents",
    cluster: "agents",
    label: "Agents",
    summary:
      "MCP for agents, the Manvi policy connection, local model servers, and installing the DevMap and Manvi CLIs.",
  },
  {
    id: "system",
    cluster: "system",
    label: "System & support",
    summary:
      "Workspace import, diagnostics bundles, crash reporting, host-load limits, and file-watch scope.",
  },
  {
    id: "permissions",
    cluster: "system",
    label: "Privacy & permissions",
    summary: PRIVACY_PERMISSIONS_SUMMARY,
  },
  {
    id: "hygiene",
    cluster: "system",
    label: "Repository hygiene",
    summary:
      "Defaults every repository inherits, and the scheduled cleaner's own roots, limits and history.",
  },
  {
    id: "awake",
    cluster: "system",
    label: "Keep awake",
    summary: KEEP_AWAKE_SUMMARY,
  },
  {
    id: "updates",
    cluster: "system",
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
