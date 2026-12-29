<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts" module>
  import { createRepoPanelCache } from "../panels/repoPanelCache";
  import { hostPlatform } from "../stores/platformStore";
  import { shortcutTextLabel } from "../ui/platformCopy";
  import type { ClosedEditorTab, EditorGroupsState } from "../files/editorGroups";
  import type { FileSidePane } from "../files/filePaneLayout";
  import { livePulsePref } from "../files/livePulsePref";
  import { consumePin, pinRequest } from "../files/pinRequests";
  import { requestReveal, requestTreeReveal, revealIsFor, revealRequest, treeRevealRequest } from "../files/revealRequests";
  import { draftPaths } from "../files/openDocuments";
  import { loadPersistedEditorGroups, MAX_EDITOR_TABS, savePersistedEditorGroups } from "../files/editorTabPersist";
  import {
    createLatestOwnerRegistry,
    editorFileSaveQueue,
    type LatestOwnerLease,
  } from "../files/serialSave";

  const tabCache = createRepoPanelCache<{
    groups: EditorGroupsState;
    /** Closed tabs, most recent last. For this session only. */
    closed: ClosedEditorTab[];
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
  // The newest live viewer of a repository is the only one whose pending
  // decisions (a discard confirmation) may still be applied.
  const viewerOwners = createLatestOwnerRegistry<true>();
  /** Repositories already told that not every open tab is remembered. */
  const tabLimitTold = new Set<string>();
</script>

<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import { get } from "svelte/store";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { currentHeadTip } from "../stores/headTip";
  import { symbolNavigationStore } from "../stores/symbolNavigationStore";
  import { showPopoutSelection } from "../windowing/popoutSelection";
  import ArrowLeft from "@lucide/svelte/icons/arrow-left";
  import X from "@lucide/svelte/icons/x";
  import PanelLeftClose from "@lucide/svelte/icons/panel-left-close";
  import PanelLeftOpen from "@lucide/svelte/icons/panel-left-open";
  import Activity from "@lucide/svelte/icons/activity";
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
    getDocument,
    hasDraft,
    holdDocument,
    isHeldElsewhere,
    loadDocument,
    openDocuments,
    saveDocument,
  } from "../files/openDocuments";
  import FileTreeColumn from "./files/FileTreeColumn.svelte";
  import ExplorerRail from "./files/ExplorerRail.svelte";
  import EditorGroup from "./files/EditorGroup.svelte";
  import { explorerLens, setEditorLens, toggleBlameLens } from "../files/explorerLens";
  import { keepHistoryPanels } from "../files/history/panels";
  import {
    clearExplorerBrowseFolder,
    explorerBrowseFolder,
    isExplorerBrowseFolder,
    isWritableBrowseFolder,
    syncBrowseFolderWithRepo,
  } from "../files/explorerFolder";
  import { htmlViewModeRequest, matchHtmlViewMode } from "../files/htmlPreview";
  import { matchSvgViewMode, svgViewModeRequest } from "../files/svgPreview";
  import { dockExplorerRepos, sidebarExplorerDocked } from "../sidebar/layoutStore";
  import { displayName, isCaseInsensitiveFs, sameRepo } from "../repos/paths";
  import { sendToAgentFromPage } from "../terminal/sendFromPage";
  import LivePulseDashboard from "./files/LivePulseDashboard.svelte";
  import type { FileStatus } from "../repos/storeTypes";
  import { invoke } from "../ipc/invoke";
  import { toastStore } from "../stores/toastStore";
  import { addToTray, MAX_TRAY_ENTRIES } from "../terminal/contextTray";
  import { formatSelectionRef } from "../terminal/selectionContent";
  import { safeText } from "../terminal/agentPromptText";
  import { LAYERS } from "../ui/layers";
  import { observeResize } from "../dom/observeResize";
  import { isCommitSearchChord } from "../views/commitFilter";
  import { isImeComposition } from "../keyboard/imeGuard";
  import { extractSelectionSeed, triggerFileSearch } from "../files/fileSearchTarget";
  import {
    EDITOR_GROUP_MIN_WIDTH,
    FILE_DASHBOARD_WIDTH,
    FILE_EDITOR_MIN_WIDTH,
    FILE_SIDE_CARD_GUTTERS,
    resolveEditorGroupLayout,
    resolveFilePaneLayout,
  } from "../files/filePaneLayout";
  import {
    activateEditorTab,
    activeEditorTab,
    dirtyEditorTabPaths,
    editorTabKey,
    openDiffTab,
    openPinned,
    openPreview,
    pinEditorTab,
    type EditorTabState as Tabs,
  } from "../files/editorTabs";
  import {
    activeEditorGroup,
    closeInGroup,
    createDocumentHolds,
    EDITOR_GROUP_IDS,
    editorGroupHolder,
    filePathsOf,
    focusEditorGroup,
    groupById,
    moveEditorTab,
    moveTabToNextGroup,
    openFileToSide,
    rememberClosed,
    reopenClosedTab,
    resizeEditorGroups,
    shownFilePath,
    singleEditorGroup,
    splitEditorGroup,
    tabsToClose,
    withGroupTabs,
    type EditorGroupActions,
    type EditorTabAction,
  } from "../files/editorGroups";

  /** The groups on screen, for the shortcuts that act inside the active one. */
  const groupViews: Record<string, ReturnType<typeof EditorGroup> | undefined> = $state({});

  let explorerToggleEl: HTMLButtonElement | undefined = $state();
  let livePulseToggle: HTMLButtonElement | undefined = $state();

  let explorerOpen = $state(true);
  // App-wide and remembered across launches (`livePulsePref`), so hiding Live
  // pulse sticks across repository switches and restarts.
  const dashboardOpen = $derived($livePulsePref.visible);
  // Raw: every change replaces it whole (`editorGroups` is pure).
  let editorGroups = $state.raw<EditorGroupsState>(singleEditorGroup());
  let closedTabs = $state.raw<ClosedEditorTab[]>([]);
  let editorAreaWidth = $state(0);
  let fileViewRoot: HTMLDivElement | undefined = $state();
  let fileViewWidth = $state(0);
  let preferredSidePane = $state<FileSidePane>("explorer");
  let compactPane = $state<FileSidePane | null>(null);

  let hydratedRepo: string | null = null;
  let lastAppliedStoreFile = "";
  let viewerLease: LatestOwnerLease | null = null;

  /** The group the explorer opens files into, and the one page shortcuts act on. */
  const activeGroup = $derived(activeEditorGroup(editorGroups));
  const activeTab = $derived(activeEditorTab(activeGroup.tabs));
  /** The file the active group is about, whether it shows the file or its diff. */
  const activeTabPath = $derived(activeTab?.path ?? null);
  const browseFolderPath = $derived($explorerBrowseFolder?.folderPath ?? null);
  const isBrowseFolder = $derived(browseFolderPath !== null);
  const browseFolderWritable = $derived($explorerBrowseFolder?.writable === true);
  const activeRoot = $derived(browseFolderPath ?? $currentRepoPath);
  /** Whether `path` carries a draft, from the store as it is now: a state transition must not wait for a render. */
  function isDirtyHere(path: string): boolean {
    return hydratedRepo !== null && hasDraft(hydratedRepo, path);
  }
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
    // It is about a repository, so a folder opened with none has no such column.
    dashboardRequested: dashboardOpen && Boolean($currentRepoPath),
    preferredPane: preferredSidePane,
    compactPane,
  }));
  // The tree may grow, but not into the editor's minimum — or the dashboard,
  // which stays a fixed rail beside it. Each side column is a floating card
  // whose margins the editor has to leave room for too.
  let explorerReserve = $derived(
    FILE_EDITOR_MIN_WIDTH + FILE_SIDE_CARD_GUTTERS + (paneLayout.dashboardVisible ? FILE_DASHBOARD_WIDTH + FILE_SIDE_CARD_GUTTERS : 0),
  );

  const groupLayout = $derived(resolveEditorGroupLayout(editorAreaWidth, editorGroups.groups.map((group) => group.size)));
  /** What is drawn: every group, or only the active one when they do not fit beside each other. */
  const visibleGroups = $derived(groupLayout.mode === "split" ? editorGroups.groups : [activeGroup]);

  // The field store, so a publish of anything else does not walk the list again.
  const statuses = repoStore.statuses;
  const statusByPath = $derived.by(() => {
    const map = new Map<string, FileStatus>();
    if (isBrowseFolder) return map;
    for (const status of $statuses) if (!map.has(status.path)) map.set(status.path, status);
    return map;
  });

  function setActiveTabs(change: (tabs: Tabs) => Tabs) {
    editorGroups = withGroupTabs(editorGroups, editorGroups.activeId, change);
  }

  /** What each group has open, under its own name: closing a tab in one leaves the draft another still shows. */
  function claimOpenFiles(repo: string) {
    for (const id of EDITOR_GROUP_IDS) {
      const group = groupById(editorGroups, id);
      claimDocuments(repo, editorGroupHolder(id), group ? filePathsOf(group) : []);
    }
  }

  function persistTabs(repo: string | null, commit = false) {
    if (!repo) return;
    tabCache.set(repo, {
      groups: editorGroups,
      closed: closedTabs,
      explorerOpen,
      preferredSidePane,
    });
    // Open tabs outlive this component (the cache, then storage), so they are
    // claimed in the store whether or not they are on screen.
    claimOpenFiles(repo);
    if (isExplorerBrowseFolder(repo)) return;
    const { omitted } = savePersistedEditorGroups(repo, editorGroups, commit);
    if (omitted > 0 && !tabLimitTold.has(repo)) {
      tabLimitTold.add(repo);
      toastStore.info(`Each editor group remembers its first ${MAX_EDITOR_TABS} tabs. The rest stay open until you quit.`);
    }
  }

  function previewFile(path: string) {
    if (!path) return;
    compactPane = null;
    setActiveTabs((tabs) => openPreview(tabs, path, isDirtyHere));
    syncSelectedFilePath();
    persistTabs(hydratedRepo);
  }

  /**
   * A link in the note shown here, or a path typed in this page's explorer:
   * the file opens on this page, at the line that came with it.
   */
  function openLinkedFile(path: string, line: number | null, column: number | null) {
    if (line !== null) requestReveal(path, line, column);
    previewFile(path);
  }

  function pinFile(path: string) {
    if (!path) return;
    compactPane = null;
    setActiveTabs((tabs) => openPinned(tabs, path));
    syncSelectedFilePath();
    persistTabs(hydratedRepo);
  }

  function activateTab(groupId: string, key: string) {
    editorGroups = focusEditorGroup(withGroupTabs(editorGroups, groupId, (tabs) => activateEditorTab(tabs, key)), groupId);
    syncSelectedFilePath();
    persistTabs(hydratedRepo);
  }

  function focusGroup(groupId: string) {
    const next = focusEditorGroup(editorGroups, groupId);
    if (next === editorGroups) return;
    editorGroups = next;
    syncSelectedFilePath();
    persistTabs(hydratedRepo);
  }

  /** Applies a change that opens, moves or arranges tabs. */
  function arrange(next: EditorGroupsState) {
    if (next === editorGroups) return;
    editorGroups = next;
    syncSelectedFilePath();
    persistTabs(hydratedRepo);
  }

  /**
   * Asks before the drafts of `candidatePaths` are thrown away. Resolves the
   * paths whose drafts the caller must now discard, or null when the user kept
   * them. `closing` is a tab going away rather than a draft being thrown away:
   * a draft another host (another group, a terminal split) still has open is
   * that host's to keep, so it neither asks nor goes.
   */
  async function confirmDiscardDrafts(
    groupId: string,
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
    const group = groupById(editorGroups, groupId);
    if (!group) return null;
    const dirtyPaths = dirtyEditorTabPaths(
      group.tabs,
      candidatePaths,
      (path) => hasDraft(repo, path) && !(closing && isHeldElsewhere(repo, path, editorGroupHolder(groupId))),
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

  /** Closes exactly these tabs (by key) of a group after asking about their drafts; false when the user kept them. */
  async function closeTabsAfterConfirm(groupId: string, keys: readonly string[]): Promise<boolean> {
    const repo = hydratedRepo;
    const group = groupById(editorGroups, groupId);
    if (!repo || !group) return false;
    const closing = new Set(keys);
    const paths = group.tabs.tabs.filter((tab) => tab.kind !== "diff" && closing.has(editorTabKey(tab))).map((tab) => tab.path);
    const discarded = await confirmDiscardDrafts(groupId, paths, true);
    if (discarded === null || !isCurrentViewer(repo)) return false;
    for (const path of discarded) discardDraft(repo, path);
    const current = groupById(editorGroups, groupId);
    if (current) closedTabs = rememberClosed(closedTabs, current, keys);
    editorGroups = closeInGroup(editorGroups, groupId, keys);
    return true;
  }

  function isCurrentViewer(repo: string): boolean {
    return hydratedRepo === repo && viewerLease?.isCurrent() === true;
  }

  /**
   * The app's selected file follows the active group. A diff tab selects
   * nothing: with its file still selected, choosing that file in the sidebar
   * would change nothing and so would not open it.
   */
  function syncSelectedFilePath() {
    const path = shownFilePath(activeEditorGroup(editorGroups));
    lastAppliedStoreFile = path ?? "";
    repoStore.selectFilePath(path);
  }

  /** Every way a tab closes. The keys are taken now: a tab opened while a question is pending is not part of it. */
  async function closeTabs(groupId: string, action: EditorTabAction, key: string) {
    const repo = hydratedRepo;
    const group = groupById(editorGroups, groupId);
    if (!repo || !group) return;
    const keysAtRequest = tabsToClose(group.tabs, action, key, isDirtyHere);
    if (keysAtRequest.length === 0) return;
    if (!(await closeTabsAfterConfirm(groupId, keysAtRequest))) return;
    if (action === "close-others") {
      editorGroups = withGroupTabs(editorGroups, groupId, (tabs) => pinEditorTab(tabs, key));
    }
    syncSelectedFilePath();
    persistTabs(repo, true);
    await refocusAfterClose();
  }

  /**
   * The focused tab went with its file: focus the tab that is open now, or the
   * Explorer toggle when none is. Focus the user has since put elsewhere stays.
   */
  async function refocusAfterClose() {
    await tick();
    const focused = document.activeElement;
    if (focused && focused !== document.body && !focused.closest("[data-editor-tab-menu]")) return;
    if (!focusShownTab()) explorerToggleEl?.focus();
  }

  function reopenClosed() {
    const { state, closed } = reopenClosedTab(editorGroups, closedTabs);
    closedTabs = closed;
    arrange(state);
  }

  function runTabAction(groupId: string, action: EditorTabAction, key: string) {
    const tab = groupById(editorGroups, groupId)?.tabs.tabs.find((entry) => editorTabKey(entry) === key);
    if (!tab) return;
    switch (action) {
      case "close":
      case "close-others":
      case "close-right":
      case "close-saved":
      case "close-all":
        void closeTabs(groupId, action, key);
        break;
      case "reopen":
        reopenClosed();
        break;
      case "pin":
        arrange(withGroupTabs(editorGroups, groupId, (tabs) => pinEditorTab(tabs, key)));
        break;
      case "split-right":
        arrange(splitEditorGroup(editorGroups, groupId, key));
        break;
      case "move-next-group":
        arrange(moveTabToNextGroup(editorGroups, groupId, key));
        break;
      case "copy-path":
        void copyPath(tab.path);
        break;
      case "reveal":
        revealInExplorer(tab.path);
        break;
      case "open-file":
        openFileAt(tab.path, null);
        break;
      case "open-changes":
        arrange(focusEditorGroup(withGroupTabs(editorGroups, groupId, (tabs) => openDiffTab(tabs, tab.path)), groupId));
        break;
      case "send-file":
        void sendToAgentFromPage(formatSelectionRef(safeText(tab.path), null, null), hydratedRepo ?? undefined);
        break;
      case "add-to-tray":
        void addFileToTray(tab.path);
        break;
      case "send-diff":
        void sendFileDiff(tab.path);
        break;
    }
  }

  /** The tray holds line ranges, so a whole file goes in as all of its lines. */
  async function addFileToTray(path: string) {
    const repo = hydratedRepo;
    if (!repo) return;
    // A tab that is not on screen may have no text loaded; it is held while it is read.
    const release = holdDocument(repo, path, "code-page:tray");
    try {
      const loaded = await loadDocument(repo, path);
      const blob = getDocument(repo, path)?.blob;
      if (!blob) {
        toastStore.error(loaded.status === "failed" ? `Couldn't read ${path}: ${loaded.error}` : `Couldn't read ${path}.`);
        return;
      }
      if (blob.is_binary || blob.text == null) {
        toastStore.error(`${path} is not a text file, so it has no lines to add.`);
        return;
      }
      const lines = blob.text.split("\n");
      const endLine = Math.max(1, lines.at(-1) === "" ? lines.length - 1 : lines.length);
      const added = addToTray(repo, { checkout: repo, path, startLine: 1, endLine });
      if (!added.ok) toastStore.error(added.reason);
      else if (added.added) toastStore.info(`Added ${path} to the context tray (up to ${MAX_TRAY_ENTRIES}).`);
      else toastStore.info("That file is already in the context tray.");
    } finally {
      release();
    }
  }

  async function sendFileDiff(path: string) {
    const repo = hydratedRepo;
    if (!repo) return;
    try {
      // The diff tab's own model and wording; its chunk loads when first needed.
      const { buildChange, composeDiffForAgent, readFileChange } = await import("./files/EditorDiffPane.svelte");
      const change = await readFileChange(invoke, repo, path);
      if (hydratedRepo !== repo) return;
      const model = buildChange(change);
      const cut = [change.staged, change.unstaged].map((side) => side.truncation_reason).filter(Boolean).join("; ") || null;
      const composed = composeDiffForAgent({ path, checkoutName: displayName(repo), model, start: 0, end: model.lines.length, cut });
      if (!composed.text) {
        toastStore.info(`${path} has no uncommitted changes to send.`);
        return;
      }
      if (composed.omittedLines > 0) {
        toastStore.warning(`The diff is too long to send whole: ${composed.omittedLines} lines were left out, and the text says so.`);
      }
      await sendToAgentFromPage(composed.text, repo);
    } catch (err: unknown) {
      repoStore.setError(describeError(err, "repo"));
    }
  }

  /** The file itself, from its diff: kept, since the reader asked for it by name. */
  function openFileAt(path: string, line: number | null) {
    if (line !== null) requestReveal(path, line, null);
    if ($explorerLens.lens === "blame") setEditorLens("edit");
    pinFile(path);
  }

  /** From the file tree: a file's uncommitted changes as a tab of the active group. */
  function openChangesOf(path: string) {
    compactPane = null;
    arrange(withGroupTabs(editorGroups, editorGroups.activeId, (tabs) => openDiffTab(tabs, path)));
  }

  function openToSide(path: string) {
    compactPane = null;
    arrange(openFileToSide(editorGroups, path));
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
    const inFolder = isExplorerBrowseFolder(repo);
    if (inFolder && !isWritableBrowseFolder(repo)) {
      throw new Error("This folder is read-only. Choose Allow editing in the Explorer to save files in it.");
    }
    const repositoryChanged = () => {
      if (inFolder ? !isExplorerBrowseFolder(repo) : $repoStore.currentPath !== repo) {
        throw new Error(`${inFolder ? "Folder" : "Repository"} changed before save; the editor draft was kept`);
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
  async function overwriteDraft(path: string) {
    const doc = hydratedRepo ? getDocument(hydratedRepo, path) : undefined;
    const draft = doc?.draft;
    const conflict = documentConflict(doc);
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
  async function reloadFromDisk(path: string) {
    if (!(await requestDiscardDraft(path))) return;
    const repo = hydratedRepo;
    if (!repo) return;
    // The draft is gone and the editor must close on the disk version, which a
    // viewer kept mounted across an in-place reload would not do; dropping the
    // blob (`remount`) brings the placeholder back and remounts it.
    await loadDocument(repo, path, { force: true, remount: true });
  }

  /** A group that has `path` open: the active one if it does. */
  function holderOf(path: string): string {
    const holds = (group: { tabs: Tabs }) => group.tabs.tabs.some((tab) => editorTabKey(tab) === path);
    const active = activeEditorGroup(editorGroups);
    return holds(active) ? active.id : editorGroups.groups.find(holds)?.id ?? active.id;
  }

  async function requestDiscardDraft(path: string): Promise<boolean> {
    const repo = hydratedRepo;
    if (!repo) return false;
    const discarded = await confirmDiscardDrafts(holderOf(path), [path], false);
    if (discarded === null || !isCurrentViewer(repo)) return false;
    for (const draftPath of discarded) discardDraft(repo, draftPath);
    return true;
  }

  function openPathInDefaultApp(path: string) {
    const repo = $repoStore.currentPath;
    if (!repo || !path) return;
    // Rust validates containment and rebuilds the absolute path; a failure
    // surfaces rather than leaving a menu item that quietly does nothing.
    void openInDefaultApp(repo, path).catch((err) =>
      repoStore.setError(describeError(err, "repo")),
    );
  }

  async function openPathInPreferredEditor(path: string) {
    const repo = activeRoot;
    if (!repo || !path || isBrowseFolder) return;
    const revealed = $revealRequest;
    const line = revealIsFor(revealed, path) && revealed.line > 0
      ? revealed.line
      : undefined;
    try {
      await openInPreferredEditor(repo, path, { line });
    } catch (err) {
      reportEditorFailure(err);
    }
  }

  async function copyPath(path: string) {
    if (!(await copyText(path))) {
      repoStore.setError("Couldn't copy path to clipboard");
    }
  }

  /**
   * Open the current file under another lens.
   *
   * Both are sections now, so neither button leaves the subject behind:
   * Blame is a lens on this same file inside Code, and Diff is a lens on the
   * repository's history. Selecting the path first is what makes the switch
   * land on the file the user is looking at rather than the last one.
   */
  function inspectInDiff(path: string) {
    repoStore.selectFilePath(path);
    repoStore.setActiveTab("history", "diff");
  }

  /** The diff a jump-to-definition left, while this is still its repository. */
  const jumpOrigin = symbolNavigationStore.origin;
  const returnTo = $derived($jumpOrigin && $jumpOrigin.repoPath === $currentRepoPath ? $jumpOrigin : null);

  /** Back to the diff the jump was made from, at the place it was read. */
  function returnToDiff() {
    const from = symbolNavigationStore.goBack();
    if (!from) return;
    // The page first: the read can take a while, and a whole-commit read does
    // not bring the diff forward itself.
    repoStore.setActiveTab("history", "diff");
    void showPopoutSelection(repoStore, from.selection);
  }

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
   * Ask the Explorer to show a path. A nonce rather than the bare path,
   * because clicking the same crumb twice is a repeat request, not a no-op —
   * the tree may have been scrolled away in between.
   */
  function revealInExplorer(path: string) {
    if (!path) return;
    if (!paneLayout.explorerVisible) toggleSidePane("explorer");
    requestTreeReveal(path);
  }

  function toggleSidePane(pane: FileSidePane) {
    if (pane === "dashboard" && !$currentRepoPath) return;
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

  const groupActions: EditorGroupActions = {
    focus: focusGroup,
    activate: activateTab,
    pin: (groupId, key) => runTabAction(groupId, "pin", key),
    run: runTabAction,
    move: (fromId, key, groupId, index) => arrange(moveEditorTab(editorGroups, fromId, key, groupId, index)),
    revealDirectory: revealInExplorer,
    openLinkedFile: (path, line, column) => openLinkedFile(path, line, column),
    openFileAt,
    openInEditor: (path) => void openPathInPreferredEditor(path),
    openInDefaultApp: openPathInDefaultApp,
    inspectInDiff,
    toggleBlame: (groupId, wasActive) => {
      focusGroup(groupId);
      if (wasActive) toggleBlameLens();
      else setEditorLens("blame");
    },
    save: (path, newContent) => saveDraft(path, newContent),
    draftChange: handleDraftChange,
    requestDiscard: requestDiscardDraft,
    reloadFromDisk,
    overwrite: overwriteDraft,
  };

  function groupElement(id: string): HTMLElement | null {
    return fileViewRoot?.querySelector<HTMLElement>(`[data-editor-group="${id}"]`) ?? null;
  }

  /** Focuses the active group's shown tab. False when it has none open. */
  function focusShownTab(): boolean {
    const shown = groupElement(editorGroups.activeId)?.querySelector<HTMLElement>('[role="tab"][aria-selected="true"]');
    shown?.focus();
    return shown != null;
  }

  function focusNextGroup() {
    const { groups, activeId } = editorGroups;
    if (groups.length < 2) return;
    const next = groups[(groups.findIndex((group) => group.id === activeId) + 1) % groups.length];
    focusGroup(next.id);
    void tick().then(focusShownTab);
  }

  let dividerDrag = $state<{ index: number; startX: number; widths: number[] } | null>(null);

  function startDividerDrag(event: PointerEvent, index: number) {
    if (event.button !== 0) return;
    event.preventDefault();
    (event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
    dividerDrag = { index, startX: event.clientX, widths: groupLayout.widths.slice() };
  }

  function moveDivider(event: PointerEvent) {
    if (!dividerDrag) return;
    const { index, startX, widths } = dividerDrag;
    editorGroups = resizeEditorGroups(editorGroups, index, widths[index] + event.clientX - startX, widths, EDITOR_GROUP_MIN_WIDTH);
  }

  function endDividerDrag() {
    if (!dividerDrag) return;
    dividerDrag = null;
    persistTabs(hydratedRepo);
  }

  function setDivider(index: number, leftWidth: number) {
    editorGroups = resizeEditorGroups(editorGroups, index, leftWidth, groupLayout.widths, EDITOR_GROUP_MIN_WIDTH);
    persistTabs(hydratedRepo);
  }

  const DIVIDER_STEP = 24;

  function handleDividerKeydown(event: KeyboardEvent, index: number) {
    const { widths } = groupLayout;
    const pair = widths[index] + widths[index + 1];
    let left: number | null = null;
    if (event.key === "ArrowLeft") left = widths[index] - DIVIDER_STEP;
    else if (event.key === "ArrowRight") left = widths[index] + DIVIDER_STEP;
    else if (event.key === "Home") left = EDITOR_GROUP_MIN_WIDTH;
    else if (event.key === "End") left = pair - EDITOR_GROUP_MIN_WIDTH;
    if (left === null) return;
    event.preventDefault();
    setDivider(index, left);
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
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "b" && !e.shiftKey) {
      e.preventDefault();
      toggleSidePane("explorer");
    } else if ((e.metaKey || e.ctrlKey) && e.shiftKey && e.key.toLowerCase() === "d") {
      e.preventDefault();
      toggleSidePane("dashboard");
    } else if ((e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey && e.key === "\\" && activeTab) {
      // Not from the dock, whose shell reads Ctrl+\ as quit.
      if (e.target instanceof Element && e.target.closest("[data-terminal-dock]")) return;
      e.preventDefault();
      arrange(splitEditorGroup(editorGroups, editorGroups.activeId, editorTabKey(activeTab)));
    } else if (e.altKey && e.shiftKey && !e.metaKey && !e.ctrlKey && (e.code === "KeyT" || e.code === "KeyG")) {
      // By physical key: Option types another character on macOS.
      if (!isSurfaceShortcutEligible(fileViewRoot, e.target)) return;
      e.preventDefault();
      if (e.code === "KeyT") reopenClosed();
      else focusNextGroup();
    } else if (
      e.altKey && e.shiftKey && !e.metaKey && !e.ctrlKey &&
      (e.code === "KeyH" || e.code === "BracketLeft" || e.code === "BracketRight")
    ) {
      // The open file's history: show or hide it, and step to an older or newer version.
      if (!isSurfaceShortcutEligible(fileViewRoot, e.target)) return;
      const view = groupViews[editorGroups.activeId];
      if (e.code === "KeyH" ? view?.toggleHistory() : view?.stepHistory(e.code === "BracketLeft" ? 1 : -1)) e.preventDefault();
    } else if (!e.metaKey && !e.ctrlKey && !e.altKey && e.key.toLowerCase() === "o" && activeTabPath && !isBrowseFolder) {
      if (isSurfaceShortcutEligible(fileViewRoot, e.target)) {
        e.preventDefault();
        void openPathInPreferredEditor(activeTabPath);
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
        editorGroups = singleEditorGroup();
        closedTabs = [];
      });
      loadKeys.clear();
      return;
    }
    const browsingNow = isExplorerBrowseFolder(repo);
    if (browsingNow && untrack(() => $explorerLens.lens === "blame")) {
      setEditorLens("edit");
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
      const disk = loadPersistedEditorGroups(repo);
      if (disk) {
        cached = {
          groups: disk,
          closed: [],
          explorerOpen: true,
          preferredSidePane: "explorer",
        };
        tabCache.set(repo, cached);
      }
    }
    untrack(() => {
      compactPane = null;
      if (cached) {
        editorGroups = cached.groups;
        closedTabs = cached.closed;
        explorerOpen = cached.explorerOpen;
        preferredSidePane = cached.preferredSidePane ?? "explorer";
      } else {
        editorGroups = singleEditorGroup();
        closedTabs = [];
        explorerOpen = true;
        preferredSidePane = "explorer";
      }
      // Tabs restored from storage are open before any mutation announces them.
      claimOpenFiles(repo);
      // Leaving a read-only browse folder restores the repository's own active tab
      // so a browse-only file name does not try to load inside the Git repository.
      if (prevWasBrowse && !browsingNow) {
        syncSelectedFilePath();
      }
    });
    loadKeys.clear();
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
      if (!activeEditorGroup(editorGroups).tabs.tabs.some((tab) => editorTabKey(tab) === storeSelected)) {
        setActiveTabs((tabs) => openPreview(tabs, storeSelected, isDirtyHere));
        persistTabs(hydratedRepo);
      } else {
        setActiveTabs((tabs) => activateEditorTab(tabs, storeSelected));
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

  // Each shown file is held under its group's name, so the store keeps its
  // text loaded and drops it once no host shows it.
  const holds = createDocumentHolds();
  const shownFiles = $derived(
    visibleGroups.flatMap((group) => {
      const path = shownFilePath(group);
      return path ? [{ groupId: group.id, path }] : [];
    }),
  );
  $effect(() => {
    const repo = activeRoot;
    const shown = shownFiles;
    // While a repository switch is being hydrated the tabs are still the last one's.
    untrack(() => holds.sync(repo === hydratedRepo ? repo : null, shown));
  });
  $effect(() => () => holds.sync(null, []));

  // A tab that owns unsaved work is kept: the draft may have been typed in a
  // terminal split, which this page's own handlers never see.
  $effect(() => {
    const docs = $openDocuments;
    const repo = activeRoot;
    const current = editorGroups;
    if (!repo) return;
    untrack(() => {
      let next = current;
      for (const group of current.groups) {
        for (const tab of group.tabs.tabs) {
          if (!tab.preview || !documentIn(docs, repo, tab.path)?.draft) continue;
          next = withGroupTabs(next, group.id, (tabs) => pinEditorTab(tabs, tab.path));
        }
      }
      if (next === current) return;
      editorGroups = next;
      persistTabs(hydratedRepo);
    });
  });

  $effect(() => {
    const ids = editorGroups.groups.map((group) => group.id);
    untrack(() => keepHistoryPanels(ids));
  });

  /** What each shown file was last read for; a file off screen is forgotten and read again when it returns. */
  const loadKeys = new Map<string, string>();
  $effect(() => {
    const repo = activeRoot;
    const paths = new Set(shownFiles.map((entry) => entry.path));
    // A checkout or pull can replace a file whose status stays clean.
    const head = isBrowseFolder ? "" : $currentHeadTip;
    const codes = statusByPath;
    const editable = !isBrowseFolder || browseFolderWritable;
    for (const path of [...loadKeys.keys()]) if (!paths.has(path)) loadKeys.delete(path);
    if (!repo) return;
    for (const path of paths) {
      // Allowing edits in a browsed folder reads its files again, with the version a save is judged against.
      const key = `${repo}\u0000${editable}\u0000${codes.get(path)?.status_code ?? ""}\u0000${head}`;
      if (loadKeys.get(path) === key) continue;
      loadKeys.set(path, key);
      // Forced: an open file is read again on every activation, status change
      // and HEAD move, kept on screen meanwhile. Held above, so the store keeps
      // it. Two groups showing one file share this one read.
      untrack(() => void loadDocument(repo, path, { force: true }));
    }
  });

  /**
   * An open diff is read again when the repository's status or HEAD moves, and
   * when its file is saved or reread as something else in another tab.
   */
  const diffedBase = $derived(
    visibleGroups
      .map((group) => activeEditorTab(group.tabs))
      .map((tab) => (tab?.kind === "diff" ? documentIn($openDocuments, activeRoot, tab.path)?.blob?.disk_base ?? "" : ""))
      .join("\u0000"),
  );
  const diffRevision = $derived({ statuses: $statuses, head: $currentHeadTip, base: diffedBase });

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
      // Find and Go to line act on the active group, not on the first one.
      const searchRoot = groupElement(editorGroups.activeId) ?? fileViewRoot;
      if (isCommitSearchChord(e)) {
        if (triggerFileSearch(searchRoot, "find", extractSelectionSeed(null, searchRoot))) {
          e.preventDefault();
        }
        return;
      }
      if ((e.metaKey || e.ctrlKey) && !e.altKey && !e.shiftKey && e.key.toLowerCase() === "g") {
        if (triggerFileSearch(searchRoot, "line")) {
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
  {#snippet explorerToggle()}
    <button
      type="button"
      bind:this={explorerToggleEl}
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
  {/snippet}

  {#snippet livePulseButton()}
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
  {/snippet}

  {#snippet explorerTree()}
    <ExplorerRail
      selectedFile={activeTabPath}
      revealRequest={$treeRevealRequest}
      onSelectFile={(path, line, col) => openLinkedFile(path, line ?? null, col ?? null)}
      onPinFile={(path) => pinFile(path)}
      onOpenChanges={isBrowseFolder ? undefined : openChangesOf}
      onOpenToSide={openToSide}
      onOpenRepo={openOtherRepo}
      supportsBrowseFolder={true}
    />
  {/snippet}

  {#if !paneLayout.editorVisible}
    <!-- With a side pane filling the page there is no tab strip to carry the
         toggles. This bar sits on the page's ground like the strip does: no
         band fill and no edge line. -->
    <div class="flex h-9 shrink-0 items-center gap-1.5 px-1.5" data-file-view-bar>
      {@render explorerToggle()}
      <span class="flex-1"></span>
      {#if $currentRepoPath}{@render livePulseButton()}{/if}
    </div>
  {/if}

  {#if returnTo}
    <div class="flex items-center gap-2 px-2.5 py-1 shrink-0 text-xs text-textMuted">
      <button
        type="button"
        onclick={returnToDiff}
        class="gp-btn flex items-center gap-1 shrink-0"
        data-size="sm"
        data-testid="file-return-to-diff"
        title="Back to where you were reading the diff of {returnTo.filePath}"
      >
        <ArrowLeft size={12} />
        <span>Back to diff</span>
      </button>
      <span class="min-w-0 flex-1 truncate">
        Jumped to <span class="font-mono">{returnTo.symbolName}</span> from
        <span class="font-mono" title={returnTo.filePath}>{returnTo.filePath}</span>
      </span>
      <button
        type="button"
        onclick={() => symbolNavigationStore.forget()}
        class="gp-icon-btn shrink-0 text-textMuted hover:text-textPrimary"
        data-size="sm"
        aria-label="Dismiss the way back to the diff"
        title="Dismiss"
      >
        <X size={11} />
      </button>
    </div>
  {/if}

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
      <!-- The editor area: one group, or up to three side by side. The page's
           two column toggles ride at its outer ends. -->
      <div class="relative flex h-full min-w-0 flex-1 overflow-hidden" bind:clientWidth={editorAreaWidth} data-editor-area={groupLayout.mode}>
        {#each visibleGroups as group, index (group.id)}
          {@const isLast = index === visibleGroups.length - 1}
          <div
            class="relative flex h-full min-w-0 {index > 0 ? 'bg-surface pl-1' : ''}"
            style={groupLayout.mode === "split" ? `flex: ${group.size} 1 ${group.size * 100}%; min-width: ${EDITOR_GROUP_MIN_WIDTH}px` : "flex: 1 1 0"}
          >
            <EditorGroup
              bind:this={groupViews[group.id]}
              {group}
              groups={editorGroups}
              repoPath={activeRoot}
              {isBrowseFolder}
              {statusByPath}
              {diffRevision}
              canReopen={closedTabs.length > 0}
              hiddenGroups={editorGroups.groups.length - visibleGroups.length}
              actions={groupActions}
              leading={index === 0 ? explorerToggle : undefined}
              trailing={isLast && $currentRepoPath ? livePulseButton : undefined}
            />
            {#if !isLast}
              <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
              <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
              <!-- Justified: the WAI-ARIA window-splitter pattern, as on the file tree's column. -->
              <div
                role="separator"
                aria-orientation="vertical"
                aria-label="Resize editor groups {index + 1} and {index + 2}"
                tabindex="0"
                aria-valuemin={EDITOR_GROUP_MIN_WIDTH}
                aria-valuemax={Math.round(groupLayout.widths[index] + groupLayout.widths[index + 1] - EDITOR_GROUP_MIN_WIDTH)}
                aria-valuenow={Math.round(groupLayout.widths[index])}
                title="Drag to resize · double-click to even out · ←/→ to nudge"
                data-editor-divider={index}
                style:z-index={LAYERS.STICKY}
                class="absolute inset-y-0 right-0 w-1.5 cursor-col-resize touch-none hover:bg-accent/40 focus-visible:bg-accent/50 focus-visible:outline-hidden {dividerDrag?.index === index ? 'bg-accent/50' : ''}"
                onpointerdown={(e) => startDividerDrag(e, index)}
                onpointermove={moveDivider}
                onpointerup={endDividerDrag}
                onpointercancel={endDividerDrag}
                onkeydown={(e) => handleDividerKeydown(e, index)}
                ondblclick={() => setDivider(index, (groupLayout.widths[index] + groupLayout.widths[index + 1]) / 2)}
              ></div>
            {/if}
          </div>
        {/each}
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
