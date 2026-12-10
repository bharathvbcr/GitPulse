import { KEEP_AWAKE_SUMMARY, PRIVACY_PERMISSIONS_SUMMARY } from "./platformCopy";

/**
 * The Settings modal's 6 core domains.
 *
 * One catalog so the rail, the sub-tab bar, the panel switch, the legacy
 * deep-link resolver and the contract tests all derive from the same list.
 */
export const SETTINGS_SECTION_IDS = [
  "appearance",
  "workspace",
  "code",
  "terminal",
  "agents",
  "system",
] as const;

export type SettingsSectionId = (typeof SETTINGS_SECTION_IDS)[number];

export const SETTINGS_SUBTAB_IDS = [
  // appearance
  "theme",
  "typography",
  "interface",
  // workspace
  "layout",
  "views",
  "keybindings",
  "profiles",
  // code
  "graph",
  "diff",
  "analysis",
  "hygiene",
  // terminal
  "general",
  // agents
  "defaults",
  "models",
  "integrations",
  // system
  "diagnostics",
  "resources",
  "awake",
  "permissions",
  "updates",
] as const;

export type SettingsSubTabId = (typeof SETTINGS_SUBTAB_IDS)[number];

export interface SettingsSubTab {
  readonly id: SettingsSubTabId;
  /** Sub-tab label and sub-panel heading. */
  readonly label: string;
  /** One line under the sub-panel heading saying what the sub-tab covers. */
  readonly summary: string;
}

export interface SettingsSection {
  readonly id: SettingsSectionId;
  /** Rail entry and fallback panel heading. */
  readonly label: string;
  /** One line saying what the domain covers. */
  readonly summary: string;
  /** Inline sub-tabs for this domain. Domains with >1 render a horizontal sub-tab bar. */
  readonly subTabs: readonly SettingsSubTab[];
}

export const SETTINGS_SECTIONS: readonly SettingsSection[] = [
  {
    id: "appearance",
    label: "Appearance",
    summary: "Theme, colors, typography, material, motion, and interface density.",
    subTabs: [
      {
        id: "theme",
        label: "Theme & Style",
        summary: "Theme presets, wallpaper, brand mark, accent colors, shape, material, and motion.",
      },
      {
        id: "typography",
        label: "Typography & Density",
        summary: "Text size, interface and code fonts, and row density.",
      },
      {
        id: "interface",
        label: "Interface",
        summary: "Timestamps, sidebar branch rows, coach marks, and guided walkthrough.",
      },
    ],
  },
  {
    id: "workspace",
    label: "Workspace",
    summary: "Window frame, view visibility, features, keybindings, profiles, and mods.",
    subTabs: [
      {
        id: "layout",
        label: "Frame & Layout",
        summary: "Menu bar status icon, header, status bar, repository tabs, and workspace chrome.",
      },
      {
        id: "views",
        label: "Views & Features",
        summary: "Header view visibility, section order, feature toggles, background work, and mods.",
      },
      {
        id: "keybindings",
        label: "Keybindings",
        summary: "Custom keymaps, Vim triage preset, tmux leader key, and dotfile config export/import.",
      },
      {
        id: "profiles",
        label: "Profiles & Sync",
        summary: "Switch workspace presets or export and import portable settings.",
      },
    ],
  },
  {
    id: "code",
    label: "Code & Git",
    summary: "Commit graph, diff defaults, repository analysis, and build hygiene.",
    subTabs: [
      {
        id: "graph",
        label: "Commit Graph",
        summary: "Graph width, which refs are drawn, and the author gutter.",
      },
      {
        id: "diff",
        label: "Diff & Code",
        summary: "How a diff opens, and how code is drawn everywhere.",
      },
      {
        id: "analysis",
        label: "Analysis",
        summary: "Work Waylode may run against the repository itself.",
      },
      {
        id: "hygiene",
        label: "Repository Hygiene",
        summary:
          "Defaults every repository inherits, and the scheduled cleaner's own roots, limits and history.",
      },
    ],
  },
  {
    id: "terminal",
    label: "Terminal",
    summary: "Dock placement, default launcher, typography, scrollback, input, and WebGL rendering.",
    subTabs: [
      {
        id: "general",
        label: "Terminal",
        summary: "Dock placement, default launcher, typography, scrollback, input, and WebGL rendering.",
      },
    ],
  },
  {
    id: "agents",
    label: "Agents",
    summary:
      "Agent launch defaults, sessions, models, Manvi policy connection, local model servers, and CLI integrations.",
    subTabs: [
      {
        id: "defaults",
        label: "Defaults & Sessions",
        summary: "Agent launch defaults, runtime isolation, session limits, and notifications.",
      },
      {
        id: "models",
        label: "Models & Manvi",
        summary: "Settings files, agent models, Manvi policy, local model servers, steward, and on-device models.",
      },
      {
        id: "integrations",
        label: "Integrations & Launchers",
        summary: "Trusted folders, DevMap and Manvi CLIs, custom launchers, and MCP plugin manifests.",
      },
    ],
  },
  {
    id: "system",
    label: "System & Privacy",
    summary: "Diagnostics, host resources, Keep Awake, privacy permissions, and updates.",
    subTabs: [
      {
        id: "diagnostics",
        label: "Diagnostics & Support",
        summary: "Import workspaces, export diagnostics bundles, and manage crash reporting.",
      },
      {
        id: "resources",
        label: "Host Resources",
        summary: "Resource profile, idle memory efficiency, host load thresholds, and watch scope.",
      },
      {
        id: "awake",
        label: "Keep Awake",
        summary: KEEP_AWAKE_SUMMARY,
      },
      {
        id: "permissions",
        label: "Privacy & Permissions",
        summary: PRIVACY_PERMISSIONS_SUMMARY,
      },
      {
        id: "updates",
        label: "Updates",
        summary: "Whether Waylode checks its own repository for releases.",
      },
    ],
  },
];

export const LEGACY_SETTINGS_SECTION_IDS = [
  "appearance",
  "layout",
  "views",
  "features",
  "mods",
  "terminal",
  "profiles",
  "graph",
  "diff",
  "analysis",
  "keybindings",
  "agents",
  "permissions",
  "hygiene",
  "awake",
  "updates",
] as const;

export type LegacySettingsSectionId = (typeof LEGACY_SETTINGS_SECTION_IDS)[number];

export interface ResolvedSettingsTarget {
  readonly section: SettingsSectionId;
  readonly subTab: SettingsSubTabId;
  /** Optional Advanced disclosure drawer to expand automatically on open. */
  readonly disclosure?: string;
}

/**
 * Maps all 16 legacy section IDs to their new `(section, subTab)` destination
 * so existing `waylode:open-settings` events, palette commands, and native menu
 * triggers continue landing on the exact right pane.
 */
export const LEGACY_SECTION_MAP: Readonly<Record<LegacySettingsSectionId, ResolvedSettingsTarget>> = {
  appearance: { section: "appearance", subTab: "theme" },
  layout: { section: "workspace", subTab: "layout" },
  views: { section: "workspace", subTab: "views" },
  features: { section: "workspace", subTab: "views" },
  mods: { section: "workspace", subTab: "views", disclosure: "mods" },
  terminal: { section: "terminal", subTab: "general" },
  profiles: { section: "workspace", subTab: "profiles" },
  graph: { section: "code", subTab: "graph" },
  diff: { section: "code", subTab: "diff" },
  analysis: { section: "code", subTab: "analysis" },
  keybindings: { section: "workspace", subTab: "keybindings" },
  agents: { section: "agents", subTab: "defaults" },
  permissions: { section: "system", subTab: "permissions" },
  hygiene: { section: "code", subTab: "hygiene" },
  awake: { section: "system", subTab: "awake" },
  updates: { section: "system", subTab: "updates" },
};

const SECTION_BY_ID = new Map<SettingsSectionId, SettingsSection>(
  SETTINGS_SECTIONS.map((section) => [section.id, section]),
);

export function getSettingsSection(id: SettingsSectionId): SettingsSection {
  return SECTION_BY_ID.get(id) ?? SETTINGS_SECTIONS[0];
}

export function defaultSubTabFor(section: SettingsSectionId): SettingsSubTabId {
  return getSettingsSection(section).subTabs[0].id;
}

export function isSubTabOf(section: SettingsSectionId, value: unknown): value is SettingsSubTabId {
  if (typeof value !== "string") return false;
  return getSettingsSection(section).subTabs.some((tab) => tab.id === value);
}

export function isSettingsSectionId(value: unknown): value is SettingsSectionId {
  return (
    typeof value === "string" &&
    (SETTINGS_SECTION_IDS as readonly string[]).includes(value)
  );
}

/**
 * Resolves either a current 6-domain section ID (with optional explicit subTab)
 * or any of the 16 legacy section IDs into a canonical `(section, subTab)` pair.
 */
export function resolveSettingsTarget(
  section: unknown,
  subTab?: unknown,
): ResolvedSettingsTarget | null {
  if (typeof section !== "string" || section.length === 0) return null;
  if (isSettingsSectionId(section)) {
    const resolvedSubTab = isSubTabOf(section, subTab)
      ? subTab
      : defaultSubTabFor(section);
    return { section, subTab: resolvedSubTab };
  }
  const legacy = (LEGACY_SECTION_MAP as Record<string, ResolvedSettingsTarget | undefined>)[section];
  if (legacy) {
    if (isSubTabOf(legacy.section, subTab)) {
      return { section: legacy.section, subTab, disclosure: legacy.disclosure };
    }
    return legacy;
  }
  return null;
}
