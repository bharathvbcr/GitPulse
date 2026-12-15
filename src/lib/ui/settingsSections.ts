/**
 * The Settings modal's flat 8-category rail.
 *
 * One catalog so the rail, the panel switch, legacy alias resolution, and the
 * contract tests all derive from the same list: adding a category here and its
 * panel branch is the whole change, and a category without a panel fails the
 * test rather than rendering an empty pane.
 */
export const SETTINGS_SECTION_IDS = [
  "appearance",
  "workspace",
  "terminal",
  "git",
  "agents",
  "profiles",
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
    label: "Appearance",
    summary: "Theme, colors, type, shape, material, motion and density.",
  },
  {
    id: "workspace",
    label: "Modules & Workspace",
    summary: "Control optional views, background indexing, and window layout from one place.",
  },
  {
    id: "terminal",
    label: "Terminal",
    summary: "Dock placement, fonts, scrollback buffers, input, and WebGL rendering.",
  },
  {
    id: "git",
    label: "Git & Diff",
    summary: "Commit graph, diff display, code formatting, and repository hygiene.",
  },
  {
    id: "agents",
    label: "Agents & Tools",
    summary:
      "MCP for agents, Manvi policy, local model servers, external CLIs, and declarative mods.",
  },
  {
    id: "profiles",
    label: "Profiles & Sync",
    summary: "Switch workspace presets, manage saved profiles, or export and import portable settings.",
  },
  {
    id: "keybindings",
    label: "Keybindings",
    summary: "Custom keymaps, Vim triage preset, tmux leader key, and dotfile config export/import.",
  },
  {
    id: "system",
    label: "System & Privacy",
    summary: "System permissions, repository trust, Keep Awake, and release updates.",
  },
];

export interface SettingsSectionTarget {
  readonly section: SettingsSectionId;
  /** Optional group pill label to scroll to when opened via a legacy alias. */
  readonly group?: string;
}

/**
 * Backward-compatible alias map for retired 16-category section IDs used in
 * shortcuts, command palette entries, native menus, and deep links.
 */
export const LEGACY_SETTINGS_SECTION_ALIASES = {
  layout: { section: "workspace", group: "Window frame" },
  views: { section: "workspace", group: "Views & order" },
  features: { section: "workspace", group: "Modules & background work" },
  analysis: { section: "workspace", group: "Repository startup" },
  mods: { section: "agents", group: "Installed mods & Safe Mode" },
  graph: { section: "git", group: "Graph" },
  diff: { section: "git", group: "Opening a diff" },
  hygiene: { section: "git", group: "Hygiene defaults" },
  permissions: { section: "system", group: "Install & signing" },
  awake: { section: "system", group: "Session status" },
  updates: { section: "system", group: "Releases" },
} as const satisfies Readonly<Record<string, SettingsSectionTarget>>;

export type LegacySettingsSectionId = keyof typeof LEGACY_SETTINGS_SECTION_ALIASES;
export type SettingsSectionInput = SettingsSectionId | LegacySettingsSectionId;

export function isSettingsSectionId(value: unknown): value is SettingsSectionId {
  return (
    typeof value === "string" &&
    (SETTINGS_SECTION_IDS as readonly string[]).includes(value)
  );
}

/**
 * Resolves either a canonical 8-category section ID or a retired legacy ID
 * into its target section (and optional group pill to scroll into view).
 */
export function resolveSettingsSection(value: unknown): SettingsSectionTarget | null {
  if (isSettingsSectionId(value)) {
    return { section: value };
  }
  if (
    typeof value === "string" &&
    Object.hasOwn(LEGACY_SETTINGS_SECTION_ALIASES, value)
  ) {
    return LEGACY_SETTINGS_SECTION_ALIASES[value as LegacySettingsSectionId];
  }
  return null;
}
