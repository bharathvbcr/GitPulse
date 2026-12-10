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
export const PRIMARY_SETTINGS_SECTION_IDS = [
  "appearance",
  "workspace",
  "git-code",
  "terminal",
  "agents",
  "keybindings-sync",
  "system-privacy",
] as const;

export const ADVANCED_SETTINGS_SECTION_IDS = [
  "awake",
  "mods",
  "host-load",
  "remote",
] as const;

export const SETTINGS_SECTION_IDS = [
  ...PRIMARY_SETTINGS_SECTION_IDS,
  ...ADVANCED_SETTINGS_SECTION_IDS,
] as const;

export type PrimarySettingsSectionId = (typeof PRIMARY_SETTINGS_SECTION_IDS)[number];
export type AdvancedSettingsSectionId = (typeof ADVANCED_SETTINGS_SECTION_IDS)[number];
export type SettingsSectionId = (typeof SETTINGS_SECTION_IDS)[number];

export interface SettingsSection {
  readonly id: SettingsSectionId;
  /** Rail entry and panel heading. */
  readonly label: string;
  /** One line under the panel heading saying what the category covers. */
  readonly summary: string;
  /** True when the section lives inside the collapsed Advanced rail group. */
  readonly advanced?: boolean;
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
    summary: "Window frame, header views, visibility, and feature toggles.",
  },
  {
    id: "git-code",
    label: "Git & Code",
    summary: "Commit graph, diff defaults, code display, repository analysis, and hygiene.",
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
    id: "keybindings-sync",
    label: "Keybindings & Sync",
    summary: "Custom keymaps, workspace presets, portable config export/import, and release updates.",
  },
  {
    id: "system-privacy",
    label: "System & Privacy",
    summary: PRIVACY_PERMISSIONS_SUMMARY,
  },
  {
    id: "awake",
    label: "Keep Awake",
    summary: KEEP_AWAKE_SUMMARY,
    advanced: true,
  },
  {
    id: "mods",
    label: "Mods",
    summary: "Install declarative mods: scoped CSS, palette commands and status-bar slots. A mod stays off until you enable it.",
    advanced: true,
  },
  {
    id: "host-load",
    label: "Host Load & Lappi",
    summary: "Host load governor, idle memory shedding, file watch scope, and the Lappi local decision model.",
    advanced: true,
  },
  {
    id: "remote",
    label: "Remote Control",
    summary:
      "End-to-end encrypted mobile relay daemon, OS keychain trust anchors, device pairing, and time-bounded interactive terminal input consent.",
    advanced: true,
  },
];

export const PRIMARY_SETTINGS_SECTIONS: readonly SettingsSection[] = SETTINGS_SECTIONS.filter(
  (section) => !section.advanced,
);

export const ADVANCED_SETTINGS_SECTIONS: readonly SettingsSection[] = SETTINGS_SECTIONS.filter(
  (section) => Boolean(section.advanced),
);

export function isSettingsSectionId(value: unknown): value is SettingsSectionId {
  return (
    typeof value === "string" &&
    (SETTINGS_SECTION_IDS as readonly string[]).includes(value)
  );
}

/**
 * Returns the host-aware panel summary for a Settings section.
 *
 * `System & Privacy` (which holds Privacy & Permissions) and `Keep Awake`
 * derive their wording from `HostProfile` capabilities so Windows, Linux, and
 * unknown hosts never see macOS-only summaries.
 */
export function settingsSectionSummary(
  id: SettingsSectionId,
  host: Pick<HostProfile, "os" | "keep_awake" | "macos_bundle_trust">,
): string {
  if (id === "system-privacy") {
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

export function isAdvancedSettingsSection(id: SettingsSectionId): boolean {
  return (ADVANCED_SETTINGS_SECTION_IDS as readonly string[]).includes(id);
}

export interface ResolvedSettingsSection {
  readonly section: SettingsSectionId;
  /** Optional `data-setting` target to scroll to when a legacy section maps into a merged panel. */
  readonly targetSetting?: string;
}

/**
 * Legacy section IDs from before the 7-category + Advanced consolidation.
 * Existing callers (palette commands, native events, deep links) keep working
 * and land directly on the matching subsection.
 */
export const LEGACY_SETTINGS_SECTION_MAP: Readonly<Record<string, ResolvedSettingsSection>> = {
  layout: { section: "workspace", targetSetting: "status-icon" },
  views: { section: "workspace", targetSetting: "view-visibility" },
  features: { section: "workspace", targetSetting: "features-views" },
  graph: { section: "git-code", targetSetting: "graph-width" },
  diff: { section: "git-code", targetSetting: "diff-layout" },
  analysis: { section: "git-code", targetSetting: "auto-github-alerts" },
  hygiene: { section: "git-code", targetSetting: "hygiene-defaults" },
  keybindings: { section: "keybindings-sync", targetSetting: "keybindings-editor" },
  profiles: { section: "keybindings-sync", targetSetting: "profiles-presets" },
  updates: { section: "keybindings-sync", targetSetting: "update-check" },
  permissions: { section: "system-privacy", targetSetting: "permissions-environment" },
  awake: { section: "awake" },
  mods: { section: "mods" },
};

/**
 * Resolves either a current `SettingsSectionId` or a legacy section ID to its
 * consolidated section and optional target setting.
 */
export function resolveSettingsSection(value: unknown): ResolvedSettingsSection | null {
  if (typeof value !== "string") return null;
  if (isSettingsSectionId(value)) return { section: value };
  return LEGACY_SETTINGS_SECTION_MAP[value] ?? null;
}
