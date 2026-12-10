import { SETTINGS_CATALOG, type SettingEntry } from "./settingsCatalog";
import type { SettingsSectionId, SettingsSubTabId } from "./settingsSections";

/**
 * The logical groups inside each `(section, subTab)` view, in page order.
 *
 * Used for rail hover tooltips and contract verification that every catalog
 * entry belongs to exactly one group in its own `(section, subTab)`.
 */
export interface SettingsGroup {
  readonly section: SettingsSectionId;
  readonly subTab: SettingsSubTabId;
  /** The group's heading label, and its line in the rail tooltip. */
  readonly label: string;
  /** Catalog ids, in page order. */
  readonly settings: readonly string[];
}

export const SETTINGS_GROUPS: readonly SettingsGroup[] = [
  // --- Appearance ---
  {
    section: "appearance",
    subTab: "theme",
    label: "Theme and wallpaper",
    settings: ["theme", "theme-gallery", "wallpaper", "theme-file"],
  },
  {
    section: "appearance",
    subTab: "theme",
    label: "Brand mark",
    settings: ["appearance.logoStyle", "appearance.logoPalette"],
  },
  { section: "appearance", subTab: "theme", label: "Colors", settings: ["accent"] },
  { section: "appearance", subTab: "theme", label: "Shape", settings: ["corner-style"] },
  {
    section: "appearance",
    subTab: "theme",
    label: "Material",
    settings: ["material-intensity", "float-blur", "background-field", "transparency", "native-glass"],
  },
  { section: "appearance", subTab: "theme", label: "Motion", settings: ["motion", "high-refresh"] },
  { section: "appearance", subTab: "typography", label: "Type", settings: ["ui-scale", "font-ui", "font-mono"] },
  { section: "appearance", subTab: "typography", label: "Density", settings: ["density"] },
  {
    section: "appearance",
    subTab: "interface",
    label: "Interface",
    settings: ["timestamps", "branch-rows", "coach-marks", "walkthrough-replay"],
  },

  // --- Workspace ---
  {
    section: "workspace",
    subTab: "layout",
    label: "Background and startup",
    settings: ["status-icon", "hide-dock", "status-icon-counts", "launch-at-login"],
  },
  { section: "workspace", subTab: "layout", label: "Header", settings: ["header-labels", "diagnostics-button"] },
  {
    section: "workspace",
    subTab: "layout",
    label: "Status bar",
    settings: ["status-bar", "language-bar", "harness-badges"],
  },
  {
    section: "workspace",
    subTab: "layout",
    label: "Repository tabs",
    settings: [
      "repo-tabs",
      "stack-worktree-tabs",
      "collapse-inactive-group-tabs",
      "collapse-inactive-include-shells",
    ],
  },
  {
    section: "workspace",
    subTab: "layout",
    label: "Workspace frame & widgets",
    settings: ["workspace-chrome"],
  },
  { section: "workspace", subTab: "views", label: "Views in the header", settings: ["view-visibility"] },
  { section: "workspace", subTab: "views", label: "Order, sections & surfaces", settings: ["view-sections"] },
  { section: "workspace", subTab: "views", label: "Feature views", settings: ["features-views"] },
  { section: "workspace", subTab: "views", label: "Feature sections", settings: ["features-sections"] },
  { section: "workspace", subTab: "views", label: "Feature surfaces", settings: ["features-surfaces"] },
  { section: "workspace", subTab: "views", label: "Interface elements", settings: ["features-hide"] },
  { section: "workspace", subTab: "views", label: "Background work", settings: ["features-background"] },
  { section: "workspace", subTab: "views", label: "Installed mods & Safe Mode", settings: ["mods-manager"] },
  { section: "workspace", subTab: "keybindings", label: "Keybindings", settings: ["keybindings-editor"] },
  { section: "workspace", subTab: "keybindings", label: "Config export & import", settings: ["config-portability"] },
  { section: "workspace", subTab: "profiles", label: "Workspace presets", settings: ["profiles-presets"] },
  { section: "workspace", subTab: "profiles", label: "Profile export & import", settings: ["profiles-portable"] },

  // --- Code & Git ---
  { section: "code", subTab: "graph", label: "Graph", settings: ["graph-width", "ref-scope"] },
  { section: "code", subTab: "graph", label: "Authors", settings: ["graph-avatars", "github-avatars"] },
  {
    section: "code",
    subTab: "diff",
    label: "Opening a diff",
    settings: ["diff-layout", "diff-wrap", "diff-syntax", "diff-whitespace"],
  },
  { section: "code", subTab: "diff", label: "Code display", settings: ["tab-width", "preferred-editor"] },
  {
    section: "code",
    subTab: "analysis",
    label: "When a repository opens",
    settings: ["auto-github-alerts", "auto-coverage"],
  },
  { section: "code", subTab: "hygiene", label: "Hygiene defaults", settings: ["hygiene-defaults"] },
  { section: "code", subTab: "hygiene", label: "Global build cleaner", settings: ["global-cleaner"] },

  // --- Terminal ---
  { section: "terminal", subTab: "general", label: "Dock & new tab", settings: ["terminal-dock"] },
  { section: "terminal", subTab: "general", label: "Font & scrollback", settings: ["terminal-type"] },
  { section: "terminal", subTab: "general", label: "Input & rendering", settings: ["terminal-input"] },

  // --- Agents ---
  { section: "agents", subTab: "defaults", label: "Agent defaults", settings: ["agent-defaults", "agent-isolation"] },
  {
    section: "agents",
    subTab: "defaults",
    label: "Sessions and limits",
    settings: ["agent-live-runs", "terminal-sessions", "keep-terminals", "agent-shell-reads"],
  },
  { section: "agents", subTab: "defaults", label: "Notifications", settings: ["session-alerts", "bell-asks"] },
  {
    section: "agents",
    subTab: "models",
    label: "Settings files and models",
    settings: ["agent-setting-sources", "agent-models"],
  },
  {
    section: "agents",
    subTab: "models",
    label: "Manvi",
    settings: ["manvi-policy", "local-model-servers", "manvi-steward"],
  },
  { section: "agents", subTab: "models", label: "On-device models", settings: ["apple-intelligence", "lappi"] },
  { section: "agents", subTab: "integrations", label: "Trusted folders", settings: ["trusted-folders"] },
  { section: "agents", subTab: "integrations", label: "DevMap and Manvi", settings: ["external-tools"] },
  { section: "agents", subTab: "integrations", label: "Custom launchers", settings: ["custom-launchers"] },
  { section: "agents", subTab: "integrations", label: "MCP plugin", settings: ["mcp-plugin"] },

  // --- System & Privacy ---
  {
    section: "system",
    subTab: "diagnostics",
    label: "Import and support",
    settings: ["workspace-importer", "diagnostics-bundle", "crash-reports"],
  },
  {
    section: "system",
    subTab: "resources",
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
      "watch-scope",
    ],
  },
  { section: "system", subTab: "awake", label: "Session status", settings: ["awake-session-control"] },
  { section: "system", subTab: "awake", label: "Lid-closed setup", settings: ["awake-setup"] },
  {
    section: "system",
    subTab: "awake",
    label: "Session and screen",
    settings: ["awake-default-duration", "awake-auto-agents", "awake-keep-screen", "awake-tray-countdown"],
  },
  {
    section: "system",
    subTab: "awake",
    label: "Battery and heat",
    settings: ["awake-battery-floors", "awake-thermal-rules"],
  },
  {
    section: "system",
    subTab: "awake",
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
  { section: "system", subTab: "awake", label: "Browser throttling", settings: ["awake-browser-throttling"] },
  { section: "system", subTab: "awake", label: "iPhone Hotspot", settings: ["awake-hotspot"] },
  { section: "system", subTab: "permissions", label: "Install & signing", settings: ["permissions-environment"] },
  { section: "system", subTab: "permissions", label: "System permissions", settings: ["permissions-macos"] },
  { section: "system", subTab: "permissions", label: "Trusted repositories", settings: ["permissions-repo-trust"] },
  { section: "system", subTab: "permissions", label: "Never requested", settings: ["permissions-privacy-label"] },
  { section: "system", subTab: "updates", label: "Releases", settings: ["update-check", "update-betas", "update-now"] },
];

/** One group as the reader can see it right now: only the settings still on screen. */
export interface VisibleGroup {
  readonly label: string;
  readonly subTab: SettingsSubTabId;
  /** Never empty: a group with nothing left to show is dropped, not listed bare. */
  readonly settings: readonly SettingEntry[];
}

const ENTRIES = new Map(SETTINGS_CATALOG.map((entry) => [entry.id, entry]));

/**
 * The groups of one domain (or one sub-tab) that still hold a visible setting.
 */
export function visibleGroups(
  section: SettingsSectionId,
  shown: (id: string) => boolean,
  subTab?: SettingsSubTabId,
): VisibleGroup[] {
  const out: VisibleGroup[] = [];
  for (const group of SETTINGS_GROUPS) {
    if (group.section !== section) continue;
    if (subTab !== undefined && group.subTab !== subTab) continue;
    const settings = group.settings
      .filter(shown)
      .map((id) => ENTRIES.get(id))
      .filter((entry): entry is SettingEntry => entry !== undefined);
    if (settings.length > 0) out.push({ label: group.label, subTab: group.subTab, settings });
  }
  return out;
}

/**
 * Hover text for one group: the group, then each setting it holds on its own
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
 * Hover text for a rail tab: what the domain holds, one line per group, so a
 * reader can find a setting's domain without opening each one in turn.
 */
export function sectionTooltip(label: string, groups: readonly VisibleGroup[]): string {
  return [label, ...groups.map(groupLine)].join("\n");
}
