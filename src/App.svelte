<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import type { CoverageArtifactsChangedPayload, GitHooksLostPayload, RepoChange, RepoChangedPayload, RepoGonePayload } from "./lib/repos/events";
  import { readRepoChange, routeRepoChange } from "./lib/repos/changeScope";
  import type { LedgerAppended } from "./lib/ledger/types";
  import { onDestroy, onMount, tick, untrack } from "svelte";
  import { invoke } from "./lib/ipc/invoke";
  import { listen } from "@tauri-apps/api/event";
  import { currentRepoPath, repoStore, pathsTrustedForBackground } from "./lib/stores/repoStore";
  import { handleCoverageArtifactsChanged, repoMetrics } from "./lib/metrics/repoMetrics";
  import { liveIndex } from "./lib/codeintel/liveIndex";
  import { autoInit } from "./lib/codeintel/autoInit";
  import type { DevmapBuildProgress } from "./lib/codeintel/types";
  import { onDocsRepoChanged, setDocsVaultRefreshScope } from "./lib/docs/liveVault";
  import { refreshHeldDocuments } from "./lib/files/openDocuments";
  import { installBackgroundScope } from "./lib/async/backgroundScope";
  import { graphStore } from "./lib/stores/graphStore";
  import { themeStore } from "./lib/stores/themeStore";
  import { filterStore } from "./lib/stores/filterStore";
  import { stripInertGrepFlags } from "./lib/filter/graphFilterTokens";
  import { interfaceStore } from "./lib/stores/interfaceStore";
  import { toastStore } from "./lib/stores/toastStore";
  import { watchIncidents } from "./lib/terminal/incidentWatch";
  import { preflightProblem } from "./lib/repos/gitPreflight";
  import { harnessStore } from "./lib/stores/harnessStore";
  import { applyPlatformClass, isMacOS, isTauri } from "./lib/platform";
  import { displayName } from "./lib/repos/paths";
  import { formatError, formatErrorRaw } from "./lib/ui/formatError";
  import { LAYERS } from "./lib/ui/layers";
  import { diagnostics } from "./lib/diagnostics/diagnostics";
  import { formatDiagnosticFailure } from "./lib/diagnostics/diagnostics";
  import { INTERNAL_ERROR_COPY, mirrorUserFacingError } from "./lib/ui/copy/describeFailure";
  import { isProgrammingError } from "./lib/ui/formatError";
  import { createPaneCrashReporter } from "./lib/diagnostics/paneCrash";
  import { activity } from "./lib/diagnostics/activity";
  import { get } from "svelte/store";
  import { requestConflictsFocus } from "./lib/ui/workConflicts";
  import { requestInboxFocus } from "./lib/agents/inboxFocus";
  import { showsDiagnosticsButton } from "./lib/ui/diagnosticsButton";
  import { badgedIconLabel } from "./lib/ui/accessibleLabel";
  import {
    subscribeNativeShell,
    syncRecentMenu,
    takePendingOpen,
  } from "./lib/desktop/nativeShell";
  import { gitActionCount, waitForGitIdle } from "./lib/desktop/exitGuard";
  import { nativeMenuState } from "./lib/desktop/menuStateStore";
  import { blockedWhilePrompting, canDispatchMenuEvent, createMenuPickGuard } from "./lib/desktop/menuState";
  import { createMenuSync, dropRefusedActions } from "./lib/desktop/menuSync";
  import { createLazyMenuCommands } from "./lib/desktop/menuCommandsLazy";
  import { repoWindowTitle, syncWindowChrome } from "./lib/desktop/windowChrome";
  import Logo from "./lib/components/Logo.svelte";
  import Sidebar from "./lib/components/Sidebar.svelte";
  import RepoPaneRecovery from "./lib/components/RepoPaneRecovery.svelte";
  import {
    COMMIT_FILTER_SECTION,
    FOCUS_PAGE_SEARCH_EVENT,
    FOCUS_SUSPECTS_SYMPTOM_EVENT,
    fieldOwnsFindChord,
    findChordTarget,
    isCommitSearchChord,
    tabForCommitSearch,
  } from "./lib/views/commitFilter";
  import { activeSectionFor } from "./lib/views/viewRegistry";
  import { isImeComposition } from "./lib/keyboard/imeGuard";
  import { sectionForChord } from "./lib/views/viewShortcuts";
  import { featureStore } from "./lib/features/featureStore";
  import { elementHidden, surfaceDisabled, viewDisabled } from "./lib/features/clamp";
  import { VIEW_PANE_ID } from "./lib/views/viewRegistry";
  import Tooltip from "./lib/components/Tooltip.svelte";
  import ToastContainer from "./lib/components/ToastContainer.svelte";
  import ScreenReaderAnnouncer from "./lib/components/ScreenReaderAnnouncer.svelte";
  import { applyScreenReaderAttribute, screenReaderActive } from "./lib/ui/screenReader";
  $effect(() => {
    applyScreenReaderAttribute($screenReaderActive);
  });
  import NativeNotificationBridge from "./lib/components/NativeNotificationBridge.svelte";
  import SessionNotificationBridge from "./lib/components/SessionNotificationBridge.svelte";
  import StatusBar from "./lib/components/StatusBar.svelte";
  import CoachMark from "./lib/components/CoachMark.svelte";
  // The gate loads the tour's component only while the tour is open.
  import ProductTour from "./lib/components/onboarding/ProductTourGate.svelte";
  // The mods store (and the palette-action table it brings) is not needed for
  // first paint: it loads after mount, and again on demand for the Help menu.
  const loadModsBoot = () => import("./lib/mods/boot");
  // Idle shedding, resource budgets, update checks, GitHub alert scans, and
  // window geometry persistence all start after first paint so they stay out
  // of the startup entry chunk (lazyChunks.test.ts).
  const loadPostMountBoot = () => import("./lib/boot/postMountBoot");
  // The action table imports the palette's stores and icons; loading it on first
  // use keeps it out of the entry chunk (lazyChunks.test.ts).
  const loadActionRegistry = () => import("./lib/palette/actionRegistry");

  /** Runs a registered action through its spec 005 gate, loading the action table on first use. */
  function runGatedAction(id: RegisteredActionId) {
    void loadActionRegistry()
      .then(({ runRegisteredAction }) => runRegisteredAction(id, get(featureStore).disabled))
      .catch((error) => {
        diagnostics.error("keymap:action-registry", error);
        toastStore.error("That shortcut could not run: part of the app failed to load.");
      });
  }
  import { modsFailureMessage } from "./lib/mods/failure";
  const reportMods = (message: string) => toastStore.error(message);
  import DropOverlay from "./lib/components/DropOverlay.svelte";
  import {
    dismissFirstRun,
    onboardingStore,
    openSetupWizard,
  } from "./lib/tools/onboardingStore";
  import { activeOnboardingSurface } from "./lib/tools/onboardingCoordinator";

  const setupWizard = onboardingStore.wizard;
  const onboardingActionError = onboardingStore.actionError;
  import WorkspaceView from "./lib/components/WorkspaceView.svelte";
  import LazyView from "./lib/components/LazyView.svelte";
  import LazyMount from "./lib/components/LazyMount.svelte";
  import ExtensionSlot from "./lib/components/ExtensionSlot.svelte";
  // The first-run walkthrough is mounted at startup (it decides for itself whether
  // to open) but its code is its own chunk; see lazyLoaders.ts for why the loader
  // lives there.
  import {
    loadCrashReportDialog,
    loadFileDropTargets,
    loadHarnessBadge,
    loadInterruptedAgentsNotice,
    loadMaviBridge,
    loadSlotHost,
    loadWorkspacePresetPicker,
    WARMED_LOADERS,
    warmLazyChunks,
  } from "./lib/components/lazyLoaders";
  import { crashDeps } from "./lib/diagnostics/crashIpc";
  import TerminalDock from "./lib/components/TerminalDock.svelte";
  import Splash from "./lib/components/Splash.svelte";
  import Skeleton from "./lib/components/Skeleton.svelte";
  import { clearWakeSkeletonHint, idleStage } from "./lib/runtime/idleShedder";
  import { waitForBootListeners } from "./lib/runtime/bootListeners";
  import type { WakePayload } from "./lib/runtime/idleShedderWiring";

  // Views the app does not need to start. Each becomes its own chunk, so
  // opening a repository no longer parses the coverage, health, storage,
  // GitHub, terminal and Manvi panes — nor, through TerminalPanel, the
  // 334 KB xterm runtime. WorkView is deliberately NOT here: it is the
  // default tab, so deferring it would only add a round trip to startup.
  // Code and History followed when the entry chunk reached 778 KB against
  // its 780 KB ceiling: together they took 214 KB out of it (Graph with its
  // reflog list, Diff and the file tree live inside them). A session restored into
  // either tab pays one local chunk fetch, as every view here does.
  //
  // Declared at module scope on purpose. LazyView keys its cache on the
  // loader's identity, so an inline `load={() => import(...)}` would be a
  // fresh function each render and remount the view every update.
  const loadCoverageViewer = () => import("./lib/components/CoverageViewer.svelte");
  const loadHealthPanel = () => import("./lib/components/HealthPanel.svelte");
  const loadStoragePanel = () => import("./lib/components/StoragePanel.svelte");
  const loadTerminalPanel = () => import("./lib/components/TerminalPanel.svelte");
  const loadCodeStackViewer = () => import("./lib/components/CodeStackViewer.svelte");
  const loadGitHubPanel = () => import("./lib/components/GitHubPanel.svelte");
  const loadReflogViewer = () => import("./lib/components/ReflogViewer.svelte");
  const loadSuspectsList = () => import("./lib/components/SuspectsList.svelte");
  const loadRepoMapPanel = () => import("./lib/components/RepoMapPanel.svelte");
  const loadConflictEditor = () => import("./lib/components/ConflictEditor.svelte");
  const loadPulseView = () => import("./lib/components/pulse/PulseView.svelte");
  const loadFleetView = () => import("./lib/components/FleetView.svelte");
  const loadAgentsView = () => import("./lib/components/AgentsView.svelte");
  const loadTaskBoard = () => import("./lib/components/TaskBoard.svelte");
  const loadCodeView = () => import("./lib/components/CodeView.svelte");
  const loadHistoryView = () => import("./lib/components/HistoryView.svelte");
  const loadMaviView = () => import("./lib/components/mavi/MaviView.svelte");
  const loadInsightsView = () => import("./lib/components/InsightsView.svelte");
  const loadPopoutShell = () => import("./lib/components/PopoutShell.svelte");
  // The two views a session switches to first, fetched in idle time after the
  // first paint so the first switch does not wait on an import round trip. Their
  // modules have no import-time side effects; LazyView still owns mounting.
  const warmStartupChunks = () =>
    warmLazyChunks(undefined, [...WARMED_LOADERS, loadCodeView, loadHistoryView]);

  // Overlays. None of these is on screen at startup and most sessions open
  // none of them, yet all six were parsed at boot because App mounted them
  // unconditionally to hold their `isOpen` prop. They are mounted on FIRST
  // open and kept mounted afterwards, so exit transitions still play and a
  // second open costs nothing. Module scope for the same reason as above:
  // LazyMount keys its cache on the loader's identity.
  const loadRebaseModal = () => import("./lib/components/RebaseModal.svelte");
  const loadCloneModal = () => import("./lib/components/CloneModal.svelte");
  const loadSettingsModal = () => import("./lib/components/SettingsModal.svelte");
  const loadShortcutsModal = () => import("./lib/components/ShortcutsModal.svelte");
  const loadCommandPalette = () => import("./lib/components/CommandPalette.svelte");
  const loadDiagnosticsModal = () => import("./lib/components/DiagnosticsModal.svelte");
  const loadBranchCleanupModal = () => import("./lib/components/BranchCleanupModal.svelte");
  // Opened from the first-run card, the tools panels and the palette, never
  // at startup; it renders nothing until `onboardingStore.wizard.open`.
  const loadSetupWizard = () => import("./lib/components/onboarding/SetupWizard.svelte");
  import RepoTabBar from "./lib/components/RepoTabBar.svelte";
  import ViewBar from "./lib/components/ViewBar.svelte";
  import PromptModal from "./lib/components/PromptModal.svelte";
  import FolderOpen from "@lucide/svelte/icons/folder-open";
  import Download from "@lucide/svelte/icons/download";
  import Clock from "@lucide/svelte/icons/clock";
  import Bug from "@lucide/svelte/icons/bug";
  import Settings from "@lucide/svelte/icons/settings";
  import {
    GRAPH_FETCH_DEBOUNCE_MS,
    createGraphFetchScheduler,
  } from "./lib/graph/graphFetchScheduler";
  import type { NativeShellHandlers } from "./lib/boot/bootSequence";
  import { bootCoordinator } from "./lib/boot/bootCoordinator";
  import { fetchBootSnapshot, type BootSnapshot } from "./lib/boot/bootSnapshot";
  import { markMainReady } from "./lib/boot/bootReady";
  import {
    ensureHarnessProbed,
    ensureToolsStatusProbed,
    schedulePostReadyIdle,
  } from "./lib/boot/postReady";
  import { createListenerTracker } from "./lib/dom/listenerTracker";
  import { REPOSITORY_URL } from "./lib/updates/repoUrl";
  import { openExternal } from "./lib/desktop/openExternal";
  import { dispatchNativeMenu, type NativeEvent } from "./lib/desktop/nativeActions";
  import { shellOwnsKey } from "./lib/keyboard/terminalFocus";
  import { menuItemOrDirect, offMacMenuChord, offMacMenuKey, shouldSkipWebviewShortcut } from "./lib/ui/webviewShortcuts";
  import { applyUiScale, nativeZoomSetter } from "./lib/ui/uiScale";
  import { applyAccent } from "./lib/ui/accents";
  import { applyTabWidth } from "./lib/ui/codeDisplay";
  import { applyReduceMotion } from "./lib/motion/motionPreference";
  import { askChoice, askConfirm, isPromptOpen } from "./lib/stores/modalStore";
  import { sessionByNativeId, terminalSessions } from "./lib/terminal/sessionRegistry";
  import { focusTerminalSession } from "./lib/terminal/sessionFocus";
  import { terminalDockExpanded } from "./lib/terminal/dockExpansion";
  import { dirtyReviewQueue, stepReviewQueue } from "./lib/worktrees/reviewQueue";
  import type { WorktreeInfo } from "./lib/branches/types";
  import {
    dispatchKeymapSurfaceAction,
    keymapStore,
    stepMaviThreadKey,
  } from "./lib/stores/keymapStore";
  import { initKeybindingsBridge } from "./lib/keyboard/keybindingsBridge";
  import { dispatchGitShortcutAction } from "./lib/keyboard/gitShortcutActions";
  import { normalizePaletteInitialQuery, readPaletteInitialQueryFromEvent } from "./lib/palette/openRequest";
  import { focusModeStore } from "./lib/stores/focusModeStore";
  import type { RegisteredActionId } from "./lib/palette/actionRegistry";
  import LeaderHud from "./lib/components/LeaderHud.svelte";
  import type { QuitTerminals } from "./lib/terminal/quitChoice";
  import { listAllLiveRuns } from "./lib/workbench/client";
  import {
    hasUnsavedEditorDrafts,
    unsavedEditorDrafts,
  } from "./lib/files/editorDraftRegistry";
  import { editorFileSaveQueue } from "./lib/files/serialSave";
  import { explorerBrowseFolder } from "./lib/files/explorerFolder";
  // Loaded at startup: it restores recovered conflict drafts into the
  // unsaved-drafts registry, and registers its own quit flush.
  import "./lib/diff/conflictSession";
  import { flushPendingWrites } from "./lib/async/deferredWrite";
  import { isSettingsSectionId, type SettingsSectionId } from "./lib/ui/settingsSections";

  // A detached diff or terminal window runs this same component around
  // PopoutShell. It is not the main window: it must not answer a quit, arm the
  // exit guard, drive the native menu, take the pending open or report main as
  // ready, and its capability (capabilities/popout.json) grants none of those.
  const isPopoutMode =
    typeof window !== "undefined" && /[?&]popout=(diff|terminal)\b/.test(window.location.search);

  let isRebaseModalOpen = $state(false);
  let rebaseInitialOnto = $state<string | null>(null);
  let isCloneModalOpen = $state(false);
  let isSettingsModalOpen = $state(false);
  let requestedSettingsSection = $state<SettingsSectionId | null>(null);
  let requestedSettingsSetting = $state<string | null>(null);
  let isShortcutsOpen = $state(false);
  let isDiagnosticsOpen = $state(false);

  // The one route to a page of the project's GitHub site: the Help menu and the
  // Diagnostics modal's "Report an issue" both come through here.
  const openHelpPage = (path: string) => {
    void openExternal(`${REPOSITORY_URL}/${path}`).catch((error) => {
      toastStore.error(`Couldn't open help. ${formatError(error)}`);
    });
  };
  let isBranchCleanupOpen = $state(false);

  // One latch per overlay: false until the first open, true forever after.
  // Unmounting on close would cut the exit transition and re-fetch nothing
  // (the chunk is cached) while re-running the component's own setup, so the
  // cheaper and better-behaved rule is mount-once.
  let rebaseMounted = $state(false);
  let cloneMounted = $state(false);
  let settingsMounted = $state(false);
  let shortcutsMounted = $state(false);
  let diagnosticsMounted = $state(false);
  let branchCleanupMounted = $state(false);
  let setupWizardMounted = $state(false);
  // The palette owns ⌘K itself, so App has to arm it before the first press
  // can reach it; see the global keydown handler.
  let paletteMounted = $state(false);
  let paletteOpenSignal = $state(0);
  let paletteInitialQuery = $state("");

  function openCloneDialog() { isCloneModalOpen = true; }
  function openFolder() {
    void import("./lib/files/openDropped")
      .then(({ pickAndOpenFolder }) => pickAndOpenFolder())
      .catch((error) => toastStore.error(formatError(error)));
  }
  function openRebaseDialog(ontoOrEvent?: string | Event) {
    if (typeof ontoOrEvent === "string") {
      rebaseInitialOnto = ontoOrEvent.trim() || null;
    } else if (ontoOrEvent instanceof CustomEvent) {
      const candidate = (ontoOrEvent.detail as { initialOnto?: unknown } | null)?.initialOnto;
      rebaseInitialOnto = typeof candidate === "string" && candidate.trim() ? candidate.trim() : null;
    } else {
      rebaseInitialOnto = null;
    }
    isRebaseModalOpen = true;
  }
  function openBranchCleanupDialog() { isBranchCleanupOpen = true; }

  /** Arms the palette chunk and asks it to open once it is there. */
  function openCommandPalette(initialQuery?: string) {
    paletteInitialQuery = normalizePaletteInitialQuery(initialQuery);
    paletteMounted = true;
    paletteOpenSignal += 1;
  }

  /** Opens Settings directly to a section (and optional setting card), waiting for the lazy chunk on first open. */
  async function openSettingsSection(section: SettingsSectionId, setting?: string) {
    ensureToolsStatusProbed();
    const normalizedSetting = typeof setting === "string" && setting.length > 0 ? setting : null;
    requestedSettingsSection = section;
    requestedSettingsSetting = normalizedSetting;
    isSettingsModalOpen = true;
    await loadSettingsModal();
    await tick();
    window.dispatchEvent(
      new CustomEvent("waylode:open-settings", {
        detail: normalizedSetting ? { section, setting: normalizedSetting } : { section },
      }),
    );
  }
  $effect(() => {
    if (isRebaseModalOpen) rebaseMounted = true;
    if (isCloneModalOpen) cloneMounted = true;
    if (isSettingsModalOpen) settingsMounted = true;
    if (isShortcutsOpen) shortcutsMounted = true;
    if (isDiagnosticsOpen) diagnosticsMounted = true;
    if (isBranchCleanupOpen) branchCleanupMounted = true;
    if ($setupWizard.open) setupWizardMounted = true;
  });
  let dropActive = $state(false);
  let workspaceEl = $state<HTMLElement | null>(null);
  let pageEl = $state<HTMLElement | null>(null);
  const macos = isMacOS();

  // --- terminal dock --------------------------------------------------------
  // The terminal is a dock beneath the active view, not a view of its own: a
  // PTY has to survive a view switch, so this pane was already mounted once
  // and hidden thereafter — a page you could never leave without closing.
  // TerminalDock owns the mount-once-keep-mounted rule, including across
  // repository tabs (one panel per visited tab). Sidebar and StatusBar are
  // not remounted on a tab switch (they reset their per-repository state in
  // place, see repoScope) and the view panels are keyed per repository inside
  // ViewSectionPanel; the dock sits outside every such key so a tab switch
  // cannot kill the shell.
  // Per repository tab, not per workspace: opening a shell in one repository
  // used to open the dock over every other repository the user switched to,
  // and — because hosting a panel starts a shell — spawn a process in each.
  const terminalDockOpen = $derived($repoStore.terminalOpen);
  // An expanded dock takes the whole column (`terminal/dockExpansion.ts`, so
  // the sidebar's Graph view can shrink it to show what a pick opened). The view keeps its box (no
  // display:none, which would replay the .gp-view entrance fade on restore and
  // hand every measuring child a zero width), but nothing in it may paint over
  // the terminal or take focus behind it.
  const viewCoveredByTerminal = $derived(terminalDockOpen && $terminalDockExpanded);

  // The Manvi pill lives in the status bar while that bar is on screen: on the
  // repository surface, with the bar not hidden by its setting. Everywhere else
  // (Fleet, Agents, Tasks, the welcome screen, a hidden bar) the title bar keeps
  // the compact chip, so a failing gate is never out of sight. The bar stays
  // mounted, but 0 high, under the other surfaces, hence the surface term.
  let statusBarShown = $state(false);
  // Strictly-equal: interfaceStore publishes a fresh object for every
  // preference write, and the surface effects below must not re-run for
  // a dock resize.
  const globalSurface = $derived($interfaceStore.globalSurface);
  const manviInStatusBar = $derived(globalSurface === "repository" && statusBarShown);

  // --- fleet keep-alive -----------------------------------------------------
  // Fleet is workspace-scoped, so it sits BESIDE the repository pane rather
  // than inside it, and the two are swapped by hiding — never by unmounting.
  // Rendering Fleet as an {:else} of the repo block would destroy the
  // repository surface on every toggle, which kills the live terminal
  // PTY it contains and re-hydrates every open tab on the way back.
  const fleetOpen = $derived(globalSurface === "fleet");
  const shouldShedInactiveSurfaces = $derived(
    ($idleStage === "deep_shed" || $idleStage === "hibernating") && !isPromptOpen(),
  );
  let fleetMounted = $state(false);
  let tasksMounted = $state(false);
  // A surface turned off in Settings → Features cannot stay the one on screen.
  $effect(() => {
    const surface = globalSurface;
    if (surface !== "repository" && surfaceDisabled(surface, $featureStore.disabled)) {
      interfaceStore.setGlobalSurface("repository");
    }
  });
  let agentsMounted = $state(false);
  let fleetShed = $state(false);
  let tasksShed = $state(false);
  let agentsShed = $state(false);
  // Each surface's mounted/shed flags are its effect's own output, so they are
  // read and written under untrack: the effect re-runs on the surface and the
  // idle stage only, never on a flag it just wrote.
  $effect(() => {
    const open = globalSurface === "tasks";
    const shedNow = shouldShedInactiveSurfaces;
    return untrack(() => {
      if (open) {
        tasksMounted = true;
        if (!tasksShed) return;
        const frame = requestAnimationFrame(() => {
          tasksShed = false;
        });
        return () => cancelAnimationFrame(frame);
      }
      if (shedNow && tasksMounted) {
        tasksMounted = false;
        tasksShed = true;
      }
    });
  });
  $effect(() => {
    const open = fleetOpen;
    const shedNow = shouldShedInactiveSurfaces;
    return untrack(() => {
      if (open) {
        fleetMounted = true;
        if (!fleetShed) return;
        const frame = requestAnimationFrame(() => {
          fleetShed = false;
        });
        return () => cancelAnimationFrame(frame);
      }
      if (shedNow && fleetMounted) {
        fleetMounted = false;
        fleetShed = true;
      }
    });
  });
  $effect(() => {
    const open = globalSurface === "agents";
    const shedNow = shouldShedInactiveSurfaces;
    return untrack(() => {
      if (open) {
        agentsMounted = true;
        if (!agentsShed) return;
        const frame = requestAnimationFrame(() => {
          agentsShed = false;
        });
        return () => cancelAnimationFrame(frame);
      }
      if (shedNow && agentsMounted) {
        agentsMounted = false;
        agentsShed = true;
      }
    });
  });

  // Forward transient repoStore.errorNotice events to the centralized toast
  // queue AND to the diagnostics ring without clearing persistent
  // $repoStore.error repository health states.
  //
  // The toast alone was the only record a failed git operation left. It used
  // to expire after eight seconds and take the message with it, so a user who
  // looked away had nothing to report and nothing to copy. Diagnostics already
  // captures uncaught errors, rejections and console output; a store error is
  // the same class of event and belongs in the same log.
  const repoErrorNotice = $derived($repoStore.errorNotice);
  $effect(() => {
    const notice = repoErrorNotice;
    if (notice) {
      untrack(() => {
        mirrorUserFacingError("repo:operation", notice.message);
        toastStore.error(notice.message);
        repoStore.clearErrorNotice(notice.id);
      });
    }
  });

  // --- drag-drop overlay grace ----------------------------------------------
  // enter/leave pairs fire in bursts near the window edge; hiding after a
  // short grace window stops the full-screen blur from strobing.
  const DROP_HIDE_GRACE_MS = 120;
  let dropHideTimer: ReturnType<typeof setTimeout> | null = null;

  function setDropOverlay(active: boolean) {
    if (active) {
      if (dropHideTimer !== null) {
        clearTimeout(dropHideTimer);
        dropHideTimer = null;
      }
      dropActive = true;
      return;
    }
    if (dropHideTimer !== null) return;
    dropHideTimer = setTimeout(() => {
      dropHideTimer = null;
      dropActive = false;
    }, DROP_HIDE_GRACE_MS);
  }

  let conflictedCount = $derived($repoStore.conflictedCount);

  /** Total occurrences across recorded errors, for the header badge. */
  let diagnosticErrorCount = $derived(
    $diagnostics.reduce((total, entry) => (entry.severity === "error" ? total + entry.count : total), 0),
  );

  const paneCrashes = createPaneCrashReporter(diagnostics, () => {
    const state = get(repoStore);
    return {
      view: state.activeTab,
      section: activeSectionFor(state.activeTab, state.viewSections),
      repo: state.currentPath,
      file: state.selectedFilePath,
    };
  });

  const activeView = $derived($repoStore.activeTab);
  const activeSection = $derived(activeSectionFor($repoStore.activeTab, $repoStore.viewSections));
  const selectedFilePath = $derived($repoStore.selectedFilePath);
  $effect(() => {
    paneCrashes.observe({
      view: activeView,
      section: activeSection,
      repo: $currentRepoPath,
      file: selectedFilePath,
    });
  });

  async function openFromExternal(path: string) {
    await repoStore.openRepo(path);
  }

  /**
   * ⌘F: the view bar's search field, on whatever page is showing. The page
   * decides what the field does (filter commits, find in a diff or a file,
   * search the repository), so nothing switches view first.
   */
  function focusPageSearch() {
    // Graph's Suspects list asks its question in the context bar, where the
    // commit filter does not apply: there ⌘F means the symptom.
    const target = findChordTarget({
      tab: $repoStore.activeTab,
      section: activeSectionFor($repoStore.activeTab, $repoStore.viewSections),
      historyList: $repoStore.historyList,
    });
    window.dispatchEvent(new CustomEvent(target === "suspects-symptom" ? FOCUS_SUSPECTS_SYMPTOM_EVENT : FOCUS_PAGE_SEARCH_EVENT));
  }

  /**
   * Native "Search Commits": the commit filter specifically, so it lands on
   * History's graph first, where the field filters commits. The Suspects list
   * has no commit filter, so it lands on the commit list instead.
   */
  async function focusCommitSearch() {
    const tab = $repoStore.activeTab;
    const target = tabForCommitSearch(tab);
    const section = activeSectionFor(target, $repoStore.viewSections);
    if (target !== tab || section !== COMMIT_FILTER_SECTION) {
      repoStore.setActiveTab(target, COMMIT_FILTER_SECTION);
      await tick();
    }
    if ($repoStore.historyList === "suspects") {
      repoStore.setHistoryList("commits");
      await tick();
    }
    focusPageSearch();
  }

  const loadQuitCode = () =>
    Promise.all([
      import("./lib/terminal/quitChoice"),
      import("./lib/terminal/quitGuard"),
      import("./lib/mavi/quit"),
      import("./lib/mavi/store.svelte"),
    ]).then(([choice, guard, mavi, maviState]) => ({
      decideQuitManagedRuns: choice.decideQuitManagedRuns,
      decideQuitTerminals: choice.decideQuitTerminals,
      readTerminalBackend: choice.readTerminalBackend,
      quitRisks: guard.quitRisks,
      maviQuitRisks: mavi.maviQuitRisks,
      maviStore: maviState.maviStore,
    }));
  let exitRequestPending = false;
  let exitApproved = false;

  // The native side holds a quit until this page answers it: "seen" at once,
  // so a page that is alive is never mistaken for a dead one, then either
  // `cmd_exit_app` or "cancel". A request that is never cancelled holds a
  // macOS logout open, so every way out of the confirmation below says so.
  function cancelNativeExitRequest() {
    exitRequestPending = false;
    void invoke("cmd_exit_request_answer", { answer: "cancel" }).catch((error) =>
      diagnostics.warn("desktop:exit-cancel", error),
    );
  }

  async function answerNativeExitRequest() {
    // A repeat while one is open: the native side holds it without a second
    // request, so this answers nothing and must not cancel the first.
    if (exitRequestPending) return;
    exitRequestPending = true;
    // The quit questions are only needed once a quit is asked for, so their code
    // is its own chunk rather than part of startup. A chunk that will not load
    // cancels the quit and says why: a quit that skipped its questions could end
    // a running agent unasked.
    let quitCode: Awaited<ReturnType<typeof loadQuitCode>>;
    try {
      quitCode = await loadQuitCode();
    } catch (error) {
      diagnostics.error("desktop:quit-guard", error);
      toastStore.error(`Couldn't check what quitting would end, so Waylode stays open. ${formatErrorRaw(error)}`);
      cancelNativeExitRequest();
      return;
    }
    // A managed Codex or Claude run does not outlive this app with either
    // terminal backend unless a hosted Manvi holds it (Settings → Agents, and
    // an installed Manvi that can): otherwise the exit closes the sidecar and
    // the sidecar cancels its runs. So that question is asked before the
    // terminals', unconditionally; with a hosted Manvi it is the leave/stop one.
    const managedRuns = await quitCode.decideQuitManagedRuns({
      ask: askConfirm,
      askHosted: askChoice,
      hosted: async () => (await quitCode.readTerminalBackend()).managed?.hosted === true,
      listRuns: listAllLiveRuns,
      displayName,
      onError: (what, error) => diagnostics.warn("desktop:quit-guard", `Couldn't check ${what}. ${formatErrorRaw(error)}`),
    });
    if (managedRuns.cancelled) { cancelNativeExitRequest(); return; }
    // With the terminal host, sessions can outlive this app: a quit with any
    // running asks whether to leave them or stop them. In-process, quitting
    // ends every PTY, and an agent's work in progress with it; every other way
    // an agent's tab goes away leaves it running, so that quit asks too.
    const decision = await quitCode.decideQuitTerminals({
      ask: askChoice,
      displayName,
      onError: (what, error) => diagnostics.warn("desktop:quit-guard", `Couldn't check ${what}. ${formatErrorRaw(error)}`),
    });
    if ("cancelled" in decision) { cancelNativeExitRequest(); return; }
    const terminals: QuitTerminals | undefined = decision.backend === "host" ? decision.terminals : undefined;
    const terminalAgents = decision.backend === "host" ? [] : await quitCode.quitRisks(get(terminalSessions), {
      onError: (what, error) => diagnostics.warn("desktop:quit-guard", `Couldn't check ${what}. ${formatErrorRaw(error)}`),
    });
    // Mavi agents end with the app whatever the terminal backend keeps.
    const maviAgents = quitCode.maviQuitRisks(
      quitCode.maviStore.records,
      (record) => quitCode.maviStore.summaryOf(record),
      (record) => quitCode.maviStore.queues[record.key]?.length ?? 0,
    );
    const agents = [...terminalAgents, ...maviAgents];
    if (agents.length > 0) {
      const listed = agents.slice(0, 5).map((record) => `• ${record.label} — ${displayName(record.repoPath)}`).join("\n");
      const omitted = agents.length > 5 ? `\n…and ${agents.length - 5} more` : "";
      const quit = await askConfirm({
        title: agents.length === 1 ? "Quit While an Agent Is Running?" : `Quit While ${agents.length} Agents Are Running?`,
        message: `${listed}${omitted}\nQuitting Waylode ends ${agents.length === 1 ? "this agent" : "these agents"} and whatever ${agents.length === 1 ? "it is" : "they are"} in the middle of.${maviAgents.some((a) => a.resumable) ? "\nMavi threads can be resumed after you reopen Waylode." : ""}`,
        confirmLabel: agents.length === 1 ? "Quit and End Agent" : "Quit and End Agents",
        cancelLabel: "Keep Working",
        destructive: true,
      });
      if (!quit) { cancelNativeExitRequest(); return; }
    }
    const gitActions = gitActionCount(get(repoStore.mutationActivity));
    if (gitActions > 0) {
      const wait = await askConfirm({ title: "Finish Git Actions Before Quit?",
        message: `${gitActions} Git action${gitActions === 1 ? " is" : "s are"} still running. Wait for them before quitting.`,
        confirmLabel: "Wait and Quit", cancelLabel: "Keep Working" });
      if (!wait) { cancelNativeExitRequest(); return; }
      try { await waitForGitIdle(repoStore.mutationActivity); }
      catch (error) { toastStore.error(formatError(error)); cancelNativeExitRequest(); return; }
    }

    if (editorFileSaveQueue.pending > 0) {
      const pending = editorFileSaveQueue.pending;
      const waitForSaves = await askConfirm({
        title: "Finish Saving Before Quit?",
        message: `${pending} editor ${pending === 1 ? "save is" : "saves are"} still in progress. Waylode can wait for accepted writes before quitting.`,
        confirmLabel: "Wait and Quit",
        cancelLabel: "Keep Editing",
      });
      if (!waitForSaves) {
        cancelNativeExitRequest();
        return;
      }
      toastStore.info("Finishing editor saves before quitting…");
      await editorFileSaveQueue.whenIdle();
    }

    if (hasUnsavedEditorDrafts()) {
      const drafts = unsavedEditorDrafts();
      const fileCount = drafts.reduce((total, entry) => total + entry.paths.length, 0);
      const preview = drafts
        .flatMap((entry) => entry.paths.map((path) => `${displayName(entry.repo)} — ${path}`))
        .slice(0, 5)
        .map((path) => `• ${path}`)
        .join("\n");
      const omitted = Math.max(0, fileCount - 5);
      const confirmed = await askConfirm({
        title: "Quit with Unsaved Edits?",
        message: `${fileCount} unsaved editor ${fileCount === 1 ? "draft" : "drafts"} across ${drafts.length} ${drafts.length === 1 ? "repository" : "repositories"}:\n${preview}${omitted > 0 ? `\n…and ${omitted} more` : ""}\nConflict drafts are retained for recovery when local storage is available. Other editor drafts, including proposal edits, will be discarded.`,
        confirmLabel: "Quit Without Saving",
        cancelLabel: "Keep Editing",
      });
      if (!confirmed) {
        cancelNativeExitRequest();
        return;
      }
    }

    if (gitActionCount(get(repoStore.mutationActivity)) > 0) {
      toastStore.info("A Git action started while confirming quit. Try again when it finishes.");
      cancelNativeExitRequest();
      return;
    }
    flushBeforeExit();
    exitApproved = true;
    try {
      const quitChoices = {
        ...(terminals ? { terminals } : {}),
        ...(managedRuns.managed ? { managed: managedRuns.managed } : {}),
      };
      await invoke("cmd_exit_app", quitChoices);
    } catch (error) {
      exitApproved = false;
      cancelNativeExitRequest();
      diagnostics.error("desktop:exit", error);
      toastStore.error(`Couldn't quit Waylode. ${formatError(error)}`);
    }
  }

  /**
   * Saves everything still waiting on a timer — the workspace, conflict
   * drafts, diagnostics, interface preferences. A native quit may end the
   * process without `pagehide`, so it cannot be left to the page-hide flush.
   * A failed save is reported and the quit goes ahead.
   */
  function flushBeforeExit() {
    for (const failure of flushPendingWrites()) diagnostics.error("desktop:exit-flush", failure);
    // Reporting a failure scheduled one more diagnostics save.
    diagnostics.flush();
  }

  onMount(() => {
    applyPlatformClass();
    // HMR/unmount can tear the component down while the async subscription
    // chain is still awaiting; listeners tracked after dispose unlisten
    // immediately instead of leaking past the component.
    const listeners = createListenerTracker();
    const { track } = listeners;

    // When waking from Stage 2 hibernation (?wake=1), defer chunk warming
    // briefly so the active surface hydrates and paints Frame 1 first.
    const wakingFromHibernation =
      typeof window !== "undefined" && window.location.search.includes("wake=1");
    if (wakingFromHibernation) {
      try {
        const url = new URL(window.location.href);
        url.searchParams.delete("wake");
        const cleanUrl = url.pathname + (url.searchParams.toString() ? `?${url.searchParams.toString()}` : "") + url.hash;
        window.history.replaceState(window.history.state, "", cleanUrl);
      } catch {
        // Ignore restricted history state in synthetic test hosts.
      }
      const warmTimer = setTimeout(() => {
        if (!listeners.disposed) warmStartupChunks();
      }, 650);
      track(() => clearTimeout(warmTimer));
    } else {
      warmStartupChunks();
    }

    void loadPostMountBoot()
      .then(({ startPostMountBoot }) => {
        if (listeners.disposed) return;
        startPostMountBoot({
          track,
          isDisposed: () => listeners.disposed,
          hasOpenModal: () =>
            isRebaseModalOpen ||
            isCloneModalOpen ||
            isSettingsModalOpen ||
            isShortcutsOpen ||
            isDiagnosticsOpen ||
            isBranchCleanupOpen ||
            get(setupWizard).open,
          onFlushBeforeHibernate: flushBeforeExit,
        });
      })
      .catch((error) => diagnostics.warn("boot:post-mount", error));

    track(installBackgroundScope({
      subscribe: repoStore.subscribe,
      target: document,
      apply: (scope) => {
        const trusted = pathsTrustedForBackground(
          get(repoStore).openTabs,
          scope.activeKey,
        );
        const background = {
          activeKey: trusted.activeKey,
          retainedKeys: trusted.retainedKeys,
          visible: scope.visible,
        };
        liveIndex.setScope(background);
        autoInit.setScope(background);
        setDocsVaultRefreshScope(background);
        repoMetrics.setScope(background);
      },
    }));

    const guardBrowserUnload = (event: BeforeUnloadEvent) => {
      flushBeforeExit();
      if (exitApproved || !hasUnsavedEditorDrafts()) return;
      event.preventDefault();
      // Browsers intentionally ignore custom text but require a value to show
      // their native data-loss confirmation.
      event.returnValue = "";
    };
    window.addEventListener("beforeunload", guardBrowserUnload);
    track(() => window.removeEventListener("beforeunload", guardBrowserUnload));

    // Arm the native side only after its listener exists. This prevents a
    // startup failure from trapping an exit request with nobody to answer it.
    // The quit request is broadcast to every window; only main answers it.
    const exitListenReady = isPopoutMode
      ? Promise.resolve()
      : listen<void>("gitpulse-exit-requested", () => {
          // Before any await: this is what tells the native side the page lives.
          void invoke("cmd_exit_request_answer", { answer: "seen" }).catch((error) =>
            diagnostics.warn("desktop:exit-seen", error),
          );
          void answerNativeExitRequest();
        }).then(
          (unlisten) => {
            track(unlisten);
            if (listeners.disposed) return;
            void invoke("cmd_set_exit_guard_ready").catch((error) =>
              diagnostics.warn("boot:exit-guard", error),
            );
          },
          (error) => diagnostics.warn("boot:exit-listener", error),
        );

    // The command palette opens Diagnostics through this window event.
    const openDiagnostics = () => {
      isDiagnosticsOpen = true;
    };
    window.addEventListener("gitpulse:diagnostics", openDiagnostics);
    track(() => window.removeEventListener("gitpulse:diagnostics", openDiagnostics));

    // Every feature assumes a git it can drive. Say so once, plainly, rather
    // than letting the first command fail with "no such program" or an
    // unknown `git switch`. Deferred until after `cmd_main_ready` so spawning
    // `git --version` does not contend with cold-launch first paint.
    const runDeferredGitPreflight = () => {
      void repoStore.gitPreflight().then(
        (preflight) => {
          const problem = preflightProblem(preflight);
          if (problem && !listeners.disposed) toastStore.error(problem, undefined, 0);
        },
        (error) => diagnostics.warn("boot:git-preflight", error),
      );
    };
    // Opt-in per repository; with nothing enabled each tick does no work.
    track(repoStore.startAutoFetch());
    // File-backed keybindings (~/.config/waylode/keybindings.json) with live reload & localStorage fallback.
    track(initKeybindingsBridge());

    const openShortcuts = () => {
      isShortcutsOpen = true;
    };
    window.addEventListener("gitpulse:shortcuts", openShortcuts);
    track(() => window.removeEventListener("gitpulse:shortcuts", openShortcuts));

    // The status bar can request the palette before its lazy chunk exists.
    // After the first mount, the palette handles this event itself.
    const openDeferredPalette = (event: Event) => {
      if (!paletteMounted) openCommandPalette(readPaletteInitialQueryFromEvent(event));
    };
    window.addEventListener("gitpulse:palette", openDeferredPalette);
    track(() => window.removeEventListener("gitpulse:palette", openDeferredPalette));

    const openSettings = () => {
      isSettingsModalOpen = true;
    };
    window.addEventListener("gitpulse:settings", openSettings);
    track(() => window.removeEventListener("gitpulse:settings", openSettings));

    const openSettingsWithSection = (event: Event) => {
      const detail = (event as CustomEvent<{ section?: unknown; setting?: unknown }>).detail;
      const section = detail?.section;
      if (typeof section !== "string" || section.length === 0) return;
      const typed = section as SettingsSectionId;
      const setting = typeof detail?.setting === "string" && detail.setting.length > 0 ? detail.setting : null;
      requestedSettingsSection = typed;
      requestedSettingsSetting = setting;
      if (!isSettingsModalOpen) {
        void openSettingsSection(typed, setting ?? undefined);
      }
    };
    window.addEventListener("waylode:open-settings", openSettingsWithSection);
    track(() => window.removeEventListener("waylode:open-settings", openSettingsWithSection));
    window.addEventListener("gitpulse:branch-cleanup", openBranchCleanupDialog);
    track(() => window.removeEventListener("gitpulse:branch-cleanup", openBranchCleanupDialog));
    // The view bar's search runs the palette inline, outside this component:
    // its Clone and Rebase commands reach these dialogs by event.
    window.addEventListener("gitpulse:clone", openCloneDialog);
    track(() => window.removeEventListener("gitpulse:clone", openCloneDialog));
    window.addEventListener("gitpulse:rebase", openRebaseDialog);
    track(() => window.removeEventListener("gitpulse:rebase", openRebaseDialog));
    const openToolsSetup = () => {
      ensureToolsStatusProbed();
      openSetupWizard("devmap", "explain");
    };
    window.addEventListener("gitpulse:setup-tools", openToolsSetup);
    track(() => window.removeEventListener("gitpulse:setup-tools", openToolsSetup));

    let appBracketPrefix: "[" | "]" | null = null;
    let appBracketTimer: ReturnType<typeof setTimeout> | null = null;
    const setAppBracket = (prefix: "[" | "]") => {
      appBracketPrefix = prefix;
      if (appBracketTimer !== null) clearTimeout(appBracketTimer);
      appBracketTimer = setTimeout(() => {
        appBracketPrefix = null;
        appBracketTimer = null;
      }, 800);
    };

    const escapeBrowserFocus = () => {
      const target =
        document.querySelector<HTMLElement>('[data-view-tab], [role="tab"][aria-selected="true"]') ??
        document.getElementById(VIEW_PANE_ID);
      target?.focus();
    };
    window.addEventListener("gitpulse:escape-browser", escapeBrowserFocus);
    track(() => window.removeEventListener("gitpulse:escape-browser", escapeBrowserFocus));

    const jumpMaviWaiting = async (delta: 1 | -1) => {
      try {
        const [{ maviStore }, { nextNeedsYouThread }, { showMaviThread }] = await Promise.all([
          import("./lib/mavi/store.svelte"),
          import("./lib/mavi/triageJump"),
          import("./lib/mavi/navigate"),
        ]);
        const target = nextNeedsYouThread(
          maviStore.records,
          (record) => maviStore.status(record),
          maviStore.openKey,
          delta,
        );
        if (target) void showMaviThread(target.key);
        else toastStore.info("No Manvi approvals or questions waiting.");
      } catch (error) {
        diagnostics.error("mavi:triage-jump", error);
        toastStore.error("Could not jump to Manvi threads: part of the app failed to load.");
      }
    };

    const stepWorktreeReviewFallback = async (delta: 1 | -1) => {
      const repo = $repoStore.currentPath;
      if (!repo) return;
      try {
        // Dirty counts are all the review queue reads.
        const list = await invoke<WorktreeInfo[]>("cmd_list_worktrees", { repoPath: repo, depth: "dirty" });
        const queue = dirtyReviewQueue(list);
        const next = stepReviewQueue(queue, repo, delta);
        if (!next) {
          toastStore.info("No dirty worktrees in review queue.");
          return;
        }
        const opened = await repoStore.openRepo(next.path);
        if (opened) void repoStore.previewUncommitted(next.path);
      } catch {
        toastStore.info("Could not inspect worktree review queue.");
      }
    };

    const menuOrDirect = (id: string, direct: () => boolean): boolean =>
      menuItemOrDirect(() => runMenuItem({ id, repo_path: get(repoStore).currentPath }), isTauri(), direct);

    const dispatchKeyAction = (action: string, fromLeader = false): boolean => {
      const gitHandled = dispatchGitShortcutAction(action, fromLeader, { openCommandPalette });
      if (gitHandled !== null) return gitHandled;
      switch (action) {
        case "focus.toggle":
          focusModeStore.toggle();
          return true;
        case "agent.next":
        case "agent.prev": {
          const delta = action === "agent.next" ? 1 : -1;
          void Promise.all([
            import("./lib/mavi/store.svelte"),
            import("./lib/mavi/navigate"),
          ]).then(
            ([{ maviStore }, { showMaviThread }]) => {
              const nextKey = stepMaviThreadKey(
                maviStore.records,
                maviStore.openKey,
                delta,
              );
              if (nextKey) void showMaviThread(nextKey);
              else toastStore.info("No agent threads open yet.");
            },
            (error) => {
              diagnostics.error("mavi:step-thread", error);
              toastStore.error("Could not switch agent threads: part of the app failed to load.");
            },
          );
          return true;
        }
        case "agent.next_urgent":
        case "mavi.next_waiting":
          void jumpMaviWaiting(1);
          return true;
        case "mavi.prev_waiting":
          void jumpMaviWaiting(-1);
          return true;
        case "worktree.next_review":
        case "worktree.prev_review":
          if (dispatchKeymapSurfaceAction(action)) return true;
          if ($repoStore.currentPath) {
            void stepWorktreeReviewFallback(action === "worktree.next_review" ? 1 : -1);
            return true;
          }
          if (fromLeader) {
            toastStore.info("Open a repository to step worktrees.");
            return true;
          }
          return false;
        case "mavi.approve":
        case "mavi.deny":
          // Mavi stays mounted under Fleet, Tasks and Agents and beneath the
          // expanded terminal dock; a request that is not on screen is not answered.
          if (
            $interfaceStore.globalSurface === "repository" &&
            $repoStore.activeTab === "mavi" &&
            !viewCoveredByTerminal &&
            dispatchKeymapSurfaceAction(action)
          )
            return true;
          if (fromLeader) {
            toastStore.info("No active Manvi permission request.");
            return true;
          }
          return false;
        case "diff.next_file":
        case "diff.prev_file":
        case "diff.next_hunk":
        case "diff.prev_hunk":
        case "diff.stage_line":
        case "diff.unstage_line":
        case "git.stage_hunk":
        case "git.unstage_hunk":
        case "git.graph_next":
        case "git.graph_prev":
        case "code.goto_definition":
          if (dispatchKeymapSurfaceAction(action)) return true;
          return fromLeader;
        // These three go through the action registry, the owner of their
        // spec 005 gates: a leader stroke must not open a surface or the dock
        // that Settings turned off or hid.
        case "agents.open":
          runGatedAction("surface.agents");
          return true;
        case "fleet.open":
          runGatedAction("surface.fleet");
          return true;
        case "palette.open":
          if (!paletteMounted) {
            openCommandPalette();
            return true;
          }
          window.dispatchEvent(new CustomEvent("gitpulse:palette"));
          return true;
        case "shortcuts.open":
          isShortcutsOpen = true;
          return true;
        case "settings.open":
          isSettingsModalOpen = true;
          return true;
        case "terminal.dock":
          if ($repoStore.currentPath) {
            repoStore.toggleTerminal();
            return true;
          }
          return false;
        case "zen.toggle":
          interfaceStore.toggleZenMode();
          return true;
        case "appearance.toggle_theme":
          return menuOrDirect("toggle-theme", () => {
            themeStore.toggle();
            return true;
          });
        case "repo.open":
          return menuOrDirect("open", () => {
            void repoStore.pickAndOpenRepo();
            return true;
          });
        case "repo.clone":
          return menuOrDirect("clone", () => {
            openCloneDialog();
            return true;
          });
        case "repo.reopen_tab":
          return menuOrDirect("reopen-repo-tab", () => {
            void repoStore.reopenLastClosed();
            return true;
          });
        case "git.refresh":
          return menuOrDirect("refresh", () => {
            if (!$repoStore.currentPath) return fromLeader;
            void repoStore.refresh();
            return true;
          });
        case "zoom.in":
          interfaceStore.zoomIn();
          return true;
        case "zoom.out":
          interfaceStore.zoomOut();
          return true;
        case "zoom.reset":
          interfaceStore.resetZoom();
          return true;
        case "view.work":
        case "view.code":
        case "view.history":
        case "view.insights":
        case "view.mavi": {
          const tab = action.slice("view.".length) as "work" | "code" | "history" | "insights" | "mavi";
          if ($repoStore.currentPath && !viewDisabled(tab, get(featureStore).disabled)) {
            interfaceStore.setGlobalSurface("repository");
            repoStore.setActiveTab(tab);
            return true;
          }
          return fromLeader;
        }
        default:
          return false;
      }
    };

    // Set once the shell's handlers are subscribed below, so a chord the menu
    // does not bind runs the same handler, behind the same gate, as its item.
    let runMenuItem: (event: NativeEvent) => boolean = () => false;

    const handleGlobalKeydown = (e: KeyboardEvent) => {
      // Set for these keys whatever they are bound to now: WebView2 acts on them itself.
      const menuChord = isTauri() ? offMacMenuKey(e, macos) : null;
      if (shouldSkipWebviewShortcut(e, isTauri())) {
        // The menu runs the item, and while that item is off nothing takes the key.
        if (menuChord) e.preventDefault();
        return;
      }
      if (menuChord && shellOwnsKey(e)) {
        // The terminal has had the key; this only stops WebView2 from also
        // reloading the page or opening its own find bar.
        e.preventDefault();
        return;
      }
      const isInput =
        e.target instanceof HTMLInputElement ||
        e.target instanceof HTMLTextAreaElement ||
        (e.target as HTMLElement | null)?.isContentEditable;
      const disabledFeatures = get(featureStore).disabled;

      if (!isInput && keymapStore.getState().leaderActive) {
        e.preventDefault();
        e.stopPropagation();
        e.stopImmediatePropagation();
        const leaderAction = keymapStore.resolveLeaderStroke(e);
        if (leaderAction) dispatchKeyAction(leaderAction, true);
        return;
      }

      if (!isInput && keymapStore.isLeaderTrigger(e, macos)) {
        e.preventDefault();
        e.stopPropagation();
        e.stopImmediatePropagation();
        keymapStore.enterLeader();
        return;
      }

      if (!isInput && !e.metaKey && !e.ctrlKey && !e.altKey) {
        if (appBracketPrefix) {
          const seqHit = keymapStore.resolveSequence(appBracketPrefix, e, "global");
          if (seqHit?.kind === "unbound") {
            appBracketPrefix = null;
            e.preventDefault();
            return;
          }
          if (seqHit?.kind === "action" && dispatchKeyAction(seqHit.action)) {
            appBracketPrefix = null;
            e.preventDefault();
            return;
          }
        }
        if (e.key === "[" || e.key === "]") {
          setAppBracket(e.key);
        } else if (e.key.toLowerCase() === "w" && appBracketPrefix) {
          const delta = appBracketPrefix === "]" ? 1 : -1;
          appBracketPrefix = null;
          e.preventDefault();
          jumpMaviWaiting(delta);
          return;
        } else {
          appBracketPrefix = null;
        }
      } else if (!e.altKey) {
        appBracketPrefix = null;
      }

      // Single unified keymap resolution: handles all global bindings, Settings
      // rebinds, unbinds, allowInInput rules, and spec 005 feature gates.
      const keymapHit = keymapStore.resolveGlobal(e, {
        isInput: Boolean(isInput),
        mac: macos,
        disabledFeatures,
      });
      if (keymapHit?.kind === "unbound") {
        e.preventDefault();
        e.stopPropagation();
        return;
      }

      if (keymapHit?.kind === "action") {
        switch (keymapHit.action) {
          case "palette.open":
            if (!paletteMounted) {
              e.preventDefault();
              openCommandPalette();
              return;
            }
            break;
          case "search.find":
            if (
              !isImeComposition(e) &&
              fieldOwnsFindChord({
                hasRepository: Boolean($repoStore.currentPath),
                defaultPrevented: e.defaultPrevented,
              })
            ) {
              e.preventDefault();
              focusPageSearch();
              return;
            }
            break;
          default:
            if (dispatchKeyAction(keymapHit.action)) {
              e.preventDefault();
              return;
            }
            break;
        }
      }

      if (
        isCommitSearchChord(e) &&
        !isImeComposition(e) &&
        fieldOwnsFindChord({
          hasRepository: Boolean($repoStore.currentPath),
          defaultPrevented: e.defaultPrevented,
        })
      ) {
        e.preventDefault();
        focusPageSearch();
        return;
      }
      if (menuChord && !e.defaultPrevented) {
        // Prevented even when the item is off: WebView2 would act on the key.
        e.preventDefault();
        // Rebound or unbound in Settings: the old chord runs nothing.
        if (isImeComposition(e) || !offMacMenuChord(e, macos)) return;
        if (menuChord === "focus-filter") {
          // An F was the field's above; this one is typed on a layout without it.
          if ($repoStore.currentPath) focusPageSearch();
        } else {
          runMenuItem({ id: menuChord, repo_path: get(repoStore).currentPath });
        }
        return;
      }
      // ⌥1…⌥n selects a section of the ACTIVE view. Matched on `code` because ⌥1 on a Mac produces "¡".
      if (!isInput && $repoStore.currentPath) {
        const section = sectionForChord($repoStore.activeTab, {
          alt: e.altKey,
          ctrl: e.ctrlKey,
          meta: e.metaKey,
          shift: e.shiftKey,
          code: e.code,
        }, $featureStore.disabled);
        if (section) {
          e.preventDefault();
          interfaceStore.setGlobalSurface("repository");
          repoStore.setViewSection($repoStore.activeTab, section.id);
          return;
        }
      }
      if (!isInput && e.key === "?" && !e.metaKey && !e.ctrlKey) {
        e.preventDefault();
        isShortcutsOpen = true;
        return;
      }
    };
    window.addEventListener("keydown", handleGlobalKeydown);
    track(() => window.removeEventListener("keydown", handleGlobalKeydown));

    if (isTauri() && !isPopoutMode) {
      let notified = false;
      // One diagnostic per distinct failure: the store republishes every tick,
      // and a refusal that repeats is one fault, not one per tick (a build with
      // one missing section id logged over a thousand).
      const reportedMenuFailures = new Set<string>();
      const sync = createMenuSync(
        dropRefusedActions(
          (state) => invoke<void>("cmd_set_menu_state", { presentation: state }),
          (id) =>
            diagnostics.error(
              "desktop:menu-state",
              `The native menu refused "${id}"; it is left out of the menu. The frontend and native action tables disagree.`,
            ),
        ),
        (error) => {
          const message = formatError(error);
          if (!reportedMenuFailures.has(message) && reportedMenuFailures.size < 32) {
            reportedMenuFailures.add(message);
            diagnostics.error("desktop:menu-state", error);
          }
          if (!notified) {
            notified = true;
            toastStore.error(`Native menu update failed: ${formatError(error)}`);
          }
        },
      );
      track(nativeMenuState.subscribe((state) => sync.update(state)));
      track(() => sync.dispose());
    }

    async function focusAgentRequest(id: string) {
      if (id.startsWith("term:")) {
        const sessionId = id.slice("term:".length);
        // A Mavi thread asking for the reader is listed by its agent session.
        const { showMaviSession } = await import("./lib/mavi/navigate");
        if (await showMaviSession(sessionId)) return;
        const record = sessionByNativeId(get(terminalSessions), sessionId);
        if (record) {
          const outcome = await focusTerminalSession(record);
          if (outcome.ok) return;
          if (record.taskRunId) {
            try {
              const { openTaskForRun } = await import("./lib/workbench/taskOpen");
              await openTaskForRun(record.taskRunId);
              return;
            } catch {
              // Fall through to Agents surface + toast below.
            }
          }
        }
        toastStore.info("That agent session is no longer active.");
        interfaceStore.setAgentsOpen(true);
        return;
      }
      if (id.startsWith("run:")) {
        const runId = id.slice("run:".length);
        try {
          const { openTaskForRun } = await import("./lib/workbench/taskOpen");
          await openTaskForRun(runId);
          return;
        } catch {
          toastStore.info("That agent run is no longer waiting.");
          interfaceStore.setAgentsOpen(true);
          return;
        }
      }
      if (id.startsWith("inbox:")) {
        const threadKey = id.slice("inbox:".length);
        const targetRepo =
          get(nativeMenuState).agentRequests.find((req) => req.id === id)?.repoPath ?? null;
        requestInboxFocus(threadKey, targetRepo);
        interfaceStore.setAgentsOpen(true);
        window.dispatchEvent(new CustomEvent("gitpulse:inbox-changed"));
        return;
      }
      interfaceStore.setAgentsOpen(true);
    }

    const shellHandlers: NativeShellHandlers = {
      // A first pick waits for its chunk; the pick is only run if the workspace
      // is still the one it was made on and no quit has been asked for since.
      ...createLazyMenuCommands(
        undefined,
        createMenuPickGuard({
          readRepo: () => get(repoStore),
          quitRequested: () => exitRequestPending,
          promptOpen: isPromptOpen,
        }),
      ),
      canDispatch: (event) =>
        !exitRequestPending &&
        !(isPromptOpen() && blockedWhilePrompting(event.id)) &&
        canDispatchMenuEvent(event, get(nativeMenuState), get(repoStore)),
      open: () => void repoStore.pickAndOpenRepo(),
      clone: openCloneDialog,
      settings: () => {
        isSettingsModalOpen = true;
      },
      refresh: () => void repoStore.refresh(),
      toggleTheme: () => themeStore.toggle(),
      themeSystem: () => themeStore.setPreference("system"),
      themeLight: () => themeStore.setTheme("light"),
      themeDark: () => themeStore.setTheme("dark"),
      setTab: (tab, section) => {
        if (!$repoStore.currentPath) {
          toastStore.info("Open a repository to navigate its views.");
          return;
        }
        interfaceStore.setGlobalSurface("repository");
        // The tray, the status popover's Conflicts card and its `3` key all
        // send Overview while a merge is stopped; Overview leads with the
        // editor then, so land on it rather than wherever the rows were left.
        const operation = $repoStore.operation;
        if (tab === "work" && section === "overview" &&
          (operation.operation !== null || operation.probeFailed || get(repoStore.conflictedCount) > 0)) {
          requestConflictsFocus();
        }
        repoStore.setActiveTab(tab, section);
      },
      shortcuts: openShortcuts,
      diagnostics: openDiagnostics,
      documentation: () => openHelpPage("blob/main/docs/FEATURES.md"),
      releaseNotes: () => openHelpPage("releases"),
      reportIssue: () => openHelpPage("issues/new/choose"),
      setupTools: openToolsSetup,
      enterSafeMode: () =>
        void loadModsBoot()
          .then((boot) => boot.enterSafeMode(reportMods))
          .catch((error) => reportMods(modsFailureMessage("enter Safe Mode", error))),
      openWalkthrough: () => {
        isSettingsModalOpen = false;
        window.dispatchEvent(new CustomEvent("waylode:open-walkthrough"));
      },
      openPermissions: () => void openSettingsSection("permissions"),
      zoomIn: () => interfaceStore.zoomIn(),
      zoomOut: () => interfaceStore.zoomOut(),
      resetZoom: () => interfaceStore.resetZoom(),
      fleet: () => interfaceStore.setFleetOpen(true),
      agents: () => interfaceStore.setAgentsOpen(true),
      focusAgent: (id) => void focusAgentRequest(id),
      terminalDock: () => repoStore.toggleTerminal(),
      rebase: openRebaseDialog,
      palette: () => openCommandPalette(),
      focusFilter: () => void focusCommitSearch(),
      openRecent: (path) => void openFromExternal(path),
      openRepo: (path) => void openFromExternal(path),
      openDropped: (paths) =>
        void import("./lib/files/openDropped")
          .then(({ openDroppedPaths }) => openDroppedPaths(paths))
          .catch((error) => toastStore.error(formatError(error))),
      closeRepoTab: () => void repoStore.closeActiveTab(),
      nextRepoTab: () => void repoStore.nextTab(),
      prevRepoTab: () => void repoStore.prevTab(),
      reopenRepoTab: () => void repoStore.reopenLastClosed(),
      jumpRepoTab: (digit) => {
        interfaceStore.setGlobalSurface("repository");
        void repoStore.activateTabByDigit(digit);
      },
      openError: (message) => toastStore.error(message),
      setDropActive: (active) => {
        setDropOverlay(active);
      },
    };
    // Every boot step fails independently: a throw in restoreWorkspace must
    // not take down, say, the repo-changed listener registration with it.
    // Boot errors surface between renders, so unlike pane crash reports they
    // need no setTimeout deferral.
    // Views derived from the checkout's files. Shared by watcher events and by
    // the status poll, which sees the nested edits the non-recursive worktree
    // watch cannot.
    const fileDerivedTargets = {
      metrics: (repo: string, touched: RepoChange | null) => repoMetrics.invalidate(repo, touched),
      // Live index: gated incremental `devmap build` when the map is stale
      // (or the watcher dirty signal forces it) and no build is in flight.
      codeIndex: (repo: string) => liveIndex.onRepoChanged(repo),
      docs: (repo: string) => onDocsRepoChanged(repo),
      openDocuments: (repo: string, touched: RepoChange | null) =>
        void refreshHeldDocuments(repo, touched),
    };
    track(
      repoStore.onPolledChange((repo, polled) => {
        const blocked = get(repoStore).openTabs.some(
          (tab) => tab.trustRequired === true && tab.path === repo,
        );
        // Repository state is the poll's own result, already applied.
        routeRepoChange(repo, polled, blocked, { ...fileDerivedTargets, repoState: () => {} });
      }),
    );
    const applyBootSnapshot = (snapshot: BootSnapshot) => {
      bootCoordinator.applyBootSnapshot(snapshot);
    };
    const bootPromise = bootCoordinator.runReadyGate(
      {
        subscribeNativeShell: (handlers) => {
          runMenuItem = (event) => dispatchNativeMenu(event, handlers);
          return subscribeNativeShell(handlers);
        },
        bootSnapshot: isTauri() ? fetchBootSnapshot : undefined,
        applyBootSnapshot,
        takePendingOpen: isPopoutMode ? async () => null : takePendingOpen,
        restoreWorkspace: () => repoStore.restoreWorkspace({ deferBackground: true }),
        safeMode: async () => (await crashDeps.safeMode()).active,
        openRepo: openFromExternal,
        syncRecentMenu: isPopoutMode
          ? async () => undefined
          : () => syncRecentMenu([...get(repoStore).recentRepos]),
        handleRepoChanged: (path, change) => {
          activity.noteWatcherEvent();
          const blocked = path
            ? get(repoStore).openTabs.some((tab) => tab.trustRequired === true && tab.path === path)
            : false;
          routeRepoChange(path, change ?? null, blocked, {
            ...fileDerivedTargets,
            repoState: (repo, touched) => void repoStore.handleRepoChanged(repo, touched),
          });
        },
        listenRepoChanged: (changed) =>
          listen<RepoChangedPayload>("repo-changed", (event) =>
            changed(event.payload?.path, readRepoChange(event.payload?.change)),
          ),
        track,
        onError: (step, err) => diagnostics.warn(`boot:${step}`, err),
      },
      [...$repoStore.recentRepos],
      shellHandlers,
    );

    // Sessions ended together by one external signal: say what ended them and
    // offer to resume their Claude conversations.
    const incidentsListenReady = watchIncidents(listen).then(
      (unlisten) => track(unlisten),
      (error) => diagnostics.warn("boot:terminal-incident", error),
    );

    // Build progress. A cold index of a large repository is several minutes of
    // an otherwise empty Map pane, and the kernel already prints the stage it
    // has reached; this is the only thing that carries it to the UI.
    const devmapListenReady = listen<DevmapBuildProgress>("devmap-build-progress", (event) => {
      const payload = event.payload;
      if (!payload?.repository) return;
      liveIndex.onBuildProgress(payload.repository, payload.stage, payload.total_stages);
    }).then(
      (unlisten) => track(unlisten),
      (err) => diagnostics.warn("boot:devmap-build-progress", err),
    );

    // A watched checkout vanished (worktree removed, directory moved). The
    // watcher never announces a dead path as a change, so this is the only
    // way its tab learns it is gone.
    const repoGoneListenReady = listen<RepoGonePayload>("repo-gone", (event) => {
      const path = event.payload?.path;
      if (path) repoStore.markRepoGone(path);
    }).then(
      (unlisten) => track(unlisten),
      (err) => diagnostics.warn("boot:repo-gone", err),
    );

    // A coverage report was written. Reports are usually gitignored, so
    // `repo-changed` never carries this.
    const coverageArtifactsListenReady = listen<CoverageArtifactsChangedPayload>("coverage-artifacts-changed", (event) => {
      const path = event.payload?.path;
      if (!path) return;
      const blocked = get(repoStore).openTabs.some((tab) => tab.trustRequired === true && tab.path === path);
      if (!blocked) handleCoverageArtifactsChanged(path);
    }).then(
      (unlisten) => track(unlisten),
      (err) => diagnostics.warn("boot:coverage-artifacts-changed", err),
    );

    // Git is pointed at a Waylode hook folder whose hooks stay missing or out of
    // date until the person acts. It stays up until the person closes it.
    const gitHooksLostListenReady = listen<GitHooksLostPayload>("git-hooks-lost", (event) => {
      const { path, problem } = event.payload ?? {};
      if (problem) toastStore.error(`${path}: ${problem}`, undefined, 0);
    }).then(
      (unlisten) => track(unlisten),
      (err) => diagnostics.warn("boot:git-hooks-lost", err),
    );

    // The action journal follows the durable ledger rather than accumulating
    // in memory. Every guarded mutation announces its cursor; active repos
    // debounce into a combined sync while inactive repos are marked dirty and
    // catch up lazily on tab focus.
    const ledgerListenReady = listen<LedgerAppended>("ledger-appended", (event) => {
      const path = event.payload?.repo_path;
      if (path) harnessStore.onLedgerAppended(path);
    }).then(
      // `track` takes the unlisten, not the promise of one. Routing it through
      // the tracker is what makes a listener that resolves *after* teardown
      // unregister itself instead of outliving the webview.
      (unlisten) => track(unlisten),
      (err) => diagnostics.warn("boot:ledger-appended", err),
    );

    // The tray, the status popover and a refused quit ask for the Keep Awake
    // section natively; route them through the one section-opening path so an
    // already-open modal switches too.
    const awakeOpenSettingsListenReady = listen<string>("awake-open-settings", (event) => {
      void openSettingsSection(isSettingsSectionId(event.payload) ? event.payload : "awake");
    }).then(
      (unlisten) => track(unlisten),
      (err) => diagnostics.warn("boot:awake-open-settings", err),
    );

    const schedulePostReadyWork = () => {
      if (listeners.disposed) return;
      markMainReady();
      bootCoordinator.enterPostReadyIdle();
      // The other tabs are scanned whatever became of the first scan.
      void repoStore.hydrateActiveTab()
        .catch((error) => diagnostics.warn("boot:active-tab", error))
        .then(() => (listeners.disposed ? undefined : repoStore.hydrateBackgroundTabs()))
        .catch((error) => diagnostics.warn("boot:background-tabs", error));
      runDeferredGitPreflight();
      if (isTauri()) {
        loadModsBoot()
          .then((boot) => {
            if (!listeners.disposed) boot.startMods(track, reportMods);
          })
          .catch((error) => {
            diagnostics.warn("boot:mods", error);
            reportMods(modsFailureMessage("start", error));
          });
      }
      track(
        schedulePostReadyIdle(() => {
          if (listeners.disposed) return;
          ensureHarnessProbed();
          ensureToolsStatusProbed();
        }),
      );
    };

    // Signal main-window readiness only after every boot/event listener is
    // attached so Rust's emit_to("main", ...) replay never drops an event.
    // A popout is not main: saying so would finish main's wake and drain the
    // events queued for it.
    if (isTauri() && !isPopoutMode) {
      void Promise.allSettled([
        bootPromise,
        waitForBootListeners(),
        exitListenReady,
        incidentsListenReady,
        devmapListenReady,
        repoGoneListenReady,
        coverageArtifactsListenReady,
        gitHooksLostListenReady,
        ledgerListenReady,
        awakeOpenSettingsListenReady,
        tick(),
      ])
        .then(() => {
          if (listeners.disposed) return;
          return invoke<WakePayload>("cmd_main_ready");
        })
        .then(() => {
          clearWakeSkeletonHint();
          schedulePostReadyWork();
        })
        .catch((error) => {
          clearWakeSkeletonHint();
          diagnostics.warn("boot:main-ready", error);
          schedulePostReadyWork();
        });
    } else {
      clearWakeSkeletonHint();
      void bootPromise.finally(() => {
        schedulePostReadyWork();
      });
    }

    return () => {
      bootCoordinator.dispose();
      listeners.dispose();
      if (dropHideTimer !== null) {
        clearTimeout(dropHideTimer);
        dropHideTimer = null;
      }
    };
  });

  /**
   * Fetch ownership: path/revision/query changes re-walk history here.
   * Activation does NOT: cached rows render instantly via showRepo, and
   * freshness comes from refresh()'s own loadGraph (watcher events,
   * post-mutation refreshes), so switching tabs never re-walks.
   *
   * The scheduler exists because a naive inline effect cannot: repoStore
   * emits on every publish (hydrate, branch-stats batches, the status poll),
   * each emission tears the effect down, and teardown used to clear the armed
   * fetch timer before the memo-guarded body would refuse to reschedule —
   * dropping the one fetch a freshly opened repository needed and leaving the
   * graph loader spinning. Identical requests now leave the armed timer
   * untouched; only a real key change re-arms the window.
   */
  const graphScheduler = createGraphFetchScheduler({
    load: ({ path, query, revision, refScope, refCap, collapseLinearRuns, graphOrder, laneLayout }) =>
      void graphStore.loadGraph(path, query, revision, {
        refScope,
        refCap,
        collapseLinearRuns,
        graphOrder,
        laneLayout,
      }),
    debounceMs: GRAPH_FETCH_DEBOUNCE_MS,
  });
  onDestroy(() => graphScheduler.reset());

  const trustRequired = $derived($repoStore.trustRequired);
  const graphRefScope = $derived($interfaceStore.graphRefScope);
  const graphRefCap = $derived($interfaceStore.graphRefCap);
  const graphCollapseLinearRuns = $derived($interfaceStore.graphCollapseLinearRuns);
  const graphOrder = $derived($interfaceStore.graphOrder);
  const graphLaneLayout = $derived($interfaceStore.graphLaneLayout);
  $effect(() => {
    graphScheduler.sync({
      path: trustRequired ? null : $currentRepoPath,
      query: stripInertGrepFlags($filterStore.searchQuery),
      revision: $filterStore.selectedBranch,
      // Which refs the graph walks is part of WHICH GRAPH this is, so a
      // change to it re-arms a fetch through the same single owner as a
      // filter edit. Without it the setting was inert: the key never moved,
      // the scheduler saw an already-served request, and nothing reloaded.
      refScope: graphRefScope,
      refCap: graphRefCap,
      collapseLinearRuns: graphCollapseLinearRuns,
      graphOrder,
      laneLayout: graphLaneLayout,
    });
  });

  // --- UI scale -----------------------------------------------------------
  // Resolved once: asking the webview for its zoom setter on every preference
  // change would import the Tauri module per keystroke of ⌘+.
  let zoomSetter: ((scale: number) => Promise<void>) | null = null;
  let zoomSetterResolved = false;

  // A strictly-equal derived, not `$interfaceStore.uiFontScale` in the
  // effect: interfaceStore publishes a fresh object for every preference
  // write (a dock resize, a surface switch), and each re-run here is a
  // webview setZoom IPC round-trip for a scale that did not change.
  const uiFontScale = $derived($interfaceStore.uiFontScale);

  $effect(() => {
    const scale = uiFontScale;
    void (async () => {
      if (!zoomSetterResolved) {
        zoomSetter = await nativeZoomSetter(isTauri());
        zoomSetterResolved = true;
      }
      await applyUiScale(scale, { setZoom: zoomSetter });
    })();
  });

  // --- display preferences ------------------------------------------------
  // Three appearance preferences that live in the document rather than in a
  // component: an inline `--c-accent` override, `data-motion` on <html>, and
  // the inherited `--gp-tab-size`. Each is one write, and each re-runs from
  // the store, so "Restore defaults" repaints the window without a reload.

  // Keyed on the resolved theme as well as the choice: each accent carries a
  // separate light and dark shade, so flipping theme has to rewrite it.
  // Strictly-equal deriveds, so a write to any other preference does not
  // rewrite the document.
  const accent = $derived($interfaceStore.accent);
  const reduceMotion = $derived($interfaceStore.reduceMotion);
  const tabWidth = $derived($interfaceStore.tabWidth);
  $effect(() => {
    applyAccent(accent, $themeStore);
  });

  $effect(() => {
    applyReduceMotion(reduceMotion);
  });

  $effect(() => {
    applyTabWidth(tabWidth);
  });

  const currentBranch = $derived($repoStore.currentBranch);
  $effect(() => {
    void syncWindowChrome(repoWindowTitle($currentRepoPath, currentBranch), conflictedCount);
  });

  // Catching up on a newly-opened repository.
  //
  // Correctness never depends on GitPulse having been running: git's reflog and
  // the agent transcripts both recorded what happened while it was closed, and
  // this replays them into the ledger. Keyed on the repository and its trust,
  // both compared by value: activating the journal on every status poll
  // republished harnessStore synchronously, a second reactive clock on the
  // same tick as every $harnessStore subscriber — the shape that becomes
  // effect_update_depth_exceeded once any of those writes repoStore. Only a
  // genuine path change, or trust arriving for it, may switch.
  $effect(() => {
    const path = $currentRepoPath;
    if (trustRequired) return;
    untrack(() => {
      harnessStore.activateRepository(path);
      if (path) void harnessStore.catchUp(path);
    });
  });

  $effect(() => {
    // Only a genuine repo switch closes the Rebase modal; a status poll or a
    // stats batch must not dismiss a modal the user is working in.
    void $currentRepoPath;
    untrack(() => {
      isRebaseModalOpen = false;
      isBranchCleanupOpen = false;
    });
  });
</script>

  {#snippet paneFailed(error: unknown, reset: () => void)}
    <!-- Minimal crash isolation: a broken pane never takes down the window. -->
    <div class="flex-1 flex flex-col items-center justify-center gap-2 p-4" title={isProgrammingError(error) ? INTERNAL_ERROR_COPY : formatDiagnosticFailure(error)}>
      <span class="text-xs text-textMuted font-sans">Couldn't render this pane.</span>
      <span class="text-meta text-textMuted">See Diagnostics for crash details</span>
      <button type="button" class="gp-btn" onclick={() => reset()}>Reset</button>
    </div>
  {/snippet}

  <!-- The sidebar is not rebuilt on a repository switch, so a crash caused by
       one repository's data would stay until Reset is pressed. This failure
       view also resets itself when the repository changes. -->
  {#snippet sidebarFailed(error: unknown, reset: () => void)}
    <RepoPaneRecovery {reset} />
    {@render paneFailed(error, reset)}
  {/snippet}

<div
  class="gp-shell h-screen w-screen flex flex-col bg-background text-textPrimary overflow-hidden font-sans relative"
>
  {#if !isPopoutMode}
  <!-- Top App Navigation Bar -->
  <svelte:boundary failed={paneFailed} onerror={(error) => paneCrashes.report("header", error)}>
    <!-- Row 1 of the header (HEADER_SPEC section 2): the title bar. The window
         inset for the traffic lights, the logo mark (not a control), then
         RepoTabBar, which is the surfaces, the repositories, Open and the
         workspace actions; the host-wide chips sit at the right edge. Row 2,
         the view bar, is the sibling below. `@container` makes this row's own
         width the breakpoint source for everything inside it. -->
    <!-- A container query measures the container's CONTENT box, so the padding
         lives on the row inside it: the tiers (1100, 1280, 1440, 1600) are then
         the window's own width, as HEADER_SPEC section 4 states them. -->
    <header
    data-waylode-moddable="true"
    data-waylode-region="titlebar"
    class:hidden={$interfaceStore.zenMode}
    class="@container gp-glass gp-repo-tabs relative bg-background shrink-0 select-none min-w-0 {macos
      ? 'h-12'
      : 'h-10'}"
    style:z-index={LAYERS.SCROLL_CUE}
    data-tauri-drag-region
  >
    <div class="flex h-full min-w-0 items-center {macos ? 'pr-3' : 'px-3'}" data-tauri-drag-region>
    {#if macos}
      <div class="gp-traffic-inset h-full shrink-0" data-tauri-drag-region></div>
    {/if}
    <div
      class="gp-drag-children mr-2 flex items-center text-accent shrink-0"
      data-tauri-drag-region
    >
      <Logo size={19} variant="badge" />
    </div>

    <RepoTabBar onOpen={() => void repoStore.pickAndOpenRepo()} onClone={openCloneDialog} />

    <!-- Host-wide chips, last so the Diagnostics badge sits at the window corner. -->
    <div class="gp-titlebar-actions flex items-center gap-2 shrink-0 pl-2 h-full" data-waylode-slot="titlebar:right">
      <LazyMount load={loadSlotHost} name="Title-bar slots" props={{ slot: "titlebar:right" }} />
      <ExtensionSlot slot="app:titlebar-right" props={{ repoPath: $currentRepoPath }} />
      {#if !elementHidden("manvi", $featureStore.disabled)}
        {#if $interfaceStore.showHarnessBadges && !manviInStatusBar}
          <LazyMount load={loadHarnessBadge} name="Manvi status" props={{ variant: "compact" }} />
        {/if}
      {/if}
      <button
        type="button"
        onclick={() => (isSettingsModalOpen = true)}
        title="Settings"
        aria-label="Open Settings"
        data-tour="settings"
        data-waylode-protected="true"
        class="gp-icon-btn"
      >
        <Settings size={14} />
      </button>
      <!-- "When recorded" hides this only while the log is genuinely empty,
           errors and warnings alike; the palette opens Diagnostics either way. -->
      {#if showsDiagnosticsButton($interfaceStore.diagnosticsButton, $diagnostics.length)}
      <button
        onclick={() => (isDiagnosticsOpen = true)}
        title="Diagnostics — errors, warnings and crash logs"
        aria-label={badgedIconLabel("Open Diagnostics", diagnosticErrorCount, "error")}
        data-waylode-protected="true"
        class="gp-icon-btn relative"
      >
        <Bug size={14} />
        {#if diagnosticErrorCount > 0}
          <span
            class="absolute -top-1 -right-1 min-w-[15px] h-[15px] px-1 rounded-full bg-danger text-onDanger text-micro leading-[15px] font-semibold text-center"
            title="{diagnosticErrorCount} error{diagnosticErrorCount === 1 ? '' : 's'} recorded"
          >
            {diagnosticErrorCount > 99 ? "99+" : diagnosticErrorCount}
          </span>
        {/if}
      </button>
      {/if}
    </div>
    </div>
  </header>

  <!-- Row 2 (HEADER_SPEC section 3): the lenses on the selected repository.
       Not rendered on the welcome screen. Under a global surface it stays
       mounted, inert, so the workspace never jumps. -->
  {#if !$interfaceStore.zenMode}
    {#if $repoStore.currentPath}
      <ViewBar {conflictedCount} />
    {/if}
  {/if}
  {#if $interfaceStore.zenMode}
    <button
      type="button"
      class="gp-chip fixed top-2 right-3 cursor-pointer"
      style:z-index={LAYERS.TOOLTIP}
      onclick={() => interfaceStore.setZenMode(false)}
      title="Exit Zen mode"
    >
      Exit Zen
    </button>
  {/if}
  </svelte:boundary>

  <!-- Global Toast Notification Queue & Screen Reader Live Regions -->
  <ToastContainer />
  <ScreenReaderAnnouncer />
  <LazyMount load={loadInterruptedAgentsNotice} name="The interrupted-agents notice" />
  {#if !isPopoutMode}
    <LazyMount load={loadCrashReportDialog} name="The crash report dialog" />
  {/if}
  <NativeNotificationBridge />
  <SessionNotificationBridge />
  <LazyMount load={loadMaviBridge} name="Manvi bridge" />

  <!-- The repository surface. Hidden, not unmounted, while Fleet is open. -->
  <div class="flex-1 flex flex-col min-h-0" class:hidden={globalSurface !== "repository"} data-popover-page>
  {#if !$repoStore.currentPath && $explorerBrowseFolder?.sourceRepoPath === null}
    <!-- A plain folder with no repository open: the Code page alone. -->
    <svelte:boundary failed={paneFailed} onerror={(error) => paneCrashes.report("workspace", error)}>
      <main id={VIEW_PANE_ID} class="gp-workspace flex-1 flex flex-col min-w-0 min-h-0 bg-background gp-pane" data-waylode-view="code">
        <div class="gp-view flex-1 flex flex-col min-w-0 min-h-0">
          <LazyView load={loadCodeView} name="Code" props={{ loadMap: loadRepoMapPanel }} />
        </div>
      </main>
    </svelte:boundary>
  {:else if !$repoStore.currentPath}
    <!-- Welcome & Open Repository Screen -->
    <div class="gp-welcome flex-1 flex flex-col items-center justify-center p-8 bg-background select-none relative overflow-hidden">
      <!-- Ambient brand glow behind the hero card. -->
      <div
        aria-hidden="true"
        class="pointer-events-none absolute -top-32 left-1/2 h-96 w-xl -translate-x-1/2 rounded-full opacity-25 blur-3xl"
        style="background: var(--brand-gradient);"
      ></div>
      <div class="gp-welcome-card gp-glass gp-view max-w-md w-full flex flex-col items-center text-center space-y-6 relative">
        <Logo size={68} variant="badge" animated />

        <div>
          <h1 class="text-lg font-semibold text-textPrimary">Welcome to Waylode</h1>
          <p class="text-xs text-textMuted mt-1">High-performance, native Git client built with Rust & Svelte</p>
        </div>

        <div class="w-full flex gap-3">
          <button
            onclick={() => repoStore.pickAndOpenRepo()}
            class="gp-btn-primary flex-1 py-2.5! px-4! text-xs!"
          >
            <FolderOpen size={15} />
            <span>Open repository</span>
          </button>
          <button onclick={openCloneDialog} class="gp-btn flex-1 py-2.5! px-4!">
            <Download size={15} />
            <span>Clone repository</span>
          </button>
        </div>
        <button onclick={openFolder} class="gp-btn w-full py-2.5! px-4!" title="Browse any folder, in a Git repository or not">
          <FolderOpen size={15} />
          <span>Open folder…</span>
        </button>

        {#if $repoStore.recentRepos.length > 0}
          <div class="w-full text-left pt-4">
            <div class="flex items-center gap-1.5 gp-label mb-2">
              <Clock size={12} />
              <span>Recent repositories</span>
            </div>
            <div class="space-y-1.5">
              {#each $repoStore.recentRepos as repo}
                <button
                  onclick={() => repoStore.openRepo(repo)}
                  class="w-full px-3.5 py-2 rounded-full bg-surface border border-edge hover:border-accent/65 shadow-xs hover:shadow-card flex items-center justify-between text-xs text-textPrimary transition-colors text-left"
                >
                  <span class="font-medium truncate">{displayName(repo)}</span>
                  <span class="text-micro text-textMuted font-mono truncate max-w-xs">{repo}</span>
                </button>
              {/each}
            </div>
          </div>
        {/if}
      </div>
    </div>
  {:else}
      <div
        class="flex-1 flex overflow-hidden relative {$interfaceStore.sidebarSide === 'right' ? 'flex-row-reverse' : ''}"
        data-waylode-sidebar-side={$interfaceStore.sidebarSide}
      >
        {#if !$interfaceStore.zenMode}
          <svelte:boundary failed={sidebarFailed} onerror={(error) => paneCrashes.report("sidebar", error)}>
            <Sidebar />
          </svelte:boundary>
        {/if}
        <svelte:boundary failed={paneFailed} onerror={(error) => paneCrashes.report("workspace", error)}>
          <main
            bind:this={workspaceEl}
            id={VIEW_PANE_ID}
            data-waylode-moddable="true"
            data-waylode-region="workspace"
            data-waylode-view={$repoStore.activeTab}
            data-waylode-section={$repoStore.viewSections[$repoStore.activeTab] ?? ""}
            class="gp-workspace flex-1 flex {$interfaceStore.terminalDockPosition === 'right' ? 'flex-row' : 'flex-col'} min-w-0 bg-background gp-pane"
          >
            <!-- No {#key activeTab} and no {#key currentPath}: keying here
                 destroyed and rebuilt the entire pane on every view switch
                 (and, for currentPath, on every repository switch) and
                 replayed the .gp-view entrance fade — a full-screen flicker
                 per tab. The {#if} chain alone swaps panes; state lives in
                 stores. The per-repository leaves are keyed where they live,
                 inside ViewSectionPanel. -->
            <div bind:this={pageEl} class="gp-view flex-1 flex flex-col min-w-0 min-h-0" style:visibility={viewCoveredByTerminal ? "hidden" : null} inert={viewCoveredByTerminal}>
              {#if $repoStore.activeTab === "work"}
                <WorkspaceView
                  loadConflict={loadConflictEditor}
                  loadGitHub={loadGitHubPanel}
                  loadStack={loadCodeStackViewer}
                />
              {:else if $repoStore.activeTab === "mavi"}
                <LazyView load={loadMaviView} name="Manvi" />
              {:else if $repoStore.activeTab === "code"}
                <LazyView
                  load={loadCodeView}
                  name="Code"
                  props={{ loadMap: loadRepoMapPanel }}
                />
              {:else if $repoStore.activeTab === "history"}
                <LazyView
                  load={loadHistoryView}
                  name="History"
                  props={{ loadReflog: loadReflogViewer, loadSuspects: loadSuspectsList }}
                />
              {:else if $repoStore.activeTab === "insights"}
                <LazyView
                  load={loadInsightsView}
                  name="Insights"
                  props={{
                    loadPulse: loadPulseView,
                    loadCoverage: loadCoverageViewer,
                    loadHealth: loadHealthPanel,
                    loadStorage: loadStoragePanel,
                  }}
                />
              {/if}
            </div>
            <!-- The terminal sits under the view rather than replacing it, so
                 a command's output can be read against the thing that
                 prompted it. A crash in the shell must not take the view with
                 it, hence its own boundary. Outside every per-repository key
                 (ViewSectionPanel's), so a repository tab switch cannot
                 unmount the PTY. -->
            <svelte:boundary failed={paneFailed} onerror={(error) => paneCrashes.report("terminal", error)}>
              <TerminalDock
                bind:expanded={() => $terminalDockExpanded, (next) => terminalDockExpanded.set(next)}
                open={terminalDockOpen}
                onClose={() => repoStore.setTerminalOpen(false)}
                load={loadTerminalPanel}
              />
            </svelte:boundary>
          </main>
        </svelte:boundary>
      </div>

      <!-- Bottom Ambient Status Bar -->
      {#if !$interfaceStore.zenMode}
      <svelte:boundary failed={paneFailed} onerror={(error) => paneCrashes.report("status", error)}>
      <StatusBar onOpenShortcuts={() => (isShortcutsOpen = true)} bind:shown={statusBarShown} />
      </svelte:boundary>
      {/if}

    <!-- First-run coach mark onboarding tip -->
    <CoachMark
      id="coach-palette"
      title="Command palette"
      description="Press ⌘K anytime to search files, switch branches, run git commands, or jump to commits."
      shortcut="⌘K"
      class="bottom-10 right-6"
    />

    {#if $activeOnboardingSurface === "first-run-card"}
      <div
        style:z-index={LAYERS.TOUR} class="gp-pop gp-card fixed bottom-10 left-6 max-w-sm rounded-2xl border border-accent/35 bg-surface p-3 shadow-float"
        role="status"
      >
        <div class="text-xs font-semibold text-textPrimary mb-1">DevCouncil &amp; Manvi setup</div>
        <p class="text-meta text-textMuted leading-relaxed mb-2">
          Install DevCouncil (DevMap + Analysis suite) and Manvi in one step, or connect Claude Code, Codex, and Cursor to Waylode's MCP server — core Git works without either.
        </p>
        <LazyMount load={loadWorkspacePresetPicker} name="the workspace preset picker" />
        <div class="flex items-center gap-2 mt-2">
          <button
            type="button"
            class="gp-btn text-meta px-2 py-0.5"
            onclick={() => openSetupWizard("devmap", "explain")}
          >
            Install DevCouncil &amp; Manvi
          </button>
          <button
            type="button"
            class="gp-btn text-meta px-2 py-0.5"
            onclick={() => openSetupWizard("devmap", "connect")}
          >
            Connect agent
          </button>
          <button
            type="button"
            class="text-meta text-textMuted hover:text-textPrimary"
            onclick={() => void dismissFirstRun()}
          >
            Dismiss
          </button>
        </div>
        {#if $onboardingActionError}
          <p role="alert" class="mt-2 text-micro text-warn leading-snug" data-testid="first-run-error">
            {$onboardingActionError}
          </p>
        {/if}
      </div>
    {/if}
  {/if}
  </div>

  <!-- The gate reads the saved tour at launch and loads the tour's own chunk
       (lazyLoaders' loadProductTour) only once it is open. -->
  <ProductTour onOpenRepository={() => repoStore.pickAndOpenRepo()}
    onSettings={() => (isSettingsModalOpen = true)} onTools={() => openSetupWizard("devmap", "explain")}
    onTasks={() => interfaceStore.setTasksOpen(true)}
    onView={(view) => { interfaceStore.setGlobalSurface("repository"); repoStore.setActiveTab(view); }}
    onFleet={() => interfaceStore.setFleetOpen(true)}
    onAgents={() => interfaceStore.setAgentsOpen(true)}
    onToggleTerminal={() => { if ($repoStore.currentPath) repoStore.toggleTerminal(); }}
    onPalette={openCommandPalette}
    onShortcuts={() => (isShortcutsOpen = true)}
    onPermissions={() => void openSettingsSection("permissions")}
    onAgentSettings={() => void openSettingsSection("agents", "mcp-plugin")}
    repositoryPath={$currentRepoPath} {activeView}
    repositoryVisible={globalSurface === "repository"}
    tasksOpen={globalSurface === "tasks"} settingsOpen={isSettingsModalOpen}
    {fleetOpen}
    agentsOpen={globalSurface === "agents"}
    terminalOpen={terminalDockOpen} />
  {#if setupWizardMounted}
    <LazyMount load={loadSetupWizard} name="The setup wizard" />
  {/if}

  {#if tasksMounted && !surfaceDisabled("tasks", $featureStore.disabled)}
    <svelte:boundary failed={paneFailed} onerror={(error) => paneCrashes.report("tasks", error)}>
      <div class="gp-workspace flex-1 flex flex-col min-h-0 bg-background gp-pane" class:hidden={globalSurface !== "tasks"} data-popover-page data-waylode-moddable="true" data-waylode-region="surface-tasks">
        {#if tasksShed}
          <Skeleton variant="pane-shell" />
        {:else}
          <LazyView load={loadTaskBoard} name="Tasks" props={{ active: globalSurface === "tasks", acceptsOpenRequests: true }} />
        {/if}
      </div>
    </svelte:boundary>
  {/if}

  {#if fleetMounted && !surfaceDisabled("fleet", $featureStore.disabled)}
    <!-- Workspace-scoped, so it survives repository switches; hidden rather
         than unmounted for the same reason the terminal is. -->
    <svelte:boundary failed={paneFailed} onerror={(error) => paneCrashes.report("fleet", error)}>
      <div class="flex-1 flex flex-col min-h-0" class:hidden={!fleetOpen} data-popover-page data-waylode-moddable="true" data-waylode-region="surface-fleet">
        {#if fleetShed}
          <Skeleton variant="pane-shell" />
        {:else}
          <LazyView load={loadFleetView} name="the Fleet dashboard" props={{ active: fleetOpen }} />
        {/if}
      </div>
    </svelte:boundary>
  {/if}

  {#if agentsMounted && !surfaceDisabled("agents", $featureStore.disabled)}
    <svelte:boundary failed={paneFailed} onerror={(error) => paneCrashes.report("agents", error)}>
      <div class="gp-workspace flex-1 flex flex-col min-h-0 min-w-0 bg-background gp-pane" class:hidden={globalSurface !== "agents"} data-popover-page data-waylode-moddable="true" data-waylode-region="surface-agents">
        {#if agentsShed}
          <Skeleton variant="pane-shell" />
        {:else}
          <LazyView load={loadAgentsView} name="Agents" props={{ active: globalSurface === "agents" }} />
        {/if}
      </div>
    </svelte:boundary>
  {/if}

  {#if dropActive}
    <DropOverlay />
  {/if}
  <LazyMount load={loadFileDropTargets} name="Dropping files on the page" props={{ page: pageEl, workspace: workspaceEl, dockOpen: terminalDockOpen }} />

  <!-- Overlay widgets: repo views stay in the pane boundaries above. Prompt
       and Diagnostics are isolated so a PromptModal render crash cannot take
       down the log that records it. -->
  <svelte:boundary failed={paneFailed} onerror={(error) => paneCrashes.report("overlays", error)}>
    {#if rebaseMounted}
      <LazyMount load={loadRebaseModal} name="The rebase planner" props={{ isOpen: isRebaseModalOpen, initialOnto: rebaseInitialOnto, onClose: () => { isRebaseModalOpen = false; rebaseInitialOnto = null; } }} />
    {/if}
    {#if cloneMounted}
      <LazyMount load={loadCloneModal} name="The clone dialog" props={{ isOpen: isCloneModalOpen, onClose: () => (isCloneModalOpen = false) }} />
    {/if}
    {#if settingsMounted}
      <LazyMount load={loadSettingsModal} name="Settings" props={{ isOpen: isSettingsModalOpen, requestedSection: requestedSettingsSection, requestedSetting: requestedSettingsSetting, onClose: () => { isSettingsModalOpen = false; requestedSettingsSection = null; requestedSettingsSetting = null; } }} />
    {/if}
    {#if shortcutsMounted}
      <LazyMount load={loadShortcutsModal} name="The shortcuts sheet" props={{ isOpen: isShortcutsOpen, onClose: () => (isShortcutsOpen = false) }} />
    {/if}
    {#if paletteMounted}
      <LazyMount load={loadCommandPalette} name="The command palette" props={{ openSignal: paletteOpenSignal, initialQuery: paletteInitialQuery, onClone: openCloneDialog, onRebase: openRebaseDialog }} />
    {/if}
    {#if branchCleanupMounted}
      <LazyMount load={loadBranchCleanupModal} name="Branch cleanup" props={{ isOpen: isBranchCleanupOpen, onClose: () => (isBranchCleanupOpen = false) }} />
    {/if}
    <LeaderHud />
    <Tooltip />
    <ExtensionSlot slot="app:global-overlays" props={{ repoPath: $currentRepoPath }} />
  </svelte:boundary>
  <div data-waylode-protected="true" class="contents">
    <svelte:boundary failed={paneFailed} onerror={(error) => paneCrashes.report("prompt", error)}>
      <PromptModal />
    </svelte:boundary>
  </div>
  <svelte:boundary failed={paneFailed} onerror={(error) => paneCrashes.report("diagnostics", error)}>
    {#if diagnosticsMounted}
      <LazyMount load={loadDiagnosticsModal} name="Diagnostics" props={{ isOpen: isDiagnosticsOpen, onClose: () => (isDiagnosticsOpen = false), onReportIssue: () => openHelpPage("issues/new/choose") }} />
    {/if}
  </svelte:boundary>
  <Splash />
  {:else}
    <LazyView load={loadPopoutShell} name="Detached Window" />
  {/if}
</div>
