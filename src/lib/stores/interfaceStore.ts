import { derived, writable, type Readable } from "svelte/store";
import { APP_VERSION } from "../diagnostics/diagnostics";
import { isBetaVersion } from "../updates/version";
import { createDeferredWrite, flushOnPageHide } from "../async/deferredWrite";
import {
  clampTerminalFontSize,
  clampTerminalLineHeight,
  clampTerminalMinimumContrastRatio,
  clampTerminalScrollback,
  isTerminalAnsiPreset,
  isTerminalCursorStyle,
  TERMINAL_AGENT_SCROLLBACK_DEFAULT,
  TERMINAL_ANSI_PRESET_DEFAULT,
  TERMINAL_CONTRAST_DEFAULT,
  TERMINAL_CURSOR_BLINK_DEFAULT,
  TERMINAL_CURSOR_STYLE_DEFAULT,
  TERMINAL_FONT_DEFAULT,
  TERMINAL_LINE_HEIGHT_DEFAULT,
  TERMINAL_SCROLLBACK_DEFAULT,
  type TerminalAnsiPreset,
  type TerminalCursorStyle,
} from "../terminal/viewControls";
import { normalizeFamily } from "../ui/appearance/fonts";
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
  clampTerminalDockWidth,
  TERMINAL_DOCK_DEFAULT_HEIGHT,
  TERMINAL_DOCK_DEFAULT_WIDTH,
} from "../terminal/dockMetrics";
import { clampPaneHeight, COMMIT_PANE_BOUNDS } from "../ui/paneHeight";
import { DEFAULT_ACCENT, isAccentId, type AccentId } from "../ui/accents";
import type { ContrastPreference } from "../ui/contrastPreference";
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
import type { WaylodeTheme } from "../ui/appearance/themeSchema";
import type { BackdropId } from "../ui/appearance/backdrops";
import { clearThemePatch, presetPatch, themeSelectionPatch, type ThemePreset } from "../ui/appearance/presets";
import type { BrandLogoPalette, BrandLogoStyle } from "../ui/appearance/brandLogo";
import { syncBrandLogoStore } from "../ui/appearance/brandLogoStore";
import { withSavedTheme, withoutSavedTheme, type SaveOutcome } from "../ui/appearance/savedThemes";
import { customWallpaper } from "../ui/appearance/wallpaperStore";
import { hostHeadroom } from "../ui/appearance/hostHeadroom";
import { installWallpaperMotion } from "../ui/appearance/wallpaperMotion";
import { hostLoadPulse, startHostLoad } from "./hostLoadStore";
import { themeStore } from "./themeStore";
import { hostPlatform } from "./platformStore";
import {
  isAgentFilter,
  isAgentGroupMode,
  type AgentFilter,
  type AgentGroupMode,
} from "../agents/helpers";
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
import {
  DEFAULT_TASK_CARD_FIELDS,
  isBoardLayout,
  isTaskDensity,
  sanitizeCardFields,
  sanitizeHiddenStatuses,
  toggleHiddenStatus,
  type BoardLayout,
  type TaskCardField,
  type TaskDensity,
} from "../ui/taskView";
import type { TaskStatus } from "../workbench/vocabulary";
import { sanitizeHiddenRepositories, toggleHiddenRepository } from "../workbench/taskHiddenRepositories";
import {
  DEFAULT_TASK_REPOSITORY_SORT,
  isTaskRepositorySort,
  type TaskRepositorySort,
} from "../workbench/taskRepositories";
import {
  deleteView,
  isSwimlane,
  isTaskOrder,
  sanitizeBoards,
  saveView,
  setWipLimit,
  type BoardPrefs,
  type SaveViewResult,
  type SavedTaskView,
  type Swimlane,
  type TaskOrder,
  type TaskViewSnapshot,
} from "../ui/taskBoardViews";
import { defaultHandoff, reconcileHandoff, sanitizeHandoff, type HandoffSettings } from "../workbench/taskHandoff";
import type { CodePercentageMode } from "../language/barStats";
import {
  DEFAULT_EDITOR_CHOICE,
  normalizeEditorChoice,
  type EditorChoice,
} from "../desktop/editorChoice";
import {
  DEFAULT_PANEL_MODES,
  PANEL_MODE_STORAGE_KEY,
  isPanelMode,
  parsePanelModes,
  sanitizePanelModes,
  type PanelMode,
  type PanelModes,
} from "../ui/panelModeConfig";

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

export interface GettingStartedCompleted {
  openRepo: boolean;
  chooseMode: boolean;
  tryPalette: boolean;
  optionalTools: boolean;
}

export interface GettingStartedPrefs {
  collapsed: boolean;
  dismissed: boolean;
  completed: GettingStartedCompleted;
}

export interface InterfacePrefs extends AppearancePrefs {
  /**
   * Which accent tint the window wears. Applied as an inline `--c-accent`
   * override on `<html>`; see ui/accents.ts for why it is a per-theme pair
   * rather than one colour.
   */
  accent: AccentId;
  /**
   * The in-app half of "reduce motion". One-way on purpose: `false` means
   * "follow the system", never "animate anyway" — a reader whose OS asked for
   * less motion cannot be overridden from in here.
   */
  reduceMotion: boolean;
  /**
   * Ask macOS 26+ for its Liquid Glass window material in place of the standard
   * one. Off by default. `true` is a request, not a fact: the backend answers
   * with what is in effect and why not (`desktop/nativeRendering.ts`).
   */
  nativeGlass: boolean;
  /**
   * Ask WebKit to render above 60 Hz on the main webview. Off by default; a
   * request like `nativeGlass`, and a no-op on a 60 Hz display.
   */
  highRefresh: boolean;
  /** Whether commit times read as "3d ago" or as a `YYYY-MM-DD` date. */
  timestampStyle: TimestampStyle;
  /**
   * Whether a sidebar branch gets one, two or three lines. Three is the
   * default: on a default-width sidebar the single line handed the name
   * whatever the chips and buttons left over, which was often three
   * characters, and two lines still packed the numbers and the attribution
   * together.
   */
  branchRowLayout: BranchRowLayout;
  /**
   * Which default `branchRowLayout` was last reconciled against. Stored
   * "two-line" was the old default far more often than a choice, so a read
   * that finds it under an older revision moves it to three lines once;
   * `BRANCH_ROW_LAYOUT_REV` is written back with every save, which is what
   * lets a later, deliberate "two-line" stay.
   */
  branchRowLayoutRev: number;
  /** Layout a diff opens in; the toolbar still switches the one on screen. */
  diffLayout: DiffLayout;
  /** Whether a diff opens with long lines wrapped. */
  diffWordWrap: boolean;
  /** Whether a diff opens with syntax colouring on. */
  diffSyntaxHighlight: boolean;
  /** Whether a newly opened repository ignores whitespace-only changes. */
  diffIgnoreWhitespace: boolean;
  /** Columns a literal tab advances to, everywhere code is drawn. */
  tabWidth: TabWidth;
  showLanguageBar: boolean;
  /** Whether code percentage counts only code files or includes markdowns & notes. */
  codePercentageMode: CodePercentageMode;
  showHarnessBadges: boolean;
  /** Author-avatar column in the commit graph gutter. */
  showGraphAvatars: boolean;
  /** GitHub profile pictures instead of initials, resolved through the GitHub CLI. Opt-in (off by default). */
  showGithubAvatars: boolean;
  /**
   * Which default `showGithubAvatars` was last reconciled against. Pre-revision-1
   * `true` was the old default rather than an opt-in, so a read that finds it
   * under an older revision moves it to `false` once.
   */
  showGithubAvatarsRev: number;
  /** Maximum share of the graph view used by the lane viewport. */
  graphWidthMode: GraphWidthMode;
  /**
   * Which refs the commit graph walks and labels. `named` — branches,
   * remotes, tags and HEAD — is the default because a lane the graph cannot
   * name is unreadable; `all` restores git's `--all` for repositories that
   * deliberately park history in a custom namespace.
   */
  graphRefScope: RefScope;
  /** Global UI font / zoom scale factor (e.g. 1.0 = 100%, 0.9 = 90%, 1.1 = 110%). */
  uiFontScale: number;
  /**
   * Views the header nav leaves out. Hiding is cosmetic: the pane, the
   * command palette and the native View menu are unaffected, and the active
   * view (plus Resolve while conflicts exist) is shown regardless.
   */
  hiddenViews: ViewTab[];
  /** How much of the bottom status bar is drawn. */
  statusBarMode: StatusBarMode;
  /** Drop the repository tab strip while a single repository is open. */
  autoHideRepoTabs: boolean;
  /** Draw the worktrees of one repository as one tab with a switcher. */
  stackWorktreeTabs: boolean;
  /** Collapse inactive tabs in tab groups to focus on active tabs. */
  collapseInactiveGroupTabs: boolean;
  /** When collapsing inactive tabs in groups, collapse even tabs running active shells (default: true). */
  collapseInactiveIncludeShells: boolean;
  /** Keep a status icon available; closing the window hides it while enabled. */
  showStatusIcon: boolean;
  /** Hide the Dock icon while the main window is closed and the status icon is on. */
  hideDockWhenClosed: boolean;
  /** Show changed/conflict counts beside the menu-bar glyph. Off by default. */
  statusIconCounts: boolean;
  /** When the header's diagnostics button is drawn. */
  diagnosticsButton: DiagnosticsButtonMode;
  /**
   * Whether header buttons carry words. "auto" lets the header's width decide;
   * "icons" holds the icon-only rendering at every width. Stored before the
   * header rebuild as the boolean `showHeaderActionLabels`, which is still read.
   */
  headerLabels: HeaderLabelMode;
  /**
   * One exclusive application surface, independent of repository tab lifetime.
   *
   * Persisted so reopening the app returns you where you left, and it lives
   * here rather than in the workspace blob because it is a UI preference, not
   * part of the tab arrangement — bumping the workspace schema version for a
   * boolean would make an older build fall back to its legacy recovery keys
   * and lose the user's tabs.
   */
  globalSurface: GlobalSurface;
  /**
   * Whether the Fleet Pulse panel is expanded above the Fleet grid.
   *
   * On by default, and cheap to leave on: the panel reads only what the Tier 1
   * sweep already fetched, so collapsing it saves layout, never work. Persisted
   * here for the same reason `fleetOpen` is — it is a UI preference, not part
   * of the tab arrangement.
   */
  fleetPulseOpen: boolean;
  /**
   * Fleet grid columns the reader has hidden, by sort key.
   *
   * Eleven columns is a lot, and someone auditing dependencies does not need
   * Storage. Hiding one never hides a *failure*, though: the grid reports any
   * failed cell in a hidden column above the table, because a column you
   * cannot see is still a column that could not be read.
   */
  fleetHiddenColumns: string[];
  /** Compact rows fit roughly twice as many repositories on screen. */
  fleetCompact: boolean;
  /**
   * Agents columns the reader has hidden. The session name is not one of
   * them. A hidden column does not hide a gap: a read that failed stays
   * above the table.
   */
  agentsHiddenColumns: string[];
  /** Compact rows on the Agents plane. */
  agentsCompact: boolean;
  /** Which sessions the Agents plane lists. Anything else reads as all. */
  agentsFilter: AgentFilter;
  /** How the Agents plane groups rows by repository: auto, repo, or flat. */
  agentsGroupByRepo: AgentGroupMode;
  /**
   * Layout the Tasks board opens in. The header still switches the one on
   * screen; this is what a fresh window starts with.
   */
  taskLayout: BoardLayout;
  /** Card density on the Tasks board, matching `fleetCompact`'s intent. */
  taskDensity: TaskDensity;
  /**
   * Status columns the Tasks board leaves out, by status key.
   *
   * Hiding is cosmetic and never silent: a hidden column still holds its
   * tasks, still accepts Move from the context menu, and the board reports
   * how much work is off screen. `sanitizeHiddenStatuses` refuses a stored
   * value that would hide every column.
   */
  taskHiddenColumns: TaskStatus[];
  /**
   * Repositories whose tasks the global and workspace boards leave out, by
   * repository id (`taskHiddenRepositories.ts`). A task goes by its primary
   * repository; the repository's own board still shows everything, and the
   * board says how many tasks it is keeping off screen.
   */
  taskHiddenRepositories: string[];
  /**
   * Chips a board card carries. Title and the priority pip are not optional —
   * a card without them cannot be read or triaged at a glance.
   */
  taskCardFields: TaskCardField[];
  /**
   * How the Tasks board groups cards into lanes. Saved with a view, like the
   * layout; `effectiveSwimlane` decides what the current layout can draw.
   */
  taskSwimlane: Swimlane;
  /**
   * How the Tasks board orders cards when no search ranks them: most urgent
   * first (the default) or the board's own order, the only one a card can be
   * moved within. Saved with a view, like the lanes.
   */
  taskOrder: TaskOrder;
  /**
   * Saved views and work-in-progress limits, per board (`boardKey`): the
   * global board, each workspace's and each repository's. Bounded and
   * sanitized by `sanitizeBoards`.
   */
  taskBoards: Record<string, BoardPrefs>;
  /** Whether the scope navigator lists archived workspaces. */
  taskShowArchivedWorkspaces: boolean;
  /**
   * Whether the Tasks scope navigator is tucked away. A collapsed navigator
   * is opened from the board toolbar as an overlay, so the choice gives the
   * board its full width without removing the scopes.
   */
  taskNavigatorCollapsed: boolean;
  /** How the Tasks scope navigator orders its Repositories list. */
  taskRepositorySort: TaskRepositorySort;
  /**
   * What Return does in the board's quick-add line.
   *
   * `"assist"` saves the typed line exactly as `"manual"` does and then asks
   * the configured model for a title and description to review. Off by
   * default, and stored rather than derived: it changes what a keystroke does,
   * so the reader has to choose it once, not every time.
   *
   * Note the asymmetry with the *engine* choice, which deliberately does not
   * persist (see `TaskManviAssist`). Both modes always work — the manual one
   * unconditionally, the drafting one degrading to "task saved, and here is
   * why the model could not run" — whereas a remembered engine can become a
   * dead button on a machine that later turned it off.
   */
  taskQuickAddAssist: boolean;
  /**
   * The agent handoff a task launch starts from: provider, connection and
   * permission mode.
   *
   * The checkout path is deliberately *not* here. It is derived per launch
   * from the repository's own identity and the tabs currently open, so a
   * remembered path can never point an agent at a directory that has since
   * moved. `sanitizeHandoff` also refuses to restore `bypass`: see its note.
   */
  taskHandoff: HandoffSettings;
  /*
   * Whether the terminal dock is showing is NOT here: it is per repository
   * tab, on `RepoSession.terminalOpen`. It lived here as one workspace-wide
   * boolean on the reasoning that per-tab state would need a `version` bump
   * of the session blob and so push older builds into legacy recovery — but
   * `PersistedTab.viewSections`, added in the same commit, shows an optional
   * field needs no bump at all. The workspace-wide flag meant opening a shell
   * in one repository opened the dock over every other repository visited,
   * and started a PTY in each.
   */
  /** Dock height in CSS pixels, clamped on read; the user drags to resize. */
  terminalDockHeight: number;
  terminalDockWidth: number;
  /** Commit details pane height in CSS pixels, clamped on read; the user drags to resize. */
  commitPaneHeight: number;
  terminalFontSize: number;
  /** Optional terminal-specific font family name, or `""` to inherit the global code font. */
  terminalFontFamily: string;
  /** Terminal line height multiplier (1.0–2.0), clamped on read and write. */
  terminalLineHeight: number;
  /** xterm minimumContrastRatio (1–21; 1 disables contrast boosting), clamped on read and write. */
  terminalMinimumContrastRatio: number;
  /** Active cursor shape inside embedded terminals. */
  terminalCursorStyle: TerminalCursorStyle;
  /** Whether the terminal cursor blinks. */
  terminalCursorBlink: boolean;
  /** Optional 16-color ANSI palette override ("theme" preserves active theme/preset ANSI). */
  terminalAnsiPreset: TerminalAnsiPreset;
  /**
   * Rows of history a shell terminal keeps, and the (smaller) amount an agent
   * CLI or task-run terminal keeps. xterm allocates `cols * 12` bytes per row
   * whether or not it holds text, and every visited repository tab keeps its
   * terminals mounted; see `TERMINAL_SCROLLBACK_MIN`. Read when a terminal is
   * created, and applied to live ones when changed.
   */
  terminalScrollback: number;
  terminalAgentScrollback: number;
  /**
   * Builds xterm's accessibility tree — a row list plus a live region that
   * announces new output — so VoiceOver and other assistive technology can
   * read the terminal at all. Without it the grid is a canvas of glyphs with
   * no accessible text behind it.
   *
   * Opt-in rather than always on because the tree is rebuilt as output
   * arrives, which is a real cost on a session that prints continuously, and
   * the web gives no reliable signal that a screen reader is running. It does
   * NOT make the shell's current input line an editable accessible field:
   * xterm's focused textarea stays empty by design, so tools that expand text
   * by reading and rewriting the focused field still cannot act here.
   */
  terminalScreenReader: boolean;
  /**
   * macOS only: treat Option as Meta in terminals, so Option+B / Option+F send
   * ESC b / ESC f (word motion) instead of composing a glyph. On by default.
   * Turn off to type characters your layout puts on Option, such as `@` on a
   * German keyboard. Applied to live terminals.
   */
  terminalOptionAsMeta: boolean;
  /**
   * Glide a mouse-wheel notch over about 150 ms instead of moving several rows
   * at once (`terminal/scrollFeel.ts`). On by default; a trackpad always
   * scrolls directly, and the system's reduced-motion preference turns the
   * glide off whatever this says. Applied to live terminals.
   */
  terminalSmoothWheel: boolean;
  /**
   * Draw terminals on screen through WebGL rather than the DOM (see
   * `terminal/gpuRenderer.ts`). On by default; turning it off returns every
   * live session to the DOM renderer at once, for a GPU or driver that draws
   * it wrong. Hidden sessions never hold a context either way.
   */
  terminalGpu: boolean;
  /**
   * Automatically copies non-whitespace terminal text selections to the
   * clipboard on mouse/keyboard selection completion. On by default.
   */
  terminalCopyOnSelect: boolean;
  /**
   * Shows a prompt box under agent terminals (`AgentComposer`): an ordinary
   * text field, so dictation and writing tools that edit the focused field
   * (DevType's voice and proofread actions) work on a prompt before Send
   * types it into the agent. Off by default.
   */
  terminalAgentComposer: boolean;
  terminalLauncher: SessionKind;
  /** Map of dismissed coach mark IDs. */
  seenCoachMarks: Record<string, boolean>;
  /** Collapsible sidebar Getting Started checklist state. */
  gettingStarted: GettingStartedPrefs;
  /**
   * Opt-in automatic release check. Off by default: GitPulse makes no network
   * request about itself until the user asks for one.
   */
  checkForUpdates: boolean;
  /** Epoch ms of the last completed automatic check; 0 means never. */
  lastUpdateCheckAt: number;
  /**
   * Whether the next launch after a crash offers a crash report. On by
   * default: the dialog only ever shows a local, editable preview, and nothing
   * is sent until a send button is pressed.
   */
  offerCrashReports: boolean;
  /** Version whose update notice the user dismissed ("" means none). */
  dismissedUpdateVersion: string;
  /**
   * Whether a release check may announce a beta (`X.Y.Z-beta.N`) as well as
   * a stable release. Off by default: nobody is offered a beta unasked.
   */
  includeBetaUpdates: boolean;
  /**
   * Opt-in automatic coverage generation. Off by default: generating coverage
   * runs the repository's own test suites, which costs minutes of CPU and
   * writes artifacts (coverage.out, .coverage, lcov.info) into the working
   * tree. GitPulse does not do that to a repository until the user asks.
   */
  autoRunCoverage: boolean;
  /**
   * Workspace fallback coverage pass/gate threshold (0–100%). Used only when a
   * repository defines no `.waylode/coverage-policy.json` and no statically
   * discovered test config (`vitest.config.*`, `jest.config.*`, `pyproject.toml`,
   * `scripts/check-coverage-floor.mjs`).
   */
  coveragePassThreshold: number;
  /**
   * Workspace fallback coverage warning cutoff (0–100%, clamped <= pass
   * threshold). Used only when no repository policy or config exists.
   */
  coverageWarnThreshold: number;
  /**
   * Automatic GitHub Dependabot and code scanning fetch when a repository
   * opens. Off by default (opt-in): uses the `gh` CLI path the Health panel
   * uses when enabled.
   */
  autoScanGithubAlerts: boolean;
  /**
   * Which default `autoScanGithubAlerts` was last reconciled against.
   * Pre-revision-1 `true` was the old default rather than an opt-in, so a read
   * that finds it under an older revision moves it to `false` once.
   */
  autoScanGithubAlertsRev: number;
  /**
   * Global offline mode. Off by default: when enabled (or when
   * `WAYLODE_OFFLINE=1` is set in the environment), outbound non-loopback
   * network requests fail fast in both frontend and Rust.
   */
  offlineMode: boolean;
  /**
   * Default parent directory prefilled in the Clone modal. Empty string means
   * no default is saved and the user picks a folder on each clone.
   */
  defaultCloneDir: string;
  /**
   * Whether a terminal bell or OSC notice counts as an agent waiting on the
   * reader, on the board, the task pane, the Agents view and the menu-bar
   * count. Off by default (opt-in): turning this on counts terminal bells from
   * agents without hooks on those surfaces. While off, the Agents view also
   * stops listing a bell as a reason (the task pane and the board still show
   * the bell and only stop counting it). A request an agent reports through
   * its hooks (`needs-you`, `error`) counts either way. Owned by
   * `sessionActivity`, which cannot import this store, so every change is
   * pushed to it from here.
   */
  bellAsksForReader: boolean;
  /**
   * Which default `bellAsksForReader` was last reconciled against. Pre-revision-1
   * `true` was the old default written by every preference save rather than an
   * opt-in, so a read that finds it under an older revision moves it to `false`
   * once; `BELL_ASKS_FOR_READER_REV` is written back on every save, so turning
   * the opt-in on afterwards stays `true`.
   */
  bellAsksForReaderRev: number;
  /**
   * Watch scope sent with `cmd_watch_repo`. Narrow by default; an unknown
   * stored value reads as narrow. Changing it re-registers every live watch
   * (`repoStore` subscribes).
   */
  watchScope: WatchScope;
  /**
   * The external editor "Open in editor" hands a file to. `auto` takes the
   * first installed of VS Code, Antigravity IDE, Cursor and Zed; an unknown stored value reads
   * as `auto`, so a preference can never become something Rust has not named.
   */
  preferredEditor: EditorChoice;
  /** Schema version stamped on every persisted interface-preferences blob. */
  schemaVersion: number;
  /**
   * Cosmetically hidden sections (`"<view>:<section>"`): only the tab is gone.
   * The palette, the menu and the ⌥ chords still open it. This is NOT a disable
   * list; turning a section off is Settings → Features (`section:*`), which
   * Rust owns and which closes every door.
   */
  hiddenSections: string[];
  /** Preferred order of repository view tabs in the header. */
  viewOrder: ViewTab[];
  /**
   * Cosmetically hidden global surface tabs (`"fleet" | "tasks" | "agents"`):
   * only the header tab is gone, and an open surface keeps its tab. Like
   * `hiddenViews`, not a disable list: turning a surface off is Settings →
   * Features (`surface:*`).
   */
  hiddenSurfaces: GlobalSurfaceName[];
  /** Side of the workspace the primary sidebar attaches to. */
  sidebarSide: SidebarSide;
  /** Edge of the workspace the terminal dock attaches to when docked. */
  terminalDockPosition: TerminalDockPosition;
  /** Whether the sidebar and terminal dock take docked layout room or float as overlays. */
  panelModes: PanelModes;
  /** Focus / Zen mode: hides non-essential window chrome while keeping shortcuts & palette live. */
  zenMode: boolean;
  /** Per-widget visibility toggles on the bottom StatusBar. */
  statusBarWidgets: Record<StatusBarWidgetId, boolean>;
  /** User keybinding overrides keyed by action id (`action -> chord`). */
  keymapOverrides: Record<string, string>;
  /** Active workspace preset/profile id, or null when customized freely. */
  activeProfileId: string | null;
  /** User-saved portable workspace profiles (`waylode-profile/1`). */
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
    language: bool(record.language, true),
    cadence: bool(record.cadence, true),
    host_load: bool(record.host_load, true),
    manvi: bool(record.manvi, true),
    palette: bool(record.palette, true),
    shortcuts: bool(record.shortcuts, true),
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

const STORAGE_KEY = "gitpulse_interface_prefs";

/** Current persisted schema version for `gitpulse_interface_prefs`. */
export const INTERFACE_PREFS_SCHEMA_VERSION = 1;

/**
 * Revision of the branch row layout default. Bumped to 1 when the default
 * moved from two lines to three; see `branchRowLayoutRev`.
 */
export const BRANCH_ROW_LAYOUT_REV = 1;

/**
 * The layout to use for a stored value, reconciled once against the new
 * default.
 *
 * - Not a layout (garbage, missing): the default.
 * - "two-line" saved before revision 1: the old default rather than a
 *   choice, so it becomes the new default. Made once: every save writes the
 *   revision, so a "two-line" picked afterwards is kept.
 * - Anything else, including "one-line" at any revision: as stored.
 */
export function migrateBranchRowLayout(stored: unknown, storedRev: unknown): BranchRowLayout {
  if (!isBranchRowLayout(stored)) return DEFAULT_BRANCH_ROW_LAYOUT;
  const reconciled = typeof storedRev === "number" && storedRev >= BRANCH_ROW_LAYOUT_REV;
  if (stored === "two-line" && !reconciled) return DEFAULT_BRANCH_ROW_LAYOUT;
  return stored;
}

/**
 * Revision of the `bellAsksForReader` default. Bumped to 1 when the default
 * moved from on to opt-in (`false`); see `bellAsksForReaderRev`.
 */
export const BELL_ASKS_FOR_READER_REV = 1;

/**
 * Whether a stored `bellAsksForReader` opts in, reconciled once against the
 * opt-in default.
 *
 * - Not `true` (`false`, missing, corrupt): `false` — an unreadable value
 *   never opts a reader in.
 * - `true` saved before revision 1: the old default rather than a choice, so
 *   it becomes `false` once. Every save writes `BELL_ASKS_FOR_READER_REV`, so
 *   turning the setting on afterwards is kept.
 * - `true` at or after revision 1: `true`.
 */
export function migrateBellAsksForReader(stored: unknown, storedRev: unknown): boolean {
  if (stored !== true) return false;
  return typeof storedRev === "number" && storedRev >= BELL_ASKS_FOR_READER_REV;
}

/**
 * Revision of the `showGithubAvatars` default. Bumped to 1 when the default
 * moved from on to opt-in (`false`); see `showGithubAvatarsRev`.
 */
export const SHOW_GITHUB_AVATARS_REV = 1;

/**
 * Whether a stored `showGithubAvatars` opts in, reconciled once against the
 * opt-in default.
 */
export function migrateShowGithubAvatars(stored: unknown, storedRev: unknown): boolean {
  if (stored !== true) return false;
  return typeof storedRev === "number" && storedRev >= SHOW_GITHUB_AVATARS_REV;
}

/**
 * Revision of the `autoScanGithubAlerts` default. Bumped to 1 when the default
 * moved from on to opt-in (`false`); see `autoScanGithubAlertsRev`.
 */
export const AUTO_SCAN_GITHUB_ALERTS_REV = 1;

/**
 * Whether a stored `autoScanGithubAlerts` opts in, reconciled once against the
 * opt-in default.
 */
export function migrateAutoScanGithubAlerts(stored: unknown, storedRev: unknown): boolean {
  if (stored !== true) return false;
  return typeof storedRev === "number" && storedRev >= AUTO_SCAN_GITHUB_ALERTS_REV;
}

const DEFAULTS: InterfacePrefs = {
  ...APPEARANCE_DEFAULTS,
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
  showGithubAvatars: false,
  showGithubAvatarsRev: SHOW_GITHUB_AVATARS_REV,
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
  agentsHiddenColumns: [],
  agentsCompact: false,
  agentsFilter: "all",
  agentsGroupByRepo: "auto",
  taskLayout: "board",
  taskDensity: "comfortable",
  taskHiddenColumns: [],
  taskHiddenRepositories: [],
  taskCardFields: [...DEFAULT_TASK_CARD_FIELDS],
  taskSwimlane: "none",
  taskOrder: "priority",
  taskBoards: {},
  taskShowArchivedWorkspaces: true,
  taskNavigatorCollapsed: false,
  taskRepositorySort: DEFAULT_TASK_REPOSITORY_SORT,
  taskQuickAddAssist: false,
  taskHandoff: defaultHandoff(),
  terminalDockHeight: TERMINAL_DOCK_DEFAULT_HEIGHT,
  terminalDockWidth: TERMINAL_DOCK_DEFAULT_WIDTH,
  commitPaneHeight: COMMIT_PANE_BOUNDS.fallback,
  terminalFontSize: TERMINAL_FONT_DEFAULT,
  terminalFontFamily: "",
  terminalLineHeight: TERMINAL_LINE_HEIGHT_DEFAULT,
  terminalMinimumContrastRatio: TERMINAL_CONTRAST_DEFAULT,
  terminalCursorStyle: TERMINAL_CURSOR_STYLE_DEFAULT,
  terminalCursorBlink: TERMINAL_CURSOR_BLINK_DEFAULT,
  terminalAnsiPreset: TERMINAL_ANSI_PRESET_DEFAULT,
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
  gettingStarted: {
    collapsed: true,
    dismissed: false,
    completed: {
      openRepo: false,
      chooseMode: false,
      tryPalette: false,
      optionalTools: false,
    },
  },
  checkForUpdates: false,
  lastUpdateCheckAt: 0,
  offerCrashReports: true,
  dismissedUpdateVersion: "",
  includeBetaUpdates: isBetaVersion(APP_VERSION),
  autoRunCoverage: false,
  coveragePassThreshold: 80,
  coverageWarnThreshold: 50,
  autoScanGithubAlerts: false,
  autoScanGithubAlertsRev: AUTO_SCAN_GITHUB_ALERTS_REV,
  offlineMode: false,
  defaultCloneDir: "",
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
  panelModes: { ...DEFAULT_PANEL_MODES },
  zenMode: false,
  statusBarWidgets: { ...DEFAULT_STATUS_BAR_WIDGETS },
  keymapOverrides: {},
  activeProfileId: null,
  savedProfiles: [],
};

function clampCoverageThreshold(value: unknown, fallback: number): number {
  if (typeof value !== "number" || !Number.isFinite(value)) return fallback;
  return Math.min(100, Math.max(0, Math.round(value * 10) / 10));
}

const KNOWN_PREF_KEYS = new Set<string>(Object.keys(DEFAULTS));
/** Retired or migrated keys that must never be resurrected in storage. */
const RETIRED_PREF_KEYS = new Set<string>([
  "showWalkthroughButton",
  "showHeaderActionLabels",
  "fleetOpen",
]);
const UNSAFE_OBJECT_KEYS = new Set<string>(["__proto__", "constructor", "prototype"]);
const MAX_PRESERVED_UNKNOWN_KEYS = 64;

/**
 * Unknown top-level keys from storage (e.g. written by a newer Waylode build)
 * preserved across downgrade read -> write cycles without polluting typed
 * `InterfacePrefs` state.
 */
let preservedUnknownKeys: Record<string, unknown> = {};
let preservedSchemaVersion: number = INTERFACE_PREFS_SCHEMA_VERSION;

function sanitizeCoachMarks(value: unknown): Record<string, boolean> {
  if (!value || typeof value !== "object" || Array.isArray(value)) return {};
  const out: Record<string, boolean> = {};
  for (const [key, entry] of Object.entries(value as Record<string, unknown>)) {
    if (UNSAFE_OBJECT_KEYS.has(key)) continue;
    if (typeof entry === "boolean") out[key] = entry;
  }
  return out;
}

function sanitizeGettingStarted(value: unknown): GettingStartedPrefs {
  const defaults = DEFAULTS.gettingStarted;
  if (!value || typeof value !== "object" || Array.isArray(value)) {
    return {
      collapsed: defaults.collapsed,
      dismissed: defaults.dismissed,
      completed: { ...defaults.completed },
    };
  }
  const raw = value as Record<string, unknown>;
  const rawCompleted =
    raw.completed && typeof raw.completed === "object" && !Array.isArray(raw.completed)
      ? (raw.completed as Record<string, unknown>)
      : {};
  return {
    collapsed: typeof raw.collapsed === "boolean" ? raw.collapsed : defaults.collapsed,
    dismissed: typeof raw.dismissed === "boolean" ? raw.dismissed : defaults.dismissed,
    completed: {
      openRepo: rawCompleted.openRepo === true,
      chooseMode: rawCompleted.chooseMode === true,
      tryPalette: rawCompleted.tryPalette === true,
      optionalTools: rawCompleted.optionalTools === true,
    },
  };
}

/**
 * A copy no caller can use to mutate DEFAULTS. The nested array and record
 * survive a spread by reference, so `{ ...DEFAULTS }` alone would hand every
 * reset the same `hiddenViews` instance.
 */
function freshDefaults(): InterfacePrefs {
  return {
    ...DEFAULTS,
    hiddenViews: [...DEFAULTS.hiddenViews],
    hiddenSections: [],
    viewOrder: [...VIEW_TABS],
    hiddenSurfaces: [],
    panelModes: { ...DEFAULT_PANEL_MODES },
    statusBarWidgets: { ...DEFAULT_STATUS_BAR_WIDGETS },
    keymapOverrides: {},
    savedProfiles: [],
    fleetHiddenColumns: [...DEFAULTS.fleetHiddenColumns],
    agentsHiddenColumns: [...DEFAULTS.agentsHiddenColumns],
    taskHiddenColumns: [...DEFAULTS.taskHiddenColumns],
    taskHiddenRepositories: [...DEFAULTS.taskHiddenRepositories],
    taskCardFields: [...DEFAULTS.taskCardFields],
    taskBoards: {},
    taskHandoff: { ...DEFAULTS.taskHandoff },
    seenCoachMarks: { ...DEFAULTS.seenCoachMarks },
    gettingStarted: {
      collapsed: DEFAULTS.gettingStarted.collapsed,
      dismissed: DEFAULTS.gettingStarted.dismissed,
      completed: { ...DEFAULTS.gettingStarted.completed },
    },
  };
}

/** Stored preferences are user data: a wrong type falls back, never throws. */
function bool(value: unknown, fallback: boolean): boolean {
  return typeof value === "boolean" ? value : fallback;
}

/**
 * Upper bound on stored column keys.
 *
 * The grid has eleven columns; anything past a generous multiple of that came
 * from something other than the toggle, and an unbounded array read out of
 * `localStorage` on every load is a slow leak nobody would notice.
 */
const MAX_STORED_COLUMNS = 32;

/**
 * Column keys from storage: strings only, deduped, bounded.
 *
 * Deliberately does not check the keys against the grid's own column list.
 * Doing so would make this store depend on the Fleet view's internals to read
 * a preference, and an unknown key is already harmless — the grid hides a
 * column by looking its key up, so a stale one from an older build simply
 * matches nothing. What must not happen is an unbounded or non-string array,
 * and that is what this rejects.
 */
function columnKeys(value: unknown, fallback: string[]): string[] {
  if (!Array.isArray(value)) return [...fallback];
  const seen = new Set<string>();
  for (const entry of value) {
    if (typeof entry !== "string" || entry === "") continue;
    seen.add(entry);
    if (seen.size >= MAX_STORED_COLUMNS) break;
  }
  return [...seen];
}

const LEGACY_DENSITY_KEY = "gitpulse_density_mode";

function readLegacyDensity(): Density {
  try {
    return densityFromLegacy(window.localStorage.getItem(LEGACY_DENSITY_KEY));
  } catch {
    return densityFromLegacy(null);
  }
}

function readLegacyPanelModes(): PanelModes {
  try {
    return parsePanelModes(window.localStorage.getItem(PANEL_MODE_STORAGE_KEY));
  } catch {
    return { ...DEFAULT_PANEL_MODES };
  }
}

function readPrefs(): InterfacePrefs {
  preservedUnknownKeys = {};
  preservedSchemaVersion = INTERFACE_PREFS_SCHEMA_VERSION;
  if (typeof window === "undefined" || !window.localStorage) return freshDefaults();
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    // No stored preferences yet: a reader who only ever changed the old
    // density or panel-mode settings still has them under their legacy keys.
    if (!raw) {
      return {
        ...freshDefaults(),
        density: readLegacyDensity(),
        panelModes: readLegacyPanelModes(),
      };
    }
    const rawParsed: unknown = JSON.parse(raw);
    if (!rawParsed || typeof rawParsed !== "object" || Array.isArray(rawParsed)) {
      return freshDefaults();
    }
    const parsed = rawParsed as Partial<InterfacePrefs> & {
      fleetOpen?: unknown;
      [key: string]: unknown;
    };
    if (
      typeof parsed.schemaVersion === "number" &&
      Number.isInteger(parsed.schemaVersion) &&
      parsed.schemaVersion >= INTERFACE_PREFS_SCHEMA_VERSION
    ) {
      preservedSchemaVersion = parsed.schemaVersion;
    }
    let keptUnknown = 0;
    for (const [key, value] of Object.entries(parsed)) {
      if (
        KNOWN_PREF_KEYS.has(key) ||
        RETIRED_PREF_KEYS.has(key) ||
        UNSAFE_OBJECT_KEYS.has(key) ||
        value === undefined
      ) {
        continue;
      }
      if (keptUnknown >= MAX_PRESERVED_UNKNOWN_KEYS) break;
      preservedUnknownKeys[key] = value;
      keptUnknown += 1;
    }
    return {
      ...sanitizeAppearance({
        ...parsed,
        // Before the density merge the preference lived under its own key.
        density: parsed.density ?? readLegacyDensity(),
      }),
      accent: isAccentId(parsed.accent) ? parsed.accent : DEFAULTS.accent,
      reduceMotion: bool(parsed.reduceMotion, DEFAULTS.reduceMotion),
      // Strictly `true`: a stored value this build cannot read must not turn a
      // private-API switch on.
      nativeGlass: parsed.nativeGlass === true,
      highRefresh: parsed.highRefresh === true,
      timestampStyle: isTimestampStyle(parsed.timestampStyle)
        ? parsed.timestampStyle
        : DEFAULTS.timestampStyle,
      branchRowLayout: migrateBranchRowLayout(parsed.branchRowLayout, parsed.branchRowLayoutRev),
      branchRowLayoutRev: BRANCH_ROW_LAYOUT_REV,
      diffLayout: isDiffLayout(parsed.diffLayout) ? parsed.diffLayout : DEFAULTS.diffLayout,
      diffWordWrap: bool(parsed.diffWordWrap, DEFAULTS.diffWordWrap),
      diffSyntaxHighlight: bool(
        parsed.diffSyntaxHighlight,
        DEFAULTS.diffSyntaxHighlight,
      ),
      diffIgnoreWhitespace: bool(
        parsed.diffIgnoreWhitespace,
        DEFAULTS.diffIgnoreWhitespace,
      ),
      tabWidth: isTabWidth(parsed.tabWidth) ? parsed.tabWidth : DEFAULTS.tabWidth,
      showLanguageBar: bool(parsed.showLanguageBar, DEFAULTS.showLanguageBar),
      codePercentageMode:
        parsed.codePercentageMode === "all" ? "all" : "code-only",
      showHarnessBadges: bool(parsed.showHarnessBadges, DEFAULTS.showHarnessBadges),
      showGraphAvatars: bool(parsed.showGraphAvatars, DEFAULTS.showGraphAvatars),
      showGithubAvatars: migrateShowGithubAvatars(
        parsed.showGithubAvatars,
        parsed.showGithubAvatarsRev,
      ),
      showGithubAvatarsRev: SHOW_GITHUB_AVATARS_REV,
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
      autoHideRepoTabs: bool(parsed.autoHideRepoTabs, DEFAULTS.autoHideRepoTabs),
      stackWorktreeTabs: bool(parsed.stackWorktreeTabs, DEFAULTS.stackWorktreeTabs),
      collapseInactiveGroupTabs: bool(parsed.collapseInactiveGroupTabs, DEFAULTS.collapseInactiveGroupTabs),
      collapseInactiveIncludeShells: bool(parsed.collapseInactiveIncludeShells, DEFAULTS.collapseInactiveIncludeShells),
      showStatusIcon: parsed.showStatusIcon === true,
      hideDockWhenClosed: bool(parsed.hideDockWhenClosed, DEFAULTS.hideDockWhenClosed),
      statusIconCounts: parsed.statusIconCounts === true,
      diagnosticsButton: isDiagnosticsButtonMode(parsed.diagnosticsButton)
        ? parsed.diagnosticsButton
        : DEFAULTS.diagnosticsButton,
      headerLabels: readHeaderLabelMode(parsed, DEFAULTS.headerLabels),
      globalSurface: parsed.globalSurface === "tasks" || parsed.globalSurface === "fleet" || parsed.globalSurface === "agents" || parsed.globalSurface === "repository"
        ? parsed.globalSurface
        : parsed.fleetOpen === true ? "fleet" : "repository",
      fleetPulseOpen: bool(parsed.fleetPulseOpen, DEFAULTS.fleetPulseOpen),
      fleetHiddenColumns: columnKeys(parsed.fleetHiddenColumns, DEFAULTS.fleetHiddenColumns),
      fleetCompact: bool(parsed.fleetCompact, DEFAULTS.fleetCompact),
      agentsHiddenColumns: columnKeys(parsed.agentsHiddenColumns, DEFAULTS.agentsHiddenColumns),
      agentsCompact: bool(parsed.agentsCompact, DEFAULTS.agentsCompact),
      agentsFilter: isAgentFilter(parsed.agentsFilter) ? parsed.agentsFilter : DEFAULTS.agentsFilter,
      agentsGroupByRepo: isAgentGroupMode(parsed.agentsGroupByRepo) ? parsed.agentsGroupByRepo : DEFAULTS.agentsGroupByRepo,
      taskLayout: isBoardLayout(parsed.taskLayout) ? parsed.taskLayout : DEFAULTS.taskLayout,
      taskDensity: isTaskDensity(parsed.taskDensity) ? parsed.taskDensity : DEFAULTS.taskDensity,
      // Both sanitizers bound and normalize the stored array; neither can
      // return a board with no columns or a card shape the board cannot draw.
      taskHiddenColumns: sanitizeHiddenStatuses(parsed.taskHiddenColumns),
      taskHiddenRepositories: sanitizeHiddenRepositories(parsed.taskHiddenRepositories),
      taskCardFields: sanitizeCardFields(parsed.taskCardFields),
      taskSwimlane: isSwimlane(parsed.taskSwimlane) ? parsed.taskSwimlane : DEFAULTS.taskSwimlane,
      taskOrder: isTaskOrder(parsed.taskOrder) ? parsed.taskOrder : DEFAULTS.taskOrder,
      taskBoards: sanitizeBoards(parsed.taskBoards),
      taskShowArchivedWorkspaces: bool(
        parsed.taskShowArchivedWorkspaces,
        DEFAULTS.taskShowArchivedWorkspaces,
      ),
      taskNavigatorCollapsed: bool(parsed.taskNavigatorCollapsed, DEFAULTS.taskNavigatorCollapsed),
      taskRepositorySort: isTaskRepositorySort(parsed.taskRepositorySort)
        ? parsed.taskRepositorySort
        : DEFAULTS.taskRepositorySort,
      // Anything unrecognizable falls back to manual. A stored value this
      // build cannot read must not be the one that spends a model call.
      taskQuickAddAssist: bool(parsed.taskQuickAddAssist, DEFAULTS.taskQuickAddAssist),
      taskHandoff: sanitizeHandoff(parsed.taskHandoff),
      terminalFontSize: typeof parsed.terminalFontSize === "number" ? clampTerminalFontSize(parsed.terminalFontSize) : TERMINAL_FONT_DEFAULT,
      terminalFontFamily: normalizeFamily(parsed.terminalFontFamily) ?? "",
      terminalLineHeight: clampTerminalLineHeight(parsed.terminalLineHeight),
      terminalMinimumContrastRatio: clampTerminalMinimumContrastRatio(parsed.terminalMinimumContrastRatio),
      terminalCursorStyle: isTerminalCursorStyle(parsed.terminalCursorStyle)
        ? parsed.terminalCursorStyle
        : TERMINAL_CURSOR_STYLE_DEFAULT,
      terminalCursorBlink: bool(parsed.terminalCursorBlink, TERMINAL_CURSOR_BLINK_DEFAULT),
      terminalAnsiPreset: isTerminalAnsiPreset(parsed.terminalAnsiPreset)
        ? parsed.terminalAnsiPreset
        : TERMINAL_ANSI_PRESET_DEFAULT,
      terminalScrollback: clampTerminalScrollback(parsed.terminalScrollback, TERMINAL_SCROLLBACK_DEFAULT),
      terminalAgentScrollback: clampTerminalScrollback(
        parsed.terminalAgentScrollback,
        TERMINAL_AGENT_SCROLLBACK_DEFAULT,
      ),
      terminalScreenReader: bool(parsed.terminalScreenReader, DEFAULTS.terminalScreenReader),
      terminalOptionAsMeta: bool(parsed.terminalOptionAsMeta, DEFAULTS.terminalOptionAsMeta),
      terminalSmoothWheel: bool(parsed.terminalSmoothWheel, DEFAULTS.terminalSmoothWheel),
      terminalGpu: bool(parsed.terminalGpu, DEFAULTS.terminalGpu),
      terminalCopyOnSelect: bool(parsed.terminalCopyOnSelect, DEFAULTS.terminalCopyOnSelect),
      terminalAgentComposer: bool(parsed.terminalAgentComposer, DEFAULTS.terminalAgentComposer),
      terminalLauncher: SESSION_TYPES.find((launcher) => launcher.kind === parsed.terminalLauncher)?.kind ?? "shell",
      // Clamped on read, not just on write: a height persisted by another
      // build (or hand-edited) must not be able to render a dock too small
      // to grab or tall enough to swallow the view.
      terminalDockHeight:
        typeof parsed.terminalDockHeight === "number"
          ? clampTerminalDockHeight(parsed.terminalDockHeight)
          : DEFAULTS.terminalDockHeight,
      terminalDockWidth:
        typeof parsed.terminalDockWidth === "number"
          ? clampTerminalDockWidth(parsed.terminalDockWidth)
          : DEFAULTS.terminalDockWidth,
      // Same rule as the dock height: validated on read as well as on write.
      commitPaneHeight:
        typeof parsed.commitPaneHeight === "number"
          ? clampPaneHeight(parsed.commitPaneHeight, COMMIT_PANE_BOUNDS)
          : DEFAULTS.commitPaneHeight,
      seenCoachMarks: sanitizeCoachMarks(parsed.seenCoachMarks),
      gettingStarted: sanitizeGettingStarted(parsed.gettingStarted),
      // Anything other than an explicit `true` leaves the check off. A
      // corrupt or partially-written value must never opt a user in.
      checkForUpdates: parsed.checkForUpdates === true,
      // The one opt-out here: only an explicit `false` turns the offer off.
      offerCrashReports: parsed.offerCrashReports !== false,
      // Default to the beta channel on `-beta.N` builds when no stored boolean
      // exists, while preserving an explicit `false` opt-out (and `true` opt-in).
      includeBetaUpdates: bool(parsed.includeBetaUpdates, DEFAULTS.includeBetaUpdates),
      // Same rule, and it matters more here: this one runs the repository's
      // test suites and writes files into the working tree.
      autoRunCoverage: parsed.autoRunCoverage === true,
      coveragePassThreshold: clampCoverageThreshold(
        parsed.coveragePassThreshold,
        DEFAULTS.coveragePassThreshold,
      ),
      coverageWarnThreshold: Math.min(
        clampCoverageThreshold(
          parsed.coveragePassThreshold,
          DEFAULTS.coveragePassThreshold,
        ),
        clampCoverageThreshold(
          parsed.coverageWarnThreshold,
          DEFAULTS.coverageWarnThreshold,
        ),
      ),
      // Reconciled once against the opt-in default: pre-revision `true` resets
      // to `false` once; deliberate opt-ins written at the current revision persist.
      autoScanGithubAlerts: migrateAutoScanGithubAlerts(
        parsed.autoScanGithubAlerts,
        parsed.autoScanGithubAlertsRev,
      ),
      autoScanGithubAlertsRev: AUTO_SCAN_GITHUB_ALERTS_REV,
      // Fail-closed: only an explicit `true` turns offline mode on from storage.
      offlineMode: parsed.offlineMode === true,
      defaultCloneDir:
        typeof parsed.defaultCloneDir === "string"
          ? parsed.defaultCloneDir.trim()
          : DEFAULTS.defaultCloneDir,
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
      panelModes:
        parsed.panelModes !== undefined
          ? sanitizePanelModes(parsed.panelModes)
          : readLegacyPanelModes(),
      zenMode: parsed.zenMode === true,
      statusBarWidgets: sanitizeStatusBarWidgets(parsed.statusBarWidgets),
      keymapOverrides: sanitizeKeymapOverrides(parsed.keymapOverrides),
      activeProfileId:
        typeof parsed.activeProfileId === "string" && parsed.activeProfileId.length > 0
          ? parsed.activeProfileId
          : null,
      savedProfiles: sanitizeSavedProfiles(parsed.savedProfiles),
    };
  } catch {
    /* corrupt or unavailable storage falls back to defaults */
    return freshDefaults();
  }
}

function persist(prefs: InterfacePrefs) {
  if (typeof window === "undefined" || !window.localStorage) return;
  try {
    const payload = {
      ...preservedUnknownKeys,
      ...prefs,
      schemaVersion: Math.max(INTERFACE_PREFS_SCHEMA_VERSION, preservedSchemaVersion),
    };
    window.localStorage.setItem(STORAGE_KEY, JSON.stringify(payload));
  } catch {
    /* ignore quota / private-mode failures */
  }
}

/**
 * How long a changed preference may wait before it is saved. A dock drag or a
 * settings slider changes a preference on every pointer move; each save
 * serializes every preference and writes it synchronously. Moves inside one
 * window share one save, and the page-hide flush covers the window the app
 * is closed in.
 */
export const INTERFACE_PERSIST_DELAY_MS = 250;

function createInterfaceStore() {
  let current = readPrefs();
  setSignalledAsksForReader(current.bellAsksForReader);
  syncBrandLogoStore(current.logoStyle, current.logoPalette);
  const { subscribe, set } = writable<InterfacePrefs>(current);
  const pendingSave = createDeferredWrite(() => persist(current), INTERFACE_PERSIST_DELAY_MS);
  flushOnPageHide(() => pendingSave.flush());

  if (typeof window !== "undefined" && typeof window.addEventListener === "function") {
    window.addEventListener("storage", (event) => {
      if (event.key !== STORAGE_KEY || !event.newValue) return;
      const refreshed = readPrefs();
      current = refreshed;
      setSignalledAsksForReader(refreshed.bellAsksForReader);
      syncBrandLogoStore(refreshed.logoStyle, refreshed.logoPalette);
      set(refreshed);
    });
  }

  function commit(next: InterfacePrefs) {
    pendingSave.cancel();
    current = next;
    persist(next);
    setSignalledAsksForReader(next.bellAsksForReader);
    syncBrandLogoStore(next.logoStyle, next.logoPalette);
    set(next);
  }

  /**
   * Every setter is "merge these fields, then write through", so it lives in
   * one place: a setter that forgot to persist used to be a one-word typo
   * away, and each new preference no longer copies the pattern again.
   *
   * A patch that changes nothing is dropped before it reaches the store: a
   * writable notifies on every object it is given, equal or not, so a drag
   * held still — or clamped at its limit — republished the preferences to
   * every subscriber on each pointer move.
   */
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
    set(current);
    pendingSave.schedule();
  }

  const clampScale = (scale: number) =>
    Math.round(Math.max(0.75, Math.min(1.5, scale)) * 100) / 100;

  return {
    subscribe,
    /** Saves a pending change now; the page-hide handler does the same. */
    flush: () => pendingSave.flush(),
    setAccent: (accent: AccentId) => patch({ accent, customAccent: "" }),
    /** A custom accent (`#rrggbb`); the contrast guard decides what it becomes. `""` returns to the preset. */
    setCustomAccent: (hex: string) => patch({ customAccent: hex }),
    setFontUi: (family: string) => patch({ fontUi: family }),
    setFontMono: (family: string) => patch({ fontMono: family }),
    setDensity: (density: Density) => patch({ density }),
    setRadiusScale: (scale: number) => patch({ radiusScale: scale }),
    /** Sets one appearance's intensity; the other keeps its own. */
    setMaterialIntensity: (theme: Appearance, intensity: number) =>
      patch((prefs) => ({ materialIntensity: { ...prefs.materialIntensity, [theme]: intensity } })),
    setFloatBlur: (px: number) => patch({ floatBlur: Math.round(Math.min(FLOAT_BLUR_MAX, Math.max(0, px))) }),
    setFieldLevel: (level: FieldLevel) => patch({ fieldLevel: level }),
    setFieldHue: (degrees: number) => patch({ fieldHue: degrees }),
    setReduceTransparency: (reduce: boolean) => patch({ reduceTransparency: reduce }),
    setContrastPreference: (contrastPreference: ContrastPreference) => patch({ contrastPreference }),
    /**
     * Takes the theme out of force, with whatever it stamped that is still as it
     * left it: a preset's wallpaper and material, any theme's corner scale and fonts.
     */
    clearTheme: () => patch((prefs) => clearThemePatch(prefs)),
    /** Applies several appearance fields at once (an imported theme), as one save. */
    patchAppearance: (changes: Partial<AppearancePrefs>) => patch(changes),
    /**
     * Puts every Appearance preference back without touching the rest. The
     * reader's saved themes are a library, not a setting, so they stay.
     */
    resetAppearance: () =>
      patch((prefs) => ({
        ...APPEARANCE_DEFAULTS,
        savedThemes: prefs.savedThemes,
        accent: DEFAULT_ACCENT,
        nativeGlass: false,
        highRefresh: false,
      })),
    setBackdrop: (backdrop: BackdropId) => patch({ backdrop }),
    /** 0.1..1; held to the range, so a stray value can only fade, never brighten. */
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
    /**
     * Applies a built-in preset: its theme, wallpaper and material, and switches
     * the window to the preset's appearance, because a theme only draws in its own.
     */
    applyPreset: (preset: ThemePreset) => {
      patch((prefs) => presetPatch(preset, prefs));
      themeStore.setTheme(preset.theme.appearance);
    },
    /** Applies a theme from the reader's shelf, in its own appearance. The wallpaper is left as it is. */
    applyTheme: (theme: WaylodeTheme) => {
      patch(themeSelectionPatch(theme));
      themeStore.setTheme(theme.appearance);
    },
    /** Puts `theme` on the shelf. A full shelf refuses rather than dropping someone's theme. */
    saveTheme: (theme: WaylodeTheme): SaveOutcome => {
      let outcome: SaveOutcome = "full";
      patch((prefs) => {
        const next = withSavedTheme(prefs.savedThemes, theme);
        outcome = next.outcome;
        return { savedThemes: next.list };
      });
      return outcome;
    },
    removeSavedTheme: (theme: Pick<WaylodeTheme, "name" | "appearance">) =>
      patch((prefs) => ({ savedThemes: withoutSavedTheme(prefs.savedThemes, theme) })),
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
    setCollapseInactiveIncludeShells: (include: boolean) => patch({ collapseInactiveIncludeShells: include }),
    toggleCollapseInactiveIncludeShells: () =>
      patch((prefs) => ({ collapseInactiveIncludeShells: !prefs.collapseInactiveIncludeShells })),
    setDiagnosticsButton: (mode: DiagnosticsButtonMode) =>
      patch({ diagnosticsButton: mode }),
    setHeaderLabels: (mode: HeaderLabelMode) => patch({ headerLabels: mode }),
    /** Adds or removes one view from the header's hidden list. */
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
    setCoveragePassThreshold: (threshold: number) =>
      patch((prefs) => {
        const nextPass = clampCoverageThreshold(threshold, DEFAULTS.coveragePassThreshold);
        return {
          coveragePassThreshold: nextPass,
          coverageWarnThreshold: Math.min(prefs.coverageWarnThreshold, nextPass),
        };
      }),
    setCoverageWarnThreshold: (threshold: number) =>
      patch((prefs) => {
        const nextWarn = clampCoverageThreshold(threshold, DEFAULTS.coverageWarnThreshold);
        return {
          coverageWarnThreshold: Math.min(nextWarn, prefs.coveragePassThreshold),
        };
      }),
    setAutoScanGithubAlerts: (enabled: boolean) =>
      patch({ autoScanGithubAlerts: enabled }),
    setOfflineMode: (enabled: boolean) => patch({ offlineMode: enabled }),
    setDefaultCloneDir: (dir: string) => patch({ defaultCloneDir: dir.trim() }),
    setGlobalSurface: (globalSurface: GlobalSurface) => patch({ globalSurface }),
    setFleetOpen: (open: boolean) => patch({ globalSurface: open ? "fleet" : "repository" }),
    toggleFleet: () => patch((prefs) => ({ globalSurface: prefs.globalSurface === "fleet" ? "repository" : "fleet" })),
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
    toggleAgentsColumn: (key: string) =>
      patch((prefs) => ({
        agentsHiddenColumns: prefs.agentsHiddenColumns.includes(key)
          ? prefs.agentsHiddenColumns.filter((column) => column !== key)
          : [...prefs.agentsHiddenColumns, key],
      })),
    showAllAgentsColumns: () => patch({ agentsHiddenColumns: [] }),
    toggleAgentsCompact: () => patch((prefs) => ({ agentsCompact: !prefs.agentsCompact })),
    setAgentsFilter: (agentsFilter: AgentFilter) => patch({ agentsFilter }),
    setAgentsGroupByRepo: (mode: AgentGroupMode) =>
      patch({ agentsGroupByRepo: isAgentGroupMode(mode) ? mode : DEFAULTS.agentsGroupByRepo }),
    setTaskLayout: (taskLayout: BoardLayout) => patch({ taskLayout }),
    setTaskDensity: (taskDensity: TaskDensity) => patch({ taskDensity }),
    /** Adds or removes one status column; never hides the last visible one. */
    toggleTaskColumn: (status: TaskStatus) =>
      patch((prefs) => ({ taskHiddenColumns: toggleHiddenStatus(prefs.taskHiddenColumns, status) })),
    showAllTaskColumns: () => patch({ taskHiddenColumns: [] }),
    /** Hides one repository's tasks from the global and workspace boards, or shows them again. */
    toggleTaskRepositoryHidden: (repositoryId: string) =>
      patch((prefs) => ({ taskHiddenRepositories: toggleHiddenRepository(prefs.taskHiddenRepositories, repositoryId) })),
    showAllTaskRepositories: () => patch({ taskHiddenRepositories: [] }),
    setTaskCardFields: (fields: readonly TaskCardField[]) =>
      patch({ taskCardFields: sanitizeCardFields([...fields]) }),
    toggleTaskCardField: (field: TaskCardField) =>
      patch((prefs) => ({
        taskCardFields: sanitizeCardFields(
          prefs.taskCardFields.includes(field)
            ? prefs.taskCardFields.filter((entry) => entry !== field)
            : [...prefs.taskCardFields, field],
        ),
      })),
    setTaskSwimlane: (lane: Swimlane) => patch({ taskSwimlane: isSwimlane(lane) ? lane : "none" }),
    setTaskOrder: (order: TaskOrder) => patch({ taskOrder: isTaskOrder(order) ? order : DEFAULTS.taskOrder }),
    /** A column's work-in-progress limit on one board; null removes it. */
    setTaskWipLimit: (board: string, status: TaskStatus, limit: number | null) =>
      patch((prefs) => ({ taskBoards: setWipLimit(prefs.taskBoards, board, status, limit) })),
    /**
     * Save the board's current view under a name, or replace the view of
     * that name. The result says what happened, including a refusal.
     */
    saveTaskView: (board: string, name: string, snapshot: TaskViewSnapshot, newId: () => string): SaveViewResult => {
      let result: SaveViewResult = { ok: false, reason: "The view was not saved." };
      patch((prefs) => {
        result = saveView(prefs.taskBoards, board, name, snapshot, newId);
        return result.ok ? { taskBoards: result.boards } : {};
      });
      return result;
    },
    deleteTaskView: (board: string, id: string) =>
      patch((prefs) => ({ taskBoards: deleteView(prefs.taskBoards, board, id) })),
    /** Put a saved view's layout preferences back; the board restores its own filters. */
    applyTaskView: (view: SavedTaskView) =>
      patch({
        taskLayout: view.layout,
        taskDensity: view.density,
        taskSwimlane: view.swimlane,
        taskOrder: view.order,
        taskHiddenColumns: [...view.hiddenColumns],
        taskCardFields: [...view.cardFields],
      }),
    setTaskShowArchivedWorkspaces: (show: boolean) => patch({ taskShowArchivedWorkspaces: show }),
    setTaskNavigatorCollapsed: (collapsed: boolean) => patch({ taskNavigatorCollapsed: collapsed }),
    setTaskRepositorySort: (sort: TaskRepositorySort) =>
      patch({ taskRepositorySort: isTaskRepositorySort(sort) ? sort : DEFAULTS.taskRepositorySort }),
    setTaskQuickAddAssist: (assist: boolean) => patch({ taskQuickAddAssist: assist }),
    /**
     * Remembers the last handoff a reader chose.
     *
     * Sanitized on the way in as well as on the way out, so a caller cannot
     * persist `bypass` or an impossible provider/connection pair even by
     * passing one directly.
     */
    setTaskHandoff: (settings: HandoffSettings) =>
      patch({ taskHandoff: sanitizeHandoff(reconcileHandoff(settings)) }),
    /** Restores every Tasks board view preference without touching the rest. */
    resetTaskView: () =>
      patch({
        taskLayout: DEFAULTS.taskLayout,
        taskDensity: DEFAULTS.taskDensity,
        taskHiddenColumns: [],
        taskCardFields: [...DEFAULT_TASK_CARD_FIELDS],
        // Saved views and limits are the reader's records, not a view
        // setting, so resetting the view keeps them. So are hidden
        // repositories: a reset about layout must not put back a list of
        // repositories the reader took off the board one by one.
        taskSwimlane: DEFAULTS.taskSwimlane,
        taskOrder: DEFAULTS.taskOrder,
        taskShowArchivedWorkspaces: DEFAULTS.taskShowArchivedWorkspaces,
        taskNavigatorCollapsed: DEFAULTS.taskNavigatorCollapsed,
        taskRepositorySort: DEFAULTS.taskRepositorySort,
        taskQuickAddAssist: DEFAULTS.taskQuickAddAssist,
        taskHandoff: defaultHandoff(),
      }),
    setTerminalFontSize: (size: number) => patch({ terminalFontSize: clampTerminalFontSize(size) }),
    setTerminalFontFamily: (family: string) => {
      const normalized = normalizeFamily(family);
      if (normalized !== null) patch({ terminalFontFamily: normalized });
    },
    setTerminalLineHeight: (height: number) =>
      patch({ terminalLineHeight: clampTerminalLineHeight(height) }),
    setTerminalMinimumContrastRatio: (ratio: number) =>
      patch({ terminalMinimumContrastRatio: clampTerminalMinimumContrastRatio(ratio) }),
    setTerminalCursorStyle: (style: TerminalCursorStyle) =>
      patch({ terminalCursorStyle: isTerminalCursorStyle(style) ? style : TERMINAL_CURSOR_STYLE_DEFAULT }),
    setTerminalCursorBlink: (blink: boolean) => patch({ terminalCursorBlink: blink }),
    setTerminalAnsiPreset: (preset: TerminalAnsiPreset) =>
      patch({ terminalAnsiPreset: isTerminalAnsiPreset(preset) ? preset : TERMINAL_ANSI_PRESET_DEFAULT }),
    setTerminalScrollback: (rows: number) =>
      patch({ terminalScrollback: clampTerminalScrollback(rows, TERMINAL_SCROLLBACK_DEFAULT) }),
    setTerminalAgentScrollback: (rows: number) =>
      patch({ terminalAgentScrollback: clampTerminalScrollback(rows, TERMINAL_AGENT_SCROLLBACK_DEFAULT) }),
    setTerminalScreenReader: (on: boolean) => patch({ terminalScreenReader: on }),
    setTerminalOptionAsMeta: (on: boolean) => patch({ terminalOptionAsMeta: on }),
    setTerminalSmoothWheel: (on: boolean) => patch({ terminalSmoothWheel: on }),
    setTerminalGpu: (on: boolean) => patch({ terminalGpu: on }),
    setTerminalCopyOnSelect: (on: boolean) => patch({ terminalCopyOnSelect: on }),
    setTerminalAgentComposer: (on: boolean) => patch({ terminalAgentComposer: on }),
    setTerminalLauncher: (launcher: SessionKind) => patch({ terminalLauncher: SESSION_TYPES.find((l) => l.kind === launcher)?.kind ?? "shell" }),
    setTerminalDockHeight: (px: number) =>
      patch({ terminalDockHeight: clampTerminalDockHeight(px) }),
    setTerminalDockWidth: (px: number) =>
      patch({ terminalDockWidth: clampTerminalDockWidth(px) }),
    setCommitPaneHeight: (px: number) =>
      patch({ commitPaneHeight: clampPaneHeight(px, COMMIT_PANE_BOUNDS) }),
    setOfferCrashReports: (enabled: boolean) => patch({ offerCrashReports: enabled }),
    setCheckForUpdates: (enabled: boolean) =>
      // Turning the check off also clears the dismissal, so re-enabling it
      // later reports honestly instead of staying silent about a version
      // the user dismissed under different settings.
      patch((prefs) => ({
        checkForUpdates: enabled,
        dismissedUpdateVersion: enabled ? prefs.dismissedUpdateVersion : "",
      })),
    /**
     * Switches the release check between stable releases only and stable
     * plus betas. The dismissal and last-check timestamp are cleared, since
     * both were recorded for the other channel's answer.
     */
    setIncludeBetaUpdates: (enabled: boolean) =>
      patch({
        includeBetaUpdates: enabled,
        dismissedUpdateVersion: "",
        lastUpdateCheckAt: 0,
      }),
    /** Records that an automatic check completed, restarting the throttle. */
    markUpdateChecked: (at: number) => patch({ lastUpdateCheckAt: at }),
    /** Silences the notice for one specific version only. */
    dismissUpdateVersion: (version: string) => patch({ dismissedUpdateVersion: version }),
    dismissCoachMark: (id: string) =>
      patch((prefs) => ({ seenCoachMarks: { ...prefs.seenCoachMarks, [id]: true } })),
    resetCoachMarks: () => patch({ seenCoachMarks: {} }),
    updateGettingStarted: (updater: (current: GettingStartedPrefs) => GettingStartedPrefs) =>
      patch((prefs) => ({
        gettingStarted: sanitizeGettingStarted(updater(prefs.gettingStarted)),
      })),
    setBellAsksForReader: (on: boolean) => patch({ bellAsksForReader: on }),
    setWatchScope: (scope: WatchScope) => patch({ watchScope: isWatchScope(scope) ? scope : "narrow" }),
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
    setPanelMode: (panel: keyof PanelModes, mode: PanelMode) =>
      patch((prefs) => {
        const nextMode = isPanelMode(mode) ? mode : DEFAULT_PANEL_MODES[panel];
        if (prefs.panelModes[panel] === nextMode) return {};
        return { panelModes: { ...prefs.panelModes, [panel]: nextMode } };
      }),
    togglePanelMode: (panel: keyof PanelModes) =>
      patch((prefs) => ({
        panelModes: {
          ...prefs.panelModes,
          [panel]: prefs.panelModes[panel] === "docked" ? "overlay" : "docked",
        },
      })),
    setPanelModes: (modes: Partial<PanelModes>) =>
      patch((prefs) => {
        const next = sanitizePanelModes({ ...prefs.panelModes, ...modes });
        if (next.sidebar === prefs.panelModes.sidebar && next.dock === prefs.panelModes.dock) {
          return {};
        }
        return { panelModes: next };
      }),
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
    /** Resets only the keys belonging to a Settings section without touching user libraries. */
    resetSection: (fields: ReadonlyArray<keyof InterfacePrefs>) =>
      patch(() => {
        const defaults = freshDefaults();
        const next: Partial<InterfacePrefs> = {};
        for (const field of fields) {
          (next as Record<string, unknown>)[field as string] = defaults[field];
        }
        return next;
      }),
    /** User-facing "Restore defaults" in Settings: preserves saved themes, task boards, and profiles. */
    restoreUserDefaults: () => {
      const defaults = freshDefaults();
      commit({
        ...defaults,
        savedThemes: [...current.savedThemes],
        taskBoards: { ...current.taskBoards },
        savedProfiles: [...current.savedProfiles],
      });
    },
    reset: () => {
      preservedUnknownKeys = {};
      preservedSchemaVersion = INTERFACE_PREFS_SCHEMA_VERSION;
      commit(freshDefaults());
    },
  };
}

export const interfaceStore = createInterfaceStore();

function pickAppearancePrefs(prefs: InterfacePrefs): AppearancePrefs {
  return {
    accent: prefs.accent,
    customAccent: prefs.customAccent,
    customTheme: prefs.customTheme,
    customThemeByAppearance: prefs.customThemeByAppearance,
    fontUi: prefs.fontUi,
    fontMono: prefs.fontMono,
    density: prefs.density,
    radiusScale: prefs.radiusScale,
    materialIntensity: prefs.materialIntensity,
    floatBlur: prefs.floatBlur,
    fieldLevel: prefs.fieldLevel,
    fieldHue: prefs.fieldHue,
    reduceTransparency: prefs.reduceTransparency,
    contrastPreference: prefs.contrastPreference,
    backdrop: prefs.backdrop,
    wallpaperIntensity: prefs.wallpaperIntensity,
    wallpaperMotion: prefs.wallpaperMotion,
    savedThemes: prefs.savedThemes,
    logoStyle: prefs.logoStyle,
    logoPalette: prefs.logoPalette,
  };
}

function sameAppearancePrefs(a: AppearancePrefs, b: AppearancePrefs): boolean {
  return (
    Object.is(a.accent, b.accent) &&
    Object.is(a.customAccent, b.customAccent) &&
    Object.is(a.customTheme, b.customTheme) &&
    Object.is(a.customThemeByAppearance?.dark ?? null, b.customThemeByAppearance?.dark ?? null) &&
    Object.is(a.customThemeByAppearance?.light ?? null, b.customThemeByAppearance?.light ?? null) &&
    Object.is(a.fontUi, b.fontUi) &&
    Object.is(a.fontMono, b.fontMono) &&
    Object.is(a.density, b.density) &&
    Object.is(a.radiusScale, b.radiusScale) &&
    Object.is(a.materialIntensity.dark, b.materialIntensity.dark) &&
    Object.is(a.materialIntensity.light, b.materialIntensity.light) &&
    Object.is(a.floatBlur, b.floatBlur) &&
    Object.is(a.fieldLevel, b.fieldLevel) &&
    Object.is(a.fieldHue, b.fieldHue) &&
    Object.is(a.reduceTransparency, b.reduceTransparency) &&
    Object.is(a.contrastPreference, b.contrastPreference) &&
    Object.is(a.backdrop, b.backdrop) &&
    Object.is(a.wallpaperIntensity, b.wallpaperIntensity) &&
    Object.is(a.wallpaperMotion, b.wallpaperMotion) &&
    Object.is(a.savedThemes, b.savedThemes) &&
    Object.is(a.logoStyle, b.logoStyle) &&
    Object.is(a.logoPalette, b.logoPalette)
  );
}

/**
 * Projects `store` down to the keys `planAppearance` reads and suppresses
 * emissions whenever an unrelated preference changes.
 */
export function selectAppearancePrefs(store: Readable<InterfacePrefs>): Readable<AppearancePrefs> {
  let last: AppearancePrefs | null = null;
  return derived<Readable<InterfacePrefs>, AppearancePrefs>(store, (value, set) => {
    const next = pickAppearancePrefs(value);
    if (last === null || !sameAppearancePrefs(last, next)) {
      last = next;
      set(next);
    }
  });
}

export const appearancePrefs: Readable<AppearancePrefs> = selectAppearancePrefs(interfaceStore);

// The document follows the preferences from here on, whichever window or test
// harness imported the store first; there is one subscription and it lives as
// long as the page. It is a no-op without a document.
installAppearance({
  prefs: appearancePrefs,
  theme: themeStore,
  platform: hostPlatform,
  customBackdrop: customWallpaper,
  headroom: hostHeadroom,
});
// The moving wallpaper, beside the still: it decides on its own inputs (the
// host's power and load among them) and owns the one layer that moves.
installWallpaperMotion({
  prefs: interfaceStore,
  platform: hostPlatform,
  custom: customWallpaper,
  pulse: hostLoadPulse,
  startPulse: startHostLoad,
});
installHeaderLabels(interfaceStore);
