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
  "keybindings",
  "agents",
  "system",
  "permissions",
  "updates",
] as const;

export type SettingsSectionId = (typeof SETTINGS_SECTION_IDS)[number];

export interface SettingsSubTab {
  readonly id: string;
  readonly label: string;
}

export interface SettingsSection {
  readonly id: SettingsSectionId;
  /** Rail entry and panel heading. */
  readonly label: string;
  /** One line under the panel heading saying what the category covers. */
  readonly summary: string;
  /** Horizontal sub-tabs for multi-domain categories. */
  readonly subTabs?: readonly SettingsSubTab[];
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
    summary: "Window frame, visible views, features, mods, and portable profiles.",
    subTabs: [
      { id: "layout", label: "Layout" },
      { id: "views", label: "Views" },
      { id: "features", label: "Features" },
      { id: "mods", label: "Mods" },
      { id: "profiles", label: "Profiles & sync" },
    ],
  },
  {
    id: "git",
    label: "Git & code",
    summary: "Commit graph, diff display, repository analysis, and build hygiene.",
    subTabs: [
      { id: "graph", label: "Commit graph" },
      { id: "diff", label: "Diff & code" },
      { id: "analysis", label: "Analysis" },
      { id: "hygiene", label: "Repository hygiene" },
    ],
  },
  {
    id: "terminal",
    label: "Terminal",
    summary: "Dock placement, fonts, scrollback buffers, input, and WebGL rendering.",
  },
  {
    id: "keybindings",
    label: "Keybindings",
    summary: "Custom keymaps, Vim triage preset, tmux leader key, and dotfile config export/import.",
  },
  {
    id: "agents",
    label: "Agents",
    summary:
      "Agent defaults, sessions, models, launchers, Manvi policy connection, local model servers, and installing the DevMap and Manvi CLIs.",
  },
  {
    id: "system",
    label: "System & performance",
    summary: `Host load thresholds, idle memory efficiency, file watching, and Keep Awake. ${KEEP_AWAKE_SUMMARY}`,
    subTabs: [
      { id: "host-load", label: "Host load" },
      { id: "awake", label: "Keep awake" },
    ],
  },
  {
    id: "permissions",
    label: "Privacy & permissions",
    summary: PRIVACY_PERMISSIONS_SUMMARY,
  },
  {
    id: "updates",
    label: "Updates & support",
    summary: "Release checks, workspace import, redacted diagnostics, and crash reports.",
    subTabs: [
      { id: "releases", label: "Releases" },
      { id: "support", label: "Support & import" },
    ],
  },
];

export interface SettingsDestination {
  readonly section: SettingsSectionId;
  readonly subTab?: string;
}

/**
 * Maps retired top-level section IDs to their merged category and sub-tab so
 * deep-links, tray events, and command palette entries keep landing cleanly.
 */
export const LEGACY_SECTION_ALIASES: Readonly<Record<string, SettingsDestination>> = {
  layout: { section: "workspace", subTab: "layout" },
  views: { section: "workspace", subTab: "views" },
  features: { section: "workspace", subTab: "features" },
  mods: { section: "workspace", subTab: "mods" },
  profiles: { section: "workspace", subTab: "profiles" },
  graph: { section: "git", subTab: "graph" },
  diff: { section: "git", subTab: "diff" },
  analysis: { section: "git", subTab: "analysis" },
  hygiene: { section: "git", subTab: "hygiene" },
  awake: { section: "system", subTab: "awake" },
};

export function isSettingsSectionId(value: unknown): value is SettingsSectionId {
  return (
    typeof value === "string" &&
    (SETTINGS_SECTION_IDS as readonly string[]).includes(value)
  );
}

/**
 * Resolves either a current `SettingsSectionId` or a legacy section alias into
 * its target merged category and sub-tab.
 */
export function resolveSettingsSection(value: unknown): SettingsDestination | null {
  if (typeof value !== "string") return null;
  if (isSettingsSectionId(value)) {
    const def = SETTINGS_SECTIONS.find((entry) => entry.id === value);
    return def?.subTabs?.length
      ? { section: value, subTab: def.subTabs[0].id }
      : { section: value };
  }
  return LEGACY_SECTION_ALIASES[value] ?? null;
}
