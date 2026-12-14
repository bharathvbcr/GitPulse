import { KEEP_AWAKE_SUMMARY, PRIVACY_PERMISSIONS_SUMMARY } from "./platformCopy";

/**
 * The Settings modal's flattened 7-section domain rail.
 *
 * One catalog so the rail, the panel switch, the schema registry, and the
 * contract tests all derive from the same list: adding a category here and its
 * panel branch is the whole change, and a category without a panel fails the
 * test rather than rendering an empty pane.
 */
export const SETTINGS_SECTION_IDS = [
  "appearance",
  "workspace",
  "terminal",
  "code",
  "agents",
  "keybindings",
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
    label: "Appearance & Layout",
    summary:
      "Theme, colors, typography, material, motion, window chrome, status bar, and repository tabs.",
  },
  {
    id: "workspace",
    label: "Workspace & Views",
    summary:
      "Header view visibility, section order, global surfaces, feature enablement, and installed mods.",
  },
  {
    id: "terminal",
    label: "Terminal",
    summary: "Dock placement, fonts, scrollback buffers, input, and WebGL rendering.",
  },
  {
    id: "code",
    label: "Code & Git",
    summary: "Commit graph layout, default diff behavior, code formatting, external editor, and repository analysis.",
  },
  {
    id: "agents",
    label: "Agents & AI",
    summary:
      "Agent defaults, concurrency limits, notifications, models, Manvi policy, local models, and host load.",
  },
  {
    id: "keybindings",
    label: "Keybindings & Sync",
    summary:
      "Custom keymaps, Vim triage preset, tmux leader key, workspace profiles, and portable settings.json sync.",
  },
  {
    id: "system",
    label: "System & Security",
    summary: `${PRIVACY_PERMISSIONS_SUMMARY} Repository hygiene, ${KEEP_AWAKE_SUMMARY.toLowerCase()} and software updates.`,
  },
];

/**
 * Maps retired 16-section deep-link IDs onto their consolidated 7-section
 * destinations so existing palette commands, tray events, and links keep working.
 */
export const LEGACY_SECTION_ALIASES: Readonly<Record<string, SettingsSectionId>> = {
  layout: "appearance",
  views: "workspace",
  features: "workspace",
  mods: "workspace",
  graph: "code",
  diff: "code",
  analysis: "code",
  profiles: "keybindings",
  permissions: "system",
  hygiene: "system",
  awake: "system",
  updates: "system",
};

const SECTION_ID_SET = new Set<string>(SETTINGS_SECTION_IDS);

export function isSettingsSectionId(value: unknown): value is SettingsSectionId {
  return typeof value === "string" && SECTION_ID_SET.has(value);
}

/**
 * Resolves either a canonical 7-section ID or a legacy 16-section alias to a
 * valid `SettingsSectionId`.
 */
export function resolveSettingsSectionId(
  value: unknown,
  fallback: SettingsSectionId = "appearance",
): SettingsSectionId {
  if (isSettingsSectionId(value)) return value;
  if (typeof value === "string" && value in LEGACY_SECTION_ALIASES) {
    return LEGACY_SECTION_ALIASES[value];
  }
  return fallback;
}
