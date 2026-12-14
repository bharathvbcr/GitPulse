import {
  SETTINGS_SECTIONS,
  type SettingsSectionId,
} from "./settingsSections";
import type { InterfacePrefs } from "../stores/interfaceStore";
import type { ThemePreference } from "../stores/themeStore";

const DEFAULT_VIEW_ORDER = "work,mavi,code,history,insights";

/**
 * A host capability a setting cannot work without.
 *
 * Named rather than boolean so the reason a control is absent is legible at the
 * definition, and so the check is made once here instead of as a platform
 * conditional scattered through the modal's markup.
 */
export type SettingRequirement =
  | "dockHiding"
  | "appleIntelligence"
  | "macos"
  | "nativeMaterial"
  | "liquidGlass"
  | "highRefresh";

export type SettingControlKind =
  | "switch"
  | "segment"
  | "select"
  | "number"
  | "range"
  | "custom";

export type SettingValueType = "boolean" | "enum" | "number" | "string" | "custom";

export interface SettingOption {
  readonly value: string | number;
  readonly label: string;
}

export interface SettingEntry {
  /** Stable DOM identifier stamped on the row as `data-setting`. */
  readonly id: string;
  /** Canonical dotted key inside `<config_dir>/settings.json`. */
  readonly key: string;
  /** Flattened 7-section domain category. */
  readonly section: SettingsSectionId;
  /** Group heading within `section` (drives `SETTINGS_GROUPS` and jump pills). */
  readonly group: string;
  /** The control's own label, as the reader sees it. */
  readonly label: string;
  /** Optional explicit aria-label for switches/segments (falls back to `label`). */
  readonly ariaLabel?: string;
  /** Optional concise description shown beneath the label in schema-driven rows. */
  readonly description?: string;
  /**
   * Words a reader might search that the label does not contain — synonyms,
   * the vocabulary of other Git clients, and the thing the setting affects.
   */
  readonly keywords: string;
  /** Value kind for schema validation & modified-diff comparison. */
  readonly type: SettingValueType;
  /** Control widget kind rendered by `SchemaSettingRow` (or `"custom"` for rich cards). */
  readonly control: SettingControlKind;
  /** Canonical default value (when tracked in `interfaceStore` or `themeStore`). */
  readonly defaultValue?: unknown;
  /** Backing field in `InterfacePrefs` when stored in `interfaceStore`. */
  readonly prefKey?: keyof InterfacePrefs;
  /** Enum options for `"segment"` or `"select"` controls. */
  readonly options?: readonly SettingOption[];
  /** Numeric bounds for `"number"` / `"range"` controls. */
  readonly min?: number;
  readonly max?: number;
  readonly step?: number;
  readonly unit?: string;
  /**
   * Host capability this setting needs. Absent means every host has it.
   *
   * A setting whose requirement is unmet is hidden rather than disabled: a
   * greyed switch invites a reader to hunt for what would enable it, and on a
   * platform where the implementing code does not exist, nothing will.
   */
  readonly requires?: SettingRequirement;
}

/**
 * Declarative schema registry for every individual setting in Waylode.
 *
 * Every entry defines:
 * - its canonical `key` in `<config_dir>/settings.json`,
 * - its flattened `section` (one of 7) and `group` heading,
 * - its `type`, `control`, `defaultValue`, and optional `prefKey`,
 * - its `id` (stamped as `data-setting` in the DOM and checked in both
 *   directions by `SettingsModal.test.ts`).
 *
 * Zero duplicate controls: every setting lives in exactly one section.
 */
export const SETTINGS_CATALOG: readonly SettingEntry[] = [
  // =========================================================================
  // 1. APPEARANCE & LAYOUT
  // =========================================================================
  {
    id: "theme",
    key: "theme.mode",
    section: "appearance",
    group: "Theme & Wallpaper",
    label: "Theme",
    keywords: "dark light system appearance colour color scheme night mode",
    type: "enum",
    control: "custom",
    defaultValue: "system",
  },
  {
    id: "theme-gallery",
    key: "interface.customTheme",
    section: "appearance",
    group: "Theme & Wallpaper",
    label: "Theme presets",
    keywords:
      "theme presets gallery templates skins looks hud neural reactor pure black oled amoled crimson red phosphor green synthwave paper amber crt blueprint midnight ide arctic solar dark daylight developer editor nebula orbital neon city hyperspace sci-fi space default remove clear reset no theme current look",
    type: "custom",
    control: "custom",
    defaultValue: null,
    prefKey: "customTheme",
  },
  {
    id: "wallpaper",
    key: "interface.backdrop",
    section: "appearance",
    group: "Theme & Wallpaper",
    label: "Wallpaper",
    keywords:
      "wallpaper background image picture photo custom upload behind window desktop backdrop neural reactor hex circuit horizon crt scanlines blueprint nebula stars space orbit planet skyline city warp intensity strength fade dim brightness animate animated animation motion moving live video mp4 webm mov plugged battery",
    type: "enum",
    control: "custom",
    defaultValue: "none",
    prefKey: "backdrop",
    requires: "nativeMaterial",
  },
  {
    id: "theme-file",
    key: "interface.savedThemes",
    section: "appearance",
    group: "Theme & Wallpaper",
    label: "My themes",
    keywords:
      "my themes saved library save current look delete remove theme import export file json custom share gitpulse-theme load palette colors base contrast",
    type: "custom",
    control: "custom",
  },
  {
    id: "appearance.logoStyle",
    key: "interface.logoStyle",
    section: "appearance",
    group: "Brand Mark",
    label: "Logo mark",
    keywords: "logo mark style icon badge way-arc folded-ribbon lode-compass brand",
    type: "enum",
    control: "custom",
    defaultValue: "way-arc",
    prefKey: "logoStyle",
  },
  {
    id: "appearance.logoPalette",
    key: "interface.logoPalette",
    section: "appearance",
    group: "Brand Mark",
    label: "Logo palette",
    keywords: "logo palette brand gradient cobalt lodestar oxblood gilded swatch",
    type: "enum",
    control: "custom",
    defaultValue: "cobalt",
    prefKey: "logoPalette",
  },
  {
    id: "accent",
    key: "interface.accent",
    section: "appearance",
    group: "Colors",
    label: "Accent color",
    keywords: "accent colour color highlight tint blue violet teal green amber rose brand custom hex picker contrast",
    type: "enum",
    control: "custom",
    defaultValue: "blue",
    prefKey: "accent",
  },
  {
    id: "ui-scale",
    key: "interface.uiFontScale",
    section: "appearance",
    group: "Type",
    label: "Text size",
    keywords: "zoom size text bigger smaller scale font magnify ui font scale",
    type: "number",
    control: "custom",
    defaultValue: 1.0,
    prefKey: "uiFontScale",
  },
  {
    id: "font-ui",
    key: "interface.fontUi",
    section: "appearance",
    group: "Type",
    label: "Interface font",
    keywords: "font family typeface type text ui interface sans local installed system",
    type: "string",
    control: "custom",
    defaultValue: "",
    prefKey: "fontUi",
  },
  {
    id: "font-mono",
    key: "interface.fontMono",
    section: "appearance",
    group: "Type",
    label: "Code font",
    keywords: "font family typeface monospace code mono terminal diff editor local installed ligatures",
    type: "string",
    control: "custom",
    defaultValue: "",
    prefKey: "fontMono",
  },
  {
    id: "corner-style",
    key: "interface.radiusScale",
    section: "appearance",
    group: "Shape",
    label: "Corner style",
    keywords: "corners radius rounded sharp soft round shape squircle pill",
    type: "number",
    control: "custom",
    defaultValue: 1,
    prefKey: "radiusScale",
  },
  {
    id: "material-intensity",
    key: "interface.materialIntensity",
    section: "appearance",
    group: "Material",
    label: "Material intensity",
    keywords: "glass material translucent transparency opacity opaque thickness liquid plate vibrancy see through",
    type: "custom",
    control: "custom",
    defaultValue: { light: 0, dark: 0 },
    prefKey: "materialIntensity",
    requires: "nativeMaterial",
  },
  {
    id: "float-blur",
    key: "interface.floatBlur",
    section: "appearance",
    group: "Material",
    label: "Float blur",
    keywords: "blur menus popovers dialogs backdrop glass frosted radius background blur performance",
    type: "number",
    control: "custom",
    defaultValue: 34,
    prefKey: "floatBlur",
    requires: "nativeMaterial",
  },
  {
    id: "background-field",
    key: "interface.fieldLevel",
    section: "appearance",
    group: "Material",
    label: "Background field",
    keywords: "background field hue color glow gradient blobs wallpaper tint vivid subtle off rotate",
    type: "enum",
    control: "custom",
    defaultValue: "vivid",
    prefKey: "fieldLevel",
    requires: "nativeMaterial",
  },
  {
    id: "transparency",
    key: "interface.reduceTransparency",
    section: "appearance",
    group: "Material",
    label: "Transparency",
    keywords: "reduce transparency opaque translucent glass accessibility solid auto system",
    type: "boolean",
    control: "custom",
    defaultValue: false,
    prefKey: "reduceTransparency",
    requires: "nativeMaterial",
  },
  {
    id: "native-glass",
    key: "tools.ui.nativeGlass",
    section: "appearance",
    group: "Material",
    label: "Liquid Glass window",
    keywords: "liquid glass native window material macos 26 tahoe nsglasseffectview translucent vibrancy private api",
    type: "boolean",
    control: "custom",
    requires: "liquidGlass",
  },
  {
    id: "motion",
    key: "interface.reduceMotion",
    section: "appearance",
    group: "Motion",
    label: "Reduce motion",
    keywords: "animation animations transition accessibility vestibular reduce motion",
    type: "boolean",
    control: "custom",
    defaultValue: false,
    prefKey: "reduceMotion",
  },
  {
    id: "high-refresh",
    key: "tools.ui.highRefresh",
    section: "appearance",
    group: "Motion",
    label: "120 Hz rendering",
    keywords: "120 hz 120hz refresh rate promotion frame rate fps 60 smooth animation display webkit private api",
    type: "boolean",
    control: "custom",
    requires: "highRefresh",
  },
  {
    id: "density",
    key: "interface.density",
    section: "appearance",
    group: "Density",
    label: "Density",
    keywords:
      "density compact comfortable spacious rows spacing padding branch spacing lanes height graph tight airy",
    type: "enum",
    control: "custom",
    defaultValue: "comfortable",
    prefKey: "density",
  },
  {
    id: "timestamps",
    key: "interface.timestampStyle",
    section: "appearance",
    group: "Interface",
    label: "Timestamps",
    keywords: "date time relative absolute ago commit age when clock",
    type: "enum",
    control: "custom",
    defaultValue: "relative",
    prefKey: "timestampStyle",
  },
  {
    id: "branch-rows",
    key: "interface.branchRowLines",
    section: "appearance",
    group: "Interface",
    label: "Sidebar branch rows",
    keywords:
      "branch list sidebar one two three line rows truncated truncate ellipsis name width churn lines changed author age density compact",
    type: "enum",
    control: "custom",
    defaultValue: "three-line",
    prefKey: "branchRowLayout",
  },
  {
    id: "coach-marks",
    key: "interface.seenCoachMarks",
    section: "appearance",
    group: "Interface",
    label: "First-run coach marks",
    keywords: "tips hints onboarding tour tutorial reset",
    type: "custom",
    control: "custom",
  },
  {
    id: "walkthrough-replay",
    key: "interface.walkthroughReplay",
    section: "appearance",
    group: "Interface",
    label: "Guided walkthrough",
    keywords:
      "tour guided replay onboarding walkthrough tutorial restart again header title bar",
    type: "custom",
    control: "custom",
  },
  {
    id: "status-icon",
    key: "interface.showStatusIcon",
    section: "appearance",
    group: "Background & Startup",
    label: "Menu bar status icon",
    description: "Keep a live Waylode icon in the menu bar and let closing the window leave it running in the background.",
    keywords: "tray background close hide window repository conflicts menu bar stash pulse fleet terminal dock launch login autostart counts",
    type: "boolean",
    control: "switch",
    defaultValue: false,
    prefKey: "showStatusIcon",
  },
  {
    id: "hide-dock",
    key: "interface.hideDockWhenClosed",
    section: "appearance",
    group: "Background & Startup",
    label: "Hide Dock icon while closed",
    description: "Keep Waylode only in the menu bar when the main window is closed.",
    keywords: "dock accessory menu bar hide closed window",
    type: "boolean",
    control: "switch",
    defaultValue: true,
    prefKey: "hideDockWhenClosed",
    requires: "dockHiding",
  },
  {
    id: "status-icon-counts",
    key: "interface.statusIconCounts",
    section: "appearance",
    group: "Background & Startup",
    label: "Show counts beside the icon",
    description: "Display changed and conflicted repository counts next to the menu bar icon.",
    keywords: "tray title counts conflicts changed menu bar",
    type: "boolean",
    control: "switch",
    defaultValue: false,
    prefKey: "statusIconCounts",
  },
  {
    id: "launch-at-login",
    key: "system.launchAtLogin",
    section: "appearance",
    group: "Background & Startup",
    label: "Open at login",
    keywords: "autostart launch agent login item startup background",
    type: "boolean",
    control: "custom",
  },
  {
    id: "header-labels",
    key: "interface.headerLabels",
    section: "appearance",
    group: "Header",
    label: "Header button labels",
    description: "Choose whether top-bar action buttons show text labels alongside their icons.",
    keywords: "open clone title bar words icons text only automatic width narrow compact labels",
    type: "enum",
    control: "segment",
    defaultValue: "auto",
    prefKey: "headerLabels",
    options: [
      { value: "auto", label: "Automatic" },
      { value: "icons", label: "Icons only" },
    ],
  },
  {
    id: "diagnostics-button",
    key: "interface.diagnosticsButton",
    section: "appearance",
    group: "Header",
    label: "Diagnostics button",
    description: "Keep the diagnostics trigger visible in the header or show it only when warnings occur.",
    keywords: "errors warnings header toolbar log troubleshoot",
    type: "enum",
    control: "segment",
    defaultValue: "always",
    prefKey: "diagnosticsButton",
    options: [
      { value: "always", label: "Always" },
      { value: "issues", label: "When recorded" },
    ],
  },
  {
    id: "status-bar",
    key: "interface.statusBarMode",
    section: "appearance",
    group: "Status Bar",
    label: "Status bar",
    description: "Show the full footer bar, a compact strip, or hide it completely.",
    keywords: "bottom bar footer branch cadence shortcuts hide compact",
    type: "enum",
    control: "segment",
    defaultValue: "full",
    prefKey: "statusBarMode",
    options: [
      { value: "full", label: "Full" },
      { value: "minimal", label: "Compact" },
      { value: "hidden", label: "Hidden" },
    ],
  },
  {
    id: "language-bar",
    key: "interface.showLanguageBar",
    section: "appearance",
    group: "Status Bar",
    label: "Language mix",
    description: "Display the repository language breakdown in the status bar.",
    keywords: "languages breakdown status bar percentage code markdown notes prose options",
    type: "boolean",
    control: "custom",
    defaultValue: true,
    prefKey: "showLanguageBar",
  },
  {
    id: "harness-badges",
    key: "interface.showHarnessBadges",
    section: "appearance",
    group: "Status Bar",
    label: "Manvi status",
    description: "Show Manvi policy and local-model status chips in the window chrome.",
    keywords: "manvi policy checks harness local model chips status badges title bar status bar footer header hide show toolbar agents",
    type: "boolean",
    control: "switch",
    defaultValue: true,
    prefKey: "showHarnessBadges",
  },
  {
    id: "repo-tabs",
    key: "interface.autoHideRepoTabs",
    section: "appearance",
    group: "Repository Tabs",
    label: "Hide repository tabs when alone",
    description: "Collapse the top repository tab strip when only a single repository is open.",
    keywords: "tab strip repositories single hide chrome",
    type: "boolean",
    control: "switch",
    defaultValue: false,
    prefKey: "autoHideRepoTabs",
  },
  {
    id: "stack-worktree-tabs",
    key: "interface.stackWorktreeTabs",
    section: "appearance",
    group: "Repository Tabs",
    label: "Stack worktree tabs",
    description: "Group linked worktrees under their parent repository tab.",
    keywords: "tab strip worktrees agents repository checkouts stack group switcher fatigue clutter",
    type: "boolean",
    control: "switch",
    defaultValue: true,
    prefKey: "stackWorktreeTabs",
  },
  {
    id: "collapse-inactive-group-tabs",
    key: "interface.collapseInactiveGroupTabs",
    section: "appearance",
    group: "Repository Tabs",
    label: "Collapse inactive tabs in groups",
    description: "Shrink non-active tabs inside repository groups to keep the strip focused.",
    keywords: "tab strip repository groups collapse minimize inactive active focus clutter shells terminals",
    type: "boolean",
    control: "switch",
    defaultValue: false,
    prefKey: "collapseInactiveGroupTabs",
  },
  {
    id: "collapse-inactive-include-shells",
    key: "interface.collapseInactiveIncludeShells",
    section: "appearance",
    group: "Repository Tabs",
    label: "Collapse tabs with active shells",
    description: "Allow inactive group tabs to collapse even when they have live terminal sessions.",
    keywords: "tab strip repository groups shells terminals active background collapse inactive focus clutter",
    type: "boolean",
    control: "switch",
    defaultValue: true,
    prefKey: "collapseInactiveIncludeShells",
  },
  {
    id: "workspace-chrome",
    key: "interface.sidebarSide",
    section: "appearance",
    group: "Workspace Frame & Widgets",
    label: "Workspace layout & status bar widgets",
    keywords: "sidebar left right zen mode focus distraction free status bar widgets language cadence host load manvi palette shortcuts",
    type: "custom",
    control: "custom",
    defaultValue: "left",
    prefKey: "sidebarSide",
  },

  // =========================================================================
  // 2. WORKSPACE & VIEWS
  // =========================================================================
  {
    id: "view-visibility",
    key: "interface.hiddenViews",
    section: "workspace",
    group: "Views in the Header",
    label: "Views in the header",
    keywords: "tabs nav navigation hide show work history files health insights fleet",
    type: "custom",
    control: "custom",
  },
  {
    id: "view-sections",
    key: "interface.viewOrder",
    section: "workspace",
    group: "Order, Sections & Surfaces",
    label: "View order, sections & global surfaces",
    keywords: "reorder header tabs hide sections fleet agents tasks work remote code map insights pulse coverage health storage",
    type: "custom",
    control: "custom",
  },
  {
    id: "features-views",
    key: "tools.features.views",
    section: "workspace",
    group: "Feature Enablement",
    label: "Turn views off",
    keywords: "disable enable turn off mavi code history insights feature enablement doors palette menu shortcut",
    type: "custom",
    control: "custom",
  },
  {
    id: "features-sections",
    key: "tools.features.sections",
    section: "workspace",
    group: "Feature Enablement",
    label: "Turn sections off",
    keywords: "disable enable turn off remote tasks map diff coverage health storage section lens chord",
    type: "custom",
    control: "custom",
  },
  {
    id: "features-surfaces",
    key: "tools.features.surfaces",
    section: "workspace",
    group: "Feature Enablement",
    label: "Turn surfaces off",
    keywords: "disable enable turn off fleet tasks agents plane surface header palette menu shortcut",
    type: "custom",
    control: "custom",
  },
  {
    id: "features-hide",
    key: "tools.features.hide",
    section: "workspace",
    group: "Feature Enablement",
    label: "Hide interface elements",
    keywords: "hide terminal dock manvi badge host load gauge status bar interface element",
    type: "custom",
    control: "custom",
  },
  {
    id: "features-background",
    key: "tools.features.background",
    section: "workspace",
    group: "Feature Enablement",
    label: "Turn background work off",
    keywords: "disable stop ci watch verification sweep code map live refresh devmap polling gh github actions background worker",
    type: "custom",
    control: "custom",
  },
  {
    id: "mods-manager",
    key: "tools.mods",
    section: "workspace",
    group: "Mods",
    label: "Installed mods & Safe Mode",
    keywords: "mods plugin extension safe mode css palette command slot sha256 consent enable install bundle",
    type: "custom",
    control: "custom",
  },

  // =========================================================================
  // 3. TERMINAL (single source of truth — zero duplicates in Appearance)
  // =========================================================================
  {
    id: "terminal-dock",
    key: "interface.terminalDockPosition",
    section: "terminal",
    group: "Dock & New Tab",
    label: "Terminal dock & default new tab",
    keywords: "terminal dock bottom right placement position launcher default new tab session type shell agent",
    type: "enum",
    control: "custom",
    defaultValue: "bottom",
    prefKey: "terminalDockPosition",
  },
  {
    id: "terminal-type",
    key: "interface.terminalFontSize",
    section: "terminal",
    group: "Font & Scrollback",
    label: "Terminal font size & scrollback",
    keywords: "terminal font size text scrollback rows lines buffer history shell agent session memory",
    type: "number",
    control: "custom",
    defaultValue: 12,
    prefKey: "terminalFontSize",
  },
  {
    id: "terminal-input",
    key: "interface.terminalGpu",
    section: "terminal",
    group: "Input & Rendering",
    label: "Terminal input & rendering",
    keywords: "terminal copy select option alt meta smooth wheel scroll webgl gpu renderer hardware screen reader voiceover accessibility prompt box composer",
    type: "boolean",
    control: "custom",
    defaultValue: true,
    prefKey: "terminalGpu",
  },

  // =========================================================================
  // 4. CODE & GIT
  // =========================================================================
  {
    id: "graph-width",
    key: "interface.graphWidthMode",
    section: "code",
    group: "Commit Graph",
    label: "Graph width",
    description: "Choose how much horizontal width the commit graph allocates for branch columns.",
    keywords: "balanced wide full viewport lanes columns size",
    type: "enum",
    control: "segment",
    defaultValue: "balanced",
    prefKey: "graphWidthMode",
    options: [
      { value: "balanced", label: "Balanced" },
      { value: "wide", label: "Wide" },
      { value: "full", label: "Full" },
    ],
  },
  {
    id: "ref-scope",
    key: "interface.graphRefScope",
    section: "code",
    group: "Commit Graph",
    label: "Refs drawn",
    description: "Show standard branches and tags, or include internal Git refs and checkpoints.",
    keywords: "branches remotes tags namespaces all named checkpoints prefetch",
    type: "enum",
    control: "segment",
    defaultValue: "named",
    prefKey: "graphRefScope",
    options: [
      { value: "named", label: "Named refs" },
      { value: "all", label: "All refs" },
    ],
  },
  {
    id: "graph-avatars",
    key: "interface.showGraphAvatars",
    section: "code",
    group: "Commit Graph",
    label: "Author avatars",
    description: "Display author badges in the commit graph gutter.",
    keywords: "initials badges gutter author who committed",
    type: "boolean",
    control: "switch",
    defaultValue: true,
    prefKey: "showGraphAvatars",
  },
  {
    id: "github-avatars",
    key: "interface.showGithubAvatars",
    section: "code",
    group: "Commit Graph",
    label: "GitHub profile pictures",
    description: "Load GitHub avatar images for commit authors when signed in.",
    keywords: "avatar photo picture github gravatar author who committed network gh",
    type: "boolean",
    control: "switch",
    defaultValue: true,
    prefKey: "showGithubAvatars",
  },
  {
    id: "diff-layout",
    key: "interface.diffLayout",
    section: "code",
    group: "Diff & Code",
    label: "Default diff layout",
    description: "How a diff opens by default — you can still toggle unified or split anytime from the diff toolbar.",
    keywords: "unified split side by side inline two column compare",
    type: "enum",
    control: "segment",
    defaultValue: "unified",
    prefKey: "diffLayout",
    options: [
      { value: "unified", label: "Unified" },
      { value: "split", label: "Split" },
    ],
  },
  {
    id: "diff-wrap",
    key: "interface.diffWordWrap",
    section: "code",
    group: "Diff & Code",
    label: "Wrap long lines by default",
    ariaLabel: "Open diffs with word wrap on",
    description: "Soft-wrap long lines when a diff opens (skipped automatically above 4,000 rows to stay responsive).",
    keywords: "word wrap soft wrap reflow long lines horizontal scroll",
    type: "boolean",
    control: "switch",
    defaultValue: false,
    prefKey: "diffWordWrap",
  },
  {
    id: "diff-syntax",
    key: "interface.diffSyntaxHighlight",
    section: "code",
    group: "Diff & Code",
    label: "Syntax highlighting by default",
    ariaLabel: "Open diffs with syntax highlighting on",
    description: "Colorize code tokens inside diff hunks when a diff opens.",
    keywords: "colour color tokens language highlight code",
    type: "boolean",
    control: "switch",
    defaultValue: true,
    prefKey: "diffSyntaxHighlight",
  },
  {
    id: "diff-whitespace",
    key: "interface.diffIgnoreWhitespace",
    section: "code",
    group: "Diff & Code",
    label: "Ignore whitespace by default",
    ariaLabel: "Open repositories with whitespace-only changes ignored",
    description: "Hide pure indentation and trailing-space changes while reading — staging and commits still write real bytes.",
    keywords: "whitespace indentation reindent blank spaces tabs noise",
    type: "boolean",
    control: "switch",
    defaultValue: false,
    prefKey: "diffIgnoreWhitespace",
  },
  {
    id: "tab-width",
    key: "interface.tabWidth",
    section: "code",
    group: "Diff & Code",
    label: "Tab width",
    description: "Display only: number of columns rendered per tab character in code and diff panes.",
    keywords: "tab size indent indentation columns spaces 2 4 8",
    type: "number",
    control: "segment",
    defaultValue: 8,
    prefKey: "tabWidth",
    options: [
      { value: 2, label: "2" },
      { value: 4, label: "4" },
      { value: 8, label: "8" },
    ],
  },
  {
    id: "preferred-editor",
    key: "interface.preferredEditor",
    section: "code",
    group: "Diff & Code",
    label: "External editor",
    keywords: "open in editor external ide vs code vscode antigravity cursor zed line goto launch preferred default auto",
    type: "string",
    control: "custom",
    defaultValue: "auto",
    prefKey: "preferredEditor",
  },
  {
    id: "auto-github-alerts",
    key: "interface.autoScanGithubAlerts",
    section: "code",
    group: "Repository Analysis",
    label: "Check GitHub alerts on launch",
    ariaLabel: "Automatically check GitHub Dependabot and code scanning alerts when a repository opens",
    description: "On by default. Uses the GitHub CLI (gh) to surface Critical and high Dependabot and code scanning alerts.",
    keywords: "dependabot code scanning codeql github security gh alerts launch automatic",
    type: "boolean",
    control: "switch",
    defaultValue: true,
    prefKey: "autoScanGithubAlerts",
  },
  {
    id: "auto-coverage",
    key: "interface.autoRunCoverage",
    section: "code",
    group: "Repository Analysis",
    label: "Generate coverage automatically",
    ariaLabel: "Automatically generate coverage for repositories that have none",
    description: "Off by default. Runs the repository's test suite and writes coverage artifacts into the working tree; missing coverage is never reported as a clean result.",
    keywords: "tests test suite coverage lcov cpu artifacts run",
    type: "boolean",
    control: "switch",
    defaultValue: false,
    prefKey: "autoRunCoverage",
  },

  // =========================================================================
  // 5. AGENTS & AI
  // =========================================================================
  {
    id: "agent-defaults",
    key: "tools.agents.launchDefaults",
    section: "agents",
    group: "Agent Defaults",
    label: "Agent launch defaults",
    keywords: "agent default permission mode terminal launch claude codex grok antigravity skip permissions bypass sandbox plan ask accept edits preapproved auto review dangerously authority yolo",
    type: "custom",
    control: "custom",
  },
  {
    id: "agent-isolation",
    key: "tools.agents.isolation",
    section: "agents",
    group: "Agent Defaults",
    label: "Runtime isolation level",
    keywords: "isolation sandbox posture native contained container seatbelt bwrap docker podman orbstack apple microvm devcontainer enterprise floor egress",
    type: "custom",
    control: "custom",
  },
  {
    id: "agent-live-runs",
    key: "tools.agents.maxLiveRuns",
    section: "agents",
    group: "Sessions & Limits",
    label: "Agents running at once",
    keywords: "concurrent parallel simultaneous many multiple agents sessions tasks attempts at once limit capacity managed manvi worktree",
    type: "number",
    control: "custom",
  },
  {
    id: "terminal-sessions",
    key: "tools.terminal.maxSessions",
    section: "agents",
    group: "Sessions & Limits",
    label: "Terminal sessions open at once",
    keywords: "terminal sessions shells tabs pty open at once concurrent parallel many limit capacity maximum console agent tabs task terminals",
    type: "number",
    control: "custom",
  },
  {
    id: "keep-terminals",
    key: "tools.terminal.keepRunningOnQuit",
    section: "agents",
    group: "Sessions & Limits",
    label: "Keep managed agent runs running when Waylode quits",
    keywords: "terminal host ptyd keep running survive quit crash restart detach reattach background sessions agents persist outlive managed manvi codex claude runs adopt",
    type: "boolean",
    control: "custom",
  },
  {
    id: "agent-shell-reads",
    key: "tools.agents.allowShellReads",
    section: "agents",
    group: "Sessions & Limits",
    label: "Allow agents to read repository shell outputs",
    keywords: "terminal shell output read inspect mcp agent logs errors stdout scrollback user shells opt in",
    type: "boolean",
    control: "custom",
  },
  {
    id: "session-alerts",
    key: "notificationsRouting",
    section: "agents",
    group: "Notifications",
    label: "Agent session notifications",
    keywords: "notification notifications banner alert agent session terminal claude codex bell osc permission idle finished quiet hours sound hook socket attention desktop notify",
    type: "custom",
    control: "custom",
  },
  {
    id: "bell-asks",
    key: "interface.bellAsksForReader",
    section: "agents",
    group: "Notifications",
    label: "Count a terminal bell as waiting for you",
    description: "Treat terminal BEL signals from hookless agents as waiting-for-input alerts.",
    keywords: "bell osc notice signalled needs you waiting codex cursor hookless tray board count",
    type: "boolean",
    control: "switch",
    defaultValue: false,
    prefKey: "bellAsksForReader",
  },
  {
    id: "agent-setting-sources",
    key: "tools.agents.settingSources",
    section: "agents",
    group: "Settings Files & Models",
    label: "Claude Code settings files",
    keywords: "claude settings sources setting-sources project local user settings.json settings.local.json hooks allow list permissions repository trust power advanced",
    type: "custom",
    control: "custom",
  },
  {
    id: "agent-models",
    key: "aiModel",
    section: "agents",
    group: "Settings Files & Models",
    label: "Agent models",
    keywords: "model models claude antigravity agy codex grok opus sonnet haiku fable opusplan gemini effort reasoning thinking fallback advisor routing --model --effort --fallback-model advisorModel",
    type: "custom",
    control: "custom",
  },
  {
    id: "custom-launchers",
    key: "tools.customLaunchers",
    section: "agents",
    group: "Custom Launchers",
    label: "Custom CLI launchers",
    keywords: "custom cli launchers tools.json byo acp opencode gemini goose cursor agent harness",
    type: "custom",
    control: "custom",
  },
  {
    id: "workspace-importer",
    key: "tools.workspaceImporter",
    section: "agents",
    group: "Import & Support",
    label: "Import from Cursor, VS Code, or GitKraken",
    keywords: "import workspace cursor vscode code-workspace gitkraken mcp claude codex migrate",
    type: "custom",
    control: "custom",
  },
  {
    id: "diagnostics-bundle",
    key: "tools.diagnosticsBundle",
    section: "agents",
    group: "Import & Support",
    label: "Redacted diagnostics support bundle",
    keywords: "diagnostics bundle support export dc-redact redacted logs troubleshooting",
    type: "custom",
    control: "custom",
  },
  {
    id: "crash-reports",
    key: "interface.offerCrashReports",
    section: "agents",
    group: "Import & Support",
    label: "Offer to report crashes",
    description: "Prompt to generate a redacted crash report after an unexpected exit.",
    keywords: "crash report quit unexpectedly panic privacy diagnostics github issue send",
    type: "boolean",
    control: "switch",
    defaultValue: true,
    prefKey: "offerCrashReports",
  },
  {
    id: "manvi-policy",
    key: "tools.manvi.policy",
    section: "agents",
    group: "Manvi",
    label: "Manvi policy",
    keywords: "manvi policy connection gate guard reconnect protocol posture mutation approval blocked unguarded harness capability boundary scoped action runner interactive shell pty terminal health coverage ci local shortcuts",
    type: "custom",
    control: "custom",
  },
  {
    id: "local-model-servers",
    key: "tools.manvi.localServers",
    section: "agents",
    group: "Manvi",
    label: "Local model servers",
    keywords: "local model servers ollama lm studio llama.cpp vllm endpoint scan discover pick pin select model manvi claude anthropic api key keychain loopback chat completion tools context window",
    type: "custom",
    control: "custom",
  },
  {
    id: "manvi-steward",
    key: "tools.manvi.steward",
    section: "agents",
    group: "Manvi",
    label: "Manvi system steward",
    keywords: "manvi steward monitor system stats periodic interval cloud local message agents slow critical throttle pace clean storage cargo cache disk memory pressure global repository override",
    type: "custom",
    control: "custom",
  },
  {
    id: "apple-intelligence",
    key: "tools.models.appleIntelligence",
    section: "agents",
    group: "On-Device Models",
    label: "Apple Intelligence",
    keywords: "on-device foundation models local drafting private offline mac apple intelligence task enhance",
    type: "custom",
    control: "custom",
    requires: "appleIntelligence",
  },
  {
    id: "lappi",
    key: "tools.models.lappi",
    section: "agents",
    group: "On-Device Models",
    label: "Lappi",
    keywords: "lappi decision model commit type conventional ambiguous classifier suggest record caller data local held out privacy socket qd",
    type: "custom",
    control: "custom",
  },
  {
    id: "host-load",
    key: "tools.hostLoad.enabled",
    section: "agents",
    group: "Host Load",
    label: "Host load",
    keywords: "host load memory pressure swap compressor thrash sessions agents sampler sensor governor kill switch memguard orphan crash stability reset defaults thresholds command gate hook heavy build test cargo refuse advise enforce",
    type: "custom",
    control: "custom",
  },
  {
    id: "idle-memory",
    key: "tools.hostLoad.idleMemory",
    section: "agents",
    group: "Host Load",
    label: "Idle memory efficiency",
    keywords: "idle memory efficiency shed shedding hibernate hibernation webview gpu webgl ram footprint background balanced aggressive off ptyd wake skeleton",
    type: "custom",
    control: "custom",
  },
  {
    id: "host-load-swap",
    key: "tools.hostLoad.swap",
    section: "agents",
    group: "Host Load",
    label: "Host load: swap used",
    keywords: "host load swap memory spill disk refuse launches slow background governor threshold crash hang overloaded",
    type: "custom",
    control: "custom",
  },
  {
    id: "host-load-compressor",
    key: "tools.hostLoad.compressor",
    section: "agents",
    group: "Host Load",
    label: "Host load: memory compressor",
    keywords: "host load compressor segment limit full thrash memory refuse launches slow background governor threshold panic",
    type: "custom",
    control: "custom",
  },
  {
    id: "host-load-cpu",
    key: "tools.hostLoad.cpu",
    section: "agents",
    group: "Host Load",
    label: "Host load: CPU load",
    keywords: "host load cpu load average per core busy processes refuse launches slow background governor threshold",
    type: "custom",
    control: "custom",
  },
  {
    id: "host-load-thermal",
    key: "tools.hostLoad.thermal",
    section: "agents",
    group: "Host Load",
    label: "Host load: heat",
    keywords: "host load thermal heat hot temperature throttle fan serious critical refuse launches slow background governor",
    type: "custom",
    control: "custom",
  },
  {
    id: "host-load-battery",
    key: "tools.hostLoad.battery",
    section: "agents",
    group: "Host Load",
    label: "Host load: battery power",
    keywords: "host load battery power mains laptop unplugged save energy slow background governor",
    type: "custom",
    control: "custom",
  },
  {
    id: "host-load-disk",
    key: "tools.hostLoad.disk",
    section: "agents",
    group: "Host Load",
    label: "Host load: free disk space",
    keywords: "host load disk space free full storage low gib refuse launches slow background governor threshold swap memory automatic floor",
    type: "custom",
    control: "custom",
  },
  {
    id: "host-load-disk-fill",
    key: "tools.hostLoad.diskFill",
    section: "agents",
    group: "Host Load",
    label: "Host load: disk filling fast",
    keywords: "host load disk filling fast fill rate falling minutes until full projection coverage build output refuse launches slow background governor horizon",
    type: "custom",
    control: "custom",
  },
  {
    id: "host-load-disk-coverage",
    key: "tools.hostLoad.diskCoverage",
    section: "agents",
    group: "Host Load",
    label: "Host load: coverage build headroom",
    keywords: "host load coverage build headroom cargo llvm-cov instrumented output free disk refuse command gate hook gib",
    type: "custom",
    control: "custom",
  },
  {
    id: "watch-scope",
    key: "interface.watchScope",
    section: "agents",
    group: "Host Load",
    label: "Watch scope",
    keywords: "watch scope narrow whole worktree fsevents fseventsd file events macos build target node_modules ignored folders cpu cargo nested worktrees",
    type: "enum",
    control: "custom",
    defaultValue: "narrow",
    prefKey: "watchScope",
    requires: "macos",
  },
  {
    id: "trusted-folders",
    key: "tools.trustedFolders",
    section: "agents",
    group: "Tools & Trust",
    label: "Trusted folders",
    keywords: "trusted folder trust approve repository repositories inside folder code directory later added hooks scripts tools agents revoke remove",
    type: "custom",
    control: "custom",
  },
  {
    id: "mcp-plugin",
    key: "tools.mcpPlugin",
    section: "agents",
    group: "Tools & Trust",
    label: "Agent plugin surface",
    keywords: "mcp codex plugin tools read-only agents claude grok antigravity agy protocol",
    type: "custom",
    control: "custom",
  },
  {
    id: "external-tools",
    key: "tools.externalTools",
    section: "agents",
    group: "Tools & Trust",
    label: "DevMap and Manvi",
    keywords: "devmap manvi install update cargo go checks harness code map cli binary toolchain",
    type: "custom",
    control: "custom",
  },

  // =========================================================================
  // 6. KEYBINDINGS & SYNC
  // =========================================================================
  {
    id: "keybindings-editor",
    key: "keymap",
    section: "keybindings",
    group: "Keybindings",
    label: "Keybindings editor & presets",
    keywords: "keybindings shortcuts keymap vim triage leader rebind chord conflict preset",
    type: "custom",
    control: "custom",
  },
  {
    id: "profiles-presets",
    key: "interface.activeProfileId",
    section: "keybindings",
    group: "Workspace Profiles",
    label: "Workspace presets",
    keywords: "preset presets full agentic pure git minimal workspace profile apply",
    type: "custom",
    control: "custom",
  },
  {
    id: "profiles-portable",
    key: "settings.portableProfile",
    section: "keybindings",
    group: "Portable Sync",
    label: "Portable profile export & import",
    keywords: "export import profile json tools.json backup restore portable share copy settings",
    type: "custom",
    control: "custom",
  },
  {
    id: "config-portability",
    key: "settings.jsonExport",
    section: "keybindings",
    group: "Portable Sync",
    label: "Export / import Waylode config JSON",
    keywords: "dotfiles export import config json backup keybindings editor notifications recipes settings.json",
    type: "custom",
    control: "custom",
  },

  // =========================================================================
  // 7. SYSTEM & SECURITY
  // =========================================================================
  {
    id: "permissions-environment",
    key: "system.permissions.environment",
    section: "system",
    group: "Privacy & Permissions",
    label: "App install & signing identity",
    keywords: "applications bundle translocation quarantine code signing developer id ad-hoc unsigned persistence",
    type: "custom",
    control: "custom",
  },
  {
    id: "permissions-macos",
    key: "system.permissions.os",
    section: "system",
    group: "Privacy & Permissions",
    label: "Operating system permissions",
    keywords: "privacy security macos tcc files folders desktop documents downloads notifications full disk access automation login items system settings",
    type: "custom",
    control: "custom",
  },
  {
    id: "permissions-repo-trust",
    key: "system.permissions.repoTrust",
    section: "system",
    group: "Privacy & Permissions",
    label: "Trusted repositories",
    keywords: "repository trust revoke worktree checkout protected folder desktop documents downloads git safety",
    type: "custom",
    control: "custom",
  },
  {
    id: "permissions-privacy-label",
    key: "system.permissions.privacyLabel",
    section: "system",
    group: "Privacy & Permissions",
    label: "What Waylode never requests",
    keywords: "privacy label nutrition camera microphone screen recording accessibility input monitoring keylogging contacts calendar photos telemetry analytics local-first",
    type: "custom",
    control: "custom",
  },
  {
    id: "hygiene-defaults",
    key: "tools.hygiene.defaults",
    section: "system",
    group: "Repository Hygiene",
    label: "Hygiene defaults",
    keywords: "repository hygiene default retention days inherit override per repository shared cache review weekly all repositories scope storage preview",
    type: "custom",
    control: "custom",
  },
  {
    id: "global-cleaner",
    key: "tools.hygiene.globalCleaner",
    section: "system",
    group: "Repository Hygiene",
    label: "Global build cleaner",
    keywords: "repository hygiene storage disk cache clean cleanup schedule scheduled retention exclusions roots cargo go build artifacts reclaim worktree worktrees stale prune clone clones budget target idle disk space per-project vetoes",
    type: "custom",
    control: "custom",
  },
  {
    id: "awake-session-control",
    key: "tools.awake.session",
    section: "system",
    group: "Keep Awake",
    label: "Keep Awake session",
    keywords: "keep awake lid closed sleep caffeinate start stop extend end timer ventilation bag surface",
    type: "custom",
    control: "custom",
    requires: "macos",
  },
  {
    id: "awake-setup",
    key: "tools.awake.setup",
    section: "system",
    group: "Keep Awake",
    label: "Privileged lid-closed setup",
    keywords: "sudoers pmset disablesleep install uninstall backstop launchagent privileged setup",
    type: "custom",
    control: "custom",
    requires: "macos",
  },
  {
    id: "awake-default-duration",
    key: "tools.awake.defaultDuration",
    section: "system",
    group: "Keep Awake",
    label: "Default Keep Awake duration",
    keywords: "duration timer minutes hours 30m 1h 2h 4h 8h awake",
    type: "custom",
    control: "custom",
    requires: "macos",
  },
  {
    id: "awake-auto-agents",
    key: "tools.awake.autoAgents",
    section: "system",
    group: "Keep Awake",
    label: "Auto-keep-awake while agents run",
    keywords: "auto agents running cap grace idle automatic awake",
    type: "custom",
    control: "custom",
    requires: "macos",
  },
  {
    id: "awake-keep-screen",
    key: "tools.awake.keepScreen",
    section: "system",
    group: "Keep Awake",
    label: "Keep screen on & unlocked",
    keywords: "screen display awake unlocked assertion prevent user idle",
    type: "custom",
    control: "custom",
    requires: "macos",
  },
  {
    id: "awake-tray-countdown",
    key: "tools.awake.trayCountdown",
    section: "system",
    group: "Keep Awake",
    label: "Show countdown in menu bar",
    keywords: "tray menu bar countdown timer remaining awake",
    type: "custom",
    control: "custom",
    requires: "macos",
  },
  {
    id: "awake-darken-display",
    key: "tools.awake.darkenDisplay",
    section: "system",
    group: "Keep Awake",
    label: "Darken display & keyboard on lid close",
    keywords: "darken dim display brightness keyboard backlight lid close clamshell refused",
    type: "custom",
    control: "custom",
    requires: "macos",
  },
  {
    id: "awake-lock-screen",
    key: "tools.awake.lockScreen",
    section: "system",
    group: "Keep Awake",
    label: "Lock screen on lid close",
    keywords: "lock screen security login lid close clamshell",
    type: "custom",
    control: "custom",
    requires: "macos",
  },
  {
    id: "awake-mute-audio",
    key: "tools.awake.muteAudio",
    section: "system",
    group: "Keep Awake",
    label: "Mute audio on lid close",
    keywords: "mute audio speakers volume output device waiting disconnected lid close",
    type: "custom",
    control: "custom",
    requires: "macos",
  },
  {
    id: "awake-low-power",
    key: "tools.awake.lowPower",
    section: "system",
    group: "Keep Awake",
    label: "Low Power Mode on lid close",
    keywords: "low power mode lpm battery lid close pmset",
    type: "custom",
    control: "custom",
    requires: "macos",
  },
  {
    id: "awake-freeze-apps",
    key: "tools.awake.freezeApps",
    section: "system",
    group: "Keep Awake",
    label: "Freeze background apps on lid close",
    keywords: "freeze pause sigstop slack discord whatsapp apps picker protect agent list lid close",
    type: "custom",
    control: "custom",
    requires: "macos",
  },
  {
    id: "awake-docker-rule",
    key: "tools.awake.dockerRule",
    section: "system",
    group: "Keep Awake",
    label: "Docker idle rule",
    keywords: "docker container socket pause freeze idle lid close",
    type: "custom",
    control: "custom",
    requires: "macos",
  },
  {
    id: "awake-app-nap",
    key: "tools.awake.appNap",
    section: "system",
    group: "Keep Awake",
    label: "Disable App Nap for agent apps",
    keywords: "app nap nsappsleepdisabled cfpreferences background throttling agents",
    type: "custom",
    control: "custom",
    requires: "macos",
  },
  {
    id: "awake-battery-floors",
    key: "tools.awake.batteryFloors",
    section: "system",
    group: "Keep Awake",
    label: "Battery safety floors",
    keywords: "battery percentage floor low power mode end sleep shutdown protection",
    type: "custom",
    control: "custom",
    requires: "macos",
  },
  {
    id: "awake-thermal-rules",
    key: "tools.awake.thermalRules",
    section: "system",
    group: "Keep Awake",
    label: "Thermal safety rules",
    keywords: "thermal heat temperature nominal fair serious critical hold timeout lid closed",
    type: "custom",
    control: "custom",
    requires: "macos",
  },
  {
    id: "awake-browser-throttling",
    key: "tools.awake.browserThrottling",
    section: "system",
    group: "Keep Awake",
    label: "Browser occlusion throttling",
    keywords: "browser chrome arc brave edge vivaldi comet occlusion backgrounding flags relaunch",
    type: "custom",
    control: "custom",
    requires: "macos",
  },
  {
    id: "awake-hotspot",
    key: "tools.awake.hotspot",
    section: "system",
    group: "Keep Awake",
    label: "iPhone Hotspot failover",
    keywords: "iphone hotspot wifi tethering ssid keychain password location services failover",
    type: "custom",
    control: "custom",
    requires: "macos",
  },
  {
    id: "update-check",
    key: "interface.checkForUpdates",
    section: "system",
    group: "Updates",
    label: "Check for new releases",
    description: "Periodically check GitHub Releases for newer versions of Waylode.",
    keywords: "update updates version release github network automatic",
    type: "boolean",
    control: "switch",
    defaultValue: false,
    prefKey: "checkForUpdates",
  },
  {
    id: "update-betas",
    key: "interface.includeBetaUpdates",
    section: "system",
    group: "Updates",
    label: "Include beta releases",
    description: "Opt into pre-release beta builds when checking for updates.",
    keywords: "update beta prerelease pre-release channel preview early release version",
    type: "boolean",
    control: "switch",
    defaultValue: false,
    prefKey: "includeBetaUpdates",
  },
  {
    id: "update-now",
    key: "system.updates.checkNow",
    section: "system",
    group: "Updates",
    label: "Check now",
    keywords: "update manual check release version now",
    type: "custom",
    control: "custom",
  },
];

export const SECTION_RESET_FIELDS: Partial<
  Record<SettingsSectionId, ReadonlyArray<keyof InterfacePrefs>>
> = {
  appearance: [
    "accent",
    "customAccent",
    "fontUi",
    "fontMono",
    "uiFontScale",
    "density",
    "radiusScale",
    "materialIntensity",
    "floatBlur",
    "fieldLevel",
    "fieldHue",
    "reduceMotion",
    "reduceTransparency",
    "backdrop",
    "wallpaperIntensity",
    "wallpaperMotion",
    "logoStyle",
    "logoPalette",
    "customTheme",
    "customThemeByAppearance",
    "timestampStyle",
    "branchRowLayout",
    "showStatusIcon",
    "hideDockWhenClosed",
    "statusIconCounts",
    "headerLabels",
    "diagnosticsButton",
    "statusBarMode",
    "showLanguageBar",
    "codePercentageMode",
    "showHarnessBadges",
    "autoHideRepoTabs",
    "stackWorktreeTabs",
    "collapseInactiveGroupTabs",
    "collapseInactiveIncludeShells",
    "sidebarSide",
    "zenMode",
    "statusBarWidgets",
  ],
  workspace: ["hiddenViews", "hiddenSections", "hiddenSurfaces", "viewOrder"],
  terminal: [
    "terminalDockPosition",
    "terminalFontSize",
    "terminalScrollback",
    "terminalAgentScrollback",
    "terminalLauncher",
    "terminalOptionAsMeta",
    "terminalCopyOnSelect",
    "terminalAgentComposer",
    "terminalSmoothWheel",
    "terminalGpu",
    "terminalScreenReader",
  ],
  code: [
    "graphWidthMode",
    "graphRefScope",
    "showGraphAvatars",
    "showGithubAvatars",
    "diffLayout",
    "diffWordWrap",
    "diffSyntaxHighlight",
    "diffIgnoreWhitespace",
    "tabWidth",
    "preferredEditor",
    "autoRunCoverage",
    "autoScanGithubAlerts",
  ],
  agents: ["bellAsksForReader", "offerCrashReports", "watchScope"],
  system: ["checkForUpdates", "includeBetaUpdates"],
};

function valuesEqual(a: unknown, b: unknown): boolean {
  if (Object.is(a, b)) return true;
  if (a && b && typeof a === "object" && typeof b === "object") {
    return JSON.stringify(a) === JSON.stringify(b);
  }
  return false;
}

/**
 * Checks whether a single schema entry currently differs from its default value.
 */
export function isSettingModified(
  entry: SettingEntry,
  prefs: InterfacePrefs,
  themeMode: ThemePreference = "system",
): boolean {
  if (entry.id === "theme") {
    return themeMode !== "system";
  }
  if (entry.id === "view-visibility") {
    return (prefs.hiddenViews?.length ?? 0) > 0;
  }
  if (entry.id === "view-sections") {
    return (
      (prefs.hiddenSections?.length ?? 0) > 0 ||
      (prefs.hiddenSurfaces?.length ?? 0) > 0 ||
      (prefs.viewOrder?.join(",") ?? DEFAULT_VIEW_ORDER) !== DEFAULT_VIEW_ORDER
    );
  }
  if (entry.id === "workspace-chrome") {
    const widgets = prefs.statusBarWidgets;
    return (
      prefs.sidebarSide !== "left" ||
      prefs.zenMode ||
      (widgets !== undefined &&
        (!widgets.language || !widgets.cadence || !widgets.host_load || !widgets.manvi))
    );
  }
  if (entry.id === "terminal-dock") {
    return prefs.terminalDockPosition !== "bottom" || prefs.terminalLauncher !== "shell";
  }
  if (entry.id === "terminal-type") {
    return (
      prefs.terminalFontSize !== 12 ||
      prefs.terminalScrollback !== 10000 ||
      prefs.terminalAgentScrollback !== 4000
    );
  }
  if (entry.id === "terminal-input") {
    return (
      !prefs.terminalGpu ||
      !prefs.terminalOptionAsMeta ||
      !prefs.terminalSmoothWheel ||
      !prefs.terminalCopyOnSelect ||
      prefs.terminalScreenReader ||
      prefs.terminalAgentComposer
    );
  }
  if (entry.prefKey && entry.defaultValue !== undefined) {
    return !valuesEqual(prefs[entry.prefKey], entry.defaultValue);
  }
  return false;
}

/**
 * Returns every supported schema entry whose value currently differs from its default.
 */
export function getModifiedSettings(
  prefs: InterfacePrefs,
  themeMode: ThemePreference = "system",
  unsupported: ReadonlySet<string> = new Set(),
): readonly SettingEntry[] {
  return SETTINGS_CATALOG.filter(
    (entry) => !unsupported.has(entry.id) && isSettingModified(entry, prefs, themeMode),
  );
}

/**
 * Builds a minimal nested JSON object containing ONLY the modified canonical
 * settings, used by the live `settings.json` diff inspector.
 */
export function buildModifiedJsonDiff(
  prefs: InterfacePrefs,
  themeMode: ThemePreference = "system",
): Record<string, unknown> {
  const diff: Record<string, unknown> = {};

  function setPath(path: string, value: unknown) {
    const parts = path.split(".");
    let cursor: Record<string, unknown> = diff;
    for (let i = 0; i < parts.length - 1; i++) {
      const part = parts[i];
      if (!cursor[part] || typeof cursor[part] !== "object" || Array.isArray(cursor[part])) {
        cursor[part] = {};
      }
      cursor = cursor[part] as Record<string, unknown>;
    }
    cursor[parts[parts.length - 1]] = value;
  }

  if (themeMode !== "system") {
    setPath("theme.mode", themeMode);
  }

  for (const entry of SETTINGS_CATALOG) {
    if (entry.prefKey && entry.defaultValue !== undefined) {
      const current = prefs[entry.prefKey];
      if (!valuesEqual(current, entry.defaultValue)) {
        setPath(entry.key, current);
      }
    }
  }

  // Compound prefs tracked under grouped custom rows.
  if (prefs.customAccent && prefs.customAccent !== "") {
    setPath("interface.customAccent", prefs.customAccent);
  }
  if (prefs.zenMode) setPath("interface.zenMode", true);
  if ((prefs.hiddenViews?.length ?? 0) > 0) setPath("interface.hiddenViews", prefs.hiddenViews);
  if ((prefs.hiddenSections?.length ?? 0) > 0) {
    setPath("interface.hiddenSections", prefs.hiddenSections);
  }
  if ((prefs.hiddenSurfaces?.length ?? 0) > 0) {
    setPath("interface.hiddenSurfaces", prefs.hiddenSurfaces);
  }
  if (prefs.viewOrder && prefs.viewOrder.join(",") !== DEFAULT_VIEW_ORDER) {
    setPath("interface.viewOrder", prefs.viewOrder);
  }
  if (prefs.terminalLauncher !== "shell") {
    setPath("interface.terminalLauncher", prefs.terminalLauncher);
  }
  if (prefs.terminalScrollback !== 10000) {
    setPath("interface.terminalScrollback", prefs.terminalScrollback);
  }
  if (prefs.terminalAgentScrollback !== 4000) {
    setPath("interface.terminalAgentScrollback", prefs.terminalAgentScrollback);
  }
  if (!prefs.terminalOptionAsMeta) setPath("interface.terminalOptionAsMeta", false);
  if (!prefs.terminalSmoothWheel) setPath("interface.terminalSmoothWheel", false);
  if (!prefs.terminalCopyOnSelect) setPath("interface.terminalCopyOnSelect", false);
  if (prefs.terminalScreenReader) setPath("interface.terminalScreenReader", true);
  if (prefs.terminalAgentComposer) setPath("interface.terminalAgentComposer", true);

  return diff;
}

export function isSectionModified(
  section: SettingsSectionId,
  prefs: InterfacePrefs,
  themeMode: ThemePreference = "system",
): boolean {
  if (section === "appearance" && prefs.customAccent !== "") return true;
  return SETTINGS_CATALOG.some(
    (entry) => entry.section === section && isSettingModified(entry, prefs, themeMode),
  );
}

/**
 * Ids the host cannot support, given which capabilities it has.
 *
 * Passed to `matchSettings` so search agrees with the page: a reader on Windows
 * typing "dock" must not be shown a section that then renders nothing.
 */
export function unsupportedSettingIds(
  capabilities: Readonly<Record<SettingRequirement, boolean>>,
): ReadonlySet<string> {
  return new Set(
    SETTINGS_CATALOG.filter(
      (entry) => entry.requires !== undefined && !capabilities[entry.requires],
    ).map((entry) => entry.id),
  );
}

/** Lowercase words, empty for a blank query. */
function terms(query: string): string[] {
  return query
    .toLowerCase()
    .split(/\s+/)
    .filter((term) => term.length > 0);
}

export interface SettingsMatch {
  /** True when no query is active, so callers can skip filtering entirely. */
  readonly all: boolean;
  /** Sections keeping at least one control (or matched by their own name). */
  readonly sections: readonly SettingsSectionId[];
  /** Control ids to keep; empty and `all: false` means "nothing matched". */
  readonly settings: readonly string[];
}

/**
 * Filters the catalog by every term in `query`.
 *
 * Terms are ANDed so a second word narrows rather than widens, which is what
 * typing more of a phrase is meant to do. A section whose own name matches
 * keeps all of its controls: searching "terminal" keeps the Terminal panel
 * intact, not just rows with "terminal" in their label.
 */
export function matchSettings(
  query: string,
  unsupported: ReadonlySet<string> = new Set(),
): SettingsMatch {
  const supported = SETTINGS_CATALOG.filter((entry) => !unsupported.has(entry.id));
  const words = terms(query);
  if (words.length === 0) {
    return {
      all: true,
      sections: SETTINGS_SECTIONS.map((entry) => entry.id),
      settings: supported.map((entry) => entry.id),
    };
  }

  const sectionText = new Map<SettingsSectionId, string>(
    SETTINGS_SECTIONS.map((entry) => [
      entry.id,
      `${entry.label} ${entry.summary}`.toLowerCase(),
    ]),
  );
  const wholeSections = new Set<SettingsSectionId>(
    SETTINGS_SECTIONS.filter((entry) =>
      words.every((word) => (sectionText.get(entry.id) ?? "").includes(word)),
    ).map((entry) => entry.id),
  );

  const settings = supported.filter((entry) => {
    if (wholeSections.has(entry.section)) return true;
    const haystack =
      `${entry.label} ${entry.key} ${entry.keywords} ${sectionText.get(entry.section) ?? ""}`.toLowerCase();
    return words.every((word) => haystack.includes(word));
  });

  const sections = new Set<SettingsSectionId>(settings.map((entry) => entry.section));
  return {
    all: false,
    // Ordered by the rail, not by match order, so filtering never reshuffles
    // the categories under the reader's cursor.
    sections: SETTINGS_SECTIONS.filter((entry) => sections.has(entry.id)).map(
      (entry) => entry.id,
    ),
    settings: settings.map((entry) => entry.id),
  };
}
