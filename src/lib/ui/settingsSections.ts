import type { HostProfile } from "../platform";
import {
  KEEP_AWAKE_SUMMARY,
  PRIVACY_PERMISSIONS_SUMMARY,
  keepAwakeRailBadge,
  keepAwakeSummary,
  privacyPermissionsSummary,
} from "./platformCopy";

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
 * Returns the host-aware panel summary for a Settings section.
 *
 * `Privacy & Permissions` and `Keep Awake` derive their wording from
 * `HostProfile` capabilities so Windows, Linux, and unknown hosts never see
 * macOS-only summaries.
 */
export function settingsSectionSummary(
  id: SettingsSectionId,
  host: Pick<HostProfile, "os" | "keep_awake" | "macos_bundle_trust">,
): string {
  if (id === "permissions") {
    return privacyPermissionsSummary(host);
  }
  if (id === "awake") {
    return keepAwakeSummary(host);
  }
  return SETTINGS_SECTIONS.find((entry) => entry.id === id)?.summary ?? "";
}

/**
 * Optional muted rail badge for a Settings section on the current host.
 *
 * Keep Awake stays reachable in the rail so non-macOS users can see why it is
 * unavailable rather than wondering if it was removed, while the rail label
 * signals upfront that it is macOS-only.
 */
export function settingsSectionBadge(
  id: SettingsSectionId,
  host: Pick<HostProfile, "keep_awake">,
): string | null {
  if (id === "awake") {
    return keepAwakeRailBadge(host);
  }
  return null;
}
