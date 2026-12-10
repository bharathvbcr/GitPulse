import { PRIVACY_PERMISSIONS_SUMMARY } from "./platformCopy";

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
  "workspace",
  "code",
  "terminal",
  "keybindings",
  "agents",
  "system",
  "permissions",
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
    summary: "Theme, brand mark, colors, type, shape, material, motion, density, and interface.",
  },
  {
    id: "workspace",
    label: "Workspace",
    summary: "Window frame, view visibility, feature gates, and workspace presets.",
  },
  {
    id: "code",
    label: "Code & Git",
    summary: "Commit graph, diff and code display, repository analysis, and hygiene.",
  },
  {
    id: "terminal",
    label: "Terminal",
    summary: "Dock placement, typography, scrollback buffers, input, and WebGL rendering.",
  },
  {
    id: "keybindings",
    label: "Keybindings & Mods",
    summary: "Custom keymaps, config export and import, and declarative mods.",
  },
  {
    id: "agents",
    label: "Agents & Models",
    summary:
      "MCP for agents, the Manvi policy connection, local model servers, and installing the DevMap and Manvi CLIs.",
  },
  {
    id: "system",
    label: "System & Diagnostics",
    summary: "Workspace import, diagnostics, crash reports, host load, Keep Awake, and updates.",
  },
  {
    id: "permissions",
    label: "Privacy & Permissions",
    summary: PRIVACY_PERMISSIONS_SUMMARY,
  },
];

export interface SettingsSectionTarget {
  readonly section: SettingsSectionId;
  /** Optional `data-setting` id to scroll to and highlight when opening via a legacy section alias. */
  readonly targetSetting?: string;
}

/**
 * Legacy section ids preserved for deep links (command palette, toasts, tray,
 * and external events) after consolidating the 16-item rail into 8 sections.
 */
export const LEGACY_SETTINGS_SECTION_ALIASES = {
  layout: { section: "workspace", targetSetting: "status-icon" },
  views: { section: "workspace", targetSetting: "view-visibility" },
  features: { section: "workspace", targetSetting: "features-views" },
  profiles: { section: "workspace", targetSetting: "profiles-presets" },
  mods: { section: "keybindings", targetSetting: "mods-manager" },
  graph: { section: "code", targetSetting: "graph-width" },
  diff: { section: "code", targetSetting: "diff-layout" },
  analysis: { section: "code", targetSetting: "auto-github-alerts" },
  hygiene: { section: "code", targetSetting: "hygiene-defaults" },
  awake: { section: "system", targetSetting: "awake-session-control" },
  updates: { section: "system", targetSetting: "update-check" },
} as const satisfies Record<string, SettingsSectionTarget>;

export type LegacySettingsSectionId = keyof typeof LEGACY_SETTINGS_SECTION_ALIASES;
export type SettingsSectionRequest = SettingsSectionId | LegacySettingsSectionId;

export function isSettingsSectionId(value: unknown): value is SettingsSectionId {
  return (
    typeof value === "string" &&
    (SETTINGS_SECTION_IDS as readonly string[]).includes(value)
  );
}

export function isLegacySettingsSectionId(value: unknown): value is LegacySettingsSectionId {
  return typeof value === "string" && Object.prototype.hasOwnProperty.call(LEGACY_SETTINGS_SECTION_ALIASES, value);
}

/**
 * Resolves either a canonical 8-section id or a legacy section alias to its
 * target section and (for legacy aliases) the card that should be scrolled into view.
 */
export function resolveSettingsSectionTarget(value: unknown): SettingsSectionTarget | null {
  if (isSettingsSectionId(value)) {
    return { section: value };
  }
  if (isLegacySettingsSectionId(value)) {
    return LEGACY_SETTINGS_SECTION_ALIASES[value];
  }
  return null;
}
