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
    id: "layout",
    label: "Layout",
    summary: "Which parts of the window frame stay on screen.",
  },
  {
    id: "views",
    label: "Views",
    summary: "Which views the header lists. Hidden ones stay in the command palette.",
  },
  {
    id: "features",
    label: "Features",
    summary: "Turn views, sections and background work off. Unlike Views, this closes every door.",
  },
  {
    id: "mods",
    label: "Mods",
    summary: "Install declarative mods: scoped CSS, palette commands and status-bar slots. A mod stays off until you enable it.",
  },
  {
    id: "terminal",
    label: "Terminal",
    summary: "Dock placement, fonts, scrollback buffers, input, and WebGL rendering.",
  },
  {
    id: "profiles",
    label: "Profiles & Sync",
    summary: "Switch workspace presets or export and import portable settings.",
  },
  {
    id: "graph",
    label: "Commit graph",
    summary: "Graph width, which refs are drawn and the author gutter.",
  },
  {
    id: "diff",
    label: "Diff & code",
    summary: "How a diff opens, and how code is drawn everywhere.",
  },
  {
    id: "analysis",
    label: "Analysis",
    summary: "Work Waylode may run against the repository itself.",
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
      "MCP for agents, the Manvi policy connection, local model servers, and installing the DevMap and Manvi CLIs.",
  },
  {
    id: "permissions",
    label: "Privacy & Permissions",
    summary: PRIVACY_PERMISSIONS_SUMMARY,
  },
  {
    id: "hygiene",
    label: "Repository hygiene",
    summary:
      "Defaults every repository inherits, and the scheduled cleaner's own roots, limits and history.",
  },
  {
    id: "awake",
    label: "Keep Awake",
    summary: KEEP_AWAKE_SUMMARY,
  },
  {
    id: "updates",
    label: "Updates",
    summary: "Whether Waylode checks its own repository for releases.",
  },
];

export function isSettingsSectionId(value: unknown): value is SettingsSectionId {
  return (
    typeof value === "string" &&
    (SETTINGS_SECTION_IDS as readonly string[]).includes(value)
  );
}

/**
 * The five top-level Settings rail categories.
 *
 * Each category groups related sub-sections (`SETTINGS_SECTIONS`) so the left
 * rail stays scannable in five entries while sub-navigation pills inside each
 * category give one-click access to every sub-section and preserve all 16
 * deep-linkable section anchors.
 */
export const SETTINGS_CATEGORY_IDS = [
  "appearance-layout",
  "views-features",
  "git-code",
  "agents-terminal",
  "system-security",
] as const;

export type SettingsCategoryId = (typeof SETTINGS_CATEGORY_IDS)[number];

export interface SettingsCategory {
  readonly id: SettingsCategoryId;
  readonly label: string;
  readonly summary: string;
  readonly sections: readonly SettingsSectionId[];
}

export const SETTINGS_CATEGORIES: readonly SettingsCategory[] = [
  {
    id: "appearance-layout",
    label: "Appearance & Layout",
    summary: "Theme, colors, typography, window chrome, and portable workspace profiles.",
    sections: ["appearance", "layout", "profiles"],
  },
  {
    id: "views-features",
    label: "Views & Features",
    summary: "Header views, disabled features, declarative mods, and custom keybindings.",
    sections: ["views", "features", "mods", "keybindings"],
  },
  {
    id: "git-code",
    label: "Git & Code",
    summary: "Commit graph layout, diff rendering, code display, and automatic repository analysis.",
    sections: ["graph", "diff", "analysis"],
  },
  {
    id: "agents-terminal",
    label: "Agents & Terminal",
    summary: "Coding agents, MCP, Manvi policy, local models, and integrated terminal settings.",
    sections: ["agents", "terminal"],
  },
  {
    id: "system-security",
    label: "System & Security",
    summary: "Privacy, macOS permissions, repository hygiene, Keep Awake, and app updates.",
    sections: ["permissions", "hygiene", "awake", "updates"],
  },
];

export type SettingsTargetId = SettingsSectionId | SettingsCategoryId;

const SECTION_TO_CATEGORY = new Map<SettingsSectionId, SettingsCategory>(
  SETTINGS_CATEGORIES.flatMap((category) =>
    category.sections.map((section) => [section, category] as const),
  ),
);

export function isSettingsCategoryId(value: unknown): value is SettingsCategoryId {
  return (
    typeof value === "string" &&
    (SETTINGS_CATEGORY_IDS as readonly string[]).includes(value)
  );
}

export function categoryForSection(section: SettingsSectionId): SettingsCategory {
  return SECTION_TO_CATEGORY.get(section) ?? SETTINGS_CATEGORIES[0];
}

/**
 * Resolves either a top-level category id or any legacy 16-section id to its
 * consolidated `{ category, section }` pair so `openSettingsSection` deep links
 * and native events continue to land on the exact preference card.
 */
export function resolveSettingsTarget(
  value: unknown,
): { category: SettingsCategoryId; section: SettingsSectionId } | null {
  if (isSettingsSectionId(value)) {
    return { category: categoryForSection(value).id, section: value };
  }
  if (isSettingsCategoryId(value)) {
    const category = SETTINGS_CATEGORIES.find((entry) => entry.id === value);
    if (!category || category.sections.length === 0) return null;
    return { category: category.id, section: category.sections[0] };
  }
  return null;
}
