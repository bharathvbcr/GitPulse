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
  "workspace",
  "git",
  "terminal",
  "agents",
  "privacy",
  "system",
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
    summary: "Theme, wallpaper, brand mark, colors, type, shape, material, motion, density, and interface.",
  },
  {
    id: "workspace",
    label: "Workspace & Views",
    summary: "Window frame, header views, repository tabs, and feature toggles.",
  },
  {
    id: "git",
    label: "Git & Code",
    summary: "Commit graph, diff defaults, code display, repository analysis, and hygiene.",
  },
  {
    id: "terminal",
    label: "Terminal & Shortcuts",
    summary: "Dock placement, fonts, scrollback, input, rendering, and custom keybindings.",
  },
  {
    id: "agents",
    label: "Agents & AI",
    summary:
      "MCP for agents, the Manvi policy connection, local model servers, and installing the DevMap and Manvi CLIs.",
  },
  {
    id: "privacy",
    label: "Power & Privacy",
    summary: `${PRIVACY_PERMISSIONS_SUMMARY} ${KEEP_AWAKE_SUMMARY}`,
  },
  {
    id: "system",
    label: "System & Sync",
    summary: "Workspace presets, config export and import, diagnostics, crash reports, mods, and updates.",
  },
];

export interface ResolvedSettingsSection {
  readonly section: SettingsSectionId;
  /** Optional subsection group label to scroll into view after switching domains. */
  readonly group?: string;
}

/**
 * Legacy section IDs preserved so existing `waylode:open-settings` callers,
 * command palette actions, and native tray triggers continue to land on the
 * right canonical domain and subsection.
 */
const LEGACY_SECTION_ALIASES: Readonly<Record<string, ResolvedSettingsSection>> = {
  layout: { section: "workspace", group: "Background and startup" },
  views: { section: "workspace", group: "Header and views" },
  features: { section: "workspace", group: "Feature toggles" },
  graph: { section: "git", group: "Commit graph" },
  diff: { section: "git", group: "Diff and code" },
  analysis: { section: "git", group: "Repository analysis" },
  hygiene: { section: "git", group: "Repository hygiene" },
  keybindings: { section: "terminal", group: "Keybindings" },
  permissions: { section: "privacy", group: "Install & signing" },
  awake: { section: "privacy", group: "Session status" },
  profiles: { section: "system", group: "Workspace presets" },
  mods: { section: "system", group: "Installed mods & Safe Mode" },
  updates: { section: "system", group: "Releases" },
};

export function isSettingsSectionId(value: unknown): value is SettingsSectionId {
  return (
    typeof value === "string" &&
    (SETTINGS_SECTION_IDS as readonly string[]).includes(value)
  );
}

/**
 * Resolves either a canonical domain ID or a legacy section alias to its
 * canonical `SettingsSectionId` and optional target group label.
 */
export function resolveSettingsSection(rawId: unknown): ResolvedSettingsSection | null {
  if (typeof rawId !== "string" || rawId.length === 0) return null;
  if (isSettingsSectionId(rawId)) return { section: rawId };
  return LEGACY_SECTION_ALIASES[rawId] ?? null;
}
