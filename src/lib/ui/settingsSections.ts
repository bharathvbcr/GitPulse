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
  "system",
  "profiles",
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
    id: "workspace",
    label: "Workspace",
    summary: "Window chrome, status bar, module visibility, keybindings and mods.",
  },
  {
    id: "git",
    label: "Git & code",
    summary: "Commit graph, diff display, repository analysis and hygiene.",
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
    summary: `Background startup, updates, privacy permissions and Keep Awake. ${PRIVACY_PERMISSIONS_SUMMARY} ${KEEP_AWAKE_SUMMARY}`,
  },
  {
    id: "profiles",
    label: "Profiles & Sync",
    summary: "Switch workspace presets or export and import portable settings.",
  },
];

export interface ResolvedSettingsTarget {
  readonly section: SettingsSectionId;
  /** Group label to jump to inside the consolidated section, when targeted via a legacy alias. */
  readonly group?: string;
}

/**
 * Legacy section IDs retired when the 16-section rail consolidated into 7.
 * Existing palette commands, notification actions, and deep links resolve
 * through this map to their consolidated section and group.
 */
export const LEGACY_SETTINGS_SECTION_ALIASES: Readonly<Record<string, ResolvedSettingsTarget>> = {
  layout: { section: "workspace", group: "Layout & tabs" },
  views: { section: "workspace", group: "Modules & visibility" },
  features: { section: "workspace", group: "Modules & visibility" },
  keybindings: { section: "workspace", group: "Keybindings" },
  mods: { section: "workspace", group: "Mods" },
  graph: { section: "git", group: "Commit graph" },
  diff: { section: "git", group: "Diff & code" },
  analysis: { section: "git", group: "Analysis" },
  hygiene: { section: "git", group: "Repository hygiene" },
  updates: { section: "system", group: "Updates" },
  permissions: { section: "system", group: "Privacy & permissions" },
  awake: { section: "system", group: "Keep Awake" },
};

export function isSettingsSectionId(value: unknown): value is SettingsSectionId {
  return (
    typeof value === "string" &&
    (SETTINGS_SECTION_IDS as readonly string[]).includes(value)
  );
}

/**
 * Resolves a current or legacy section ID to its consolidated section and
 * optional target group. Returns null for unknown values.
 */
export function resolveSettingsSection(value: unknown): ResolvedSettingsTarget | null {
  if (isSettingsSectionId(value)) {
    return { section: value };
  }
  if (typeof value === "string" && Object.hasOwn(LEGACY_SETTINGS_SECTION_ALIASES, value)) {
    return LEGACY_SETTINGS_SECTION_ALIASES[value];
  }
  return null;
}
