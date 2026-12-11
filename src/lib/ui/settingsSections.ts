import { KEEP_AWAKE_SUMMARY, PRIVACY_PERMISSIONS_SUMMARY } from "./platformCopy";

/**
 * The Settings modal's 6-section domain rail.
 *
 * One catalog so the rail, the panel switch, the legacy alias resolver, and
 * the contract tests all derive from the same list. Navigation stays flat at
 * 6 top-level domain sections.
 */
export const SETTINGS_SECTION_IDS = [
  "appearance",
  "workspace",
  "git",
  "terminal",
  "agents",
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
    summary: "Theme, colors, type, shape, material, motion, density and interface look.",
  },
  {
    id: "workspace",
    label: "Workspace",
    summary:
      "Window layout, workspace capabilities (views, surfaces, widgets, background workers), mods, profiles and keybindings.",
  },
  {
    id: "git",
    label: "Git & Diff",
    summary: "Commit graph, diff & code display, repository analysis and hygiene defaults.",
  },
  {
    id: "terminal",
    label: "Terminal",
    summary: "Dock placement, fonts, scrollback buffers, input, and WebGL rendering.",
  },
  {
    id: "agents",
    label: "Agents",
    summary:
      "MCP for agents, the Manvi policy connection, local model servers, and installing the DevMap and Manvi CLIs.",
  },
  {
    id: "system",
    label: "System",
    summary: `Startup, ${PRIVACY_PERMISSIONS_SUMMARY} ${KEEP_AWAKE_SUMMARY} Releases and updates.`,
  },
];

/**
 * Legacy 16-section deep-link alias map for `waylode:open-settings` events
 * and `requestedSection` props so every existing link opens the right domain section.
 */
export const LEGACY_SETTINGS_SECTION_ALIASES: Readonly<Record<string, SettingsSectionId>> = {
  // Current 6 domain sections
  appearance: "appearance",
  workspace: "workspace",
  git: "git",
  terminal: "terminal",
  agents: "agents",
  system: "system",
  // Legacy 16 sections mapped onto the 6 domains
  layout: "workspace",
  views: "workspace",
  features: "workspace",
  mods: "workspace",
  profiles: "workspace",
  keybindings: "workspace",
  graph: "git",
  diff: "git",
  analysis: "git",
  hygiene: "git",
  permissions: "system",
  awake: "system",
  updates: "system",
};

export function isSettingsSectionId(value: unknown): value is SettingsSectionId {
  return (
    typeof value === "string" &&
    (SETTINGS_SECTION_IDS as readonly string[]).includes(value)
  );
}

/**
 * Resolves either a current 6-section id or any of the 16 legacy section ids
 * to its canonical `SettingsSectionId`, or `null` if unknown.
 */
export function resolveSettingsSection(value: unknown): SettingsSectionId | null {
  if (typeof value !== "string") return null;
  if (isSettingsSectionId(value)) return value;
  return LEGACY_SETTINGS_SECTION_ALIASES[value] ?? null;
}
