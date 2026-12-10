import { KEEP_AWAKE_SUMMARY, PRIVACY_PERMISSIONS_SUMMARY } from "./platformCopy";

/**
 * The Settings modal's category rail.
 *
 * One catalog so the rail, the panel switch and the contract test all derive
 * from the same list: adding a category here and its panel branch is the whole
 * change, and a category without a panel fails the test rather than rendering
 * an empty pane.
 */
export type SettingsDomainId = "interface" | "workflow" | "automation" | "system";

export interface SettingsDomain {
  readonly id: SettingsDomainId;
  readonly label: string;
}

export const SETTINGS_DOMAINS: readonly SettingsDomain[] = [
  { id: "interface", label: "Interface" },
  { id: "workflow", label: "Workflow" },
  { id: "automation", label: "Automation" },
  { id: "system", label: "System" },
];

export const SETTINGS_SECTION_IDS = [
  "appearance",
  "layout",
  "views",
  "features",
  "mods",
  "profiles",
  "terminal",
  "graph",
  "diff",
  "analysis",
  "keybindings",
  "agents",
  "system-support",
  "permissions",
  "hygiene",
  "awake",
  "updates",
] as const;

export type SettingsSectionId = (typeof SETTINGS_SECTION_IDS)[number];

export interface SettingsSection {
  readonly id: SettingsSectionId;
  /** Rail domain header under which this section is grouped. */
  readonly domain: SettingsDomainId;
  /** Rail entry and panel heading. */
  readonly label: string;
  /** One line under the panel heading saying what the category covers. */
  readonly summary: string;
}

export const SETTINGS_SECTIONS: readonly SettingsSection[] = [
  {
    id: "appearance",
    domain: "interface",
    label: "Appearance",
    summary: "Theme, colors, type, shape, material, motion and density.",
  },
  {
    id: "layout",
    domain: "interface",
    label: "Layout",
    summary: "Which parts of the window frame stay on screen.",
  },
  {
    id: "views",
    domain: "interface",
    label: "Views",
    summary: "Which views the header lists. Hidden ones stay in the command palette.",
  },
  {
    id: "features",
    domain: "interface",
    label: "Features",
    summary: "Turn views, sections and background work off. Unlike Views, this closes every door.",
  },
  {
    id: "mods",
    domain: "interface",
    label: "Mods",
    summary: "Install declarative mods: scoped CSS, palette commands and status-bar slots. A mod stays off until you enable it.",
  },
  {
    id: "profiles",
    domain: "interface",
    label: "Profiles & Sync",
    summary: "Switch workspace presets or export and import portable settings.",
  },
  {
    id: "terminal",
    domain: "workflow",
    label: "Terminal",
    summary: "Dock placement, fonts, scrollback buffers, input, and WebGL rendering.",
  },
  {
    id: "graph",
    domain: "workflow",
    label: "Commit graph",
    summary: "Graph width, which refs are drawn and the author gutter.",
  },
  {
    id: "diff",
    domain: "workflow",
    label: "Diff & code",
    summary: "How a diff opens, and how code is drawn everywhere.",
  },
  {
    id: "analysis",
    domain: "workflow",
    label: "Analysis",
    summary: "Work Waylode may run against the repository itself.",
  },
  {
    id: "keybindings",
    domain: "workflow",
    label: "Keybindings",
    summary: "Custom keymaps, Vim triage preset, tmux leader key, and dotfile config export/import.",
  },
  {
    id: "agents",
    domain: "automation",
    label: "Agents",
    summary:
      "MCP for agents, the Manvi policy connection, local model servers, and installing the DevMap and Manvi CLIs.",
  },
  {
    id: "system-support",
    domain: "system",
    label: "System & Support",
    summary:
      "Workspace import, redacted diagnostics, crash reporting, and host load limits.",
  },
  {
    id: "permissions",
    domain: "system",
    label: "Privacy & Permissions",
    summary: PRIVACY_PERMISSIONS_SUMMARY,
  },
  {
    id: "hygiene",
    domain: "system",
    label: "Repository hygiene",
    summary:
      "Defaults every repository inherits, and the scheduled cleaner's own roots, limits and history.",
  },
  {
    id: "awake",
    domain: "system",
    label: "Keep Awake",
    summary: KEEP_AWAKE_SUMMARY,
  },
  {
    id: "updates",
    domain: "system",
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
