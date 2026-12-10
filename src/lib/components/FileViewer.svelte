<script lang="ts" module>
  import { createRepoPanelCache } from "../panels/repoPanelCache";
  import { hostPlatform } from "../stores/platformStore";
  import { shortcutTextLabel } from "../ui/platformCopy";
  import type { EditorTabState } from "../files/editorTabs";
  import type { FileSidePane } from "../files/filePaneLayout";
  import { livePulsePref } from "../files/livePulsePref";
  import { consumePin, pinRequest } from "../files/pinRequests";
  import { REVEAL_TTL_MS, requestTreeReveal, revealRequest, treeRevealRequest } from "../files/revealRequests";
  import { overwriteNote } from "../files/overwriteNote";
  import { draftPaths } from "../files/openDocuments";
  import { loadPersistedEditorTabs, savePersistedEditorTabs } from "../files/editorTabPersist";
  import {
    createLatestOwnerRegistry,
    editorFileSaveQueue,
    type LatestOwnerLease,
  } from "../files/serialSave";

  const tabCache = createRepoPanelCache<{
    tabs: EditorTabState;
    explorerOpen: boolean;
    preferredSidePane: FileSidePane;
  }>({
    // A cache bound may discard clean navigation history, never unsaved work.
    // The drafts are the open-file store's, not the tabs': a repository that
    // still owes one keeps its tabs too.
    canEvict: (_cached, repo) => draftPaths(repo).length === 0,
  });
  // Both registries must outlive a rendered FileViewer: App remounts this
  // component when switching views while an accepted write may still settle.
  const fileSaveQueue = editorFileSaveQueue;
  // Module scope so LazyView sees one stable loader (see LazyView). Blame is
  // the editor's other lens and stays out of the Code chunk until it is used.
  const loadBlame = () => import("./BlameViewer.svelte");
  // The newest live viewer of a repository is the only one whose pending
  // decisions (a discard confirmation) may still be applied.
  const viewerOwners = createLatestOwnerRegistry<true>();
</script>

<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import { get } from "svelte/store";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { currentHeadTip } from "../stores/headTip";
  import {
    Activity,
    TriangleAlert,
    ArrowLeft,
    ChevronRight,
    Columns2,
    Copy,
    ExternalLink,
    FileCodeCorner,
    FileText,
    GitCommitHorizontal,
    Layers,
    PanelLeftClose,
    PanelLeftOpen,
    RefreshCw,
    ShieldAlert,
    X,
    CircleX,
    RotateCw,
  } from "@lucide/svelte";
  import { symbolNavigationStore, type SymbolNavigationOrigin } from "../stores/symbolNavigationStore";
  import { toastStore } from "../stores/toastStore";
  import { refreshDevmap } from "../codeintel/client";
  import { buildFailureReason } from "../codeintel/types";
  import { isStaleSourceFreshness } from "../codeintel/inlineNavigation";
  import {
    armDiffReturnRestore,
    diffReturnBookmark,
  } from "../diff/returnBookmark";
  import { describeError } from "../ui/copy/describeFailure";
  import { isSurfaceShortcutEligible, isSurfaceShortcutVisible } from "../ui/shortcutGuards";
  import { copyText } from "../desktop/clipboard";
  import { openInPreferredEditor, reportEditorFailure } from "../desktop/openInEditor";
  import { askConfirm } from "../stores/modalStore";
  import { openInDefaultApp } from "../desktop/openInShell";
  import {
    claimDocuments,
    discardDraft,
    documentConflict,
    documentIn,
    documentKey,
    editDocument,
    evictDocuments,
    hasDraft,
    holdDocument,
    isHeldElsewhere,
    loadDocument,
    openDocuments,
    remapDocuments,
    saveDocument,
  } from "../files/openDocuments";
  import EditorConflictBanner from "./files/EditorConflictBanner.svelte";
  import FileTreeColumn from "./files/FileTreeColumn.svelte";
  import ExplorerRail from "./files/ExplorerRail.svelte";
  import LazyView from "./LazyView.svelte";
  import { explorerLens, setEditorLens, toggleBlameLens } from "../files/explorerLens";
  import {
    clearExplorerBrowseFolder,
    explorerBrowseFolder,
    isExplorerBrowseFolder,
    syncBrowseFolderWithRepo,
  } from "../files/explorerFolder";
  import { htmlViewModeRequest, matchHtmlViewMode } from "../files/htmlPreview";
  import { matchSvgViewMode, svgViewModeRequest } from "../files/svgPreview";
  import { dockExplorerRepos, sidebarExplorerDocked } from "../sidebar/layoutStore";
  import { isCaseInsensitiveFs, sameRepo } from "../repos/paths";
  import MediaViewer from "./files/MediaViewer.svelte";
  import FileDiffDrawer from "./files/FileDiffDrawer.svelte";
  import { sendToAgentFromPage } from "../terminal/sendFromPage";
  import LivePulseDashboard from "./files/LivePulseDashboard.svelte";
  import FileHistoryMenu from "./files/FileHistoryMenu.svelte";
  import EmptyState from "./EmptyState.svelte";
  import LanguageLogo from "./LanguageLogo.svelte";
  import ScrollCue from "./ScrollCue.svelte";
  import { classifyFileChange, statusBadgeClass, statusBadgeLabel } from "../files/fileStatus";
  import { focusTabAt, handleTablistKeydown } from "../dom/tablist";
  import { observeResize } from "../dom/observeResize";
  import { isCommitSearchChord } from "../views/commitFilter";
  import { isImeComposition } from "../keyboard/imeGuard";
  import { extractSelectionSeed, triggerFileSearch } from "../files/fileSearchTarget";
  import {
    FILE_DASHBOARD_WIDTH,
    FILE_EDITOR_MIN_WIDTH,
    FILE_SIDE_CARD_GUTTERS,
    resolveFilePaneLayout,
  } from "../files/filePaneLayout";
  import {
    activateEditorTab,
    closeEditorTabs,
    closeEditorTabsUnder,
    dirtyEditorTabPaths,
    emptyEditorTabs,
    openPinned,
    openPreview,
    pinEditorTab,
    remapEditorTabs,
    type EditorTabState as Tabs,
  } from "../files/editorTabs";

  /** Id of the editor region the open-file tabs control. */
  const EDITOR_PANE_ID = "gitpulse-editor-pane";
  let tabStrip: HTMLDivElement | undefined = $state();
  let explorerToggle: HTMLButtonElement | undefined = $state();
  let livePulseToggle: HTMLButtonElement | undefined = $state();
  let pathStrip: HTMLElement | undefined = $state();


  let explorerOpen = $state(true);
  // App-wide and remembered across launches (`livePulsePref`), so hiding Live
  // pulse sticks across repository switches and restarts.
  const dashboardOpen = $derived($livePulsePref.visible);
  let tabState = $state<Tabs>(emptyEditorTabs());
  let fileViewRoot: HTMLDivElement | undefined = $state();
  let fileViewWidth = $state(0);
  let preferredSidePane = $state<FileSidePane>("explorer");
  let compactPane = $state<FileSidePane | null>(null);
  let diffDrawerOpen = $state(false);

  /** How this page names itself to the open-file store, which owns every file's text, draft and save. */
  const HOLDER = "code-page";
  let prevLoadKey = "";
  let hydratedRepo: string | null = null;
  let lastAppliedStoreFile = "";
  let viewerLease: LatestOwnerLease | null = null;

  let openTabs = $derived(tabState.tabs);
  let activeTabPath = $derived(tabState.active);
  let activeTab = $derived(openTabs.find((tab) => tab.path === activeTabPath) ?? null);
  const browseFolderPath = $derived($explorerBrowseFolder?.folderPath ?? null);
  const isBrowseFolder = $derived(browseFolderPath !== null);
  const activeRoot = $derived(browseFolderPath ?? $currentRepoPath);
  /** The open file's document: its text, its one draft, and a refused save's conflict. */
  const activeDoc = $derived(documentIn($openDocuments, activeRoot, activeTabPath));
  /**
   * A reload of the open file (a status change, an agent edit, a refused save)
   * swaps the blob in place, so the viewer keeps its scroll, selection, find
   * bar and view mode; only a different file, or a different repository's file
   * of the same name (its own document), shows the placeholder.
   */
  const activeBlob = $derived(activeDoc?.blob ?? null);
  const isLoadingFile = $derived(Boolean(activeDoc?.loading));
  const fileError = $derived(activeDoc?.error ?? null);
  let activeDraft = $derived(activeDoc?.draft ?? undefined);
  let activeTabDirty = $derived(activeDraft !== undefined);
  /** True when `path` carries a draft in the repository on screen; tracked when read in a template. */
  function isTabDirty(path: string): boolean {
    return documentIn($openDocuments, activeRoot, path)?.draft != null;
  }
  /** The same question, answered from the store as it is now (for state transitions, which must not wait for a render). */
  function isDirtyHere(path: string): boolean {
    return hydratedRepo !== null && hasDraft(hydratedRepo, path);
  }
  /**
   * Set while the open file's draft was made from a version of it that is no
   * longer on disk: a save was refused, or the blob that reloaded carries a
   * different base than the draft. `actual` is the version Overwrite saves over.
   */
  let activeConflict = $derived(documentConflict(activeDoc));
  // One file tree per checkout, sidebar > dock > page. This page's rail always
  // shows the current repository (its ExplorerRail takes no repoPath). The
  // sidebar's Explorer shows that same checkout, so "the sidebar shows its
  // Explorer" is exactly "the sidebar shows this tree"; a dock rail counts only
  // when it shows this checkout (a dock tab in another worktree does not).
  const dockShowsThisTree = $derived(
    Boolean($currentRepoPath) &&
      $dockExplorerRepos.some((checkout) =>
        sameRepo(checkout, $currentRepoPath as string, { caseInsensitive: isCaseInsensitiveFs() }),
      ),
  );
  const outerExplorerDocked = $derived($sidebarExplorerDocked || dockShowsThisTree);
  let explorerForcedWithOuterSidebar = $state(false);
  $effect(() => {
    if (!outerExplorerDocked) {
      explorerForcedWithOuterSidebar = false;
    }
  });
  const effectiveExplorerOpen = $derived(
    explorerOpen && (!outerExplorerDocked || explorerForcedWithOuterSidebar),
  );
  let paneLayout = $derived(resolveFilePaneLayout({
    containerWidth: fileViewWidth,
    explorerRequested: effectiveExplorerOpen,
    dashboardRequested: dashboardOpen,
    preferredPane: preferredSidePane,
    compactPane,
  }));
  // The tree may grow, but not into the editor's minimum — or the dashboard,
  // which stays a fixed rail beside it. Each side column is a floating card
  // whose margins the editor has to leave room for too.
  let explorerReserve = $derived(
    FILE_EDITOR_MIN_WIDTH + FILE_SIDE_CARD_GUTTERS + (paneLayout.dashboardVisible ? FILE_DASHBOARD_WIDTH + FILE_SIDE_CARD_GUTTERS : 0),
  );
  type DockedSplitMode = "diff" | "blame" | null;
  const dockedSplitMode = $derived<DockedSplitMode>(
    !activeTabPath || isBrowseFolder
      ? null
      : $explorerLens.lens === "blame"
        ? "blame"
        : diffDrawerOpen
          ? "diff"
          : null,
  );
  const estimatedEditorWidth = $derived(
    fileViewWidth > 0
      ? fileViewWidth
          - (paneLayout.explorerVisible ? 288 + FILE_SIDE_CARD_GUTTERS : 0)
          - (paneLayout.dashboardVisible ? FILE_DASHBOARD_WIDTH + FILE_SIDE_CARD_GUTTERS : 0)
      : 0,
  );
  const narrowEditorSplit = $derived(estimatedEditorWidth > 0 && estimatedEditorWidth < 720);

  let pathSegments = $derived.by(() => (activeTabPath ? activeTabPath.split("/") : []));

  let activeStatus = $derived.by(() => {
    if (!activeTabPath || isBrowseFolder) return null;
    return $repoStore.statuses.find((s) => s.path === activeTabPath) ?? null;
  });

  let activeKind = $derived(classifyFileChange(activeStatus));

  function persistTabs(repo: string | null, commit = false) {
    if (!repo) return;
    tabCache.set(repo, {
      tabs: {
        tabs: tabState.tabs,
        active: tabState.active,
      },
      explorerOpen,
      preferredSidePane,
    });
    // Open tabs outlive this component (the cache, then storage), so they are
    // claimed in the store whether or not they are on screen.
    claimDocuments(repo, HOLDER, tabState.tabs.map((tab) => tab.path));
    if (isExplorerBrowseFolder(repo)) return;
    savePersistedEditorTabs(repo, {
      tabs: tabState.tabs.map((tab) => ({ path: tab.path, preview: tab.preview })),
      active: tabState.active,
    }, commit);
  }

  function previewFile(path: string) {
    if (!path) return;
    compactPane = null;
    tabState = openPreview(tabState, path, isDirtyHere);
    repoStore.selectFilePath(path);
    persistTabs(hydratedRepo);
  }

  function pinFile(path: string) {
    if (!path) return;
    compactPane = null;
    tabState = openPinned(tabState, path);
    repoStore.selectFilePath(path);
    persistTabs(hydratedRepo);
  }

  function activateTab(path: string) {
    if (!path) return;
    tabState = activateEditorTab(tabState, path);
    repoStore.selectFilePath(path);
    persistTabs(hydratedRepo);
  }

  /**
   * Asks before the drafts of `candidatePaths` are thrown away. Resolves the
   * paths whose drafts the caller must now discard, or null when the user kept
   * them. `closing` is a tab going away rather than a draft being thrown away:
   * a draft another host (a terminal split) still shows is that host's to
   * keep, so it neither asks nor goes.
   */
  async function confirmDiscardDrafts(
    candidatePaths: readonly string[],
    closing: boolean,
  ): Promise<string[] | null> {
    const repo = hydratedRepo;
    if (!repo) return null;
    // An accepted save owns the disk outcome. Let it settle before deciding
    // what remains dirty, so “Discard” can never race a queued write that
    // later persists the content the user explicitly chose to discard.
    const saveKeys = [...new Set(candidatePaths)].map((path) => documentKey(repo, path));
    await fileSaveQueue.whenIdle(saveKeys);
    if (!isCurrentViewer(repo)) return null;
    const dirtyPaths = dirtyEditorTabPaths(
      tabState,
      candidatePaths,
      (path) => hasDraft(repo, path) && !(closing && isHeldElsewhere(repo, path, HOLDER)),
    );
    if (dirtyPaths.length === 0) return [];
    const names = dirtyPaths.length <= 3
      ? dirtyPaths.map((path) => `• ${path}`).join("\n")
      : `${dirtyPaths.length} files`;
    const confirmed = await askConfirm({
      title: "Discard Unsaved Edits?",
      message: `These editor drafts have not been saved:\n${names}`,
      confirmLabel: "Discard Unsaved Edits",
      cancelLabel: "Keep Editing",
    });
    return confirmed ? dirtyPaths : null;
  }

  /** Closes exactly these tabs after asking about their drafts; false when the user kept them. */
  async function closeTabsAfterConfirm(paths: readonly string[]): Promise<boolean> {
    const repo = hydratedRepo;
    if (!repo) return false;
    const discarded = await confirmDiscardDrafts(paths, true);
    if (discarded === null || !isCurrentViewer(repo)) return false;
    for (const path of discarded) discardDraft(repo, path);
    tabState = closeEditorTabs(tabState, paths);
    return true;
  }

  function isCurrentViewer(repo: string): boolean {
    return hydratedRepo === repo && viewerLease?.isCurrent() === true;
  }

  function syncSelectedFilePath() {
    lastAppliedStoreFile = tabState.active ?? "";
    repoStore.selectFilePath(tabState.active);
  }

  function handlePathMoved(from: string, to: string) {
    const repo = hydratedRepo;
    if (!repo) return;
    remapDocuments(repo, from, to);
    tabState = remapEditorTabs(tabState, from, to);
    syncSelectedFilePath();
    persistTabs(repo, true);
  }

  function handlePathDeleted(path: string) {
    const repo = hydratedRepo;
    if (!repo) return;
    evictDocuments(repo, path);
    tabState = closeEditorTabsUnder(tabState, path);
    syncSelectedFilePath();
    persistTabs(repo, true);
    if (!tabState.active) prevLoadKey = "";
  }

  async function closeTab(path: string, options?: { restoreFocus?: boolean }) {
    const repo = hydratedRepo;
    if (!repo) return;
    if (!(await closeTabsAfterConfirm([path]))) return;
    syncSelectedFilePath();
    persistTabs(repo, true);
    if (!tabState.active) prevLoadKey = "";
    if (options?.restoreFocus || !tabState.active) {
      await tick();
      const nextIndex = tabState.active
        ? tabState.tabs.findIndex((tab) => tab.path === tabState.active)
        : -1;
      if (nextIndex >= 0) {
        focusTabAt(tabStrip, nextIndex);
      } else {
        explorerToggle?.focus();
      }
    }
  }

  async function closeAllTabs() {
    const repo = hydratedRepo;
    if (!repo) return;
    const pathsAtRequest = tabState.tabs.map((tab) => tab.path);
    if (!(await closeTabsAfterConfirm(pathsAtRequest))) return;
    syncSelectedFilePath();
    persistTabs(repo, true);
    if (!tabState.active) prevLoadKey = "";
  }

  async function closeOtherTabs() {
    const keepPath = tabState.active;
    if (!keepPath) return;
    const repo = hydratedRepo;
    if (!repo) return;
    const pathsToClose = tabState.tabs
      .filter((tab) => tab.path !== keepPath)
      .map((tab) => tab.path);
    if (!(await closeTabsAfterConfirm(pathsToClose))) return;
    tabState = pinEditorTab(tabState, keepPath);
    syncSelectedFilePath();
    persistTabs(repo, true);
  }

  function handleDraftChange(path: string, newContent: string, sourceContent: string) {
    const repo = hydratedRepo;
    if (!repo) return;
    // The first keystroke records the disk version this draft is made from;
    // the store ignores the base on every later one.
    editDocument(repo, path, newContent, sourceContent);
  }

  /**
   * A save of `path` in the repository this page is on. The store carries the
   * draft's base, completes the draft and, on a refusal, keeps it and records
   * the disk version it saw (see `saveDocument`); the error is still thrown so
   * the editor stays in edit mode. `overrideBase` undefined saves against the
   * draft's own base; a string saves against that version, which is how
   * Overwrite names the one it already saw; null is an unconditional write.
   */
  async function saveDraft(
    path: string,
    newContent: string,
    overrideBase?: string | null,
    overwrite = false,
  ) {
    // The repository the save was started in, not whichever repository is open
    // when it settles.
    const repo = hydratedRepo;
    if (!repo || !path) throw new Error("No active file to save");
    if (isExplorerBrowseFolder(repo)) {
      throw new Error("Browsed folders are read-only");
    }
    const repositoryChanged = () => {
      if ($repoStore.currentPath !== repo) {
        throw new Error("Repository changed before save; the editor draft was kept");
      }
    };
    repositoryChanged();
    await saveDocument(repo, path, newContent, {
      overrideBase,
      overwrite,
      beforeWrite: repositoryChanged,
      afterSave: async () => {
        if ($repoStore.currentPath === repo) await repoStore.refresh();
      },
    });
  }

  /** Overwrite: save the draft over exactly the disk version the refusal saw. */
  async function overwriteDraft() {
    const path = activeTabPath;
    const draft = activeDraft;
    const conflict = activeConflict;
    if (!path || !draft || !conflict) return;
    // With no version on record the write is unconditional, so it is asked for.
    if (
      conflict.actual === null &&
      !(await askConfirm({
        title: "Overwrite Without a Known Version?",
        message: `${path} has no recorded disk version. Saving will replace whatever is on disk, including changes made since you started editing.`,
        confirmLabel: "Overwrite",
        cancelLabel: "Keep Editing",
        destructive: true,
      }))
    ) {
      return;
    }
    try {
      // `overwrite` is the user's choice to keep the buffer: the write is
      // byte-exact even over a disk file the editor could not round-trip.
      await saveDraft(path, draft.content, conflict.actual, true);
    } catch (err: unknown) {
      repoStore.setError(describeError(err, "repo"));
    }
  }

  /** Reload: discard the draft (after confirming) and show what is on disk. */
  async function reloadFromDisk() {
    const path = activeTabPath;
    if (!path) return;
    if (!(await requestDiscardDraft(path))) return;
    const repo = hydratedRepo;
    if (!repo) return;
    // The draft is gone and the editor must close on the disk version, which a
    // viewer kept mounted across an in-place reload would not do; dropping the
    // blob (`remount`) brings the placeholder back and remounts it.
    await loadDocument(repo, path, { force: true, remount: true });
  }

  async function requestDiscardDraft(path: string): Promise<boolean> {
    const repo = hydratedRepo;
    if (!repo) return false;
    const discarded = await confirmDiscardDrafts([path], false);
    if (discarded === null || !isCurrentViewer(repo)) return false;
    for (const draftPath of discarded) discardDraft(repo, draftPath);
    return true;
  }

  function openActiveInDefaultApp() {
    const repo = $repoStore.currentPath;
    if (!repo || !activeTabPath) return;
    // Rust validates containment and rebuilds the absolute path; a failure
    // surfaces rather than leaving a menu item that quietly does nothing.
    void openInDefaultApp(repo, activeTabPath).catch((err) =>
      repoStore.setError(describeError(err, "repo")),
    );
  }

  async function openActiveInPreferredEditor() {
    const repo = activeRoot;
    if (!repo || !activeTabPath || isBrowseFolder) return;
    const revealed = $revealRequest;
    const line = revealed && revealed.path === activeTabPath && revealed.line && revealed.line > 0
      ? revealed.line
      : undefined;
    try {
      await openInPreferredEditor(repo, activeTabPath, { line });
    } catch (err) {
      reportEditorFailure(err);
    }
  }

  async function copyActivePath() {
    if (!activeTabPath) return;
    if (!(await copyText(activeTabPath))) {
      repoStore.setError("Couldn't copy path to clipboard");
    }
  }

  /**
   * Open the current file in the full History → Diff view (secondary link
   * inside the docked Changes drawer).
   */
  function inspectInDiff() {
    if (!activeTabPath) return;
    repoStore.selectFilePath(activeTabPath);
    repoStore.setActiveTab("history", "diff");
  }

  const navOrigin = $derived(
    $symbolNavigationStore.stack.length > 0 && $symbolNavigationStore.repoPath === $currentRepoPath
      ? $symbolNavigationStore.stack[$symbolNavigationStore.stack.length - 1]
      : null,
  );
  const navOriginStale = $derived(isStaleSourceFreshness(navOrigin?.sourceFreshness));
  let refreshingDevmap = $state(false);

  function formatOriginLocation(origin: SymbolNavigationOrigin): string {
    const baseName = origin.filePath.split("/").pop() || origin.filePath || "diff";
    const loc = origin.lineNumber && origin.lineNumber > 0 ? `${baseName}:${origin.lineNumber}` : baseName;
    if (origin.prContext) {
      return `PR #${origin.prContext.prNumber} · ${loc}`;
    }
    return loc;
  }

  function returnToDiffOrigin() {
    const origin = symbolNavigationStore.pop();
    if (!origin) return;
    repoStore.setActiveTab(origin.tab, origin.section ?? undefined);
  }

  async function handleRefreshDevmapFromBar() {
    const repo = $currentRepoPath;
    if (!repo || refreshingDevmap) return;
    refreshingDevmap = true;
    try {
      const outcome = await refreshDevmap(repo);
      if (outcome.ok) {
        symbolNavigationStore.markFresh();
        toastStore.success("DevMap index refreshed.");
      } else {
        toastStore.error(buildFailureReason(outcome, "Failed to refresh DevMap index."));
      }
    } catch (err) {
      toastStore.error(err instanceof Error ? err.message : "Failed to refresh DevMap index.");
    } finally {
      refreshingDevmap = false;
    }
  }

  const returnBookmark = $derived(
    $diffReturnBookmark && $diffReturnBookmark.repoPath === $currentRepoPath
      ? $diffReturnBookmark
      : null,
  );

  function backToDiff() {
    const bookmark = armDiffReturnRestore($currentRepoPath);
    if (!bookmark) return;
    if (bookmark.commitId) {
      void repoStore.selectCommitDiff(bookmark.commitId);
    } else if (
      bookmark.filePath &&
      bookmark.sourceTab === "history" &&
      (bookmark.sourceSection === "diff" || bookmark.sourceSection === null)
    ) {
      void repoStore.selectFileDiff(bookmark.filePath, bookmark.isStaged);
    }
    repoStore.setActiveTab(bookmark.sourceTab, bookmark.sourceSection ?? undefined);
  }

  /** Toggle the docked in-place Changes drawer beside the mounted editor. */
  function toggleDiffDrawer() {
    if (isBrowseFolder || !activeTabPath) return;
    if (diffDrawerOpen) {
      diffDrawerOpen = false;
    } else {
      if ($explorerLens.lens === "blame") setEditorLens("edit");
      diffDrawerOpen = true;
    }
  }

  /** Close whichever docked inspector (Diff or Blame) is currently open. */
  function closeDockedSplit() {
    diffDrawerOpen = false;
    if ($explorerLens.lens === "blame") setEditorLens("edit");
  }

  $effect(() => {
    if ($explorerLens.lens === "blame" && diffDrawerOpen) {
      untrack(() => {
        diffDrawerOpen = false;
      });
    }
  });

  // A request to search made from elsewhere (the command palette) must be
  // able to see its own result: bring the column up for it. Visibility is
  // tracked, not peeked: the request usually lands before this component has
  // hydrated the repository's pane preferences, and hydration can hide the
  // column again — this re-runs and shows it. The flag clears once the search
  // box has taken focus, which needs the column on screen.
  $effect(() => {
    if (!$explorerLens.searchFocusPending || paneLayout.explorerVisible || outerExplorerDocked) return;
    untrack(() => toggleSidePane("explorer"));
  });

  /**
   * Ask the Explorer to show a directory. A nonce rather than the bare path,
   * because clicking the same crumb twice is a repeat request, not a no-op —
   * the tree may have been scrolled away in between.
   */
  function revealDirectory(dir: string) {
    if (!dir) return;
    if (!paneLayout.explorerVisible) toggleSidePane("explorer");
    requestTreeReveal(dir);
  }

  function toggleSidePane(pane: FileSidePane) {
    const requested = pane === "explorer" ? effectiveExplorerOpen : dashboardOpen;
    const visible = pane === "explorer"
      ? paneLayout.explorerVisible
      : paneLayout.dashboardVisible;
    preferredSidePane = pane;

    if (visible) {
      if (paneLayout.mode === "compact") {
        // Compact panes are transient workspaces. Closing one returns to the
        // editor without erasing the user's wide-window pane preference.
        compactPane = null;
      } else if (pane === "explorer") {
        if (outerExplorerDocked && explorerForcedWithOuterSidebar) {
          explorerForcedWithOuterSidebar = false;
        } else {
          explorerOpen = false;
        }
      } else {
        livePulsePref.setVisible(false);
      }
      persistTabs(hydratedRepo);
      return;
    }

    if (!requested) {
      if (pane === "explorer") {
        explorerOpen = true;
        if (outerExplorerDocked) explorerForcedWithOuterSidebar = true;
      } else {
        livePulsePref.setVisible(true);
      }
    } else if (pane === "explorer" && outerExplorerDocked) {
      explorerForcedWithOuterSidebar = true;
    }
    // Ignored when the pane fits beside the editor; used as a full-workspace
    // fallback when it does not.
    compactPane = pane;
    persistTabs(hydratedRepo);
  }

  /**
   * The Live pulse card's own Hide button. Unlike the toolbar toggle, which
   * treats a compact-layout pane as a transient peek, this is an explicit
   * choice, so it is remembered in every layout. Focus goes to the toolbar
   * toggle, the control that brings the column back, instead of falling to the
   * page when the card leaves.
   */
  function hideLivePulse() {
    livePulsePref.setVisible(false);
    if (compactPane === "dashboard") compactPane = null;
    persistTabs(hydratedRepo);
    void tick().then(() => livePulseToggle?.focus());
  }

  /**
   * Arrow keys walk the tab strip, as `role="tab"` implies. Focus follows the
   * key rather than activating on arrival: moving across tabs should not load
   * six files on the way to the seventh.
   */
  function handleTabStripKeydown(e: KeyboardEvent) {
    const current = openTabs.findIndex((tab) => tab.path === activeTabPath);
    const move = handleTablistKeydown(e.key, current, openTabs.length);
    if (!move) return;
    e.preventDefault();
    const target = openTabs[move.index];
    if (!target) return;
    // Selection follows focus, as it does in the view and section switchers:
    // the tab a keyboard user has arrowed onto is the one that is open.
    activateTab(target.path);
    focusTabAt(tabStrip, move.index);
  }

  function handleWindowKeydown(e: KeyboardEvent) {
    // A key another surface already handled is not ours, and neither is one
    // pressed while this page is covered: a maximized terminal leaves Code
    // mounted but `inert`, and a chord it does not consume (⌘⇧D outside shell
    // mode) would otherwise flip a column nobody can see — and Live pulse's
    // visibility is remembered, so the flip would outlive the session.
    if (
      e.defaultPrevented ||
      !fileViewRoot ||
      fileViewRoot.closest("[inert]") ||
      !isSurfaceShortcutVisible(fileViewRoot)
    ) return;
    if (e.altKey && !e.metaKey && !e.ctrlKey && !e.shiftKey && e.key === "ArrowLeft" && navOrigin) {
      if (isSurfaceShortcutEligible(fileViewRoot, e.target)) {
        e.preventDefault();
        returnToDiffOrigin();
      }
    } else if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "b" && !e.shiftKey) {
      e.preventDefault();
      toggleSidePane("explorer");
    } else if ((e.metaKey || e.ctrlKey) && e.shiftKey && e.key.toLowerCase() === "d") {
      e.preventDefault();
      toggleSidePane("dashboard");
    } else if (!e.metaKey && !e.ctrlKey && !e.altKey && e.key.toLowerCase() === "o" && activeTabPath && !isBrowseFolder) {
      if (isSurfaceShortcutEligible(fileViewRoot, e.target)) {
        e.preventDefault();
        void openActiveInPreferredEditor();
      }
    }
  }

  async function openOtherRepo(repoRoot: string, relativePath: string | null) {
    clearExplorerBrowseFolder();
    const opened = await repoStore.openRepo(repoRoot);
    if (!opened) return;
    if (relativePath) {
      repoStore.selectFilePath(relativePath);
    }
  }

  $effect(() => {
    const repo = $currentRepoPath;
    untrack(() => syncBrowseFolderWithRepo(repo));
  });

  $effect(() => {
    const repo = activeRoot;
    if (repo === hydratedRepo) return;
    const prevRepo = hydratedRepo;
    const prevWasBrowse = prevRepo !== null && prevRepo !== $currentRepoPath;
    if (hydratedRepo) untrack(() => persistTabs(hydratedRepo));
    viewerLease?.release();
    hydratedRepo = repo;
    viewerLease = repo ? viewerOwners.claim(repo, true) : null;
    lastAppliedStoreFile = "";
    if (!repo) {
      untrack(() => {
        compactPane = null;
        tabState = emptyEditorTabs();
      });
      prevLoadKey = "";
      return;
    }
    const browsingNow = isExplorerBrowseFolder(repo);
    if (browsingNow) {
      diffDrawerOpen = false;
      if (untrack(() => $explorerLens.lens === "blame")) {
        setEditorLens("edit");
      }
    }
    // When switching directly from a repository into browse mode while this
    // viewer is already mounted, keep the stale repo selection from being
    // re-applied against the plain folder. A fresh mount (prevRepo === null)
    // keeps `""` so a file chosen from SidebarExplorerPane opens immediately.
    if (browsingNow && prevRepo !== null) {
      lastAppliedStoreFile = get(repoStore).selectedFilePath ?? "";
    }
    let cached = tabCache.get(repo);
    if (!cached && !browsingNow) {
      const disk = loadPersistedEditorTabs(repo);
      if (disk && disk.tabs.length > 0) {
        cached = {
          tabs: disk,
          explorerOpen: true,
          preferredSidePane: "explorer",
        };
        tabCache.set(repo, cached);
      }
    }
    untrack(() => {
      compactPane = null;
      if (cached) {
        tabState = cached.tabs;
        explorerOpen = cached.explorerOpen;
        preferredSidePane = cached.preferredSidePane ?? "explorer";
      } else {
        tabState = emptyEditorTabs();
        explorerOpen = true;
        preferredSidePane = "explorer";
      }
      // Tabs restored from storage are open before any mutation announces them.
      claimDocuments(repo, HOLDER, tabState.tabs.map((tab) => tab.path));
      // Leaving a read-only browse folder restores the repository's own active tab
      // so a browse-only file name does not try to load inside the Git repository.
      if (prevWasBrowse && !browsingNow) {
        lastAppliedStoreFile = tabState.active ?? "";
        repoStore.selectFilePath(tabState.active);
      }
    });
    prevLoadKey = "";
  });

  const storeSelection = $derived($repoStore.selectedFilePath);
  $effect(() => {
    const storeSelected = storeSelection;
    if (!storeSelected) {
      lastAppliedStoreFile = "";
      return;
    }
    if (storeSelected === lastAppliedStoreFile) return;
    lastAppliedStoreFile = storeSelected;
    untrack(() => {
      if (!tabState.tabs.some((t) => t.path === storeSelected)) {
        tabState = openPreview(tabState, storeSelected, isDirtyHere);
        persistTabs(hydratedRepo);
      } else {
        tabState = activateEditorTab(tabState, storeSelected);
      }
    });
  });

  // Open/activate the target file for a symbol jump without mutating
  // `repoStore.selectedFilePath`, so a hidden DiffViewer keeps its active diff
  // and scroll position intact. Leaves `consumeReveal` to CodeViewer.
  let lastHandledRevealAt = 0;
  $effect(() => {
    const req = $revealRequest;
    const repo = activeRoot;
    if (!req || !repo || isBrowseFolder) return;
    if (req.at <= lastHandledRevealAt) return;
    if (Date.now() - req.at > REVEAL_TTL_MS) return;
    lastHandledRevealAt = req.at;
    untrack(() => {
      if (!tabState.tabs.some((t) => t.path === req.path)) {
        tabState = openPreview(tabState, req.path, isDirtyHere);
        persistTabs(hydratedRepo);
      } else {
        tabState = activateEditorTab(tabState, req.path);
      }
      if ($explorerLens.lens === "blame") {
        setEditorLens("edit");
      }
    });
  });

  // A pin asked for by an explorer that does not own these tabs (the main
  // sidebar's double-click). Declared after the hydration and selection
  // effects so it runs after them in the same flush: a request made before
  // this page mounted lands on the hydrated tabs instead of being overwritten
  // by them. Tracking the store also catches a pin of the file already
  // selected, which no selection change would announce.
  const pinAsk = $derived($pinRequest);
  $effect(() => {
    const ask = pinAsk;
    const repo = activeRoot;
    if (!ask || !repo) return;
    untrack(() => {
      if (hydratedRepo !== repo || !consumePin(repo, ask.path)) return;
      pinFile(ask.path);
    });
  });

  // Choosing "Open as Preview" or "Open Code & Preview" on an HTML file exits
  // Blame lens once per request nonce so switching back to Blame afterwards
  // isn't snapped back during the request TTL window.
  let lastHandledHtmlModeNonce = 0;
  $effect(() => {
    const req = $htmlViewModeRequest;
    const repo = hydratedRepo;
    const path = activeTabPath;
    if (!req) return;
    untrack(() => {
      const matched = matchHtmlViewMode(req, repo, path);
      if (matched && matched.nonce > lastHandledHtmlModeNonce) {
        lastHandledHtmlModeNonce = matched.nonce;
        if ($explorerLens.lens === "blame") {
          setEditorLens("edit");
        }
      }
    });
  });

  let lastHandledSvgModeNonce = 0;
  $effect(() => {
    const req = $svgViewModeRequest;
    const repo = hydratedRepo;
    const path = activeTabPath;
    if (!req) return;
    untrack(() => {
      const matched = matchSvgViewMode(req, repo, path);
      if (matched && matched.nonce > lastHandledSvgModeNonce) {
        lastHandledSvgModeNonce = matched.nonce;
        if ($explorerLens.lens === "blame") {
          setEditorLens("edit");
        }
      }
    });
  });

  // The open file is held while it is shown, so the store keeps its text
  // loaded and drops it once no host shows it. Declared before the read below,
  // which needs the hold in place.
  $effect(() => {
    const repo = activeRoot;
    const path = tabState.active;
    if (!repo || !path) return;
    return holdDocument(repo, path, HOLDER);
  });

  // A tab that owns unsaved work is kept: the draft may have been typed in a
  // terminal split, which this page's own handlers never see.
  $effect(() => {
    const docs = $openDocuments;
    const repo = activeRoot;
    const tabs = tabState.tabs;
    if (!repo) return;
    untrack(() => {
      let next = tabState;
      for (const tab of tabs) {
        if (tab.preview && documentIn(docs, repo, tab.path)?.draft) next = pinEditorTab(next, tab.path);
      }
      if (next === tabState) return;
      tabState = next;
      persistTabs(hydratedRepo);
    });
  });

  const activeStatusCode = $derived(
    tabState.active && !isBrowseFolder
      ? ($repoStore.statuses.find((s) => s.path === tabState.active)?.status_code ?? "")
      : "",
  );
  $effect(() => {
    const repo = activeRoot;
    const path = tabState.active;
    const code = activeStatusCode;
    const head = isBrowseFolder ? "" : $currentHeadTip;
    const key = `${repo ?? ""}\u0000${path ?? ""}\u0000${code}\u0000${head}`;
    if (key === prevLoadKey) return;
    prevLoadKey = key;
    if (!repo || !path) return;
    // Forced: the open file is read again on every activation, status change,
    // and HEAD move, kept on screen meanwhile. Held above, so the store keeps it.
    void loadDocument(repo, path, { force: true });
  });

  $effect(() => {
    return () => {
      viewerLease?.release();
    };
  });

  $effect(() => {
    // A compact selection is a temporary replacement surface. Once the view
    // grows enough to restore an editor split, do not resurrect it on a later
    // resize unless the user requests it again.
    if (paneLayout.mode !== "compact" && compactPane !== null) {
      untrack(() => { compactPane = null; });
    }
  });

  onMount(() => {
    const handleDocumentSearchChords = (e: KeyboardEvent) => {
      if (
        e.defaultPrevented ||
        isImeComposition(e) ||
        !fileViewRoot ||
        fileViewRoot.closest("[inert], [hidden], .hidden")
      ) {
        return;
      }
      const active = document.activeElement;
      if (
        active instanceof Element &&
        active.closest("[data-terminal-dock], [role='dialog'], [data-page-search]")
      ) {
        return;
      }
      if (isCommitSearchChord(e)) {
        if (triggerFileSearch(fileViewRoot, "find", extractSelectionSeed(null, fileViewRoot))) {
          e.preventDefault();
        }
        return;
      }
      if ((e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "g") {
        if (triggerFileSearch(fileViewRoot, "line")) {
          e.preventDefault();
        }
        return;
      }
      const isMac = $hostPlatform.os === "macos";
      const isReplaceChord =
        (isMac && e.metaKey && e.altKey && !e.ctrlKey && !e.shiftKey && e.code === "KeyF") ||
        (!isMac && e.ctrlKey && !e.metaKey && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "h");
      if (isReplaceChord) {
        if (triggerFileSearch(fileViewRoot, "replace", extractSelectionSeed(null, fileViewRoot))) {
          e.preventDefault();
        }
      }
    };
    document.addEventListener("keydown", handleDocumentSearchChords);
    window.addEventListener("keydown", handleWindowKeydown);
    const stopResize = fileViewRoot
      ? observeResize(fileViewRoot, (entries) => {
          const measured = entries.find((entry) => entry.target === fileViewRoot)?.contentRect.width;
          fileViewWidth = typeof measured === "number" && Number.isFinite(measured) && measured > 0
            ? measured
            : 0;
        })
      : () => {};
    if (fileViewRoot) {
      fileViewWidth = fileViewRoot.clientWidth || 0;
    }
    return () => {
      document.removeEventListener("keydown", handleDocumentSearchChords);
      window.removeEventListener("keydown", handleWindowKeydown);
      stopResize();
    };
  });
</script>

<div
  bind:this={fileViewRoot}
  class="flex-1 flex flex-col min-h-0 min-w-0 bg-background overflow-hidden relative select-none"
  data-pane-layout={paneLayout.mode}
>
  <!--
    Tab strip.

    `role="tablist"` used to wrap the Explorer toggle, a decorative divider and
    the tabs alike, so assistive tech counted three tabs where there was one
    file open. The toggle now sits outside the list, which is also why the tab
    strip finally gets the full width between the two control clusters.

    Tabs are one tab stop, not one per file: `tabindex` roves to the active tab
    and Left/Right/Home/End move between them, which is what `role="tab"`
    already promised a keyboard user.
  -->
  {#if navOrigin}
    <div
      class="flex flex-wrap items-center justify-between gap-2 px-2.5 py-1.5 bg-surface gp-section-edge shrink-0 text-xs"
      data-testid="file-diff-return-bar"
    >
      <div class="flex items-center gap-2 min-w-0">
        <button
          type="button"
          onclick={returnToDiffOrigin}
          class="gp-btn flex items-center gap-1.5 shrink-0"
          data-variant="primary"
          data-size="sm"
          data-testid="back-to-diff-btn"
          title="Return to diff location (Alt+Left)"
        >
          <ArrowLeft size={13} />
          <span>{navOrigin.prContext ? "Back to PR Diff" : "Back to Diff"}</span>
        </button>
        <span class="text-meta text-textMuted truncate" title={navOrigin.filePath}>
          From <span class="font-mono text-textPrimary">{formatOriginLocation(navOrigin)}</span>
        </span>
        <kbd class="px-1.5 py-0.5 text-micro font-mono bg-background text-textMuted border border-edge rounded shrink-0">
          Alt+Left
        </kbd>
      </div>
      {#if navOriginStale}
        <div class="flex items-center gap-1.5 shrink-0" data-testid="file-stale-devmap-notice" role="status">
          <span
            class="inline-flex items-center gap-1 px-2 py-0.5 rounded bg-warn/10 text-warn border border-warn/35 text-micro font-medium"
            title={navOrigin.staleReason || "DevMap index is behind the working tree"}
          >
            <TriangleAlert size={12} class="shrink-0" />
            <span>DevMap behind worktree</span>
          </span>
          <button
            type="button"
            onclick={() => void handleRefreshDevmapFromBar()}
            disabled={refreshingDevmap}
            class="gp-btn flex items-center gap-1.5 shrink-0"
            data-size="sm"
            data-testid="file-refresh-devmap-btn"
          >
            <RefreshCw size={12} class={refreshingDevmap ? "animate-spin" : ""} />
            <span>{refreshingDevmap ? "Refreshing…" : "Refresh DevMap"}</span>
          </button>
        </div>
      {/if}
    </div>
  {/if}

  <!-- The Code page's own bar sits on the page's ground, like the window's
       header rows: no band fill and no edge line under it. -->
  <div class="flex items-center px-1.5 shrink-0 h-9 gap-1.5" data-file-view-bar>
    <button
      type="button"
      bind:this={explorerToggle}
      onclick={() => toggleSidePane("explorer")}
      aria-label="{paneLayout.explorerVisible ? 'Hide' : 'Show'} Explorer"
      aria-pressed={paneLayout.explorerVisible}
      title="{paneLayout.explorerVisible ? 'Hide' : 'Show'} Explorer ({shortcutTextLabel('⌘B', $hostPlatform.os)})"
      class="gp-icon-btn shrink-0 {paneLayout.explorerVisible ? 'text-accent bg-accent/15' : 'text-textMuted hover:text-textPrimary'}"
    >
      {#if paneLayout.explorerVisible}
        <PanelLeftClose size={14} />
      {:else}
        <PanelLeftOpen size={14} />
      {/if}
    </button>

    <div class="h-3.5 w-1 rounded-full bg-border/50 shrink-0" aria-hidden="true"></div>

    {#if openTabs.length === 0}
      <span class="text-xs text-faint italic pl-1 flex-1">No open files</span>
    {:else}
      <!-- The strip listens for the arrow keys but is not itself a tab stop:
           the roving tabindex on the tabs is what the user lands on. -->
      <div class="relative min-w-0 flex-1 h-full">
      <div
        bind:this={tabStrip}
        class="flex items-stretch gap-1 min-w-0 h-full overflow-x-auto gp-header-scroll py-1"
        role="tablist"
        aria-label="Open files"
        tabindex="-1"
        onkeydown={handleTabStripKeydown}
      >
        {#each openTabs as tab (tab.path)}
          {@const isActive = tab.path === activeTabPath}
          {@const tabDirty = isTabDirty(tab.path)}
          {@const tabKind = isBrowseFolder ? "clean" : classifyFileChange($repoStore.statuses.find((s) => s.path === tab.path))}
          <button
            type="button"
            role="tab"
            data-editor-tab={tab.path}
            tabindex={isActive ? 0 : -1}
            aria-selected={isActive}
            aria-controls={EDITOR_PANE_ID}
            onclick={() => activateTab(tab.path)}
            ondblclick={() => pinFile(tab.path)}
            onauxclick={(e) => {
              if (e.button === 1) {
                e.preventDefault();
                void closeTab(tab.path);
              }
            }}
            onkeydown={(e) => {
              if ((e.key === "Delete" || e.key === "Backspace") && !e.metaKey && !e.ctrlKey && !e.altKey) {
                e.preventDefault();
                void closeTab(tab.path, { restoreFocus: true });
              }
            }}
            class="px-2 flex items-center gap-1.5 rounded-lg text-xs transition-colors shrink-0 max-w-[190px] cursor-pointer {isActive
              ? 'bg-background text-textPrimary font-semibold shadow-card'
              : 'text-textMuted hover:bg-surfaceHover hover:text-textPrimary'} {tab.preview ? 'italic' : ''}"
            title={tabDirty
              ? `${tab.path} — Unsaved changes`
              : tab.preview ? `${tab.path} (preview — double-click to pin)` : tab.path}
          >
            <LanguageLogo filePath={tab.path} size={13} class="shrink-0" />
            <span class="truncate">{tab.name}</span>
            {#if tabDirty}
              <span
                class="w-1.5 h-1.5 rounded-full bg-warn not-italic shrink-0"
                title="Unsaved changes"
                aria-label="Unsaved changes"
              ></span>
            {:else if tabKind !== "clean"}
              <span
                class="w-1.5 h-1.5 rounded-full bg-accent not-italic shrink-0"
                title={statusBadgeLabel(tabKind, true)}
                aria-label={statusBadgeLabel(tabKind, true)}
              ></span>
            {/if}
          </button>
        {/each}
      </div>
      <ScrollCue target={tabStrip} axis="x" />
      </div>
    {/if}

    <div class="flex items-center gap-1 shrink-0">
      {#if openTabs.length > 0}
        {#if activeTab}
          <button
            type="button"
            onclick={() => void closeTab(activeTab.path)}
            aria-label={`Close ${activeTab.name}`}
            title={`Close ${activeTab.name}`}
            class="gp-icon-btn text-textMuted hover:text-danger" data-size="sm"
          >
            <X size={13} />
          </button>
        {/if}
        {#if openTabs.length > 1}
          <!-- Two word-buttons used to sit here eating roughly 130px of the tab
               strip on every repository with more than one file open. -->
          <button
            type="button"
            onclick={closeOtherTabs}
            aria-label="Close other tabs"
            title="Close other tabs"
            class="gp-icon-btn text-textMuted hover:text-textPrimary" data-size="sm"
          >
            <Columns2 size={13} />
          </button>
          <button
            type="button"
            onclick={closeAllTabs}
            aria-label="Close all tabs"
            title="Close all tabs"
            class="gp-icon-btn text-textMuted hover:text-danger" data-size="sm"
          >
            <CircleX size={13} />
          </button>
        {/if}
        <div class="h-3.5 w-1 rounded-full bg-border/50 shrink-0" aria-hidden="true"></div>
      {/if}

      <button
        type="button"
        bind:this={livePulseToggle}
        onclick={() => toggleSidePane("dashboard")}
        aria-pressed={paneLayout.dashboardVisible}
        aria-label="{paneLayout.dashboardVisible ? 'Hide' : 'Show'} Live pulse dashboard"
        title="{paneLayout.dashboardVisible ? 'Hide' : 'Show'} Live pulse dashboard ({shortcutTextLabel('⌘⇧D', $hostPlatform.os)})"
        class="gp-btn px-2! flex items-center gap-1 text-meta {paneLayout.dashboardVisible ? 'border-accent bg-accent/15 text-accent font-semibold' : ''}" data-size="sm"
      >
        <Activity size={12} />
        <span>Live pulse</span>
      </button>
    </div>
  </div>

  {#if activeTabPath}
    <!--
      Subject line. The breadcrumb was decoration: it printed the same segments
      the tab already named and did nothing when clicked. Each folder segment
      is now a control that reveals that folder in the Explorer, which is the
      question a breadcrumb exists to answer — "where is this?" — and the
      answer used to require scrolling the tree by hand.
    -->
    <div class="flex items-center justify-between gap-2 px-2.5 py-1 gp-section-edge shrink-0 text-xs" data-file-path-strip>
      <div class="relative min-w-0 flex-1">
      <nav
        bind:this={pathStrip}
        class="gp-header-scroll text-meta text-textMuted font-mono"
        aria-label="Path to the open file"
      >
        <div class="flex items-center gap-0.5 min-w-max py-0.5">
        {#each pathSegments as seg, idx}
          {#if idx > 0}
            <ChevronRight size={10} class="shrink-0 text-faint" aria-hidden="true" />
          {/if}
          {#if idx === pathSegments.length - 1}
            <span class="text-textPrimary font-semibold select-text">{seg}</span>
          {:else}
            {@const dir = pathSegments.slice(0, idx + 1).join("/")}
            <button
              type="button"
              onclick={() => revealDirectory(dir)}
              title="Reveal {dir}/ in the Explorer"
              class="shrink-0 rounded px-1 py-0.5 hover:bg-surfaceHover hover:text-textPrimary transition-colors"
            >{seg}</button>
          {/if}
        {/each}

        {#if activeKind === "partial"}
          <span
            class="ml-1.5 shrink-0 inline-flex items-center text-micro font-semibold rounded overflow-hidden"
            title="Staged and modified (partially staged)"
            data-status-badge="partial"
          ><span class="px-1 py-0.2 bg-ok/15 text-ok">S</span><span class="px-0.5 py-0.2 bg-surface text-textMuted">·</span><span class="px-1 py-0.2 bg-warn/15 text-warn">M</span></span>
        {:else if activeKind !== "clean"}
          <span class="ml-1.5 shrink-0 px-1.5 py-0.2 text-micro font-semibold rounded {statusBadgeClass(activeKind)}">
            {statusBadgeLabel(activeKind, true)}
          </span>
        {/if}
        {#if activeTabDirty}
          <span class="ml-1.5 shrink-0 text-micro font-semibold text-warn">Unsaved</span>
        {/if}
        </div>
      </nav>
      <ScrollCue target={pathStrip} axis="x" />
      </div>

      <div class="flex items-center gap-1 shrink-0">
        <button
          type="button"
          onclick={copyActivePath}
          class="gp-icon-btn text-textMuted hover:text-textPrimary" data-size="sm"
          aria-label="Copy relative path"
          title="Copy relative path"
        >
          <Copy size={12} />
        </button>

        <button
          type="button"
          onclick={() => void reloadFromDisk()}
          class="gp-icon-btn text-textMuted hover:text-textPrimary" data-size="sm"
          aria-label="Refresh file from disk"
          title="Refresh file from disk"
        >
          <RotateCw size={12} class={isLoadingFile ? "animate-spin" : ""} />
        </button>

        {#if !isBrowseFolder}
        <button
          type="button"
          onclick={() => void openActiveInPreferredEditor()}
          class="gp-btn px-1.5! text-micro flex items-center gap-1 text-textMuted hover:text-textPrimary"
          data-size="sm"
          data-testid="file-open-in-editor"
          aria-label="Open in preferred editor"
          title="Open in preferred editor (O)"
        >
          <FileCodeCorner size={11} />
          <span class="hidden md:inline">Editor</span>
        </button>

        <button
          type="button"
          onclick={openActiveInDefaultApp}
          class="gp-icon-btn text-textMuted hover:text-textPrimary" data-size="sm"
          aria-label="Open in default application"
          title="Open in Default Application"
        >
          <ExternalLink size={12} />
        </button>

        <div class="h-3.5 w-1 rounded-full bg-border/50 shrink-0" aria-hidden="true"></div>

        {#if returnBookmark}
        <button
          type="button"
          onclick={backToDiff}
          class="gp-btn px-1.5! text-micro flex items-center gap-1 text-accent"
          data-size="sm"
          data-testid="file-back-to-diff"
          title={returnBookmark.filePath
            ? `Return to diff (${returnBookmark.filePath})`
            : "Return to saved diff position"}
        >
          <ArrowLeft size={11} />
          <span>Back to Diff</span>
        </button>
        {/if}

        <button
          type="button"
          onclick={toggleDiffDrawer}
          aria-pressed={dockedSplitMode === "diff"}
          data-diff-drawer-toggle
          class="gp-btn px-1.5! text-micro flex items-center gap-1 {dockedSplitMode === 'diff' ? 'text-info bg-info/15 border-info!' : 'text-info'}" data-size="sm"
          title={dockedSplitMode === "diff" ? "Hide Changes drawer" : "Show uncommitted changes beside the file"}
        >
          <Layers size={11} />
          <span>Diff</span>
        </button>

        <!-- Diff is this file's uncommitted change; History is the way back
             through the commits before it, each opening on the Diff page. -->
        <FileHistoryMenu repoPath={$currentRepoPath} path={activeTabPath} />

        <!-- A toggle, not a destination: the open file stays mounted while
             blame opens in the docked split pane beside it. -->
        <button
          type="button"
          onclick={toggleBlameLens}
          aria-pressed={$explorerLens.lens === "blame"}
          data-blame-lens
          class="gp-btn px-1.5! text-micro flex items-center gap-1 {$explorerLens.lens === 'blame' ? 'text-accent bg-accent/15 border-accent!' : 'text-accent'}" data-size="sm"
          title={$explorerLens.lens === "blame" ? "Hide Git blame split" : "Show Git blame beside the file"}
        >
          <GitCommitHorizontal size={11} />
          <span>Blame</span>
        </button>
        {:else}
        <span class="px-1.5 py-0.5 rounded bg-surface border border-edge text-micro text-textMuted" data-testid="file-viewer-readonly-badge">
          Read-only folder
        </span>
        {/if}
      </div>
    </div>
  {/if}

  {#snippet explorerTree()}
    <ExplorerRail
      selectedFile={activeTabPath}
      revealRequest={$treeRevealRequest}
      onSelectFile={(path) => previewFile(path)}
      onPinFile={(path) => pinFile(path)}
      onPathMoved={(from, to) => handlePathMoved(from, to)}
      onPathDeleted={(path) => handlePathDeleted(path)}
      onOpenRepo={openOtherRepo}
      supportsBrowseFolder={true}
    />
  {/snippet}

  <div class="flex-1 flex min-h-0 overflow-hidden relative">
    {#if paneLayout.explorerVisible}
      {#if paneLayout.editorVisible}
        <FileTreeColumn class="gp-float-card" reserve={explorerReserve}>
          {@render explorerTree()}
        </FileTreeColumn>
      {:else}
        <div class="gp-float-card flex-1 min-w-0" data-explorer-card>
          {@render explorerTree()}
        </div>
      {/if}
    {/if}

    {#if paneLayout.editorVisible}
      <!-- The panel the open-file tabs control; the strip announced the
           relationship with no referent before this id existed. -->
      <div
        id={EDITOR_PANE_ID}
        role="tabpanel"
        class="flex-1 flex min-w-0 h-full bg-background overflow-hidden relative {narrowEditorSplit ? 'flex-col' : 'flex-row'}"
      >
        <div class="flex-1 flex flex-col min-w-0 min-h-0 overflow-hidden relative">
          {#if isLoadingFile && !activeBlob}
            <div class="flex-1 flex flex-col items-center justify-center text-textMuted text-xs gap-2">
              <span>Loading file contents…</span>
            </div>
          {:else if fileError}
            <div class="flex-1 flex flex-col items-center justify-center text-danger text-xs p-6 text-center">
              <ShieldAlert size={28} class="mb-2 text-danger" />
              <span class="font-semibold text-sm text-danger mb-1">Couldn't read this file.</span>
              <span class="max-w-md font-mono text-meta">{fileError}</span>
            </div>
          {:else if activeBlob && activeTabPath}
            {#if activeConflict && activeDraft}
              <EditorConflictBanner
                path={activeTabPath}
                unbased={activeConflict.actual === null}
                overwriteNote={overwriteNote(activeBlob)}
                disk={activeBlob.text ?? ""}
                draft={activeDraft.content}
                onReload={() => void reloadFromDisk()}
                onOverwrite={() => void overwriteDraft()}
              />
            {/if}
            <MediaViewer
              filePath={activeTabPath}
              blob={activeBlob}
              repoPath={activeRoot}
              readOnly={isBrowseFolder}
              draftContent={activeDraft?.content ?? null}
              dirty={activeTabDirty}
              onSave={(newContent) => saveDraft(activeTabPath, newContent)}
              onDraftChange={(newContent, sourceContent) =>
                handleDraftChange(activeTabPath, newContent, sourceContent)}
              onRequestDiscard={() => requestDiscardDraft(activeTabPath)}
              onSendSelectionToAgent={(text, checkout) => void sendToAgentFromPage(text, checkout)}
            />
          {:else}
            <EmptyState
              icon={FileText}
              title="No file opened"
              hint={$explorerLens.lens === "blame"
                ? "Blame is on: the file you open shows its line authorship and code age."
                : "Single-click previews a file; double-click pins it. Filter the tree with globs, /regex/, or ~fuzzy."}
            />
          {/if}
        </div>

        {#if dockedSplitMode && activeTabPath}
          <aside
            class="gp-float-card flex flex-col min-w-0 min-h-0 bg-background overflow-hidden shrink-0 {narrowEditorSplit
              ? 'h-[45%]'
              : 'w-[42%] max-w-[520px] min-w-[280px]'}"
            data-docked-inspector={dockedSplitMode}
            aria-label={dockedSplitMode === "diff" ? "File changes drawer" : "Git blame split"}
          >
            {#if dockedSplitMode === "diff"}
              <FileDiffDrawer
                repoPath={$currentRepoPath}
                filePath={activeTabPath}
                status={activeStatus}
                onOpenHistoryDiff={inspectInDiff}
                onClose={closeDockedSplit}
              />
            {:else}
              <div class="flex items-center justify-between gap-2 px-2.5 py-1.5 gp-section-edge shrink-0 text-xs">
                <div class="flex items-center gap-1.5 min-w-0">
                  <GitCommitHorizontal size={12} class="text-accent shrink-0" />
                  <span class="font-semibold text-textPrimary truncate">Blame</span>
                </div>
                <button
                  type="button"
                  onclick={closeDockedSplit}
                  class="gp-icon-btn text-textMuted hover:text-textPrimary"
                  data-size="sm"
                  aria-label="Close Blame split"
                  title="Close Blame split"
                >
                  <X size={12} />
                </button>
              </div>
              <div class="flex-1 flex flex-col min-w-0 min-h-0 overflow-hidden">
                <!-- Blame reads the same selection the tabs drive, so it follows
                     the active tab without unmounting the editor beside it. -->
                <LazyView load={loadBlame} name="Blame" />
              </div>
            {/if}
          </aside>
        {/if}
      </div>
    {/if}

    {#if paneLayout.dashboardVisible}
      <!-- A floating card beside the editor, like the sidebar beside the workspace. -->
      <div class="gp-float-card {paneLayout.editorVisible ? 'w-80 shrink-0' : 'flex-1 min-w-0'}" data-live-pulse-card>
        <LivePulseDashboard
          selectedFile={activeTabPath}
          onSelectFile={(path) => previewFile(path)}
          onHide={hideLivePulse}
        />
      </div>
    {/if}
  </div>
</div>
