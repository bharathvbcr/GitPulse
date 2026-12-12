<script lang="ts">
  import { composeMaviThread, showMaviThread } from "../mavi/navigate";
  import { continueInMavi } from "../mavi/handoff";
  import { MAVI_MODES } from "../mavi/client";
  import { buildElementHandoffDrafts, MAX_MAVI_ATTACHMENTS } from "../mavi/attachments";
  import { maviStore } from "../mavi/store.svelte";
  import { formatRichElementPrompt, type ElementHandoffPayload } from "../browser/elementPicker";
  import { onDestroy, onMount, tick, untrack, type Snippet } from "svelte";
  import { hostPlatform } from "../stores/platformStore";
  import { platformChord, shortcutTextLabel } from "../ui/platformCopy";
  import { accessibleName } from "../ui/accessibleName";
  import { get } from "svelte/store";
  import { interfaceStore } from "../stores/interfaceStore";
  import { keymapStore } from "../stores/keymapStore";
  import { hostPressure, resourceProfile } from "../stores/hostLoadStore";
  import { prewarmTabLimit } from "../resourceBudgets";
  import { closeWithConfirmation, sessionByNativeId, terminalSessions, type TerminalSessionRecord } from "../terminal/sessionRegistry";
  import { terminalSessionLimit } from "../terminal/sessionLimit";
  import type { ResizeCause } from "../terminal/resizeLog";
  import { agentDefaultsStore, loadAgentDefaults } from "../stores/agentDefaultsStore";
  import { defaultsToAgentWorktree, type PermissionMode } from "../terminal/agentDefaults";
  import type { FocusOutcome } from "../terminal/sessionFocus";
  import { shouldPreserveFocusOnPanePointerDown } from "../keyboard/terminalFocus";
  import { claimedFileOpen, claimedReference, isPromptLauncher, terminalLaunchRequests } from "../terminal/launchRequests";
  import {
    findMainCheckoutAgentOccupant,
    generateIsolatedWorktreeSlug,
    isAgentDockLauncher,
    siblingWorktreeSpec,
    type AgentDockLauncher,
    type PendingCheckoutGuard,
  } from "../terminal/worktreeLaunchGuard";
  import {
    forgetRecipients,
    pickRecipient,
    publishRecipients,
    recipientChoice,
    type RecipientCandidate,
  } from "../terminal/recipient";
  import { clearTray, contextTrays, trayBytes, trayProblem, trayText } from "../terminal/contextTray";
  import { requestPin } from "../files/pinRequests";
  import { requestTreeReveal, treeRevealRequest } from "../files/revealRequests";
  import { createSplitPublisher, livePeerIdsByTerminal, messageSplitAgent, reachableAgentsByGroup, splitPublishPayload } from "../terminal/splitPeers";
  import { fetchAgentPeers } from "../agents/collaboration";
  import { agentAlertStore } from "../agents/alertStore.svelte";
  import { jumpToAgentAlert, pickNextAlert } from "../agents/alertJump";
  import { opensExplorerPage } from "../files/explorerPageGesture";
  import {
    dockExplorerMove,
    isFreshExplorerRequest,
    setDockExplorerShown,
    requestSidebarExplorerFocus,
    resolveFileOpen,
    sidebarExplorerRepo,
    sidebarNavStore,
    type ResolvedFileOpen,
    type SidebarFileOpenTarget,
  } from "../sidebar/layoutStore";
  import { lastSurface } from "../ui/lastSurface";
  import { taskTerminalRequests, taskTerminalHolds, consumeTaskTerminalRequest, heldElsewhere, holdTaskTerminal, launchFor, releaseTaskTerminal, requestFor, type HostCandidate, type TaskTerminalRequest } from "../terminal/taskLaunches";
  import { displayName, isCaseInsensitiveFs, sameRepo } from "../repos/paths";
  import { consoleLaunchRequests, consumeConsoleLaunch } from "../terminal/consoleLaunches";
  import { boundedCommand, retainCommand, retainExecutions } from "../terminal/consoleHistory";
  import { harnessStore } from "../stores/harnessStore";
  import { dockSection, dockSectionForChord, dockStatus, type DockSection } from "../terminal/dockSections";
  import { invoke } from "../ipc/invoke";
  import {
    Trash,
    Check,
    CircleAlert,
    Shield,
    SquareTerminal,
    X,
    Plus,
    Search,
    ChevronDown,
    Maximize2,
    Pin,
    PinOff,
    Minimize2,
    Columns2,
    Rows2,
    FolderTree,
    MessagesSquare,
    PanelLeft,
    PanelLeftClose,
    Send,
    GitBranch,
    Pencil,
    ChevronLeft,
    ChevronRight,
    Eye,
    RotateCw,
    ListPlus,
    Lock,
    LockOpen,
    Radio,
    Bookmark,
    BookmarkPlus,
    TriangleAlert,
    Clock,
    Play,
  } from "@lucide/svelte";
  import { formatCountdown, providerLabel, rateLimitResumeStore } from "../terminal/rateLimitResume.svelte";
  import LiveSpendHud from "./LiveSpendHud.svelte";
  import {
    captureSplitRecipe,
    materializeRecipeTree,
    splitRecipesStore,
    type SavedSplitRecipe,
  } from "../terminal/splitRecipes";
  import {
    canBroadcastToPanes,
    dispatchBroadcastIntent,
    eligibleBroadcastPaneIds,
    type BroadcastIntent,
  } from "../terminal/broadcastRouter";
  import { tokenizeCommand } from "../terminal/tokenize";
  import type { TerminalRunResult } from "../terminal/runResult";
  import { isImeComposition } from "../keyboard/imeGuard";
  import { terminalFocusShortcuts } from "../keyboard/terminalFocus";
  import { consumeTerminalDockFocus, terminalDockFocusRequest } from "../terminal/dockFocus";
  import { copyText } from "../desktop/clipboard";
  import { openPopoutWindow } from "../windowing/popout";
  import { describeError } from "../ui/copy/describeFailure";
  import TerminalSession from "./TerminalSession.svelte";
  import BrowserSession from "./BrowserSession.svelte";
  import TerminalFilePane from "./TerminalFilePane.svelte";
  import ExplorerRail from "./files/ExplorerRail.svelte";
  import DockHeader from "./DockHeader.svelte";
  import PaneResizeMenu from "./PaneResizeMenu.svelte";
  import {
    findSplitPaneResizeInfo,
    splitBranchRatioForPanePercent,
  } from "../terminal/splitPaneResize";
  import DockAgentsSection, { type DockAgentRow } from "./DockAgentsSection.svelte";
  import DockConsoleSection, { type ConsoleExecutionEntry } from "./DockConsoleSection.svelte";
  import {
    clampExplorerSidebarWidth,
    TERMINAL_EXPLORER_WIDTH_DEFAULT,
    TERMINAL_EXPLORER_WIDTH_MAX,
    TERMINAL_EXPLORER_WIDTH_MIN,
    terminalExplorerSidebar, keepsRailPin, resolveDockRail } from "../terminal/explorerSidebar";
  import {
    NO_FOLLOW_TARGET,
    adoptFollowPane,
    decideFollow,
    followPaneOpen,
    type FollowPaneCandidate,
    type FollowTarget,
  } from "../terminal/followAgent";
  import { CONTEXT_UNKNOWN, closeQuestion, startDirFrom } from "../terminal/sessionContext";
  import { stopChildrenQuestion } from "../terminal/stopChildren";
  import LegacySessions from "./LegacySessions.svelte";
  import { protectedSkipOf, type KillOrigin } from "../terminal/killOrigin";
  import { noteProtection, partitionByProtection, protectedSessions, setSessionProtected, sparedNotice } from "../terminal/protection";
  import { askConfirm, askText } from "../stores/modalStore";
  import { toastStore } from "../stores/toastStore";
  import { openTaskForRun } from "../workbench/taskOpen";
  import { groupSessionsByRepository, sessionRow, summarizeCheckout, type CheckoutTab } from "../terminal/checkoutLabel";
  import { sessionCountLabel, sessionIsLive, sessionListCommand, sessionListNotice, sessionStatusLabel } from "../terminal/sessionList";
  import { forgetEndedTail } from "../terminal/endedBuffer";
  import { panelTabCounts } from "../terminal/panelTabCounts";
  import { activityAttentionLabel, activityToAgentStatus, sessionActivity } from "../terminal/sessionActivity";
  import { scrollbackSnapshots } from "../terminal/scrollbackSnapshot";
  import { createPrewarmLedger, pageWarmCount, whenIdle, PREWARM_GAP_MS, PREWARM_SETTLE_MAX_MS, PREWARM_START_DELAY_MS } from "../terminal/prewarm";
  import { hasRenderedBox } from "../terminal/viewControls";
  import {
    nextSplitChildGrids,
    SplitSeqBook,
  } from "../terminal/splitChildGrid";
  import { interruptSupervisedSession, stopSupervisedSession } from "../terminal/supervisedChild";
  import { detachedAdoptionFailed, detachedAdoptionSettled, isAdoptedSession, parseListing, peekAdoptedSession, reclaimAdoptedSession } from "../terminal/detachedSessions";
  import {
    buildRestoredStrip,
    buildTabStrip,
    composeWorkspaceWithStrip,
    leafMetaForTab,
    mergeRestoredTabs,
    restoreStep,
    parsePersistedTabStrip,
    planReloadRestore,
    stripWorthWaitingFor,
    type AdoptedFact,
  } from "../terminal/reloadRestore";
  import { isTauri } from "../platform";
  import {
    describeEndState,
    dismissSessionLedgerRow,
    filterOffersForRepo,
    reopenAllSessionLedgerOffers,
    reopenBannerHeading,
    reopenSessionLedgerOffer,
    offerRows,
    reopenableOffers,
    topLevelOffers,
    sessionLedgerStore,
    subscribeSessionLedger,
  } from "../terminal/sessionLedger";
  import { formatDroppedPathsForSession, relativeToRepo } from "../terminal/dropFormatting";
  import { classifyDropRegion, terminalDropZones, type DropRegion } from "../terminal/dropZoneRegistry";
  import {
    agentEvents,
    consumePendingChildSpawns,
    validSupervisionEvent,
    type TerminalAgentTouchedFilePayload,
    type TerminalChildClosedPayload,
    type TerminalChildSpawnedPayload,
    type TerminalOpenFileRequestPayload,
    type TerminalSupervisionEventPayload,
  } from "../terminal/agentEvents";
  import type { AgentOscStatus } from "../terminal/commandBlocks";
  import {
    gatePostureBadge,
    isolationReducedBadge,
    ledgerEventToCommandEntry,
    mergeCommandEntries,
    oscAttentionLabel,
    oscStatusBadge,
    supervisionEventToCommandEntry,
    type DockAgentCommandEntry,
  } from "../terminal/dockAgents";
  import type { LedgerEvent } from "../ledger/types";
  import type { EffectiveIsolation } from "../isolation/types";
  import { getCollisionRisk } from "../insights/client";
  import type { CollisionRisk } from "../insights/types";
  import { createAdaptiveTimer } from "../runtime/adaptiveTimer";
  import {
    adjacentPane,
    allGroupedPaneIds,
    applyTabStripDrop,
    buildTabStripSegments,
    chooseSplitPartner,
    pairJoinTargets,
    type PairJoinTarget,
    chooseSplitReplacementSlot,
    classifyTabStripDropZone,
    coLocateTabsForGroups,
    computeConstrainedSplitLayout,
    computeTabDropHint,
    cycleSplitGroup,
    cycleVisibleSplitPane,
    detachTabToStripEnd,
    equalizeSplits,
    findGroupForPane,
    flipSplitOrientation,
    hasPane,
    planChildSplit,
    leafPaneIds,
    MAX_SPLIT_PANES,
    minimumSplitHeight,
    movePaneToSplit,
    moveSplitGroupByStep,
    moveSplitGroupToStripEnd,
    moveTabWithGroups,
    normalizeSplitGroups,
    orderGroupsByTabOrder,
    parsePersistedSplitWorkspace,
    recordGroupActivePane,
    remapSplitGroups,
    removePaneAndReequalize,
    removePaneFromGroups,
    removeSplitGroup,
    renameSplitGroup,
    reorderSplitGroupInStrip,
    replacePane,
    resizeBranch,
    serializeSplitWorkspace,
    splitGroupDisplayLabel,
    splitPane,
    summarizeHiddenSplitSiblings,
    summarizeSplitGroupAttention,
    swapPanes,
    swapWithAdjacentSplitPane,
    terminalSplitChord,
    upsertSplitGroup,
    visiblePaneIds,
    type PersistedSplitLeafMeta,
    type SashDescriptor,
    type SplitDirection,
    type SplitGroup,
    type SplitNode,
    type TabDropZone,
    type TabStripDropMode,
  } from "../terminal/splitTree";
  import AccessibleTabList from "./a11y/AccessibleTabList.svelte";
  import LauncherIcon from "./LauncherIcon.svelte";
  import RepoLogo from "./RepoLogo.svelte";
  import {
    activateTab,
    childTabsForParent,
    dockTabTypesFor,
    offeredDockTabKind,
    sessionTypesFor,
    canOpenTab,
    MAX_STRIP_TABS,
    closeTab,
    cycleTab,
    initialState,
    launcherLabel,
    isHandoffCapableLauncher,
    isSupervisedAgentSession,
    openAttachedChildTab,
    openCheckoutTab,
    openTab,
    sanitizeWorktreeSlug,
    tabFor,
    paneOnScreen,
    setTabAutoWake,
    setTabPermissionMode,
    setTabPurpose,
    setTabResume,
    setTabStartDir,
    setTabInitialCommand,
    type BrowserPageState,
    type ResumeLaunch,
    setTabTitle,
    setTabUrl,
    toggleTabPinned,
    browserTabFor,
    openBrowserTab,
    fileTabFor,
    canRepointFileTab,
    keepFileTabFor,
    normalizePaneFilePath,
    openFileTab,
    openSnippetTab,
    setTabFile,
    renameTab,
    tabDisplayTitle,
    tabLabel,
    effectiveSessionTitle,
    isGenericLauncherTitle,
    stripTitleSpinner,
    terminalTabChord,
    terminalTabDestination,
    type AgentLauncherKind,
    type SessionKind,
    type LauncherKind,
    type TabKind,
    type TabState,
    type TerminalTab,
  } from "../terminal/tabs";
  import {
    crowdedTabStrip,
    filterLaunchers,
    filterSessionRecords,
    filterTerminalTabs,
    stepSearchIndex,
  } from "../terminal/tabSearch";
  import { bindHorizontalWheel, scrollChildIntoHorizontalView } from "../dom/overflowHint";
  import { observeResize } from "../dom/observeResize";
  import { portal } from "../dom/portal";
  import { LAYERS } from "../ui/layers";
  import { createMoveCoalescer } from "../terminal/fitSchedule";
  import { popover, restoreFocusTo, popoverExit } from "../ui/popover";

  /** The shared wire shape; aliased for this panel's existing call sites. */
  type TerminalRunResponse = TerminalRunResult;

  let {
    repoPath = null,
    visible = true,
    dockDragging = false,
    onClose,
    expanded = false,
    onToggleExpanded,
    dockMode = "docked",
    onToggleDockMode,
    dockResizeAction,
    onGoToSession,
    onOpenInCodeView,
    onOpenExternalInCodeView,
    onOpenExplorerPage,
    onCreateAgentWorktree,
    onRunWorktreeAction,
    checkouts = [],
  }: {
    repoPath?: string | null;
    /** False while another repository's panel (or a closed dock) is showing. */
    visible?: boolean;
    /** True while the dock height separator is actively dragged. */
    dockDragging?: boolean;
    onClose?: () => void;
    expanded?: boolean;
    onToggleExpanded?: () => void;
    /** Whether the dock floats over the view or takes its own row; the dock owns the choice. */
    dockMode?: "docked" | "overlay";
    onToggleDockMode?: () => void;
    dockResizeAction?: Snippet;
    /**
     * Brings a session from the cross-repository Sessions list on screen,
     * switching repository tabs when it lives in another one.
     *
     * Supplied by the dock because it needs the repository store, which this
     * panel deliberately cannot see — see `goToSession`.
     */
    onGoToSession?: (session: TerminalSessionRecord) => Promise<FocusOutcome>;
    onOpenInCodeView?: (path: string, line: number | null) => void;
    /**
     * Opens a cross-repo or read-only browse-folder file in the main Code view.
     * Supplied by the dock so this panel stays decoupled from repository state.
     */
    onOpenExternalInCodeView?: (
      rootPath: string,
      filePath: string,
      line: number | null,
      folderMode: boolean,
    ) => void | Promise<void>;
    /**
     * Shows the full Explorer page in the main window. The docked Explorer's
     * header button and a double-click on its empty space call it; without
     * it (a host with no main page) neither is offered.
     */
    onOpenExplorerPage?: () => void;
    /**
     * Provisions a sibling Git worktree on behalf of this panel's repository
     * tab via the dock's `MutationTarget`, keeping this panel decoupled from
     * the repository store.
     */
    onCreateAgentWorktree?: (
      targetPath: string,
      newBranch: string,
    ) => Promise<{ ok: true; path: string } | { ok: false; error: string | null }>;
    /** Launches the repository's approved worktree hooks `run` script for a worktree. */
    onRunWorktreeAction?: (worktreePath: string) => Promise<unknown>;
    /**
     * The open repository tabs, for naming the checkout each listed session
     * runs in (repository, checkout, agent worktree), and for deciding which
     * queued task terminals this panel hosts (`taskLaunches.hostTabFor`).
     * Handed in by the dock for the same reason as `onGoToSession`; without
     * it a row falls back to what its path alone says, and the panel takes
     * only requests for its own checkout.
     */
    checkouts?: readonly (CheckoutTab & HostCandidate)[];
  } = $props();

  type ExecutionEntry = ConsoleExecutionEntry;

  let commandInput = $state("");
  let history = $state<string[]>([]);
  let executions = $state<ExecutionEntry[]>([]);
  let running = $state(false);
  let discardedExecutions = $state(0);
  let validationError = $state<string | null>(null);
  /**
   * A session-level failure (Go to, Task link, Close). Kept apart from the
   * Console input's `validationError` and rendered panel-level, because those
   * actions run in Shell mode, where the Console's input bar is not on screen.
   */
  let sessionError = $state<string | null>(null);
  let copiedId = $state<string | null>(null);

  let inputEl = $state<HTMLInputElement | null>(null);
  let tabScroller: HTMLDivElement | undefined = $state();
  /** Copy-feedback reset timer; cleared on teardown so it cannot fire post-unmount. */
  let copiedResetTimer: ReturnType<typeof setTimeout> | null = null;
  let adoptionTimedOut = $state(false);
  let followAgent = $state(false);
  /**
   * The one pane Follow Agent drives (`terminal/followAgent.ts`). Follow
   * never navigates a pane it did not open or get handed, never opens a
   * second one, and ends when the user closes that pane or opens a file of
   * their own in it — otherwise every later agent edit popped a new split.
   */
  let followTarget = $state<FollowTarget>(NO_FOLLOW_TARGET);
  const followPaneFile = (tab: FollowPaneCandidate) => normalizePaneFilePath(tab.filePath) ?? null;

  /** Turns follow on, owning `paneId` (a preset's empty file pane) or nothing yet. */
  function startFollowing(paneId: string | null = null) {
    followTarget = paneId ? { paneId, filePath: null } : NO_FOLLOW_TARGET;
    followAgent = true;
  }

  function stopFollowing() {
    followAgent = false;
    followTarget = NO_FOLLOW_TARGET;
  }

  /** Records the pane follow just pointed (or opened) as its own, with the file now in it. */
  function adoptFollowPaneById(paneId: string | undefined) {
    followTarget = adoptFollowPane(
      paneId ? tabState.tabs.find((tab) => tab.id === paneId) : undefined,
      followPaneFile,
    );
  }

  // Closing follow's pane ends follow at once, so the toggle never reads
  // "following" while nothing will be. A takeover is judged at the next edit
  // (`decideFollow`), since follow itself repoints the pane between edits.
  $effect(() => {
    const target = followTarget;
    const tabs = tabState.tabs;
    if (!followAgent || target.paneId === null) return;
    if (!followPaneOpen(target, tabs)) untrack(stopFollowing);
  });

  onMount(() => {
    // A store listens only while someone is subscribed. The sidebar explorer
    // mounts lazily, after the user may already have typed here, so the dock
    // holds the subscription that records "the terminal was last used".
    const releaseLastSurface = lastSurface.subscribe(() => {});
    inputEl?.focus();
    // The session limit is an agent default; read it before the first
    // session so the panel stops where the backend does.
    void loadAgentDefaults().catch(() => {});
    const adoptionFallbackTimer = isTauri()
      ? setTimeout(() => {
          adoptionTimedOut = true;
        }, 1500)
      : null;
    const unsubAgentPanel = agentEvents.subscribePanelEvents({
      onChildSpawned: handleChildSpawned,
      onChildClosed: handleChildClosed,
      onOpenFile: handleAgentOpenFile,
      onTouchedFile: handleAgentTouchedFile,
      onSupervisionEvent: handleSupervisionEvent,
    });
    const unsubSessionLedger = subscribeSessionLedger();
    if (repoPath) {
      for (const pending of consumePendingChildSpawns(repoPath, pathOpts)) {
        handleChildSpawned(pending);
      }
      if (isTauri()) {
        const panelRepo = repoPath;
        void invoke<unknown[]>("cmd_terminal_sessions")
          .then((raw) => {
            if (!Array.isArray(raw) || repoPath !== panelRepo) return;
            for (const entry of raw) {
              const listing = parseListing(entry);
              if (
                !listing ||
                !listing.parent_session_id ||
                !sameRepo(listing.repo, panelRepo, pathOpts) ||
                tabIdForBackendSession(listing.id)
              ) {
                continue;
              }
              handleChildSpawned({
                id: listing.id,
                parent_session_id: listing.parent_session_id,
                repo_path: listing.repo,
                cwd: listing.cwd,
                shell: listing.shell,
                launcher: listing.launcher ?? "shell",
                title: listing.title ?? null,
                name: listing.name ?? undefined,
                split: false,
              });
            }
          })
          .catch(() => {});
        void invoke<unknown[]>("cmd_terminal_supervision_replay", { afterSeq: 0 })
          .then((raw) => {
            if (!Array.isArray(raw) || repoPath !== panelRepo) return;
            for (const entry of raw) {
              const parsed = validSupervisionEvent(entry);
              if (parsed) handleSupervisionEvent(parsed);
            }
          })
          .catch(() => {});
      }
    }
    window.addEventListener("pagehide", flushPendingSplitPersist);
    return () => {
      window.removeEventListener("pagehide", flushPendingSplitPersist);
      flushPendingSplitPersist();
      releaseLastSurface();
      unsubAgentPanel();
      unsubSessionLedger();
      if (adoptionFallbackTimer !== null) clearTimeout(adoptionFallbackTimer);
      if (copiedResetTimer !== null) {
        clearTimeout(copiedResetTimer);
        copiedResetTimer = null;
      }
    };
  });

  // ---------------------------------------------------------------------
  // Interactive shells (PTY), one per tab. They run OUTSIDE the MANVI gate by
  // nature: a shell can execute anything, so claiming gate coverage here would
  // be a check that cannot run reporting what a check that ran reports. The
  // bounded Console tab is the gated surface.
  //
  // Session ownership lives in TerminalSession, one instance per tab. This
  // component owns only the strip: which tabs exist, which is focused, and
  // what each is called. The repository this panel talks to is a prop from
  // the dock — one panel per open repo tab, hidden rather than remounted —
  // so a tab switch cannot kill the shells, and a hidden panel cannot follow
  // `currentPath` into a different worktree.
  // ---------------------------------------------------------------------
  /** The repository store's checkout identity rule, for every path compared here. */
  const pathOpts = { caseInsensitive: isCaseInsensitiveFs() };
  type PtyMode = "shell" | "console";
  /**
   * Which dock section is showing. Shell keeps the tab strip and the pane
   * canvas on screen; Agents and Console hide them (never unmount: a hidden
   * xterm keeps its PTY) and draw their own lens instead. "files" is never a
   * section the dock sits in: it names the Explorer toggle (`showExplorer`),
   * and a dock that saved it before the toggle existed opens in Shell with the
   * Explorer showing.
   */
  let section = $state<DockSection>(untrack(() => {
    const saved = get(dockSection);
    if (saved !== "files") return saved;
    terminalExplorerSidebar.setOpen(true);
    dockSection.set("shell");
    return "shell";
  }));
  /**
   * "shell" while the pane canvas is on screen (the Shell section),
   * "console" while it is not (Console, and the Agents lens, which treats the
   * panes as off-screen exactly as the Console does). Every on-screen check
   * below reads this, so xterm fit and GPU slots follow the section.
   */
  const mode = $derived<PtyMode>(section === "agents" || section === "console" ? "console" : "shell");
  function setSection(next: DockSection) {
    if (next === "files") {
      showExplorer();
      return;
    }
    section = next;
    dockSection.set(next);
  }
  /** Bring the panes back on screen. */
  function showShell() {
    if (section === "agents" || section === "console") setSection("shell");
  }
  /** Whether a queued launch or task request will open this panel's first tab itself. */
  function requestWillOpenFirstTab(): boolean {
    const launch = get(terminalLaunchRequests);
    if (launch && repoPath && sameRepo(launch.repoPath, repoPath, pathOpts)) {
      const needsAnchorShell =
        launch.launcher === "file" &&
        launch.fileOpenMode !== "tab" &&
        get(terminalSessions).length < get(terminalSessionLimit);
      if (!needsAnchorShell) return true;
    }
    // A launch still at its trust question will queue itself on approval.
    if (repoPath && terminalLaunchRequests.awaiting(repoPath, pathOpts)) return true;
    // A panel mounted for a queued request starts empty: the request opener
    // below opens its tab, through the same admission as every other.
    return Boolean(requestFor(get(taskTerminalRequests), repoPath, pathOpts, checkouts));
  }
  function initialTabs(): TabState {
    if (requestWillOpenFirstTab()) return { tabs: [], activeId: null };
    // A reload leaves this repository's tabs saved by session id. Starting with
    // a fresh shell would hide them in Sessions; start empty and let the
    // restore below decide once the host's sessions have been listed.
    if (stripRestorePending) return { tabs: [], activeId: null };
    return initialState();
  }
  /** The tab strip a reload left saved for this repository, if the host can still hold its sessions. */
  function savedStripToRestore() {
    if (!isTauri()) return null;
    const key = splitStorageKey(repoPath);
    if (!key) return null;
    try {
      const strip = parsePersistedTabStrip(globalThis.localStorage?.getItem(key));
      return stripWorthWaitingFor(strip) ? strip : null;
    } catch {
      return null;
    }
  }
  let stripRestorePending = $state(untrack(() => savedStripToRestore() !== null));
  /** Saved tab id to this page's tab id for the restored strip; the split hydration remaps its leaves through it. */
  let restoredIdMap: ReadonlyMap<string, string> | null = null;
  /** The shell opened when the host was slow to list its sessions, so the dock was not left empty. */
  let fallbackShellId: string | null = null;
  /** Restored background tabs whose session is taken over only when first shown. */
  let deferredTabs = $state<ReadonlySet<string>>(new Set());
  let tabState = $state<TabState>(untrack(initialTabs));
  const activeId = $derived(tabState.activeId);
  let sessions = $state<Record<string, TerminalSession | undefined>>({});
  /**
   * Browser tabs, apart from `sessions` on purpose: a browser runs no process,
   * so every terminal-only action (find, scrollback, output, context) reaches
   * `sessions[id]`, finds nothing for a browser tab, and does nothing.
   */
  let browsers = $state<Record<string, BrowserSession | undefined>>({});
  let filePanes = $state<Record<string, TerminalFilePane | undefined>>({});
  let panesViewportEl = $state<HTMLDivElement | null>(null);
  let panesContainerEl = $state<HTMLDivElement | null>(null);
  let panesViewportHeight = $state(0);
  /** The session types this host can open; browser sessions are macOS-only. */
  const sessionTypes = $derived(sessionTypesFor($hostPlatform.browser_sessions));
  const codeViewClick = $derived(platformChord("⌘/Ctrl+Click", "Ctrl+Click", $hostPlatform.os));
  /** All dock tab kinds selectable in Session Typer, including File Explorer. */
  const dockTabTypes = $derived(dockTabTypesFor($hostPlatform.browser_sessions));
  /** What the reader chose last; shown as `nextLauncher` once this host is known to offer it. */
  let chosenLauncher = $state<TabKind>(get(interfaceStore).terminalLauncher);
  const nextLauncher = $derived(offeredDockTabKind(chosenLauncher, $hostPlatform.browser_sessions));
  const activeLauncher = $derived(tabState.tabs.find((tab) => tab.id === activeId)?.launcher ?? null);
  const activeIsNonTerminal = $derived(activeLauncher === "browser" || activeLauncher === "file");
  let splitGroups = $state<SplitGroup[]>([]);
  let zoomedPaneId = $state<string | null>(null);
  let broadcastInput = $state(false);
  let recipesMenuOpen = $state(false);
  let recipeNameDraft = $state("");
  let recipesAnchorEl = $state<HTMLButtonElement | undefined>(undefined);
  const recipesDismissal = $derived({
    anchor: { kind: "element" as const, element: recipesAnchorEl, gap: 4, place: "below" as const, align: "end" as const },
    estimate: { width: 272, height: 220 },
    inset: 8,
    dismiss: { inside: "[data-terminal-recipes-menu], [data-terminal-recipes-btn]", pointer: "pointerdown" as const, escape: "capture" as const },
    onDismiss: () => (recipesMenuOpen = false),
  });
  let draggedTabId = $state<string | null>(null);
  let draggedGroupId = $state<string | null>(null);
  let tabDropHint = $state<TabDropZone | null>(null);
  let tabStripDropHint = $state<{
    tabId?: string;
    groupId?: string;
    detach?: boolean;
    splitDropzone?: boolean;
    mode: TabStripDropMode;
  } | null>(null);
  let fileDropHint = $state<{ paneId: string; region: DropRegion } | null>(null);
  let tabContextMenu = $state<{ tabId: string; x: number; y: number } | null>(null);
  let tabContextMenuOpener: HTMLElement | null = null;
  let splitContextMenu = $state<{
    x: number;
    y: number;
    direction: SplitDirection;
    position: "before" | "after";
  } | null>(null);
  let splitContextMenuOpener: HTMLElement | null = null;
  let groupContextMenu = $state<{ groupId: string; x: number; y: number } | null>(null);
  let groupContextMenuOpener: HTMLElement | null = null;
  /** The stored preference: whether the reader wants the Explorer beside Shell's panes. */
  const explorerPreferenceOpen = $derived($terminalExplorerSidebar.open);
  /**
   * One file tree per checkout. The left sidebar's Explorer outranks this
   * rail: while it shows the checkout this dock's active tab is in, the rail
   * stays closed and the dock's Explorer controls hand focus to the sidebar's
   * tree instead (`showExplorer`). A tab in another worktree still gets its
   * own tree here, because the sidebar is not showing that one.
   */
  /**
   * The checkout the sidebar moved here ("Move Explorer to the dock"): the
   * rail shows that tree, not the active tab's worktree, until the rail is
   * closed or another tab is picked (`railPinnedFor`).
   */
  let railPin = $state<string | null>(null);
  let railPinnedFor: string | null = null;
  /** The checkout the dock's rail shows: a moved tree, else the active tab's (`resolveDockRail`). */
  const dockRail = $derived(
    resolveDockRail({
      pin: railPin,
      activeCheckout: tabState.tabs.find((tab) => tab.id === tabState.activeId)?.checkout,
      repoPath,
      same: (a, b) => sameRepo(a, b, pathOpts),
    }),
  );
  const dockTreeCheckout = $derived(dockRail.path);
  /** The same, as a tab checkout: `undefined` is this panel's own repository. */
  const railTabCheckout = $derived(dockRail.tabCheckout);
  const sidebarOwnsTree = $derived(
    Boolean(dockTreeCheckout && $sidebarExplorerRepo) &&
      sameRepo(dockTreeCheckout as string, $sidebarExplorerRepo as string, pathOpts),
  );
  /** This panel's repository or one of its tabs' checkouts. */
  function holdsCheckout(checkout: string): boolean {
    if (repoPath && sameRepo(checkout, repoPath, pathOpts)) return true;
    return tabState.tabs.some((tab) => Boolean(tab.checkout && sameRepo(tab.checkout, checkout, pathOpts)));
  }
  // A move the sidebar asked for. Answered on mount too when fresh: the move
  // itself opens the dock, so this panel may be mounting because of it.
  let answeredMove = untrack(() => (isFreshExplorerRequest($dockExplorerMove) ? -1 : $dockExplorerMove.n));
  $effect(() => {
    const move = $dockExplorerMove;
    untrack(() => {
      if (move.n === 0 || move.n === answeredMove) return;
      answeredMove = move.n;
      if (!holdsCheckout(move.checkout)) return;
      railPin = move.checkout;
      railPinnedFor = tabState.activeId;
    });
  });
  // Tell the Explorer page which checkout this dock's rail shows, while it is
  // actually on screen, so the page's own rail yields to it.
  const railPanel = Symbol("dock-rail");
  $effect(() => {
    setDockExplorerShown(railPanel, visible && explorerSidebarOpen && mode === "shell" ? dockTreeCheckout : null);
  });
  onDestroy(() => setDockExplorerShown(railPanel, null));
  // The pin lasts until the rail is closed or another tab is picked.
  $effect(() => {
    const open = $terminalExplorerSidebar.open;
    const active = tabState.activeId;
    untrack(() => {
      if (railPin === null) return;
      // Moved before this panel had a tab (the move mounted it): the first tab
      // to become active is the one the tree was moved beside.
      if (railPinnedFor === null && active !== null) {
        railPinnedFor = active;
        return;
      }
      if (!keepsRailPin({ open, activeId: active, pinnedFor: railPinnedFor })) {
        railPin = null;
        railPinnedFor = null;
      }
    });
  });
  /** On screen: the reader's saved choice, unless the sidebar already shows this checkout's tree. */
  const explorerSidebarOpen = $derived(Boolean(repoPath) && explorerPreferenceOpen && !sidebarOwnsTree);
  /** This checkout's tree is on screen, beside Shell's panes (not behind a lens) or in the sidebar: the Explorer toggles read pressed. */
  const explorerShown = $derived((explorerSidebarOpen && mode === "shell") || sidebarOwnsTree);
  /**
   * Some tree outside the file panes already shows this pane's checkout, so
   * its own rail would be a second one. Per pane: in a split, a pane in
   * another worktree keeps its own tree, because nothing else shows that one.
   */
  function outerTreeShows(checkout: string | null | undefined): boolean {
    const path = checkout ?? repoPath;
    if (!path) return false;
    if ($sidebarExplorerRepo && sameRepo(path, $sidebarExplorerRepo, pathOpts)) return true;
    return explorerSidebarOpen && Boolean(dockTreeCheckout) && sameRepo(path, dockTreeCheckout as string, pathOpts);
  }
  // The dock's tree coming on screen folds every file pane's own rail, even one
  // the reader opened by hand while the sidebar held the tree: the tree moved
  // here, so a pane rail beside it would be a second one.
  let dockTreeWasOpen = untrack(() => explorerSidebarOpen);
  $effect(() => {
    const open = explorerSidebarOpen;
    untrack(() => {
      if (open && !dockTreeWasOpen) {
        for (const tab of tabState.tabs) if (tab.launcher === "file" && outerTreeShows(tab.checkout)) filePanes[tab.id]?.yieldExplorer();
      }
      dockTreeWasOpen = open;
    });
  });
  /** The app-wide open target, one setting for this explorer and the sidebar's (`resolveFileOpen`). */
  const explorerOpenTarget = $derived<SidebarFileOpenTarget>($sidebarNavStore.openTarget);
  const DOCK_OPEN_TARGETS = ["auto", "tab", "split"] as const satisfies readonly SidebarFileOpenTarget[];
  const DOCK_OPEN_TARGETS_WITH_CODE = ["auto", "tab", "split", "code"] as const satisfies readonly SidebarFileOpenTarget[];
  const explorerSidebarWidth = $derived($terminalExplorerSidebar.width);
  let explorerResizing = $state(false);
  let explorerAsideEl = $state<HTMLElement | null>(null);
  /**
   * Opening the Explorer from the dock's control (or its chord) puts focus on
   * the rail, so the toggle answers the keyboard the way it answers the mouse.
   * Owed once per opening: nothing the rail does may pull focus again.
   */
  let explorerFocusOwed = false;
  /**
   * Set while the pane-reveal effect below has a reveal scheduled. Opening the
   * Explorer from Agents or Console brings the panes back on screen too, and
   * that reveal focuses the active pane after a tick: run first, the rail's
   * focus would be taken straight back. So the rail waits for the reveal and
   * takes focus after it (`settleExplorerFocus`).
   */
  let paneRevealPending = false;
  function focusExplorerRail() {
    explorerAsideEl
      ?.querySelector<HTMLElement>('[role="tree"], [role="treeitem"], input, button:not(:disabled)')
      ?.focus({ preventScroll: true });
  }
  /** Called by the pane reveal once it has run: the rail takes the focus it was owed. */
  function settleExplorerFocus() {
    if (!explorerFocusOwed) return;
    explorerFocusOwed = false;
    if (explorerSidebarOpen) focusExplorerRail();
  }
  /**
   * The dock's Explorer control. The Explorer is not a place the dock goes: it
   * is the file tree beside Shell's panes. So this brings Shell forward and
   * shows the tree there, or hides it when Shell is already showing it. One
   * file tree per checkout: while the sidebar shows this checkout's tree, the
   * control goes to that one instead of opening a second.
   */
  function showExplorer() {
    if (!repoPath) return;
    if (sidebarOwnsTree) {
      requestSidebarExplorerFocus();
      return;
    }
    const fromLens = section === "agents" || section === "console";
    if (fromLens) setSection("shell");
    if (!fromLens && explorerSidebarOpen) {
      terminalExplorerSidebar.setOpen(false);
      return;
    }
    terminalExplorerSidebar.setOpen(true);
    if (!visible) return;
    explorerFocusOwed = true;
    void tick().then(() => {
      // A reveal is in flight: it hands focus back through settleExplorerFocus.
      if (paneRevealPending) return;
      settleExplorerFocus();
    });
  }
  let selectedExplorerFile = $state<string | null>(null);
  let lastExplorerMod = { altKey: false, metaOrCtrlKey: false };
  /** Where the docked explorer's last click sent a file, for its double-click. */
  let lastExplorerOpen: {
    path: string;
    action: ResolvedFileOpen;
    at: number;
  } | null = null;
  let inlineRenameTabId = $state<string | null>(null);
  let inlineRenameSurface = $state<"tab" | "pane" | null>(null);
  let inlineRenameDraft = $state("");
  let inlineRenameInput = $state<HTMLInputElement | null>(null);
  let inlineRenameGroupId = $state<string | null>(null);
  let inlineRenameGroupDraft = $state("");
  let inlineRenameGroupInput = $state<HTMLInputElement | null>(null);
  const pinnedTabIds = $derived(new Set(tabState.tabs.filter((tab) => tab.pinned).map((tab) => tab.id)));
  const groupedTabIds = $derived(allGroupedPaneIds(splitGroups));
  const activeGroup = $derived(findGroupForPane(splitGroups, activeId));
  const activeGroupIndex = $derived(
    activeGroup ? splitGroups.findIndex((group) => group.id === activeGroup.id) : -1,
  );
  const activeGroupLabel = $derived(
    activeGroup && activeGroupIndex >= 0
      ? splitGroupDisplayLabel(activeGroup, activeGroupIndex, splitGroups.length)
      : null,
  );
  const splitRoot = $derived<SplitNode | null>(activeGroup?.tree ?? null);
  const visibleIds = $derived(visiblePaneIds(splitRoot, activeId, zoomedPaneId));
  /**
   * Unzooming brings every hidden sibling back into the layout at once, and each
   * pane's own observer then fits it as the layout settles: a burst of PTY
   * resizes, some at an intermediate size. Every session is told first, so its
   * fits are held and it fits once after the layout is quiet.
   */
  let lastZoomedPaneId: string | null = null;
  $effect(() => {
    const zoomed = zoomedPaneId;
    untrack(() => {
      const unzoomed = lastZoomedPaneId !== null && zoomed === null;
      lastZoomedPaneId = zoomed;
      if (!unzoomed) return;
      for (const session of Object.values(sessions)) session?.holdFits("unzoom");
    });
  });
  const splitIds = $derived(splitRoot ? visibleIds : null);
  const splitLayout = $derived(
    computeConstrainedSplitLayout(splitRoot, activeId, zoomedPaneId, panesViewportHeight),
  );
  const allSplitLeafIds = $derived(splitRoot ? leafPaneIds(splitRoot) : []);
  /** The panes broadcast could reach: visible terminal panes of the split, not file, browser, or zoomed-out panes. */
  const broadcastEligible = $derived(
    eligibleBroadcastPaneIds({
      splitRoot,
      activeId,
      zoomedPaneId,
      tabs: tabState.tabs,
    }),
  );
  const canBroadcast = $derived(canBroadcastToPanes(broadcastEligible));
  const broadcastTargets = $derived(broadcastInput && canBroadcast ? broadcastEligible : []);

  // Broadcast turns off once fewer than two visible panes could receive it (e.g. when zoomed).
  // The effect never reads `broadcastInput` (it writes it, so a tracked read would make it
  // invalidate itself); the toggle refuses to turn it on below two visible panes instead.
  $effect(() => {
    if (!canBroadcast) {
      broadcastInput = false;
    }
  });

  function handlePaneBroadcastIntent(sourceTabId: string, intent: BroadcastIntent) {
    dispatchBroadcastIntent({
      enabled: broadcastInput,
      sourceTabId,
      eligibleIds: broadcastEligible,
      intent,
      deliver: (targetId, normalizedIntent) => sessions[targetId]?.receiveBroadcastIntent(normalizedIntent),
    });
  }

  let recipeBranchSeq = 0;
  async function saveActiveSplitRecipe() {
    if (!splitRoot) return;
    const rawName =
      recipeNameDraft.trim() ||
      (await askText({
        title: "Save split layout recipe",
        message: "Name this split-pane layout and its pane launchers so you can replay it in one click.",
        placeholder: "e.g. Claude + Tests + Shell",
        confirmLabel: "Save recipe",
      }))?.trim();
    if (!rawName) return;
    const recipe = captureSplitRecipe(rawName, splitRoot, tabState.tabs);
    if (!recipe) {
      toastStore.error("Need at least 2 panes in the active split group to save a recipe.");
      return;
    }
    splitRecipesStore.save(recipe);
    recipeNameDraft = "";
    toastStore.info(`Saved split recipe "${recipe.name}" (${recipe.panes.length} panes).`);
  }

  function replaySplitRecipe(recipe: SavedSplitRecipe) {
    if (!repoPath) return;
    const createdPaneIds: string[] = [];
    for (const spec of recipe.panes) {
      const kind: SessionKind = spec.launcher === "file" || spec.launcher === "browser" ? "shell" : spec.launcher;
      if (!canCreateKind(kind)) {
        sessionError = capacityTitleFor(kind);
        break;
      }
      const createdId = newTab(kind);
      if (!createdId) break;
      if (spec.label) tabState = renameTab(tabState, createdId, spec.label);
      if (spec.initialCommand) tabState = setTabInitialCommand(tabState, createdId, spec.initialCommand);
      createdPaneIds.push(createdId);
    }
    if (createdPaneIds.length < 2) return;
    const materialized = materializeRecipeTree(
      recipe.tree,
      createdPaneIds,
      () => `recipe-${++recipeBranchSeq}`,
    );
    if (materialized && materialized.kind === "branch") {
      zoomedPaneId = null;
      applyGroupsAndCoLocate(
        upsertSplitGroup(splitGroups, materialized, {
          name: recipe.name,
          activePaneId: createdPaneIds[0],
        }),
        activateTab(tabState, createdPaneIds[0]),
      );
    }
    recipesMenuOpen = false;
    toastStore.info(`Opened split recipe "${recipe.name}".`);
  }
  const splitSlotByTabId = $derived.by(() => {
    const map: Record<string, number> = {};
    allSplitLeafIds.forEach((id, index) => {
      map[id] = index + 1;
    });
    return map;
  });
  const groupMetaByTabId = $derived.by(() => {
    const map: Record<
      string,
      {
        group: SplitGroup;
        groupIndex: number;
        label: string;
        slot: number;
        totalSlots: number;
      }
    > = {};
    splitGroups.forEach((group, groupIdx) => {
      const label = splitGroupDisplayLabel(group, groupIdx, splitGroups.length);
      const leaves = leafPaneIds(group.tree);
      leaves.forEach((id, leafIdx) => {
        map[id] = {
          group,
          groupIndex: groupIdx + 1,
          label,
          slot: leafIdx + 1,
          totalSlots: leaves.length,
        };
      });
    });
    return map;
  });
  const tabStripSegments = $derived(buildTabStripSegments(tabState.tabs, splitGroups));
  const orderedStripTabs = $derived(coLocateTabsForGroups(tabState.tabs, splitGroups));
  const activeSplitSlot = $derived(activeId ? splitSlotByTabId[activeId] ?? null : null);
  /** The pane canvas's least height; below it the pane area scrolls (`minimumSplitHeight`). */
  const paneCanvasMinHeight = $derived(minimumSplitHeight(splitRoot, activeId, zoomedPaneId));
  const visibleFileTab = $derived(
    tabState.tabs.find(
      (tab) =>
        tab.launcher === "file" &&
        !tab.snippet &&
        (splitRoot ? visibleIds.includes(tab.id) : tab.id === activeId),
    ) ?? null,
  );
  const hasVisibleFilePane = $derived(
    tabState.tabs.some(
      (tab) => tab.launcher === "file" && (splitRoot ? visibleIds.includes(tab.id) : tab.id === activeId),
    ),
  );
  const activeExplorerFile = $derived(selectedExplorerFile ?? visibleFileTab?.filePath ?? null);
  const stripPairDropTargetId = $derived.by(() => {
    if (!draggedTabId || tabState.tabs.length < 2 || leafPaneIds(splitRoot).length >= MAX_SPLIT_PANES) {
      return null;
    }
    if (splitRoot && hasPane(splitRoot, draggedTabId)) return null;
    if (activeId && activeId !== draggedTabId) return activeId;
    return tabState.tabs.find((tab) => tab.id !== draggedTabId)?.id ?? null;
  });
  let sashDragging = $state(false);
  const layoutDragging = $derived(dockDragging || sashDragging || explorerResizing);

  function applyGroupsAndCoLocate(
    nextGroups: readonly SplitGroup[],
    nextTabState: TabState = tabState,
  ) {
    const validIds = new Set(nextTabState.tabs.map((tab) => tab.id));
    const normalized = normalizeSplitGroups(nextGroups, validIds);
    const coLocated = coLocateTabsForGroups(nextTabState.tabs, normalized);
    const orderedGroups = recordGroupActivePane(
      orderGroupsByTabOrder(normalized, coLocated),
      nextTabState.activeId,
    );
    const tabsChanged =
      coLocated !== nextTabState.tabs || nextTabState.activeId !== tabState.activeId;
    if (tabsChanged || nextTabState !== tabState) {
      tabState =
        coLocated === nextTabState.tabs
          ? nextTabState
          : { tabs: coLocated, activeId: nextTabState.activeId };
    }
    splitGroups = orderedGroups;
  }

  function setActiveSplitTree(nextTree: SplitNode | null) {
    if (!nextTree || nextTree.kind !== "branch") {
      if (activeGroup) applyGroupsAndCoLocate(removeSplitGroup(splitGroups, activeGroup.id));
      return;
    }
    applyGroupsAndCoLocate(
      upsertSplitGroup(splitGroups, nextTree, {
        groupId: activeGroup?.id,
        name: activeGroup?.name,
        activePaneId: activeId,
      }),
    );
  }

  function upsertGroupForAnchor(
    anchorPaneId: string,
    nextTree: SplitNode | null,
    nextTabState: TabState = tabState,
    preferredActivePaneId?: string | null,
  ) {
    const owner = findGroupForPane(splitGroups, anchorPaneId);
    const targetActive = preferredActivePaneId ?? nextTabState.activeId;
    const stateWithFocus =
      targetActive && nextTabState.activeId !== targetActive
        ? activateTab(nextTabState, targetActive)
        : nextTabState;
    applyGroupsAndCoLocate(
      upsertSplitGroup(splitGroups, nextTree, {
        groupId: owner?.id,
        name: owner?.name,
        activePaneId: targetActive,
      }),
      stateWithFocus,
    );
  }

  function ungroupPair(groupId: string) {
    if (activeGroup?.id === groupId) zoomedPaneId = null;
    if (inlineRenameGroupId === groupId) inlineRenameGroupId = null;
    applyGroupsAndCoLocate(removeSplitGroup(splitGroups, groupId));
  }

  /**
   * Adds `tabId` to the pair `target` names and shows that pair — the menu
   * form of dropping the tab on the pair's badge, through the same
   * `applyTabStripDrop` so the two cannot disagree.
   */
  function joinPair(tabId: string, target: PairJoinTarget) {
    zoomedPaneId = null;
    const outcome = applyTabStripDrop(tabState.tabs, splitGroups, {
      movingTabId: tabId,
      targetTabId: target.anchorPaneId,
      mode: "pair",
      pinnedIds: pinnedTabIds,
    });
    if (outcome.refusedReason) {
      sessionError = outcome.refusedReason;
      return;
    }
    const nextState = outcome.activeTabId
      ? activateTab({ ...tabState, tabs: outcome.tabs }, outcome.activeTabId)
      : { ...tabState, tabs: outcome.tabs };
    tabState = nextState;
    splitGroups = recordGroupActivePane(outcome.groups, nextState.activeId);
    void tick().then(() => revealTab(nextState.activeId ?? tabId));
  }

  function moveTabInStrip(id: string, step: -1 | 1) {
    const moved = moveTabWithGroups(tabState.tabs, splitGroups, id, step);
    if (moved.tabs !== tabState.tabs) {
      tabState = { ...tabState, tabs: moved.tabs };
    }
    if (moved.groups !== splitGroups) {
      splitGroups = moved.groups;
    }
  }

  $effect(() => {
    if (!repoPath) return;
    panelTabCounts.report(repoPath, tabState.tabs.length, pathOpts);
  });

  function splitStorageKey(path: string | null | undefined): string | null {
    return path ? `gitpulse.terminal.splitLayout:${path}` : null;
  }

  function applyPersistedLeafMeta(
    state: TabState,
    tabId: string,
    meta: PersistedSplitLeafMeta | undefined,
  ): TabState {
    if (!meta) return state;
    let next = state;
    const current = next.tabs.find((tab) => tab.id === tabId);
    if (!current) return next;
    if (meta.launchName && !current.launchName) {
      next = {
        ...next,
        tabs: next.tabs.map((tab) =>
          tab.id === tabId
            ? { ...tab, launchName: meta.launchName, ...(tab.name ? {} : { name: meta.launchName }) }
            : tab,
        ),
      };
    }
    if (meta.userNamed && meta.name && !current.userNamed) {
      next = renameTab(next, tabId, meta.name);
    } else if (meta.name && !current.name && !current.userNamed) {
      next = {
        ...next,
        tabs: next.tabs.map((tab) => (tab.id === tabId ? { ...tab, name: tab.name ?? meta.name } : tab)),
      };
    }
    const latest = next.tabs.find((tab) => tab.id === tabId);
    if (meta.title && latest && !latest.title) {
      next = setTabTitle(next, tabId, meta.title);
    }
    if (meta.pinned) {
      next = toggleTabPinned(next, tabId, true);
    }
    if (meta.kept) {
      // By id: the restored pane is this tab, whatever its path is spelled as.
      next = {
        ...next,
        tabs: next.tabs.map((tab) => (tab.id === tabId && tab.launcher === "file" ? { ...tab, kept: true } : tab)),
      };
    }
    if (meta.checkout) {
      next = {
        ...next,
        tabs: next.tabs.map((tab) =>
          tab.id === tabId && !tab.checkout ? { ...tab, checkout: meta.checkout } : tab,
        ),
      };
    }
    return next;
  }

  let hydratedSplitForRepo: string | null = null;

  /**
   * After a reload: the tabs this repository's dock had, taken over from the
   * sessions the host kept (`reloadRestore`). Runs once the host's sessions
   * have been listed, before the split hydration below, which then remaps its
   * leaves through `restoredIdMap` instead of opening a second set of tabs.
   * Nothing restorable (every session ended) falls back to today's fresh shell.
   */
  $effect(() => {
    if (!stripRestorePending) return;
    const key = splitStorageKey(repoPath);
    if (!key) return;
    const settled = $detachedAdoptionSettled;
    const failed = $detachedAdoptionFailed;
    const timedOut = adoptionTimedOut;
    const hasTabs = tabState.tabs.length > 0;
    // The timeout only opens the fallback shell so the dock is not empty; the
    // restore waits for the listing however long it takes, and the saved strip
    // is not touched (the persist and hydrate effects wait on the flag) until it ran.
    const step = untrack(() =>
      restoreStep({
        pending: true,
        settled,
        failed,
        timedOut,
        hasTabs,
        requestWillOpenFirstTab: requestWillOpenFirstTab(),
        fallbackOpened: fallbackShellId !== null,
      }),
    );
    if (step === "wait") return;
    if (step === "open-fallback-shell") {
      untrack(() => {
        const shell = initialState();
        fallbackShellId = shell.activeId;
        tabState = shell;
      });
      return;
    }
    untrack(() => {
      stripRestorePending = false;
      let restored = false;
      try {
        const raw = globalThis.localStorage?.getItem(key);
        const strip = parsePersistedTabStrip(raw);
        const available: AdoptedFact[] = [];
        for (const record of get(terminalSessions)) {
          if (!isAdoptedSession(record) || !record.sessionId || !record.reveal || record.taskRunId) continue;
          available.push({
            sessionId: record.sessionId,
            repoPath: record.repoPath,
            launcher: record.launcher as AdoptedFact["launcher"],
            ...(record.title ? { title: record.title } : {}),
          });
        }
        const split = parsePersistedSplitWorkspace(raw);
        const plan = planReloadRestore({
          strip,
          available,
          belongsHere: (fact, meta) =>
            Boolean(repoPath) &&
            (sameRepo(fact.repoPath, repoPath as string, pathOpts) ||
              (meta.checkout !== undefined && sameRepo(fact.repoPath, meta.checkout, pathOpts))),
          splitLeafIds: new Set(split ? split.groups.flatMap((group) => leafPaneIds(group.tree)) : []),
          maxTabs: MAX_STRIP_TABS,
          allowBrowser: $hostPlatform.browser_sessions,
        });
        if (plan.tabs.length > 0) {
          const built = buildRestoredStrip(plan);
          if (built.state.tabs.length > 0) {
            let next = built.state;
            for (const entry of plan.tabs) {
              const id = built.idMap.get(entry.oldId);
              if (id) next = applyPersistedLeafMeta(next, id, entry.meta);
            }
            // Tabs opened while the host was being listed (a request's, the fallback
            // shell) stay, after these; a request's tab keeps focus, the saved tab has it otherwise.
            tabState = mergeRestoredTabs(next, tabState, fallbackShellId, MAX_STRIP_TABS);
            restoredIdMap = built.idMap;
            deferredTabs = built.deferred;
            restored = true;
          }
        }
      } catch {
        /* localStorage unavailable: nothing to restore */
      }
      if (!restored && tabState.tabs.length === 0 && !requestWillOpenFirstTab()) tabState = initialState();
    });
  });

  /**
   * A restored background tab takes its session over when it is first shown,
   * not at reload: every tab attaching at once would put a terminal, a watch
   * and an output stream for each of 17+ sessions on a page that is still
   * starting. Until then its session stays listed in Sessions, still
   * counted against the limit and still watched for its exit.
   */
  $effect(() => {
    if (deferredTabs.size === 0) return;
    const shown = splitIds ?? (tabState.activeId ? [tabState.activeId] : []);
    const due = shown.filter((id) => deferredTabs.has(id));
    if (due.length === 0) return;
    untrack(() => takeOverDeferred(due));
  });

  /** A restored tab takes its session over: reclaim the adopted record, then mount it. */
  function takeOverDeferred(ids: readonly string[]) {
    for (const id of ids) {
      const attach = tabState.tabs.find((tab) => tab.id === id)?.attachSessionId;
      if (attach) reclaimAdoptedSession(attach);
    }
    const next = new Set(deferredTabs);
    for (const id of ids) next.delete(id);
    deferredTabs = next;
  }

  /**
   * The same takeover for a background tab nobody has opened yet, one at a time
   * while the page is idle (`terminal/prewarm.ts`): the tab a user opens next
   * is already attached and painted instead of constructing on the show.
   *
   * The attach must be told a real grid. A tab with no layout box measures
   * nothing and attaches at 80x24, which resizes the adopted program twice
   * (the backend's repaint nudge) and again when the tab is shown. So a tab is
   * warmed only while the panes area is laid out, and its pane is laid out too
   * (invisible and inert, never hidden with `display: none`) until its session
   * has started; then it goes back to `hidden` like any background tab, so a
   * later dock or font change refits only what is shown.
   */
  const prewarm = createPrewarmLedger(undefined, pageWarmCount);
  /** What this host may warm now (`prewarmTabLimit`): none on a small host, before its profile is known, or under pressure. */
  const prewarmLimit = $derived(prewarmTabLimit($resourceProfile, $hostPressure));
  let warming = $state<ReadonlySet<string>>(new Set());
  $effect(() => {
    // `warming` is read so the next tab is planned when the last one settles.
    if (stripRestorePending || deferredTabs.size === 0 || !visible || mode !== "shell" || warming.size > 0) return;
    const next = prewarm.plan({
      order: tabState.tabs.map((tab) => tab.id),
      activeId: tabState.activeId,
      deferred: deferredTabs,
      max: prewarmLimit,
    });
    if (next === null) return;
    return whenIdle(
      () => untrack(() => {
        if (!deferredTabs.has(next) || !panesContainerEl || !hasRenderedBox(panesContainerEl)) return;
        prewarm.begin(next, performance.now(), (id) => {
          warming = new Set(prewarm.settlingIds());
          takeOverDeferred([id]);
        });
      }),
      prewarm.warmedCount() === 0 ? PREWARM_START_DELAY_MS : PREWARM_GAP_MS,
    );
  });
  /** A warmed tab goes back to a hidden pane once its session has started, ended or failed, or it has taken too long. */
  $effect(() => {
    if (warming.size === 0) return;
    const release = () => {
      const released = prewarm.settle(
        performance.now(),
        (id) => tabStatuses[id],
        (id) => tabState.tabs.some((tab) => tab.id === id),
      );
      if (released.length > 0) untrack(() => { warming = new Set(prewarm.settlingIds()); });
    };
    // Tracked: a status or a tab list that changes re-runs this and releases what has settled.
    release();
    const timer = setTimeout(() => untrack(release), PREWARM_SETTLE_MAX_MS);
    return () => clearTimeout(timer);
  });

  $effect(() => {
    const key = splitStorageKey(repoPath);
    const readyToHydrate = !isTauri() || $detachedAdoptionSettled || adoptionTimedOut;
    const ids = new Set(tabState.tabs.map((tab) => tab.id));
    if (!key || !readyToHydrate || stripRestorePending || hydratedSplitForRepo === key || ids.size === 0) return;
    hydratedSplitForRepo = key;
    untrack(() => {
      if (splitGroups.length > 0) return;
      try {
        const stored = globalThis.localStorage?.getItem(key);
        const parsed = parsePersistedSplitWorkspace(stored);
        if (!parsed || parsed.groups.length === 0) return;
        const paneIdMap = new Map<string, string>();
        // After a restore the saved ids belong to the old page; this page's
        // tab-N ids are fresh, so identity would pair a leaf with whatever
        // tab happens to carry the same number.
        if (restoredIdMap) for (const [oldId, newId] of restoredIdMap) paneIdMap.set(oldId, newId);
        else for (const id of ids) paneIdMap.set(id, id);
        let nextState = tabState;
        const usedCurrentTabs = new Set<string>();
        const allPersistedLeaves = parsed.groups.flatMap((group) => leafPaneIds(group.tree));
        for (const leafId of allPersistedLeaves) {
          const mappedId = paneIdMap.get(leafId);
          if (mappedId !== undefined && usedCurrentTabs.has(mappedId)) continue;
          const meta = parsed.leaves[leafId];
          if (mappedId !== undefined) {
            usedCurrentTabs.add(mappedId);
            nextState = applyPersistedLeafMeta(nextState, mappedId, meta);
            continue;
          }
          if (!meta) continue;
          if (meta.launcher === "file") {
            if (meta.snippet) {
              const openedSnippet = openSnippetTab(nextState, {
                title: meta.snippet.title,
                content: meta.snippet.content,
                reuseExisting: false,
                focus: false,
              });
              if (openedSnippet.id) {
                nextState = applyPersistedLeafMeta(openedSnippet.state, openedSnippet.id, meta);
                paneIdMap.set(leafId, openedSnippet.id);
                usedCurrentTabs.add(openedSnippet.id);
              }
              continue;
            }
            const opened = openFileTab(nextState, {
              filePath: meta.filePath,
              checkout: meta.checkout,
              line: meta.revealLine ?? null,
              column: meta.revealColumn ?? null,
              reuseExisting: false,
              focus: false,
            });
            if (opened.id) {
              nextState = applyPersistedLeafMeta(opened.state, opened.id, meta);
              paneIdMap.set(leafId, opened.id);
              usedCurrentTabs.add(opened.id);
            }
            continue;
          }
          if (meta.launcher === "browser") {
            if ($hostPlatform.browser_sessions) {
              const opened = openBrowserTab(nextState, meta.url);
              if (opened.id) {
                nextState = applyPersistedLeafMeta(
                  { ...opened.state, activeId: nextState.activeId ?? opened.id },
                  opened.id,
                  meta,
                );
                paneIdMap.set(leafId, opened.id);
                usedCurrentTabs.add(opened.id);
              }
            }
            continue;
          }
          if (meta.backendSessionId) {
            const candidate = peekAdoptedSession(meta.backendSessionId);
            const ownedHere =
              Boolean(candidate && repoPath) &&
              (sameRepo(candidate!.repoPath, repoPath as string, pathOpts) ||
                (meta.checkout !== undefined && sameRepo(candidate!.repoPath, meta.checkout, pathOpts)));
            if (ownedHere) {
              const reclaimed = reclaimAdoptedSession(meta.backendSessionId);
              if (reclaimed) {
                const attached = openAttachedChildTab(nextState, {
                  sessionId: reclaimed.sessionId,
                  parentSessionId: meta.parentSessionId,
                  launcher: reclaimed.launcher,
                  title: meta.parentSessionId ? (reclaimed.title ?? null) : null,
                  checkout: meta.checkout,
                  focus: false,
                });
                if (attached.id) {
                  let hydrated = attached.state;
                  if (!meta.parentSessionId && reclaimed.title) {
                    hydrated = setTabTitle(hydrated, attached.id, reclaimed.title);
                  }
                  nextState = applyPersistedLeafMeta(hydrated, attached.id, meta);
                  paneIdMap.set(leafId, attached.id);
                  usedCurrentTabs.add(attached.id);
                  continue;
                }
              }
            }
          }
          // A session leaf whose session is gone has no tab; pairing it with
          // any other tab of its launcher would split the wrong session.
          if (meta.backendSessionId) continue;
          const fallbackExisting = nextState.tabs.find(
            (tab) => !usedCurrentTabs.has(tab.id) && tab.launcher === meta.launcher,
          );
          if (fallbackExisting) {
            nextState = applyPersistedLeafMeta(nextState, fallbackExisting.id, meta);
            paneIdMap.set(leafId, fallbackExisting.id);
            usedCurrentTabs.add(fallbackExisting.id);
          }
        }
        const restoredGroups = remapSplitGroups(parsed.groups, paneIdMap);
        if (restoredGroups.length > 0) {
          const targetGroup =
            (parsed.activeGroupId
              ? restoredGroups.find((group) => group.id === parsed.activeGroupId)
              : null) ?? restoredGroups[0];
          const preferredPane =
            targetGroup.activePaneId ?? leafPaneIds(targetGroup.tree)[0];
          if (preferredPane && parsed.activeGroupId !== null) {
            nextState = activateTab(nextState, preferredPane);
          }
          applyGroupsAndCoLocate(restoredGroups, nextState);
        } else if (nextState !== tabState) {
          tabState = nextState;
        }
      } catch {
        /* localStorage unavailable */
      }
    });
  });

  let lastPersistedSplitKey: string | null = null;
  let lastPersistedSplitJson: string | null = null;
  let lastPersistedStructuralJson: string | null = null;
  let pendingSplitWrite: {
    key: string;
    serialized: string | null;
    structuralJson: string | null;
  } | null = null;
  let splitPersistTimer: ReturnType<typeof setTimeout> | null = null;

  function writeSplitStorage(
    key: string,
    serialized: string | null,
    structuralJson: string | null,
  ) {
    lastPersistedSplitKey = key;
    lastPersistedSplitJson = serialized;
    lastPersistedStructuralJson = structuralJson;
    try {
      if (serialized) globalThis.localStorage?.setItem(key, serialized);
      else globalThis.localStorage?.removeItem(key);
    } catch {
      /* localStorage unavailable */
    }
  }

  function flushPendingSplitPersist() {
    if (splitPersistTimer !== null) {
      clearTimeout(splitPersistTimer);
      splitPersistTimer = null;
    }
    const pending = pendingSplitWrite;
    if (!pending) return;
    pendingSplitWrite = null;
    writeSplitStorage(pending.key, pending.serialized, pending.structuralJson);
  }

  $effect(() => {
    const key = splitStorageKey(repoPath);
    const currentGroups = splitGroups;
    const currentActiveGroupId = activeGroup?.id ?? null;
    if (pendingSplitWrite && pendingSplitWrite.key !== key) {
      flushPendingSplitPersist();
    }
    if (!key || hydratedSplitForRepo !== key) return;
    // Saved beside the split layout, by backend session id, so a reload can put
    // every tab back (`reloadRestore`). Read here so the effect follows it.
    const backendIdOf = (tab: TerminalTab) => backendSessionIdByTabId[tab.id] || tab.attachSessionId;
    const strip = buildTabStrip(
      tabState.tabs,
      tabState.activeId,
      backendIdOf,
      (tab) => tabStatuses[tab.id] === "exited",
    );
    if (currentGroups.length === 0) {
      if (pendingSplitWrite?.key === key) {
        if (splitPersistTimer !== null) {
          clearTimeout(splitPersistTimer);
          splitPersistTimer = null;
        }
        pendingSplitWrite = null;
      }
      const stripOnly = composeWorkspaceWithStrip(null, strip);
      if (
        lastPersistedSplitKey !== key ||
        lastPersistedSplitJson !== stripOnly ||
        lastPersistedStructuralJson !== stripOnly
      ) {
        writeSplitStorage(key, stripOnly, stripOnly);
      }
      return;
    }

    const currentTabs = tabState.tabs;
    const draggingSash = sashDragging;
    const groupedLeaves = allGroupedPaneIds(currentGroups);
    const leaves: Record<string, PersistedSplitLeafMeta> = {};
    const structuralLeaves: Record<string, PersistedSplitLeafMeta> = {};
    currentTabs.forEach((tab, slotIndex) => {
      if (!groupedLeaves.has(tab.id)) return;
      const structuralMeta = leafMetaForTab(tab, slotIndex, backendIdOf(tab));
      leaves[tab.id] = tab.title ? { ...structuralMeta, title: tab.title } : structuralMeta;
      if (!draggingSash) structuralLeaves[tab.id] = structuralMeta;
    });

    const serialized = composeWorkspaceWithStrip(
      serializeSplitWorkspace(currentGroups, leaves, currentActiveGroupId),
      strip,
    );
    const structuralJson = draggingSash
      ? lastPersistedStructuralJson
      : composeWorkspaceWithStrip(
          serializeSplitWorkspace(currentGroups, structuralLeaves, currentActiveGroupId),
          strip,
        );
    const latestKey = pendingSplitWrite ? pendingSplitWrite.key : lastPersistedSplitKey;
    const latestSerialized = pendingSplitWrite
      ? pendingSplitWrite.serialized
      : lastPersistedSplitJson;
    if (latestKey === key && latestSerialized === serialized) return;

    if (
      !draggingSash &&
      (lastPersistedSplitKey !== key || structuralJson !== lastPersistedStructuralJson)
    ) {
      if (splitPersistTimer !== null) {
        clearTimeout(splitPersistTimer);
        splitPersistTimer = null;
      }
      pendingSplitWrite = null;
      writeSplitStorage(key, serialized, structuralJson);
      return;
    }

    pendingSplitWrite = { key, serialized, structuralJson };
    if (splitPersistTimer === null) {
      splitPersistTimer = setTimeout(flushPendingSplitPersist, 250);
    }
  });

  $effect(() => {
    const activeDrag = layoutDragging;
    for (const session of Object.values(sessions)) {
      session?.setDragging(activeDrag);
    }
  });
  let tabOptions = $state(false);
  let sessionListOpen = $state(false);
  let sessionSearchOpen = $state(false);
  let launcherMenuOpen = $state(false);
  let sessionQuery = $state("");
  let sessionListQuery = $state("");
  let launcherQuery = $state("");
  let sessionHighlight = $state(0);
  let launcherHighlight = $state(0);
  let sessionSearchInput = $state<HTMLInputElement | null>(null);
  let launcherSearchInput = $state<HTMLInputElement | null>(null);
  let launcherTriggerEl = $state<HTMLButtonElement | null>(null);
  let sessionListTrigger = $state<HTMLButtonElement | null>(null);
  let sessionListEl = $state<HTMLDivElement | null>(null);
  /** Null until the reader moves: the focused row, or the first, starts selected. */
  let sessionListHighlight = $state<number | null>(null);
  let renameValue = $state("");
  let tabStatuses = $state<Record<string, string>>({});
  /** The isolation each tab's process runs under, as its last start reported it. */
  let tabIsolation = $state<Record<string, EffectiveIsolation | null>>({});
  /** The loose tab a plain Split re-pairs with the active one, if any. */
  const splitPartner = $derived(
    chooseSplitPartner(
      tabState.tabs,
      splitGroups,
      activeId,
      nextLauncher,
      Object.keys(tabStatuses).filter((id) => tabStatuses[id] === "exited" || tabStatuses[id] === "error"),
    ),
  );
  const splitPartnerTab = $derived(
    splitPartner ? tabState.tabs.find((tab) => tab.id === splitPartner) ?? null : null,
  );
  /** What a plain Split will put in the new pane, for its tooltip and menu. */
  const splitWithLabel = $derived(
    splitPartnerTab
      ? tabLabel(splitPartnerTab)
      : `new ${nextLauncher === "file" ? "Files tab" : launcherLabel(nextLauncher)}`,
  );
  const canPlainSplit = $derived(
    Boolean(activeId) && leafPaneIds(splitRoot).length < MAX_SPLIT_PANES && (Boolean(splitPartner) || canCreateKind(nextLauncher)),
  );
  let tabAgentStatuses = $state<Record<string, AgentOscStatus | null>>({});
  let tabBrowserStates = $state<Record<string, BrowserPageState>>({});
  let unread = $state(new Set<string>());
  const checkoutInfo = $derived(repoPath ? summarizeCheckout(repoPath, checkouts, pathOpts) : null);
  const activeTab = $derived(tabState.tabs.find((tab) => tab.id === activeId));
  const backendSessionIdByTabId = $derived.by(() => {
    const map: Record<string, string> = {};
    for (const entry of $terminalSessions) {
      if (entry.sessionId && (!repoPath || sameRepo(entry.repoPath, repoPath, pathOpts))) {
        map[entry.key] = entry.sessionId;
      }
    }
    for (const tab of tabState.tabs) {
      void tabStatuses[tab.id];
      if (!map[tab.id]) {
        const fallback = sessions[tab.id]?.backendSessionId?.() || tab.attachSessionId;
        if (fallback) map[tab.id] = fallback;
      }
    }
    return map;
  });
  let prevEffectiveAgentStatuses: Record<string, AgentOscStatus | null> = {};
  const effectiveAgentStatuses = $derived.by(() => {
    const activityMap = $sessionActivity;
    const next: Record<string, AgentOscStatus | null> = {};
    for (const tab of tabState.tabs) {
      if (tabStatuses[tab.id] === "exited") continue;
      const osc = tabAgentStatuses[tab.id];
      if (osc) {
        next[tab.id] = osc;
        continue;
      }
      const backendId = backendSessionIdByTabId[tab.id];
      const fallback = backendId ? activityToAgentStatus(activityMap.get(backendId)) : null;
      if (fallback) next[tab.id] = fallback;
    }
    const prevKeys = Object.keys(prevEffectiveAgentStatuses);
    const nextKeys = Object.keys(next);
    if (
      prevKeys.length === nextKeys.length &&
      nextKeys.every(
        (key) =>
          prevEffectiveAgentStatuses[key]?.state === next[key]?.state &&
          prevEffectiveAgentStatuses[key]?.detail === next[key]?.detail &&
          prevEffectiveAgentStatuses[key]?.local === next[key]?.local,
      )
    ) {
      return prevEffectiveAgentStatuses;
    }
    prevEffectiveAgentStatuses = next;
    return next;
  });
  const activeDisplay = $derived(
    activeTab ? tabDisplayTitle(activeTab, effectiveAgentStatuses[activeTab.id], tabBrowserStates[activeTab.id]) : null,
  );
  const hiddenSplitSummary = $derived(
    summarizeHiddenSplitSiblings(splitRoot, zoomedPaneId, unread, effectiveAgentStatuses),
  );
  const groupAttentions = $derived.by(() => {
    const map: Record<string, ReturnType<typeof summarizeSplitGroupAttention>> = {};
    for (const group of splitGroups) {
      map[group.id] = summarizeSplitGroupAttention(
        group,
        activeGroup?.id === group.id,
        unread,
        effectiveAgentStatuses,
      );
    }
    return map;
  });
  const activeBackendSessionId = $derived(
    activeTab ? (backendSessionIdByTabId[activeTab.id] ?? null) : null,
  );
  let rateLimitNow = $state(Date.now());
  $effect(() => {
    void rateLimitResumeStore.init();
  });
  $effect(() => {
    if (!rateLimitResumeStore.hasAny()) return;
    rateLimitNow = Date.now();
    return createAdaptiveTimer(() => {
      rateLimitNow = Date.now();
    }, 1000);
  });
  const activeChildTabs = $derived(
    childTabsForParent(tabState, activeBackendSessionId, tabStatuses),
  );
  // Split peers: the backend learns which panes share a split, so the agents in them can find and
  // message each other (`split:mine`); the group chip shows how many agents a split links.
  const splitPublish = $derived(splitPublishPayload(splitGroups, backendSessionIdByTabId));
  const splitPublishKey = $derived(JSON.stringify(splitPublish));
  let splitPublisher = $state.raw<ReturnType<typeof createSplitPublisher> | null>(null);
  let splitReach = $state<Record<string, number>>({});
  /** Live registered peer ids on each split pane's backend session, for "Message agent…". */
  let splitPeerIds = $state<Record<string, string[]>>({});
  $effect(() => {
    const path = repoPath;
    if (!path) return;
    const publisher = createSplitPublisher({
      repoPath: path,
      onError: (error) => console.warn("terminal: split groups were not published", error),
    });
    splitPublisher = publisher;
    // The next publisher replaces this one; a disposed one ignores later updates.
    return () => void publisher.dispose();
  });
  $effect(() => {
    void splitPublishKey;
    const publisher = splitPublisher;
    if (publisher) publisher.update(untrack(() => splitPublish));
  });
  $effect(() => {
    void splitPublishKey;
    const path = repoPath;
    const groups = untrack(() => splitPublish.groups);
    if (!path || groups.length === 0) {
      splitReach = {};
      splitPeerIds = {};
      return;
    }
    let cancelled = false;
    let inFlight = false;
    let seq = 0;
    const load = () => {
      if (cancelled || inFlight) return;
      inFlight = true;
      const token = ++seq;
      void fetchAgentPeers(path)
        .then(
          (snapshot) => {
            if (cancelled || token !== seq) return;
            const byTerminal = livePeerIdsByTerminal(snapshot.peers);
            splitPeerIds = byTerminal;
            splitReach = reachableAgentsByGroup(groups, byTerminal);
          },
          () => {
            if (cancelled || token !== seq) return;
            splitReach = {};
            splitPeerIds = {};
          },
        )
        .finally(() => {
          if (token === seq) inFlight = false;
        });
    };
    // Peers register a moment after their pane starts: look again shortly, then now and then.
    const soon = setTimeout(load, 1_500);
    const stopEvery = createAdaptiveTimer(() => void load(), 30_000);
    void load();
    return () => {
      cancelled = true;
      seq += 1;
      clearTimeout(soon);
      stopEvery();
    };
  });
  let collisionSummary = $state<CollisionRisk | null>(null);
  /** The header's ⋯ menu; the header owns drawing it, the panel closes it with the other chrome. */
  let dockMenuOpen = $state(false);
  let childrenPopoverOpen = $state(false);
  $effect(() => {
    // Write-only: the popover flag is not read here, so closing it cannot re-trigger this effect.
    if (activeChildTabs.length === 0) childrenPopoverOpen = false;
  });
  const dockStatusSummary = $derived(
    dockStatus({ conflictedCount: checkoutInfo?.conflictedCount ?? 0, collision: collisionSummary }),
  );
  const statusDetail = $derived.by(() => {
    const kind = dockStatusSummary.primary?.kind;
    if (kind === "unverified") return collisionSummary?.error || "Cross-worktree collision check unavailable";
    if (kind === "collision") {
      return (
        collisionSummary?.items.slice(0, 6).map((item) => item.path).join(", ") ||
        "Concurrent dirty files across worktrees or live sessions"
      );
    }
    return null;
  });
  const contextTitle = $derived.by(() => {
    if (!repoPath) return "No repository";
    if (!checkoutInfo) return repoPath;
    const { label, currentBranch } = checkoutInfo;
    return `Checkout: ${label.repository}${label.checkout ? ` · ${label.checkout}` : ""}${currentBranch ? ` (${currentBranch})` : ""}\n${repoPath}`;
  });

  interface SupervisedChildState {
    childSessionId: string;
    parentSessionId: string;
    repoPath: string;
    launcher: TabKind;
    title: string | null;
    childAlias: string | null;
    cwd: string | null;
    currentCommand: string | null;
    recentCommands: DockAgentCommandEntry[];
    ended: boolean;
    exitCode: number | null;
    lastActivityAt: number;
    dismissed: boolean;
  }

  let supervisionBySessionId = $state<Record<string, SupervisedChildState>>({});
  const supervisionLedgerLoaded = new Set<string>();

  function normalizeSupervisedLauncher(raw: string | null | undefined): TabKind {
    switch (raw) {
      case "claude":
      case "manvi":
      case "codex":
      case "grok":
      case "agy":
      case "shell":
        return raw;
      default:
        return "shell";
    }
  }

  function handleSupervisionEvent(event: TerminalSupervisionEventPayload) {
    if (!repoPath || !sameRepo(event.repo_path, repoPath, pathOpts)) return;
    const prev = supervisionBySessionId[event.child_session_id];
    const cmdEntry = supervisionEventToCommandEntry(event);
    const nextCommands = cmdEntry
      ? mergeCommandEntries(prev?.recentCommands ?? [], [cmdEntry])
      : (prev?.recentCommands ?? []);
    const isEnd = event.kind === "exit" || event.kind === "close";
    let currentCommand = prev?.currentCommand ?? null;
    if (event.kind === "command") {
      currentCommand = event.outcome === "ok" && event.gate_verdict?.decision !== "denied"
        ? (event.command ?? null)
        : null;
    } else if (event.kind === "command_result" || isEnd) {
      currentCommand = null;
    }
    const nextState: SupervisedChildState = {
      childSessionId: event.child_session_id,
      parentSessionId: event.parent_session_id || prev?.parentSessionId || "",
      repoPath: event.repo_path || prev?.repoPath || repoPath,
      launcher: normalizeSupervisedLauncher(event.launcher ?? prev?.launcher),
      title: event.title ?? prev?.title ?? null,
      childAlias: event.child_alias ?? prev?.childAlias ?? null,
      cwd: event.cwd ?? prev?.cwd ?? null,
      currentCommand,
      recentCommands: nextCommands,
      ended: isEnd ? true : event.kind === "spawn" ? false : (prev?.ended ?? false),
      exitCode: typeof event.exit_code === "number" ? event.exit_code : (prev?.exitCode ?? null),
      lastActivityAt: Math.max(event.ts_ms || Date.now(), prev?.lastActivityAt ?? 0),
      dismissed: event.kind === "spawn" ? false : (prev?.dismissed ?? false),
    };
    supervisionBySessionId = {
      ...supervisionBySessionId,
      [event.child_session_id]: nextState,
    };
  }

  async function loadSupervisedChildCommands(backendSessionId: string, targetRepo: string | null) {
    if (!isTauri() || !backendSessionId) return;
    const effectiveRepo = targetRepo?.trim() || repoPath;
    if (!effectiveRepo) return;
    if (supervisionLedgerLoaded.has(backendSessionId)) return;
    supervisionLedgerLoaded.add(backendSessionId);
    try {
      const rows = await invoke<LedgerEvent[]>("cmd_ledger_tail", {
        repoPath: effectiveRepo,
        cursor: 0,
        limit: 50,
        newest: true,
        sessionIds: [backendSessionId],
        action: "session.command",
      });
      if (!Array.isArray(rows) || rows.length === 0) return;
      const entries = rows
        .map((row) => ledgerEventToCommandEntry(row))
        .filter((entry): entry is DockAgentCommandEntry => entry !== null);
      if (entries.length === 0) return;
      const prev = supervisionBySessionId[backendSessionId];
      supervisionBySessionId = {
        ...supervisionBySessionId,
        [backendSessionId]: {
          childSessionId: backendSessionId,
          parentSessionId: prev?.parentSessionId ?? "",
          repoPath: prev?.repoPath ?? effectiveRepo,
          launcher: prev?.launcher ?? "shell",
          title: prev?.title ?? null,
          childAlias: prev?.childAlias ?? null,
          cwd: prev?.cwd ?? null,
          currentCommand: prev?.currentCommand ?? null,
          recentCommands: mergeCommandEntries(prev?.recentCommands ?? [], entries),
          ended: prev?.ended ?? false,
          exitCode: prev?.exitCode ?? null,
          lastActivityAt: prev?.lastActivityAt ?? entries[0]?.tsMs ?? Date.now(),
          dismissed: prev?.dismissed ?? false,
        },
      };
    } catch {
      supervisionLedgerLoaded.delete(backendSessionId);
    }
  }

  async function interruptSupervisedChild(row: DockAgentRow) {
    if (!isTauri()) return;
    const backendId = row.sessionId ?? backendSessionIdByTabId[row.id];
    if (!backendId) return;
    try {
      await interruptSupervisedSession(backendId);
    } catch (error) {
      toastStore.error(`Could not interrupt ${row.title}: ${String(error)}`);
    }
  }

  async function closeSupervisedChild(row: DockAgentRow) {
    const matchingTab = tabState.tabs.find(
      (tab) =>
        tab.id === row.id ||
        (row.sessionId &&
          (backendSessionIdByTabId[tab.id] === row.sessionId ||
            tab.attachSessionId === row.sessionId)),
    );
    if (matchingTab) {
      await requestClose(matchingTab.id, "tab_close");
      return;
    }
    const backendId = row.sessionId ?? (row.id.startsWith("supervision:") ? row.id.slice("supervision:".length) : null);
    if (!backendId) return;
    const prev = supervisionBySessionId[backendId];
    if (prev) {
      supervisionBySessionId = {
        ...supervisionBySessionId,
        [backendId]: { ...prev, dismissed: true },
      };
    }
    if (isTauri() && !row.ended) {
      try {
        await stopSupervisedSession(backendId);
      } catch {
        /* already exited, or a protected session the host spared */
      }
    }
  }

  // The Agents lens. Agents are a view over the same tabs the strip shows —
  // never a second list of sessions — plus recently completed orchestrated
  // child shells hydrated from the supervision replay buffer.
  const agentRowsHere = $derived.by<DockAgentRow[]>(() => {
    const representedBackendIds = new Set<string>();
    const tabRows: DockAgentRow[] = tabState.tabs
      .filter((tab) => isSupervisedAgentSession(tab.launcher, tab.parentSessionId))
      .map((tab) => {
        const agentStatus = effectiveAgentStatuses[tab.id];
        const display = tabDisplayTitle(tab, agentStatus, tabBrowserStates[tab.id]);
        const backendId = backendSessionIdByTabId[tab.id] ?? tab.attachSessionId ?? null;
        if (backendId) representedBackendIds.add(backendId);
        const sup = backendId ? supervisionBySessionId[backendId] : undefined;
        const act = backendId ? $sessionActivity.get(backendId) : undefined;
        const actStatus = activityToAgentStatus(act);
        const tabStatus = tabStatuses[tab.id];
        const ended = tabStatus === "exited" || Boolean(sup?.ended);
        const attention =
          tabStatus === "error" || (ended && typeof sup?.exitCode === "number" && sup.exitCode !== 0)
            ? "Failed"
            : (backendId ? activityAttentionLabel(act) : null) ?? oscAttentionLabel(agentStatus);
        const done =
          !attention &&
          ((!ended && (agentStatus?.state === "done" || actStatus?.state === "done")) ||
            (ended && sup?.exitCode === 0));
        const fullyIdle = Boolean(act?.fullyIdle && !act?.dirtyPrompt) || agentStatus?.state === "idle";
        const running =
          !ended &&
          (tabStatus === "running" || tabStatus === "starting" || Boolean(sup?.currentCommand)) &&
          !attention &&
          !done &&
          (!fullyIdle || Boolean(sup?.currentCommand));
        const oscBadge = oscStatusBadge(agentStatus);
        const status = ended
          ? { label: "Ended", cls: "text-textMuted" }
          : oscBadge ??
            (done
              ? { label: "Done", cls: "text-ok" }
              : running
                ? { label: "Running", cls: "text-accent" }
                : null);
        return {
          id: tab.id,
          launcher: tab.launcher,
          title: display.primary,
          detail: display.secondary ?? null,
          status,
          attention,
          active: tab.id === activeId,
          unread: unread.has(tab.id),
          repoPath: repoPath || null,
          repoName: checkoutInfo?.label.repository ?? (repoPath ? displayName(repoPath) : null),
          checkout: checkoutInfo?.label.checkout ?? checkoutInfo?.currentBranch ?? null,
          running,
          done,
          attentionDetail: act?.attention?.detail ?? (attention ? (agentStatus?.detail ?? null) : null),
          sessionId: backendId ?? null,
          lastActivityAt:
            Math.max((backendId ? sessionActivity.getLastOutputAt(backendId) : null) ?? 0, sup?.lastActivityAt ?? 0) ||
            null,
          parentSessionId: tab.parentSessionId ?? sup?.parentSessionId ?? null,
          childAlias: tab.childAlias ?? sup?.childAlias ?? null,
          currentCommand: sup?.currentCommand ?? null,
          exitCode: sup?.exitCode ?? null,
          recentCommands: sup?.recentCommands ?? [],
          ended,
          isolation: tabIsolation[tab.id] ?? null,
        };
      });

    // Hydrate recently completed (or headless-spawned) orchestrated child shells
    // from the supervision replay buffer when they no longer have an open tab.
    const replayedRows: DockAgentRow[] = [];
    for (const sup of Object.values(supervisionBySessionId)) {
      if (sup.dismissed || !sup.parentSessionId) continue;
      if (!repoPath || !sameRepo(sup.repoPath, repoPath, pathOpts)) continue;
      if (representedBackendIds.has(sup.childSessionId)) continue;
      const failed = typeof sup.exitCode === "number" && sup.exitCode !== 0;
      const done = sup.ended && !failed;
      const running = !sup.ended && Boolean(sup.currentCommand);
      replayedRows.push({
        id: `supervision:${sup.childSessionId}`,
        launcher: sup.launcher,
        title: sup.title ?? sup.childAlias ?? launcherLabel(sup.launcher),
        detail: sup.cwd ?? null,
        status: sup.ended
          ? { label: failed ? "Failed" : "Ended", cls: failed ? "text-danger" : "text-textMuted" }
          : running
            ? { label: "Running", cls: "text-accent" }
            : { label: "Idle", cls: "text-textMuted" },
        attention: failed ? "Failed" : null,
        disabled: sup.ended,
        repoPath: sup.repoPath || repoPath || null,
        repoName: checkoutInfo?.label.repository ?? (repoPath ? displayName(repoPath) : null),
        checkout: checkoutInfo?.label.checkout ?? checkoutInfo?.currentBranch ?? null,
        running,
        done,
        lastActivityAt: sup.lastActivityAt || null,
        sessionId: sup.childSessionId,
        parentSessionId: sup.parentSessionId,
        childAlias: sup.childAlias,
        currentCommand: sup.currentCommand,
        exitCode: sup.exitCode,
        recentCommands: sup.recentCommands,
        ended: sup.ended,
      });
    }
    return [...tabRows, ...replayedRows];
  });
  const agentSessionsElsewhere = $derived(
    $terminalSessions.filter(
      (session) =>
        session.launcher !== undefined &&
        isSupervisedAgentSession(session.launcher, session.parentSessionId) &&
        !sessionRow(session, repoPath, checkouts, pathOpts).here,
    ),
  );
  const agentRowsElsewhere = $derived.by<DockAgentRow[]>(() =>
    agentSessionsElsewhere.map((session) => {
      const info = sessionRow(session, repoPath, checkouts, pathOpts);
      const live = session.sessionId ? $sessionActivity.get(session.sessionId) : undefined;
      const liveStatus = activityToAgentStatus(live);
      const cleaned = (raw: string | null | undefined) =>
        raw ? stripTitleSpinner(raw).replace(/^[✳✦★•]+\s+/u, "").trim() : "";
      const launcher = session.launcher ?? "claude";
      const own = cleaned(session.title);
      const liveTitle = cleaned(live?.title);
      const title =
        (own && !isGenericLauncherTitle(own, launcher) ? own : "") ||
        (liveTitle && !isGenericLauncherTitle(liveTitle, launcher) ? liveTitle : "") ||
        session.label.trim() ||
        launcherLabel(launcher);
      const attention = session.attention ?? (session.sessionId ? activityAttentionLabel(live) : null);
      const isLive = session.status === "running" || session.status === "starting";
      const done =
        !attention &&
        liveStatus?.state === "done" &&
        session.status !== "exited" &&
        session.status !== "error" &&
        session.status !== "closing";
      const liveIdle = Boolean(live?.fullyIdle && !live?.dirtyPrompt);
      const running = isLive && !attention && !done && !liveIdle;
      const status = done
        ? { label: "Done", cls: "text-ok" }
        : running
          ? { label: sessionStatusLabel(session.status), cls: "text-accent" }
          : liveStatus?.state === "blocked"
            ? { label: "Input", cls: "text-warn" }
            : liveStatus?.state === "error"
              ? { label: "Failed", cls: "text-danger" }
              : liveIdle && isLive
                ? { label: "Idle", cls: "text-textMuted" }
                : { label: sessionStatusLabel(session.status), cls: "text-textMuted" };
      return {
        id: session.key,
        launcher,
        title,
        detail: `${info.repository}${info.checkout ? ` · ${info.checkout}` : ""}`,
        status,
        attention,
        disabled: !session.reveal,
        repoPath: session.repoPath,
        repoName: info.repository,
        checkout: info.checkout || null,
        running,
        done,
        attentionDetail: live?.attention?.detail ?? null,
        sessionId: session.sessionId ?? null,
        lastActivityAt: session.sessionId ? sessionActivity.getLastOutputAt(session.sessionId) : null,
        parentSessionId: session.parentSessionId ?? null,
        childAlias: session.childAlias ?? null,
        isolation: session.isolation ?? null,
      };
    }),
  );
  const agentLaunchers = $derived(
    sessionTypes
      .filter((type) => isHandoffCapableLauncher(type.kind))
      .map((type) => ({
        kind: type.kind,
        label: type.label,
        disabled: !repoPath || !canCreateKind(type.kind),
        title: capacityTitleFor(type.kind),
      })),
  );
  const isErrorAttention = (row: DockAgentRow): boolean =>
    Boolean(row.attention && /fail|error/i.test(row.attention));
  /** Dock agent rows that want the reader (including unread replies here). */
  const rowAttention = $derived(
    agentRowsHere.filter((row) => row.attention || row.unread).length +
      agentRowsElsewhere.filter((row) => row.attention).length,
  );
  const rowErrorCount = $derived(
    agentRowsHere.filter(isErrorAttention).length +
      agentRowsElsewhere.filter(isErrorAttention).length,
  );
  /**
   * Unified agent alert counts from agentAlertStore, keeping DockHeader in
   * lockstep with RepoTabBar and TerminalPill. The dock's own rows never
   * undercount it: an unread reply or a failed row listed here still counts.
   */
  const agentFailed = $derived(Math.max(agentAlertStore.failedCount, rowErrorCount));
  const agentWaiting = $derived(
    Math.max(agentAlertStore.waitingCount, rowAttention - rowErrorCount),
  );
  /** Agents that want the reader: the badge on the header's Agents button. */
  const agentAttention = $derived(Math.max(agentAlertStore.total, agentFailed + agentWaiting));
  const agentErrorCount = $derived(agentFailed);
  const agentAttentionTone = $derived<"danger" | "warn" | null>(
    agentErrorCount > 0 ? "danger" : agentAttention > 0 ? "warn" : null,
  );
  const agentsRunning = $derived(
    agentRowsHere.filter((row) => row.running).length +
      agentRowsElsewhere.filter((row) => row.running).length,
  );
  const nextAlertTarget = $derived(
    pickNextAlert(agentAlertStore.alerts, {
      currentRepoPath: repoPath,
      activeSessionId: activeId ? backendSessionIdByTabId[activeId] ?? null : null,
      activeTabId: activeId,
      viewingShell: section === "shell",
      paths: pathOpts,
    }),
  );
  const nextAlertSummary = $derived(
    nextAlertTarget
      ? {
          label: `${nextAlertTarget.agentName} (${nextAlertTarget.label})`,
          repository: nextAlertTarget.repository,
          severity: nextAlertTarget.severity,
        }
      : null,
  );
  function jumpToNextAlert() {
    if (!nextAlertTarget) return;
    void jumpToAgentAlert(nextAlertTarget);
  }
  /** The active tab is an agent, so the Agents list already highlights it. */
  const activeSessionListed = $derived(agentRowsHere.some((row) => row.active));

  function selectAgentRow(id: string) {
    selectTab(id);
    setSection("shell");
    void tick().then(() => revealTab(id, "reveal", { focus: true }));
  }
  async function launchAgent(kind: SessionKind) {
    let created: string | null = null;
    if (shouldLaunchInWorktree(kind)) {
      const launched = await launchAgentInWorktree(kind);
      created = launched?.tabId ?? null;
    } else {
      created = newTab(kind);
    }
    if (!created) return;
    setSection("shell");
    void tick().then(() => revealTab(created, "reveal", { focus: true }));
  }
  function goToAgentSession(key: string) {
    const session = $terminalSessions.find((candidate) => candidate.key === key);
    if (session) void goToSession(session);
  }

  let collisionPollInFlight: ReturnType<typeof getCollisionRisk> | null = null;
  let collisionPollInFlightRepo: string | null = null;

  $effect(() => {
    const here = repoPath;
    if (!visible || !here) {
      collisionSummary = null;
      return;
    }
    let cancelled = false;
    let inFlight = false;
    let seq = 0;
    const poll = () => {
      if (cancelled || inFlight) return;
      inFlight = true;
      const token = ++seq;
      let pending: ReturnType<typeof getCollisionRisk>;
      if (collisionPollInFlight && collisionPollInFlightRepo === here) {
        pending = collisionPollInFlight;
      } else {
        pending = getCollisionRisk(here);
        collisionPollInFlight = pending;
        collisionPollInFlightRepo = here;
        void pending.finally(() => {
          if (collisionPollInFlight === pending) {
            collisionPollInFlight = null;
            collisionPollInFlightRepo = null;
          }
        });
      }
      void pending
        .then((risk) => {
          if (!cancelled && token === seq) collisionSummary = risk;
        })
        .catch(() => {
          if (!cancelled && token === seq) collisionSummary = null;
        })
        .finally(() => {
          if (token === seq) inFlight = false;
        });
    };
    poll();
    const stopTimer = createAdaptiveTimer(poll, 15_000);
    return () => {
      cancelled = true;
      seq += 1;
      stopTimer();
    };
  });

  // Reads the live limit, so raising it in Settings lets a waiting task
  // terminal open at once rather than when a session next closes.
  // Two bounds, each saying itself: live sessions (the user's limit, across
  // repositories) and this strip's tabs, ended ones included (`MAX_STRIP_TABS`).
  const stripFull = $derived(!canOpenTab(tabState, MAX_STRIP_TABS));
  const canCreate = $derived(!stripFull && $terminalSessions.length < $terminalSessionLimit);
  const capacityTitle = $derived(canCreate ? "New terminal session" : stripFull
    ? `This repository's terminal holds ${MAX_STRIP_TABS} tabs, the most it can — close ended ones to open another`
    : `All ${$terminalSessionLimit} terminal sessions are open — close one under ⋯ → All sessions, or raise the limit in Settings → Agents`);
  /**
   * A browser session holds a tab but no process slot, so only the strip
   * bounds it here; the backend caps open pages (`browser::MAX_PANES`) and
   * says so in the session if that is what stops it.
   */
  function canCreateKind(kind: TabKind): boolean {
    if (kind === "file") return !stripFull;
    if (kind !== "browser") return canCreate;
    return !stripFull && $hostPlatform.browser_sessions;
  }
  function capacityTitleFor(kind: TabKind): string {
    if (kind === "file") {
      return stripFull
        ? `This repository's terminal holds ${MAX_STRIP_TABS} tabs, the most it can — close ended ones to open another`
        : "Open files & Markdown beside terminal";
    }
    if (kind !== "browser") return capacityTitle;
    if (!$hostPlatform.browser_sessions) return "Browser sessions are not available on this computer yet";
    return stripFull
      ? `This repository's terminal holds ${MAX_STRIP_TABS} tabs, the most it can — close ended ones to open another`
      : "New browser session — a local dev server's page";
  }
  let focusTabStrip = false;
  let preserveFocusOnNextReveal = false;
  const tabExtras = $derived.by(() => {
    const extras: Record<string, { status?: string; unread?: boolean; agentDetail?: string; groupLabel?: string }> = {};
    for (const tab of tabState.tabs) {
      extras[tab.id] = {
        status: tabStatuses[tab.id],
        unread: unread.has(tab.id),
        agentDetail: effectiveAgentStatuses[tab.id]?.detail ?? undefined,
        groupLabel: groupMetaByTabId[tab.id]?.label,
      };
    }
    return extras;
  });
  const filteredTabs = $derived(filterTerminalTabs(tabState.tabs, sessionQuery, tabExtras));
  const filteredSessions = $derived(filterSessionRecords($terminalSessions, sessionListQuery));
  const sessionGroups = $derived(groupSessionsByRepository(filteredSessions, repoPath, checkouts, pathOpts));
  const sessionListFlat = $derived(sessionGroups.flatMap((group) => group.sessions));
  const sessionListLive = $derived(
    $terminalSessions.reduce((count, session) => count + (sessionIsLive(session.status) ? 1 : 0), 0),
  );
  const sessionListMessage = $derived(
    sessionListNotice($terminalSessions.length, filteredSessions.length, sessionListLive),
  );
  const sessionListIndex = $derived.by(() => {
    const rows = sessionListFlat;
    if (rows.length === 0) return -1;
    if (sessionListHighlight !== null && sessionListHighlight >= 0 && sessionListHighlight < rows.length) {
      return sessionListHighlight;
    }
    const focused = rows.findIndex(
      (session) => session.key === activeId && !!repoPath && sameRepo(repoPath, session.repoPath, pathOpts),
    );
    return focused >= 0 ? focused : 0;
  });
  const filteredLaunchers = $derived(filterLaunchers(dockTabTypes, launcherQuery));
  /**
   * Compact overlay, not an in-flow chrome row. A full-width `terminal-popover`
   * shoved the PTY down by the height of the type list. The other chrome
   * bars stay in the column because they are short toolbars; this one is a
   * picker, so it uses the shared portaled popover (`ui/popover.ts`).
   */
  const launcherMenuDismissal = $derived({
    anchor: { kind: "element" as const, element: launcherTriggerEl, gap: 6 },
    estimate: { width: 240, height: 320 },
    inset: 8,
    revision: `${launcherQuery}:${filteredLaunchers.length}:${explorerSidebarOpen}`,
    dismiss: {
      inside: "[data-terminal-launcher], [data-terminal-launcher-popup]",
      resize: true,
      escape: "bubble" as const,
    },
    onDismiss: (reason: string) => {
      launcherMenuOpen = false;
      if (reason === "escape") restoreFocusTo(launcherTriggerEl);
    },
  });

  const tabContextMenuPopover = $derived({
    anchor: {
      kind: "point" as const,
      x: tabContextMenu?.x ?? 0,
      y: tabContextMenu?.y ?? 0,
    },
    estimate: { width: 224, height: 340 },
    inset: 8,
    revision: tabContextMenu ? `${tabContextMenu.tabId}:${tabContextMenu.x}:${tabContextMenu.y}` : "",
    dismiss: {
      inside: "[data-terminal-tab-context-menu]",
      resize: true,
      scroll: true,
      escape: "bubble" as const,
    },
    onDismiss: (reason: string) => {
      const opener = tabContextMenuOpener;
      tabContextMenu = null;
      tabContextMenuOpener = null;
      if (reason === "escape") {
        if (opener?.isConnected) restoreFocusTo(opener);
        else if (activeId) revealTab(activeId, "reveal", { focus: true });
      }
    },
  });

  const splitContextMenuPopover = $derived({
    anchor: {
      kind: "point" as const,
      x: splitContextMenu?.x ?? 0,
      y: splitContextMenu?.y ?? 0,
    },
    estimate: { width: 248, height: 340 },
    inset: 8,
    revision: splitContextMenu
      ? `${splitContextMenu.direction}:${splitContextMenu.position}:${splitContextMenu.x}:${splitContextMenu.y}:${splitRoot !== null}:${tabState.tabs.length}`
      : "",
    dismiss: {
      inside: "[data-terminal-split-context-menu]",
      resize: true,
      scroll: true,
      escape: "bubble" as const,
    },
    onDismiss: (reason: string) => {
      const opener = splitContextMenuOpener;
      splitContextMenu = null;
      splitContextMenuOpener = null;
      if (reason === "escape") restoreFocusTo(opener);
    },
  });

  const groupContextMenuPopover = $derived({
    anchor: {
      kind: "point" as const,
      x: groupContextMenu?.x ?? 0,
      y: groupContextMenu?.y ?? 0,
    },
    estimate: { width: 224, height: 280 },
    inset: 8,
    revision: groupContextMenu ? `${groupContextMenu.groupId}:${groupContextMenu.x}:${groupContextMenu.y}` : "",
    dismiss: {
      inside: "[data-terminal-group-context-menu]",
      resize: true,
      scroll: true,
      escape: "bubble" as const,
    },
    onDismiss: (reason: string) => {
      const opener = groupContextMenuOpener;
      groupContextMenu = null;
      groupContextMenuOpener = null;
      if (reason === "escape") restoreFocusTo(opener);
    },
  });

  function resolveContextMenuPoint(
    event: MouseEvent | KeyboardEvent,
    fallbackEl: HTMLElement | null,
  ): { x: number; y: number } {
    if (event instanceof MouseEvent && (event.clientX > 0 || event.clientY > 0)) {
      return { x: event.clientX, y: event.clientY };
    }
    const rect = fallbackEl?.getBoundingClientRect();
    return {
      x: Math.round((rect?.left ?? 16) + 8),
      y: Math.round((rect?.bottom ?? 16) + 4),
    };
  }

  function openTabContextMenu(
    tabId: string,
    event: MouseEvent | KeyboardEvent,
    anchorEl?: HTMLElement | null,
  ) {
    event.preventDefault();
    event.stopPropagation();
    const opener = anchorEl ?? (event.currentTarget instanceof HTMLElement ? event.currentTarget : null);
    const point = resolveContextMenuPoint(event, opener);
    closeChrome();
    tabContextMenuOpener = opener;
    tabContextMenu = { tabId, x: point.x, y: point.y };
  }

  function openSplitContextMenu(
    direction: SplitDirection,
    event: MouseEvent | KeyboardEvent,
    anchorEl?: HTMLElement | null,
  ) {
    event.preventDefault();
    event.stopPropagation();
    const opener = anchorEl ?? (event.currentTarget instanceof HTMLElement ? event.currentTarget : null);
    const point = resolveContextMenuPoint(event, opener);
    closeChrome();
    splitContextMenuOpener = opener;
    splitContextMenu = {
      x: point.x,
      y: point.y,
      direction,
      position: "after",
    };
  }

  function openGroupContextMenu(
    groupId: string,
    event: MouseEvent | KeyboardEvent,
    anchorEl?: HTMLElement | null,
  ) {
    event.preventDefault();
    event.stopPropagation();
    const opener = anchorEl ?? (event.currentTarget instanceof HTMLElement ? event.currentTarget : null);
    const point = resolveContextMenuPoint(event, opener);
    closeChrome();
    groupContextMenuOpener = opener;
    groupContextMenu = { groupId, x: point.x, y: point.y };
  }

  function handleContextMenuKeydown(event: KeyboardEvent) {
    if (
      event.key !== "ArrowDown" &&
      event.key !== "ArrowUp" &&
      event.key !== "Home" &&
      event.key !== "End"
    ) {
      return;
    }
    const items = Array.from(
      event.currentTarget instanceof HTMLElement
        ? event.currentTarget.querySelectorAll<HTMLButtonElement>('button[role="menuitem"]:not(:disabled)')
        : [],
    );
    if (items.length === 0) return;
    event.preventDefault();
    event.stopPropagation();
    if (event.key === "Home") {
      items[0]?.focus();
      return;
    }
    if (event.key === "End") {
      items[items.length - 1]?.focus();
      return;
    }
    const currentIdx = items.indexOf(document.activeElement as HTMLButtonElement);
    const nextIdx =
      event.key === "ArrowDown"
        ? (currentIdx + 1) % items.length
        : (currentIdx - 1 + items.length) % items.length;
    items[nextIdx]?.focus();
  }

  function closeChrome() {
    dockMenuOpen = false;
    childrenPopoverOpen = false;
    tabOptions = false;
    sessionListOpen = false;
    sessionSearchOpen = false;
    launcherMenuOpen = false;
    tabContextMenu = null;
    tabContextMenuOpener = null;
    splitContextMenu = null;
    splitContextMenuOpener = null;
    groupContextMenu = null;
    groupContextMenuOpener = null;
  }

  function toggleSessionList() {
    const next = !sessionListOpen;
    closeChrome();
    sessionListOpen = next;
    sessionListHighlight = null;
    if (next) void tick().then(() => sessionListEl?.focus());
  }

  function dismissSessionList() {
    sessionListOpen = false;
    restoreFocusTo(sessionListTrigger);
  }

  function revealSessionRow(node: HTMLElement, active: boolean) {
    if (active) node.scrollIntoView({ block: "nearest" });
    return {
      update(next: boolean) {
        if (next) node.scrollIntoView({ block: "nearest" });
      },
    };
  }

  function onSessionListKey(event: KeyboardEvent) {
    if (isImeComposition(event)) return;
    const command = sessionListCommand(event.key);
    if (command === "none") return;
    if (command === "up" || command === "down") {
      event.preventDefault();
      if (sessionListFlat.length === 0) return;
      const current = sessionListIndex < 0 ? 0 : sessionListIndex;
      sessionListHighlight = stepSearchIndex(sessionListFlat.length, current, command === "down" ? 1 : -1);
      return;
    }
    if (command === "escape") {
      event.preventDefault();
      event.stopPropagation();
      dismissSessionList();
      return;
    }
    const target = event.target;
    if (target instanceof HTMLElement && target.closest("[data-session-aux]")) return;
    event.preventDefault();
    const session = sessionListFlat[sessionListIndex];
    if (session?.reveal) void goToSession(session);
  }

  function openSessionSearch() {
    sessionQuery = "";
    const activeIndex = tabState.tabs.findIndex((tab) => tab.id === activeId);
    sessionHighlight = activeIndex >= 0 ? activeIndex : 0;
    closeChrome();
    sessionSearchOpen = true;
    void tick().then(() => sessionSearchInput?.focus());
  }

  function openLauncherMenu() {
    launcherQuery = "";
    launcherHighlight = Math.max(0, dockTabTypes.findIndex((launcher) => launcher.kind === nextLauncher));
    closeChrome();
    launcherMenuOpen = true;
    void tick().then(() => launcherSearchInput?.focus());
  }

  function chooseLauncher(kind: TabKind) {
    chosenLauncher = kind;
    if (kind !== "file") {
      interfaceStore.setTerminalLauncher(kind);
    }
    launcherMenuOpen = false;
  }

  function preferredPresetAgent(): AgentDockLauncher {
    return isPromptLauncher(nextLauncher) ? nextLauncher : "claude";
  }

  function preferredIsolatedAgent(): AgentDockLauncher {
    return isAgentDockLauncher(nextLauncher) ? nextLauncher : "claude";
  }

  const isolatedAgentKind = $derived(preferredIsolatedAgent());

  let pendingCheckoutGuard = $state<PendingCheckoutGuard | null>(null);

  $effect(() => {
    void repoPath;
    pendingCheckoutGuard = null;
  });

  function guardMainCheckoutLaunch(
    request:
      | { kind: "single"; launcher: AgentDockLauncher; requestedLabel: string }
      | {
          kind: "preset";
          preset: "agent-shell-pair" | "agent-diff" | "pair-split" | "fullstack";
          agentKind: AgentDockLauncher;
          requestedLabel: string;
        },
  ): boolean {
    const occupant = findMainCheckoutAgentOccupant(tabState.tabs, tabStatuses);
    if (!occupant) return false;
    pendingCheckoutGuard = {
      ...request,
      occupantLabel: tabLabel(occupant),
    };
    showShell();
    return true;
  }

  function openShellPairPreset() {
    launcherMenuOpen = false;
    if (!repoPath) return;
    if (
      tabState.tabs.length + 2 > MAX_STRIP_TABS ||
      $terminalSessions.length + 2 > $terminalSessionLimit
    ) {
      sessionError = capacityTitleFor("shell");
      return;
    }
    showShell();
    const dir = activeTab?.launcher === "shell" ? (activeTab.startDir ?? null) : null;
    const afterFirst = openTab(tabState, "shell");
    const firstId = afterFirst.activeId;
    const afterSecond = openTab(afterFirst, "shell");
    const secondId = afterSecond.activeId;
    if (!firstId || !secondId || firstId === secondId) return;
    const nextState = dir
      ? setTabStartDir(setTabStartDir(afterSecond, firstId, dir), secondId, dir)
      : afterSecond;
    focusTabStrip = false;
    zoomedPaneId = null;
    const tree = splitPane(null, firstId, secondId, "row", "after", 0.5);
    applyGroupsAndCoLocate(
      upsertSplitGroup(splitGroups, tree, { activePaneId: firstId }),
      activateTab(nextState, firstId),
    );
  }

  function launchAgentShellPairPreset(
    agentKind: AgentDockLauncher,
    worktree?: { checkoutPath: string; slug: string },
  ) {
    if (!repoPath) return;
    if (
      tabState.tabs.length + 2 > MAX_STRIP_TABS ||
      $terminalSessions.length + 2 > $terminalSessionLimit
    ) {
      sessionError = capacityTitleFor(agentKind);
      return;
    }
    showShell();
    const dir = !worktree && activeTab?.launcher === "shell" ? (activeTab.startDir ?? null) : null;
    let agentId: string | null;
    let shellId: string | null;
    let afterShell: TabState;
    if (worktree) {
      const openedAgent = openCheckoutTab(tabState, agentKind, {
        checkout: worktree.checkoutPath,
        name: `${launcherLabel(agentKind)} · ${worktree.slug}`,
      });
      agentId = openedAgent.id;
      if (!agentId) {
        sessionError = capacityTitleFor(agentKind);
        return;
      }
      const openedShell = openCheckoutTab(openedAgent.state, "shell", {
        checkout: worktree.checkoutPath,
      });
      shellId = openedShell.id;
      afterShell = openedShell.state;
    } else {
      const afterAgent = openTab(tabState, agentKind);
      agentId = afterAgent.activeId;
      afterShell = openTab(afterAgent, "shell");
      shellId = afterShell.activeId;
    }
    if (!agentId || !shellId || agentId === shellId) return;
    const nextState = dir ? setTabStartDir(afterShell, shellId, dir) : afterShell;
    focusTabStrip = false;
    zoomedPaneId = null;
    const tree = splitPane(null, agentId, shellId, "row", "after", 0.5);
    applyGroupsAndCoLocate(
      upsertSplitGroup(splitGroups, tree, {
        ...(worktree ? { name: `${launcherLabel(agentKind)} · ${worktree.slug}` } : {}),
        activePaneId: agentId,
      }),
      activateTab(nextState, agentId),
    );
  }

  function openAgentShellPairPreset() {
    launcherMenuOpen = false;
    if (!repoPath) return;
    const agentKind = preferredPresetAgent();
    if (
      tabState.tabs.length + 2 > MAX_STRIP_TABS ||
      $terminalSessions.length + 2 > $terminalSessionLimit
    ) {
      sessionError = capacityTitleFor(agentKind);
      return;
    }
    if (
      guardMainCheckoutLaunch({
        kind: "preset",
        preset: "agent-shell-pair",
        agentKind,
        requestedLabel: `${launcherLabel(agentKind)} + Shell Pair`,
      })
    ) {
      return;
    }
    pendingCheckoutGuard = null;
    launchAgentShellPairPreset(agentKind);
  }

  function launchAgentDiffPreset(
    agentKind: AgentDockLauncher,
    worktree?: { checkoutPath: string; slug: string },
  ) {
    if (!repoPath) return;
    if (
      tabState.tabs.length + 2 > MAX_STRIP_TABS ||
      $terminalSessions.length + 1 > $terminalSessionLimit
    ) {
      sessionError = capacityTitleFor(agentKind);
      return;
    }
    showShell();
    let agentId: string | null;
    let afterAgent: TabState;
    if (worktree) {
      const openedAgent = openCheckoutTab(tabState, agentKind, {
        checkout: worktree.checkoutPath,
        name: `${launcherLabel(agentKind)} · ${worktree.slug}`,
      });
      agentId = openedAgent.id;
      afterAgent = openedAgent.state;
    } else {
      afterAgent = openTab(tabState, agentKind);
      agentId = afterAgent.activeId;
    }
    if (!agentId) return;
    const afterFile = openFileTab(afterAgent, {
      ...(worktree ? { checkout: worktree.checkoutPath } : {}),
      reuseExisting: false,
      focus: false,
    });
    const fileId = afterFile.id;
    if (!fileId || fileId === agentId) return;
    focusTabStrip = false;
    zoomedPaneId = null;
    startFollowing(fileId);
    const tree = splitPane(null, agentId, fileId, "row", "after", 0.5);
    applyGroupsAndCoLocate(
      upsertSplitGroup(splitGroups, tree, {
        ...(worktree ? { name: `${launcherLabel(agentKind)} · ${worktree.slug}` } : {}),
        activePaneId: agentId,
      }),
      activateTab(afterFile.state, agentId),
    );
  }

  function openAgentDiffPreset() {
    launcherMenuOpen = false;
    if (!repoPath) return;
    const agentKind = preferredPresetAgent();
    if (
      tabState.tabs.length + 2 > MAX_STRIP_TABS ||
      $terminalSessions.length + 1 > $terminalSessionLimit
    ) {
      sessionError = capacityTitleFor(agentKind);
      return;
    }
    if (
      guardMainCheckoutLaunch({
        kind: "preset",
        preset: "agent-diff",
        agentKind,
        requestedLabel: `${launcherLabel(agentKind)} + Live Diff`,
      })
    ) {
      return;
    }
    pendingCheckoutGuard = null;
    launchAgentDiffPreset(agentKind);
  }

  function launchPairSplitPreset(worktree?: { checkoutPath: string; slug: string }) {
    if (!repoPath) return;
    if (
      tabState.tabs.length + 2 > MAX_STRIP_TABS ||
      $terminalSessions.length + 2 > $terminalSessionLimit
    ) {
      sessionError = capacityTitleFor("claude");
      return;
    }
    showShell();
    let firstId: string | null;
    let secondId: string | null;
    let afterSecond: TabState;
    if (worktree) {
      const openedFirst = openCheckoutTab(tabState, "claude", {
        checkout: worktree.checkoutPath,
        name: `${launcherLabel("claude")} · ${worktree.slug}`,
      });
      firstId = openedFirst.id;
      if (!firstId) {
        sessionError = capacityTitleFor("claude");
        return;
      }
      const openedSecond = openCheckoutTab(openedFirst.state, "agy", {
        checkout: worktree.checkoutPath,
        name: `${launcherLabel("agy")} · ${worktree.slug}`,
      });
      secondId = openedSecond.id;
      afterSecond = openedSecond.state;
    } else {
      const afterFirst = openTab(tabState, "claude");
      firstId = afterFirst.activeId;
      afterSecond = openTab(afterFirst, "agy");
      secondId = afterSecond.activeId;
    }
    if (!firstId || !secondId || firstId === secondId) return;
    focusTabStrip = false;
    zoomedPaneId = null;
    const tree = splitPane(null, firstId, secondId, "row", "after", 0.5);
    applyGroupsAndCoLocate(
      upsertSplitGroup(splitGroups, tree, {
        ...(worktree ? { name: `Pair split · ${worktree.slug}` } : {}),
        activePaneId: firstId,
      }),
      activateTab(afterSecond, firstId),
    );
  }

  function openPairSplit() {
    launcherMenuOpen = false;
    if (!repoPath) return;
    if (
      tabState.tabs.length + 2 > MAX_STRIP_TABS ||
      $terminalSessions.length + 2 > $terminalSessionLimit
    ) {
      sessionError = capacityTitleFor("claude");
      return;
    }
    if (
      guardMainCheckoutLaunch({
        kind: "preset",
        preset: "pair-split",
        agentKind: "claude",
        requestedLabel: "Pair split: Claude + Antigravity",
      })
    ) {
      return;
    }
    pendingCheckoutGuard = null;
    launchPairSplitPreset();
  }

  function launchFullStackPreset(
    agentKind: AgentDockLauncher,
    worktree?: { checkoutPath: string; slug: string },
  ) {
    if (!repoPath) return;
    const withBrowser = $hostPlatform.browser_sessions;
    const neededTabs = withBrowser ? 3 : 2;
    if (
      tabState.tabs.length + neededTabs > MAX_STRIP_TABS ||
      $terminalSessions.length + 2 > $terminalSessionLimit
    ) {
      sessionError = capacityTitleFor(agentKind);
      return;
    }
    showShell();
    let agentId: string | null;
    let shellId: string | null;
    let nextState: TabState;
    if (worktree) {
      const openedAgent = openCheckoutTab(tabState, agentKind, {
        checkout: worktree.checkoutPath,
        name: `${launcherLabel(agentKind)} · ${worktree.slug}`,
      });
      agentId = openedAgent.id;
      if (!agentId) {
        sessionError = capacityTitleFor(agentKind);
        return;
      }
      const openedShell = openCheckoutTab(openedAgent.state, "shell", {
        checkout: worktree.checkoutPath,
      });
      shellId = openedShell.id;
      nextState = openedShell.state;
    } else {
      const afterAgent = openTab(tabState, agentKind);
      agentId = afterAgent.activeId;
      const afterShell = openTab(afterAgent, "shell");
      shellId = afterShell.activeId;
      nextState = afterShell;
    }
    if (!agentId || !shellId || agentId === shellId) return;
    let tree = splitPane(null, agentId, shellId, "row", "after", 0.5);
    if (withBrowser) {
      const openedBrowser = openBrowserTab(nextState, undefined);
      if (openedBrowser.id && openedBrowser.id !== shellId) {
        nextState = openedBrowser.state;
        tree = splitPane(tree, shellId, openedBrowser.id, "col", "after", 0.5);
      }
    }
    focusTabStrip = false;
    zoomedPaneId = null;
    applyGroupsAndCoLocate(
      upsertSplitGroup(splitGroups, tree, {
        ...(worktree ? { name: `${launcherLabel(agentKind)} · ${worktree.slug}` } : {}),
        activePaneId: agentId,
      }),
      activateTab(nextState, agentId),
    );
  }

  function openFullStackPreset() {
    launcherMenuOpen = false;
    if (!repoPath) return;
    const agentKind = preferredPresetAgent();
    const withBrowser = $hostPlatform.browser_sessions;
    const neededTabs = withBrowser ? 3 : 2;
    if (
      tabState.tabs.length + neededTabs > MAX_STRIP_TABS ||
      $terminalSessions.length + 2 > $terminalSessionLimit
    ) {
      sessionError = capacityTitleFor(agentKind);
      return;
    }
    if (
      guardMainCheckoutLaunch({
        kind: "preset",
        preset: "fullstack",
        agentKind,
        requestedLabel: "Full-Stack: Agent + Shell + Browser",
      })
    ) {
      return;
    }
    pendingCheckoutGuard = null;
    launchFullStackPreset(agentKind);
  }

  let creatingWorktreePreset = $state(false);
  let dockWorktreeOverride = $state<boolean | null>(null);
  const defaultWorktreeSetting = $derived(defaultsToAgentWorktree($agentDefaultsStore.defaults));
  let syncedDefaultWorktree = $state(defaultsToAgentWorktree(get(agentDefaultsStore).defaults));
  $effect(() => {
    // `syncedDefaultWorktree` remembers the last setting seen; only the
    // setting changing should run this.
    if (defaultWorktreeSetting !== untrack(() => syncedDefaultWorktree)) {
      syncedDefaultWorktree = defaultWorktreeSetting;
      dockWorktreeOverride = null;
    }
  });
  const dockWorktreeEnabled = $derived(dockWorktreeOverride ?? defaultWorktreeSetting);
  const worktreeToggleAvailable = $derived(
    Boolean(repoPath && onCreateAgentWorktree && isHandoffCapableLauncher(nextLauncher)),
  );

  function shouldLaunchInWorktree(kind: TabKind): kind is AgentLauncherKind {
    return Boolean(
      repoPath && onCreateAgentWorktree && dockWorktreeEnabled && isHandoffCapableLauncher(kind),
    );
  }

  /**
   * Provisions a sibling Git worktree (`<repo>.wt-<slug>` on branch `wt/<slug>`)
   * and opens an agent tab bound to that checkout without silently falling back
   * to the active checkout on failure.
   */
  async function launchAgentInWorktree(
    agentKind: AgentLauncherKind,
    options: { slug?: string; extraTabSlots?: number } = {},
  ): Promise<{ tabId: string; checkoutPath: string; slug: string } | null> {
    const baseRepo = repoPath;
    if (!baseRepo || !onCreateAgentWorktree || creatingWorktreePreset) return null;
    const extraTabSlots = options.extraTabSlots ?? 0;
    if (
      !canCreateKind(agentKind) ||
      tabState.tabs.length + 1 + extraTabSlots > MAX_STRIP_TABS ||
      $terminalSessions.length + 1 > $terminalSessionLimit
    ) {
      sessionError = capacityTitleFor(agentKind);
      return null;
    }
    const slug = sanitizeWorktreeSlug(
      options.slug ?? generateIsolatedWorktreeSlug(agentKind, tabState.tabs),
    );
    if (!slug) return null;

    const provisioned = await provisionSiblingWorktree(slug);
    if (!provisioned) return null;

    const checkoutPath = provisioned.checkoutPath;
    showShell();
    const openedAgent = openCheckoutTab(tabState, agentKind, {
      checkout: checkoutPath,
      name: `${launcherLabel(agentKind)} · ${slug}`,
    });
    if (!openedAgent.id) {
      sessionError = capacityTitleFor(agentKind);
      return null;
    }
    focusTabStrip = false;
    tabState = openedAgent.state;
    return { tabId: openedAgent.id, checkoutPath, slug };
  }

  /**
   * "Continue in Mavi": the conversation moves to a Mavi thread, which shows
   * its earlier turns from the transcript. The checks run before this tab's
   * session ends; this tab's process ends before Mavi's agent starts.
   */
  async function moveTabToMavi(tabId: string) {
    const result = await continueInMavi(tabId, (move) =>
      askConfirm({
        title: "Continue in Mavi",
        message:
          `Moves this conversation to a Mavi thread in ${move.root}, with its earlier turns. ` +
          "This tab's session ends first, then Mavi resumes the same conversation " +
          (move.mode === "bypass"
            ? "in Bypass: the agent will run everything without asking."
            : `with the permission mode ${MAVI_MODES.find((m) => m.id === move.mode)?.label ?? move.mode}.`),
        confirmLabel: move.mode === "bypass" ? "Move and run in Bypass" : "Move to Mavi",
        destructive: move.mode === "bypass",
      }),
    );
    if (result.ok && result.key) await showMaviThread(result.key);
    else if (!result.ok && result.reason) toastStore.warning(result.reason);
  }

  /**
   * Provisions a sibling Git worktree (`<repo>.wt-<slug>` on branch `wt/<slug>`).
   * The single creation path for every isolated launch: it surfaces a failure
   * (even one without detail) and never falls back to the active checkout.
   */
  async function provisionSiblingWorktree(
    slug: string,
  ): Promise<{ checkoutPath: string; slug: string } | null> {
    const baseRepo = repoPath;
    if (!baseRepo || !onCreateAgentWorktree || creatingWorktreePreset) return null;
    const spec = siblingWorktreeSpec(baseRepo, slug);
    if (!spec) {
      sessionError = "Couldn't resolve the parent directory for the sibling worktree.";
      return null;
    }
    const { targetPath, newBranch } = spec;
    creatingWorktreePreset = true;
    try {
      const outcome = await onCreateAgentWorktree(targetPath, newBranch);
      if (!outcome.ok) {
        const message = outcome.error
          ? `Couldn't create the isolated worktree: ${outcome.error}`
          : "Couldn't create the isolated worktree.";
        if (visible && repoPath && sameRepo(repoPath, baseRepo, pathOpts)) {
          sessionError = message;
        } else {
          toastStore.error(message);
        }
        return null;
      }
      if (!repoPath || !sameRepo(repoPath, baseRepo, pathOpts)) return null;
      return { checkoutPath: outcome.path, slug };
    } catch (err) {
      const message = `Couldn't create the isolated worktree: ${describeError(err, "terminal")}`;
      if (visible && repoPath && sameRepo(repoPath, baseRepo, pathOpts)) {
        sessionError = message;
      } else {
        toastStore.error(message);
      }
      return null;
    } finally {
      creatingWorktreePreset = false;
    }
  }


  /**
   * One-click isolated agent launch: auto-generates a slug, provisions a
   * sibling worktree via `onCreateAgentWorktree`, and opens the agent tab bound
   * to it via `openCheckoutTab` without prompting for a slug.
   */
  async function launchIsolatedAgentTab(agentKind: AgentDockLauncher = preferredIsolatedAgent()) {
    launcherMenuOpen = false;
    pendingCheckoutGuard = null;
    if (!repoPath || !onCreateAgentWorktree || creatingWorktreePreset) return;
    if (!canCreateKind(agentKind)) {
      sessionError = capacityTitleFor(agentKind);
      return;
    }
    const slug = generateIsolatedWorktreeSlug(agentKind, tabState.tabs);
    const provisioned = await provisionSiblingWorktree(slug);
    if (!provisioned) return;
    showShell();
    const openedAgent = openCheckoutTab(tabState, agentKind, {
      checkout: provisioned.checkoutPath,
      name: `${launcherLabel(agentKind)} · ${provisioned.slug}`,
    });
    if (!openedAgent.id) {
      sessionError = capacityTitleFor(agentKind);
      return;
    }
    focusTabStrip = false;
    zoomedPaneId = null;
    tabState = openedAgent.state;
  }

  async function resolveCheckoutGuardInWorktree() {
    const pending = pendingCheckoutGuard;
    if (!pending || !repoPath || !onCreateAgentWorktree || creatingWorktreePreset) return;
    pendingCheckoutGuard = null;
    if (pending.kind === "single") {
      await launchIsolatedAgentTab(pending.launcher);
      return;
    }
    const withBrowser = $hostPlatform.browser_sessions;
    const neededTabs = pending.preset === "fullstack" && withBrowser ? 3 : 2;
    const neededSessions = pending.preset === "agent-diff" ? 1 : 2;
    if (
      tabState.tabs.length + neededTabs > MAX_STRIP_TABS ||
      $terminalSessions.length + neededSessions > $terminalSessionLimit
    ) {
      sessionError = capacityTitleFor(pending.agentKind);
      return;
    }
    const slug = generateIsolatedWorktreeSlug(pending.agentKind, tabState.tabs);
    const provisioned = await provisionSiblingWorktree(slug);
    if (!provisioned) return;
    if (pending.preset === "agent-shell-pair") {
      launchAgentShellPairPreset(pending.agentKind, provisioned);
    } else if (pending.preset === "agent-diff") {
      launchAgentDiffPreset(pending.agentKind, provisioned);
    } else if (pending.preset === "pair-split") {
      launchPairSplitPreset(provisioned);
    } else if (pending.preset === "fullstack") {
      launchFullStackPreset(pending.agentKind, provisioned);
    }
  }

  function resolveCheckoutGuardInMainCheckout() {
    const pending = pendingCheckoutGuard;
    if (!pending) return;
    pendingCheckoutGuard = null;
    if (pending.kind === "single") {
      showShell();
      newTab(pending.launcher);
      return;
    }
    if (pending.preset === "agent-shell-pair") {
      launchAgentShellPairPreset(pending.agentKind);
    } else if (pending.preset === "agent-diff") {
      launchAgentDiffPreset(pending.agentKind);
    } else if (pending.preset === "pair-split") {
      launchPairSplitPreset();
    } else if (pending.preset === "fullstack") {
      launchFullStackPreset(pending.agentKind);
    }
  }

  async function openWorktreeAgentPreset() {
    launcherMenuOpen = false;
    const baseRepo = repoPath;
    if (!baseRepo || !onCreateAgentWorktree || creatingWorktreePreset) return;
    const agentKind = preferredPresetAgent();
    if (
      tabState.tabs.length + 2 > MAX_STRIP_TABS ||
      $terminalSessions.length + 1 > $terminalSessionLimit
    ) {
      sessionError = capacityTitleFor(agentKind);
      return;
    }
    const rawSlug = await askText({
      title: "New Isolated Agent Worktree",
      message:
        "Creates a sibling worktree (<repo>.wt-<slug>) on branch wt/<slug> and opens an agent + live file split inside it.",
      placeholder: "agent-1",
      initialValue: "agent-1",
      confirmLabel: "Create & Open",
      validate: (value) =>
        sanitizeWorktreeSlug(value)
          ? null
          : "Enter a valid slug using letters, numbers, dots, underscores, or hyphens.",
    });
    if (rawSlug === null) return;
    const slug = sanitizeWorktreeSlug(rawSlug);
    if (!slug || !repoPath || !sameRepo(repoPath, baseRepo, pathOpts)) return;

    const launched = await launchAgentInWorktree(agentKind, { slug, extraTabSlots: 1 });
    if (!launched) return;

    const openedFile = openFileTab(tabState, {
      checkout: launched.checkoutPath,
      reuseExisting: false,
      focus: false,
    });
    focusTabStrip = false;
    zoomedPaneId = null;
    startFollowing(openedFile.id && openedFile.id !== launched.tabId ? openedFile.id : null);
    const focusedAgent = activateTab(openedFile.state, launched.tabId);
    if (openedFile.id && openedFile.id !== launched.tabId) {
      const tree = splitPane(null, launched.tabId, openedFile.id, "row", "after", 0.5);
      applyGroupsAndCoLocate(
        upsertSplitGroup(splitGroups, tree, {
          name: `${launcherLabel(agentKind)} · ${launched.slug}`,
          activePaneId: launched.tabId,
        }),
        focusedAgent,
      );
    } else {
      tabState = focusedAgent;
    }
  }

  function chooseSearchedTab(id: string) {
    sessionSearchOpen = false;
    selectTab(id);
  }

  function handleSessionSearchKey(event: KeyboardEvent) {
    if (isImeComposition(event)) return;
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      sessionHighlight = stepSearchIndex(filteredTabs.length, sessionHighlight, event.key === "ArrowDown" ? 1 : -1);
      return;
    }
    if (event.key === "Enter") {
      event.preventDefault();
      const tab = filteredTabs[sessionHighlight] ?? filteredTabs[0];
      if (tab) chooseSearchedTab(tab.id);
    }
  }

  function handleLauncherSearchKey(event: KeyboardEvent) {
    if (isImeComposition(event)) return;
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      launcherMenuOpen = false;
      restoreFocusTo(launcherTriggerEl);
      return;
    }
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      launcherHighlight = stepSearchIndex(filteredLaunchers.length, launcherHighlight, event.key === "ArrowDown" ? 1 : -1);
      return;
    }
    if (event.key === "Enter") {
      event.preventDefault();
      const launcher = filteredLaunchers[launcherHighlight] ?? filteredLaunchers[0];
      if (launcher) chooseLauncher(launcher.kind);
    }
  }

  $effect(() => {
    const length = filteredTabs.length;
    untrack(() => {
      if (length <= 0) sessionHighlight = 0;
      else if (sessionHighlight >= length) sessionHighlight = length - 1;
    });
  });

  $effect(() => {
    const length = filteredLaunchers.length;
    untrack(() => {
      if (length <= 0) launcherHighlight = 0;
      else if (launcherHighlight >= length) launcherHighlight = length - 1;
    });
  });

  $effect(() => {
    const scroller = tabScroller;
    if (!scroller) return;
    return bindHorizontalWheel(scroller);
  });

  /**
   * A task terminal (or resumed conversation, or session to show again) that
   * belongs in this dock but cannot open, because every session slot is in
   * use. It waits rather than failing — and used to wait in silence, so the
   * agent seemed never to have started.
   */
  const waitingForCapacity = $derived.by(() => {
    const request = requestFor($taskTerminalRequests, repoPath, pathOpts, checkouts);
    return request && !canCreate && !tabFor(tabState, request) ? request : null;
  });

  const repoLedgerOffers = $derived(filterOffersForRepo($sessionLedgerStore.offers, repoPath, pathOpts));
  const repoReopenableOffers = $derived(reopenableOffers(topLevelOffers(repoLedgerOffers)));
  let reopeningLedgerRowId = $state<string | null>(null);
  let reopeningAllLedger = $state(false);
  let ledgerRowErrors = $state<Record<string, string>>({});

  async function handleReopenLedgerRow(offer: (typeof repoLedgerOffers)[number]) {
    reopeningLedgerRowId = offer.row_id;
    try {
      const outcome = await reopenSessionLedgerOffer(offer);
      if (!outcome.reopened) {
        ledgerRowErrors = { ...ledgerRowErrors, [offer.row_id]: outcome.error };
      } else if (offer.row_id in ledgerRowErrors) {
        const next = { ...ledgerRowErrors };
        delete next[offer.row_id];
        ledgerRowErrors = next;
      }
    } finally {
      reopeningLedgerRowId = null;
    }
  }

  async function handleReopenAllLedgerRows() {
    reopeningAllLedger = true;
    try {
      const summary = await reopenAllSessionLedgerOffers(repoLedgerOffers);
      const nextErrors = { ...ledgerRowErrors };
      for (const item of summary.results) {
        if (!item.reopened) nextErrors[item.offer.row_id] = item.error;
        else delete nextErrors[item.offer.row_id];
      }
      ledgerRowErrors = nextErrors;
    } finally {
      reopeningAllLedger = false;
    }
  }

  async function handleDismissLedgerRow(rowId: string) {
    if (rowId in ledgerRowErrors) {
      const next = { ...ledgerRowErrors };
      delete next[rowId];
      ledgerRowErrors = next;
    }
    try {
      await dismissSessionLedgerRow(rowId);
    } catch (error) {
      ledgerRowErrors = { ...ledgerRowErrors, [rowId]: describeError(error, "terminal") };
    }
  }

  /**
   * Tabs opened for a queued request that do not hold a session slot yet.
   *
   * A slot is reserved when the process starts, after this panel — and every
   * other repository's panel — has already judged one free. Consuming the
   * request when its tab opened lost it whenever starts raced for the last
   * slots: the losers showed "All N terminal sessions are in use", and
   * nothing retried them when slots freed. So a request stays queued until
   * its tab holds a slot (`admitTab`), and a tab refused one is closed and
   * its request left to wait (`refuseTab`).
   */
  const admitting = new Set<string>();
  /** Bumped on a refusal, so the opener runs again once a slot frees. */
  let refusals = $state(0);

  /** This panel, as `taskLaunches` holds requests by (`holdTaskTerminal`). */
  const holder = Symbol("terminal-panel");

  $effect(() => {
    const here = repoPath;
    const held = $taskTerminalHolds;
    const hosted = here
      ? $taskTerminalRequests.filter((request) => !heldElsewhere(request, holder, held) && requestFor([request], here, pathOpts, checkouts))
      : [];
    const limit = $terminalSessionLimit;
    const used = $terminalSessions.length;
    void refusals;
    if (!here || !hosted.length) return;
    untrack(() => {
      let room = Math.min(limit - used, MAX_STRIP_TABS - tabState.tabs.length) - admitting.size;
      for (const request of hosted) {
        const tab = tabFor(tabState, request);
        if (tab && admitting.has(tab.id)) continue;
        if (tab) {
          // Already this panel's: bring it forward, as a reveal asks.
          tabState = openTab(tabState, request.provider, request);
          showShell();
          consumeTaskTerminalRequest(request);
          continue;
        }
        if (room <= 0) break;
        const next = openTab(tabState, request.provider, launchFor(request, here, pathOpts));
        const opened = next.tabs.find((candidate) => !tabState.tabs.includes(candidate));
        if (!opened) break;
        if (!holdTaskTerminal(request, holder)) continue;
        tabState = next;
        showShell();
        admitting.add(opened.id);
        room -= 1;
      }
    });
  });

  /** The queued request a tab of this panel was opened for, if it still stands. */
  function requestOfTab(id: string): TaskTerminalRequest | undefined {
    const tab = tabState.tabs.find((candidate) => candidate.id === id);
    if (!tab) return undefined;
    const one = { tabs: [tab], activeId: null };
    return get(taskTerminalRequests).find((candidate) => tabFor(one, candidate));
  }

  function admitTab(id: string) {
    if (!admitting.has(id)) return;
    const request = requestOfTab(id);
    admitting.delete(id);
    if (request) consumeTaskTerminalRequest(request);
  }

  function refuseTab(id: string): boolean {
    if (!admitting.has(id)) return false;
    // After the session's own start returns: it is still inside that call.
    // Still marked until it is gone, or an opener run in between would take
    // the refused tab for a running one and consume its request. The request
    // stays queued for the next free slot.
    queueMicrotask(() => { dropTab(id, true); refusals += 1; });
    return true;
  }

  $effect(() => {
    const queued = $consoleLaunchRequests[0];
    if (!queued || !visible || !repoPath) return;
    if (running) return;
    untrack(() => {
      const claimed = consumeConsoleLaunch();
      if (!claimed) return;
      setSection("console");
      void execute(claimed.command, claimed.timeoutSecs ?? 1200);
    });
  });

  /**
   * Jumps to a session in the Sessions list, in this repository or another.
   *
   * Switching repositories is the DOCK's job, not this panel's: a panel is
   * bound to the one path it was handed and must never reach for the live
   * `currentPath` — a hidden one that did would render and journal against
   * whichever repository the user switched to while its PTY sat in the
   * worktree it was spawned in. So the capability arrives as a prop and this
   * only reports failure where the user is looking.
   */
  /**
   * The back link: the task this session is an attempt of. Read from the
   * run, which is the one record that names it, so a session adopted after a
   * reload — which knows only its run — links the same way a tab does.
   */
  async function openListedTask(runId: string | null) {
    if (!runId) return;
    sessionListOpen = false;
    try {
      await openTaskForRun(runId);
    } catch (cause) {
      sessionError = `That session's task couldn't be opened: ${describeError(cause, "terminal")}`;
    }
  }

  async function goToSession(session: TerminalSessionRecord) {
    sessionListOpen = false;
    if (!onGoToSession) {
      sessionError = "Jumping between sessions is unavailable in this window.";
      return;
    }
    const outcome = await onGoToSession(session);
    if (!outcome.ok) {
      sessionError = outcome.reason === "unavailable"
        ? "That session couldn't be shown. It may have just exited; the Sessions list refreshes when it does."
        : "That session is no longer running.";
    }
  }

  function newTab(
    launcher: SessionKind,
    initialPrompt?: string,
    autoWake = false,
    resume?: ResumeLaunch,
    customName?: string,
    purpose?: "commit",
    permissionMode?: PermissionMode,
  ): string | null {
    if (!repoPath || !canCreateKind(launcher)) return null;
    focusTabStrip = false;
    const openedState = openTab(tabState, launcher, initialPrompt);
    const created = openedState.tabs.find((tab) => !tabState.tabs.includes(tab));
    if (!created) return null;
    tabState = openedState;
    if (autoWake) tabState = setTabAutoWake(tabState, created.id, true);
    if (purpose) tabState = setTabPurpose(tabState, created.id, purpose);
    if (permissionMode) tabState = setTabPermissionMode(tabState, created.id, permissionMode);
    if (resume) tabState = setTabResume(tabState, created.id, resume, customName);
    return created.id;
  }

  /**
   * A new tab from the toolbar, the chord, or a split. A shell opens where the
   * shell beside it is working, as every terminal does — but only inside this
   * repository, which is the only place a session may start. An agent CLI
   * treats its working directory as the project root, so it keeps the root.
   */
  async function openBeside(launcher: TabKind): Promise<boolean> {
    if (!repoPath || !canCreateKind(launcher)) return false;
    if (launcher === "file") {
      focusTabStrip = false;
      const opened = openFileTab(tabState, { reuseExisting: false, focus: true });
      if (!opened.id) return false;
      tabState = opened.state;
      return true;
    }
    if (shouldLaunchInWorktree(launcher)) {
      const launched = await launchAgentInWorktree(launcher);
      return launched !== null;
    }
    // The Worktree toggle already isolates the launch above, so the busy-checkout
    // guard only runs for launches that would share the main worktree.
    if (
      isAgentDockLauncher(launcher) &&
      guardMainCheckoutLaunch({
        kind: "single",
        launcher,
        requestedLabel: launcherLabel(launcher),
      })
    ) {
      return false;
    }
    if (isAgentDockLauncher(launcher)) pendingCheckoutGuard = null;
    const fromId = tabState.activeId;
    // An unreadable context offers no directory, so the tab starts at the root.
    const read = launcher === "shell" && fromId ? await sessions[fromId]?.readContext() : undefined;
    const dir = startDirFrom(read ?? CONTEXT_UNKNOWN);
    const createdId = newTab(launcher);
    if (!createdId) return false;
    if (dir) tabState = setTabStartDir(tabState, createdId, dir);
    void tick().then(() => {
      if (visible && mode === "shell" && activeId === createdId) {
        revealTab(createdId, "reveal", { focus: true });
      }
    });
    return true;
  }

  /** The Sessions list's close: the panel's question first, then stop the process. */
  async function closeListed(session: TerminalSessionRecord) {
    try {
      await closeWithConfirmation(session, "sessions_list_stop");
    } catch (error: unknown) {
      sessionError = describeError(error, "terminal");
    }
  }

  /** Ids with a close question already on screen, so a second press does not ask twice. */
  const closing = new Set<string>();

  /** What the last batch close or Stop children left running because it is protected; dismissible. */
  let protectionNotice = $state<string | null>(null);
  /** The waiting request whose capacity notice the owner dismissed (it floats over the grid). */
  let capacityDismissedFor = $state<string | null>(null);
  /** Whether the tab's process is protected from batch closes (a restored tab not yet shown is read by its saved session id). */
  function isTabProtected(tabId: string): boolean {
    const backendId = backendSessionIdByTabId[tabId];
    return Boolean(backendId) && $protectedSessions.has(backendId);
  }
  function labelOfTabId(tabId: string): string {
    const tab = tabState.tabs.find((candidate) => candidate.id === tabId);
    return tab ? tabLabel(tab) : "";
  }
  async function toggleTabProtection(tabId: string) {
    const backendId = backendSessionIdByTabId[tabId];
    if (!backendId) {
      sessionError = "This tab has no running session to protect yet.";
      return;
    }
    try {
      await setSessionProtected(backendId, !$protectedSessions.has(backendId));
    } catch (error: unknown) {
      sessionError = describeError(error, "terminal");
    }
  }

  /**
   * Close, asking first when a job is running in the foreground or the tab's
   * own process is a running agent (see `closeQuestion`). A shell whose
   * foreground cannot be read asks too, and says it could not tell: an
   * unknown is never read as idle.
   *
   * The tab's × and the chord come through here; the Sessions list asks the
   * same question through the registry's `confirmClose`, so a session in
   * another repository's dock asks too.
   */
  /** The Sessions record still holding a restored tab's process, or null once handed over or ended. */
  function adoptedRecordFor(tabId: string): TerminalSessionRecord | null {
    const attach = tabState.tabs.find((tab) => tab.id === tabId)?.attachSessionId;
    if (!attach) return null;
    return get(terminalSessions).find((record) => isAdoptedSession(record) && record.sessionId === attach) ?? null;
  }

  async function requestClose(id: string, origin: KillOrigin = "tab_close"): Promise<"closed" | "declined" | "spared" | "failed"> {
    if (closing.has(id)) return "declined";
    closing.add(id);
    try {
      if (!(await confirmClose(id))) return "declined";
      // Close ends the process here, explicitly. Dropping the tab only
      // unmounts it, and an unmount keeps whatever is still running.
      try {
        if (deferredTabs.has(id)) {
          // Never mounted, so no session to close: the Sessions record that still
          // holds this process kills it, exactly as Stop in that list does.
          await adoptedRecordFor(id)?.close(origin);
        } else {
          await (sessions[id]?.close(origin) ?? browsers[id]?.close() ?? filePanes[id]?.close());
        }
      } catch (error: unknown) {
        // A batch route spared a protected session this page had not learned
        // was protected: it runs on, which is the flag working, not a failure.
        const spared = protectedSkipOf(error);
        if (spared !== null) {
          noteProtection(spared, true);
          protectionNotice = sparedNotice([labelOfTabId(id)], "batch close");
          return "spared";
        }
        sessionError = describeError(error, "terminal");
        return "failed";
      }
      if (tabState.tabs.some((candidate) => candidate.id === id)) dropTab(id);
      return "closed";
    } finally {
      closing.delete(id);
    }
  }

  /** Whether closing this tab may go ahead: asked when it would interrupt something. */
  async function confirmClose(id: string): Promise<boolean> {
    const tab = tabState.tabs.find((candidate) => candidate.id === id);
    if (!tab) return false;
    // A browser session runs no job to interrupt; its page closes with it.
    if (tab.launcher === "browser") return true;
    if (tab.launcher === "file") return (await filePanes[id]?.confirmClose()) ?? true;
    const status = tabStatuses[id];
    const agent = tab.launcher === "shell" ? null : {
      name: launcherLabel(tab.launcher),
      // A restored tab not yet shown has no mounted session to report a status,
      // but its process is running by definition: ask as for a running agent.
      running: status === "starting" || status === "running" || deferredTabs.has(id),
      taskAttempt: Boolean(tab.taskRunId),
    };
    // A tab with no mounted session to ask is unknown, not idle.
    const question = closeQuestion((await sessions[id]?.readContext()) ?? CONTEXT_UNKNOWN, tabLabel(tab), agent);
    return !question || (await askConfirm({ ...question, confirmLabel: "Close", destructive: true }));
  }

  $effect(() => {
    const request = $terminalLaunchRequests;
    const here = repoPath;
    // By checkout identity, as `requestFor` matches task launches: the caller
    // may hold the same checkout spelled differently from this panel's tab.
    if (!request || !visible || !here || !sameRepo(request.repoPath, here, pathOpts)) return;
    untrack(() => {
      const claimed = terminalLaunchRequests.take(here, pathOpts);
      if (!claimed) return;
      showShell();
      // Text for a session, not a session to open: branch before anything that opens a tab.
      if (claimed.launcher === "reference") {
        const reference = claimedReference(claimed);
        claimed.complete(reference ? sendReferenceToAgent(reference.text, reference.checkout || undefined) : "There is nothing to send.");
        return;
      }
      if (claimed.launcher === "attach") {
        if (!claimed.attachSessionId) {
          claimed.complete("An attach request requires a session id");
          return;
        }
        const attached = openAttachedChildTab(tabState, {
          sessionId: claimed.attachSessionId,
          launcher: "shell",
          name: claimed.name,
          checkout: claimed.attachCheckout ?? here,
          focus: true,
        });
        tabState = attached.state;
        claimed.complete(attached.id ? undefined : capacityTitleFor("shell"));
        return;
      }
      if (claimed.launcher === "browser") {
        claimed.complete(openBrowserFor(claimed.url, claimed.repoPath));
        return;
      }
      if (claimed.launcher === "file") {
        const plan = claimedFileOpen(claimed);
        if (!plan) {
          claimed.complete("A file request needs a repository-relative path");
          return;
        }
        // One checkout for the open and the keep: the panel's own (see
        // `ClaimedFileOpen.checkout`), not whichever tab happens to be active.
        if (plan.mode === "tab") {
          claimed.complete(
            openFileTabFor(plan.filePath, plan.line, plan.column, { focus: plan.focus, checkout: plan.checkout, keep: plan.keep }),
          );
          return;
        }
        const err = openFileSplitFor(plan.filePath, plan.line, plan.column, { focus: plan.focus, checkout: plan.checkout });
        if (!err && plan.keep) keepFileShown(plan.filePath, plan.checkout);
        claimed.complete(err);
        return;
      }
      // Plain quick-launches (e.g. from TerminalPillMenu) inherit the inline
      // busy-checkout guard when another live agent already holds the main checkout.
      if (
        isAgentDockLauncher(claimed.launcher) &&
        claimed.prompt === undefined &&
        claimed.resume === undefined &&
        !claimed.purpose &&
        guardMainCheckoutLaunch({
          kind: "single",
          launcher: claimed.launcher,
          requestedLabel: launcherLabel(claimed.launcher),
        })
      ) {
        claimed.complete(undefined);
        return;
      }
      const createdId = newTab(
        claimed.launcher,
        claimed.prompt,
        claimed.autoWake === true,
        claimed.resume,
        claimed.name,
        claimed.purpose,
        claimed.permissionMode,
      );
      // Only a prompt-carrying launch is an AGENT session; a plain shell
      // started from the palette must not appear in the agent list that
      // Coverage's "View agent session" reads.
      const agent = isPromptLauncher(claimed.launcher) ? claimed.launcher : null;
      if (createdId && agent && (claimed.prompt !== undefined || claimed.resume !== undefined)) terminalLaunchRequests.remember({
        id: createdId, repoPath: claimed.repoPath, launcher: agent, status: "starting",
        reveal() {
          showShell();
          selectTab(createdId);
          void tick().then(() => revealTab(createdId, "reveal", { focus: true }));
        },
      });
      claimed.complete(createdId ? undefined : capacityTitleFor(claimed.launcher));
    });
  });

  // Publishes the sessions text can go to, for the Send label in file viewers
  // outside this panel (`recipient.ts`). Liveness comes from `tabStatuses`,
  // which is reactive; `sendReferenceToAgent` asks the session itself.
  let publishedRecipientsFor: string | null = null;
  $effect(() => {
    const here = repoPath;
    const rows: RecipientCandidate[] = tabState.tabs.map((tab) => ({
      id: tab.id,
      launcher: tab.launcher,
      checkout: tab.checkout ?? here ?? "",
      live: tabStatuses[tab.id] !== "exited" && tabStatuses[tab.id] !== "error",
      visible: visibleIds.includes(tab.id),
      name: tabLabel(tab),
    }));
    untrack(() => {
      if (publishedRecipientsFor && publishedRecipientsFor !== here) forgetRecipients(publishedRecipientsFor);
      publishedRecipientsFor = here || null;
      if (here) publishRecipients(here, rows);
    });
  });

  const trayEntries = $derived(repoPath ? ($contextTrays[repoPath] ?? []) : []);

  /** Types every reference in the context tray into the recipient session, unsubmitted, and keeps the tray. */
  function insertContextTray() {
    const problem = trayProblem(trayEntries);
    if (problem) {
      sessionError = problem;
      return;
    }
    sendReferenceToAgent(trayText(trayEntries));
  }

  onDestroy(() => {
    if (publishedRecipientsFor) forgetRecipients(publishedRecipientsFor);
    flushPendingSplitPersist();
    if (splitGridTimer !== null) clearTimeout(splitGridTimer);
    for (const tab of tabState.tabs) {
      terminalLaunchRequests.forget(tab.id);
      forgetEndedTail(tab.id);
      scrollbackSnapshots.forget(tab.id);
    }
    if (repoPath) panelTabCounts.forget(repoPath, pathOpts);
    releaseTaskTerminal(holder);
  });

  function openTabInSplit(
    id: string,
    direction: SplitDirection = "row",
    position: "before" | "after" = "after",
  ) {
    if (!tabState.tabs.some((tab) => tab.id === id)) return;
    focusTabStrip = false;
    const anchor = activeId && activeId !== id ? activeId : tabState.tabs.find((t) => t.id !== id)?.id ?? null;
    const anchorGroup = anchor ? findGroupForPane(splitGroups, anchor) : null;
    if (zoomedPaneId) zoomedPaneId = null;

    let baseGroups = removePaneFromGroups(splitGroups, id);
    const refreshedAnchorGroup = anchor ? findGroupForPane(baseGroups, anchor) : null;
    const baseTree = refreshedAnchorGroup?.tree ?? null;

    if (baseTree && anchor) {
      if (hasPane(baseTree, id)) {
        applyGroupsAndCoLocate(baseGroups, activateTab(tabState, id));
        return;
      }
      if (leafPaneIds(baseTree).length < MAX_SPLIT_PANES) {
        const target = hasPane(baseTree, anchor)
          ? anchor
          : leafPaneIds(baseTree).at(-1) ?? anchor;
        const nextTree = splitPane(baseTree, target, id, direction, position, 0.5);
        applyGroupsAndCoLocate(
          upsertSplitGroup(baseGroups, nextTree, {
            groupId: refreshedAnchorGroup?.id,
            name: refreshedAnchorGroup?.name,
            activePaneId: id,
          }),
          activateTab(tabState, id),
        );
        return;
      }
      const choice = chooseSplitReplacementSlot(baseTree, anchor, pinnedTabIds);
      if (choice?.mode === "replace") {
        const nextTree = replacePane(baseTree, choice.targetPaneId, id);
        applyGroupsAndCoLocate(
          upsertSplitGroup(baseGroups, nextTree, {
            groupId: refreshedAnchorGroup?.id,
            name: refreshedAnchorGroup?.name,
            activePaneId: id,
          }),
          activateTab(tabState, id),
        );
        return;
      }
      sessionError = "All split panes are pinned at the 8-pane limit — unpin or remove a pane first.";
      return;
    }

    if (anchor) {
      const nextTree = splitPane(null, anchor, id, direction, position, 0.5);
      applyGroupsAndCoLocate(
        upsertSplitGroup(baseGroups, nextTree, {
          groupId: anchorGroup?.id,
          name: anchorGroup?.name,
          activePaneId: id,
        }),
        activateTab(tabState, id),
      );
      return;
    }

    tabState = activateTab(tabState, id);
  }

  function selectTab(
    id: string,
    keepStripFocus = false,
    options?: { preserveFocus?: boolean },
  ) {
    focusTabStrip = keepStripFocus;
    preserveFocusOnNextReveal = options?.preserveFocus === true;
    if (zoomedPaneId && zoomedPaneId !== id) zoomedPaneId = null;
    tabState = activateTab(tabState, id);
    const updatedGroups = recordGroupActivePane(splitGroups, id);
    if (updatedGroups !== splitGroups) splitGroups = updatedGroups;
  }

  /**
   * Drops the tab. A Close has already ended its process (`requestClose`);
   * any other teardown leaves a running one detached and listed in Sessions
   * (`sessionLifecycle` `dispose`). Emptying the
   * strip is allowed and leaves the empty state, which offers a new tab — a
   * terminal that silently respawns what you just closed is worse than one
   * that waits to be asked.
   */
  function dropTab(id: string, keepRequest = false) {
    terminalLaunchRequests.forget(id);
    forgetEndedTail(id);
    scrollbackSnapshots.forget(id);
    // A tab closed before it took a slot no longer counts against the room
    // this panel leaves for queued starts, and gives up its hold. Closed by
    // the reader, its request goes too — it was still queued, and would
    // otherwise reopen the tab they just closed. Refused a slot, it waits.
    if (admitting.has(id)) {
      const request = requestOfTab(id);
      if (request) {
        if (keepRequest) releaseTaskTerminal(holder, request);
        else consumeTaskTerminalRequest(request);
      }
      admitting.delete(id);
    }
    focusTabStrip = false;
    if (zoomedPaneId === id) zoomedPaneId = null;
    if (inlineRenameTabId === id) {
      inlineRenameTabId = null;
      inlineRenameSurface = null;
    }
    const ownerGroup = findGroupForPane(splitGroups, id);
    const remainingSplitLeaves = ownerGroup
      ? leafPaneIds(ownerGroup.tree).filter((other) => other !== id)
      : [];
    const partner = remainingSplitLeaves[0] ?? null;
    if (ownerGroup && remainingSplitLeaves.length < 2 && inlineRenameGroupId === ownerGroup.id) {
      inlineRenameGroupId = null;
    }
    splitGroups = removePaneFromGroups(splitGroups, id);
    if (ownerGroup) {
      const rebalanced = removePaneAndReequalize(ownerGroup.tree, id);
      if (rebalanced && rebalanced.kind === "branch") {
        splitGroups = splitGroups.map((group) =>
          group.id === ownerGroup.id ? { ...group, tree: rebalanced } : group,
        );
      }
    }
    tabState = closeTab(tabState, id, partner);
    const { [id]: _status, ...statuses } = tabStatuses;
    tabStatuses = statuses;
    const { [id]: _isolation, ...isolations } = tabIsolation;
    tabIsolation = isolations;
    const { [id]: _osc, ...oscStatuses } = tabAgentStatuses;
    tabAgentStatuses = oscStatuses;
    const { [id]: _bstate, ...bstates } = tabBrowserStates;
    tabBrowserStates = bstates;
    unread = new Set([...unread].filter((key) => key !== id));
    const { [id]: _gone, ...rest } = sessions;
    sessions = rest;
    const { [id]: _page, ...pages } = browsers;
    browsers = pages;
    const { [id]: _file, ...files } = filePanes;
    filePanes = files;
  }

  /**
   * A browser session on `url` (an agent's request, a clicked localhost link):
   * the tab already on that address is brought forward and loads it again —
   * a request repeated after an edit wants the change — otherwise a tab opens
   * on it. Returns why nothing opened, or undefined.
   */
  function openBrowserFor(url: string | undefined, checkout?: string): string | undefined {
    const targetCheckout = checkout ?? repoPath;
    if (!targetCheckout) return "Open a repository first";
    const existing = url ? browserTabFor(tabState, url) : undefined;
    if (existing) {
      selectTab(existing.id);
      if (url) void tick().then(() => browsers[existing.id]?.show(url));
      return undefined;
    }
    if (!canCreateKind("browser")) return capacityTitleFor("browser");
    const prevActive = tabState.activeId;
    const opened = openBrowserTab(tabState, url, targetCheckout);
    if (!opened.id) return capacityTitleFor("browser");
    focusTabStrip = false;
    const anchorGroup = prevActive ? findGroupForPane(splitGroups, prevActive) : null;
    const baseTree = anchorGroup?.tree ?? null;
    if (prevActive && opened.id !== prevActive && leafPaneIds(baseTree).length < MAX_SPLIT_PANES) {
      zoomedPaneId = null;
      const target = baseTree
        ? (hasPane(baseTree, prevActive) ? prevActive : leafPaneIds(baseTree)[0])
        : prevActive;
      const nextTree = target ? splitPane(baseTree, target, opened.id, "row", "after", 0.5) : null;
      upsertGroupForAnchor(prevActive, nextTree, opened.state, opened.id);
    } else if (baseTree && prevActive && !hasPane(baseTree, opened.id)) {
      const choice = chooseSplitReplacementSlot(baseTree, prevActive, pinnedTabIds);
      if (choice?.mode === "replace") {
        const nextTree = replacePane(baseTree, choice.targetPaneId, opened.id);
        upsertGroupForAnchor(prevActive, nextTree, opened.state, opened.id);
      } else if (choice?.mode === "blocked") {
        const preserved = hasPane(baseTree, prevActive)
          ? activateTab(opened.state, prevActive)
          : opened.state;
        tabState = preserved;
        sessionError = "Opened browser tab in the background because all 8 split panes are pinned — unpin or remove a pane to show it.";
      } else {
        tabState = opened.state;
      }
    } else {
      tabState = opened.state;
    }
    return undefined;
  }

  /**
   * Opens or reuses a split `TerminalFilePane` beside the current terminal.
   * Returns an error message when refused, or `undefined` when shown.
   */
  function openFileSplitFor(
    filePath?: string,
    line: number | null = null,
    column: number | null = null,
    options?: {
      focus?: boolean;
      anchorId?: string;
      checkout?: string;
      folderMode?: boolean;
      fallbackPath?: string;
      direction?: SplitDirection;
      position?: "before" | "after";
      /** Reuse only a pane already showing `filePath`, never repoint another file pane (Follow Agent). */
      reuseSameFileOnly?: boolean;
    },
  ): string | undefined {
    if (!repoPath) return "Open a repository first";
    const prevActive = tabState.activeId;
    const anchorId = options?.anchorId ?? prevActive;
    const direction = options?.direction ?? "row";
    const position = options?.position ?? "after";
    const shouldFocus = options?.focus ?? false;
    const anchorGroup = anchorId ? findGroupForPane(splitGroups, anchorId) : null;
    const cleanCheckout = options?.checkout?.trim() || undefined;
    const folderMode = Boolean(options?.folderMode);
    const groupFileTab = anchorGroup
      ? fileTabFor(
          {
            tabs: tabState.tabs.filter((t) => hasPane(anchorGroup.tree, t.id)),
            activeId: anchorId,
          },
          filePath,
          cleanCheckout,
          folderMode,
        )
      : undefined;
    const ungroupedFileTab = !groupFileTab
      ? fileTabFor(
          {
            tabs: tabState.tabs.filter((t) => !groupedTabIds.has(t.id)),
            activeId: anchorId,
          },
          filePath,
          cleanCheckout,
          folderMode,
        )
      : undefined;
    const anyFileTab = groupFileTab ?? ungroupedFileTab;
    const reuseCandidate =
      options?.reuseSameFileOnly && anyFileTab?.filePath !== normalizePaneFilePath(filePath)
        ? undefined
        : anyFileTab;
    if (!reuseCandidate && !canCreateKind("file")) return capacityTitleFor("file");
    const result = reuseCandidate
      ? (() => {
          const updated = setTabFile(
            tabState,
            reuseCandidate.id,
            filePath ?? reuseCandidate.filePath,
            line,
            column,
            { checkout: cleanCheckout, fallbackPath: options?.fallbackPath, folderMode },
          );
          return {
            state: shouldFocus ? activateTab(updated, reuseCandidate.id) : updated,
            id: reuseCandidate.id,
          };
        })()
      : openFileTab(tabState, {
          filePath,
          fallbackPath: options?.fallbackPath,
          checkout: cleanCheckout,
          folderMode,
          line,
          column,
          reuseExisting: false,
          focus: shouldFocus,
        });
    if (!result.id) return capacityTitleFor("file");
    focusTabStrip = false;
    const baseTree = anchorGroup?.tree ?? null;
    const targetActive = shouldFocus ? result.id : prevActive;
    if (anchorId && result.id !== anchorId && !hasPane(baseTree, result.id)) {
      const splitTarget = baseTree
        ? (hasPane(baseTree, anchorId) ? anchorId : leafPaneIds(baseTree)[0])
        : anchorId;
      if (splitTarget && leafPaneIds(baseTree).length < MAX_SPLIT_PANES) {
        if (zoomedPaneId && zoomedPaneId !== result.id) zoomedPaneId = null;
        const nextTree = splitPane(baseTree, splitTarget, result.id, direction, position, 0.5);
        upsertGroupForAnchor(anchorId, nextTree, result.state, targetActive);
      } else if (baseTree && splitTarget) {
        const choice = chooseSplitReplacementSlot(baseTree, splitTarget, pinnedTabIds);
        if (choice?.mode === "replace") {
          if (zoomedPaneId && zoomedPaneId !== result.id) zoomedPaneId = null;
          const nextTree = replacePane(baseTree, choice.targetPaneId, result.id);
          upsertGroupForAnchor(anchorId, nextTree, result.state, targetActive);
        } else if (choice?.mode === "blocked") {
          tabState =
            shouldFocus && prevActive && hasPane(baseTree, prevActive)
              ? activateTab(result.state, prevActive)
              : result.state;
          sessionError = "Opened file tab in the background because all 8 split panes are pinned — unpin or remove a pane to show it.";
        } else {
          tabState = result.state;
        }
      } else {
        tabState = result.state;
      }
    } else {
      if (zoomedPaneId && zoomedPaneId !== result.id) zoomedPaneId = null;
      if (
        options?.direction &&
        anchorId &&
        result.id !== anchorId &&
        baseTree &&
        hasPane(baseTree, result.id)
      ) {
        const nextTree = movePaneToSplit(baseTree, result.id, anchorId, direction, position);
        upsertGroupForAnchor(anchorId, nextTree, result.state, targetActive);
      } else {
        tabState = result.state;
      }
    }
    return undefined;
  }

  function tabIdForBackendSession(backendSessionId: string): string | null {
    if (!backendSessionId) return null;
    for (const [id, inst] of Object.entries(sessions)) {
      if (inst?.backendSessionId?.() === backendSessionId) return id;
    }
    const byAttach = tabState.tabs.find((tab) => tab.attachSessionId === backendSessionId);
    if (byAttach) return byAttach.id;
    const reg = sessionByNativeId(get(terminalSessions), backendSessionId);
    if (reg && tabState.tabs.some((tab) => tab.id === reg.key)) return reg.key;
    return null;
  }

  function parentTitleForTab(tab: TerminalTab): string | null {
    if (!tab.parentSessionId) return null;
    const parentTabId = tabIdForBackendSession(tab.parentSessionId);
    if (!parentTabId) return null;
    const parentTab = tabState.tabs.find((candidate) => candidate.id === parentTabId);
    return parentTab ? tabLabel(parentTab) : null;
  }

  async function grantTabToParent(childTabId: string, parentTabId: string) {
    if (!repoPath) return;
    const childTab = tabState.tabs.find((candidate) => candidate.id === childTabId);
    const sessionId = backendSessionIdByTabId[childTabId];
    const parentSessionId = backendSessionIdByTabId[parentTabId];
    if (!childTab || !sessionId || !parentSessionId || childTab.parentSessionId) return;
    try {
      await invoke("cmd_terminal_grant_to_parent", {
        repoPath,
        sessionId,
        parentSessionId,
        alias: childTab.name ?? null,
      });
      tabState = {
        ...tabState,
        tabs: tabState.tabs.map((candidate) =>
          candidate.id === childTabId ? { ...candidate, parentSessionId } : candidate,
        ),
      };
    } catch (error: unknown) {
      sessionError = describeError(error, "terminal");
    }
  }

  function handleChildSpawned(payload: TerminalChildSpawnedPayload) {
    if (!repoPath) return;
    const ownRepo = sameRepo(payload.repo_path, repoPath, pathOpts);
    // A child spawned into a linked worktree of this repository is announced with that worktree's path, so it
    // gets no tab here; its parent is still this panel's, and the backend has spent an entry on it all the same.
    if (!ownRepo && tabIdForBackendSession(payload.parent_session_id) === null) return;
    // The backend has given this child a place in the parent's reported list: whatever the parent's list now says,
    // it is sent again, even when it reads the same as the one before.
    reportedSplitGrids.delete(payload.parent_session_id);
    refusedSplitGrids.delete(payload.parent_session_id);
    if (payload.split_grid_seq !== undefined) {
      splitSeqBook.note(payload.parent_session_id, payload.split_grid_seq);
    }
    scheduleSplitGridReport();
    if (!ownRepo) return;
    const startDir = relativeToRepo(payload.cwd, repoPath);
    const checkout = startDir === null && payload.cwd && payload.cwd !== repoPath ? payload.cwd : null;
    const parentTabId = tabIdForBackendSession(payload.parent_session_id) ?? tabState.activeId;
    const result = openAttachedChildTab(tabState, {
      sessionId: payload.id,
      parentSessionId: payload.parent_session_id,
      launcher: payload.launcher,
      title: payload.title,
      name: payload.name ?? null,
      checkout,
      startDir: startDir && startDir !== "." ? startDir : null,
      focus: false,
    });
    if (!result.id) {
      sessionError = capacityTitleFor("shell");
      return;
    }
    focusTabStrip = false;
    showShell();
    const parentGroup = parentTabId ? findGroupForPane(splitGroups, parentTabId) : null;
    const parentTree = parentGroup?.tree ?? null;
    if (payload.split && parentTabId && parentTabId !== result.id && !hasPane(parentTree, result.id)) {
      const nextTree = planChildSplit(
        parentTree,
        parentTabId,
        result.id,
        panesContainerEl?.clientWidth ?? 1200,
        panesContainerEl?.clientHeight ?? 700,
      );
      if (nextTree) {
        if (zoomedPaneId && zoomedPaneId !== parentTabId) zoomedPaneId = null;
        upsertGroupForAnchor(parentTabId, nextTree, result.state, result.state.activeId);
        return;
      }
    }
    tabState = result.state;
  }

  /**
   * Tells the backend, per shown session, the grids its next split children
   * will be shown at (`nextSplitChildGrids`, in spawn order), so each child is
   * spawned at its own and adopting it resizes nothing. Sent only when it
   * changes or the backend has spent an entry on a child; a session that would
   * not split its child, or is not shown, is told "none" once.
   */
  /** The width a classic vertical scrollbar takes from a scrolling area (0 where scrollbars overlay), measured once. */
  let measuredScrollbarWidth: number | null = null;
  function classicScrollbarWidth(): number {
    if (measuredScrollbarWidth !== null) return measuredScrollbarWidth;
    const probe = document.createElement("div");
    probe.style.cssText = "position:absolute;visibility:hidden;width:100px;height:100px;overflow:scroll";
    document.body.append(probe);
    measuredScrollbarWidth = probe.offsetWidth - probe.clientWidth;
    probe.remove();
    return measuredScrollbarWidth;
  }
  /** What each session was last told, as a key. An entry is the backend's answer "known": a refused or failed report leaves none. */
  const reportedSplitGrids = new Map<string, string>();
  /** The `split_grid_seq`s the child events have told this view for each parent: which of the backend's unseen children its layout holds. */
  const splitSeqBook = new SplitSeqBook();
  /** The key the backend refused as unknown, per session: the same key is not sent again until the retry, a child event or a changed layout. */
  const refusedSplitGrids = new Map<string, string>();
  /** Sessions whose refused report has had its one timed retry. */
  const retriedSplitGrids = new Set<string>();
  /** The wait before that retry: the registry may adopt the session a moment after the view knows it. */
  const SPLIT_GRID_RETRY_MS = 1000;
  let splitGridTimer: ReturnType<typeof setTimeout> | null = null;
  let splitGridRetryTimer: ReturnType<typeof setTimeout> | null = null;
  function reportSplitChildGrids() {
    splitGridTimer = null;
    const canvas = panesContainerEl;
    const live = new Set<string>();
    for (const tab of tabState.tabs) {
      const instance = sessions[tab.id];
      const backendId = instance?.backendSessionId?.();
      // An exited tab keeps its strip slot but the registry drops its record, so it would only ever be refused.
      if (tabStatuses[tab.id] === "exited") continue;
      if (!instance || !backendId) continue;
      live.add(backendId);
      const shown = canvas !== null && hasRenderedBox(canvas) && visibleIds.includes(tab.id);
      const grids = shown
        ? nextSplitChildGrids({
            parentTree: splitRoot && hasPane(splitRoot, tab.id) ? splitRoot : null,
            parentPaneId: tab.id,
            canvas: { width: canvas.clientWidth, height: canvas.clientHeight },
            areaHeight: canvas.parentElement?.clientHeight ?? canvas.clientHeight,
            scrollbarWidth: classicScrollbarWidth(),
            metrics: instance.fitMetrics?.() ?? null,
            zoomed: zoomedPaneId === tab.id,
          })
        : [];
      const key = grids.map((grid) => `${grid.rows}x${grid.cols}`).join(",");
      if ((reportedSplitGrids.get(backendId) ?? "") === key) continue;
      if (refusedSplitGrids.get(backendId) === key) continue;
      const { seenSeq, seenSeqs } = splitSeqBook.report(backendId);
      reportedSplitGrids.set(backendId, key);
      refusedSplitGrids.delete(backendId);
      // A report counts as delivered only once the backend says it knows the session, and only while it is still the latest.
      const undelivered = () => {
        if (reportedSplitGrids.get(backendId) === key) reportedSplitGrids.delete(backendId);
      };
      try {
        void Promise.resolve(invoke("cmd_terminal_set_split_child_grid", { sessionId: backendId, grids, seenSeq, seenSeqs })).then(
          (known) => {
            if (known !== false) {
              retriedSplitGrids.delete(backendId);
              return;
            }
            // The registry does not know the session (yet): the same key is not sent again by the next layout
            // event, only by one timed retry, a child event, or a layout that changes the key.
            if (reportedSplitGrids.get(backendId) === key) refusedSplitGrids.set(backendId, key);
            undelivered();
            retrySplitGridReport(backendId);
          },
          undelivered,
        );
      } catch {
        undelivered();
      }
    }
    // A session that has ended or left the strip takes its records with it.
    for (const map of [reportedSplitGrids, refusedSplitGrids]) {
      for (const id of [...map.keys()]) if (!live.has(id)) map.delete(id);
    }
    for (const id of [...retriedSplitGrids]) if (!live.has(id)) retriedSplitGrids.delete(id);
    splitSeqBook.prune(live);
  }
  function scheduleSplitGridReport() {
    if (splitGridTimer !== null) return;
    splitGridTimer = setTimeout(reportSplitChildGrids, 80);
  }
  /** One more report after a refusal, never a loop: a second refusal waits for a child event or a changed layout. */
  function retrySplitGridReport(backendId: string) {
    if (retriedSplitGrids.has(backendId)) return;
    retriedSplitGrids.add(backendId);
    if (splitGridRetryTimer !== null) return;
    splitGridRetryTimer = setTimeout(() => {
      splitGridRetryTimer = null;
      refusedSplitGrids.clear();
      scheduleSplitGridReport();
    }, SPLIT_GRID_RETRY_MS);
  }
  onDestroy(() => {
    if (splitGridTimer !== null) clearTimeout(splitGridTimer);
    if (splitGridRetryTimer !== null) clearTimeout(splitGridRetryTimer);
    splitGridTimer = null;
    splitGridRetryTimer = null;
  });
  // The layout (a pane added or removed, a sash dragged, a zoom) and the area it is laid out in.
  $effect(() => {
    void splitGroups;
    void activeId;
    void zoomedPaneId;
    void visibleIds;
    void tabState.tabs.length;
    void visible;
    untrack(scheduleSplitGridReport);
  });
  $effect(() => {
    const canvas = panesContainerEl;
    const viewport = panesViewportEl ?? canvas?.parentElement ?? null;
    if (viewport) {
      const initialHeight = Math.max(0, Math.round(viewport.clientHeight));
      untrack(() => {
        if (initialHeight !== panesViewportHeight) panesViewportHeight = initialHeight;
      });
    }
    if (!canvas || typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver((entries) => {
      if (viewport) {
        for (const entry of entries) {
          if (entry.target === viewport) {
            const nextHeight = Math.max(0, Math.round(entry.contentRect.height));
            untrack(() => {
              if (nextHeight !== panesViewportHeight) panesViewportHeight = nextHeight;
            });
          }
        }
      }
      scheduleSplitGridReport();
    });
    observer.observe(canvas);
    if (viewport) observer.observe(viewport);
    return () => observer.disconnect();
  });

  function handleChildClosed(payload: TerminalChildClosedPayload) {
    if (!repoPath || !sameRepo(payload.repo_path, repoPath, pathOpts)) return;
    const childTabId = tabIdForBackendSession(payload.id);
    if (!childTabId) return;
    if (tabState.tabs.some((tab) => tab.id === childTabId)) {
      dropTab(childTabId);
    }
  }

  async function stopActiveChildren() {
    const { closable: targets, spared } = partitionByProtection([...activeChildTabs], (child) => isTabProtected(child.id));
    protectionNotice = sparedNotice(spared.map((child) => tabLabel(child)), "Stop children");
    if (targets.length === 0) return;
    // Stopping ends whatever each child is doing and cannot be undone, so it
    // is asked first, naming what will stop (as closing a running agent's tab does).
    if (!(await askConfirm({ ...stopChildrenQuestion(targets.map((child) => tabLabel(child))), confirmLabel: "Stop", destructive: true }))) return;
    for (const child of targets) {
      try {
        await sessions[child.id]?.close("stop_children");
      } catch (error: unknown) {
        sessionError = describeError(error, "terminal");
        continue;
      }
      if (tabState.tabs.some((candidate) => candidate.id === child.id)) {
        dropTab(child.id);
      }
    }
  }

  /** Asks for a message and sends it to the agent in a split pane over the A2A bus. */
  async function messagePaneAgent(path: string, peerId: string, paneName: string) {
    const body = await askText({
      title: `Message ${paneName}`,
      message: `Sent to ${peerId} over the agent bus. It reaches the agent at its next turn or tool call; nothing is typed into its pane.`,
      placeholder: "What should this agent know or do?",
      confirmLabel: "Send",
      validate: (value) => (value.trim() ? null : "Write a message first."),
    });
    if (!body?.trim()) return;
    try {
      await messageSplitAgent({ repoPath: path, peerId, body: body.trim() });
    } catch (error: unknown) {
      sessionError = describeError(error, "terminal");
    }
  }

  function handleAgentOpenFile(payload: TerminalOpenFileRequestPayload) {
    if (!repoPath || !sameRepo(payload.repo_path, repoPath, pathOpts)) return;
    const anchorId = tabIdForBackendSession(payload.caller_session_id) ?? tabState.activeId ?? undefined;
    showShell();
    const err = openFileSplitFor(payload.path, payload.line, payload.column, {
      focus: false,
      anchorId,
    });
    if (err) sessionError = err;
  }

  function handleAgentTouchedFile(payload: TerminalAgentTouchedFilePayload) {
    if (!repoPath) return;
    const sourceTabId = tabIdForBackendSession(payload.id);
    const sourceTab = sourceTabId ? tabState.tabs.find((t) => t.id === sourceTabId) : undefined;
    const matchesPanel =
      sameRepo(payload.repo_path, repoPath, pathOpts) ||
      Boolean(sourceTab?.checkout && sameRepo(payload.repo_path, sourceTab.checkout, pathOpts));
    if (!matchesPanel) return;

    // Always live-refresh any file pane already displaying this exact file on disk.
    if (!payload.artifact) {
      for (const tab of tabState.tabs) {
        if (
          tab.launcher === "file" &&
          tab.filePath === payload.path &&
          sameRepo(tab.checkout ?? repoPath, payload.repo_path, pathOpts)
        ) {
          filePanes[tab.id]?.reloadIfClean();
        }
      }
    }

    if (!followAgent) return;
    if (sourceTabId && sourceTabId !== tabState.activeId && !visibleIds.includes(sourceTabId)) {
      return;
    }

    // Follow drives one pane of its own (`terminal/followAgent.ts`). It used
    // to repoint whichever file pane was visible — the user's own — and, once
    // that was closed, open a fresh split for every edit.
    const decision = decideFollow(followTarget, tabState.tabs, followPaneFile);
    if (decision.kind === "stop") {
      stopFollowing();
      return;
    }

    if (payload.artifact) {
      if (sourceTabId) void followAgentArtifact(sourceTabId);
      return;
    }

    const checkout = sourceTab?.checkout;
    if (decision.kind === "retarget") {
      const paneId = decision.paneId;
      const pane = tabState.tabs.find((t) => t.id === paneId);
      if (
        pane &&
        (pane.filePath !== normalizePaneFilePath(payload.path) ||
          (pane.checkout || undefined) !== (checkout || undefined))
      ) {
        tabState = setTabFile(tabState, paneId, payload.path, 1, null, { checkout: checkout ?? "" });
      }
      adoptFollowPaneById(paneId);
      void tick().then(() => filePanes[paneId]?.reloadIfClean());
      return;
    }

    const before = new Set(tabState.tabs.map((tab) => tab.id));
    const err = openFileSplitFor(payload.path, 1, null, {
      focus: false,
      anchorId: sourceTabId ?? tabState.activeId ?? undefined,
      checkout,
      reuseSameFileOnly: true,
    });
    if (err) {
      sessionError = err;
      return;
    }
    const shown = fileTabFor(tabState, payload.path, checkout);
    if (!shown || shown.filePath !== normalizePaneFilePath(payload.path)) return;
    // Only a pane follow itself opened becomes follow's. One the user already
    // had on this file was reused for the reveal and stays theirs.
    if (!before.has(shown.id)) adoptFollowPaneById(shown.id);
    void tick().then(() => filePanes[shown.id]?.reloadIfClean());
  }

  /**
   * A plan artifact goes where the session's own opener puts it: follow's
   * pane (repointed) or a new split. Either way that pane is follow's now,
   * so closing it ends follow instead of the next plan edit reopening it.
   */
  async function followAgentArtifact(sourceTabId: string) {
    const before = new Set(tabState.tabs.map((tab) => tab.id));
    const owned = followTarget.paneId;
    await sessions[sourceTabId]?.openAgentArtifact();
    if (!followAgent) return;
    const added = tabState.tabs.find((tab) => !before.has(tab.id) && tab.launcher === "file");
    const pane = added?.id ?? owned ?? undefined;
    if (pane) adoptFollowPaneById(pane);
  }

  function handleFileDropOnPane(
    paneId: string,
    paths: string[],
    region: DropRegion,
    filesOnly = true,
  ): boolean {
    if (!repoPath || paths.length === 0) return false;
    const tab = tabState.tabs.find((candidate) => candidate.id === paneId);
    const paneRepo = tab?.checkout ?? repoPath;
    if (filesOnly && region !== "center" && paths.length === 1) {
      const rel = relativeToRepo(paths[0], paneRepo);
      if (rel && rel !== ".") {
        const direction: SplitDirection = region === "left" || region === "right" ? "row" : "col";
        const position: "before" | "after" = region === "left" || region === "top" ? "before" : "after";
        const err = openFileSplitFor(rel, 1, null, {
          focus: true,
          anchorId: paneId,
          checkout: tab?.checkout,
          direction,
          position,
        });
        if (err) sessionError = err;
        return true;
      }
    }

    if (!tab) return false;
    if (tab.launcher === "file") {
      const rel = filesOnly && paths.length === 1 ? relativeToRepo(paths[0], paneRepo) : null;
      if (rel && rel !== ".") {
        tabState = setTabFile(tabState, tab.id, rel, 1, null);
        selectTab(tab.id);
      } else {
        sendPathsToPreferredSession(paths);
      }
      return true;
    }
    if (tab.launcher === "browser") {
      sendPathsToPreferredSession(paths);
      return true;
    }
    const formatted = formatDroppedPathsForSession(paths, {
      launcher: tab.launcher,
      repoPath: paneRepo,
    });
    if (!formatted) return false;
    selectTab(tab.id);
    const inserted = sessions[tab.id]?.insertText(formatted, { focus: true }) ?? false;
    if (!inserted) {
      sessionError = "This terminal session is no longer running.";
    }
    return true;
  }

  function canEdgeSplitDrop(paths: readonly string[], paneId?: string): boolean {
    if (!repoPath || paths.length !== 1 || leafPaneIds(splitRoot).length >= MAX_SPLIT_PANES) {
      return false;
    }
    const paneTab = paneId ? tabState.tabs.find((candidate) => candidate.id === paneId) : undefined;
    const rel = relativeToRepo(paths[0], paneTab?.checkout ?? repoPath);
    return rel !== null && rel !== ".";
  }

  function paneDropZone(node: HTMLElement, initialPaneId: string) {
    let currentId = initialPaneId;
    let unregister = registerFor(currentId);

    function registerFor(id: string) {
      return terminalDropZones.register({
        id,
        getRect: () => node.getBoundingClientRect(),
        isVisible: () =>
          Boolean(
            visible &&
              mode === "shell" &&
              (splitIds ? splitIds.includes(id) : activeId === id),
          ),
        canSplitEdges: (paths) => canEdgeSplitDrop(paths, id),
        onHover: (region) => {
          if (region) {
            fileDropHint = { paneId: id, region };
          } else if (fileDropHint?.paneId === id) {
            fileDropHint = null;
          }
        },
        onDrop: (paths, region) => handleFileDropOnPane(id, paths, region),
      });
    }

    return {
      update(nextId: string) {
        if (nextId === currentId) return;
        unregister();
        currentId = nextId;
        unregister = registerFor(currentId);
      },
      destroy() {
        unregister();
      },
    };
  }

  function openFileTabFor(
    filePath?: string,
    line: number | null = null,
    column: number | null = null,
    options?: {
      focus?: boolean;
      checkout?: string;
      /** A double-click: keep the file in the pane it lands in. */
      keep?: boolean;
      /**
       * Whether a file pane already on screen, repointed at this file, becomes
       * the active pane. Defaults to `focus`; the terminal's own explorer passes
       * false so a click in it leaves the active pane where it was.
       */
      activateRepointed?: boolean;
    },
  ): string | undefined {
    if (!repoPath) return "Open a repository first";
    const shouldFocus = options?.focus ?? true;
    const activateRepointed = options?.activateRepointed ?? shouldFocus;
    const checkout = options?.checkout;
    // A kept pane keeps its file: the new one opens in a tab of its own.
    const visibleFile =
      tabState.tabs.find(
        (tab) =>
          tab.launcher === "file" &&
          !tab.snippet &&
          canRepointFileTab(tab, filePath) &&
          (splitRoot ? visibleIds.includes(tab.id) : tab.id === activeId) &&
          (tab.checkout || undefined) === (checkout?.trim() || undefined),
      ) ??
      tabState.tabs.find(
        (tab) =>
          tab.launcher === "file" &&
          !tab.snippet &&
          canRepointFileTab(tab, filePath) &&
          (splitRoot ? visibleIds.includes(tab.id) : tab.id === activeId),
      );
    if (visibleFile && filePath) {
      const updated = setTabFile(tabState, visibleFile.id, filePath, line, column, { checkout });
      tabState = activateRepointed ? activateTab(updated, visibleFile.id) : updated;
      if (options?.keep) keepFileShown(filePath, checkout, visibleFile.id);
      return undefined;
    }
    if (!canCreateKind("file") && !fileTabFor(tabState, filePath, checkout)) {
      return capacityTitleFor("file");
    }
    focusTabStrip = false;
    const opened = openFileTab(tabState, {
      filePath,
      checkout,
      line,
      column,
      reuseExisting: true,
      focus: shouldFocus,
    });
    if (!opened.id) return capacityTitleFor("file");
    if (shouldFocus && zoomedPaneId && zoomedPaneId !== opened.id) zoomedPaneId = null;
    tabState = opened.state;
    if (options?.keep && filePath) keepFileShown(filePath, checkout, opened.id);
    return undefined;
  }

  function toggleExplorerSidebar() {
    // The sidebar already shows this checkout's tree: go to it, never open a
    // second one here.
    if (sidebarOwnsTree) {
      requestSidebarExplorerFocus();
      return;
    }
    terminalExplorerSidebar.toggle();
    if (activeId) {
      // The pane stayed on screen and only its box changed: a layout change, as the pane beside it reports.
      void tick().then(() => revealTab(activeId, "observer"));
    }
  }

  function dockFileTabToSidebar(id: string) {
    const targetTab = tabState.tabs.find((candidate) => candidate.id === id);
    if (targetTab?.filePath) {
      selectedExplorerFile = targetTab.filePath;
    }
    terminalExplorerSidebar.setOpen(true);
    if (!targetTab || targetTab.launcher !== "file") return;
    if (!targetTab.filePath && !targetTab.snippet && tabState.tabs.length > 1) {
      void requestClose(id);
      return;
    }
    if (findGroupForPane(splitGroups, id)) {
      removePaneFromSplit(id);
    }
  }

  function focusFirstContextMenuItem(node: HTMLElement) {
    void tick().then(() => {
      node.querySelector<HTMLButtonElement>('button[role="menuitem"]:not(:disabled)')?.focus({ preventScroll: true });
    });
  }

  /** Keeps the file tab now showing `filePath` (a double-click). */
  function keepFileShown(filePath: string, checkout?: string, preferId?: string | null) {
    tabState = keepFileTabFor(tabState, filePath, checkout, preferId).state;
  }

  /**
   * A file chosen inside a file pane (its explorer, a diff row, a caller).
   * A preview pane moves to it; a kept pane keeps its file, and the chosen
   * one opens in a tab beside it, as a click in any other explorer does.
   */
  function selectInFilePane(tab: TerminalTab, filePath: string, line: number | null, column: number | null) {
    const current = tabState.tabs.find((candidate) => candidate.id === tab.id) ?? tab;
    const folderMode = Boolean(current.folderMode);
    if (canRepointFileTab(current, filePath)) {
      tabState = setTabFile(tabState, current.id, filePath, line, column, { folderMode });
      return;
    }
    if (!canCreateKind("file") && !fileTabFor(tabState, filePath, current.checkout, folderMode)) {
      sessionError = capacityTitleFor("file");
      return;
    }
    const opened = openFileTab(tabState, {
      filePath,
      checkout: current.checkout,
      folderMode,
      line,
      column,
      reuseExisting: true,
      focus: true,
    });
    if (!opened.id) {
      sessionError = capacityTitleFor("file");
      return;
    }
    if (zoomedPaneId && zoomedPaneId !== opened.id) zoomedPaneId = null;
    tabState = opened.state;
  }

  function openFromExplorerSidebar(
    filePath: string,
    line: number | null = null,
    column: number | null = null,
    keep = false,
  ) {
    if (!filePath || !repoPath) return;
    const mods = lastExplorerMod;
    lastExplorerMod = { altKey: false, metaOrCtrlKey: false };
    selectedExplorerFile = filePath;
    // The checkout the rail shows, which a moved tree pins (`railPin`).
    const checkout = railTabCheckout;
    // The click is inside the dock, so the terminal is the active surface: under
    // "auto" this explorer opens a split. A double-click (`keep`) follows where
    // its own clicks sent the file (`resolveFileOpen`).
    const now = Date.now();
    const action = resolveFileOpen({
      path: filePath,
      pin: keep,
      lastOpen: lastExplorerOpen,
      now,
      defaultTarget: explorerOpenTarget,
      terminalActive: true,
      altKey: mods.altKey,
      metaOrCtrlKey: mods.metaOrCtrlKey,
    });
    lastExplorerOpen = { path: filePath, action, at: now };

    if (action === "code" && onOpenInCodeView) {
      // Code owns its tabs: ask it to keep this one rather than preview it.
      if (keep) requestPin(repoPath, filePath);
      onOpenInCodeView(filePath, line);
      return;
    }
    if (action === "split") {
      const err = openFileSplitFor(filePath, line, column, {
        focus: false,
        checkout,
      });
      if (err) sessionError = err;
      else if (keep) keepFileShown(filePath, checkout);
      return;
    }
    // A Files tab, through the one owner every tab open uses: a file pane
    // already on screen is repointed rather than another opened, and a kept
    // pane keeps its file. The active pane stays where it was.
    const err = openFileTabFor(filePath, line, column, { focus: true, checkout, keep, activateRepointed: false });
    if (err) sessionError = err;
  }

  function startExplorerResize(event: PointerEvent) {
    if (event.button !== 0) return;
    event.preventDefault();
    event.stopPropagation();
    const handle = event.currentTarget as HTMLElement | null;
    const pointerId = event.pointerId;
    const startX = event.clientX;
    const startWidth = explorerSidebarWidth;
    handle?.setPointerCapture?.(pointerId);
    explorerResizing = true;

    const onMove = (moveEvent: PointerEvent) => {
      terminalExplorerSidebar.setWidthLive(startWidth + (moveEvent.clientX - startX));
    };

    const finish = () => {
      handle?.releasePointerCapture?.(pointerId);
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", finish);
      window.removeEventListener("pointercancel", finish);
      explorerResizing = false;
      terminalExplorerSidebar.setWidth(explorerSidebarWidth);
      if (activeId) void tick().then(() => revealTab(activeId, "drag-settle"));
    };

    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", finish);
    window.addEventListener("pointercancel", finish);
  }

  function handleExplorerSashKeydown(event: KeyboardEvent) {
    const step = event.shiftKey ? 32 : 16;
    if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
      event.preventDefault();
      event.stopPropagation();
      terminalExplorerSidebar.setWidth(
        clampExplorerSidebarWidth(explorerSidebarWidth + (event.key === "ArrowRight" ? step : -step)),
      );
    } else if (event.key === "Enter" || event.key === "Home") {
      event.preventDefault();
      event.stopPropagation();
      terminalExplorerSidebar.setWidth(TERMINAL_EXPLORER_WIDTH_DEFAULT);
    }
  }

  function replaceActiveSplitPaneWith(id: string) {
    if (!splitRoot || !activeGroup || hasPane(splitRoot, id)) return;
    const choice = chooseSplitReplacementSlot(splitRoot, activeId, pinnedTabIds);
    if (!choice || choice.mode === "blocked") {
      sessionError = "All split panes are pinned at the 8-pane limit — unpin or remove a pane first.";
      return;
    }
    const baseGroups = removePaneFromGroups(splitGroups, id);
    const refreshed = findGroupForPane(baseGroups, activeGroup.id === findGroupForPane(baseGroups, activeId)?.id ? activeId : leafPaneIds(activeGroup.tree)[0]);
    const targetTree = refreshed?.tree ?? splitRoot;
    const nextTree =
      choice.mode === "replace"
        ? replacePane(targetTree, choice.targetPaneId, id)
        : splitPane(targetTree, choice.anchorPaneId, id, "row", "after", 0.5);
    zoomedPaneId = null;
    applyGroupsAndCoLocate(
      upsertSplitGroup(baseGroups, nextTree, {
        groupId: refreshed?.id ?? activeGroup.id,
        name: refreshed?.name ?? activeGroup.name,
        activePaneId: id,
      }),
      activateTab(tabState, id),
    );
  }

  /** Every tab as a send candidate: liveness asked of the session itself, which is the truth at the moment of sending. */
  function recipientCandidates(): RecipientCandidate[] {
    return tabState.tabs.map((tab) => ({
      id: tab.id,
      launcher: tab.launcher,
      checkout: tab.checkout ?? repoPath ?? "",
      live: Boolean(sessions[tab.id]?.isLive()),
      visible: visibleIds.includes(tab.id),
    }));
  }

  /**
   * The session text goes to: the person's pick for this repository while it
   * lives, else one in `checkout` (the file's own), else any — the one rule in
   * `recipient.ts`, which the file viewers' Send label applies too.
   */
  function preferredRecipientSessionTab(checkout: string | null = null) {
    const picked = pickRecipient(recipientCandidates(), {
      checkout,
      stickyId: (repoPath ? $recipientChoice[repoPath] : null) ?? null,
    });
    return picked ? tabState.tabs.find((tab) => tab.id === picked.id) : undefined;
  }

  /** Live Claude Mavi threads eligible to receive structured element_context + PNG attachments. */
  function maviRecipientCandidates(): RecipientCandidate[] {
    const out: RecipientCandidate[] = [];
    for (const record of maviStore.records) {
      const summary = maviStore.summaryOf(record);
      if (!summary || summary.phase === "ended" || summary.backend !== "claude") continue;
      out.push({
        id: record.key,
        kind: "mavi",
        launcher: "mavi",
        checkout: record.target.kind === "local" ? record.target.root : "",
        live: true,
        visible: maviStore.viewing && maviStore.panes.some((pane) => pane.key === record.key),
        name: record.title,
      });
    }
    return out;
  }

  /**
   * Opens the new-thread form with the picked elements staged as attachments
   * (screenshot plus element_context), for the picker's "New Mavi thread"
   * target. Like a staged thread draft, nothing is submitted until the person
   * sends it.
   */
  function composeElementHandoffThread(payload: ElementHandoffPayload): string | undefined {
    const { drafts, warning } = buildElementHandoffDrafts(payload, { isSsh: false, root: repoPath ?? null });
    if (drafts.length === 0) {
      sessionError = warning ?? "There is nothing to attach to a new Mavi thread.";
      return sessionError;
    }
    const kept = drafts.slice(0, MAX_MAVI_ATTACHMENTS);
    const dropped = drafts.length - kept.length;
    const manifestPath = payload.editManifestPath?.replace(/[\r\n\x00-\x1f\x7f-\x9f]+/g, "").trim();
    const message = manifestPath
      ? [payload.note.trim(), `Staged edit manifest: ${manifestPath}`].filter(Boolean).join("\n")
      : payload.note.trim();
    composeMaviThread(message, { attachments: kept, ...(repoPath ? { repoPath } : {}) });
    const warnings: string[] = [];
    if (warning) warnings.push(warning);
    if (dropped > 0) warnings.push(`Attached up to ${MAX_MAVI_ATTACHMENTS} items (${dropped} skipped).`);
    if (warnings.length > 0) sessionError = warnings.join(" ");
    return warnings.length > 0 ? warnings.join(" ") : undefined;
  }

  /**
   * Routes a typed browser element handoff (or viewport snapshot) to the best
   * live Mavi thread or terminal agent tab. Never auto-submits a Mavi turn,
   * never writes a newline to a terminal PTY, and never falls back silently to
   * a raw shell tab.
   */
  function sendElementHandoff(payload: ElementHandoffPayload): string | undefined {
    const target = payload.target;
    if (target?.kind === "mavi_new") return composeElementHandoffThread(payload);

    let chosen: RecipientCandidate | null;
    if (target?.kind === "mavi_thread") {
      // The person picked this thread in the picker's target selector.
      chosen = maviRecipientCandidates().find((c) => c.id === target.key) ?? null;
      if (!chosen) {
        sessionError = "That Mavi thread is no longer available. Choose another target.";
        return sessionError;
      }
    } else {
      const candidates =
        target?.kind === "terminal"
          ? recipientCandidates()
          : [...maviRecipientCandidates(), ...recipientCandidates()];
      chosen = pickRecipient(candidates, {
        checkout: repoPath ?? null,
        stickyId: (repoPath ? $recipientChoice[repoPath] : null) ?? null,
        allowShell: false,
      });
      if (!chosen) {
        sessionError =
          target?.kind === "terminal"
            ? "No live terminal agent tab is open. Start Claude, Codex, Grok, or Antigravity, or choose a Mavi thread."
            : "Open a Mavi thread or terminal agent tab first to send inspected elements.";
        return sessionError;
      }
    }

    if (chosen.kind === "mavi" || chosen.launcher === "mavi") {
      const record = maviStore.record(chosen.id);
      if (!record) {
        sessionError = "That Mavi thread is no longer available.";
        return sessionError;
      }
      const isSsh = record.target.kind === "ssh";
      const targetRoot = record.target.kind === "local" ? record.target.root : null;
      const { drafts, warning } = buildElementHandoffDrafts(payload, { isSsh, root: targetRoot });
      if (drafts.length === 0) {
        sessionError = warning ?? "There is nothing to attach to that Mavi thread.";
        return sessionError;
      }
      // Mavi element context carries picks only; point the thread at the
      // staged-edit manifest so live-preview edits are not silently dropped.
      const manifestPath = payload.editManifestPath?.replace(/[\r\n\x00-\x1f\x7f-\x9f]+/g, "").trim();
      const maviNote = manifestPath
        ? [payload.note.trim(), `Staged edit manifest: ${manifestPath}`].filter(Boolean).join("\n")
        : payload.note;
      const { dropped } = maviStore.stageElementContext(record.key, drafts, maviNote);
      const warnings: string[] = [];
      if (warning) warnings.push(warning);
      if (dropped > 0) warnings.push(`Attached up to ${MAX_MAVI_ATTACHMENTS} items (${dropped} skipped).`);
      if (warnings.length > 0) sessionError = warnings.join(" ");
      showMaviThread(record.key);
      return warnings.length > 0 ? warnings.join(" ") : undefined;
    }

    const tab = tabState.tabs.find((t) => t.id === chosen.id);
    if (!tab) {
      sessionError = "That agent tab is no longer available.";
      return sessionError;
    }
    const prompt =
      payload.picks.length > 0
        ? formatRichElementPrompt(payload.imagePath, payload.picks, {
            note: payload.note,
            includeStyles: payload.includeStyles,
            includeAncestors: payload.includeAncestors,
            editManifestPath: payload.editManifestPath ?? null,
            stagedEdits: payload.stagedEdits ?? [],
          })
        : payload.imagePath
          ? `@${/\s/.test(payload.imagePath) ? `"${payload.imagePath}"` : payload.imagePath} `
          : "";
    if (!prompt) {
      sessionError = "There is nothing to send to the agent.";
      return sessionError;
    }
    selectTab(tab.id);
    const outcome = sessions[tab.id]?.insertChecked(prompt, { focus: true });
    const refusal = outcome === undefined ? "That session is not ready for input yet." : outcome;
    if (refusal !== null) sessionError = refusal;
    return refusal ?? undefined;
  }

  /**
   * Routes `@file#Lstart-Lend`, a composed code block or `@snapshot.png` to the
   * best live agent/shell session, unsubmitted. `checkout` is the checkout of
   * the file it is about. Returns why nothing was sent, or undefined; the same
   * reason is shown in the panel, and a caller outside it (the Code page)
   * reports it itself.
   */
  function sendReferenceToAgent(reference: string, checkout?: string): string | undefined {
    const preferred = preferredRecipientSessionTab(checkout ?? null);
    if (preferred) selectTab(preferred.id);
    // null is success; undefined is a tab whose session is not mounted.
    const outcome = preferred
      ? sessions[preferred.id]?.insertChecked(reference, { focus: true })
      : "Open an agent or shell session first to send a reference.";
    const refusal = outcome === undefined ? "That session is not ready for input yet." : outcome;
    if (refusal !== null) sessionError = refusal;
    return refusal ?? undefined;
  }

  /** Formats dropped/pasted paths for the actual recipient session (`@path` for agents, shell-escaped for shells). */
  function sendPathsToPreferredSession(paths: readonly string[]) {
    const preferred = preferredRecipientSessionTab();
    if (!preferred || preferred.launcher === "browser" || preferred.launcher === "file" || !repoPath) {
      sessionError = "Open an agent or shell session first to send a reference.";
      return;
    }
    const formatted = formatDroppedPathsForSession(paths, {
      launcher: preferred.launcher,
      repoPath: preferred.checkout ?? repoPath,
    });
    if (!formatted) return;
    selectTab(preferred.id);
    sessions[preferred.id]?.insertText(formatted, { focus: true });
  }

  let terminalFocused = $state(false);
  let tabMovesFocus = $state(false);
  // Terminal focus chords live in the unified keymapStore (Settings Keybindings).
  const focusShortcuts = $derived.by(() => {
    void $keymapStore;
    return terminalFocusShortcuts($hostPlatform.os, keymapStore.getOverrides($hostPlatform.os));
  });

  /** Moves keyboard focus out of the terminal to the active tab button (or dock resize separator) without closing the dock. */
  function exitTerminalFocus() {
    terminalFocused = false;
    const activeTabBtn =
      (activeId ? tabScroller?.querySelector<HTMLButtonElement>(`[id="terminal-tab-${activeId}"]`) : null) ??
      tabScroller?.querySelector<HTMLButtonElement>('[role="tab"]');
    if (activeTabBtn && activeTabBtn.getClientRects().length > 0) {
      activeTabBtn.focus({ preventScroll: true });
      return;
    }
    const separator = tabScroller?.closest("[data-terminal-dock]")?.querySelector<HTMLElement>('[role="separator"]') ??
      document.querySelector<HTMLElement>('[data-terminal-dock] [role="separator"]');
    separator?.focus({ preventScroll: true });
  }

  $effect(() => {
    const token = $terminalDockFocusRequest;
    if (!visible || mode !== "shell" || !activeId) return;
    if (!consumeTerminalDockFocus(token)) return;
    const id = activeId;
    void tick().then(() => {
      if (visible && mode === "shell" && activeId === id) {
        revealTab(id, "reveal", { focus: true });
      }
    });
  });

  /** Brings a tab's session forward: the terminal's grid, the browser's page, or the file viewer. */
  function revealTab(
    id: string,
    cause: ResizeCause = "reveal",
    options: { focus?: boolean; preserveFocus?: boolean } = {},
  ) {
    const session = sessions[id];
    if (session) session.reveal(cause, options);
    else (browsers[id] ?? filePanes[id])?.reveal();
  }

  /** Focuses a tab's session without refitting or bypassing an active layout hold. */
  function focusTab(id: string) {
    const session = sessions[id];
    if (session) session.focus();
    else (browsers[id] ?? filePanes[id])?.reveal();
  }

  /** Holds fits on every affected terminal session before a split layout mutation. */
  function holdSplitFits(paneIds: Iterable<string>) {
    for (const paneId of paneIds) sessions[paneId]?.holdFits("split");
  }

  /**
   * ⌥⇧⌘1–4 / Ctrl+Alt+Shift+1–4 switch dock sections. Checked from both the
   * panel's keydown and the xterm hook (`onChord`), so a chord typed with a
   * shell focused switches the section without the shell receiving the bytes.
   */
  function handleSectionChord(event: KeyboardEvent): boolean {
    if (!visible || event.defaultPrevented) return false;
    const target = dockSectionForChord(event, $hostPlatform.os);
    if (!target) return false;
    // The Explorer needs a checkout; without one the chord is not ours.
    if (target === "files" && !repoPath) return false;
    event.preventDefault();
    event.stopPropagation();
    setSection(target);
    return true;
  }

  function handleChord(event: KeyboardEvent): boolean {
    if (handleSectionChord(event)) return true;
    if (mode !== "shell") return false;
    if (!visible || event.defaultPrevented) return false;
    const splitAction = terminalSplitChord(event, $hostPlatform.os);
    if (splitAction) {
      event.preventDefault();
      event.stopPropagation();
      focusTabStrip = false;
      if (splitAction === "split-right") void splitActive("row");
      else if (splitAction === "split-down") void splitActive("col");
      else if (splitAction === "zoom-pane") toggleZoomPane();
      else if (splitAction === "unsplit") closeSplit();
      else if (splitAction === "focus-next-pane" || splitAction === "focus-prev-pane") {
        if (splitRoot) {
          if (zoomedPaneId) zoomedPaneId = null;
          const nextPane = cycleVisibleSplitPane(
            splitRoot,
            activeId,
            splitAction === "focus-next-pane" ? 1 : -1,
          );
          if (nextPane) {
            selectTab(nextPane);
            void tick().then(() => revealTab(nextPane, "reveal", { focus: true }));
          }
        }
      } else if (splitAction === "focus-next-group" || splitAction === "focus-prev-group") {
        const nextGroup = cycleSplitGroup(
          splitGroups,
          activeGroup?.id ?? null,
          splitAction === "focus-next-group" ? 1 : -1,
        );
        if (nextGroup) {
          zoomedPaneId = null;
          selectTab(nextGroup.targetPaneId);
          void tick().then(() => revealTab(nextGroup.targetPaneId, "reveal", { focus: true }));
        }
      } else if (splitAction.startsWith("focus-pane-")) {
        const slot = Number.parseInt(splitAction.slice("focus-pane-".length), 10);
        const targetPane = splitRoot && slot >= 1 ? allSplitLeafIds[slot - 1] : undefined;
        if (targetPane) {
          if (zoomedPaneId && zoomedPaneId !== targetPane) zoomedPaneId = null;
          selectTab(targetPane);
          void tick().then(() => revealTab(targetPane, "reveal", { focus: true }));
        }
      } else if (
        splitAction === "focus-left" ||
        splitAction === "focus-right" ||
        splitAction === "focus-up" ||
        splitAction === "focus-down"
      ) {
        if (zoomedPaneId) zoomedPaneId = null;
        const dir = splitAction.slice("focus-".length) as "left" | "right" | "up" | "down";
        const neighbor = activeId ? adjacentPane(splitRoot, activeId, dir) : null;
        if (neighbor) {
          selectTab(neighbor);
          void tick().then(() => revealTab(neighbor, "reveal", { focus: true }));
        }
      }
      return true;
    }
    const chord = terminalTabChord(event);
    if (!chord) return false;
    event.preventDefault();
    event.stopPropagation();
    focusTabStrip = false;
    if (chord === "new") void openBeside("shell");
    else if (chord === "close" && tabState.activeId) void requestClose(tabState.activeId);
    else if (chord === "next" || chord === "prev") {
      const next = cycleTab(tabState, chord === "next" ? 1 : -1).activeId;
      if (next) {
        selectTab(next);
        void tick().then(() => revealTab(next, "reveal", { focus: true }));
      }
    }
    return true;
  }

  function handlePanelKey(event: KeyboardEvent) {
    if (!visible || event.defaultPrevented) return;
    if (event.target instanceof HTMLElement && event.target.hasAttribute("data-inline-rename")) return;
    if (
      event.key === "Escape" &&
      !isImeComposition(event) &&
      (dockMenuOpen || tabOptions || sessionListOpen || sessionSearchOpen || launcherMenuOpen || tabContextMenu || splitContextMenu || groupContextMenu)
    ) {
      const sessionsWereOpen = sessionListOpen;
      closeChrome();
      event.preventDefault(); event.stopPropagation();
      if (sessionsWereOpen) restoreFocusTo(sessionListTrigger);
      else if (activeId) revealTab(activeId, "reveal", { focus: true });
      return;
    }
    if (handleSectionChord(event)) return;
    if (handleChord(event)) return;
    if (mode === "shell" && activeId) {
      (sessions[activeId] ?? filePanes[activeId])?.handleViewChord(event);
    }
  }

  async function handleTabKey(event: KeyboardEvent) {
    if (isImeComposition(event)) return;
    if (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")) {
      const opener = event.currentTarget instanceof HTMLElement ? event.currentTarget : null;
      const targetTabId =
        opener?.closest("[data-terminal-tab]")?.getAttribute("data-terminal-tab") ?? activeId;
      if (targetTabId) {
        openTabContextMenu(targetTabId, event, opener);
      }
      return;
    }
    if (event.ctrlKey || event.metaKey || event.altKey || event.shiftKey) return;
    const id = terminalTabDestination(tabState, event.key);
    if (!id) return;
    event.preventDefault();
    event.stopPropagation();
    selectTab(id, true);
    await tick();
    if (visible && mode === "shell" && activeId === id) {
      tabScroller?.querySelector<HTMLButtonElement>(`[id="terminal-tab-${id}"]`)?.focus();
    }
  }

  /**
   * A hidden xterm cannot lay out, so a tab that becomes active has to be told
   * to refit — its ResizeObserver only fires after the browser recomputes
   * layout, and the grid it would paint until then is the stale one.
   */
  // reveal() takes focus, so the effect below may re-run only when the tab
  // being shown changes, never for anything else. Three things used to re-run
  // it and pulled focus out of whatever the user had just opened (the
  // session-type menu's search box) back onto the prompt or the grid:
  //  - `visible` arrives inside the dock's props object, which is rebuilt on
  //    every repository-store emission with the same value, so the effect
  //    depended on the object rather than on the boolean. A derived value
  //    only propagates when it differs, so the effect reads it instead;
  //  - `unread` changes when ANOTHER tab prints its first line;
  //  - `sessions` changes whenever any tab mounts or unmounts.
  const revealedId = $derived(visible && mode === "shell" ? activeId : null);
  $effect(() => {
    const id = revealedId;
    if (!id) return;
    let preserveFocus = false;
    untrack(() => {
      preserveFocus = preserveFocusOnNextReveal;
      preserveFocusOnNextReveal = false;
      if (unread.has(id)) unread = new Set([...unread].filter((key) => key !== id));
    });
    paneRevealPending = true;
    void tick().then(() => {
      paneRevealPending = false;
      if (!visible || mode !== "shell" || activeId !== id) {
        settleExplorerFocus();
        return;
      }
      // Looked up once the tab has mounted, outside the effect's tracking.
      if (preserveFocus) revealTab(id, "reveal", { preserveFocus: true });
      else revealTab(id);
      if (focusTabStrip) tabScroller?.querySelector<HTMLButtonElement>(`[id="terminal-tab-${id}"]`)?.focus();
      // Opening the Explorer with the reveal: the rail, not the pane, ends with focus.
      settleExplorerFocus();
    });
  });

  // Any split sibling brought on screen (unzooming `zoomedPaneId`, splitting an
  // unread background tab into view) clears its unread marker without refocusing.
  $effect(() => {
    if (!visible || mode !== "shell") return;
    const shown = visibleIds;
    untrack(() => {
      if (unread.size === 0) return;
      let changed = false;
      for (const id of shown) {
        if (unread.has(id)) {
          changed = true;
          break;
        }
      }
      if (changed) {
        const shownSet = new Set(shown);
        unread = new Set([...unread].filter((key) => !shownSet.has(key)));
      }
    });
  });

  /**
   * The tab strip's width. Narrowing the dock (or the window) can push the
   * active tab past the strip's edge with nothing else changing, so the
   * reveal below listens to this too.
   */
  let tabStripWidth = $state(0);
  $effect(() => {
    const scroller = tabScroller;
    if (!scroller || typeof ResizeObserver === "undefined") return;
    return observeResize(scroller, ([entry]) => {
      tabStripWidth = Math.round(entry.contentRect.width);
    });
  });

  /** Clear room at a scrollable edge for the strip's ScrollCue button (20px plus its margin). */
  const TAB_STRIP_CUE_INSET_PX = 28;

  // OSC titles can widen a tab after it is selected. Keep its entire control
  // (including Close) visible without refocusing the shell on every title.
  $effect(() => {
    const activeScrollLabel = activeTab ? tabLabel(activeTab) : "";
    void activeScrollLabel;
    void tabStripWidth;
    if (!visible || mode !== "shell") return;
    const id = activeId;
    const scroller = tabScroller;
    void tick().then(() => {
      if (!visible || mode !== "shell" || activeId !== id) return;
      const node = scroller?.querySelector(`[data-terminal-tab="${id}"]`);
      if (scroller && node instanceof HTMLElement) {
        const strip = scroller.getBoundingClientRect();
        const tab = node.getBoundingClientRect();
        scroller.scrollLeft = scrollChildIntoHorizontalView(
          scroller,
          { offsetLeft: tab.left - strip.left + scroller.scrollLeft, offsetWidth: tab.width },
          TAB_STRIP_CUE_INSET_PX,
        );
      }
    });
  });

  async function splitActive(
    direction: SplitDirection = "row",
    position: "before" | "after" = "after",
  ) {
    const first = activeId;
    if (!first) return;
    zoomedPaneId = null;
    if (leafPaneIds(splitRoot).length >= MAX_SPLIT_PANES) return;
    // Only a loose tab of the chosen kind re-pairs (so 1× then Split restores
    // the pair); anything else is a new session. `splitPartner` names it in
    // the button's tooltip, so the user sees which before clicking.
    const second = splitPartner;
    if (!second) {
      await splitPaneWithNewKind(first, nextLauncher, direction, position);
      return;
    }
    focusTabStrip = false;
    const nextTree = splitPane(splitRoot, first, second, direction, position, 0.5);
    const owner = findGroupForPane(splitGroups, first);
    holdSplitFits(leafPaneIds(nextTree));
    applyGroupsAndCoLocate(
      upsertSplitGroup(splitGroups, nextTree, {
        groupId: owner?.id,
        name: owner?.name,
        activePaneId: first,
      }),
      activateTab(tabState, first),
    );
  }

  async function splitPaneWithNewKind(
    anchorPaneId: string,
    kind: TabKind,
    direction: SplitDirection = "row",
    position: "before" | "after" = "after",
    options?: { startDir?: string | null; initialCommand?: string | null },
  ): Promise<void> {
    if (!repoPath || !tabState.tabs.some((tab) => tab.id === anchorPaneId)) return;
    if (!canCreateKind(kind)) {
      sessionError = capacityTitleFor(kind);
      return;
    }
    const initialOwner = findGroupForPane(splitGroups, anchorPaneId);
    if (leafPaneIds(initialOwner?.tree ?? null).length >= MAX_SPLIT_PANES) return;

    const read =
      kind === "shell" && options?.startDir === undefined
        ? await sessions[anchorPaneId]?.readContext()
        : undefined;
    if (!repoPath || !tabState.tabs.some((tab) => tab.id === anchorPaneId)) return;
    if (!canCreateKind(kind)) {
      sessionError = capacityTitleFor(kind);
      return;
    }
    const owner = findGroupForPane(splitGroups, anchorPaneId);
    const baseTree = owner?.tree ?? null;
    if (leafPaneIds(baseTree).length >= MAX_SPLIT_PANES) return;

    const anchorTab = tabState.tabs.find((tab) => tab.id === anchorPaneId);
    const dir =
      kind === "shell"
        ? (options?.startDir ?? startDirFrom(read ?? CONTEXT_UNKNOWN))
        : null;
    focusTabStrip = false;
    zoomedPaneId = null;

    let nextState = tabState;
    let createdId: string | null = null;
    if (kind === "file") {
      const opened = openFileTab(nextState, {
        checkout: anchorTab?.checkout,
        reuseExisting: false,
        focus: false,
      });
      if (!opened.id) {
        sessionError = capacityTitleFor("file");
        return;
      }
      nextState = opened.state;
      createdId = opened.id;
    } else if (kind === "browser") {
      const opened = openBrowserTab(nextState, undefined);
      if (!opened.id) {
        sessionError = capacityTitleFor("browser");
        return;
      }
      nextState = opened.state;
      createdId = opened.id;
    } else if (anchorTab?.checkout) {
      const opened = openCheckoutTab(nextState, kind, {
        checkout: anchorTab.checkout,
        startDir: dir,
      });
      if (!opened.id) {
        sessionError = capacityTitleFor(kind);
        return;
      }
      nextState = opened.state;
      createdId = opened.id;
    } else {
      const created = openTab(nextState, kind);
      const added = created.tabs.find((tab) => !nextState.tabs.includes(tab));
      if (!added) {
        sessionError = capacityTitleFor(kind);
        return;
      }
      nextState = dir ? setTabStartDir(created, added.id, dir) : created;
      createdId = added.id;
    }

    if (!createdId || createdId === anchorPaneId) return;
    if (kind === "shell" && options?.initialCommand) {
      nextState = setTabInitialCommand(nextState, createdId, options.initialCommand);
    }
    const nextTree = splitPane(baseTree, anchorPaneId, createdId, direction, position, 0.5);
    holdSplitFits(leafPaneIds(nextTree));
    applyGroupsAndCoLocate(
      upsertSplitGroup(splitGroups, nextTree, {
        groupId: owner?.id,
        name: owner?.name,
        activePaneId: createdId,
      }),
      activateTab(nextState, createdId),
    );
  }

  async function runCommandInNewSplitShell(
    anchorTabId: string,
    command: string,
    startDir?: string | null,
  ): Promise<void> {
    const cleaned = command.trim();
    if (!cleaned || !repoPath) return;
    if (!canCreateKind("shell")) {
      sessionError = capacityTitleFor("shell");
      return;
    }
    const owner = findGroupForPane(splitGroups, anchorTabId);
    if (
      tabState.tabs.some((tab) => tab.id === anchorTabId) &&
      leafPaneIds(owner?.tree ?? null).length < MAX_SPLIT_PANES
    ) {
      await splitPaneWithNewKind(anchorTabId, "shell", "row", "after", {
        startDir,
        initialCommand: cleaned,
      });
      return;
    }
    const anchorTab = tabState.tabs.find((tab) => tab.id === anchorTabId);
    let createdId: string | null = null;
    if (anchorTab?.checkout) {
      const opened = openCheckoutTab(tabState, "shell", {
        checkout: anchorTab.checkout,
        startDir: startDir ?? undefined,
      });
      if (!opened.id) {
        sessionError = capacityTitleFor("shell");
        return;
      }
      tabState = opened.state;
      createdId = opened.id;
    } else {
      createdId = newTab("shell");
      if (!createdId) {
        sessionError = capacityTitleFor("shell");
        return;
      }
      if (startDir) tabState = setTabStartDir(tabState, createdId, startDir);
    }
    tabState = setTabInitialCommand(tabState, createdId, cleaned);
  }

  function flipGroupOrientation(groupId: string, targetPaneId?: string | null) {
    const group = splitGroups.find((candidate) => candidate.id === groupId);
    if (!group) return;
    const nextTree = flipSplitOrientation(group.tree, targetPaneId);
    if (!nextTree || nextTree === group.tree || nextTree.kind !== "branch") return;
    if (zoomedPaneId && hasPane(group.tree, zoomedPaneId)) zoomedPaneId = null;
    applyGroupsAndCoLocate(
      upsertSplitGroup(splitGroups, nextTree, {
        groupId: group.id,
        name: group.name,
        activePaneId: group.activePaneId,
      }),
    );
  }

  function swapPaneInGroup(groupId: string, paneId?: string | null) {
    const group = splitGroups.find((candidate) => candidate.id === groupId);
    if (!group) return;
    const anchor =
      paneId && hasPane(group.tree, paneId)
        ? paneId
        : (group.activePaneId ?? leafPaneIds(group.tree)[0]);
    if (!anchor) return;
    const nextTree = swapWithAdjacentSplitPane(group.tree, anchor);
    if (!nextTree || nextTree === group.tree || nextTree.kind !== "branch") return;
    if (zoomedPaneId && hasPane(group.tree, zoomedPaneId)) zoomedPaneId = null;
    applyGroupsAndCoLocate(
      upsertSplitGroup(splitGroups, nextTree, {
        groupId: group.id,
        name: group.name,
        activePaneId: group.activePaneId,
      }),
    );
  }

  function equalizeGroupSplits(groupId: string) {
    const group = splitGroups.find((candidate) => candidate.id === groupId);
    if (!group) return;
    const nextTree = equalizeSplits(group.tree);
    if (!nextTree || nextTree === group.tree || nextTree.kind !== "branch") return;
    if (zoomedPaneId && hasPane(group.tree, zoomedPaneId)) zoomedPaneId = null;
    applyGroupsAndCoLocate(
      upsertSplitGroup(splitGroups, nextTree, {
        groupId: group.id,
        name: group.name,
        activePaneId: group.activePaneId,
      }),
    );
  }

  function ungroupAllPairs() {
    zoomedPaneId = null;
    inlineRenameGroupId = null;
    applyGroupsAndCoLocate([]);
  }

  function setGroupPinned(groupId: string, pinned: boolean) {
    const group = splitGroups.find((candidate) => candidate.id === groupId);
    if (!group) return;
    let nextState = tabState;
    for (const leafId of leafPaneIds(group.tree)) {
      nextState = toggleTabPinned(nextState, leafId, pinned);
    }
    tabState = nextState;
  }

  function moveGroupInStrip(groupId: string, step: -1 | 1) {
    const moved = moveSplitGroupByStep(tabState.tabs, splitGroups, groupId, step);
    if (moved.tabs !== tabState.tabs) {
      tabState = { ...tabState, tabs: moved.tabs };
    }
    if (moved.groups !== splitGroups) {
      splitGroups = moved.groups;
    }
  }

  async function closeTabsBatch(allIds: readonly string[]) {
    // Decided before anything is asked or closed: protected tabs are left
    // running and named, so a batch never asks about a session it will not close.
    const { closable: ids, spared } = partitionByProtection(allIds, isTabProtected);
    protectionNotice = sparedNotice(
      spared.map((id) => labelOfTabId(id)),
      "batch close",
    );
    for (const id of ids) {
      if (!tabState.tabs.some((candidate) => candidate.id === id)) continue;
      const outcome = await requestClose(id, "batch_close");
      // A declined question or a failed close stops the batch; a protected
      // session being spared does not.
      if (outcome !== "spared" && tabState.tabs.some((candidate) => candidate.id === id)) break;
    }
  }

  async function closeOtherTabs(keepId: string) {
    const ids = orderedStripTabs
      .filter((tab) => tab.id !== keepId && !tab.pinned)
      .map((tab) => tab.id);
    await closeTabsBatch(ids);
  }

  async function closeTabsToRight(anchorId: string) {
    const anchorIdx = orderedStripTabs.findIndex((tab) => tab.id === anchorId);
    if (anchorIdx < 0) return;
    const ids = orderedStripTabs
      .slice(anchorIdx + 1)
      .filter((tab) => !tab.pinned)
      .map((tab) => tab.id);
    await closeTabsBatch(ids);
  }

  async function closeEndedTabs() {
    const ids = orderedStripTabs
      .filter((tab) => tabStatuses[tab.id] === "exited")
      .map((tab) => tab.id);
    await closeTabsBatch(ids);
  }

  async function closePairTabs(groupId: string) {
    const group = splitGroups.find((candidate) => candidate.id === groupId);
    if (!group) return;
    await closeTabsBatch(leafPaneIds(group.tree));
  }

  function closeSplit() {
    if (!activeGroup) return;
    holdSplitFits(leafPaneIds(activeGroup.tree));
    zoomedPaneId = null;
    ungroupPair(activeGroup.id);
  }

  function activateSplitGroup(groupId: string) {
    const group = splitGroups.find((candidate) => candidate.id === groupId);
    if (!group) return;
    const attention = groupAttentions[group.id];
    const targetId =
      attention?.urgentPaneId ??
      (group.activePaneId && hasPane(group.tree, group.activePaneId)
        ? group.activePaneId
        : leafPaneIds(group.tree)[0]);
    if (!targetId) return;
    showShell();
    zoomedPaneId = null;
    selectTab(targetId);
    void tick().then(() => revealTab(targetId, "reveal", { focus: true }));
  }

  function revealHiddenSplitUrgent() {
    const urgentId = hiddenSplitSummary.urgentPaneId;
    zoomedPaneId = null;
    if (urgentId && tabState.tabs.some((tab) => tab.id === urgentId)) {
      selectTab(urgentId);
      void tick().then(() => revealTab(urgentId, "reveal", { focus: true }));
    } else if (activeId) {
      void tick().then(() => revealTab(activeId, "reveal", { focus: true }));
    }
  }

  function startInlineRename(id: string, surface: "tab" | "pane") {
    const target = tabState.tabs.find((tab) => tab.id === id);
    if (!target) return;
    inlineRenameGroupId = null;
    inlineRenameTabId = id;
    inlineRenameSurface = surface;
    inlineRenameDraft = target.userNamed ? (target.name ?? "") : tabLabel(target);
    void tick().then(() => {
      inlineRenameInput?.focus();
      inlineRenameInput?.select();
    });
  }

  function startGroupInlineRename(groupId: string) {
    const idx = splitGroups.findIndex((candidate) => candidate.id === groupId);
    if (idx < 0) return;
    inlineRenameTabId = null;
    inlineRenameSurface = null;
    inlineRenameGroupId = groupId;
    inlineRenameGroupDraft = splitGroupDisplayLabel(splitGroups[idx], idx, splitGroups.length);
    void tick().then(() => {
      inlineRenameGroupInput?.focus();
      inlineRenameGroupInput?.select();
    });
  }

  function commitGroupInlineRename(groupId: string, restoreFocus = false) {
    if (inlineRenameGroupId !== groupId) return;
    const draft = inlineRenameGroupDraft;
    inlineRenameGroupId = null;
    splitGroups = renameSplitGroup(splitGroups, groupId, draft);
    if (restoreFocus) {
      void tick().then(() => {
        tabScroller?.querySelector<HTMLButtonElement>(`[id="terminal-pair-badge-${groupId}"]`)?.focus();
      });
    }
  }

  function cancelGroupInlineRename(restoreFocus = false) {
    const groupId = inlineRenameGroupId;
    inlineRenameGroupId = null;
    if (restoreFocus && groupId) {
      void tick().then(() => {
        tabScroller?.querySelector<HTMLButtonElement>(`[id="terminal-pair-badge-${groupId}"]`)?.focus();
      });
    }
  }

  function restoreFocusAfterInlineRename(id: string | null, surface: "tab" | "pane" | null) {
    if (!id || !surface) return;
    void tick().then(() => {
      if (surface === "tab") {
        tabScroller?.querySelector<HTMLButtonElement>(`[id="terminal-tab-${id}"]`)?.focus();
      } else {
        revealTab(id, "reveal", { focus: true });
      }
    });
  }

  function commitInlineRename(id: string, restoreFocus = false) {
    if (inlineRenameTabId !== id) return;
    const draft = inlineRenameDraft;
    const surface = inlineRenameSurface;
    inlineRenameTabId = null;
    inlineRenameSurface = null;
    tabState = renameTab(tabState, id, draft);
    if (restoreFocus) restoreFocusAfterInlineRename(id, surface);
  }

  function cancelInlineRename(restoreFocus = false) {
    const id = inlineRenameTabId;
    const surface = inlineRenameSurface;
    inlineRenameTabId = null;
    inlineRenameSurface = null;
    if (restoreFocus) restoreFocusAfterInlineRename(id, surface);
  }

  async function toggleSplit() {
    if (splitRoot) {
      closeSplit();
      return;
    }
    await splitActive("row");
  }

  function toggleZoomPane() {
    if (!splitRoot || !activeId || !hasPane(splitRoot, activeId)) return;
    zoomedPaneId = zoomedPaneId === activeId ? null : activeId;
    if (zoomedPaneId) {
      void tick().then(() => {
        if (activeId) revealTab(activeId, "zoom");
      });
    } else {
      void tick().then(() => {
        if (activeId) focusTab(activeId);
      });
    }
  }

  function zoomSplitPane(id: string) {
    if (!splitRoot || !hasPane(splitRoot, id)) return;
    if (activeId !== id) selectTab(id);
    zoomedPaneId = zoomedPaneId === id ? null : id;
    if (zoomedPaneId) {
      void tick().then(() => {
        revealTab(id, "zoom");
      });
    } else {
      void tick().then(() => {
        focusTab(id);
      });
    }
  }

  function removePaneFromSplit(id: string) {
    const ownerGroup = findGroupForPane(splitGroups, id);
    if (!ownerGroup) return;
    const remainingIds = leafPaneIds(ownerGroup.tree).filter((leafId) => leafId !== id);
    holdSplitFits(leafPaneIds(ownerGroup.tree));
    if (zoomedPaneId === id || remainingIds.length < 2) zoomedPaneId = null;
    applyGroupsAndCoLocate(removePaneFromGroups(splitGroups, id));
    if (activeId === id && remainingIds.length > 0) {
      selectTab(remainingIds[0]);
    }
  }

  function startSashDrag(event: PointerEvent, sash: SashDescriptor) {
    if (event.button !== 0 || !panesContainerEl) return;
    const startRect = panesContainerEl.getBoundingClientRect();
    if (startRect.width <= 0 || startRect.height <= 0) return;
    event.preventDefault();
    event.stopPropagation();
    const handle = event.currentTarget as HTMLElement | null;
    const pointerId = event.pointerId;
    try {
      handle?.setPointerCapture?.(pointerId);
    } catch {
      // The pointer is already gone (a touch that ended, a synthetic event): the drag
      // follows window-level moves without capture, and release ends it.
    }
    sashDragging = true;

    // Snapshot the rendered parent branch box once on pointerdown: vertical canvas
    // height is decoupled from split ratios, so pointer coordinates map directly
    // onto the branch box without forced layout reads on every frame.
    const branchLeft = startRect.left + sash.parentBox.left * startRect.width;
    const branchWidth = sash.parentBox.width * startRect.width;
    const branchTop = startRect.top + sash.parentBox.top * startRect.height;
    const branchHeight = sash.parentBox.height * startRect.height;

    const moves = createMoveCoalescer<{ clientX: number; clientY: number }>((moveEvent) => {
      if (!splitRoot) return;
      if (sash.direction === "row") {
        const localRatio = branchWidth > 0 ? (moveEvent.clientX - branchLeft) / branchWidth : 0.5;
        setActiveSplitTree(resizeBranch(splitRoot, sash.branchId, localRatio));
      } else {
        const localRatio = branchHeight > 0 ? (moveEvent.clientY - branchTop) / branchHeight : 0.5;
        setActiveSplitTree(resizeBranch(splitRoot, sash.branchId, localRatio));
      }
    });
    const onMove = (moveEvent: PointerEvent) => moves.push({ clientX: moveEvent.clientX, clientY: moveEvent.clientY });

    const finish = () => {
      moves.flush();
      try {
        handle?.releasePointerCapture?.(pointerId);
      } catch {
        // Capture was never taken, or is already released.
      }
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", finish);
      window.removeEventListener("pointercancel", finish);
      sashDragging = false;
    };

    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", finish);
    window.addEventListener("pointercancel", finish);
  }

  function handleSashKeydown(event: KeyboardEvent, sash: SashDescriptor) {
    if (!splitRoot) return;
    const step = event.shiftKey ? 0.1 : 0.05;
    if (sash.direction === "row" && (event.key === "ArrowLeft" || event.key === "ArrowRight")) {
      event.preventDefault();
      event.stopPropagation();
      setActiveSplitTree(resizeBranch(splitRoot, sash.branchId, sash.ratio + (event.key === "ArrowRight" ? step : -step)));
    } else if (sash.direction === "col" && (event.key === "ArrowUp" || event.key === "ArrowDown")) {
      event.preventDefault();
      event.stopPropagation();
      setActiveSplitTree(resizeBranch(splitRoot, sash.branchId, sash.ratio + (event.key === "ArrowDown" ? step : -step)));
    } else if (event.key === "Enter" || event.key === "Home") {
      event.preventDefault();
      event.stopPropagation();
      setActiveSplitTree(equalizeSplits(splitRoot, sash.branchId));
    }
  }

  function resolveTabDropZone(event: DragEvent, paneId: string): TabDropZone | null {
    const el = event.currentTarget;
    if (!(el instanceof HTMLElement)) return null;
    return computeTabDropHint(el.getBoundingClientRect(), event.clientX, event.clientY, paneId);
  }

  function paneBoxStyle(id: string): string {
    const box = splitLayout.panes[id];
    if (!box) return "left: 0%; top: 0%; width: 100%; height: 100%;";
    return `left: ${(box.left * 100).toFixed(4)}%; top: ${(box.top * 100).toFixed(4)}%; width: ${(box.width * 100).toFixed(4)}%; height: ${(box.height * 100).toFixed(4)}%;`;
  }

  function showTabOptions() {
    const current = tabState.tabs.find((tab) => tab.id === activeId);
    renameValue = current?.userNamed ? (current.name ?? "") : "";
    const next = !tabOptions;
    closeChrome();
    tabOptions = next;
  }

  function saveTabName(event: SubmitEvent) {
    event.preventDefault();
    if (activeId) tabState = renameTab(tabState, activeId, renameValue);
    tabOptions = false;
  }

  function openSnippetSplitFor(title: string, content: string): string | undefined {
    if (!repoPath) return "Open a repository first";
    const anchorId = tabState.activeId;
    const anchorGroup = anchorId ? findGroupForPane(splitGroups, anchorId) : null;
    const cleanTitle = title.trim() || "Command output";
    const groupSnippet = anchorGroup
      ? tabState.tabs.find(
          (tab) => tab.launcher === "file" && !tab.filePath && hasPane(anchorGroup.tree, tab.id),
        )
      : undefined;
    const ungroupedSnippet = !groupSnippet
      ? tabState.tabs.find(
          (tab) => tab.launcher === "file" && !tab.filePath && !groupedTabIds.has(tab.id),
        )
      : undefined;
    const reuseCandidate = groupSnippet ?? ungroupedSnippet;
    if (!reuseCandidate && !canCreateKind("file")) return capacityTitleFor("file");
    const result = reuseCandidate
      ? {
          state: {
            ...tabState,
            tabs: tabState.tabs.map((tab) =>
              tab.id === reuseCandidate.id
                ? {
                    ...tab,
                    filePath: undefined,
                    ...(tab.userNamed ? { userNamed: false, name: tab.launchName } : {}),
                    snippet: { title: cleanTitle.slice(0, 64), content: content.slice(0, 256 * 1024) },
                    revealLine: 1,
                    revealColumn: null,
                    revealSeq: (tab.revealSeq ?? 0) + 1,
                  }
                : tab,
            ),
          },
          id: reuseCandidate.id,
        }
      : openSnippetTab(tabState, { title, content, reuseExisting: false, focus: false });
    if (!result.id) return capacityTitleFor("file");
    focusTabStrip = false;
    const baseTree = anchorGroup?.tree ?? null;
    if (anchorId && result.id !== anchorId && !hasPane(baseTree, result.id)) {
      const splitTarget = baseTree
        ? (hasPane(baseTree, anchorId) ? anchorId : leafPaneIds(baseTree)[0])
        : anchorId;
      if (splitTarget && leafPaneIds(baseTree).length < MAX_SPLIT_PANES) {
        if (zoomedPaneId && zoomedPaneId !== result.id) zoomedPaneId = null;
        const nextTree = splitPane(baseTree, splitTarget, result.id, "row", "after", 0.5);
        upsertGroupForAnchor(anchorId, nextTree, result.state, result.state.activeId);
      } else if (baseTree && splitTarget) {
        const choice = chooseSplitReplacementSlot(baseTree, splitTarget, pinnedTabIds);
        if (choice?.mode === "replace") {
          if (zoomedPaneId && zoomedPaneId !== result.id) zoomedPaneId = null;
          const nextTree = replacePane(baseTree, choice.targetPaneId, result.id);
          upsertGroupForAnchor(anchorId, nextTree, result.state, result.state.activeId);
        } else {
          tabState = result.state;
          if (choice?.mode === "blocked") {
            sessionError = "Opened snippet tab in the background because all 8 split panes are pinned — unpin or remove a pane to show it.";
          }
        }
      } else {
        tabState = result.state;
      }
    } else {
      if (zoomedPaneId && zoomedPaneId !== result.id) zoomedPaneId = null;
      tabState = result.state;
    }
    return undefined;
  }

  function outputAction(event: Event) {
    if (!(event.currentTarget instanceof HTMLSelectElement) || !activeId) return;
    const session = sessions[activeId], action = event.currentTarget.value;
    event.currentTarget.value = "";
    if (action === "selection") void session?.copySelection();
    else if (action === "copy-md") {
      void Promise.resolve(session?.copyAsMarkdown()).then((copied) => {
        if (!copied) sessionError = "No terminal output available to copy as Markdown.";
      });
    } else if (action === "last-cmd") {
      void Promise.resolve(session?.copyLastCommand()).then((copied) => {
        if (!copied) sessionError = "No completed shell command recorded yet.";
      });
    } else if (action === "run-last-new-shell") {
      if (!session?.runSelectionOrLastCommandInNewShell()) {
        sessionError = "Select a command or run a shell command first.";
      }
    } else if (action === "copy") void session?.copyOutput();
    else if (action === "export") session?.exportOutput();
    else if (action === "last-copy") {
      void Promise.resolve(session?.copyLastCommandOutput()).then((copied) => {
        if (!copied) sessionError = "No completed command block output available yet.";
      });
    } else if (action === "last-split") {
      const block = session?.lastCommandOutput();
      if (!block || !block.output.trim()) {
        sessionError = "No completed command block output available yet.";
        return;
      }
      const err = openSnippetSplitFor("Last command output", block.output);
      if (err) sessionError = err;
    }
  }

  function trimExecutions() {
    const retained = retainExecutions(executions);
    discardedExecutions += executions.length - retained.length;
    executions = retained;
  }

  async function execute(rawCommand?: string, timeoutSecs = 600) {
    const textToRun = (rawCommand ?? commandInput).trim();
    if (!textToRun || running) return;

    if (!repoPath) {
      validationError = "No repository open.";
      return;
    }

    const tokenized = tokenizeCommand(textToRun);
    if (!tokenized.ok) {
      validationError = tokenized.error;
      return;
    }

    if (!boundedCommand(textToRun)) {
      validationError = "Console commands are limited to 64 KiB.";
      return;
    }
    validationError = null;

    // Update command history
    history = retainCommand(history, textToRun);
    commandInput = "";

    const entryId = `exec-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
    const entry: ExecutionEntry = {
      id: entryId,
      command: textToRun,
      timestamp: Date.now(),
      running: true,
    };

    executions = [...executions, entry];
    trimExecutions();
    running = true;

    try {
      const response = await invoke<TerminalRunResponse>("cmd_terminal_run", {
        repoPath,
        args: tokenized.argv,
        // Long enough for a cold install/build; the backend clamps to [1s, 30min].
        timeoutSecs,
      });

      executions = executions.map((e) =>
        e.id === entryId ? { ...e, running: false, result: response } : e,
      );

      harnessStore.recordAction({
        repoPath,
        kind: "terminal",
        label: textToRun,
        ok: !response.timed_out && response.exit_code === 0,
        verdict: response.policy ?? null,
      });
    } catch (err) {
      const errMessage = describeError(err, "terminal");
      executions = executions.map((e) =>
        e.id === entryId ? { ...e, running: false, error: errMessage } : e,
      );

      harnessStore.recordAction({
        repoPath,
        kind: "terminal",
        label: textToRun,
        ok: false,
      });
    } finally {
      running = false;
      trimExecutions();
    }
  }

  function openCommandInShell(command: string) {
    const cleaned = command.trim();
    if (!cleaned || !repoPath) return;
    if (!canCreateKind("shell")) {
      sessionError = capacityTitleFor("shell");
      return;
    }
    const createdId = newTab("shell");
    if (!createdId) {
      sessionError = capacityTitleFor("shell");
      return;
    }
    tabState = setTabInitialCommand(tabState, createdId, cleaned);
    showShell();
    void tick().then(() => revealTab(createdId, "reveal", { focus: true }));
  }

  function openConsoleSnippetSplit(title: string, content: string): boolean {
    const err = openSnippetSplitFor(title, content);
    if (err) {
      sessionError = err;
      return false;
    }
    showShell();
    return true;
  }

  function clearOutput() {
    executions = [];
    discardedExecutions = 0;
    validationError = null;
  }

  async function copyOutput(entry: ExecutionEntry) {
    let text = `$ ${entry.command}\n`;
    if (entry.result) {
      if (entry.result.stdout_tail) text += `${entry.result.stdout_tail}\n`;
      if (entry.result.stderr_tail) text += `${entry.result.stderr_tail}\n`;
    } else if (entry.error) {
      text += `Error: ${entry.error}\n`;
    }
    if (await copyText(text.trim())) {
      copiedId = entry.id;
      if (copiedResetTimer !== null) clearTimeout(copiedResetTimer);
      copiedResetTimer = setTimeout(() => {
        copiedResetTimer = null;
        if (copiedId === entry.id) copiedId = null;
      }, 1500);
    }
  }
</script>

<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<!-- Justified: keyboard events bubble from the region's interactive controls; the region itself is not a focus stop. -->
<div class="relative flex-1 flex flex-col bg-background h-full min-w-0 text-xs font-sans overflow-hidden" role="region" aria-label="Dock" onkeydown={handlePanelKey}>
  <DockHeader
    {section}
    onSection={setSection}
    explorerOpen={explorerShown}
    explorerDisabled={!repoPath}
    os={$hostPlatform.os}
    {agentAttention}
    {agentAttentionTone}
    {agentErrorCount}
    {agentFailed}
    {agentWaiting}
    {agentsRunning}
    nextAlert={nextAlertSummary}
    onNextAlert={jumpToNextAlert}
    {activeSessionListed}
    repoName={repoPath?.split(/[\\/]/).pop() ?? null}
    {repoPath}
    {contextTitle}
    checkoutLabel={checkoutInfo?.label.checkout ?? null}
    branch={checkoutInfo?.currentBranch ?? null}
    status={dockStatusSummary}
    {statusDetail}
    activeSession={activeTab && activeDisplay
      ? {
          launcher: activeTab.launcher,
          launcherLabel: launcherLabel(activeTab.launcher),
          primary: activeDisplay.primary,
          secondary: activeDisplay.secondary,
          fullTitle: activeDisplay.fullTitle,
          badge: oscStatusBadge(effectiveAgentStatuses[activeTab.id]),
        }
      : null}
    onReturnToShell={() => {
      setSection("shell");
      if (activeId) void tick().then(() => revealTab(activeId, "reveal", { focus: true }));
    }}
    findDisabled={!activeId || !repoPath || activeIsNonTerminal}
    onFind={() => activeId && sessions[activeId]?.openFind()}
    canClearScrollback={Boolean(activeId && repoPath && !activeIsNonTerminal)}
    onClearScrollback={() => activeId && sessions[activeId]?.clearScrollback()}
    canClearOutput={executions.length > 0}
    onClearOutput={clearOutput}
    sessionCountLabel={sessionCountLabel($terminalSessions.length, $terminalSessionLimit)}
    sessionsAtLimit={$terminalSessions.length >= $terminalSessionLimit}
    {sessionListOpen}
    onToggleSessionList={toggleSessionList}
    {dockMode}
    onToggleDockMode={onToggleDockMode}
    dockPosition={$interfaceStore.terminalDockPosition}
    onToggleDockPosition={() =>
      interfaceStore.setTerminalDockPosition(
        $interfaceStore.terminalDockPosition === "right" ? "bottom" : "right",
      )}
    canTabOptions={Boolean(activeId) && section === "shell"}
    tabOptionsOpen={tabOptions}
    onTabOptions={showTabOptions}
    canFindSession={tabState.tabs.length > 0 && section === "shell"}
    onFindSession={() => (sessionSearchOpen ? closeChrome() : openSessionSearch())}
    {expanded}
    {onToggleExpanded}
    {dockResizeAction}
    onPopout={() => void openPopoutWindow("terminal", repoPath)}
    {onClose}
    bind:overflowEl={sessionListTrigger}
    bind:menuOpen={dockMenuOpen}
    {terminalFocused}
    {tabMovesFocus}
    {focusShortcuts}
  />
  <!-- Header popovers float over the panes instead of pushing them down: a row inserted above
       the grid changes the grid's height, and every height change is a PTY resize (SIGWINCH),
       which makes a full-screen program repaint everything. The anchor has no height of its own. -->
  <div class="relative h-0 shrink-0" style:z-index={LAYERS.SCROLL_CUE} data-terminal-overlay="header">
    <div class="absolute inset-x-0 top-0 max-h-[70vh] overflow-y-auto shadow-lg">
    {#if sessionListOpen}
      <div
        bind:this={sessionListEl}
        id="terminal-session-list"
        class="terminal-popover terminal-session-list px-3 py-2 bg-surface text-meta"
        role="listbox"
        aria-label="Sessions across repositories"
        aria-activedescendant={sessionListIndex >= 0 ? `terminal-session-option-${sessionListIndex}` : undefined}
        tabindex="0"
        onkeydown={onSessionListKey}
      >
        <input
          type="search"
          aria-label="Search terminal sessions"
          placeholder="Search sessions"
          bind:value={sessionListQuery}
          maxlength="128"
          oninput={() => (sessionListHighlight = null)}
          class="gp-field w-full mb-1.5"
        />
        {#if sessionListMessage}
          <p class="mb-1 text-textMuted" data-testid="session-list-notice">{sessionListMessage}</p>
        {/if}
        <!-- One header per repository, drawn on that group's first session so
             every session stays a direct child of this list. A wrapper around
             the group would make the group's first Go to the one a reader
             activates. A flat row repeated the repository on every line, and
             the checkout path only appeared as a tooltip over the empty middle.
             Named by the same rule as the tab strip (`terminal/checkoutLabel.ts`);
             two repositories that share a name stay separate groups. -->
        {#each sessionGroups as group (group.key)}
          {#each group.sessions as session, indexInGroup (session.key)}
              {@const sessionInfo = sessionRow(session, repoPath, checkouts, pathOpts)}
              {@const where = session.checkout ?? session.repoPath}
              {@const index = sessionListFlat.findIndex((candidate) => candidate.key === session.key)}
              {@const focused = session.key === activeId && sessionInfo.here}
              {@const rowLiveAct = session.sessionId ? $sessionActivity.get(session.sessionId) : undefined}
              {@const rowAttention = session.attention ?? (session.sessionId ? activityAttentionLabel($sessionActivity.get(session.sessionId)) : null)}
              {@const rowLauncher = session.launcher ?? "shell"}
              {@const cleanedSessionTitle = session.title ? stripTitleSpinner(session.title).replace(/^[✳✦★•]+\s+/u, "").trim() : ""}
              {@const cleanedLiveTitle = rowLiveAct?.title ? stripTitleSpinner(rowLiveAct.title).replace(/^[✳✦★•]+\s+/u, "").trim() : ""}
              {@const rawRowTitle = (cleanedSessionTitle && !isGenericLauncherTitle(cleanedSessionTitle, rowLauncher)) ? cleanedSessionTitle : (cleanedLiveTitle && !isGenericLauncherTitle(cleanedLiveTitle, rowLauncher)) ? cleanedLiveTitle : ""}
              {@const rowMainTitle = rawRowTitle || session.label.trim() || "Shell"}
              <div
                id="terminal-session-option-{index}"
                class="session-row {focused ? 'bg-accent/10 rounded-lg' : ''} {index === sessionListIndex ? 'ring-1 ring-inset ring-accent/40 rounded-lg' : ''}"
                role="option"
                data-testid="session-row"
                data-focused={focused ? "true" : "false"}
                aria-selected={index === sessionListIndex}
                tabindex="-1"
                use:revealSessionRow={index === sessionListIndex}
                onclick={(event) => {
                  const target = event.target;
                  if (target instanceof Element && target.closest("[data-testid='session-group']")) return;
                  if (session.reveal) void goToSession(session);
                }}
                onkeydown={(event) => {
                  if (event.key !== "Enter" || !session.reveal) return;
                  event.preventDefault();
                  event.stopPropagation();
                  void goToSession(session);
                }}
              >
                {#if indexInGroup === 0}
                  <div class="session-group-head flex items-center gap-2 pt-1.5 pb-0.5" data-testid="session-group">
                    <RepoLogo path={session.repoPath} name={group.repository} size={16} />
                    <span class="font-medium" data-testid="session-repository">{group.repository}</span>
                    <span class="text-textMuted">{group.sessions.length} {group.sessions.length === 1 ? "session" : "sessions"}</span>
                    {#if group.here}<span class="text-textMuted">This repository</span>{/if}
                  </div>
                {/if}
                <span class="min-w-0 flex items-center gap-1.5">
                  <LauncherIcon kind={rowLauncher} size={13} />
                  {#if session.splitSlot}<span class="gp-chip shrink-0 tabular-nums" data-tone="neutral" data-testid="session-split-slot" title={`Visible in split pane #${session.splitSlot}`}>#{session.splitSlot}</span>{/if}
                  {#if session.isActive}<span class="gp-chip shrink-0" data-tone="accent" data-testid="session-active-badge">Active</span>{/if}
                  {#if rowAttention}<span class="gp-chip shrink-0" data-tone={rowAttention === "Failed" ? "danger" : "warn"} data-testid="session-attention-badge">{rowAttention}</span>{/if}
                  {#if sessionInfo.agent && rawRowTitle && rawRowTitle.toLowerCase() !== sessionInfo.agent.toLowerCase()}<span class="gp-chip shrink-0" data-tone="accent" data-testid="session-agent" title={`Agent: ${sessionInfo.agent}`}><span class="sr-only">Agent: </span>{sessionInfo.agent}</span>{/if}
                  <span class="min-w-0 truncate">
                    <span class="font-medium text-textPrimary">{rowMainTitle}</span>
                    {#if sessionInfo.checkout}<span class="text-textMuted" aria-hidden="true"> · </span><span class="sr-only">, checkout </span><span data-testid="session-checkout">{sessionInfo.checkout}</span>{/if}
                    <span class="text-textMuted"> · <span data-testid="session-status">{sessionStatusLabel(session.status)}</span></span>
                    <span class="sr-only">{session.status}</span>
                    {#if session.taskRunId}<span class="text-textMuted"> · task run</span>{:else if session.continuesRunId}<span class="text-textMuted"> · resumed conversation</span>{/if}
                  </span>
                </span>
                <span class="session-path truncate font-mono text-textMuted" data-testid="session-path" title={where}>{where}</span>
                <span class="flex items-center gap-1 shrink-0">
                  <button
                    type="button"
                    class="gp-btn" data-size="sm"
                    disabled={!session.reveal}
                    title={session.reveal
                      ? (sessionInfo.here ? "Show this session" : `Switch to ${session.repoPath} and show this session`)
                      : "This session's panel is not mounted, so it cannot be shown"}
                    onclick={(event) => {
                      event.stopPropagation();
                      void goToSession(session);
                    }}
                  >Go to</button>
                  {#if sessionInfo.taskRunId}
                    <button
                      type="button"
                      class="gp-btn" data-size="sm"
                      data-session-aux
                      data-testid="session-open-task"
                      title={`Open the task ${session.title ? `“${session.title}” ` : ""}this session is working on`}
                      onclick={(event) => {
                        event.stopPropagation();
                        void openListedTask(sessionInfo.taskRunId);
                      }}
                    >Task</button>
                  {/if}
                  <button
                    type="button"
                    class="gp-btn ml-3" data-variant="ghost" data-size="sm"
                    data-session-aux
                    onclick={(event) => {
                      event.stopPropagation();
                      void closeListed(session);
                    }}
                  >Close session</button>
                </span>
              </div>
          {/each}
        {/each}
        <LegacySessions open={sessionListOpen} />
      </div>
    {/if}
    </div>
  </div>

  <!-- Tab strip + sessions. Rendered in BOTH modes and merely hidden in
       Console, because unmounting a session kills the shell — the same
       hide-don't-kill rule TerminalDock applies to the whole dock. -->
    <div
      class="terminal-strip-row shrink-0 flex items-stretch gap-1 px-2 h-9 min-w-0"
      class:hidden={mode !== "shell"}
      data-crowded={crowdedTabStrip(tabState.tabs.length) ? "true" : "false"}
    >
      <div class="flex items-center shrink-0">
        <button
          type="button"
          class="gp-icon-btn {explorerShown ? 'text-accent bg-accent/15' : ''}"
          data-testid="terminal-explorer-sidebar-toggle"
          aria-label={sidebarOwnsTree ? "Go to the Explorer in the sidebar" : explorerSidebarOpen ? "Hide file explorer sidebar" : "Show file explorer sidebar"}
          aria-pressed={explorerShown}
          disabled={!repoPath}
          title={sidebarOwnsTree ? "The Explorer is open in the sidebar — go to it" : explorerSidebarOpen ? "Hide the Explorer" : "Show the Explorer beside your sessions"}
          onclick={toggleExplorerSidebar}
        >
          {#if explorerSidebarOpen}
            <PanelLeftClose size={13} />
          {:else}
            <PanelLeft size={13} />
          {/if}
        </button>
      </div>
      {#if activeTab && activeDisplay}
        <!-- Pair switcher and split indicator: tab context, so they sit with the
             tabs rather than in the dock header. -->
        <div class="flex items-center gap-1 shrink-0 self-center">
          {#if mode === "shell" && splitRoot && allSplitLeafIds.length > 1}
            <span
              class="gp-chip shrink-0 tabular-nums"
              data-tone="accent"
              data-testid="terminal-header-split-indicator"
              title={zoomedPaneId ? "Split pane zoomed — other split panes stay warm" : `${allSplitLeafIds.length} split panes visible`}
            >
              {#if activeGroup && (splitGroups.length > 1 || activeGroup.name)}
                {activeGroupLabel} · 
              {/if}
              {#if activeSplitSlot}
                Pane {activeSplitSlot} of {allSplitLeafIds.length}{#if zoomedPaneId} · Zoomed{/if}
              {:else}
                {allSplitLeafIds.length} split panes
              {/if}
            </span>
            {#if hiddenSplitSummary.badgeLabel}
              <button
                type="button"
                class="gp-chip shrink-0 cursor-pointer"
                data-tone={hiddenSplitSummary.tone ?? "accent"}
                data-testid="terminal-hidden-split-alert"
                title="Hidden split pane activity while zoomed — click to restore split panes and show"
                onclick={revealHiddenSplitUrgent}
              >
                Hidden: {hiddenSplitSummary.badgeLabel}
              </button>
            {/if}
          {/if}
          {#if mode === "shell" && splitGroups.length > 0 && (splitGroups.length > 1 || !activeGroup)}
            <div
              class="inline-flex items-center gap-1 shrink-0"
              role="group"
              aria-label="Terminal pairs"
              data-testid="terminal-pair-switcher"
            >
              {#each splitGroups as grp, grpIdx (grp.id)}
                {@const isGrpActive = activeGroup?.id === grp.id}
                {@const grpLabel = splitGroupDisplayLabel(grp, grpIdx, splitGroups.length)}
                {@const att = groupAttentions[grp.id]}
                <button
                  type="button"
                  class="gp-chip shrink-0 cursor-pointer tabular-nums"
                  data-tone={isGrpActive ? "accent" : (att?.tone ?? "neutral")}
                  data-testid="terminal-pair-switcher-btn"
                  data-group-id={grp.id}
                  data-group-attention={att?.tone ?? "none"}
                  aria-pressed={isGrpActive}
                  title={!isGrpActive && att?.badgeLabel ? `${grpLabel} — ${att.badgeLabel} · Right-click for pair options` : `Switch to ${grpLabel} · Right-click for pair options`}
                  onclick={() => activateSplitGroup(grp.id)}
                  oncontextmenu={(event) => {
                    openGroupContextMenu(grp.id, event, event.currentTarget as HTMLElement);
                  }}
                  onkeydown={(event) => {
                    if (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")) {
                      openGroupContextMenu(grp.id, event, event.currentTarget as HTMLElement);
                    }
                  }}
                >
                  <Columns2 size={10} class="shrink-0" aria-hidden="true" />
                  {grpLabel}{#if !isGrpActive && att?.badgeLabel}<span class="ml-0.5">●</span>{/if}
                </button>
              {/each}
            </div>
          {/if}
        </div>
      {/if}
      <!-- Only the tabs scroll. The launcher group sat inside the scroller
           behind an `ml-auto`, so past a handful of tabs the way to open one
           more scrolled off the right edge. -->
      <div class="relative flex-1 min-w-0 self-stretch">
      {#snippet tabItem(tab: (typeof tabState.tabs)[number])}
        {@const isActiveTab = tab.id === tabState.activeId}
        {@const inVisibleSplit = Boolean(splitRoot && visibleIds.includes(tab.id))}
        {@const inActiveSplitGroup = Boolean(splitRoot && hasPane(splitRoot, tab.id))}
        {@const groupMeta = groupMetaByTabId[tab.id]}
        {@const splitSlot = groupMeta?.slot ?? splitSlotByTabId[tab.id]}
        {@const display = tabDisplayTitle(tab, effectiveAgentStatuses[tab.id], tabBrowserStates[tab.id])}
        {@const isRenamingThisTab = inlineRenameTabId === tab.id && inlineRenameSurface === "tab"}
        {@const canOpenInSplit = tabState.tabs.length >= 2 && (splitRoot ? !inActiveSplitGroup : !isActiveTab) && leafPaneIds(splitRoot).length < MAX_SPLIT_PANES}
        {@const stripHint = tabStripDropHint?.tabId === tab.id ? tabStripDropHint.mode : null}
        <!-- Justified: this wrapper only receives pointer gestures (context menu,
             drag-and-drop reorder); the focusable controls are the buttons inside
             it, so the wrapper itself must not take focus or a role. -->
        <!-- svelte-ignore a11y_no_static_element_interactions -->
        <div
          role="presentation"
          data-terminal-tab={tab.id}
          data-group-id={groupMeta?.group.id}
          data-active={isActiveTab ? "true" : "false"}
          data-in-split={inVisibleSplit ? "true" : "false"}
          data-pinned={tab.pinned ? "true" : "false"}
          oncontextmenu={(event) => {
            if (isRenamingThisTab) return;
            openTabContextMenu(tab.id, event, event.currentTarget as HTMLElement);
          }}
          ondragover={(event) => {
            if (draggedGroupId) {
              if (groupMeta?.group.id === draggedGroupId) return;
              const rect = event.currentTarget.getBoundingClientRect();
              if (rect.width <= 0) return;
              const rx = (event.clientX - rect.left) / rect.width;
              event.preventDefault();
              event.stopPropagation();
              if (event.dataTransfer) event.dataTransfer.dropEffect = "move";
              tabStripDropHint = { tabId: tab.id, mode: rx < 0.5 ? "before" : "after" };
              return;
            }
            if (!draggedTabId || draggedTabId === tab.id) return;
            const rect = event.currentTarget.getBoundingClientRect();
            if (rect.width <= 0) return;
            const rx = (event.clientX - rect.left) / rect.width;
            const dropMode = classifyTabStripDropZone(rx, event.altKey);
            event.preventDefault();
            event.stopPropagation();
            if (event.dataTransfer) event.dataTransfer.dropEffect = "move";
            tabStripDropHint = { tabId: tab.id, mode: dropMode };
          }}
          ondragleave={(event) => {
            if (event.relatedTarget instanceof Node && event.currentTarget.contains(event.relatedTarget)) return;
            if (tabStripDropHint?.tabId === tab.id) tabStripDropHint = null;
          }}
          ondrop={(event) => {
            if (draggedGroupId) {
              const movingGroup = draggedGroupId;
              const hint = tabStripDropHint?.tabId === tab.id && tabStripDropHint.mode === "after" ? "after" : "before";
              const targetGroupId = groupMeta?.group.id;
              draggedGroupId = null;
              draggedTabId = null;
              tabDropHint = null;
              tabStripDropHint = null;
              if (!movingGroup || targetGroupId === movingGroup) return;
              event.preventDefault();
              event.stopPropagation();
              const reordered = reorderSplitGroupInStrip(tabState.tabs, splitGroups, movingGroup, tab.id, hint);
              tabState = { ...tabState, tabs: reordered.tabs };
              splitGroups = reordered.groups;
              return;
            }
            const moving = draggedTabId;
            const rect = event.currentTarget.getBoundingClientRect();
            const fallbackMode = rect.width > 0
              ? classifyTabStripDropZone((event.clientX - rect.left) / rect.width, event.altKey)
              : "after";
            const hint = tabStripDropHint?.tabId === tab.id ? tabStripDropHint.mode : fallbackMode;
            draggedTabId = null;
            draggedGroupId = null;
            tabDropHint = null;
            tabStripDropHint = null;
            if (!moving || moving === tab.id) return;
            event.preventDefault();
            event.stopPropagation();
            if (hint === "pair") zoomedPaneId = null;
            const outcome = applyTabStripDrop(tabState.tabs, splitGroups, {
              movingTabId: moving,
              targetTabId: tab.id,
              mode: hint,
              pinnedIds: pinnedTabIds,
            });
            if (outcome.refusedReason) {
              sessionError = outcome.refusedReason;
              return;
            }
            if (zoomedPaneId && !outcome.groups.some((g) => hasPane(g.tree, zoomedPaneId ?? ""))) {
              zoomedPaneId = null;
            }
            const nextState = outcome.activeTabId
              ? activateTab({ ...tabState, tabs: outcome.tabs }, outcome.activeTabId)
              : { ...tabState, tabs: outcome.tabs };
            tabState = nextState;
            splitGroups = recordGroupActivePane(outcome.groups, nextState.activeId);
          }}
          class="group relative flex items-center gap-1 pl-2 pr-1 my-1 rounded-lg border text-meta shrink-0 transition-colors {stripHint === 'pair' ? 'ring-1 ring-inset ring-accent bg-accent/15' : ''} {isActiveTab
            ? 'bg-surface border-accent/65 text-textPrimary font-medium'
            : inVisibleSplit
              ? 'bg-surface/60 border-border/65 text-textPrimary'
              : groupMeta
                ? 'bg-surface/35 border-border/35 text-textMuted hover:bg-surface/70 hover:text-textPrimary'
                : 'bg-transparent border-transparent text-textMuted hover:bg-surface/70 hover:text-textPrimary'}"
        >
          {#if stripHint === "before"}
            <span
              aria-hidden="true"
              data-testid="terminal-tab-drop-before"
              class="pointer-events-none absolute -left-[3px] top-0.5 bottom-0.5 w-0.5 rounded-full bg-accent"
              style:z-index={LAYERS.STICKY}
            ></span>
          {:else if stripHint === "after"}
            <span
              aria-hidden="true"
              data-testid="terminal-tab-drop-after"
              class="pointer-events-none absolute -right-[3px] top-0.5 bottom-0.5 w-0.5 rounded-full bg-accent"
              style:z-index={LAYERS.STICKY}
            ></span>
          {/if}
          {#if isActiveTab}
            <span aria-hidden="true" class="w-0.5 h-3.5 rounded-full bg-accent shrink-0"></span>
          {/if}
          <button
            type="button"
            role="tab"
            id={`terminal-tab-${tab.id}`}
            aria-controls={`terminal-pane-${tab.id}`}
            aria-selected={isActiveTab}
            tabindex={isActiveTab ? 0 : -1}
            draggable={!isRenamingThisTab}
            ondragstart={(event) => {
              draggedGroupId = null;
              draggedTabId = tab.id;
              event.dataTransfer?.setData("application/x-waylode-terminal-tab", tab.id);
              if (event.dataTransfer) event.dataTransfer.effectAllowed = "move";
            }}
            ondragend={() => {
              draggedTabId = null;
              draggedGroupId = null;
              tabDropHint = null;
              tabStripDropHint = null;
            }}
            class="terminal-tab-label truncate"
            onclick={(event) => {
              if (event.altKey && (splitRoot ? !inActiveSplitGroup : !isActiveTab)) {
                openTabInSplit(tab.id);
                return;
              }
              selectTab(tab.id);
              void tick().then(() => revealTab(tab.id, "reveal", { focus: true }));
            }}
            ondblclick={() => startInlineRename(tab.id, "tab")}
            onkeydown={handleTabKey}
            title={`${launcherLabel(tab.launcher)} — ${display.fullTitle}${groupMeta ? ` (${groupMeta.label} #${groupMeta.slot}${isActiveTab ? ", active" : ""})` : isActiveTab ? " (Active)" : ""}${tab.pinned ? " · Pinned in split" : ""}${canOpenInSplit ? " · Drag to reorder · Alt+Drag or Alt+Click to split · Right-click for options" : " · Drag to reorder · Right-click for options"}`}
          >
            <LauncherIcon kind={tab.launcher} size={12} class="mr-1 align-[-2px]" />{#if splitSlot}<span aria-hidden="true" data-testid="terminal-tab-split-slot" class="inline-flex items-center justify-center min-w-3.5 h-3.5 px-1 mr-1 rounded text-micro tabular-nums align-[1px] {isActiveTab ? 'bg-accent/15 text-accent border border-accent/65 font-semibold' : 'bg-surfaceHover text-textMuted border border-border/65'}">{splitSlot}</span>{/if}{#if tab.pinned}<span aria-hidden="true" data-testid="terminal-tab-pinned-icon" class="inline-flex mr-1 align-[-1px] text-accent"><Pin size={10} /></span>{/if}{#if isTabProtected(tab.id)}<span data-testid="terminal-tab-protected-icon" class="inline-flex mr-1 align-[-1px] text-textMuted" role="img" aria-label="Protected from batch close" title="Protected from batch close"><Lock size={10} /></span>{/if}{#if unread.has(tab.id)}<span aria-label="Unread output" class="text-accent">● </span>{/if}{#if tab.parentSessionId}<span class="text-accent mr-0.5" data-testid="terminal-tab-child-badge" title={parentTitleForTab(tab) ? `Child of ${parentTitleForTab(tab)}` : "Child session spawned by parent agent"}>↳</span>{/if}{tabLabel(tab)}{#if gatePostureBadge(tab.launcher)}{@const gate = gatePostureBadge(tab.launcher)}{#if gate}<span class="text-warn" data-testid="terminal-tab-no-gate" title={gate.title}> · {gate.label}</span>{/if}{/if}{#if isolationReducedBadge(tabIsolation[tab.id])}{@const reduced = isolationReducedBadge(tabIsolation[tab.id])}{#if reduced}<span class="text-warn" data-testid="terminal-tab-isolation-reduced" title={reduced.title}> · {reduced.label}</span>{/if}{/if}{#if tabStatuses[tab.id] === "exited"}<span class="text-textMuted"> · Ended</span>{:else if tabStatuses[tab.id] === "error"}<span class="text-danger"> · Error</span>{:else if oscStatusBadge(effectiveAgentStatuses[tab.id])}{@const badge = oscStatusBadge(effectiveAgentStatuses[tab.id])}{#if badge}<span class={badge.cls} data-testid="terminal-tab-osc-status" title={effectiveAgentStatuses[tab.id]?.detail ?? badge.label}> · {badge.label}</span>{/if}{/if}
          </button>
        </div>
      {/snippet}
      <AccessibleTabList
        ariaLabel="Terminal sessions"
        bind:tablistEl={tabScroller}
        scrollCue
        manualRoving
        wrapperClass="h-full flex-1 min-w-0 self-stretch items-stretch"
        class="terminal-tab-scroller h-full flex-1 min-w-0 flex items-stretch gap-1 overflow-x-auto overflow-y-hidden"
        actionsClass="pl-1"
        data-terminal-tab-scroller=""
        data-crowded={crowdedTabStrip(tabState.tabs.length) ? "true" : "false"}
        ondragover={(event) => {
          if (event.target !== event.currentTarget) return;
          if (!draggedTabId && !draggedGroupId) return;
          event.preventDefault();
          if (event.dataTransfer) event.dataTransfer.dropEffect = "move";
          tabStripDropHint = { detach: Boolean(draggedTabId), mode: "after" };
        }}
        ondragleave={(event) => {
          if (event.relatedTarget instanceof Node && event.currentTarget.contains(event.relatedTarget)) return;
          if (tabStripDropHint?.detach) tabStripDropHint = null;
        }}
        ondrop={(event) => {
          if (event.target !== event.currentTarget) return;
          const moving = draggedTabId;
          const movingGroup = draggedGroupId;
          draggedTabId = null;
          draggedGroupId = null;
          tabDropHint = null;
          tabStripDropHint = null;
          if (movingGroup) {
            event.preventDefault();
            const movedGroup = moveSplitGroupToStripEnd(tabState.tabs, splitGroups, movingGroup);
            tabState = { ...tabState, tabs: movedGroup.tabs };
            splitGroups = movedGroup.groups;
            return;
          }
          if (!moving) return;
          event.preventDefault();
          const detached = detachTabToStripEnd(tabState.tabs, splitGroups, moving);
          if (zoomedPaneId && (zoomedPaneId === moving || !detached.groups.some((g) => hasPane(g.tree, zoomedPaneId ?? "")))) {
            zoomedPaneId = null;
          }
          tabState = { ...tabState, tabs: detached.tabs };
          splitGroups = recordGroupActivePane(detached.groups, tabState.activeId);
        }}
      >
      {#snippet tabs()}
      {#each tabStripSegments as segment (segment.kind === "group" ? segment.group.id : segment.tab.id)}
        {#if segment.kind === "group"}
          {@const isGroupActive = activeGroup?.id === segment.group.id}
          {@const segLabel = splitGroupDisplayLabel(segment.group, segment.groupIndex - 1, splitGroups.length)}
          {@const groupAtt = groupAttentions[segment.group.id]}
          {@const groupDropHint = tabStripDropHint?.groupId === segment.group.id ? tabStripDropHint.mode : null}
          <div
            role="presentation"
            data-testid="terminal-tab-group"
            data-group-id={segment.group.id}
            data-group-active={isGroupActive ? "true" : "false"}
            class="relative flex items-center gap-0.5 px-1 my-0.5 rounded-lg border shrink-0 transition-colors {groupDropHint === 'pair' ? 'ring-1 ring-inset ring-accent bg-accent/15' : ''} {isGroupActive ? 'bg-accent/10 border-accent/65' : 'bg-surface/40 border-border/65 hover:border-border/90'}"
          >
            {#if groupDropHint === "before"}
              <span
                aria-hidden="true"
                class="pointer-events-none absolute -left-[3px] top-0.5 bottom-0.5 w-0.5 rounded-full bg-accent"
                style:z-index={LAYERS.STICKY}
              ></span>
            {:else if groupDropHint === "after"}
              <span
                aria-hidden="true"
                class="pointer-events-none absolute -right-[3px] top-0.5 bottom-0.5 w-0.5 rounded-full bg-accent"
                style:z-index={LAYERS.STICKY}
              ></span>
            {/if}
            {#if (splitReach[segment.group.id] ?? 0) >= 2}
              {@const linked = splitReach[segment.group.id]}
              <span
                data-testid="terminal-group-agent-link"
                aria-hidden="true"
                class="shrink-0 px-0.5 text-micro text-accent tabular-nums"
                title={`${linked} panes in this split run agents that can message each other`}
              >⇄{linked}</span>
            {/if}
            <button
              type="button"
              role="tab"
              aria-selected={isGroupActive}
              tabindex="-1"
              id={`terminal-pair-badge-${segment.group.id}`}
              data-testid="terminal-tab-group-badge"
              data-group-attention={groupAtt?.tone ?? "none"}
              draggable={inlineRenameGroupId !== segment.group.id}
              ondragstart={(event) => {
                draggedTabId = null;
                draggedGroupId = segment.group.id;
                event.dataTransfer?.setData("application/x-waylode-terminal-group", segment.group.id);
                if (event.dataTransfer) event.dataTransfer.effectAllowed = "move";
              }}
              ondragend={() => {
                draggedGroupId = null;
                draggedTabId = null;
                tabDropHint = null;
                tabStripDropHint = null;
              }}
              ondragover={(event) => {
                if (draggedGroupId && draggedGroupId !== segment.group.id) {
                  const rect = event.currentTarget.getBoundingClientRect();
                  const rx = rect.width > 0 ? (event.clientX - rect.left) / rect.width : 0;
                  event.preventDefault();
                  event.stopPropagation();
                  if (event.dataTransfer) event.dataTransfer.dropEffect = "move";
                  tabStripDropHint = { groupId: segment.group.id, mode: rx < 0.5 ? "before" : "after" };
                  return;
                }
                if (draggedTabId && !segment.tabs.some((t) => t.id === draggedTabId)) {
                  event.preventDefault();
                  event.stopPropagation();
                  if (event.dataTransfer) event.dataTransfer.dropEffect = "move";
                  tabStripDropHint = { groupId: segment.group.id, mode: "pair" };
                }
              }}
              ondragleave={(event) => {
                if (event.relatedTarget instanceof Node && event.currentTarget.contains(event.relatedTarget)) return;
                if (tabStripDropHint?.groupId === segment.group.id) tabStripDropHint = null;
              }}
              ondrop={(event) => {
                if (draggedGroupId && draggedGroupId !== segment.group.id) {
                  const movingGroup = draggedGroupId;
                  const pos = tabStripDropHint?.groupId === segment.group.id && tabStripDropHint.mode === "after" ? "after" : "before";
                  draggedGroupId = null;
                  draggedTabId = null;
                  tabStripDropHint = null;
                  event.preventDefault();
                  event.stopPropagation();
                  const reordered = reorderSplitGroupInStrip(tabState.tabs, splitGroups, movingGroup, segment.group.id, pos);
                  tabState = { ...tabState, tabs: reordered.tabs };
                  splitGroups = reordered.groups;
                  return;
                }
                if (draggedTabId && !segment.tabs.some((t) => t.id === draggedTabId)) {
                  const moving = draggedTabId;
                  const anchorId = segment.group.activePaneId ?? segment.tabs[0]?.id;
                  draggedTabId = null;
                  draggedGroupId = null;
                  tabStripDropHint = null;
                  if (!anchorId) return;
                  event.preventDefault();
                  event.stopPropagation();
                  zoomedPaneId = null;
                  const outcome = applyTabStripDrop(tabState.tabs, splitGroups, {
                    movingTabId: moving,
                    targetTabId: anchorId,
                    mode: "pair",
                    pinnedIds: pinnedTabIds,
                  });
                  if (outcome.refusedReason) {
                    sessionError = outcome.refusedReason;
                    return;
                  }
                  const nextState = outcome.activeTabId
                    ? activateTab({ ...tabState, tabs: outcome.tabs }, outcome.activeTabId)
                    : { ...tabState, tabs: outcome.tabs };
                  tabState = nextState;
                  splitGroups = recordGroupActivePane(outcome.groups, nextState.activeId);
                }
              }}
              class="inline-flex items-center gap-1 px-1.5 py-0.5 rounded text-micro font-medium cursor-grab active:cursor-grabbing transition-colors {isGroupActive ? 'text-accent hover:bg-accent/15' : 'text-textMuted hover:text-textPrimary hover:bg-surfaceHover'}"
              onclick={() => activateSplitGroup(segment.group.id)}
              ondblclick={(event) => {
                event.stopPropagation();
                startGroupInlineRename(segment.group.id);
              }}
              oncontextmenu={(event) => {
                openGroupContextMenu(segment.group.id, event, event.currentTarget as HTMLElement);
              }}
              onkeydown={(event) => {
                if (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")) {
                  openGroupContextMenu(segment.group.id, event, event.currentTarget as HTMLElement);
                }
              }}
              title={`Switch to ${segLabel} (${segment.tabs.length} panes) — drag badge to reorder pair, drop a tab here to join pair, double-click to rename, right-click for pair options`}
            >
              <Columns2 size={10} class="shrink-0" />
              <span>{segLabel}</span>
              {#if !isGroupActive && groupAtt?.badgeLabel}
                <span
                  data-testid="terminal-tab-group-attention"
                  aria-label={`${segLabel}: ${groupAtt.badgeLabel}`}
                  class={groupAtt.tone === "danger" ? "text-danger" : groupAtt.tone === "warn" ? "text-warn" : "text-accent"}
                >●</span>
              {/if}
            </button>
            {#each segment.tabs as tab (tab.id)}
              {@render tabItem(tab)}
            {/each}
          </div>
        {:else}
          {@render tabItem(segment.tab)}
        {/if}
      {/each}
      {#if stripPairDropTargetId}
        <!-- Justified: a transient drop target that exists only while a tab is being
             dragged. It has no pointer-free use; the same pairing is available from
             the tab context menu (Open in Split). -->
        <!-- svelte-ignore a11y_no_static_element_interactions -->
        <div
          data-testid="terminal-tab-split-dropzone"
          ondragover={(event) => {
            if (!draggedTabId || !stripPairDropTargetId) return;
            event.preventDefault();
            event.stopPropagation();
            if (event.dataTransfer) event.dataTransfer.dropEffect = "move";
            tabStripDropHint = { splitDropzone: true, mode: "pair" };
          }}
          ondragleave={() => {
            if (tabStripDropHint?.splitDropzone) tabStripDropHint = null;
          }}
          ondrop={(event) => {
            const moving = draggedTabId;
            const targetId = stripPairDropTargetId;
            draggedTabId = null;
            draggedGroupId = null;
            tabDropHint = null;
            tabStripDropHint = null;
            if (!moving || !targetId || moving === targetId) return;
            event.preventDefault();
            event.stopPropagation();
            zoomedPaneId = null;
            const outcome = applyTabStripDrop(tabState.tabs, splitGroups, {
              movingTabId: moving,
              targetTabId: targetId,
              mode: "pair",
              pinnedIds: pinnedTabIds,
            });
            if (outcome.refusedReason) {
              sessionError = outcome.refusedReason;
              return;
            }
            const nextState = outcome.activeTabId
              ? activateTab({ ...tabState, tabs: outcome.tabs }, outcome.activeTabId)
              : { ...tabState, tabs: outcome.tabs };
            tabState = nextState;
            splitGroups = recordGroupActivePane(outcome.groups, nextState.activeId);
          }}
          class="inline-flex items-center gap-1 px-2 my-1 rounded-lg border border-dashed text-micro shrink-0 transition-colors {tabStripDropHint?.splitDropzone ? 'border-accent/90 bg-accent/15 text-accent' : 'border-border/65 text-textMuted'}"
        >
          <Columns2 size={11} class="shrink-0" />
          <span>{activeGroup ? `Join ${activeGroupLabel ?? "Pair"}` : "Split"}</span>
        </div>
      {/if}
      {#if draggedTabId && groupedTabIds.has(draggedTabId)}
        <!-- Justified: a transient drop target that exists only while a grouped tab is
             being dragged. It has no pointer-free use and takes no focus. -->
        <!-- svelte-ignore a11y_no_static_element_interactions -->
        <div
          data-testid="terminal-tab-detach-dropzone"
          ondragover={(event) => {
            if (!draggedTabId) return;
            event.preventDefault();
            event.stopPropagation();
            if (event.dataTransfer) event.dataTransfer.dropEffect = "move";
            tabStripDropHint = { detach: true, mode: "after" };
          }}
          ondragleave={() => {
            if (tabStripDropHint?.detach) tabStripDropHint = null;
          }}
          ondrop={(event) => {
            const moving = draggedTabId;
            draggedTabId = null;
            draggedGroupId = null;
            tabDropHint = null;
            tabStripDropHint = null;
            if (!moving) return;
            event.preventDefault();
            event.stopPropagation();
            const detached = detachTabToStripEnd(tabState.tabs, splitGroups, moving);
            if (zoomedPaneId && (zoomedPaneId === moving || !detached.groups.some((g) => hasPane(g.tree, zoomedPaneId ?? "")))) {
              zoomedPaneId = null;
            }
            tabState = { ...tabState, tabs: detached.tabs };
            splitGroups = recordGroupActivePane(detached.groups, tabState.activeId);
          }}
          class="inline-flex items-center gap-1 px-2 my-1 rounded-lg border border-dashed text-micro shrink-0 transition-colors {tabStripDropHint?.detach ? 'border-accent/90 bg-accent/15 text-accent' : 'border-border/65 text-textMuted'}"
        >
          <Minimize2 size={11} class="shrink-0" />
          <span>Detach</span>
        </div>
      {/if}
      {/snippet}
      {#snippet actions()}
        {@const renamingTab = inlineRenameSurface === "tab" && inlineRenameTabId ? tabState.tabs.find((t) => t.id === inlineRenameTabId) ?? null : null}
        {@const renamingGroup = inlineRenameGroupId ? splitGroups.find((g) => g.id === inlineRenameGroupId) ?? null : null}
        {@const activeTab = tabState.tabs.find((t) => t.id === tabState.activeId) ?? null}
        {@const splitCandidate = tabState.tabs.length >= 2 && leafPaneIds(splitRoot).length < MAX_SPLIT_PANES
          ? tabState.tabs.find((t) => (splitRoot ? !hasPane(splitRoot, t.id) : t.id !== tabState.activeId)) ?? null
          : null}
        {#if renamingTab}
          <input
            bind:this={inlineRenameInput}
            bind:value={inlineRenameDraft}
            data-inline-rename
            data-testid="terminal-inline-rename-input"
            aria-label="Rename terminal tab"
            maxlength="64"
            class="gp-field h-6 px-1.5 py-0 min-w-20 w-36 text-micro"
            onpointerdown={(event) => event.stopPropagation()}
            onclick={(event) => event.stopPropagation()}
            onkeydown={(event) => {
              if (isImeComposition(event)) return;
              event.stopPropagation();
              if (event.key === "Enter") {
                event.preventDefault();
                commitInlineRename(renamingTab.id, true);
              } else if (event.key === "Escape") {
                event.preventDefault();
                cancelInlineRename(true);
              }
            }}
            onblur={() => { if (renamingTab) commitInlineRename(renamingTab.id); }}
          />
        {:else if renamingGroup}
          <input
            bind:this={inlineRenameGroupInput}
            bind:value={inlineRenameGroupDraft}
            data-inline-rename
            data-testid="terminal-group-rename-input"
            aria-label="Rename terminal pair"
            maxlength="48"
            class="gp-field h-6 px-1.5 py-0 min-w-16 w-28 text-micro"
            onpointerdown={(event) => event.stopPropagation()}
            onclick={(event) => event.stopPropagation()}
            onkeydown={(event) => {
              if (isImeComposition(event)) return;
              event.stopPropagation();
              if (event.key === "Enter") {
                event.preventDefault();
                if (renamingGroup) commitGroupInlineRename(renamingGroup.id, true);
              } else if (event.key === "Escape") {
                event.preventDefault();
                cancelGroupInlineRename(true);
              }
            }}
            onblur={() => { if (renamingGroup) commitGroupInlineRename(renamingGroup.id); }}
          />
        {/if}
        {#if activeGroup}
          <button
            type="button"
            class="gp-icon-btn opacity-70 hover:opacity-100 hover:text-textPrimary"
            data-size="sm"
            data-testid="terminal-tab-group-unsplit"
            data-group-id={activeGroup.id}
            onclick={() => ungroupPair(activeGroup.id)}
            aria-label={`Ungroup ${activeGroupLabel ?? "Pair"}`}
            title={`Ungroup ${activeGroupLabel ?? "Pair"} (keeps sessions open)`}
          >
            1×
          </button>
        {/if}
        {#if splitCandidate}
          <button
            type="button"
            class="terminal-tab-open-split gp-icon-btn opacity-70 hover:opacity-100 hover:text-accent"
            data-size="sm"
            data-testid="terminal-tab-open-in-split"
            onclick={() => openTabInSplit(splitCandidate.id)}
            aria-label={`Open ${tabLabel(splitCandidate)} in split`}
            title={`Open ${tabLabel(splitCandidate)} side-by-side in split (Alt+Click)`}
          >
            <Columns2 size={11} />
          </button>
        {/if}
        {#if activeTab}
          <button
            type="button"
            class="gp-icon-btn opacity-60 hover:opacity-100 hover:text-danger"
            data-size="sm"
            onclick={() => void requestClose(activeTab.id)}
            aria-label={`Close ${tabLabel(activeTab)}`}
            title="Close this session ({shortcutTextLabel('⌃⇧W', $hostPlatform.os)}) — the process is terminated"
          >
            <X size={11} />
          </button>
        {/if}
      {/snippet}
      </AccessibleTabList>
      </div>

      <div class="flex items-center gap-1 shrink-0 pl-1.5">
        {#if activeChildTabs.length > 0}
          <div class="relative inline-flex items-center gap-1">
            <button
              type="button"
              class="gp-btn py-0! px-1.5! text-micro!"
              data-testid="terminal-children-popover-btn"
              aria-expanded={childrenPopoverOpen}
              title="Inspect child sessions spawned by this agent"
              onclick={() => (childrenPopoverOpen = !childrenPopoverOpen)}
            >
              <span>Children ({activeChildTabs.length})</span>
              <ChevronDown size={10} />
            </button>
            <button
              type="button"
              class="gp-btn py-0! px-1.5! text-micro! text-danger border-danger/35"
              data-testid="terminal-stop-children-btn"
              title="Terminate and close child sessions spawned by this agent"
              onclick={() => void stopActiveChildren()}
            >Stop children ({activeChildTabs.length})</button>
            {#if childrenPopoverOpen}
              <div
                class="absolute right-0 top-full mt-1 min-w-52 max-w-72 rounded-lg border border-border bg-surface p-1 shadow-lg flex flex-col gap-0.5"
                style:z-index={LAYERS.MENU}
                data-testid="terminal-children-popover"
              >
                {#each activeChildTabs as child (child.id)}
                  <div class="flex items-center justify-between gap-2 px-1.5 py-1 rounded hover:bg-surfaceHover text-micro">
                    <button
                      type="button"
                      class="flex-1 min-w-0 text-left truncate text-textPrimary hover:text-accent"
                      onclick={() => {
                        childrenPopoverOpen = false;
                        showShell();
                        selectTab(child.id);
                      }}
                    >
                      ↳ {tabLabel(child)}{#if child.childAlias && child.childAlias !== tabLabel(child)} ({child.childAlias}){/if}
                    </button>
                    <button
                      type="button"
                      class="gp-icon-btn text-textMuted hover:text-danger shrink-0"
                      data-size="sm"
                      aria-label={`Close ${tabLabel(child)}`}
                      onclick={() => {
                        childrenPopoverOpen = false;
                        void requestClose(child.id);
                      }}
                    >
                      <X size={10} />
                    </button>
                  </div>
                {/each}
              </div>
            {/if}
          </div>
        {/if}
        <button
          type="button"
          class="terminal-follow-agent gp-icon-btn {followAgent ? 'text-accent bg-accent/15' : ''}"
          aria-label={followAgent ? "Stop following agent edits" : "Follow agent file edits in split"}
          aria-pressed={followAgent}
          disabled={!repoPath}
          data-testid="terminal-follow-agent-toggle"
          title={followAgent ? "Following agent edits in one split — closing that split stops following" : "Follow agent — show modified files & plans in one split pane"}
          onclick={() => { if (followAgent) stopFollowing(); else startFollowing(); }}
        ><Eye size={13} /></button>
        <!-- Justified: captures right-click split menu even when the inner button's default launcher is disabled. -->
        <!-- svelte-ignore a11y_no_static_element_interactions -->
        <span
          class="inline-flex shrink-0"
          oncontextmenu={(event) => {
            if (!repoPath || !activeId) return;
            openSplitContextMenu("row", event, event.currentTarget as HTMLElement);
          }}
        >
          <button
            type="button"
            class="gp-icon-btn"
            aria-label="Split terminal right"
            disabled={!canPlainSplit}
            title={`Split right with ${splitWithLabel} (${platformChord("⌘D", "Ctrl+Shift+D", $hostPlatform.os)}) · Right-click to choose what opens`}
            onclick={() => void splitActive("row")}
            oncontextmenu={(event) => {
              if (!repoPath || !activeId) return;
              openSplitContextMenu("row", event, event.currentTarget as HTMLElement);
            }}
            onkeydown={(event) => {
              if (!repoPath || !activeId) return;
              if (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")) {
                openSplitContextMenu("row", event, event.currentTarget as HTMLElement);
              }
            }}
          ><Columns2 size={13} /></button>
        </span>
        <!-- Justified: captures right-click split menu even when the inner button's default launcher is disabled. -->
        <!-- svelte-ignore a11y_no_static_element_interactions -->
        <span
          class="inline-flex shrink-0"
          oncontextmenu={(event) => {
            if (!repoPath || !activeId) return;
            openSplitContextMenu("col", event, event.currentTarget as HTMLElement);
          }}
        >
          <button
            type="button"
            class="gp-icon-btn"
            aria-label="Split terminal down"
            disabled={!canPlainSplit}
            title={`Split down with ${splitWithLabel} (${platformChord("⌘⇧D", "Ctrl+Shift+Alt+D", $hostPlatform.os)}) · Right-click to choose what opens`}
            onclick={() => void splitActive("col")}
            oncontextmenu={(event) => {
              if (!repoPath || !activeId) return;
              openSplitContextMenu("col", event, event.currentTarget as HTMLElement);
            }}
            onkeydown={(event) => {
              if (!repoPath || !activeId) return;
              if (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")) {
                openSplitContextMenu("col", event, event.currentTarget as HTMLElement);
              }
            }}
          ><Rows2 size={13} /></button>
        </span>
        {#if splitRoot}
          <button
            type="button"
            class="gp-icon-btn px-1.5! text-micro!"
            aria-label={zoomedPaneId ? "Restore split panes" : "Zoom active pane"}
            aria-pressed={Boolean(zoomedPaneId)}
            title={zoomedPaneId ? `Restore split panes (${platformChord("⌘⇧Enter", "Ctrl+Shift+Enter", $hostPlatform.os)}) · Right-click for split options` : `Zoom active pane (${platformChord("⌘⇧Enter", "Ctrl+Shift+Enter", $hostPlatform.os)}) · Right-click for split options`}
            onclick={toggleZoomPane}
            oncontextmenu={(event) => {
              if (!repoPath || !activeId) return;
              openSplitContextMenu(splitRoot?.kind === "branch" ? splitRoot.direction : "row", event, event.currentTarget as HTMLElement);
            }}
            onkeydown={(event) => {
              if (!repoPath || !activeId) return;
              if (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")) {
                openSplitContextMenu(splitRoot?.kind === "branch" ? splitRoot.direction : "row", event, event.currentTarget as HTMLElement);
              }
            }}
          >{zoomedPaneId ? (hiddenSplitSummary.badgeLabel ? `Unzoom · ${hiddenSplitSummary.badgeLabel}` : "Unzoom") : "Zoom"}</button>
          <button
            type="button"
            class="gp-icon-btn px-1.5! text-micro!"
            aria-label="Close split view"
            title="Unsplit all panes (keeps tabs open) · Right-click for split options"
            onclick={toggleSplit}
            oncontextmenu={(event) => {
              if (!repoPath || !activeId) return;
              openSplitContextMenu(splitRoot?.kind === "branch" ? splitRoot.direction : "row", event, event.currentTarget as HTMLElement);
            }}
            onkeydown={(event) => {
              if (!repoPath || !activeId) return;
              if (event.key === "ContextMenu" || (event.shiftKey && event.key === "F10")) {
                openSplitContextMenu(splitRoot?.kind === "branch" ? splitRoot.direction : "row", event, event.currentTarget as HTMLElement);
              }
            }}
          >1×</button>
        {/if}
        <LiveSpendHud variant="terminal" {repoPath} />
        <button
          type="button"
          class="gp-btn px-1.5! py-0.5! text-micro! flex items-center gap-1 {broadcastInput ? 'bg-danger/15 border-danger/65 text-danger font-semibold' : 'text-textMuted'}"
          data-size="sm"
          data-testid="terminal-broadcast-toggle"
          aria-pressed={broadcastInput}
          disabled={!canBroadcast}
          title={broadcastInput
            ? `Broadcast Input ACTIVE — keystrokes go to ${broadcastTargets.length} visible panes. Click to turn off.`
            : canBroadcast
              ? "Broadcast typed keystrokes to all visible terminal panes in the active split group"
              : "Show at least 2 terminal panes in a split group to broadcast input"}
          onclick={() => (broadcastInput = !broadcastInput && canBroadcast)}
        >
          <Radio size={12} class={broadcastInput ? "animate-pulse" : ""} />
          <span>{broadcastInput ? "Broadcast ON" : "Broadcast"}</span>
        </button>
        <button
          bind:this={recipesAnchorEl}
          type="button"
          class="gp-icon-btn"
          data-terminal-recipes-btn
          data-testid="terminal-recipes-btn"
          aria-haspopup="menu"
          aria-expanded={recipesMenuOpen}
          disabled={!repoPath}
          title="Saved split-pane layout recipes"
          onclick={() => (recipesMenuOpen = !recipesMenuOpen)}
        >
          <Bookmark size={13} />
        </button>
        <button
          type="button"
          class="gp-btn px-1.5! py-0.5! text-micro! flex items-center gap-1 shrink-0 {dockWorktreeEnabled && worktreeToggleAvailable ? 'bg-accent/15 border-accent/65 text-accent font-semibold' : 'text-textMuted'}"
          data-size="sm"
          data-testid="terminal-worktree-toggle"
          aria-pressed={dockWorktreeEnabled && worktreeToggleAvailable}
          disabled={!worktreeToggleAvailable || creatingWorktreePreset}
          title={!onCreateAgentWorktree
            ? "Worktree isolation is unavailable for this repository"
            : !isHandoffCapableLauncher(nextLauncher)
              ? "Select an agent launcher to isolate new dock sessions in a Git worktree"
              : dockWorktreeEnabled
                ? "Worktree isolation ON — new dock agent sessions open in a fresh sibling Git worktree. Click to turn off."
                : "Isolate new dock agent sessions in a fresh sibling Git worktree"}
          onclick={() => (dockWorktreeOverride = !dockWorktreeEnabled)}
        >
          <GitBranch size={12} class="shrink-0" />
          <span>Worktree</span>
        </button>
        <div class="relative shrink-0" data-terminal-launcher>
          <button
            bind:this={launcherTriggerEl}
            type="button"
            class="gp-btn max-w-32 truncate" data-size="sm"
            aria-label={accessibleName(nextLauncher === "file" ? "Files" : launcherLabel(nextLauncher), "new session type")}
            aria-haspopup="listbox"
            aria-expanded={launcherMenuOpen}
            aria-controls={launcherMenuOpen && mode === "shell" ? "terminal-launcher-menu" : undefined}
            title="Choose what the next session or tab opens"
            onclick={() => launcherMenuOpen ? closeChrome() : openLauncherMenu()}
          >
            <LauncherIcon kind={nextLauncher} size={12} class="shrink-0" />
            <span class="terminal-launcher-label truncate">{nextLauncher === "file" ? "Files" : launcherLabel(nextLauncher)}</span>
            <ChevronDown size={11} class="shrink-0" />
          </button>
        </div>
        <button
          type="button"
          class="gp-icon-btn"
          data-terminal-new
          disabled={!repoPath || !canCreateKind(nextLauncher) || (shouldLaunchInWorktree(nextLauncher) && creatingWorktreePreset)}
          onclick={() => void openBeside(nextLauncher)}
          oncontextmenu={(event) => {
            if (!repoPath || !activeId) return;
            openSplitContextMenu("row", event, event.currentTarget as HTMLElement);
          }}
          aria-label={nextLauncher === "file" ? "New Files tab" : `New ${launcherLabel(nextLauncher)} session`}
          title={capacityTitleFor(nextLauncher)}
        ><Plus size={14} /></button>
        <button
          type="button"
          class="gp-icon-btn relative bg-accent/15 border border-accent/65 text-accent hover:bg-accent/25"
          data-terminal-new-isolated
          data-testid="terminal-new-isolated-agent"
          disabled={!repoPath || !onCreateAgentWorktree || creatingWorktreePreset || !canCreateKind(isolatedAgentKind)}
          onclick={() => void launchIsolatedAgentTab(isolatedAgentKind)}
          aria-label={`New Isolated ${launcherLabel(isolatedAgentKind)} in worktree`}
          title={`Open ${launcherLabel(isolatedAgentKind)} in a new isolated Git worktree (no slug prompt)`}
        >
          <GitBranch size={13} />
          <span
            aria-hidden="true"
            class="pointer-events-none absolute -top-0.5 -right-0.5 flex items-center justify-center w-2.5 h-2.5 rounded-full bg-accent text-bg"
          >
            <Plus size={8} strokeWidth={2.5} />
          </span>
        </button>
      </div>
    </div>


    {#if launcherMenuOpen && mode === "shell"}
      {@const presetAgentKind = preferredPresetAgent()}
      <div
        id="terminal-launcher-menu"
        use:portal={"body"}
        use:popover={launcherMenuDismissal} out:popoverExit
        data-terminal-launcher-popup
        class="fixed w-60 max-w-[calc(100vw-16px)] max-h-[min(23rem,calc(100vh-24px))] overflow-y-auto gp-menu gp-pop p-1.5 text-meta text-textPrimary"
        style="z-index: {LAYERS.MENU}"
        role="dialog"
        aria-label="New session type menu"
        tabindex="-1"
        onkeydown={handleLauncherSearchKey}
      >
        <input
          bind:this={launcherSearchInput}
          type="search"
          aria-label="Search session types"
          placeholder="Search session types"
          bind:value={launcherQuery}
          maxlength="128"
          class="gp-field w-full mb-1"
        />
        <div class="max-h-48 overflow-auto" role="listbox" aria-label="Session types">
          {#each filteredLaunchers as launcher, index (launcher.kind)}
            <button
              type="button"
              role="option"
              aria-selected={launcher.kind === nextLauncher}
              class="gp-menu-item {index === launcherHighlight ? 'bg-accent/15 text-textPrimary' : 'text-textMuted'}"
              onclick={() => chooseLauncher(launcher.kind)}
            >
              <LauncherIcon kind={launcher.kind} size={13} class="shrink-0" />
              <span class="truncate">{launcher.label}</span>
              {#if launcher.kind === nextLauncher}
                <Check size={12} class="ml-auto text-accent shrink-0" />
              {/if}
            </button>
          {:else}
            <span class="block px-2.5 py-1.5 text-textMuted">No session types match.</span>
          {/each}
        </div>
        <div class="gp-menu-sep my-1"></div>
        <!-- Mavi is a view, not a session kind: this starts no process here. -->
        <div class="flex flex-col gap-0.5" role="group" aria-label="Mavi">
          <button
            type="button"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-launcher-new-mavi"
            disabled={!repoPath}
            title="Start a conversation with an agent in Mavi, the chat view for agents"
            onclick={() => {
              launcherMenuOpen = false;
              composeMaviThread();
            }}
          >
            <MessagesSquare size={13} class="text-accent shrink-0" />
            <span class="truncate">New Mavi Thread</span>
          </button>
        </div>
        <div class="gp-menu-sep my-1"></div>
        <div class="flex flex-col gap-0.5" role="group" aria-label="Sidebar and file explorer">
          <span class="gp-label px-2.5 py-0.5">Sidebar &amp; Explorer</span>
          <button
            type="button"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-launcher-toggle-explorer"
            disabled={!repoPath}
            title="Dock or hide the dedicated Explorer sidebar beside terminal panes (never forces a 3rd split pane)"
            onclick={() => {
              launcherMenuOpen = false;
              toggleExplorerSidebar();
            }}
          >
            <FolderTree size={13} class="text-accent shrink-0" />
            <span class="truncate">{explorerSidebarOpen ? "Hide Explorer" : "Show Explorer"}</span>
          </button>
          <button
            type="button"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-launcher-split-file"
            disabled={!repoPath || (!hasVisibleFilePane && !canCreateKind("file"))}
            title="Open a Files pane (code, Markdown, images) in a side-by-side split"
            onclick={() => {
              launcherMenuOpen = false;
              const err = openFileSplitFor(undefined, null, null, { focus: true });
              if (err) sessionError = err;
            }}
          >
            <Columns2 size={13} class="text-textMuted shrink-0" />
            <span class="truncate">Open Files in Split</span>
          </button>
        </div>
        <div class="gp-menu-sep my-1"></div>
        <div class="flex flex-col gap-0.5" role="group" aria-label="Isolated worktree">
          <button
            type="button"
            class="gp-menu-item text-accent font-medium"
            data-testid="terminal-launcher-new-isolated-agent"
            disabled={!repoPath || !onCreateAgentWorktree || creatingWorktreePreset || !canCreateKind(isolatedAgentKind)}
            title="Auto-create a sibling Git worktree and open an isolated coding agent immediately"
            onclick={() => void launchIsolatedAgentTab(isolatedAgentKind)}
          >
            <GitBranch size={13} class="shrink-0 text-accent" />
            <span class="truncate">New Isolated Agent</span>
          </button>
        </div>
        <div class="gp-menu-sep my-1"></div>
        <div class="flex flex-col gap-0.5" role="group" aria-label="Workspace split presets">
          <span class="gp-label px-2.5 py-0.5">Split presets</span>
          <button
            type="button"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-preset-worktree-agent"
            disabled={!repoPath || !onCreateAgentWorktree || creatingWorktreePreset || tabState.tabs.length + 2 > MAX_STRIP_TABS || $terminalSessions.length + 1 > $terminalSessionLimit}
            title="Provision a fresh sibling Git worktree (CoW caches + the code map) and open an agent + live diff split inside it"
            onclick={() => void openWorktreeAgentPreset()}
          >
            <GitBranch size={13} class="shrink-0 text-accent" />
            <span class="truncate">Isolated Worktree Agent Split…</span>
          </button>
          <button
            type="button"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-run-worktree-action"
            disabled={!repoPath || !onRunWorktreeAction}
            title="Run this worktree's approved worktree hooks run script on a free local port"
            onclick={() => {
              launcherMenuOpen = false;
              const target = tabState.tabs.find((t) => t.id === tabState.activeId)?.checkout || repoPath;
              if (target && onRunWorktreeAction) void onRunWorktreeAction(target);
            }}
          >
            <Play size={13} class="shrink-0 text-ok" />
            <span class="truncate">Run Worktree Script</span>
          </button>
          <button
            type="button"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-preset-shell-pair"
            disabled={!repoPath || tabState.tabs.length + 2 > MAX_STRIP_TABS || $terminalSessions.length + 2 > $terminalSessionLimit}
            title="Open a paired group of two interactive shells side-by-side"
            onclick={openShellPairPreset}
          >
            <LauncherIcon kind="shell" size={13} class="shrink-0" />
            <span class="truncate">New Shell Pair</span>
          </button>
          <button
            type="button"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-preset-agent-shell-pair"
            disabled={!repoPath || tabState.tabs.length + 2 > MAX_STRIP_TABS || $terminalSessions.length + 2 > $terminalSessionLimit}
            title="Open a paired coding agent beside an interactive shell"
            onclick={openAgentShellPairPreset}
          >
            <LauncherIcon kind={presetAgentKind} size={13} class="shrink-0" />
            <span class="truncate">Agent + Shell Pair</span>
          </button>
          <button
            type="button"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-preset-agent-diff"
            disabled={!repoPath || tabState.tabs.length + 2 > MAX_STRIP_TABS || $terminalSessions.length + 1 > $terminalSessionLimit}
            title="Open coding agent beside a live Follow-Agent file/diff split"
            onclick={openAgentDiffPreset}
          >
            <LauncherIcon kind="file" size={13} class="shrink-0" />
            <span class="truncate">Agent + Live Diff</span>
          </button>
          <button
            type="button"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-pair-split-preset"
            disabled={!repoPath || tabState.tabs.length + 2 > MAX_STRIP_TABS || $terminalSessions.length + 2 > $terminalSessionLimit}
            title="Open Claude Code and Antigravity side-by-side in a 50/50 split"
            onclick={openPairSplit}
          >
            <Columns2 size={13} class="shrink-0 text-accent" />
            <span class="truncate">Pair split: Claude + Antigravity</span>
          </button>
          <button
            type="button"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-preset-fullstack"
            disabled={!repoPath || tabState.tabs.length + ($hostPlatform.browser_sessions ? 3 : 2) > MAX_STRIP_TABS || $terminalSessions.length + 2 > $terminalSessionLimit}
            title="Open coding agent left with Shell + Browser stacked on the right"
            onclick={openFullStackPreset}
          >
            <LauncherIcon kind="browser" size={13} class="shrink-0" />
            <span class="truncate">Full-Stack: Agent + Shell + Browser</span>
          </button>
        </div>
      </div>
    {/if}

    {#if tabContextMenu && mode === "shell"}
      {@const ctxTab = tabState.tabs.find((candidate) => candidate.id === tabContextMenu?.tabId)}
      {#if ctxTab}
        {@const ctxInActiveSplitGroup = Boolean(splitRoot && hasPane(splitRoot, ctxTab.id))}
        {@const ctxGroup = findGroupForPane(splitGroups, ctxTab.id)}
        {@const ctxGroupMeta = groupMetaByTabId[ctxTab.id]}
        {@const ctxCanPairWithActive = tabState.tabs.length >= 2 && (splitRoot ? !ctxInActiveSplitGroup : ctxTab.id !== activeId) && leafPaneIds(splitRoot).length < MAX_SPLIT_PANES}
        {@const ctxCanReplaceActive = Boolean(splitRoot && !ctxInActiveSplitGroup)}
        {@const ctxJoinTargets = pairJoinTargets(splitGroups, ctxTab.id).filter((target) => !(ctxCanPairWithActive && target.groupId === activeGroup?.id))}
        {@const canSplitPaneWithNew = Boolean(repoPath && leafPaneIds(ctxGroup?.tree ?? null).length < MAX_SPLIT_PANES && canCreateKind(ctxTab.launcher))}
        {@const ctxKindLabel = ctxTab.launcher === "file" ? "Files" : launcherLabel(ctxTab.launcher)}
        {@const ctxStripIdx = orderedStripTabs.findIndex((candidate) => candidate.id === ctxTab.id)}
        {@const closableOtherIds = orderedStripTabs.filter((candidate) => candidate.id !== ctxTab.id && !candidate.pinned).map((candidate) => candidate.id)}
        {@const closableRightIds = ctxStripIdx >= 0 ? orderedStripTabs.slice(ctxStripIdx + 1).filter((candidate) => !candidate.pinned).map((candidate) => candidate.id) : []}
        {@const endedTabIds = orderedStripTabs.filter((candidate) => tabStatuses[candidate.id] === "exited").map((candidate) => candidate.id)}
        {@const ctxPeerId = ctxGroup ? (splitPeerIds[backendSessionIdByTabId[ctxTab.id] ?? ""]?.[0] ?? null) : null}
        <div
          {@attach focusFirstContextMenuItem}
          use:portal={"body"}
          use:popover={tabContextMenuPopover} out:popoverExit
          data-terminal-tab-context-menu
          data-testid="terminal-tab-context-menu"
          class="fixed w-56 max-w-[calc(100vw-16px)] max-h-[min(28rem,calc(100vh-24px))] overflow-y-auto gp-menu gp-pop p-1 text-meta text-textPrimary"
          style="z-index: {LAYERS.MENU}"
          role="menu"
          aria-label={`Tab actions for ${tabLabel(ctxTab)}`}
          tabindex="-1"
          onkeydown={handleContextMenuKeydown}
        >
          <div class="px-2.5 py-1 flex items-center gap-1.5 text-micro text-textMuted truncate">
            <LauncherIcon kind={ctxTab.launcher} size={11} class="shrink-0" />
            <span class="font-medium text-textPrimary truncate flex-1">{tabLabel(ctxTab)}</span>
            {#if ctxGroupMeta}
              <span class="gp-chip shrink-0 tabular-nums" data-tone={ctxGroup?.id === activeGroup?.id ? "accent" : "neutral"}>
                {ctxGroupMeta.label} #{ctxGroupMeta.slot}
              </span>
            {/if}
          </div>
          <div class="gp-menu-sep my-0.5" role="separator"></div>
          {#if ctxPeerId && repoPath}
            <button
              type="button"
              role="menuitem"
              class="gp-menu-item text-textMuted"
              data-testid="terminal-tab-ctx-message-agent"
              title={`Send a message to ${ctxPeerId} over the agent bus; it arrives through the agent's hooks`}
              onclick={() => {
                const peerId = ctxPeerId;
                const path = repoPath;
                const name = tabLabel(ctxTab);
                closeChrome();
                void messagePaneAgent(path, peerId, name);
              }}
            >
              <Send size={13} class="shrink-0" />
              <span>Message Agent…</span>
            </button>
            <div class="gp-menu-sep my-0.5" role="separator"></div>
          {/if}
          {#if ctxCanPairWithActive}
            <button
              type="button"
              role="menuitem"
              class="gp-menu-item text-textMuted"
              data-testid="terminal-tab-ctx-split-right"
              onclick={() => {
                const targetId = ctxTab.id;
                closeChrome();
                openTabInSplit(targetId, "row", "after");
              }}
            >
              <Columns2 size={13} class="shrink-0" />
              <span>Open in Split Right</span>
            </button>
            <button
              type="button"
              role="menuitem"
              class="gp-menu-item text-textMuted"
              data-testid="terminal-tab-ctx-split-left"
              onclick={() => {
                const targetId = ctxTab.id;
                closeChrome();
                openTabInSplit(targetId, "row", "before");
              }}
            >
              <Columns2 size={13} class="shrink-0" />
              <span>Open in Split Left</span>
            </button>
            <button
              type="button"
              role="menuitem"
              class="gp-menu-item text-textMuted"
              data-testid="terminal-tab-ctx-split-down"
              onclick={() => {
                const targetId = ctxTab.id;
                closeChrome();
                openTabInSplit(targetId, "col", "after");
              }}
            >
              <Rows2 size={13} class="shrink-0" />
              <span>Open in Split Down</span>
            </button>
            <button
              type="button"
              role="menuitem"
              class="gp-menu-item text-textMuted"
              data-testid="terminal-tab-ctx-split-up"
              onclick={() => {
                const targetId = ctxTab.id;
                closeChrome();
                openTabInSplit(targetId, "col", "before");
              }}
            >
              <Rows2 size={13} class="shrink-0" />
              <span>Open in Split Up</span>
            </button>
          {:else}
            <button
              type="button"
              role="menuitem"
              class="gp-menu-item text-textMuted"
              data-testid="terminal-tab-ctx-split-new-right"
              disabled={!canSplitPaneWithNew}
              onclick={() => {
                const targetId = ctxTab.id;
                const launcher = ctxTab.launcher;
                closeChrome();
                void splitPaneWithNewKind(targetId, launcher, "row", "after");
              }}
            >
              <Columns2 size={13} class="shrink-0" />
              <span class="truncate">Split Right with New {ctxKindLabel}</span>
            </button>
            <button
              type="button"
              role="menuitem"
              class="gp-menu-item text-textMuted"
              data-testid="terminal-tab-ctx-split-new-down"
              disabled={!canSplitPaneWithNew}
              onclick={() => {
                const targetId = ctxTab.id;
                const launcher = ctxTab.launcher;
                closeChrome();
                void splitPaneWithNewKind(targetId, launcher, "col", "after");
              }}
            >
              <Rows2 size={13} class="shrink-0" />
              <span class="truncate">Split Down with New {ctxKindLabel}</span>
            </button>
          {/if}
          {#if ctxCanReplaceActive}
            <button
              type="button"
              role="menuitem"
              class="gp-menu-item text-textMuted"
              onclick={() => {
                const targetId = ctxTab.id;
                closeChrome();
                replaceActiveSplitPaneWith(targetId);
              }}
            >
              <SquareTerminal size={13} class="shrink-0" />
              <span>Replace Active Split Pane</span>
            </button>
          {/if}
          {#each ctxJoinTargets as target (target.groupId)}
            <button
              type="button"
              role="menuitem"
              class="gp-menu-item text-textMuted"
              data-testid="terminal-tab-ctx-join-pair"
              data-group-id={target.groupId}
              onclick={() => {
                const tabId = ctxTab.id;
                closeChrome();
                joinPair(tabId, target);
              }}
            >
              <Columns2 size={13} class="shrink-0" />
              <span class="truncate">{ctxGroup ? "Move to" : "Add to"} {target.label}</span>
            </button>
          {/each}
          {#if ctxGroup}
            <button
              type="button"
              role="menuitem"
              class="gp-menu-item text-textMuted"
              data-testid="terminal-tab-ctx-flip-orientation"
              onclick={() => {
                const gId = ctxGroup.id;
                const targetId = ctxTab.id;
                closeChrome();
                flipGroupOrientation(gId, targetId);
              }}
            >
              <RotateCw size={13} class="shrink-0" />
              <span>Flip Split Orientation</span>
            </button>
            <button
              type="button"
              role="menuitem"
              class="gp-menu-item text-textMuted"
              data-testid="terminal-tab-ctx-swap-panes"
              onclick={() => {
                const gId = ctxGroup.id;
                const targetId = ctxTab.id;
                closeChrome();
                swapPaneInGroup(gId, targetId);
              }}
            >
              <Columns2 size={13} class="shrink-0" />
              <span>Swap Split Panes</span>
            </button>
            <button
              type="button"
              role="menuitem"
              class="gp-menu-item text-textMuted"
              data-testid="terminal-tab-ctx-equalize"
              onclick={() => {
                const gId = ctxGroup.id;
                closeChrome();
                equalizeGroupSplits(gId);
              }}
            >
              <Rows2 size={13} class="shrink-0" />
              <span>Equalize Split Sizes</span>
            </button>
            {#if ctxGroup.id === activeGroup?.id}
              <button
                type="button"
                role="menuitem"
                class="gp-menu-item text-textMuted"
                data-testid="terminal-tab-ctx-zoom"
                onclick={() => {
                  const targetId = ctxTab.id;
                  closeChrome();
                  zoomSplitPane(targetId);
                }}
              >
                {#if zoomedPaneId === ctxTab.id}
                  <Minimize2 size={13} class="shrink-0" />
                  <span>Restore Split Panes</span>
                {:else}
                  <Maximize2 size={13} class="shrink-0" />
                  <span>Zoom Pane</span>
                {/if}
              </button>
            {/if}
            <button
              type="button"
              role="menuitem"
              class="gp-menu-item text-textMuted"
              onclick={() => {
                const targetId = ctxTab.id;
                closeChrome();
                removePaneFromSplit(targetId);
              }}
            >
              <Minimize2 size={13} class="shrink-0" />
              <span>Remove from Split</span>
            </button>
          {/if}
          {#if ctxTab.launcher === "file" && !explorerSidebarOpen}
            <button
              type="button"
              role="menuitem"
              class="gp-menu-item text-textMuted"
              data-testid="terminal-tab-dock-explorer-sidebar"
              onclick={() => {
                const targetId = ctxTab.id;
                closeChrome();
                dockFileTabToSidebar(targetId);
              }}
            >
              <FolderTree size={13} class="shrink-0 text-accent" />
              <span>Show in Explorer</span>
            </button>
          {/if}
          <div class="gp-menu-sep my-0.5" role="separator"></div>
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-tab-ctx-duplicate-kind"
            disabled={!repoPath || !canCreateKind(ctxTab.launcher)}
            onclick={() => {
              const launcher = ctxTab.launcher;
              closeChrome();
              void openBeside(launcher);
            }}
          >
            <Plus size={13} class="shrink-0" />
            <span class="truncate">New {ctxKindLabel} Tab</span>
          </button>
          {#if ctxTab.launcher === "claude"}
            <button
              type="button"
              role="menuitem"
              class="gp-menu-item text-textMuted"
              data-testid="terminal-tab-ctx-continue-in-mavi"
              title="Move this conversation to Mavi, with its earlier turns, and end this tab's session"
              onclick={() => {
                const targetId = ctxTab.id;
                closeChrome();
                void moveTabToMavi(targetId);
              }}
            >
              <MessagesSquare size={13} class="shrink-0" />
              <span class="truncate">Continue in Mavi</span>
            </button>
          {/if}
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item text-textMuted"
            onclick={() => {
              const targetId = ctxTab.id;
              closeChrome();
              tabState = toggleTabPinned(tabState, targetId);
            }}
          >
            {#if ctxTab.pinned}
              <PinOff size={13} class="shrink-0" />
              <span>Unpin Tab</span>
            {:else}
              <Pin size={13} class="shrink-0" />
              <span>Pin Tab</span>
            {/if}
          </button>
          {#if ctxTab.launcher !== "browser" && ctxTab.launcher !== "file" && backendSessionIdByTabId[ctxTab.id]}
            {@const ctxProtected = isTabProtected(ctxTab.id)}
            <button
              type="button"
              role="menuitemcheckbox"
              aria-checked={ctxProtected}
              class="gp-menu-item text-textMuted"
              data-testid="terminal-tab-ctx-protect"
              title="A protected session is skipped by Close Other Tabs, Close Tabs to the Right, Close Ended Tabs, Stop children and agent closes. Closing its tab directly still stops it."
              onclick={() => {
                const targetId = ctxTab.id;
                closeChrome();
                void toggleTabProtection(targetId);
              }}
            >
              {#if ctxProtected}
                <LockOpen size={13} class="shrink-0" />
                <span>Remove Protection</span>
              {:else}
                <Lock size={13} class="shrink-0" />
                <span>Protect from Batch Close</span>
              {/if}
            </button>
            {#if !ctxTab.parentSessionId && tabStatuses[ctxTab.id] !== "exited"}
              {@const eligibleParents = tabState.tabs.filter(
                (candidate) =>
                  candidate.id !== ctxTab.id &&
                  isHandoffCapableLauncher(candidate.launcher) &&
                  tabStatuses[candidate.id] !== "exited" &&
                  Boolean(backendSessionIdByTabId[candidate.id]),
              )}
              {#each eligibleParents as parentTab (parentTab.id)}
                <button
                  type="button"
                  role="menuitem"
                  class="gp-menu-item text-textMuted"
                  data-testid="terminal-tab-ctx-grant-parent"
                  onclick={() => {
                    const childId = ctxTab.id;
                    const parentId = parentTab.id;
                    closeChrome();
                    void grantTabToParent(childId, parentId);
                  }}
                >
                  <span class="shrink-0 text-accent">↳</span>
                  <span class="truncate">Grant to {tabLabel(parentTab)}</span>
                </button>
              {/each}
            {/if}
          {/if}
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item text-textMuted"
            onclick={() => {
              const targetId = ctxTab.id;
              closeChrome();
              startInlineRename(targetId, "tab");
            }}
          >
            <Pencil size={13} class="shrink-0" />
            <span>Rename Tab</span>
          </button>
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item text-textMuted"
            disabled={orderedStripTabs[0]?.id === ctxTab.id}
            onclick={() => {
              const targetId = ctxTab.id;
              closeChrome();
              moveTabInStrip(targetId, -1);
            }}
          >
            <ChevronLeft size={13} class="shrink-0" />
            <span>Move Tab Left</span>
          </button>
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item text-textMuted"
            disabled={orderedStripTabs.at(-1)?.id === ctxTab.id}
            onclick={() => {
              const targetId = ctxTab.id;
              closeChrome();
              moveTabInStrip(targetId, 1);
            }}
          >
            <ChevronRight size={13} class="shrink-0" />
            <span>Move Tab Right</span>
          </button>
          {#if ctxTab.launcher !== "browser" && ctxTab.launcher !== "file" && sessions[ctxTab.id]}
            <button
              type="button"
              role="menuitem"
              class="gp-menu-item text-textMuted"
              onclick={() => {
                const targetId = ctxTab.id;
                closeChrome();
                selectTab(targetId);
                void tick().then(() => sessions[targetId]?.openFind());
              }}
            >
              <Search size={13} class="shrink-0" />
              <span>Find in Terminal</span>
            </button>
            <button
              type="button"
              role="menuitem"
              class="gp-menu-item text-textMuted"
              onclick={() => {
                const targetId = ctxTab.id;
                closeChrome();
                sessions[targetId]?.clearScrollback();
              }}
            >
              <Trash size={13} class="shrink-0" />
              <span>Clear Scrollback</span>
            </button>
          {/if}
          <div class="gp-menu-sep my-0.5" role="separator"></div>
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item text-danger"
            onclick={() => {
              const targetId = ctxTab.id;
              closeChrome();
              void requestClose(targetId);
            }}
          >
            <X size={13} class="shrink-0" />
            <span>Close Tab</span>
          </button>
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-tab-ctx-close-others"
            disabled={closableOtherIds.length === 0}
            onclick={() => {
              const targetId = ctxTab.id;
              closeChrome();
              void closeOtherTabs(targetId);
            }}
          >
            <X size={13} class="shrink-0" />
            <span>Close Other Tabs</span>
          </button>
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-tab-ctx-close-right"
            disabled={closableRightIds.length === 0}
            onclick={() => {
              const targetId = ctxTab.id;
              closeChrome();
              void closeTabsToRight(targetId);
            }}
          >
            <ChevronRight size={13} class="shrink-0" />
            <span>Close Tabs to the Right</span>
          </button>
          {#if endedTabIds.length > 0}
            <button
              type="button"
              role="menuitem"
              class="gp-menu-item text-textMuted"
              data-testid="terminal-tab-ctx-close-ended"
              onclick={() => {
                closeChrome();
                void closeEndedTabs();
              }}
            >
              <Trash size={13} class="shrink-0" />
              <span>Close Ended Tabs ({endedTabIds.length})</span>
            </button>
          {/if}
        </div>
      {/if}
    {/if}

    {#if splitContextMenu && mode === "shell"}
      {@const splitMenuDir = splitContextMenu.direction}
      {@const splitMenuPos = splitContextMenu.position}
      {@const canSplitHere = canPlainSplit}
      {@const canSplitCustomHere = Boolean(repoPath && activeId && leafPaneIds(splitRoot).length < MAX_SPLIT_PANES)}
      {@const pairableTabs = orderedStripTabs.filter((candidate) => candidate.id !== activeId && !hasPane(splitRoot, candidate.id)).slice(0, 8)}
      <div
        {@attach focusFirstContextMenuItem}
        use:portal={"body"}
        use:popover={splitContextMenuPopover} out:popoverExit
        data-terminal-split-context-menu
        data-testid="terminal-split-context-menu"
        class="fixed w-60 max-w-[calc(100vw-16px)] max-h-[min(28rem,calc(100vh-24px))] overflow-y-auto gp-menu gp-pop p-1 text-meta text-textPrimary"
        style="z-index: {LAYERS.MENU}"
        role="menu"
        aria-label="Split terminal options"
        tabindex="-1"
        onkeydown={handleContextMenuKeydown}
      >
        <div class="px-1.5 py-1 flex flex-col gap-1">
          <span class="gp-label px-1">Placement</span>
          <div
            class="inline-flex w-full items-center gap-0.5 p-0.5 rounded-lg bg-background/70 border border-border/65"
            role="group"
            aria-label="Split placement direction"
          >
            <button
              type="button"
              class="flex-1 px-1.5 py-0.5 rounded text-micro transition-colors {splitMenuDir === 'row' && splitMenuPos === 'after' ? 'bg-accent/15 text-accent font-medium' : 'text-textMuted hover:text-textPrimary'}"
              aria-pressed={splitMenuDir === "row" && splitMenuPos === "after"}
              data-testid="terminal-split-ctx-place-right"
              onclick={() => {
                if (splitContextMenu) splitContextMenu = { ...splitContextMenu, direction: "row", position: "after" };
              }}
            >Right</button>
            <button
              type="button"
              class="flex-1 px-1.5 py-0.5 rounded text-micro transition-colors {splitMenuDir === 'row' && splitMenuPos === 'before' ? 'bg-accent/15 text-accent font-medium' : 'text-textMuted hover:text-textPrimary'}"
              aria-pressed={splitMenuDir === "row" && splitMenuPos === "before"}
              data-testid="terminal-split-ctx-place-left"
              onclick={() => {
                if (splitContextMenu) splitContextMenu = { ...splitContextMenu, direction: "row", position: "before" };
              }}
            >Left</button>
            <button
              type="button"
              class="flex-1 px-1.5 py-0.5 rounded text-micro transition-colors {splitMenuDir === 'col' && splitMenuPos === 'after' ? 'bg-accent/15 text-accent font-medium' : 'text-textMuted hover:text-textPrimary'}"
              aria-pressed={splitMenuDir === "col" && splitMenuPos === "after"}
              data-testid="terminal-split-ctx-place-down"
              onclick={() => {
                if (splitContextMenu) splitContextMenu = { ...splitContextMenu, direction: "col", position: "after" };
              }}
            >Down</button>
            <button
              type="button"
              class="flex-1 px-1.5 py-0.5 rounded text-micro transition-colors {splitMenuDir === 'col' && splitMenuPos === 'before' ? 'bg-accent/15 text-accent font-medium' : 'text-textMuted hover:text-textPrimary'}"
              aria-pressed={splitMenuDir === "col" && splitMenuPos === "before"}
              data-testid="terminal-split-ctx-place-up"
              onclick={() => {
                if (splitContextMenu) splitContextMenu = { ...splitContextMenu, direction: "col", position: "before" };
              }}
            >Up</button>
          </div>
        </div>
        <div class="gp-menu-sep my-0.5" role="separator"></div>
        <button
          type="button"
          role="menuitem"
          class="gp-menu-item text-textMuted"
          data-testid="terminal-split-ctx-right"
          disabled={!canSplitHere}
          onclick={() => {
            closeChrome();
            void splitActive("row", "after");
          }}
        >
          <Columns2 size={13} class="shrink-0" />
          <span class="truncate">Split Right · {splitWithLabel}</span>
        </button>
        <button
          type="button"
          role="menuitem"
          class="gp-menu-item text-textMuted"
          data-testid="terminal-split-ctx-left"
          disabled={!canSplitHere}
          onclick={() => {
            closeChrome();
            void splitActive("row", "before");
          }}
        >
          <Columns2 size={13} class="shrink-0" />
          <span class="truncate">Split Left · {splitWithLabel}</span>
        </button>
        <button
          type="button"
          role="menuitem"
          class="gp-menu-item text-textMuted"
          data-testid="terminal-split-ctx-down"
          disabled={!canSplitHere}
          onclick={() => {
            closeChrome();
            void splitActive("col", "after");
          }}
        >
          <Rows2 size={13} class="shrink-0" />
          <span class="truncate">Split Down · {splitWithLabel}</span>
        </button>
        <button
          type="button"
          role="menuitem"
          class="gp-menu-item text-textMuted"
          data-testid="terminal-split-ctx-up"
          disabled={!canSplitHere}
          onclick={() => {
            closeChrome();
            void splitActive("col", "before");
          }}
        >
          <Rows2 size={13} class="shrink-0" />
          <span class="truncate">Split Up · {splitWithLabel}</span>
        </button>
        <div class="gp-menu-sep my-0.5" role="separator"></div>
        <span class="gp-label block px-2.5 py-0.5">New Split With…</span>
        {#each dockTabTypes as item (item.kind)}
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item text-textMuted"
            data-testid={`terminal-split-ctx-new-${item.kind}`}
            disabled={!canSplitCustomHere || !canCreateKind(item.kind)}
            onclick={() => {
              const targetId = activeId;
              const kind = item.kind;
              const dir = splitMenuDir;
              const pos = splitMenuPos;
              closeChrome();
              if (targetId) void splitPaneWithNewKind(targetId, kind, dir, pos);
            }}
          >
            <LauncherIcon kind={item.kind} size={13} class="shrink-0" />
            <span class="truncate">New {item.kind === "file" ? "Files pane" : item.label}</span>
          </button>
        {/each}
        {#if pairableTabs.length > 0}
          <div class="gp-menu-sep my-0.5" role="separator"></div>
          <span class="gp-label block px-2.5 py-0.5">Pair With Open Tab…</span>
          <div class="max-h-36 overflow-y-auto">
            {#each pairableTabs as candidate (candidate.id)}
              <button
                type="button"
                role="menuitem"
                class="gp-menu-item text-textMuted"
                data-testid="terminal-split-ctx-pair-tab"
                disabled={leafPaneIds(splitRoot).length >= MAX_SPLIT_PANES}
                onclick={() => {
                  const targetId = candidate.id;
                  const dir = splitMenuDir;
                  const pos = splitMenuPos;
                  closeChrome();
                  openTabInSplit(targetId, dir, pos);
                }}
              >
                <LauncherIcon kind={candidate.launcher} size={12} class="shrink-0" />
                <span class="truncate">{tabLabel(candidate)}</span>
              </button>
            {/each}
          </div>
        {/if}
        {#if activeGroup && splitRoot}
          <div class="gp-menu-sep my-0.5" role="separator"></div>
          <span class="gp-label block px-2.5 py-0.5">Active Split Layout</span>
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-split-ctx-flip"
            onclick={() => {
              const gId = activeGroup.id;
              const paneTarget = activeId;
              closeChrome();
              flipGroupOrientation(gId, paneTarget);
            }}
          >
            <RotateCw size={13} class="shrink-0" />
            <span>Flip Split Orientation</span>
          </button>
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-split-ctx-swap"
            onclick={() => {
              const gId = activeGroup.id;
              const paneTarget = activeId;
              closeChrome();
              swapPaneInGroup(gId, paneTarget);
            }}
          >
            <Columns2 size={13} class="shrink-0" />
            <span>Swap Split Panes</span>
          </button>
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-split-ctx-equalize"
            onclick={() => {
              const gId = activeGroup.id;
              closeChrome();
              equalizeGroupSplits(gId);
            }}
          >
            <Rows2 size={13} class="shrink-0" />
            <span>Equalize Split Sizes</span>
          </button>
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-split-ctx-zoom"
            onclick={() => {
              closeChrome();
              toggleZoomPane();
            }}
          >
            {#if zoomedPaneId}
              <Minimize2 size={13} class="shrink-0" />
              <span>Restore Split Panes</span>
            {:else}
              <Maximize2 size={13} class="shrink-0" />
              <span>Zoom Active Pane</span>
            {/if}
          </button>
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-split-ctx-unsplit"
            onclick={() => {
              closeChrome();
              closeSplit();
            }}
          >
            <Minimize2 size={13} class="shrink-0" />
            <span>Ungroup Split (Keep Tabs)</span>
          </button>
          {#if splitGroups.length > 1}
            <button
              type="button"
              role="menuitem"
              class="gp-menu-item text-textMuted"
              data-testid="terminal-split-ctx-unsplit-all"
              onclick={() => {
                closeChrome();
                ungroupAllPairs();
              }}
            >
              <X size={13} class="shrink-0" />
              <span>Ungroup All Pairs ({splitGroups.length})</span>
            </button>
          {/if}
        {/if}
      </div>
    {/if}

    {#if groupContextMenu && mode === "shell"}
      {@const targetGroup = splitGroups.find((candidate) => candidate.id === groupContextMenu?.groupId)}
      {#if targetGroup}
        {@const targetIdx = splitGroups.indexOf(targetGroup)}
        {@const targetLabel = splitGroupDisplayLabel(targetGroup, targetIdx, splitGroups.length)}
        {@const groupLeaves = leafPaneIds(targetGroup.tree)}
        {@const allGroupPinned = groupLeaves.length > 0 && groupLeaves.every((leafId) => pinnedTabIds.has(leafId))}
        {@const groupSegIdx = tabStripSegments.findIndex((seg) => seg.kind === "group" && seg.group.id === targetGroup.id)}
        <div
          {@attach focusFirstContextMenuItem}
          use:portal={"body"}
          use:popover={groupContextMenuPopover} out:popoverExit
          data-terminal-group-context-menu
          data-testid="terminal-group-context-menu"
          class="fixed w-56 max-w-[calc(100vw-16px)] gp-menu gp-pop p-1 text-meta text-textPrimary"
          style="z-index: {LAYERS.MENU}"
          role="menu"
          aria-label={`Pair actions for ${targetLabel}`}
          tabindex="-1"
          onkeydown={handleContextMenuKeydown}
        >
          <div class="px-2.5 py-1 flex items-center gap-1.5 text-micro text-textMuted truncate">
            <Columns2 size={11} class="shrink-0 text-accent" />
            <span class="font-medium text-textPrimary truncate">{targetLabel}</span>
            <span class="ml-auto text-textMuted shrink-0">{groupLeaves.length} panes</span>
          </div>
          <div class="gp-menu-sep my-0.5" role="separator"></div>
          {#if activeGroup?.id !== targetGroup.id}
            <button
              type="button"
              role="menuitem"
              class="gp-menu-item text-textMuted"
              onclick={() => {
                const gId = targetGroup.id;
                closeChrome();
                activateSplitGroup(gId);
              }}
            >
              <Eye size={13} class="shrink-0 text-accent" />
              <span class="truncate">Switch to {targetLabel}</span>
            </button>
          {/if}
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-group-ctx-rename"
            onclick={() => {
              const gId = targetGroup.id;
              closeChrome();
              startGroupInlineRename(gId);
            }}
          >
            <Pencil size={13} class="shrink-0" />
            <span>Rename Pair…</span>
          </button>
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-group-ctx-flip"
            onclick={() => {
              const gId = targetGroup.id;
              closeChrome();
              flipGroupOrientation(gId);
            }}
          >
            <RotateCw size={13} class="shrink-0" />
            <span>Flip Split Orientation</span>
          </button>
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-group-ctx-swap"
            onclick={() => {
              const gId = targetGroup.id;
              closeChrome();
              swapPaneInGroup(gId);
            }}
          >
            <Columns2 size={13} class="shrink-0" />
            <span>Swap Panes in Pair</span>
          </button>
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-group-ctx-equalize"
            onclick={() => {
              const gId = targetGroup.id;
              closeChrome();
              equalizeGroupSplits(gId);
            }}
          >
            <Rows2 size={13} class="shrink-0" />
            <span>Equalize Split Sizes</span>
          </button>
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-group-ctx-pin-all"
            onclick={() => {
              const gId = targetGroup.id;
              const nextPinned = !allGroupPinned;
              closeChrome();
              setGroupPinned(gId, nextPinned);
            }}
          >
            {#if allGroupPinned}
              <PinOff size={13} class="shrink-0" />
              <span>Unpin All Panes in Pair</span>
            {:else}
              <Pin size={13} class="shrink-0" />
              <span>Pin All Panes in Pair</span>
            {/if}
          </button>
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item text-textMuted"
            disabled={groupSegIdx <= 0}
            onclick={() => {
              const gId = targetGroup.id;
              closeChrome();
              moveGroupInStrip(gId, -1);
            }}
          >
            <ChevronLeft size={13} class="shrink-0" />
            <span>Move Pair Left</span>
          </button>
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item text-textMuted"
            disabled={groupSegIdx < 0 || groupSegIdx >= tabStripSegments.length - 1}
            onclick={() => {
              const gId = targetGroup.id;
              closeChrome();
              moveGroupInStrip(gId, 1);
            }}
          >
            <ChevronRight size={13} class="shrink-0" />
            <span>Move Pair Right</span>
          </button>
          <div class="gp-menu-sep my-0.5" role="separator"></div>
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item text-textMuted"
            data-testid="terminal-group-ctx-ungroup"
            onclick={() => {
              const gId = targetGroup.id;
              closeChrome();
              ungroupPair(gId);
            }}
          >
            <Minimize2 size={13} class="shrink-0" />
            <span>Ungroup Pair (Keep Tabs)</span>
          </button>
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item text-danger"
            data-testid="terminal-group-ctx-close-all"
            onclick={() => {
              const gId = targetGroup.id;
              closeChrome();
              void closePairTabs(gId);
            }}
          >
            <X size={13} class="shrink-0" />
            <span>Close All Tabs in Pair</span>
          </button>
        </div>
      {/if}
    {/if}


    <!-- Notices, the context tray and the strip's popovers: an overlay at the top edge of the
         panes, never a row of the column. Toggling any of them leaves every pane's box, and so
         every grid and PTY size, alone. The wrapper takes no pointer events; its children do. -->
    <div class="relative h-0 shrink-0" style:z-index={LAYERS.SCROLL_CUE} data-terminal-overlay="notices">
      <div class="absolute inset-x-0 top-0 flex flex-col gap-2 px-3 pt-2 pointer-events-none *:pointer-events-auto *:shadow-lg *:max-h-[60vh] *:overflow-y-auto">
      {#if pendingCheckoutGuard && mode === "shell"}
        <div
          class="gp-notice flex items-center justify-between gap-2 flex-wrap"
          data-tone="warn"
          role="status"
          data-testid="terminal-checkout-guard-banner"
        >
          <div class="flex items-center gap-1.5 min-w-0 flex-1">
            <TriangleAlert size={14} class="shrink-0" style="color: var(--gp-notice-ink)" />
            <span class="text-meta text-textPrimary" style="overflow-wrap:anywhere">
              The main worktree is currently held by <strong class="font-semibold text-textPrimary">{pendingCheckoutGuard.occupantLabel}</strong>. Open {pendingCheckoutGuard.requestedLabel} in an isolated worktree to avoid edit collisions.
            </span>
          </div>
          <div class="flex items-center gap-1.5 shrink-0">
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              data-testid="terminal-checkout-guard-worktree"
              disabled={!onCreateAgentWorktree || creatingWorktreePreset}
              onclick={() => void resolveCheckoutGuardInWorktree()}
            >
              Open in New Worktree
            </button>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-testid="terminal-checkout-guard-share"
              onclick={resolveCheckoutGuardInMainCheckout}
            >
              Share Main Worktree
            </button>
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              data-testid="terminal-checkout-guard-dismiss"
              aria-label="Dismiss"
              onclick={() => (pendingCheckoutGuard = null)}
            >✕</button>
          </div>
        </div>
      {/if}
      {#if broadcastInput && broadcastTargets.length >= 2 && mode === "shell"}
        <div
          class="gp-notice text-micro flex items-center justify-between gap-2"
          data-tone="danger"
          role="status"
          data-testid="terminal-broadcast-banner"
        >
          <span class="flex items-center gap-1.5 font-semibold">
            <TriangleAlert size={12} class="shrink-0" />
            <span>BROADCAST INPUT ACTIVE — keystrokes go to {broadcastTargets.length} panes in this split group</span>
          </span>
          <button
            type="button"
            class="gp-btn text-danger border-danger/65"
            data-size="sm"
            onclick={() => (broadcastInput = false)}
          >
            Turn off
          </button>
        </div>
      {/if}
      {#if trayEntries.length > 0}
        <!-- Context tray: file ranges set aside from the Code page. A row of its own under the header,
             so it shows in every section and the header stays one calm row. -->
        <div class="px-3 pb-1 flex items-center shrink-0">
          <span
            class="gp-chip shrink-0 tabular-nums inline-flex items-center gap-1"
            data-tone="accent"
            data-testid="terminal-context-tray"
            title="File ranges set aside in this repository. Kept in memory only: they are gone after a restart."
          >
            <ListPlus size={10} class="shrink-0" />
            {trayEntries.length} {trayEntries.length === 1 ? "reference" : "references"} · {trayBytes(trayEntries)} B
            <button type="button" class="underline cursor-pointer" data-testid="terminal-context-tray-insert" onclick={insertContextTray}>Insert all</button>
            <button type="button" class="underline cursor-pointer" data-testid="terminal-context-tray-clear" onclick={() => repoPath && clearTray(repoPath)}>Clear</button>
          </span>
        </div>
      {/if}
      {#if waitingForCapacity && mode === "shell" && capacityDismissedFor !== waitingForCapacity.title}
        <div class="gp-notice flex items-start gap-1.5" data-tone="warn" role="status" data-testid="terminal-waiting-for-capacity">
          <span class="flex-1">
          {#if stripFull}
            {waitingForCapacity.title} is waiting to open here: this repository's terminal already holds {MAX_STRIP_TABS} tabs. Close ended ones and it opens.
          {:else}
            {waitingForCapacity.title} is waiting to open here: all {$terminalSessionLimit} terminal sessions are in use. Close one in Sessions, or raise the limit in Settings → Agents, and it opens.
          {/if}
          </span>
          <button type="button" class="gp-icon-btn" data-size="sm" aria-label="Dismiss" onclick={() => (capacityDismissedFor = waitingForCapacity?.title ?? null)}>✕</button>
        </div>
      {/if}
      {#if protectionNotice}
        <div class="gp-notice flex items-start gap-1.5" data-tone="warn" role="status" data-testid="terminal-protection-notice">
          <Lock size={13} class="shrink-0 mt-0.5" />
          <span class="flex-1" style="overflow-wrap:anywhere">{protectionNotice}</span>
          <button type="button" class="gp-icon-btn" data-size="sm" aria-label="Dismiss" onclick={() => (protectionNotice = null)}>✕</button>
        </div>
      {/if}
      {#if sessionError}
        <div class="gp-notice flex items-start gap-1.5" data-tone="danger" role="alert" data-testid="terminal-session-error">
          <CircleAlert size={13} class="shrink-0 mt-0.5" />
          <span class="flex-1" style="overflow-wrap:anywhere">{sessionError}</span>
          <button type="button" class="gp-icon-btn" data-size="sm" aria-label="Dismiss" onclick={() => (sessionError = null)}>✕</button>
        </div>
      {/if}
      {#if repoLedgerOffers.length > 0}
        <div
          class="gp-notice flex flex-col gap-1.5"
          data-tone={repoReopenableOffers.length > 0 ? "warn" : "unknown"}
          role="region"
          aria-label="Recoverable agent sessions"
          data-testid="terminal-session-ledger-banner"
        >
          <div class="flex items-center justify-between gap-2 flex-wrap">
            <span class="font-medium text-textPrimary" data-testid="terminal-session-ledger-heading">
              {reopenBannerHeading(repoReopenableOffers.length)}
            </span>
            {#if repoReopenableOffers.length > 1}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="terminal-reopen-all-btn"
                disabled={reopeningAllLedger}
                onclick={() => void handleReopenAllLedgerRows()}
              >
                <RotateCw size={12} /> {reopenBannerHeading(repoReopenableOffers.length)}
              </button>
            {/if}
          </div>
          <ul class="space-y-1 max-h-40 overflow-y-auto">
            {#each offerRows(repoLedgerOffers) as { offer, child } (offer.row_id)}
              {@const rowErr = ledgerRowErrors[offer.row_id] ?? offer.last_error ?? (offer.end_state !== "unreadable" && offer.launcher !== "shell" && !offer.resumable ? offer.reason : null)}
              {@const ledgerTitle = offer.title ? stripTitleSpinner(offer.title).replace(/^[✳✦★•]+\s+/u, "").trim() : ""}
              <li
                class="flex items-start justify-between gap-2 rounded-lg border border-border/65 bg-surface/60 px-2 py-1 text-micro"
                class:ml-4={child}
                data-child={child ? "true" : undefined}
                data-testid="terminal-ledger-row"
                data-end-state={offer.end_state}
              >
                <div class="min-w-0 flex-1 space-y-0.5">
                  <div class="flex items-center gap-1.5 flex-wrap">
                    {#if offer.end_state !== "unreadable"}
                      <LauncherIcon kind={offer.launcher as LauncherKind} size={12} class="shrink-0" />
                    {/if}
                    <span class="font-medium text-textPrimary">
                      {offer.end_state === "unreadable" ? "Corrupt ledger entry" : launcherLabel(offer.launcher as LauncherKind)}
                    </span>
                    {#if ledgerTitle && !isGenericLauncherTitle(ledgerTitle, offer.launcher as TabKind)}
                      <span class="text-textPrimary truncate max-w-64" data-testid="terminal-ledger-row-title" title={ledgerTitle}>
                        “{ledgerTitle}”
                      </span>
                    {/if}
                    <span class="gp-chip" data-tone={offer.end_state === "unreadable" ? "danger" : "neutral"}>
                      {describeEndState(offer.end_state, offer.signal)}
                    </span>
                    {#if offer.launcher === "shell"}
                      <span class="text-textMuted" data-testid="terminal-ledger-not-restorable">not restorable</span>
                    {:else if offer.end_state === "unreadable"}
                      <span class="text-danger" data-testid="terminal-ledger-unreadable">unreadable</span>
                    {/if}
                    {#if offer.mode}
                      <span class="font-mono text-textMuted">{offer.mode}</span>
                    {/if}
                  </div>
                  {#if offer.cwd}
                    <div class="font-mono text-textMuted truncate" title={offer.cwd}>{offer.cwd}</div>
                  {/if}
                  {#if rowErr}
                    <div class="text-danger" role="alert" data-testid="terminal-ledger-row-error" style="overflow-wrap:anywhere">
                      {rowErr}
                    </div>
                  {/if}
                </div>
                <div class="flex items-center gap-1 shrink-0">
                  {#if offer.resumable}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-testid="terminal-ledger-reopen-btn"
                      disabled={reopeningAllLedger || reopeningLedgerRowId === offer.row_id}
                      onclick={() => void handleReopenLedgerRow(offer)}
                    >
                      <RotateCw size={11} /> Reopen
                    </button>
                  {/if}
                  <button
                    type="button"
                    class="gp-icon-btn"
                    data-size="sm"
                    data-testid="terminal-ledger-dismiss-btn"
                    aria-label="Dismiss session offer"
                    title="Dismiss"
                    onclick={() => void handleDismissLedgerRow(offer.row_id)}
                  >✕</button>
                </div>
              </li>
            {/each}
          </ul>
        </div>
      {/if}
        {#if sessionSearchOpen && mode === "shell"}
          <div class="terminal-popover px-3 py-2 bg-surface" aria-label="Find terminal session">
            <input
              bind:this={sessionSearchInput}
              type="search"
              aria-label="Search this repository's terminals"
              placeholder="Search this repository's terminals"
              bind:value={sessionQuery}
              maxlength="128"
              onkeydown={handleSessionSearchKey}
              class="gp-field w-full mb-1.5"
            />
            <div class="max-h-40 overflow-auto" role="listbox" aria-label="Matching terminals">
              {#each filteredTabs as tab, index (tab.id)}
                {@const display = tabDisplayTitle(tab, effectiveAgentStatuses[tab.id], tabBrowserStates[tab.id])}
                {@const splitSlot = splitSlotByTabId[tab.id]}
                {@const groupMeta = groupMetaByTabId[tab.id]}
                <button
                  type="button"
                  role="option"
                  aria-selected={index === sessionHighlight}
                  class="flex w-full items-center gap-2 py-0.5 px-1 rounded text-left {index === sessionHighlight ? 'bg-accent/15 text-textPrimary' : 'text-textMuted hover:bg-surfaceHover'}"
                  onclick={() => chooseSearchedTab(tab.id)}
                >
                  <LauncherIcon kind={tab.launcher} size={12} />
                  <span class="flex-1 min-w-0 truncate">
                    {display.primary}{#if display.secondary}<span class="text-textMuted"> · {display.secondary}</span>{/if}
                  </span>
                  <span class="shrink-0 text-micro">{launcherLabel(tab.launcher)}{#if tab.id === tabState.activeId} · Active{/if}{#if groupMeta} · {groupMeta.label} #{groupMeta.slot}{:else if splitSlot} · Pane #{splitSlot}{/if}{#if tabStatuses[tab.id] === "exited"} · Ended{:else if tabStatuses[tab.id] === "error"} · Error{/if}{#if unread.has(tab.id)} · Unread{/if}</span>
                </button>
              {:else}
                <span class="text-textMuted">No terminals match.</span>
              {/each}
            </div>
          </div>
        {/if}
        {#if tabOptions && mode === "shell" && activeId}
          <form class="terminal-popover px-3 py-1.5 flex flex-wrap items-center gap-2 bg-surface" onsubmit={saveTabName}>
            <input aria-label="Terminal tab name" bind:value={renameValue} maxlength="64" placeholder="Use automatic title" class="gp-field min-w-0 w-36" />
            <button type="submit" class="gp-btn" data-size="sm">Rename</button>
            {#if activeTab}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="terminal-tab-pin-toggle"
                aria-pressed={Boolean(activeTab.pinned)}
                title={activeTab.pinned ? "Unpin tab so background tab clicks can replace its split slot" : "Pin tab in split so selecting background tabs will not evict it"}
                onclick={() => {
                  if (activeId) tabState = toggleTabPinned(tabState, activeId);
                }}
              >
                {#if activeTab.pinned}<PinOff size={11} /> Unpin{:else}<Pin size={11} /> Pin{/if}
              </button>
            {/if}
            {#if activeGroup}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="terminal-options-ungroup-btn"
                onclick={() => {
                  ungroupPair(activeGroup.id);
                  tabOptions = false;
                }}
              >
                Ungroup pair
              </button>
            {/if}
            <button type="button" class="gp-icon-btn" aria-label="Move terminal tab left" disabled={orderedStripTabs[0]?.id === activeId} onclick={() => activeId && moveTabInStrip(activeId, -1)}><ChevronLeft size={13} /></button>
            <button type="button" class="gp-icon-btn" aria-label="Move terminal tab right" disabled={orderedStripTabs.at(-1)?.id === activeId} onclick={() => activeId && moveTabInStrip(activeId, 1)}><ChevronRight size={13} /></button>
            {#if !activeIsNonTerminal}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="terminal-tab-opt-copy-on-select"
                aria-pressed={$interfaceStore.terminalCopyOnSelect}
                title="Copy selected terminal text to the clipboard as soon as selection finishes"
                onclick={() => {
                  interfaceStore.setTerminalCopyOnSelect(!$interfaceStore.terminalCopyOnSelect);
                }}
              >
                Select-to-Copy: {$interfaceStore.terminalCopyOnSelect ? "On" : "Off"}
              </button>
              {#if activeLauncher && activeLauncher !== "shell"}
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-testid="terminal-tab-opt-agent-composer"
                  aria-pressed={$interfaceStore.terminalAgentComposer}
                  title="Show a prompt box under agent terminals, where dictation and proofreading tools can edit a prompt before it is sent"
                  onclick={() => {
                    interfaceStore.setTerminalAgentComposer(!$interfaceStore.terminalAgentComposer);
                  }}
                >
                  Prompt box: {$interfaceStore.terminalAgentComposer ? "On" : "Off"}
                </button>
              {/if}
              <select aria-label="Terminal output actions" onchange={outputAction} class="gp-select">
                <option value="">Output actions</option><option value="selection">Copy selection</option><option value="copy-md">Copy as Markdown</option><option value="last-copy">Copy last command output</option><option value="last-cmd">Copy last command</option><option value="run-last-new-shell">Run in new split shell</option><option value="last-split">Open last output in split</option><option value="copy">Copy retained output</option><option value="export">Export retained output…</option>
              </select>
            {/if}
          </form>
        {/if}
      </div>
    </div>

    <div class="flex-1 min-h-0 min-w-0 flex overflow-hidden" class:hidden={mode !== "shell"}>
      {#if explorerSidebarOpen && repoPath}
        <aside
          bind:this={explorerAsideEl}
          data-testid="terminal-explorer-sidebar"
          aria-label="Terminal file explorer sidebar"
          style:width={`${explorerSidebarWidth}px`}
          class="gp-float-card shrink-0 flex flex-col min-h-0 max-w-[45%] overflow-hidden"
          ondblclick={(event) => {
            if (onOpenExplorerPage && opensExplorerPage(event)) onOpenExplorerPage();
          }}
          onpointerdowncapture={(event) => {
            lastExplorerMod = { altKey: event.altKey, metaOrCtrlKey: event.metaKey || event.ctrlKey };
          }}
        >
          <div class="flex-1 min-h-0 overflow-hidden">
            <ExplorerRail
              repoPath={dockTreeCheckout}
              selectedFile={activeExplorerFile}
              revealRequest={$treeRevealRequest}
              onSelectFile={(p) => openFromExplorerSidebar(p, null, null)}
              onPinFile={(p) => openFromExplorerSidebar(p, null, null, true)}
              onSelectMatch={(p, line, col) => openFromExplorerSidebar(p, line, col)}
              openTarget={{
                testidPrefix: "terminal-explorer",
                targets: onOpenInCodeView ? DOCK_OPEN_TARGETS_WITH_CODE : DOCK_OPEN_TARGETS,
                titles: {
                  auto: "Auto: files clicked here open beside the terminal; from the sidebar they follow the last surface you used. The setting is shared with the sidebar Explorer",
                  tab: `Open clicked files in a Files tab (or update an already-visible file pane) without adding a 3rd split pane · Alt+Click splits · ${codeViewClick} opens in Code view`,
                  split: `Open clicked files side-by-side in split view · ${codeViewClick} opens in Code view`,
                  code: `Open clicked files in the full Code view · ${codeViewClick} opens a Files tab · Alt+Click splits`,
                },
              }}
            >
              {#snippet headerActions()}
                {#if activeExplorerFile}
                  <button
                    type="button"
                    class="gp-icon-btn"
                    data-size="sm"
                    data-testid="terminal-explorer-send-file"
                    aria-label={`Send @${activeExplorerFile} to session`}
                    title={`Attach @${activeExplorerFile} to active agent or shell`}
                    onclick={() => activeExplorerFile && sendReferenceToAgent(`@${activeExplorerFile} `)}
                  >
                    <Send size={12} />
                  </button>
                {/if}
                {#if onOpenExplorerPage}
                  <button
                    type="button"
                    class="gp-icon-btn"
                    data-size="sm"
                    data-testid="terminal-explorer-open-page"
                    aria-label="Open the Explorer page"
                    title="Open the Explorer page · or double-click empty space in this sidebar"
                    onclick={onOpenExplorerPage}
                  >
                    <Maximize2 size={12} />
                  </button>
                {/if}
                <PaneResizeMenu
                  label="Resize file explorer sidebar"
                  value={explorerSidebarWidth}
                  min={TERMINAL_EXPLORER_WIDTH_MIN}
                  max={TERMINAL_EXPLORER_WIDTH_MAX}
                  defaultValue={TERMINAL_EXPLORER_WIDTH_DEFAULT}
                  step={24}
                  orientation="horizontal"
                  align="end"
                  testid="terminal-explorer-resize-menu"
                  onChange={(next) => terminalExplorerSidebar.setWidth(next)}
                />
                <button
                  type="button"
                  class="gp-icon-btn"
                  data-size="sm"
                  aria-label="Close file explorer sidebar"
                  title="Hide the Explorer beside your sessions"
                  onclick={toggleExplorerSidebar}
                >
                  <PanelLeftClose size={12} />
                </button>
              {/snippet}
            </ExplorerRail>
          </div>
        </aside>
        <!-- Justified: WAI-ARIA 1.2 Window Splitter pattern requires a focusable separator with arrow-key resizing; Svelte's static check classifies role="separator" as non-interactive. -->
        <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
        <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
        <div
          role="separator"
          tabindex="0"
          aria-orientation="vertical"
          aria-label="Resize file explorer sidebar (double-click to reset)"
          aria-valuenow={explorerSidebarWidth}
          aria-valuemin={TERMINAL_EXPLORER_WIDTH_MIN}
          aria-valuemax={TERMINAL_EXPLORER_WIDTH_MAX}
          data-testid="terminal-explorer-sidebar-sash"
          class="w-1.5 shrink-0 flex items-center justify-center cursor-col-resize select-none group"
          onpointerdown={startExplorerResize}
          ondblclick={() => {
            terminalExplorerSidebar.setWidth(TERMINAL_EXPLORER_WIDTH_DEFAULT);
          }}
          onkeydown={handleExplorerSashKeydown}
        >
          <span class="pointer-events-none w-px h-full transition-colors bg-border group-hover:bg-accent/70 group-hover:w-0.5 group-focus-visible:bg-accent"></span>
        </div>
      {/if}
    <div bind:this={panesViewportEl} class="terminal-panes flex-1 min-h-0 min-w-0 relative" data-split={splitRoot !== null ? "true" : "false"}>
      <!-- Pane boxes are fractions of this canvas, which is never shorter
           than every pane's minimum: a short dock scrolls its panes instead
           of squeezing a split to grids with no rows. Sash drags measure it. -->
      <div bind:this={panesContainerEl} class="terminal-panes-canvas relative h-full" style:min-height={`${paneCanvasMinHeight}px`}>
      {#if !repoPath}
        <div class="h-full flex items-center justify-center text-textMuted text-xs">
          Open a repository to start a shell.
        </div>
      {:else if tabState.tabs.length === 0}
        <div class="h-full flex flex-col items-center justify-center gap-3 text-textMuted text-xs">
          <span>No sessions open.</span>
          <div class="flex flex-wrap items-center justify-center gap-2 px-4">
            {#each sessionTypes as launcher (launcher.kind)}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid={`terminal-empty-launch-${launcher.kind}`}
                data-terminal-new-browser={launcher.kind === "browser" ? "" : undefined}
                disabled={!canCreateKind(launcher.kind) || (shouldLaunchInWorktree(launcher.kind) && creatingWorktreePreset)}
                title={capacityTitleFor(launcher.kind)}
                onclick={() => {
                  if (shouldLaunchInWorktree(launcher.kind)) {
                    void launchAgentInWorktree(launcher.kind);
                  } else {
                    newTab(launcher.kind);
                  }
                }}
              >
                <LauncherIcon kind={launcher.kind} size={12} /> {launcher.label}
              </button>
            {/each}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-testid="terminal-empty-launch-file"
              disabled={!canCreateKind("file")}
              title={capacityTitleFor("file")}
              onclick={() => void openBeside("file")}
            >
              <LauncherIcon kind="file" size={12} /> Explorer
            </button>
          </div>
        </div>
      {:else}
        {#each tabState.tabs as tab (tab.id)}
          <!-- Absolute so hidden siblings keep their box: a session laid out
               at zero height would have its xterm reflow to a 1-row grid and
               tell the shell about it. -->
          {@const isVisiblePane = splitIds ? splitIds.includes(tab.id) : tab.id === tabState.activeId}
          {@const isFocusedPane = tab.id === tabState.activeId}
          {@const paneSlot = splitSlotByTabId[tab.id]}
          {@const paneDisplay = tabDisplayTitle(tab, effectiveAgentStatuses[tab.id], tabBrowserStates[tab.id])}
          {@const paneOscBadge = oscStatusBadge(effectiveAgentStatuses[tab.id])}
          {@const paneSubdirRaw = tab.startDir ? relativeToRepo(tab.startDir, tab.checkout ?? repoPath ?? "") : null}
          {@const paneSubdir = paneSubdirRaw && paneSubdirRaw !== "." ? paneSubdirRaw : null}
          {@const paneCheckout = tab.checkout ? (tab.checkout.split(/[\\/]/).filter(Boolean).pop() ?? tab.checkout) : null}
          {@const paneLocation = paneCheckout ?? paneSubdir}
          {@const isRenamingThisPane = inlineRenameTabId === tab.id && inlineRenameSurface === "pane"}
          <div
            use:paneDropZone={tab.id}
            class="terminal-pane absolute overflow-hidden flex flex-col {splitRoot && !zoomedPaneId ? (isFocusedPane ? 'ring-1 ring-inset ring-accent/65' : 'ring-1 ring-inset ring-border/35') : ''}"
            style={paneBoxStyle(tab.id)}
            data-pane-id={tab.id}
            data-split-active={splitRoot && isFocusedPane ? "true" : "false"}
            class:hidden={!isVisiblePane && !warming.has(tab.id)}
            class:invisible={!isVisiblePane && warming.has(tab.id)}
            inert={!isVisiblePane && warming.has(tab.id)}
            onfocusin={() => { if (activeId !== tab.id) selectTab(tab.id); }}
            onpointerdown={(event) => {
              if (splitRoot && activeId !== tab.id) {
                selectTab(tab.id, false, {
                  preserveFocus: shouldPreserveFocusOnPanePointerDown(event.target),
                });
              }
            }}
            ondragover={(event) => {
              if (draggedTabId) {
                if (draggedTabId === tab.id) return;
                const hint = resolveTabDropZone(event, tab.id);
                if (!hint) return;
                if (hint.mode !== "swap" && !hasPane(splitRoot, draggedTabId) && leafPaneIds(splitRoot).length >= MAX_SPLIT_PANES) return;
                event.preventDefault();
                if (event.dataTransfer) event.dataTransfer.dropEffect = "move";
                tabDropHint = hint;
                return;
              }
              const inApp = terminalDropZones.currentInAppDrag();
              const isFileDrag = Boolean(
                inApp || event.dataTransfer?.types.includes("application/x-waylode-filepath"),
              );
              if (!isFileDrag) return;
              event.preventDefault();
              if (event.dataTransfer) event.dataTransfer.dropEffect = "copy";
              const el = event.currentTarget;
              if (!(el instanceof HTMLElement)) return;
              const allowEdges = Boolean(inApp?.filesOnly && canEdgeSplitDrop(inApp.paths, tab.id));
              const region = classifyDropRegion(
                { x: event.clientX, y: event.clientY },
                el.getBoundingClientRect(),
                allowEdges,
              );
              fileDropHint = region ? { paneId: tab.id, region } : null;
            }}
            ondragleave={(event) => {
              if (event.currentTarget instanceof HTMLElement && event.currentTarget.contains(event.relatedTarget as Node | null)) {
                return;
              }
              if (tabDropHint?.paneId === tab.id) tabDropHint = null;
              if (fileDropHint?.paneId === tab.id) fileDropHint = null;
            }}
            ondrop={(event) => {
              if (draggedTabId) {
                if (draggedTabId === tab.id) return;
                const hint = resolveTabDropZone(event, tab.id);
                if (!hint || (hint.mode !== "swap" && !hasPane(splitRoot, draggedTabId) && leafPaneIds(splitRoot).length >= MAX_SPLIT_PANES)) {
                  draggedTabId = null;
                  tabDropHint = null;
                  return;
                }
                event.preventDefault();
                const moving = draggedTabId;
                draggedTabId = null;
                tabDropHint = null;
                tabStripDropHint = null;
                zoomedPaneId = null;
                if (hint.mode === "swap") {
                  if (!splitRoot) {
                    selectTab(moving);
                  } else if (hasPane(splitRoot, moving) && hasPane(splitRoot, tab.id)) {
                    const swapped = swapPanes(splitRoot, moving, tab.id);
                    applyGroupsAndCoLocate(
                      upsertSplitGroup(splitGroups, swapped, {
                        groupId: activeGroup?.id,
                        name: activeGroup?.name,
                        activePaneId: moving,
                      }),
                      activateTab(tabState, moving),
                    );
                  } else if (hasPane(splitRoot, tab.id)) {
                    const baseGroups = removePaneFromGroups(splitGroups, moving);
                    const refreshedTarget = findGroupForPane(baseGroups, tab.id);
                    const baseTree = refreshedTarget?.tree ?? splitRoot;
                    let nextTree: SplitNode | null = baseTree;
                    if (pinnedTabIds.has(tab.id)) {
                      const choice = chooseSplitReplacementSlot(baseTree, tab.id, pinnedTabIds);
                      if (choice?.mode === "replace") nextTree = replacePane(baseTree, choice.targetPaneId, moving);
                      else if (choice?.mode === "split") nextTree = splitPane(baseTree, choice.anchorPaneId, moving, "row", "after", 0.5);
                      else {
                        sessionError = "That split pane is pinned and all 8 split slots are full — unpin or remove a pane first.";
                        return;
                      }
                    } else {
                      nextTree = replacePane(baseTree, tab.id, moving);
                    }
                    applyGroupsAndCoLocate(
                      upsertSplitGroup(baseGroups, nextTree, {
                        groupId: refreshedTarget?.id ?? activeGroup?.id,
                        name: refreshedTarget?.name ?? activeGroup?.name,
                        activePaneId: moving,
                      }),
                      activateTab(tabState, moving),
                    );
                  }
                } else {
                  const baseGroups = removePaneFromGroups(splitGroups, moving);
                  const refreshedTarget = findGroupForPane(baseGroups, tab.id);
                  const nextTree = movePaneToSplit(
                    refreshedTarget?.tree ?? null,
                    moving,
                    tab.id,
                    hint.direction,
                    hint.position,
                  );
                  applyGroupsAndCoLocate(
                    upsertSplitGroup(baseGroups, nextTree, {
                      groupId: refreshedTarget?.id,
                      name: refreshedTarget?.name,
                      activePaneId: moving,
                    }),
                    activateTab(tabState, moving),
                  );
                }
                return;
              }
              const inApp = terminalDropZones.currentInAppDrag();
              const transferred = event.dataTransfer?.getData("application/x-waylode-filepath")?.trim();
              const paths = inApp?.paths ?? (transferred ? [transferred] : []);
              if (paths.length === 0) return;
              event.preventDefault();
              const el = event.currentTarget;
              const filesOnly = inApp?.filesOnly ?? true;
              const allowEdges = Boolean(filesOnly && canEdgeSplitDrop(paths, tab.id));
              const region =
                el instanceof HTMLElement
                  ? classifyDropRegion(
                      { x: event.clientX, y: event.clientY },
                      el.getBoundingClientRect(),
                      allowEdges,
                    )
                  : "center";
              fileDropHint = null;
              terminalDropZones.endInAppDrag();
              handleFileDropOnPane(tab.id, paths, region ?? "center", filesOnly);
            }}
            role="tabpanel"
            tabindex="-1"
            id={`terminal-pane-${tab.id}`}
            aria-labelledby={`terminal-tab-${tab.id}`}
            aria-label={tabLabel(tab)}
          >
            {#if splitRoot}
              <!-- Justified: a drag handle and context-menu surface for the pane. The
                   focusable controls (rename input, buttons) sit inside it, and dragstart
                   declines when the event comes from one of them. -->
              <!-- svelte-ignore a11y_no_static_element_interactions -->
              <div
                class="h-7 shrink-0 px-2 flex items-center gap-1.5 min-w-0 select-none text-micro transition-colors {isRenamingThisPane ? '' : 'cursor-grab active:cursor-grabbing'} {isFocusedPane ? 'bg-accent/10 text-textPrimary' : 'bg-surface/80 text-textMuted'}"
                data-testid="terminal-split-pane-header"
                tabindex="-1"
                data-pane-focused={isFocusedPane ? "true" : "false"}
                data-pane-pinned={tab.pinned ? "true" : "false"}
                draggable={!isRenamingThisPane}
                ondragstart={(event) => {
                  if (event.target instanceof HTMLElement && event.target.closest("button, input")) {
                    event.preventDefault();
                    return;
                  }
                  draggedGroupId = null;
                  draggedTabId = tab.id;
                  event.dataTransfer?.setData("application/x-waylode-terminal-tab", tab.id);
                  if (event.dataTransfer) event.dataTransfer.effectAllowed = "move";
                }}
                ondragend={() => {
                  draggedTabId = null;
                  draggedGroupId = null;
                  tabDropHint = null;
                }}
                ondblclick={(event) => {
                  if (event.target instanceof HTMLElement && event.target.closest("button, input, [data-testid='terminal-split-pane-title']")) {
                    return;
                  }
                  zoomSplitPane(tab.id);
                }}
                oncontextmenu={(event) => {
                  if (isRenamingThisPane) return;
                  if (event.target instanceof HTMLElement && event.target.closest("input")) return;
                  openTabContextMenu(tab.id, event, event.currentTarget as HTMLElement);
                }}
              >
                <span
                  aria-hidden="true"
                  class="w-1.5 h-1.5 rounded-full shrink-0 {isFocusedPane ? 'bg-accent' : 'bg-border'}"
                ></span>
                {#if paneSlot}
                  <span class="font-mono tabular-nums shrink-0 {isFocusedPane ? 'text-accent font-semibold' : 'text-textMuted'}">
                    #{paneSlot}
                  </span>
                {/if}
                <LauncherIcon kind={tab.launcher} size={11} class="shrink-0" />
                {#if tab.parentSessionId}
                  <span class="text-accent shrink-0" title={parentTitleForTab(tab) ? `Child of ${parentTitleForTab(tab)}` : "Child session spawned by parent agent"}>↳</span>
                {/if}
                {#if isRenamingThisPane}
                  <input
                    bind:this={inlineRenameInput}
                    bind:value={inlineRenameDraft}
                    data-inline-rename
                    data-testid="terminal-inline-rename-input"
                    aria-label="Rename split pane"
                    maxlength="64"
                    class="gp-field h-5 px-1.5 py-0 min-w-16 w-36 text-micro"
                    onpointerdown={(event) => event.stopPropagation()}
                    onclick={(event) => event.stopPropagation()}
                    onkeydown={(event) => {
                      if (isImeComposition(event)) return;
                      event.stopPropagation();
                      if (event.key === "Enter") {
                        event.preventDefault();
                        commitInlineRename(tab.id, true);
                      } else if (event.key === "Escape") {
                        event.preventDefault();
                        cancelInlineRename(true);
                      }
                    }}
                    onblur={() => commitInlineRename(tab.id)}
                  />
                {:else}
                  <span
                    data-testid="terminal-split-pane-title"
                    class="split-pane-primary truncate min-w-8 {isFocusedPane ? 'font-semibold text-textPrimary' : 'font-medium text-textMuted'}"
                    title={`${launcherLabel(tab.launcher)} — ${paneDisplay.fullTitle} (double-click to rename)`}
                    ondblclick={(event) => {
                      event.stopPropagation();
                      startInlineRename(tab.id, "pane");
                    }}
                  >
                    {paneDisplay.primary}
                  </span>
                {/if}
                {#if paneDisplay.secondary}
                  <span class="split-pane-secondary truncate max-w-36 text-textMuted">· {paneDisplay.secondary}</span>
                {/if}
                {#if paneLocation}
                  <span
                    class="split-pane-location px-1 rounded border border-border/65 bg-surface font-mono text-textMuted truncate max-w-28 shrink-0"
                    title={tab.checkout ?? paneSubdir ?? undefined}
                  >
                    {paneLocation}
                  </span>
                {/if}
                {#if tabStatuses[tab.id] === "exited"}
                  <span class="text-textMuted shrink-0">· Ended</span>
                {:else if tabStatuses[tab.id] === "error"}
                  <span class="text-danger shrink-0">· Error</span>
                {:else if paneOscBadge}
                  <span class="shrink-0 {paneOscBadge.cls}" title={effectiveAgentStatuses[tab.id]?.detail ?? paneOscBadge.label}>
                    · {paneOscBadge.label}
                  </span>
                {/if}
                <span class="flex-1"></span>
                {#if zoomedPaneId === tab.id && hiddenSplitSummary.badgeLabel}
                  <button
                    type="button"
                    class="gp-chip shrink-0 cursor-pointer"
                    data-tone={hiddenSplitSummary.tone ?? "accent"}
                    data-testid="terminal-zoomed-hidden-alert"
                    onpointerdown={(event) => event.stopPropagation()}
                    onclick={(event) => {
                      event.stopPropagation();
                      revealHiddenSplitUrgent();
                    }}
                    title="Hidden split sibling activity — click to restore split panes and show"
                  >
                    {hiddenSplitSummary.badgeLabel}
                  </button>
                {/if}
                {#if isFocusedPane}
                  <span class="split-pane-active-marker gp-chip shrink-0" data-tone="accent" data-testid="terminal-split-active-badge">
                    Active
                  </span>
                {/if}
                {#if splitRoot && zoomedPaneId !== tab.id}
                  {@const splitResize = findSplitPaneResizeInfo(splitRoot, tab.id)}
                  {#if splitResize}
                    <PaneResizeMenu
                      label={splitResize.direction === "row"
                        ? `Resize ${tabLabel(tab)} pane width`
                        : `Resize ${tabLabel(tab)} pane height`}
                      value={Math.round(splitResize.paneFraction * 100)}
                      min={15}
                      max={85}
                      defaultValue={50}
                      compactValue={35}
                      wideValue={65}
                      step={5}
                      unit="%"
                      orientation={splitResize.direction === "row" ? "horizontal" : "vertical"}
                      align="end"
                      testid="terminal-split-resize-menu"
                      onChange={(next) => {
                        if (!splitRoot) return;
                        setActiveSplitTree(
                          resizeBranch(
                            splitRoot,
                            splitResize.branchId,
                            splitBranchRatioForPanePercent(splitResize.side, next),
                          ),
                        );
                      }}
                      onReset={() => {
                        if (!splitRoot) return;
                        setActiveSplitTree(equalizeSplits(splitRoot, splitResize.branchId));
                      }}
                    />
                  {/if}
                {/if}
                <button
                  type="button"
                  class="gp-icon-btn shrink-0 {tab.pinned ? 'text-accent bg-accent/15' : ''}"
                  data-size="sm"
                  data-testid="terminal-split-pin-btn"
                  aria-pressed={Boolean(tab.pinned)}
                  onpointerdown={(event) => event.stopPropagation()}
                  onclick={(event) => {
                    event.stopPropagation();
                    tabState = toggleTabPinned(tabState, tab.id);
                  }}
                  aria-label={tab.pinned ? `Unpin ${tabLabel(tab)} pane` : `Pin ${tabLabel(tab)} pane`}
                  title={tab.pinned ? "Pinned in split — background tab selection will not evict this pane" : "Pin pane so selecting background tabs will not evict it"}
                >
                  {#if tab.pinned}
                    <PinOff size={11} />
                  {:else}
                    <Pin size={11} />
                  {/if}
                </button>
                <button
                  type="button"
                  class="gp-icon-btn shrink-0"
                  data-size="sm"
                  onpointerdown={(event) => event.stopPropagation()}
                  onclick={(event) => {
                    event.stopPropagation();
                    zoomSplitPane(tab.id);
                  }}
                  aria-label={zoomedPaneId === tab.id ? `Restore ${tabLabel(tab)} split size` : `Zoom ${tabLabel(tab)} pane`}
                  title={zoomedPaneId === tab.id ? "Restore split panes (or double-click header)" : "Zoom this pane (or double-click header)"}
                >
                  {#if zoomedPaneId === tab.id}
                    <Minimize2 size={11} />
                  {:else}
                    <Maximize2 size={11} />
                  {/if}
                </button>
                <button
                  type="button"
                  class="gp-icon-btn shrink-0"
                  data-size="sm"
                  onpointerdown={(event) => event.stopPropagation()}
                  onclick={(event) => {
                    event.stopPropagation();
                    removePaneFromSplit(tab.id);
                  }}
                  aria-label={`Remove ${tabLabel(tab)} from split`}
                  title="Keep session running in background tab and remove from split view"
                >
                  <X size={11} />
                </button>
              </div>
            {/if}
            {#if rateLimitResumeStore.forSession(backendSessionIdByTabId[tab.id])}
              {@const paneResume = rateLimitResumeStore.forSession(backendSessionIdByTabId[tab.id])!}
              <div
                class="terminal-rate-limit-strip shrink-0 px-2.5 py-1 flex items-center gap-2 text-micro bg-warn/10 text-textPrimary"
                data-testid="terminal-rate-limit-strip"
                role="status"
                aria-live="polite"
              >
                <Clock size={12} class="text-warn shrink-0" aria-hidden="true" />
                <span class="truncate min-w-0">
                  <span class="font-medium text-warn">{providerLabel(paneResume.provider)}</span>
                  · Auto-resume in
                  <span class="font-mono tabular-nums font-semibold text-warn">{formatCountdown(paneResume.resume_at_ms, rateLimitNow)}</span>
                  <span class="text-textMuted"> · Resume {paneResume.attempt}/{paneResume.max_attempts}</span>
                </span>
                <span class="flex-1"></span>
                <button
                  type="button"
                  class="gp-btn shrink-0"
                  data-size="sm"
                  data-variant="secondary"
                  data-testid="terminal-rate-limit-resume-now"
                  onclick={() => void rateLimitResumeStore.resumeNow(paneResume.session_id)}
                >
                  Resume now
                </button>
                <button
                  type="button"
                  class="gp-btn shrink-0"
                  data-size="sm"
                  data-variant="ghost"
                  data-testid="terminal-rate-limit-cancel"
                  onclick={() => void rateLimitResumeStore.cancel(paneResume.session_id)}
                >
                  Cancel
                </button>
              </div>
            {/if}
            <div class="relative flex-1 min-h-0 min-w-0">
            {#if tab.launcher === "browser"}
            <BrowserSession
              bind:this={browsers[tab.id]}
              tabId={tab.id}
              repoPath={tab.checkout ?? repoPath}
              onscreen={paneOnScreen({ visible, mode, splitIds, activeId: tabState.activeId, tabId: tab.id })}
              onTitle={(title) => (tabState = setTabTitle(tabState, tab.id, title))}
              initialUrl={tab.url}
              onUrl={(url) => (tabState = setTabUrl(tabState, tab.id, url))}
              onPageState={(pageState) => {
                const prev = tabBrowserStates[tab.id];
                if (prev?.loading === pageState.loading && prev?.error === pageState.error) return;
                tabBrowserStates = { ...tabBrowserStates, [tab.id]: pageState };
              }}
              onSendToAgent={sendElementHandoff}
            />
            {:else if tab.launcher === "file"}
            <TerminalFilePane
              bind:this={filePanes[tab.id]}
              repoPath={tab.checkout ?? repoPath}
              tabId={tab.id}
              filePath={tab.filePath}
              fallbackPath={tab.fallbackPath}
              snippet={tab.snippet ?? null}
              revealLine={tab.revealLine ?? null}
              revealColumn={tab.revealColumn ?? null}
              revealSeq={tab.revealSeq ?? 0}
              folderMode={Boolean(tab.folderMode)}
              defaultExplorerOpen={outerTreeShows(tab.checkout) ? false : undefined}
              onscreen={paneOnScreen({ visible, mode, splitIds, activeId: tabState.activeId, tabId: tab.id })}
              onSelectFile={(fp, line, col) => selectInFilePane(tab, fp, line ?? null, col ?? null)}
              onKeepFile={(fp) => keepFileShown(fp, tab.checkout, tab.id)}
              onResolvedPath={(fp) => (tabState = setTabFile(tabState, tab.id, fp, null, null, { preserveReveal: true, folderMode: tab.folderMode }))}
              onOpenInCodeView={
                tab.folderMode || (tab.checkout && repoPath && !sameRepo(tab.checkout, repoPath, pathOpts))
                  ? (onOpenExternalInCodeView
                      ? (fp, line) => void onOpenExternalInCodeView(tab.checkout ?? repoPath ?? "", fp, line, Boolean(tab.folderMode))
                      : undefined)
                  : onOpenInCodeView
              }
              onOpenExplorerPage={onOpenExplorerPage}
              onDockToSidebar={outerTreeShows(tab.checkout) ? undefined : () => dockFileTabToSidebar(tab.id)}
              onSendToAgent={sendReferenceToAgent}
              agentRepoPath={repoPath}
            />
            {:else if !deferredTabs.has(tab.id)}
            <TerminalSession
              taskRunId={tab.taskRunId}
              resume={tab.resume}
              attachSessionId={tab.attachSessionId}
              bind:this={sessions[tab.id]}
              warming={warming.has(tab.id)}
              repoPath={repoPath}
              checkout={tab.checkout}
              onAdmitted={() => admitTab(tab.id)}
              onRefused={() => refuseTab(tab.id)}
              tabId={tab.id}
              launcher={tab.launcher}
              initialPrompt={tab.initialPrompt}
              initialCommand={tab.initialCommand}
              initialAutoWake={tab.autoWake ?? false}
              purpose={tab.purpose}
              startDir={tab.startDir}
              active={visible && tab.id === tabState.activeId && mode === "shell"}
              onscreen={paneOnScreen({ visible, mode, splitIds, activeId: tabState.activeId, tabId: tab.id })}
              onTitle={(title) => (tabState = setTabTitle(tabState, tab.id, title))}
              onChord={handleChord}
              onExitFocus={exitTerminalFocus}
              onFocusChange={(focused) => {
                if (focused) terminalFocused = true;
                else if (tab.id === tabState.activeId) terminalFocused = false;
              }}
              {tabMovesFocus}
              onTabMovesFocusChange={(enabled) => (tabMovesFocus = enabled)}
              onOpenFileSplit={(path, line, column, fallbackPath, extra) =>
                Boolean(
                  openFileSplitFor(path, line, column, {
                    focus: false,
                    anchorId: tab.id,
                    checkout: extra?.checkout ?? tab.checkout,
                    folderMode: extra?.folderMode ?? false,
                    fallbackPath,
                  }) === undefined,
                )}
              onRevealDirectory={(dirPath) => {
                if (!explorerSidebarOpen) terminalExplorerSidebar.setOpen(true);
                if (dirPath) requestTreeReveal(dirPath);
              }}
              onOpenSnippetSplit={(title, content) => openSnippetSplitFor(title, content) === undefined}
              onSendToAgent={sendReferenceToAgent}
              onRunInNewShell={(cmd, sub) => void runCommandInNewSplitShell(tab.id, cmd, sub)}
              onAgentStatus={(st) => { tabAgentStatuses = { ...tabAgentStatuses, [tab.id]: st }; }}
              onBroadcastIntent={(intent) => handlePaneBroadcastIntent(tab.id, intent)}
              revealSelf={() => { showShell(); selectTab(tab.id); void tick().then(() => revealTab(tab.id, "reveal", { focus: true })); }}
              confirmCloseSelf={() => confirmClose(tab.id)}
              title={effectiveSessionTitle(tab, effectiveAgentStatuses[tab.id])}
              userNamed={Boolean(tab.userNamed)}
              isActive={tab.id === tabState.activeId}
              splitSlot={paneSlot ?? null}
              initialPermissionMode={tab.permissionMode ?? null}
              parentSessionId={tab.parentSessionId ?? null}
              childAlias={tab.childAlias ?? null}
              onGridChange={scheduleSplitGridReport}
              attentionLabel={oscAttentionLabel(effectiveAgentStatuses[tab.id])}
              onStatus={(status) => { tabStatuses = { ...tabStatuses, [tab.id]: status }; terminalLaunchRequests.update(tab.id, status); }}
              onIsolation={(isolation) => { tabIsolation = { ...tabIsolation, [tab.id]: isolation }; }}
              onActivity={() => { if (paneOnScreen({ visible, mode, splitIds, activeId: tabState.activeId, tabId: tab.id })) return; if (!unread.has(tab.id)) unread = new Set([...unread, tab.id]); }}
            />
            {/if}
            </div>
            {#if tabDropHint?.paneId === tab.id}
              {#if tabDropHint.mode === "swap"}
                <div
                  data-testid="terminal-tab-drop-swap"
                  class="pointer-events-none absolute flex items-center justify-center bg-accent/15 border-2 border-dashed border-accent/65 rounded-lg transition-opacity"
                  style:z-index={LAYERS.SCROLL_CUE}
                  style="left:8px;top:8px;right:8px;bottom:8px;"
                >
                  <span class="px-2.5 py-1 rounded-md bg-surface/95 border border-accent/65 text-meta font-medium text-textPrimary shadow-sm">
                    {!splitRoot
                      ? "Switch to tab"
                      : draggedTabId && hasPane(splitRoot, draggedTabId)
                        ? "Swap split panes"
                        : "Place in split pane"}
                  </span>
                </div>
              {:else}
                <div
                  data-testid="terminal-tab-drop-split"
                  class="pointer-events-none absolute flex items-center justify-center bg-accent/20 border-2 border-accent/65 transition-opacity"
                  style:z-index={LAYERS.SCROLL_CUE}
                  style={tabDropHint.direction === "row"
                    ? (tabDropHint.position === "before" ? "left:0;top:0;width:50%;height:100%;" : "left:50%;top:0;width:50%;height:100%;")
                    : (tabDropHint.position === "before" ? "left:0;top:0;width:100%;height:50%;" : "left:0;top:50%;width:100%;height:50%;")}
                >
                  <span class="px-2.5 py-1 rounded-md bg-surface/95 border border-accent/65 text-meta font-medium text-textPrimary shadow-sm">
                    {tabDropHint.direction === "row"
                      ? (tabDropHint.position === "before" ? "Split left" : "Split right")
                      : (tabDropHint.position === "before" ? "Split top" : "Split bottom")}
                  </span>
                </div>
              {/if}
            {/if}
            {#if fileDropHint?.paneId === tab.id}
              <div
                data-testid={`terminal-file-drop-${fileDropHint.region}`}
                class="pointer-events-none absolute flex items-center justify-center bg-accent/15 border-2 border-dashed border-accent/65 transition-opacity"
                style:z-index={LAYERS.SCROLL_CUE}
                style={fileDropHint.region === "center"
                  ? "left:6px;top:6px;right:6px;bottom:6px;border-radius:8px;"
                  : fileDropHint.region === "left"
                    ? "left:0;top:0;width:50%;height:100%;"
                    : fileDropHint.region === "right"
                       ? "left:50%;top:0;width:50%;height:100%;"
                       : fileDropHint.region === "top"
                         ? "left:0;top:0;width:100%;height:50%;"
                         : "left:0;top:50%;width:100%;height:50%;"}
              >
                <span class="px-2.5 py-1 rounded-md bg-surface/95 border border-accent/65 text-meta font-medium text-textPrimary shadow-sm">
                  {fileDropHint.region !== "center"
                    ? "Split & open file"
                    : isPromptLauncher(tab.launcher)
                      ? `Attach @path to ${launcherLabel(tab.launcher)}`
                      : tab.launcher === "file" && (terminalDropZones.currentInAppDrag()?.filesOnly ?? true)
                        ? "Open file in pane"
                        : "Insert path into shell"}
                </span>
              </div>
            {/if}
          </div>
        {/each}
        {#each splitLayout.sashes as sash (sash.branchId)}
          <!-- Justified: WAI-ARIA 1.2 Window Splitter pattern requires a focusable separator with arrow-key resizing; Svelte's static check classifies role="separator" as non-interactive. -->
          <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
          <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
          <div
            role="separator"
            tabindex="0"
            aria-orientation={sash.direction === "row" ? "vertical" : "horizontal"}
            aria-label={sash.direction === "row" ? "Resize split columns (double-click to equalize)" : "Resize split rows (double-click to equalize)"}
            aria-valuenow={Math.round(sash.ratio * 100)}
            aria-valuemin={15}
            aria-valuemax={85}
            data-split-sash={sash.branchId}
            class="terminal-split-sash absolute flex items-center justify-center select-none group {sash.direction === 'row' ? '-ml-[3px] w-1.5 cursor-col-resize' : '-mt-[3px] h-1.5 cursor-row-resize'}"
            style:z-index={LAYERS.STICKY}
            style={sash.direction === "row"
              ? `left: ${(sash.box.left * 100).toFixed(4)}%; top: ${(sash.box.top * 100).toFixed(4)}%; height: ${(sash.box.height * 100).toFixed(4)}%;`
              : `left: ${(sash.box.left * 100).toFixed(4)}%; top: ${(sash.box.top * 100).toFixed(4)}%; width: ${(sash.box.width * 100).toFixed(4)}%;`}
            onpointerdown={(event) => startSashDrag(event, sash)}
            ondblclick={() => { if (splitRoot) setActiveSplitTree(equalizeSplits(splitRoot, sash.branchId)); }}
            onkeydown={(event) => handleSashKeydown(event, sash)}
          >
            <span
              class="pointer-events-none transition-colors bg-border group-hover:bg-accent/70 group-focus-visible:bg-accent {sash.direction === 'row' ? 'w-px h-full group-hover:w-0.5' : 'h-px w-full group-hover:h-0.5'}"
            ></span>
          </div>
        {/each}
      {/if}
      </div>
    </div>
    </div>

    {#if recipesMenuOpen && mode === "shell"}
      <div
        use:portal={"body"}
        use:popover={recipesDismissal} out:popoverExit
        data-terminal-recipes-menu
        data-testid="terminal-recipes-menu"
        class="fixed w-72 max-w-[calc(100vw-16px)] gp-menu gp-pop p-2 text-meta text-textPrimary space-y-2"
        style="z-index: {LAYERS.MENU}"
        role="dialog"
        aria-label="Split-pane recipes"
      >
        <div class="flex items-center justify-between gap-2">
          <span class="gp-label">Split-pane recipes</span>
          {#if splitRoot}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-testid="terminal-recipe-save-btn"
              onclick={() => void saveActiveSplitRecipe()}
            >
              <BookmarkPlus size={11} />
              <span>Save current</span>
            </button>
          {/if}
        </div>
        {#if splitRoot}
          <input
            type="text"
            class="gp-field w-full text-xs"
            placeholder="Recipe name (optional)…"
            aria-label="Split recipe name"
            bind:value={recipeNameDraft}
            data-testid="terminal-recipe-name-input"
          />
        {/if}
        <div class="max-h-48 overflow-y-auto space-y-1">
          {#if $splitRecipesStore.length === 0}
            <p class="text-micro text-textMuted px-1 py-1.5">
              No saved split recipes yet. Open a split layout and save it for 1-click replay.
            </p>
          {:else}
            {#each $splitRecipesStore as recipe (recipe.id)}
              <div class="flex items-center gap-1 rounded-lg hover:bg-surfaceHover px-1.5 py-1">
                <button
                  type="button"
                  class="flex-1 min-w-0 text-left flex items-center justify-between gap-2"
                  data-testid="terminal-recipe-replay-{recipe.id}"
                  onclick={() => replaySplitRecipe(recipe)}
                >
                  <span class="truncate font-medium text-textPrimary">{recipe.name}</span>
                  <span class="text-micro font-mono text-textMuted shrink-0">{recipe.panes.length} panes</span>
                </button>
                <button
                  type="button"
                  class="gp-icon-btn text-textMuted hover:text-danger shrink-0"
                  data-size="sm"
                  aria-label="Delete recipe {recipe.name}"
                  onclick={() => splitRecipesStore.remove(recipe.id)}
                >
                  <Trash size={11} />
                </button>
              </div>
            {/each}
          {/if}
        </div>
      </div>
    {/if}

  {#if section === "agents"}
    <div class="flex-1 min-h-0 min-w-0 overflow-hidden" data-testid="dock-agents-lens">
      <DockAgentsSection
        here={agentRowsHere}
        elsewhere={agentRowsElsewhere}
        launchers={agentLaunchers}
        {followAgent}
        canFollow={Boolean(repoPath)}
        currentRepoPath={repoPath || null}
        currentRepoName={checkoutInfo?.label.repository ?? (repoPath ? displayName(repoPath) : null)}
        onOpenGlobalAgents={() => interfaceStore.setGlobalSurface("agents")}
        onSelect={selectAgentRow}
        onGoTo={goToAgentSession}
        onLaunch={launchAgent}
        onToggleFollow={() => { if (followAgent) stopFollowing(); else startFollowing(); }}
        onInterruptChild={interruptSupervisedChild}
        onCloseChild={closeSupervisedChild}
        onLoadChildCommands={loadSupervisedChildCommands}
      />
    </div>
  {/if}

  {#if section === "console"}
  <div class="px-3 py-1 min-h-7 shrink-0 flex items-center gap-1.5 text-micro text-textMuted" data-testid="console-caption"><Shield size={11} class="shrink-0" /><span class="min-w-0">One command per run · output capped · git commands policy-checked by Manvi · not a terminal</span></div>
  <!-- Where a reader first meets the Console (no runs yet), say what it is
       not: the lens over DockConsoleSection's empty state. -->
  {#if executions.length === 0}
    <p class="px-3 pb-1 shrink-0 text-xs text-textMuted" data-testid="console-vs-shell">
      Console is not a terminal: nothing interactive runs here and each run keeps its verdict.
      For an interactive session — a REPL, a pager, an agent — use
      <button type="button" class="text-accent hover:underline focus-visible:underline" data-testid="console-open-shell" onclick={() => setSection("shell")}>Shell</button>,
      which runs outside the gate.
    </p>
  {/if}
    <DockConsoleSection
      {repoPath}
      visible={visible && section === "console"}
      {executions}
      {history}
      {running}
      {discardedExecutions}
      {copiedId}
      bind:commandInput
      bind:validationError
      bind:inputEl
      collision={collisionSummary}
      conflictedCount={checkoutInfo?.conflictedCount ?? 0}
      onExecute={execute}
      onCopyOutput={copyOutput}
      onOpenInShell={openCommandInShell}
      onOpenSnippetSplit={openConsoleSnippetSplit}
      {onOpenInCodeView}
      onAskMavi={(prompt) => composeMaviThread(prompt)}
    />
  {/if}
</div>

<style>
  /* Chrome in the column, never a translucent overlay. On macOS `bg-surface`
     is translucent and xterm paints an opaque grid, so a guessed `inset` over
     the panes made the prompt and these bars share pixels. Find already
     takes a row; shortcuts, sessions, find, and tab options do the same.
     The session-type picker is the exception: a compact `gp-menu` overlay
     (with the float blur) so opening it cannot shove the PTY down. */
  .terminal-popover { flex-shrink: 0; max-height: 40%; overflow: auto; }
  /* A long session list scrolls inside the dock. 18rem is the hard cap so an
     expanded dock cannot grow the list over the window. */
  .terminal-session-list { max-height: min(18rem, 40%); }
  /* Repository, then the checkout path, then the actions. The path fills the
     space a tooltip used to float over. */
  .session-group-head { grid-column: 1 / -1; }
  .session-row {
    display: grid;
    grid-template-columns: minmax(8rem, 16rem) minmax(6rem, 1fr) auto;
    column-gap: 0.75rem;
    align-items: center;
    padding: 0.125rem 0;
  }
  .session-path { min-width: 0; }
  .terminal-strip-row {
    container-type: inline-size;
    container-name: terminal-strip;
  }
  .terminal-tab-scroller {
    overscroll-behavior-x: contain;
    scrollbar-width: thin;
  }
  .terminal-tab-label { max-width: 14rem; }
  :global([data-crowded="true"]) .terminal-tab-label { max-width: 7rem; }
  @container terminal-strip (max-width: 520px) {
    /* Broadcast keeps its icon and title; its word returns while it is on. */
    .terminal-launcher-label,
    [data-testid="terminal-broadcast-toggle"]:not([aria-pressed="true"]) > span {
      position: absolute;
      width: 1px;
      height: 1px;
      padding: 0;
      margin: -1px;
      overflow: hidden;
      clip: rect(0, 0, 0, 0);
      white-space: nowrap;
      border: 0;
    }
    :global(.terminal-tab-scroller[data-crowded="true"]) .terminal-tab-label {
      max-width: 4rem;
    }
    /* Room for the tabs themselves. Each tab's inline "open in split" is an
       invisible 24px slot until hover; Alt+Click and the tab's context menu
       do the same. The Follow toggle is the Agents section's Follow edits.
       Both split buttons stay: a narrow dock stacks panes with Split down,
       and still splits right on purpose. */
    .terminal-tab-label { max-width: 7rem; }
    .terminal-tab-open-split,
    .terminal-follow-agent:not([aria-pressed="true"]) {
      display: none;
    }
    /* The status bar carries the same spend reading; the strip keeps it only
       while a budget warns or has tripped. */
    .terminal-strip-row :global([data-testid="terminal-spend-hud"][data-tone="neutral"]) {
      display: none;
    }
  }
  .terminal-panes { container-type: inline-size; overflow: auto; }
  .terminal-pane { container-type: inline-size; container-name: split-pane; }
  @container split-pane (max-width: 380px) {
    .split-pane-location,
    .split-pane-active-marker {
      display: none;
    }
  }
  @container split-pane (max-width: 280px) {
    .split-pane-secondary {
      display: none;
    }
  }
  /* Each pane keeps at least MIN_PANE_HEIGHT_PX through the canvas's
     min-height (`minimumSplitHeight`), so Find, warnings and the footer leave
     a readable grid and short docks scroll their panes instead. */
</style>
