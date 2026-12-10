/**
 * The Settings modal's 5-domain category rail.
 *
 * One catalog so the rail, the panel switch, legacy deep-link aliases, and the
 * contract tests all derive from the same list: adding a category here and its
 * panel branch is the whole change, and a category without a panel fails the
 * test rather than rendering an empty pane.
 */
export const SETTINGS_SECTION_IDS = [
  "general",
  "appearance",
  "git_terminal",
  "agents",
  "system_power",
] as const;

export type SettingsSectionId = (typeof SETTINGS_SECTION_IDS)[number];

/**
 * All 16 legacy Settings section IDs mapped onto the 5 canonical domains so
 * existing `waylode:open-settings` deep links, palette entries, and native
 * events resolve cleanly without losing their destination.
 */
export const LEGACY_SETTINGS_SECTION_ALIASES = {
  appearance: "appearance",
  layout: "general",
  views: "general",
  features: "general",
  keybindings: "general",
  graph: "git_terminal",
  diff: "git_terminal",
  analysis: "git_terminal",
  hygiene: "git_terminal",
  terminal: "git_terminal",
  agents: "agents",
  profiles: "system_power",
  mods: "system_power",
  permissions: "system_power",
  awake: "system_power",
  updates: "system_power",
} as const satisfies Record<string, SettingsSectionId>;

export type LegacySettingsSectionId = keyof typeof LEGACY_SETTINGS_SECTION_ALIASES;

export interface SettingsSection {
  readonly id: SettingsSectionId;
  /** Rail entry and panel heading. */
  readonly label: string;
  /** One line under the panel heading saying what the category covers. */
  readonly summary: string;
}

export const SETTINGS_SECTIONS: readonly SettingsSection[] = [
  {
    id: "general",
    label: "General",
    summary: "Window layout, header views, keybindings, and feature visibility.",
  },
  {
    id: "appearance",
    label: "Appearance",
    summary: "Theme, colors, typography, shape, material, motion, and density.",
  },
  {
    id: "git_terminal",
    label: "Git & Terminal",
    summary: "Commit graph, diff defaults, repository analysis, hygiene, and terminal.",
  },
  {
    id: "agents",
    label: "Agents",
    summary: "Core agent defaults, session limits, model routing, and host load.",
  },
  {
    id: "system_power",
    label: "System & Power",
    summary: "Profiles, mods, privacy permissions, Keep Awake, diagnostics, and updates.",
  },
];

export function isSettingsSectionId(value: unknown): value is SettingsSectionId {
  return (
    typeof value === "string" &&
    (SETTINGS_SECTION_IDS as readonly string[]).includes(value)
  );
}

/**
 * Resolves either a canonical 5-tab section ID or any of the 16 legacy section
 * IDs to its canonical `SettingsSectionId`, returning `null` for unknown values.
 */
export function resolveSettingsSectionId(value: unknown): SettingsSectionId | null {
  if (isSettingsSectionId(value)) return value;
  if (typeof value === "string" && Object.prototype.hasOwnProperty.call(LEGACY_SETTINGS_SECTION_ALIASES, value)) {
    return LEGACY_SETTINGS_SECTION_ALIASES[value as LegacySettingsSectionId];
  }
  return null;
}
