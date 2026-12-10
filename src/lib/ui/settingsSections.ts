import { KEEP_AWAKE_SUMMARY, PRIVACY_PERMISSIONS_SUMMARY } from "./platformCopy";

/**
 * The Settings modal's category rail.
 *
 * One catalog so the rail, the panel switch and the contract test all derive
 * from the same list: adding a category here and its panel branch is the whole
 * change, and a category without a panel fails the test rather than rendering
 * an empty pane.
 */
export type SettingsRailGroupId = "interface" | "workspace_tools" | "agents" | "system";

export interface SettingsRailGroup {
  readonly id: SettingsRailGroupId;
  readonly label: string;
}

export const SETTINGS_RAIL_GROUPS: readonly SettingsRailGroup[] = [
  { id: "interface", label: "Interface" },
  { id: "workspace_tools", label: "Git & Terminal" },
  { id: "agents", label: "Agents & AI" },
  { id: "system", label: "System" },
];

export const SETTINGS_SECTION_IDS = [
  "appearance",
  "workspace",
  "mods",
  "terminal",
  "graph",
  "diff",
  "analysis",
  "hygiene",
  "keybindings",
  "agents",
  "profiles",
  "permissions",
  "awake",
  "updates",
] as const;

export type SettingsSectionId = (typeof SETTINGS_SECTION_IDS)[number];

export interface SettingsSection {
  readonly id: SettingsSectionId;
  /** Which domain group header this category sits under in the left rail. */
  readonly railGroup: SettingsRailGroupId;
  /** Rail entry and panel heading. */
  readonly label: string;
  /** One line under the panel heading saying what the category covers. */
  readonly summary: string;
}

export const SETTINGS_SECTIONS: readonly SettingsSection[] = [
  {
    id: "appearance",
    railGroup: "interface",
    label: "Appearance",
    summary: "Theme, colors, type, shape, material, motion and density.",
  },
  {
    id: "workspace",
    railGroup: "interface",
    label: "Workspace",
    summary: "Window frame layout, header views, and feature enablement.",
  },
  {
    id: "mods",
    railGroup: "interface",
    label: "Mods",
    summary: "Install declarative mods: scoped CSS, palette commands and status-bar slots. A mod stays off until you enable it.",
  },
  {
    id: "terminal",
    railGroup: "workspace_tools",
    label: "Terminal",
    summary: "Dock placement, fonts, scrollback buffers, input, and WebGL rendering.",
  },
  {
    id: "graph",
    railGroup: "workspace_tools",
    label: "Commit graph",
    summary: "Graph width, which refs are drawn and the author gutter.",
  },
  {
    id: "diff",
    railGroup: "workspace_tools",
    label: "Diff & code",
    summary: "How a diff opens, and how code is drawn everywhere.",
  },
  {
    id: "analysis",
    railGroup: "workspace_tools",
    label: "Analysis",
    summary: "Work Waylode may run against the repository itself.",
  },
  {
    id: "hygiene",
    railGroup: "workspace_tools",
    label: "Repository hygiene",
    summary:
      "Defaults every repository inherits, and the scheduled cleaner's own roots, limits and history.",
  },
  {
    id: "keybindings",
    railGroup: "workspace_tools",
    label: "Keybindings",
    summary: "Custom keymaps, Vim triage preset, and tmux leader key.",
  },
  {
    id: "agents",
    railGroup: "agents",
    label: "Agents",
    summary:
      "MCP for agents, the Manvi policy connection, local model servers, and installing the DevMap and Manvi CLIs.",
  },
  {
    id: "profiles",
    railGroup: "system",
    label: "Profiles & Sync",
    summary: "Switch workspace presets or export and import portable settings.",
  },
  {
    id: "permissions",
    railGroup: "system",
    label: "Privacy & Permissions",
    summary: PRIVACY_PERMISSIONS_SUMMARY,
  },
  {
    id: "awake",
    railGroup: "system",
    label: "Keep Awake",
    summary: KEEP_AWAKE_SUMMARY,
  },
  {
    id: "updates",
    railGroup: "system",
    label: "System & Updates",
    summary: "Releases, workspace migration, diagnostics bundles, and crash reporting.",
  },
];

/**
 * Legacy section ids that were merged into `workspace`, kept so deep links and
 * persisted events keep opening the right tab.
 */
export const LEGACY_SETTINGS_SECTION_ALIASES: Readonly<Record<string, SettingsSectionId>> = {
  layout: "workspace",
  views: "workspace",
  features: "workspace",
};

export function isSettingsSectionId(value: unknown): value is SettingsSectionId {
  return (
    typeof value === "string" &&
    (SETTINGS_SECTION_IDS as readonly string[]).includes(value)
  );
}

/** Resolves a current or legacy section id (e.g. `layout`/`views`/`features` -> `workspace`). */
export function resolveSettingsSectionId(value: unknown): SettingsSectionId | null {
  if (typeof value !== "string") return null;
  if (isSettingsSectionId(value)) return value;
  return LEGACY_SETTINGS_SECTION_ALIASES[value] ?? null;
}
