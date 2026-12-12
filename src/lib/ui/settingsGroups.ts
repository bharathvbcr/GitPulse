import { SETTINGS_CATALOG, type SettingEntry } from "./settingsCatalog";
import type { SettingsSectionId } from "./settingsSections";

/**
 * The groups each Settings page is laid out in, in page order.
 *
 * The catalog answers "which controls exist" and the rail answers "which
 * pages exist". Neither says what a page holds until it is scrolled through,
 * and the long pages (Appearance, Agents, Keep Awake) run to two dozen
 * controls. These groups are the pills across the top of each page and the
 * lines of the rail's hover tooltip.
 *
 * A group is the unit, not a single setting: a pill per control would put
 * thirty pills on Agents. Labels follow the page's own card headings, shortened
 * where a heading is too long for a pill, and name the cards that have no
 * heading. The settings in a group are catalog ids, in the order the page
 * draws them.
 *
 * SettingsModal.test.ts holds this list to the page: every catalog entry is in
 * exactly one group of its own section, and walking the groups in order visits
 * the `data-setting` rows in the order the source stamps them.
 */
export interface SettingsGroup {
  readonly section: SettingsSectionId;
  /** The pill's text, and the group's line in the rail tooltip. */
  readonly label: string;
  /** Catalog ids, in page order. */
  readonly settings: readonly string[];
}

export const SETTINGS_GROUPS: readonly SettingsGroup[] = [
  // Appearance
  { section: "appearance", label: "Theme and wallpaper", settings: ["theme", "contrast", "theme-gallery", "wallpaper", "theme-file"] },
  { section: "appearance", label: "Brand mark", settings: ["appearance.logoStyle", "appearance.logoPalette"] },
  { section: "appearance", label: "Colors", settings: ["accent"] },
  { section: "appearance", label: "Type", settings: ["ui-scale", "font-ui", "font-mono"] },
  { section: "appearance", label: "Shape", settings: ["corner-style"] },
  {
    section: "appearance",
    label: "Material",
    settings: ["material-intensity", "float-blur", "background-field", "transparency", "native-glass"],
  },
  { section: "appearance", label: "Motion", settings: ["motion", "high-refresh"] },
  { section: "appearance", label: "Density", settings: ["density"] },
  { section: "appearance", label: "Interface", settings: ["timestamps", "branch-rows", "coach-marks", "walkthrough-replay"] },

  // Workspace (merged layout, views, features)
  {
    section: "workspace",
    label: "Background and startup",
    settings: ["status-icon", "hide-dock", "status-icon-counts", "launch-at-login"],
  },
  { section: "workspace", label: "Header", settings: ["header-labels", "diagnostics-button"] },
  { section: "workspace", label: "Status bar", settings: ["status-bar", "language-bar", "harness-badges"] },
  {
    section: "workspace",
    label: "Repository tabs",
    settings: ["repo-tabs", "stack-worktree-tabs", "collapse-inactive-group-tabs", "collapse-inactive-include-shells"],
  },
  { section: "workspace", label: "Frame & widgets", settings: ["workspace-chrome"] },
  { section: "workspace", label: "Visibility", settings: ["view-visibility", "features-hide"] },
  { section: "workspace", label: "Order, sections & surfaces", settings: ["view-sections"] },
  { section: "workspace", label: "Feature toggles", settings: ["features-views", "features-sections", "features-surfaces"] },
  { section: "workspace", label: "Background work", settings: ["features-background"] },

  // Git & Code (merged graph, diff, analysis, hygiene)
  { section: "git-code", label: "Graph", settings: ["graph-width", "ref-scope"] },
  { section: "git-code", label: "Authors", settings: ["graph-avatars", "github-avatars"] },
  { section: "git-code", label: "Opening a diff", settings: ["diff-layout", "diff-wrap", "diff-syntax", "diff-whitespace"] },
  { section: "git-code", label: "Code display", settings: ["tab-width", "preferred-editor"] },
  { section: "git-code", label: "Analysis", settings: ["auto-github-alerts", "auto-coverage", "coverage-thresholds"] },
  { section: "git-code", label: "Hygiene", settings: ["default-clone-dir", "hygiene-defaults", "global-cleaner"] },

  // Terminal
  { section: "terminal", label: "Dock & new tab", settings: ["terminal-dock"] },
  { section: "terminal", label: "Display & palette", settings: ["terminal-display"] },
  { section: "terminal", label: "Font & scrollback", settings: ["terminal-type"] },
  { section: "terminal", label: "Input & rendering", settings: ["terminal-input"] },

  // Agents
  { section: "agents", label: "Agent defaults", settings: ["agent-defaults", "agent-isolation"] },
  { section: "agents", label: "Turn checkpoints", settings: ["turn-checkpoints", "turn-checkpoint-policy"] },
  {
    section: "agents",
    label: "Sessions and limits",
    settings: ["agent-live-runs", "terminal-sessions", "keep-terminals", "agent-shell-reads"],
  },
  { section: "agents", label: "Spend breakers", settings: ["spend-breakers"] },
  { section: "agents", label: "Notifications", settings: ["session-alerts", "bell-asks"] },
  { section: "agents", label: "Settings files and models", settings: ["agent-setting-sources", "agent-models"] },
  { section: "agents", label: "Custom launchers", settings: ["custom-launchers"] },
  { section: "agents", label: "Manvi", settings: ["manvi-policy", "local-model-servers", "manvi-steward"] },
  { section: "agents", label: "On-device models", settings: ["apple-intelligence"] },
  { section: "agents", label: "Trust and plugins", settings: ["trusted-folders", "mcp-plugin"] },
  { section: "agents", label: "DevMap and Manvi", settings: ["external-tools"] },

  // Keybindings & Sync (merged keybindings, profiles, updates)
  { section: "keybindings-sync", label: "Keybindings", settings: ["keybindings-editor"] },
  { section: "keybindings-sync", label: "Config export & import", settings: ["config-portability"] },
  { section: "keybindings-sync", label: "Workspace presets", settings: ["profiles-presets"] },
  { section: "keybindings-sync", label: "Profile export & import", settings: ["profiles-portable"] },
  {
    section: "keybindings-sync",
    label: "Releases & Network",
    settings: ["offline-mode", "update-check", "update-betas", "update-now"],
  },

  // System & Privacy (merged permissions + import/support)
  { section: "system-privacy", label: "Install & signing", settings: ["permissions-environment"] },
  { section: "system-privacy", label: "System permissions", settings: ["permissions-macos"] },
  { section: "system-privacy", label: "Trusted repositories", settings: ["permissions-repo-trust"] },
  { section: "system-privacy", label: "Never requested", settings: ["permissions-privacy-label"] },
  { section: "system-privacy", label: "Import and support", settings: ["workspace-importer", "diagnostics-bundle", "audit-export", "crash-reports"] },

  // Advanced: Keep Awake
  { section: "awake", label: "Session status", settings: ["awake-session-control"] },
  { section: "awake", label: "Lid-closed setup", settings: ["awake-setup"] },
  {
    section: "awake",
    label: "Session and screen",
    settings: ["awake-default-duration", "awake-auto-agents", "awake-keep-screen", "awake-tray-countdown"],
  },
  {
    section: "awake",
    label: "When the lid closes",
    settings: [
      "awake-darken-display",
      "awake-lock-screen",
      "awake-mute-audio",
      "awake-low-power",
      "awake-freeze-apps",
      "awake-docker-rule",
      "awake-app-nap",
    ],
  },
  { section: "awake", label: "Battery and heat", settings: ["awake-battery-floors", "awake-thermal-rules"] },
  { section: "awake", label: "Browser throttling", settings: ["awake-browser-throttling"] },
  { section: "awake", label: "iPhone Hotspot", settings: ["awake-hotspot"] },

  // Advanced: Mods
  { section: "mods", label: "Installed mods & Safe Mode", settings: ["mods-manager"] },

  // Advanced: Host Load & Lappi
  { section: "host-load", label: "Lappi", settings: ["lappi"] },
  {
    section: "host-load",
    label: "Host load",
    settings: [
      "host-load",
      "idle-memory",
      "host-load-swap",
      "host-load-compressor",
      "host-load-cpu",
      "host-load-thermal",
      "host-load-battery",
      "host-load-disk",
      "host-load-disk-fill",
      "host-load-disk-coverage",
    ],
  },
  { section: "host-load", label: "Watch scope", settings: ["watch-scope"] },

  // Advanced: Remote Control
  {
    section: "remote",
    label: "Connection & daemon",
    settings: ["remote-control-enable", "remote-relay-config"],
  },
  { section: "remote", label: "Trust anchors", settings: ["remote-trust-anchors"] },
  {
    section: "remote",
    label: "Mobile pairing",
    settings: ["remote-pairing-qr", "remote-paired-devices"],
  },
  { section: "remote", label: "Terminal consent", settings: ["remote-pty-consent"] },
];

/** One group as the reader can see it right now: only the settings still on screen. */
export interface VisibleGroup {
  readonly label: string;
  /** Never empty: a group with nothing left to show is dropped, not listed bare. */
  readonly settings: readonly SettingEntry[];
}

const ENTRIES = new Map(SETTINGS_CATALOG.map((entry) => [entry.id, entry]));

/**
 * The groups of one page that still hold a visible setting.
 *
 * `shown` is the modal's own gate (search filter and host support), so a pill
 * never points at a card the page has hidden, and a search narrows the pills
 * and the tooltip the same way it narrows the rows.
 */
export function visibleGroups(
  section: SettingsSectionId,
  shown: (id: string) => boolean,
): VisibleGroup[] {
  const out: VisibleGroup[] = [];
  for (const group of SETTINGS_GROUPS) {
    if (group.section !== section) continue;
    const settings = group.settings
      .filter(shown)
      .map((id) => ENTRIES.get(id))
      .filter((entry): entry is SettingEntry => entry !== undefined);
    if (settings.length > 0) out.push({ label: group.label, settings });
  }
  return out;
}

/**
 * Hover text for one pill: the group, then each setting it holds on its own
 * line. A group of one is that setting's own label, so "Density" does not read
 * as a heading over a list of itself.
 */
export function groupTooltip(group: VisibleGroup): string {
  if (group.settings.length === 1) return group.settings[0].label;
  return [group.label, ...group.settings.map((entry) => `• ${entry.label}`)].join("\n");
}

/** One line of a rail tooltip: a group and its settings, or a lone setting by its own name. */
function groupLine(group: VisibleGroup): string {
  if (group.settings.length === 1) return group.settings[0].label;
  return `${group.label}: ${group.settings.map((entry) => entry.label).join(", ")}`;
}

/**
 * Hover text for a rail tab: what the page holds, one line per group, so a
 * reader can find a setting's page without opening each one in turn.
 *
 * No count: a catalog entry can be one switch or a card of twenty controls
 * (Terminal is one entry), so a number would mislead more than it told.
 */
export function sectionTooltip(label: string, groups: readonly VisibleGroup[]): string {
  return [label, ...groups.map(groupLine)].join("\n");
}
