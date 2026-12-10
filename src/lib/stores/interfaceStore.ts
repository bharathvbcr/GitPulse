import { writable } from "svelte/store";
import {
  clampTerminalFontSize,
  clampTerminalScrollback,
  TERMINAL_AGENT_SCROLLBACK_DEFAULT,
  TERMINAL_FONT_DEFAULT,
  TERMINAL_SCROLLBACK_DEFAULT,
} from "../terminal/viewControls";
import { SESSION_TYPES, type SessionKind } from "../terminal/tabs";
import { setSignalledAsksForReader } from "../terminal/sessionActivity";
import {
  isGraphWidthMode,
  type GraphWidthMode,
} from "../graph/graphLayout";
import { VIEW_TABS, type ViewTab } from "../repos/persist";
import { isRefScope, type RefScope } from "../graph/refScope";
import { sanitizeHiddenSections, sanitizeHiddenViews } from "../views/viewVisibility";
import { sanitizeViewOrder } from "../views/viewNav";
import type { GlobalSurfaceName } from "../features/catalog";
import { isStatusBarMode, type StatusBarMode } from "../ui/statusBarMode";
import {
  isDiagnosticsButtonMode,
  type DiagnosticsButtonMode,
} from "../ui/diagnosticsButton";
import {
  installHeaderLabels,
  readHeaderLabelMode,
  type HeaderLabelMode,
} from "../ui/headerLabels";
import {
  clampTerminalDockHeight,
  TERMINAL_DOCK_DEFAULT_HEIGHT,
} from "../terminal/dockMetrics";
import { clampPaneHeight, COMMIT_PANE_BOUNDS } from "../ui/paneHeight";
import { DEFAULT_ACCENT, isAccentId, type AccentId } from "../ui/accents";
import {
  APPEARANCE_DEFAULTS,
  FLOAT_BLUR_MAX,
  WALLPAPER_INTENSITY_RANGE,
  installAppearance,
  sanitizeAppearance,
  type AppearancePrefs,
  type FieldLevel,
} from "../ui/appearance/apply";
import type { Appearance } from "../ui/color/derive";
import { densityFromLegacy, type Density } from "../ui/appearance/density";
import type { BackdropId } from "../ui/appearance/backdrops";
import type { BrandLogoPalette, BrandLogoStyle } from "../ui/appearance/brandLogo";
import { syncBrandLogoStore } from "../ui/appearance/brandLogoStore";
import { customWallpaper } from "../ui/appearance/wallpaperStore";
import { themeStore } from "./themeStore";
import { hostPlatform } from "./platformStore";
import {
  DEFAULT_TAB_WIDTH,
  isDiffLayout,
  isTabWidth,
  type DiffLayout,
  type TabWidth,
} from "../ui/codeDisplay";
import { isTimestampStyle, type TimestampStyle } from "../ui/timestampStyle";
import {
  DEFAULT_BRANCH_ROW_LAYOUT,
  isBranchRowLayout,
  type BranchRowLayout,
} from "../sidebar/metrics";
import type { CodePercentageMode } from "../language/barStats";
import {
  DEFAULT_EDITOR_CHOICE,
  normalizeEditorChoice,
  type EditorChoice,
} from "../desktop/editorChoice";
import {
  INTERFACE_PERSIST_DELAY_MS,
  INTERFACE_PREFS_SCHEMA_VERSION,
  UNSAFE_OBJECT_KEYS,
  flushRawPrefs,
  patchRawPrefs,
  prefBool,
  prefColumnKeys,
  readRawPrefs,
  registerCorePrefKeys,
  resetAllPrefs,
  seedSlicePrefs,
  subscribePrefsLifecycle,
} from "./interfacePrefsStorage";

export { INTERFACE_PERSIST_DELAY_MS, INTERFACE_PREFS_SCHEMA_VERSION };

export type GlobalSurface = "repository" | "fleet" | "tasks" | "agents";

/**
 * How much of a worktree the macOS FSEvents stream covers. "narrow" leaves out
 * the build and dependency trees git ignores (cargo `target/`, `node_modules/`,
 * nested worktree folders); "whole" covers everything. Other platforms ignore it.
 */
export type WatchScope = "narrow" | "whole";

export function isWatchScope(value: unknown): value is WatchScope {
  return value === "narrow" || value === "whole";
}

export interface InterfacePrefs extends Omit<AppearancePrefs, "savedThemes"> {
  accent: AccentId;
  reduceMotion: boolean;
  nativeGlass: boolean;
  highRefresh: boolean;
  timestampStyle: TimestampStyle;
  branchRowLayout: BranchRowLayout;
  branchRowLayoutRev: number;
  diffLayout: DiffLayout;
  diffWordWrap: boolean;
  diffSyntaxHighlight: boolean;
  diffIgnoreWhitespace: boolean;
  tabWidth: TabWidth;
  showLanguageBar: boolean;
  codePercentageMode: CodePercentageMode;
  showHarnessBadges: boolean;
  showGraphAvatars: boolean;
  showGithubAvatars: boolean;
  graphWidthMode: GraphWidthMode;
  graphRefScope: RefScope;
  uiFontScale: number;
  hiddenViews: ViewTab[];
  statusBarMode: StatusBarMode;
  autoHideRepoTabs: boolean;
  stackWorktreeTabs: boolean;
  collapseInactiveGroupTabs: boolean;
  collapseInactiveIncludeShells: boolean;
  showStatusIcon: boolean;
  hideDockWhenClosed: boolean;
  statusIconCounts: boolean;
  diagnosticsButton: DiagnosticsButtonMode;
  headerLabels: HeaderLabelMode;
  globalSurface: GlobalSurface;
  fleetPulseOpen: boolean;
  fleetHiddenColumns: string[];
  fleetCompact: boolean;
  terminalDockHeight: number;
  commitPaneHeight: number;
  terminalFontSize: number;
  terminalScrollback: number;
  terminalAgentScrollback: number;
  terminalScreenReader: boolean;
  terminalOptionAsMeta: boolean;
  terminalSmoothWheel: boolean;
  terminalGpu: boolean;
  terminalCopyOnSelect: boolean;
  terminalAgentComposer: boolean;
  terminalLauncher: SessionKind;
  seenCoachMarks: Record<string, boolean>;
  checkForUpdates: boolean;
  lastUpdateCheckAt: number;
  offerCrashReports: boolean;
  dismissedUpdateVersion: string;
  includeBetaUpdates: boolean;
  autoRunCoverage: boolean;
  autoScanGithubAlerts: boolean;
  bellAsksForReader: boolean;
  bellAsksForReaderRev: number;
  watchScope: WatchScope;
  preferredEditor: EditorChoice;
  schemaVersion: number;
  hiddenSections: string[];
  viewOrder: ViewTab[];
  hiddenSurfaces: GlobalSurfaceName[];
  sidebarSide: SidebarSide;
  terminalDockPosition: TerminalDockPosition;
  zenMode: boolean;
  statusBarWidgets: Record<StatusBarWidgetId, boolean>;
  keymapOverrides: Record<string, string>;
  activeProfileId: string | null;
  savedProfiles: SavedInterfaceProfile[];
}

export type SidebarSide = "left" | "right";
export type TerminalDockPosition = "bottom" | "right";
export type StatusBarWidgetId =
  | "language"
  | "cadence"
  | "host_load"
  | "manvi"
  | "palette"
  | "shortcuts";

export interface SavedInterfaceProfile {
  readonly id: string;
  readonly name: string;
  readonly schema: "waylode-profile/1";
  readonly createdAt: number;
  readonly payload: Record<string, unknown>;
}

const GLOBAL_SURFACES_SET: ReadonlySet<string> = new Set(["fleet", "tasks", "agents"]);
const DEFAULT_STATUS_BAR_WIDGETS: Record<StatusBarWidgetId, boolean> = {
  language: true,
  cadence: true,
  host_load: true,
  manvi: true,
  palette: true,
  shortcuts: true,
};

function sanitizeHiddenSurfaces(value: unknown): GlobalSurfaceName[] {
  if (!Array.isArray(value)) return [];
  const seen = new Set<GlobalSurfaceName>();
  for (const entry of value) {
    if (typeof entry === "string" && GLOBAL_SURFACES_SET.has(entry)) {
      seen.add(entry as GlobalSurfaceName);
    }
  }
  return [...seen];
}

function sanitizeStatusBarWidgets(value: unknown): Record<StatusBarWidgetId, boolean> {
  if (!value || typeof value !== "object") return { ...DEFAULT_STATUS_BAR_WIDGETS };
  const record = value as Record<string, unknown>;
  return {
    language: prefBool(record.language, true),
    cadence: prefBool(record.cadence, true),
    host_load: prefBool(record.host_load, true),
    manvi: prefBool(record.manvi, true),
    palette: prefBool(record.palette, true),
    shortcuts: prefBool(record.shortcuts, true),
  };
}

function sanitizeKeymapOverrides(value: unknown): Record<string, string> {
  if (!value || typeof value !== "object") return {};
  const result: Record<string, string> = {};
  let count = 0;
  for (const [k, v] of Object.entries(value as Record<string, unknown>)) {
    if (typeof k === "string" && k.length > 0 && k.length <= 80 && typeof v === "string" && v.length <= 64) {
      result[k] = v;
      count += 1;
      if (count >= 128) break;
    }
  }
  return result;
}

function sanitizeSavedProfiles(value: unknown): SavedInterfaceProfile[] {
  if (!Array.isArray(value)) return [];
  const result: SavedInterfaceProfile[] = [];
  for (const entry of value) {
    if (!entry || typeof entry !== "object") continue;
    const obj = entry as Record<string, unknown>;
    if (
      typeof obj.id === "string" &&
      obj.id.length > 0 &&
      typeof obj.name === "string" &&
      obj.name.length > 0 &&
      obj.payload &&
      typeof obj.payload === "object"
    ) {
      result.push({
        id: obj.id.slice(0, 64),
        name: obj.name.slice(0, 80),
        schema: "waylode-profile/1",
        createdAt: typeof obj.createdAt === "number" && Number.isFinite(obj.createdAt) ? obj.createdAt : 0,
        payload: { ...(obj.payload as Record<string, unknown>) },
      });
      if (result.length >= 24) break;
    }
  }
  return result;
}

export const BRANCH_ROW_LAYOUT_REV = 1;

export function migrateBranchRowLayout(stored: unknown, storedRev: unknown): BranchRowLayout {
  if (!isBranchRowLayout(stored)) return DEFAULT_BRANCH_ROW_LAYOUT;
  const reconciled = typeof storedRev === "number" && storedRev >= BRANCH_ROW_LAYOUT_REV;
  if (stored === "two-line" && !reconciled) return DEFAULT_BRANCH_ROW_LAYOUT;
  return stored;
}

export const BELL_ASKS_FOR_READER_REV = 1;

export function migrateBellAsksForReader(stored: unknown, storedRev: unknown): boolean {
  if (stored !== true) return false;
  return typeof storedRev === "number" && storedRev >= BELL_ASKS_FOR_READER_REV;
}

const { savedThemes: _omittedSavedThemes, ...BOOT_APPEARANCE_DEFAULTS } = APPEARANCE_DEFAULTS;

const DEFAULTS: InterfacePrefs = {
  ...BOOT_APPEARANCE_DEFAULTS,
  accent: DEFAULT_ACCENT,
  reduceMotion: false,
  nativeGlass: false,
  highRefresh: false,
  timestampStyle: "relative",
  branchRowLayout: DEFAULT_BRANCH_ROW_LAYOUT,
  branchRowLayoutRev: BRANCH_ROW_LAYOUT_REV,
  diffLayout: "unified",
  diffWordWrap: false,
  diffSyntaxHighlight: true,
  diffIgnoreWhitespace: false,
  tabWidth: DEFAULT_TAB_WIDTH,
  showLanguageBar: true,
  codePercentageMode: "code-only",
  showHarnessBadges: true,
  showGraphAvatars: true,
  showGithubAvatars: true,
  graphWidthMode: "balanced",
  graphRefScope: "named",
  uiFontScale: 1.0,
  hiddenViews: [],
  statusBarMode: "full",
  autoHideRepoTabs: false,
  stackWorktreeTabs: true,
  collapseInactiveGroupTabs: false,
  collapseInactiveIncludeShells: true,
  showStatusIcon: false,
  hideDockWhenClosed: true,
  statusIconCounts: false,
  diagnosticsButton: "always",
  headerLabels: "auto",
  globalSurface: "repository",
  fleetPulseOpen: true,
  fleetHiddenColumns: [],
  fleetCompact: false,
  terminalDockHeight: TERMINAL_DOCK_DEFAULT_HEIGHT,
  commitPaneHeight: COMMIT_PANE_BOUNDS.fallback,
  terminalFontSize: TERMINAL_FONT_DEFAULT,
  terminalScrollback: TERMINAL_SCROLLBACK_DEFAULT,
  terminalAgentScrollback: TERMINAL_AGENT_SCROLLBACK_DEFAULT,
  terminalScreenReader: false,
  terminalOptionAsMeta: true,
  terminalSmoothWheel: true,
  terminalGpu: true,
  terminalCopyOnSelect: true,
  terminalAgentComposer: false,
  terminalLauncher: "shell",
  seenCoachMarks: {},
  checkForUpdates: false,
  lastUpdateCheckAt: 0,
  offerCrashReports: true,
  dismissedUpdateVersion: "",
  includeBetaUpdates: false,
  autoRunCoverage: false,
  autoScanGithubAlerts: true,
  bellAsksForReader: false,
  bellAsksForReaderRev: BELL_ASKS_FOR_READER_REV,
  watchScope: "narrow",
  preferredEditor: DEFAULT_EDITOR_CHOICE,
  schemaVersion: INTERFACE_PREFS_SCHEMA_VERSION,
  hiddenSections: [],
  viewOrder: [...VIEW_TABS],
  hiddenSurfaces: [],
  sidebarSide: "left",
  terminalDockPosition: "bottom",
  zenMode: false,
  statusBarWidgets: { ...DEFAULT_STATUS_BAR_WIDGETS },
  keymapOverrides: {},
  activeProfileId: null,
  savedProfiles: [],
};

registerCorePrefKeys(Object.keys(DEFAULTS));

function sanitizeCoachMarks(value: unknown): Record<string, boolean> {
  if (!value || typeof value !== "object" || Array.isArray(value)) return {};
  const out: Record<string, boolean> = {};
  for (const [key, entry] of Object.entries(value as Record<string, unknown>)) {
    if (UNSAFE_OBJECT_KEYS.has(key)) continue;
    if (typeof entry === "boolean") out[key] = entry;
  }
  return out;
}

function freshDefaults(): InterfacePrefs {
  return {
    ...DEFAULTS,
    hiddenViews: [...DEFAULTS.hiddenViews],
    hiddenSections: [],
    viewOrder: [...VIEW_TABS],
    hiddenSurfaces: [],
    statusBarWidgets: { ...DEFAULT_STATUS_BAR_WIDGETS },
    keymapOverrides: {},
    savedProfiles: [],
    fleetHiddenColumns: [...DEFAULTS.fleetHiddenColumns],
    seenCoachMarks: { ...DEFAULTS.seenCoachMarks },
  };
}

const LEGACY_DENSITY_KEY = "gitpulse_density_mode";

function readLegacyDensity(): Density {
  try {
    return densityFromLegacy(window.localStorage.getItem(LEGACY_DENSITY_KEY));
  } catch {
    return densityFromLegacy(null);
  }
}

function sanitizeCorePrefs(parsed: Record<string, unknown>, hasStored: boolean): InterfacePrefs {
  if (!hasStored) {
    return { ...freshDefaults(), density: readLegacyDensity() };
  }
  const { savedThemes: _ignoredSavedThemes, ...bootAppearance } = sanitizeAppearance({
    ...parsed,
    density: parsed.density ?? readLegacyDensity(),
  });
  return {
    ...bootAppearance,
    accent: isAccentId(parsed.accent) ? parsed.accent : DEFAULTS.accent,
    reduceMotion: prefBool(parsed.reduceMotion, DEFAULTS.reduceMotion),
    nativeGlass: parsed.nativeGlass === true,
    highRefresh: parsed.highRefresh === true,
    timestampStyle: isTimestampStyle(parsed.timestampStyle)
      ? parsed.timestampStyle
      : DEFAULTS.timestampStyle,
    branchRowLayout: migrateBranchRowLayout(parsed.branchRowLayout, parsed.branchRowLayoutRev),
    branchRowLayoutRev: BRANCH_ROW_LAYOUT_REV,
    diffLayout: isDiffLayout(parsed.diffLayout) ? parsed.diffLayout : DEFAULTS.diffLayout,
    diffWordWrap: prefBool(parsed.diffWordWrap, DEFAULTS.diffWordWrap),
    diffSyntaxHighlight: prefBool(parsed.diffSyntaxHighlight, DEFAULTS.diffSyntaxHighlight),
    diffIgnoreWhitespace: prefBool(parsed.diffIgnoreWhitespace, DEFAULTS.diffIgnoreWhitespace),
    tabWidth: isTabWidth(parsed.tabWidth) ? parsed.tabWidth : DEFAULTS.tabWidth,
    showLanguageBar: prefBool(parsed.showLanguageBar, DEFAULTS.showLanguageBar),
    codePercentageMode: parsed.codePercentageMode === "all" ? "all" : "code-only",
    showHarnessBadges: prefBool(parsed.showHarnessBadges, DEFAULTS.showHarnessBadges),
    showGraphAvatars: prefBool(parsed.showGraphAvatars, DEFAULTS.showGraphAvatars),
    showGithubAvatars: prefBool(parsed.showGithubAvatars, DEFAULTS.showGithubAvatars),
    graphWidthMode: isGraphWidthMode(parsed.graphWidthMode)
      ? parsed.graphWidthMode
      : DEFAULTS.graphWidthMode,
    graphRefScope: isRefScope(parsed.graphRefScope)
      ? parsed.graphRefScope
      : DEFAULTS.graphRefScope,
    uiFontScale:
      typeof parsed.uiFontScale === "number" &&
      parsed.uiFontScale >= 0.75 &&
      parsed.uiFontScale <= 1.5
        ? parsed.uiFontScale
        : DEFAULTS.uiFontScale,
    hiddenViews: sanitizeHiddenViews(parsed.hiddenViews),
    statusBarMode: isStatusBarMode(parsed.statusBarMode)
      ? parsed.statusBarMode
      : DEFAULTS.statusBarMode,
    autoHideRepoTabs: prefBool(parsed.autoHideRepoTabs, DEFAULTS.autoHideRepoTabs),
    stackWorktreeTabs: prefBool(parsed.stackWorktreeTabs, DEFAULTS.stackWorktreeTabs),
    collapseInactiveGroupTabs: prefBool(
      parsed.collapseInactiveGroupTabs,
      DEFAULTS.collapseInactiveGroupTabs,
    ),
    collapseInactiveIncludeShells: prefBool(
      parsed.collapseInactiveIncludeShells,
      DEFAULTS.collapseInactiveIncludeShells,
    ),
    showStatusIcon: parsed.showStatusIcon === true,
    hideDockWhenClosed: prefBool(parsed.hideDockWhenClosed, DEFAULTS.hideDockWhenClosed),
    statusIconCounts: parsed.statusIconCounts === true,
    diagnosticsButton: isDiagnosticsButtonMode(parsed.diagnosticsButton)
      ? parsed.diagnosticsButton
      : DEFAULTS.diagnosticsButton,
    headerLabels: readHeaderLabelMode(parsed, DEFAULTS.headerLabels),
    globalSurface:
      parsed.globalSurface === "tasks" ||
      parsed.globalSurface === "fleet" ||
      parsed.globalSurface === "agents" ||
      parsed.globalSurface === "repository"
        ? parsed.globalSurface
        : parsed.fleetOpen === true
          ? "fleet"
          : "repository",
    fleetPulseOpen: prefBool(parsed.fleetPulseOpen, DEFAULTS.fleetPulseOpen),
    fleetHiddenColumns: prefColumnKeys(parsed.fleetHiddenColumns, DEFAULTS.fleetHiddenColumns),
    fleetCompact: prefBool(parsed.fleetCompact, DEFAULTS.fleetCompact),
    terminalFontSize:
      typeof parsed.terminalFontSize === "number"
        ? clampTerminalFontSize(parsed.terminalFontSize)
        : TERMINAL_FONT_DEFAULT,
    terminalScrollback: clampTerminalScrollback(
      parsed.terminalScrollback,
      TERMINAL_SCROLLBACK_DEFAULT,
    ),
    terminalAgentScrollback: clampTerminalScrollback(
      parsed.terminalAgentScrollback,
      TERMINAL_AGENT_SCROLLBACK_DEFAULT,
    ),
    terminalScreenReader: prefBool(parsed.terminalScreenReader, DEFAULTS.terminalScreenReader),
    terminalOptionAsMeta: prefBool(parsed.terminalOptionAsMeta, DEFAULTS.terminalOptionAsMeta),
    terminalSmoothWheel: prefBool(parsed.terminalSmoothWheel, DEFAULTS.terminalSmoothWheel),
    terminalGpu: prefBool(parsed.terminalGpu, DEFAULTS.terminalGpu),
    terminalCopyOnSelect: prefBool(parsed.terminalCopyOnSelect, DEFAULTS.terminalCopyOnSelect),
    terminalAgentComposer: prefBool(parsed.terminalAgentComposer, DEFAULTS.terminalAgentComposer),
    terminalLauncher:
      SESSION_TYPES.find((launcher) => launcher.kind === parsed.terminalLauncher)?.kind ?? "shell",
    terminalDockHeight:
      typeof parsed.terminalDockHeight === "number"
        ? clampTerminalDockHeight(parsed.terminalDockHeight)
        : DEFAULTS.terminalDockHeight,
    commitPaneHeight:
      typeof parsed.commitPaneHeight === "number"
        ? clampPaneHeight(parsed.commitPaneHeight, COMMIT_PANE_BOUNDS)
        : DEFAULTS.commitPaneHeight,
    seenCoachMarks: sanitizeCoachMarks(parsed.seenCoachMarks),
    checkForUpdates: parsed.checkForUpdates === true,
    offerCrashReports: parsed.offerCrashReports !== false,
    includeBetaUpdates: parsed.includeBetaUpdates === true,
    autoRunCoverage: parsed.autoRunCoverage === true,
    autoScanGithubAlerts: prefBool(parsed.autoScanGithubAlerts, DEFAULTS.autoScanGithubAlerts),
    bellAsksForReader: migrateBellAsksForReader(
      parsed.bellAsksForReader,
      parsed.bellAsksForReaderRev,
    ),
    bellAsksForReaderRev: BELL_ASKS_FOR_READER_REV,
    watchScope: isWatchScope(parsed.watchScope) ? parsed.watchScope : DEFAULTS.watchScope,
    preferredEditor: normalizeEditorChoice(parsed.preferredEditor),
    lastUpdateCheckAt:
      typeof parsed.lastUpdateCheckAt === "number" &&
      Number.isFinite(parsed.lastUpdateCheckAt) &&
      parsed.lastUpdateCheckAt >= 0
        ? parsed.lastUpdateCheckAt
        : DEFAULTS.lastUpdateCheckAt,
    dismissedUpdateVersion:
      typeof parsed.dismissedUpdateVersion === "string"
        ? parsed.dismissedUpdateVersion
        : DEFAULTS.dismissedUpdateVersion,
    schemaVersion: INTERFACE_PREFS_SCHEMA_VERSION,
    hiddenSections: sanitizeHiddenSections(parsed.hiddenSections),
    viewOrder: sanitizeViewOrder(parsed.viewOrder),
    hiddenSurfaces: sanitizeHiddenSurfaces(parsed.hiddenSurfaces),
    sidebarSide: parsed.sidebarSide === "right" ? "right" : "left",
    terminalDockPosition: parsed.terminalDockPosition === "right" ? "right" : "bottom",
    zenMode: parsed.zenMode === true,
    statusBarWidgets: sanitizeStatusBarWidgets(parsed.statusBarWidgets),
    keymapOverrides: sanitizeKeymapOverrides(parsed.keymapOverrides),
    activeProfileId:
      typeof parsed.activeProfileId === "string" && parsed.activeProfileId.length > 0
        ? parsed.activeProfileId
        : null,
    savedProfiles: sanitizeSavedProfiles(parsed.savedProfiles),
  };
}

let wallpaperMotionLoadRequested = false;

function maybeWarmWallpaperMotion(prefs: Pick<InterfacePrefs, "wallpaperMotion" | "backdrop">): void {
  if (wallpaperMotionLoadRequested) return;
  if (!prefs.wallpaperMotion || prefs.backdrop === "none") return;
  wallpaperMotionLoadRequested = true;
  void import("./wallpaperMotionWiring").then((mod) => {
    mod.ensureWallpaperMotionInstalled();
  });
}

function createInterfaceStore() {
  const initialRaw = readRawPrefs();
  let current = sanitizeCorePrefs(initialRaw.raw, initialRaw.hasStored);
  seedSlicePrefs(current as unknown as Record<string, unknown>);
  setSignalledAsksForReader(current.bellAsksForReader);
  syncBrandLogoStore(current.logoStyle, current.logoPalette);
  const { subscribe, set } = writable<InterfacePrefs>(current);

  subscribePrefsLifecycle((event) => {
    if (event.type === "storage") {
      const refreshed = sanitizeCorePrefs(event.raw, true);
      current = refreshed;
      seedSlicePrefs(current as unknown as Record<string, unknown>);
      setSignalledAsksForReader(refreshed.bellAsksForReader);
      syncBrandLogoStore(refreshed.logoStyle, refreshed.logoPalette);
      maybeWarmWallpaperMotion(refreshed);
      set(refreshed);
    }
  });

  function patch(
    changes:
      | Partial<InterfacePrefs>
      | ((prefs: InterfacePrefs) => Partial<InterfacePrefs>),
  ) {
    const partial = typeof changes === "function" ? changes(current) : changes;
    const keys = Object.keys(partial) as (keyof InterfacePrefs)[];
    if (keys.every((key) => Object.is(current[key], partial[key]))) return;
    current = { ...current, ...partial };
    setSignalledAsksForReader(current.bellAsksForReader);
    syncBrandLogoStore(current.logoStyle, current.logoPalette);
    maybeWarmWallpaperMotion(current);
    set(current);
    patchRawPrefs(partial as Record<string, unknown>);
  }

  const clampScale = (scale: number) =>
    Math.round(Math.max(0.75, Math.min(1.5, scale)) * 100) / 100;

  return {
    subscribe,
    /** Saves a pending change now; the page-hide handler does the same. */
    flush: () => flushRawPrefs(),
    setAccent: (accent: AccentId) => patch({ accent, customAccent: "" }),
    setCustomAccent: (hex: string) => patch({ customAccent: hex }),
    setFontUi: (family: string) => patch({ fontUi: family }),
    setFontMono: (family: string) => patch({ fontMono: family }),
    setDensity: (density: Density) => patch({ density }),
    setRadiusScale: (scale: number) => patch({ radiusScale: scale }),
    setMaterialIntensity: (theme: Appearance, intensity: number) =>
      patch((prefs) => ({ materialIntensity: { ...prefs.materialIntensity, [theme]: intensity } })),
    setFloatBlur: (px: number) =>
      patch({ floatBlur: Math.round(Math.min(FLOAT_BLUR_MAX, Math.max(0, px))) }),
    setFieldLevel: (level: FieldLevel) => patch({ fieldLevel: level }),
    setFieldHue: (degrees: number) => patch({ fieldHue: degrees }),
    setReduceTransparency: (reduce: boolean) => patch({ reduceTransparency: reduce }),
    /** Applies several appearance fields at once (an imported theme or preset), as one save. */
    patchAppearance: (changes: Partial<Omit<AppearancePrefs, "savedThemes">>) => patch(changes),
    /**
     * Puts every Appearance preference back without touching the rest. The
     * reader's saved themes are a library owned by `appearanceThemesStore`, so they stay.
     */
    resetAppearance: () =>
      patch({
        ...BOOT_APPEARANCE_DEFAULTS,
        accent: DEFAULT_ACCENT,
        nativeGlass: false,
        highRefresh: false,
      }),
    setBackdrop: (backdrop: BackdropId) => patch({ backdrop }),
    setWallpaperIntensity: (intensity: number) =>
      patch({
        wallpaperIntensity: Math.min(
          WALLPAPER_INTENSITY_RANGE.max,
          Math.max(WALLPAPER_INTENSITY_RANGE.min, Number.isFinite(intensity) ? intensity : 1),
        ),
      }),
    setWallpaperMotion: (on: boolean) => patch({ wallpaperMotion: on }),
    setLogoStyle: (logoStyle: BrandLogoStyle) => patch({ logoStyle }),
    setLogoPalette: (logoPalette: BrandLogoPalette) => patch({ logoPalette }),
    setReduceMotion: (reduce: boolean) => patch({ reduceMotion: reduce }),
    setNativeGlass: (on: boolean) => patch({ nativeGlass: on }),
    setHighRefresh: (on: boolean) => patch({ highRefresh: on }),
    setTimestampStyle: (style: TimestampStyle) => patch({ timestampStyle: style }),
    setBranchRowLayout: (layout: BranchRowLayout) => patch({ branchRowLayout: layout }),
    setDiffLayout: (layout: DiffLayout) => patch({ diffLayout: layout }),
    setDiffWordWrap: (wrap: boolean) => patch({ diffWordWrap: wrap }),
    setDiffSyntaxHighlight: (on: boolean) => patch({ diffSyntaxHighlight: on }),
    setDiffIgnoreWhitespace: (ignore: boolean) => patch({ diffIgnoreWhitespace: ignore }),
    setTabWidth: (width: TabWidth) => patch({ tabWidth: width }),
    setShowLanguageBar: (show: boolean) => patch({ showLanguageBar: show }),
    setCodePercentageMode: (mode: CodePercentageMode) => patch({ codePercentageMode: mode }),
    setShowHarnessBadges: (show: boolean) => patch({ showHarnessBadges: show }),
    setShowGraphAvatars: (show: boolean) => patch({ showGraphAvatars: show }),
    setShowGithubAvatars: (show: boolean) => patch({ showGithubAvatars: show }),
    setGraphWidthMode: (mode: GraphWidthMode) => patch({ graphWidthMode: mode }),
    setGraphRefScope: (scope: RefScope) => patch({ graphRefScope: scope }),
    toggleGraphAvatars: () =>
      patch((prefs) => ({ showGraphAvatars: !prefs.showGraphAvatars })),
    setStatusBarMode: (mode: StatusBarMode) => patch({ statusBarMode: mode }),
    setShowStatusIcon: (show: boolean) => patch({ showStatusIcon: show }),
    setHideDockWhenClosed: (hide: boolean) => patch({ hideDockWhenClosed: hide }),
    setStatusIconCounts: (show: boolean) => patch({ statusIconCounts: show }),
    setAutoHideRepoTabs: (hide: boolean) => patch({ autoHideRepoTabs: hide }),
    setStackWorktreeTabs: (stack: boolean) => patch({ stackWorktreeTabs: stack }),
    setCollapseInactiveGroupTabs: (collapse: boolean) => patch({ collapseInactiveGroupTabs: collapse }),
    toggleCollapseInactiveGroupTabs: () =>
      patch((prefs) => ({ collapseInactiveGroupTabs: !prefs.collapseInactiveGroupTabs })),
    setCollapseInactiveIncludeShells: (include: boolean) =>
      patch({ collapseInactiveIncludeShells: include }),
    toggleCollapseInactiveIncludeShells: () =>
      patch((prefs) => ({ collapseInactiveIncludeShells: !prefs.collapseInactiveIncludeShells })),
    setDiagnosticsButton: (mode: DiagnosticsButtonMode) =>
      patch({ diagnosticsButton: mode }),
    setHeaderLabels: (mode: HeaderLabelMode) => patch({ headerLabels: mode }),
    setViewHidden: (view: ViewTab, hidden: boolean) =>
      patch((prefs) => ({
        hiddenViews: hidden
          ? prefs.hiddenViews.includes(view)
            ? prefs.hiddenViews
            : [...prefs.hiddenViews, view]
          : prefs.hiddenViews.filter((entry) => entry !== view),
      })),
    showAllViews: () => patch({ hiddenViews: [] }),
    setFontScale: (scale: number) => patch({ uiFontScale: clampScale(scale) }),
    zoomIn: () => patch((prefs) => ({ uiFontScale: clampScale(prefs.uiFontScale + 0.05) })),
    zoomOut: () => patch((prefs) => ({ uiFontScale: clampScale(prefs.uiFontScale - 0.05) })),
    resetZoom: () => patch({ uiFontScale: DEFAULTS.uiFontScale }),
    setAutoRunCoverage: (enabled: boolean) => patch({ autoRunCoverage: enabled }),
    setAutoScanGithubAlerts: (enabled: boolean) =>
      patch({ autoScanGithubAlerts: enabled }),
    setGlobalSurface: (globalSurface: GlobalSurface) => patch({ globalSurface }),
    setFleetOpen: (open: boolean) => patch({ globalSurface: open ? "fleet" : "repository" }),
    toggleFleet: () =>
      patch((prefs) => ({
        globalSurface: prefs.globalSurface === "fleet" ? "repository" : "fleet",
      })),
    setTasksOpen: (open: boolean) => patch({ globalSurface: open ? "tasks" : "repository" }),
    toggleFleetPulse: () => patch((prefs) => ({ fleetPulseOpen: !prefs.fleetPulseOpen })),
    toggleFleetColumn: (key: string) =>
      patch((prefs) => ({
        fleetHiddenColumns: prefs.fleetHiddenColumns.includes(key)
          ? prefs.fleetHiddenColumns.filter((column) => column !== key)
          : [...prefs.fleetHiddenColumns, key],
      })),
    showAllFleetColumns: () => patch({ fleetHiddenColumns: [] }),
    toggleFleetCompact: () => patch((prefs) => ({ fleetCompact: !prefs.fleetCompact })),
    setAgentsOpen: (open: boolean) => patch({ globalSurface: open ? "agents" : "repository" }),
    setTerminalFontSize: (size: number) => patch({ terminalFontSize: clampTerminalFontSize(size) }),
    setTerminalScrollback: (rows: number) =>
      patch({ terminalScrollback: clampTerminalScrollback(rows, TERMINAL_SCROLLBACK_DEFAULT) }),
    setTerminalAgentScrollback: (rows: number) =>
      patch({
        terminalAgentScrollback: clampTerminalScrollback(
          rows,
          TERMINAL_AGENT_SCROLLBACK_DEFAULT,
        ),
      }),
    setTerminalScreenReader: (on: boolean) => patch({ terminalScreenReader: on }),
    setTerminalOptionAsMeta: (on: boolean) => patch({ terminalOptionAsMeta: on }),
    setTerminalSmoothWheel: (on: boolean) => patch({ terminalSmoothWheel: on }),
    setTerminalGpu: (on: boolean) => patch({ terminalGpu: on }),
    setTerminalCopyOnSelect: (on: boolean) => patch({ terminalCopyOnSelect: on }),
    setTerminalAgentComposer: (on: boolean) => patch({ terminalAgentComposer: on }),
    setTerminalLauncher: (launcher: SessionKind) =>
      patch({ terminalLauncher: SESSION_TYPES.find((l) => l.kind === launcher)?.kind ?? "shell" }),
    setTerminalDockHeight: (px: number) =>
      patch({ terminalDockHeight: clampTerminalDockHeight(px) }),
    setCommitPaneHeight: (px: number) =>
      patch({ commitPaneHeight: clampPaneHeight(px, COMMIT_PANE_BOUNDS) }),
    setOfferCrashReports: (enabled: boolean) => patch({ offerCrashReports: enabled }),
    setCheckForUpdates: (enabled: boolean) =>
      patch((prefs) => ({
        checkForUpdates: enabled,
        dismissedUpdateVersion: enabled ? prefs.dismissedUpdateVersion : "",
      })),
    setIncludeBetaUpdates: (enabled: boolean) =>
      patch({
        includeBetaUpdates: enabled,
        dismissedUpdateVersion: "",
        lastUpdateCheckAt: 0,
      }),
    markUpdateChecked: (at: number) => patch({ lastUpdateCheckAt: at }),
    dismissUpdateVersion: (version: string) => patch({ dismissedUpdateVersion: version }),
    dismissCoachMark: (id: string) =>
      patch((prefs) => ({ seenCoachMarks: { ...prefs.seenCoachMarks, [id]: true } })),
    resetCoachMarks: () => patch({ seenCoachMarks: {} }),
    setBellAsksForReader: (on: boolean) => patch({ bellAsksForReader: on }),
    setWatchScope: (scope: WatchScope) =>
      patch({ watchScope: isWatchScope(scope) ? scope : "narrow" }),
    setPreferredEditor: (editor: EditorChoice) =>
      patch({ preferredEditor: normalizeEditorChoice(editor) }),
    setSectionHidden: (view: ViewTab, section: string, hidden: boolean) =>
      patch((prefs) => {
        const key = `${view}:${section}`;
        const next = hidden
          ? sanitizeHiddenSections([...prefs.hiddenSections, key])
          : prefs.hiddenSections.filter((entry) => entry !== key);
        return { hiddenSections: next };
      }),
    showAllSections: () => patch({ hiddenSections: [] }),
    setViewOrder: (order: readonly ViewTab[]) => patch({ viewOrder: sanitizeViewOrder(order) }),
    setSurfaceHidden: (surface: GlobalSurfaceName, hidden: boolean) =>
      patch((prefs) => {
        const next = hidden
          ? sanitizeHiddenSurfaces([...prefs.hiddenSurfaces, surface])
          : prefs.hiddenSurfaces.filter((entry) => entry !== surface);
        return { hiddenSurfaces: next };
      }),
    setSidebarSide: (sidebarSide: SidebarSide) =>
      patch({ sidebarSide: sidebarSide === "right" ? "right" : "left" }),
    setTerminalDockPosition: (terminalDockPosition: TerminalDockPosition) =>
      patch({ terminalDockPosition: terminalDockPosition === "right" ? "right" : "bottom" }),
    setZenMode: (zenMode: boolean) => patch({ zenMode }),
    toggleZenMode: () => patch((prefs) => ({ zenMode: !prefs.zenMode })),
    setStatusBarWidget: (id: StatusBarWidgetId, shown: boolean) =>
      patch((prefs) => ({
        statusBarWidgets: { ...prefs.statusBarWidgets, [id]: shown },
      })),
    setKeymapOverride: (actionId: string, chord: string | null) =>
      patch((prefs) => {
        const next = { ...prefs.keymapOverrides };
        if (chord === null || chord === "") {
          delete next[actionId];
        } else {
          next[actionId] = chord;
        }
        return { keymapOverrides: next };
      }),
    resetKeymapOverrides: () => patch({ keymapOverrides: {} }),
    setActiveProfile: (activeProfileId: string | null) => patch({ activeProfileId }),
    saveProfile: (profile: SavedInterfaceProfile) =>
      patch((prefs) => {
        const filtered = prefs.savedProfiles.filter((entry) => entry.id !== profile.id);
        return {
          savedProfiles: [profile, ...filtered].slice(0, 24),
          activeProfileId: profile.id,
        };
      }),
    deleteProfile: (id: string) =>
      patch((prefs) => ({
        savedProfiles: prefs.savedProfiles.filter((entry) => entry.id !== id),
        activeProfileId: prefs.activeProfileId === id ? null : prefs.activeProfileId,
      })),
    applySettingsPatch: (partial: Partial<InterfacePrefs>) => patch(partial),
    resetSection: (fields: ReadonlyArray<keyof InterfacePrefs>) =>
      patch(() => {
        const defaults = freshDefaults();
        const next: Partial<InterfacePrefs> = {};
        for (const field of fields) {
          (next as Record<string, unknown>)[field as string] = defaults[field];
        }
        return next;
      }),
    restoreUserDefaults: () => {
      const defaults = freshDefaults();
      const next: InterfacePrefs = {
        ...defaults,
        savedProfiles: [...current.savedProfiles],
      };
      current = next;
      setSignalledAsksForReader(next.bellAsksForReader);
      syncBrandLogoStore(next.logoStyle, next.logoPalette);
      resetAllPrefs(next as unknown as Record<string, unknown>, { preserveUserLibraries: true });
      set(next);
    },
    reset: () => {
      const defaults = freshDefaults();
      current = defaults;
      setSignalledAsksForReader(defaults.bellAsksForReader);
      syncBrandLogoStore(defaults.logoStyle, defaults.logoPalette);
      resetAllPrefs(defaults as unknown as Record<string, unknown>, { preserveUserLibraries: false });
      set(defaults);
    },
  };
}

export const interfaceStore = createInterfaceStore();

// The document follows the preferences from here on, whichever window or test
// harness imported the store first; there is one subscription and it lives as
// long as the page. It is a no-op without a document.
installAppearance({
  prefs: interfaceStore,
  theme: themeStore,
  platform: hostPlatform,
  customBackdrop: customWallpaper,
});
// Only load wallpaperMotion + hostLoadStore if the reader has motion enabled.
maybeWarmWallpaperMotion(readRawPrefs().raw.wallpaperMotion === true ? { wallpaperMotion: true, backdrop: (readRawPrefs().raw.backdrop as BackdropId) ?? "none" } : { wallpaperMotion: false, backdrop: "none" });
installHeaderLabels(interfaceStore);
