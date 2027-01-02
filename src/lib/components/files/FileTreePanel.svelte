<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { tick, untrack, type Snippet } from "svelte";
  import { densityStore } from "../../stores/densityStore";
  import { rowHeight } from "../../ui/density";
  import { currentRepoPath, repoStore, type FileStatus, type IndexFlagAction } from "../../stores/repoStore";
  import { currentHeadTip } from "../../stores/headTip";
  import { listFolderFiles, listRepoFiles, peekRepoListing } from "../../files/repoListing";
  import AlertCircle from "@lucide/svelte/icons/alert-circle";
  import ArrowLeft from "@lucide/svelte/icons/arrow-left";
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import CornerDownLeft from "@lucide/svelte/icons/corner-down-left";
  import Folder from "@lucide/svelte/icons/folder";
  import FolderGit2 from "@lucide/svelte/icons/folder-git-2";
  import FolderOpen from "@lucide/svelte/icons/folder-open";
  import Search from "@lucide/svelte/icons/search";
  import FilePlus from "@lucide/svelte/icons/file-plus";
  import FolderPlus from "@lucide/svelte/icons/folder-plus";
  import Copy from "@lucide/svelte/icons/copy";
  import ExternalLink from "@lucide/svelte/icons/external-link";
  import GitCommit from "@lucide/svelte/icons/git-commit";
  import Layers from "@lucide/svelte/icons/layers";
  import FileCode from "@lucide/svelte/icons/file-code";
  import Eye from "@lucide/svelte/icons/eye";
  import EyeOff from "@lucide/svelte/icons/eye-off";
  import Lock from "@lucide/svelte/icons/lock";
  import Columns from "@lucide/svelte/icons/columns";
  import SquareTerminal from "@lucide/svelte/icons/square-terminal";
  import MoreVertical from "@lucide/svelte/icons/more-vertical";
  import Check from "@lucide/svelte/icons/check";
  import Undo2 from "@lucide/svelte/icons/undo-2";
  import FoldVertical from "@lucide/svelte/icons/fold-vertical";
  import SlidersHorizontal from "@lucide/svelte/icons/sliders-horizontal";
  import X from "@lucide/svelte/icons/x";
  import Bot from "@lucide/svelte/icons/bot";
  import FileDiff from "@lucide/svelte/icons/file-diff";
  import ListPlus from "@lucide/svelte/icons/list-plus";
  import Send from "@lucide/svelte/icons/send";
  import PencilLine from "@lucide/svelte/icons/pencil-line";
  import Trash2 from "@lucide/svelte/icons/trash-2";
  import TextSearch from "@lucide/svelte/icons/text-search";
  import SquareArrowOutUpRight from "@lucide/svelte/icons/square-arrow-out-up-right";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { debounce } from "../../async/debounce";
  import { formatError } from "../../ui/formatError";
  import { describeError } from "../../ui/copy/describeFailure";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import { highlightMatches } from "../../branches/groupBranches";
  import {
    ancestorsOf,
    buildFileTree,
    flattenFileTree,
    parentDirectoryRowIndex,
    type FileRow,
  } from "../../files/fileTree";
  import {
    classifyExplorerPathInput,
    filterPathsByFileQuery,
    parseFileQuery,
  } from "../../files/fileQuery";
  import {
    clearExplorerBrowseFolder,
    explorerBrowseFolder,
    resolvePathTarget,
    setExplorerBrowseFolder,
    syncBrowseFolderWithRepo,
    allowBrowseFolderEdits,
    type ResolvedPathTarget,
  } from "../../files/explorerFolder";
  import { displayName, isCaseInsensitiveFs, sameRepo } from "../../repos/paths";
  import { requestPin } from "../../files/pinRequests";
  import { requestReveal, requestTreeReveal, REVEAL_TTL_MS } from "../../files/revealRequests";
  import { consumeSearchFocus, explorerLens, showExplorerRail, type ExplorerRail } from "../../files/explorerLens";
  import {
    CONTENTS_TOGGLE_LABEL,
    contentsToggleTitle,
    fieldEscape,
    searchFieldLabel,
    toggledSearchMode,
  } from "../../files/explorerSearchField";
  import {
    classifyFileChange,
    hasUnstagedChanges,
    isUntrackedStatusCode,
    dirtyAncestorCounts,
    mergeListedAndStatusPaths,
    statusBadgeClass,
    statusBadgeLabel,
    statusMatchesScope,
    statusPathKey,
    summarizeStatuses,
    understatedChurnTitle,
  } from "../../files/fileStatus";
  import { copyText } from "../../desktop/clipboard";
  import { openInDefaultApp, revealInFileManager } from "../../desktop/openInShell";
  import { openInPreferredEditor, reportEditorFailure } from "../../desktop/openInEditor";
  import { askConfirm, askText } from "../../stores/modalStore";
  import { invoke } from "../../ipc/invoke";
  import { reportFailure } from "../../stores/mutationOutcome";
  import { runBatchDiscard, runFileDiscard } from "../../files/discardFlow";
  import { toastStore } from "../../stores/toastStore";
  import type { MutationTarget } from "../../repos/storeTypes";
  import { describeDelete, isAtOrUnder, remapPath } from "../../files/fileOps";
  import { isHtmlFile, requestHtmlViewMode, type HtmlViewMode } from "../../files/htmlPreview";
  import { isSvgFile, requestSvgViewMode, type SvgViewMode } from "../../files/svgPreview";
  import { consumeReveal } from "../../files/revealRequests";
  import { newPathProblem, readFileWriteError, withAncestors } from "../../files/fileWrite";
  import Skeleton from "../Skeleton.svelte";
  import { portal } from "../../dom/portal";
  import { LAYERS } from "../../ui/layers";
  import { popover, restoreFocusTo, popoverExit } from "../../ui/popover";
  import { focusAdjacentToMenuOpener } from "../../ui/focusTrap";
  import VirtualList from "../VirtualList.svelte";
  import ScrollCue from "../ScrollCue.svelte";
  import EmptyState from "../EmptyState.svelte";
  import LanguageLogo from "../LanguageLogo.svelte";
  import { terminalDropZones } from "../../terminal/dropZoneRegistry";
  import { startFileDrag } from "../../files/fileDrag";
  import { openFileInCode } from "../../files/openInCode";
  import { openFileInDock } from "../../files/openInDock";
  import { publishPathMove } from "../../files/pathMoves";
  import {
    addFilesToTray,
    agentFileActivity,
    describeTray,
    editsIn,
    editTitle,
    MAX_EDITED_FILES,
    rangeKeys,
    sendRowsToAgent,
  } from "../../files/agentFileActivity";

  let {
    repoPath = null,
    onSelectFile,
    onPinFile,
    onOpenChanges,
    onOpenToSide,
    onOpenRepo,
    supportsBrowseFolder = false,
    selectedFile = null,
    revealRequest = null,
    contentQuery = $bindable(""),
    onContentSubmit,
    contents,
    headerActions,
    toolbarRow,
  }: {
    /** Optional checkout path override (e.g. a hosted worktree's `TerminalFilePane`). */
    repoPath?: string | null;
    /**
     * Opens a file in the host. A line typed after the path (`src/a.rs:40`)
     * comes with it: the host knows which of its viewers will show the file,
     * and a request left in the shared slot would land in whichever asked first.
     */
    onSelectFile?: (path: string, line?: number | null, column?: number | null) => void;
    onPinFile?: (path: string) => void;
    /** Shows a changed file's diff in the host; without it the menu has no "Open changes". */
    onOpenChanges?: (path: string) => void;
    /** Opens a file beside the current one; without it the menu has no "Open to the side". */
    onOpenToSide?: (path: string) => void;
    /** Optional callback for switching to another Git repository (e.g. pasted external repo path). */
    onOpenRepo?: (repoRoot: string, relativePath: string | null) => Promise<void> | void;
    /** True when the host opens files from `$explorerBrowseFolder` itself (e.g. FileViewer / SidebarExplorerPane). */
    supportsBrowseFolder?: boolean;
    selectedFile?: string | null;
    /**
     * A directory the surrounding view wants brought into view — the file
     * breadcrumb's folder crumbs raise these. Carries a nonce because asking
     * twice for the same folder is a real second request, and comparing paths
     * alone would swallow it.
     */
    revealRequest?: { path: string; nonce: number; at?: number } | null;
    /** What the field holds in Contents mode; the host's content search reads it. */
    contentQuery?: string;
    /** Enter in the field while in Contents mode. */
    onContentSubmit?: () => void;
    /** The content-search results, shown in place of the tree in Contents mode. */
    contents?: Snippet;
    /** The host's own buttons (open page, move, close), after the tree's at the end of the title row. */
    headerActions?: Snippet;
    /** A host row (the shared "Open in" control) drawn on its own line above the filter. */
    toolbarRow?: Snippet;
  } = $props();

  const EMPTY_STATUSES: readonly FileStatus[] = [];
  const baseRepoPath = $derived(repoPath ?? $currentRepoPath);
  const isOverrideRepo = $derived(Boolean(repoPath && repoPath !== $currentRepoPath));
  const activeBrowseFolder = $derived(!isOverrideRepo ? $explorerBrowseFolder : null);
  const isBrowseFolder = $derived(activeBrowseFolder !== null);
  const effectiveRepoPath = $derived(activeBrowseFolder?.folderPath ?? baseRepoPath);

  let ROW_HEIGHT = $derived(rowHeight("fileTree", $densityStore));
  const OVERSCAN = 12;
  /**
   * Row height tracks the app-wide density switch instead of a private
   * constant. The setting already governed the graph; the explorer was simply
   * not listening, so "compact" left the densest list in the window alone.
   */
  /** Left gutter before depth 0, and the width of one nesting level. */
  const INDENT_BASE = 6;
  const INDENT_STEP = 14;

  type StatusFilter = "all" | "modified" | "staged" | "untracked" | "conflicted";
  type SortOrder = "name-asc" | "name-desc" | "status" | "churn";

  // Replaced wholesale by each listing, never edited in place — a deep proxy
  // over tens of thousands of paths would buy nothing.
  let files = $state.raw<readonly string[]>([]);
  let isLoading = $state(false);
  let errorMsg = $state<string | null>(null);
  /**
   * A listing of the current repository has succeeded. Until then the tree has
   * nothing to show and says so with a skeleton or an error; afterwards a
   * re-list (an agent writing files, a commit) refreshes in place, and a failed
   * one keeps the last rows under a banner that labels them stale.
   */
  let hasLoaded = $state(false);
  /** The repository `files` was listed for, so a switch never shows its rows. */
  let listedRepo: string | null = null;
  let inflight: AsyncGuard | null = null;

  let query = $state("");
  let debouncedQuery = $state("");
  let statusFilter = $state<StatusFilter>("all");
  let sortOrder = $state<SortOrder>("name-asc");
  let selectedExt = $state<string | null>(null);
  let filtersPinned = $state(false);
  let queryFocused = $state(false);

  let collapsed = $state<Record<string, boolean>>({});
  let selectedIndex = $state<number>(-1);
  let locatePath = $state<string | null>(null);

  /**
   * Rows picked together with Ctrl/Cmd click, Shift click or Shift+arrows, by
   * row key. Separate from the open file and from the cursor (`selectedIndex`),
   * so picking opens nothing and a plain click still previews. Empty almost
   * always, and nothing below walks the rows while it is.
   */
  let picked = $state.raw<ReadonlySet<string>>(new Set());
  let pickAnchor: string | null = null;

  let contextMenuRow = $state<FileRow | null>(null);
  let menuAnchor = $state<{ x: number; y: number } | null>(null);
  let menuEl: HTMLDivElement | undefined = $state();
  let explorerChrome: HTMLDivElement | undefined = $state();
  let contextMenuOpener: HTMLElement | null = null;

  let containerEl: HTMLDivElement | undefined = $state();
  let scrollTop = $state(0);

  // One field, two modes: by default it narrows the tree by name (the rail is
  // "files"); the contents toggle inside it searches inside files (the rail is
  // "search").
  const mode = $derived($explorerLens.rail);
  const contentMode = $derived(mode === "search");
  const fieldLabel = $derived(searchFieldLabel(mode));
  const fieldValue = $derived(contentMode ? contentQuery : query);
  let fieldEl: HTMLInputElement | undefined = $state();

  function clearNames() {
    query = "";
    applyQuery.cancel();
    debouncedQuery = "";
  }

  function handleFieldInput(e: Event & { currentTarget: HTMLInputElement }) {
    const value = e.currentTarget.value;
    if (contentMode) {
      contentQuery = value;
    } else {
      query = value;
      applyQuery(value);
    }
  }

  function clearField() {
    if (contentMode) contentQuery = "";
    else clearNames();
    fieldEl?.focus();
  }

  function selectMode(next: ExplorerRail) {
    if (next === "search" && isBrowseFolder) return;
    showExplorerRail(next);
    void tick().then(() => fieldEl?.focus());
  }

  $effect(() => {
    const repo = $currentRepoPath;
    untrack(() => {
      pathOpenGuard?.cancel();
      pathOpenGuard = null;
      pathOpening = false;
      syncBrowseFolderWithRepo(repo);
    });
  });

  $effect(() => {
    if (isBrowseFolder && contentMode) {
      showExplorerRail("files");
    }
  });

  function handleFieldKeydown(e: KeyboardEvent) {
    if (contentMode) {
      if (e.key === "Enter") {
        e.preventDefault();
        onContentSubmit?.();
        return;
      }
      if (e.key === "Escape") {
        const action = fieldEscape(mode, contentQuery);
        if (action === "none") return;
        e.preventDefault();
        if (action === "clear") contentQuery = "";
        else selectMode("files");
        return;
      }
      // The tree is hidden in Contents mode: its arrow keys would move a
      // selection nobody can see, and the field's own caret keys stay put.
      return;
    }
    if (e.key === "Enter") {
      e.preventDefault();
      submitNameSearch();
      return;
    }
    handleKeydown(e);
  }

  // The field takes focus when someone asked to search — the palette — and
  // never merely because Explorer mounted in Contents mode, which would pull
  // focus out of the editor. `tick` first: the request can arrive before the
  // column is on screen.
  $effect(() => {
    if (!$explorerLens.searchFocusPending || !fieldEl) return;
    untrack(() => {
      if (!consumeSearchFocus()) return;
      void tick().then(() => fieldEl?.focus());
    });
  });

  const applyQuery = debounce((value: string) => {
    debouncedQuery = value;
    selectedIndex = -1;
  }, 120);

  // The store publishes a fresh object on every change, but keeps the
  // `statuses` array itself until the statuses change. A derived that returns
  // the same array does not notify, so everything below recomputes on a status
  // change and not on a file click, a loading flag or a background tab.
  const statuses = $derived($repoStore.statuses);
  const effectiveStatuses = $derived(isOverrideRepo || isBrowseFolder ? EMPTY_STATUSES : statuses);

  let statusMap = $derived.by(() => {
    const map = new Map<string, FileStatus>();
    for (const status of effectiveStatuses) {
      map.set(status.path, status);
    }
    return map;
  });

  let statusCounts = $derived.by(() => {
    const summary = summarizeStatuses(effectiveStatuses);
    return {
      modified: summary.unstaged,
      staged: summary.staged,
      untracked: summary.untracked,
      conflicted: summary.conflicted,
    };
  });

  let dirtyDirs = $derived.by(() => dirtyAncestorCounts(effectiveStatuses.map((s) => s.path)));

  const pathIntent = $derived(contentMode ? null : classifyExplorerPathInput(query, effectiveRepoPath));
  const externalPathIntent = $derived(pathIntent?.kind === "external" ? pathIntent : null);
  let parsedQuery = $derived.by(() => parseFileQuery(debouncedQuery, effectiveRepoPath));

  let pathProbe = $state<{
    rawPath: string;
    status: "loading" | "resolved" | "error";
    target: ResolvedPathTarget | null;
    error: string | null;
  } | null>(null);
  let pathProbeGuard: AsyncGuard | null = null;
  let pathOpenGuard: AsyncGuard | null = null;
  let pathOpening = $state(false);
  let pathActionError = $state<string | null>(null);

  let allowingEdits = $state(false);
  let allowEditsError = $state<string | null>(null);

  async function allowFolderEdits() {
    const folder = activeBrowseFolder?.folderPath;
    allowingEdits = true;
    allowEditsError = null;
    try {
      await allowBrowseFolderEdits();
    } catch (err: unknown) {
      if (activeBrowseFolder?.folderPath === folder) allowEditsError = formatError(err);
    } finally {
      allowingEdits = false;
    }
  }

  function exitBrowseFolder() {
    allowEditsError = null;
    pathOpenGuard?.cancel();
    pathOpenGuard = null;
    pathOpening = false;
    inflight?.cancel();
    clearExplorerBrowseFolder();
  }

  $effect(() => {
    const intent = externalPathIntent;
    const base = effectiveRepoPath;
    pathProbeGuard?.cancel();
    pathProbeGuard = null;
    if (!intent) {
      untrack(() => {
        pathProbe = null;
        pathActionError = null;
      });
      return;
    }
    const guard = createAsyncGuard();
    pathProbeGuard = guard;
    const raw = intent.rawPath;
    untrack(() => {
      pathActionError = null;
      pathProbe = { rawPath: raw, status: "loading", target: null, error: null };
    });
    const timer = window.setTimeout(() => {
      void resolvePathTarget(raw, base).then(
        (target) => {
          if (!guard.isLive()) return;
          pathProbe = { rawPath: raw, status: "resolved", target, error: null };
        },
        (err: unknown) => {
          if (!guard.isLive()) return;
          pathProbe = { rawPath: raw, status: "error", target: null, error: formatError(err) };
        },
      );
    }, 160);
    return () => {
      window.clearTimeout(timer);
      guard.cancel();
    };
  });

  const externalTarget = $derived(
    externalPathIntent && pathProbe?.rawPath === externalPathIntent.rawPath ? pathProbe : null,
  );
  const pathOpts = { caseInsensitive: isCaseInsensitiveFs() };

  function openDirectoryInTree(dirPath: string) {
    const clean = dirPath.replace(/^\/+|\/+$/g, "");
    if (!clean) return;
    const next = { ...collapsed };
    for (const dir of [...ancestorsOf(clean), clean]) next[dir] = false;
    collapsed = next;
    locatePath = clean;
  }

  async function openFolderBrowse(
    folderPath: string,
    fileName: string | null,
    line: number | null,
    column: number | null,
    guard: AsyncGuard,
    originRepo: string | null,
  ) {
    if (!isOverrideRepo) inflight?.cancel();
    const listing = await listFolderFiles(folderPath);
    if (!guard.isLive() || $currentRepoPath !== originRepo) return;
    if (!isOverrideRepo) {
      files = listing.files;
      listedRepo = listing.folderPath;
      hasLoaded = true;
      errorMsg = null;
    }
    // Clear any stale Git-repo file selection unconditionally before entering
    // browse mode so FileViewer never loads the old repo's file or treats a
    // same-basename target file (e.g. README.md) as an unchanged selection.
    repoStore.selectFilePath(null);
    setExplorerBrowseFolder({
      folderPath: listing.folderPath,
      sourceRepoPath: originRepo,
      truncated: listing.truncated,
    });
    clearNames();
    await tick();
    if (!guard.isLive() || $currentRepoPath !== originRepo) return;
    if (!supportsBrowseFolder || isOverrideRepo) {
      if (fileName) {
        if (line !== null) requestReveal(fileName, line, column);
        repoStore.selectFilePath(fileName);
      }
      repoStore.setActiveTab("code", "explorer");
      return;
    }
    if (fileName) chooseFile(fileName, line, column);
  }

  async function openGitRepoTarget(
    repoRoot: string,
    relativePath: string | null,
    isDir: boolean,
    line: number | null,
    column: number | null,
    guard: AsyncGuard,
  ) {
    clearExplorerBrowseFolder();
    clearNames();
    if (!isDir && relativePath && line !== null) {
      requestReveal(relativePath, line, column);
    }
    if (typeof onOpenRepo === "function") {
      await onOpenRepo(repoRoot, isDir ? null : relativePath);
      if (guard.isLive() && isDir && relativePath) {
        requestTreeReveal(relativePath);
      }
      return;
    }
    const opened = await repoStore.openRepo(repoRoot);
    if (!opened || !guard.isLive()) return;
    if (!isDir && relativePath) {
      repoStore.selectFilePath(relativePath);
      repoStore.setActiveTab("code", "explorer");
    } else if (isDir && relativePath) {
      requestTreeReveal(relativePath);
      repoStore.setActiveTab("code", "explorer");
    }
  }

  async function submitExternalPath(overrideFolder?: string | null) {
    const intent = externalPathIntent;
    if (!intent && !overrideFolder) return;
    pathOpenGuard?.cancel();
    const guard = createAsyncGuard();
    pathOpenGuard = guard;
    const originRepo = $currentRepoPath;
    pathOpening = true;
    pathActionError = null;
    try {
      if (overrideFolder) {
        await openFolderBrowse(overrideFolder, null, null, null, guard, originRepo);
        return;
      }
      if (!intent) return;
      const target =
        pathProbe?.rawPath === intent.rawPath &&
        pathProbe.status === "resolved" &&
        pathProbe.target
          ? pathProbe.target
          : await resolvePathTarget(intent.rawPath, effectiveRepoPath);
      if (!guard.isLive() || $currentRepoPath !== originRepo) return;
      pathProbe = { rawPath: intent.rawPath, status: "resolved", target, error: null };

      if (!target.exists) {
        pathActionError = "Path not found";
        return;
      }

      if (target.gitRoot) {
        const inBaseRepo =
          baseRepoPath !== null &&
          sameRepo(target.gitRoot, baseRepoPath, pathOpts);
        if (inBaseRepo) {
          if (isBrowseFolder) clearExplorerBrowseFolder();
          clearNames();
          await tick();
          if (!guard.isLive() || $currentRepoPath !== originRepo) return;
          if (target.targetKind === "file" && target.relativeToGitRoot) {
            chooseFile(target.relativeToGitRoot, intent.line, intent.column);
          } else if (target.targetKind === "directory" && target.relativeToGitRoot) {
            openDirectoryInTree(target.relativeToGitRoot);
          }
          return;
        }
        await openGitRepoTarget(
          target.gitRoot,
          target.relativeToGitRoot,
          target.targetKind === "directory",
          intent.line,
          intent.column,
          guard,
        );
        return;
      }

      if (!target.folderPath) {
        pathActionError = "This path cannot be opened as a folder.";
        return;
      }
      await openFolderBrowse(
        target.folderPath,
        target.targetKind === "file" ? target.fileName : null,
        intent.line,
        intent.column,
        guard,
        originRepo,
      );
    } catch (err: unknown) {
      if (guard.isLive()) {
        pathActionError = formatError(err);
      }
    } finally {
      if (pathOpenGuard === guard) {
        pathOpenGuard = null;
        pathOpening = false;
      }
    }
  }

  function findExactListedFile(relativePath: string): string | null {
    if (!relativePath) return null;
    if (listedPaths.includes(relativePath)) return relativePath;
    if (pathOpts.caseInsensitive) {
      const lower = relativePath.toLowerCase();
      return listedPaths.find((candidate) => candidate.toLowerCase() === lower) ?? null;
    }
    return null;
  }

  function findExactListedDir(relativePath: string): string | null {
    const clean = relativePath.replace(/^\/+|\/+$/g, "");
    if (!clean) return null;
    const prefix = `${clean}/`;
    const match = listedPaths.find((candidate) =>
      pathOpts.caseInsensitive
        ? candidate.toLowerCase().startsWith(prefix.toLowerCase())
        : candidate.startsWith(prefix),
    );
    if (!match) return null;
    return match.slice(0, clean.length);
  }

  function submitNameSearch() {
    if (externalPathIntent) {
      void submitExternalPath();
      return;
    }
    if (query !== debouncedQuery) {
      applyQuery.cancel();
      debouncedQuery = query;
    }
    if (pathIntent?.kind === "in-root" && pathIntent.relativePath !== null) {
      if (pathIntent.relativePath === "") {
        clearNames();
        selectedIndex = -1;
        scrollTop = 0;
        if (containerEl) containerEl.scrollTop = 0;
        return;
      }
      const exactFile = findExactListedFile(pathIntent.relativePath);
      if (exactFile) {
        // Read first: `pathIntent` follows the field, which is cleared next.
        const { line, column } = pathIntent;
        clearNames();
        chooseFile(exactFile, line, column);
        return;
      }
      const exactDir = findExactListedDir(pathIntent.relativePath);
      if (exactDir) {
        clearNames();
        openDirectoryInTree(exactDir);
        return;
      }
    }
    if (selectedIndex >= 0 && selectedIndex < rows.length) {
      rowAction(rows[selectedIndex]);
      return;
    }
    const immediateQuery = parseFileQuery(query, effectiveRepoPath);
    const immediateMatches = filterPathsByFileQuery(listedPaths, immediateQuery).paths;
    if (immediateMatches.length === 1) {
      chooseFile(immediateMatches[0], pathIntent?.line ?? null, pathIntent?.column ?? null);
      return;
    }
    if (rows.length === 1) {
      rowAction(rows[0]);
    }
  }

  // Available extensions in current repo for quick filter chips
  let availableExts = $derived.by(() => {
    const counts = new Map<string, number>();
    for (const file of files) {
      const dot = file.lastIndexOf(".");
      if (dot > 0 && dot < file.length - 1) {
        const ext = file.slice(dot).toLowerCase();
        counts.set(ext, (counts.get(ext) || 0) + 1);
      }
    }
    return Array.from(counts.entries())
      .filter(([_, count]) => count >= 2)
      .sort((a, b) => b[1] - a[1])
      .slice(0, 8)
      .map(([ext]) => ext);
  });

  /**
   * `force` is for a caller that knows the tree changed behind the store's
   * back (this panel's own create, move and delete) or is retrying a failure.
   * Everything else lets the shared listing decide whether it is still current.
   */
  async function loadFiles(repo: string, force = false, folderMode = false) {
    inflight?.cancel();
    const guard = createAsyncGuard();
    inflight = guard;
    const held = force || folderMode ? null : peekRepoListing(repo);
    if (held) {
      // Re-entering the view with nothing changed: no call, and no blank frame.
      files = held;
      listedRepo = repo;
      hasLoaded = true;
      errorMsg = null;
      isLoading = false;
      return;
    }
    if (repo !== listedRepo) {
      files = [];
      hasLoaded = false;
    }
    isLoading = true;
    errorMsg = null;
    try {
      if (folderMode) {
        const listing = await listFolderFiles(repo);
        if (!guard.isLive()) return;
        files = listing.files;
        listedRepo = listing.folderPath;
        hasLoaded = true;
        if (
          activeBrowseFolder &&
          (activeBrowseFolder.folderPath !== listing.folderPath ||
            activeBrowseFolder.truncated !== listing.truncated)
        ) {
          setExplorerBrowseFolder({
            ...activeBrowseFolder,
            folderPath: listing.folderPath,
            truncated: listing.truncated,
          });
        }
      } else {
        const list = await listRepoFiles(repo, { force });
        if (!guard.isLive()) return;
        files = list;
        listedRepo = repo;
        hasLoaded = true;
      }
    } catch (err: unknown) {
      if (!guard.isLive()) return;
      // The rows of an earlier successful listing stay; the banner says they
      // may be out of date. Only a repository with no listing yet shows the
      // bare error.
      errorMsg = formatError(err);
    } finally {
      if (guard.isLive()) isLoading = false;
    }
  }

  $effect(() => {
    return () => {
      inflight?.cancel();
      pathOpenGuard?.cancel();
    };
  });

  // `$repoStore.x` inside an effect tracks the whole store, and the store
  // publishes a fresh object on every change — every status poll, loading
  // flag and error. The repository key, this membership string and HEAD
  // (see `currentHeadTip`) compare by value, so the listing below reloads only
  // when the repository, the set of dirty paths, or HEAD changes.
  const repoStatusKey = $derived(statusPathKey(statuses));
  const statusMembership = $derived(isOverrideRepo || isBrowseFolder ? "" : repoStatusKey);

  // A new repository starts with every folder expanded again.
  $effect(() => {
    void effectiveRepoPath;
    untrack(() => (collapsed = {}));
  });

  // No teardown: `loadFiles` cancels its predecessor itself, and unmount is
  // the effect above.
  $effect(() => {
    const repo = effectiveRepoPath;
    const folderMode = isBrowseFolder;
    void statusMembership;
    void $currentHeadTip;
    untrack(() => {
      if (!repo) {
        inflight?.cancel();
        files = [];
        listedRepo = null;
        hasLoaded = false;
        errorMsg = null;
        isLoading = false;
        selectedIndex = -1;
        return;
      }
      if (folderMode && repo === listedRepo && hasLoaded && !errorMsg) {
        inflight?.cancel();
        return;
      }
      void loadFiles(repo, false, folderMode);
    });
  });

  let listedPaths = $derived.by(() =>
    mergeListedAndStatusPaths(
      files,
      effectiveStatuses.map((s) => s.path),
    ),
  );

  /**
   * Filtering carries its own honesty flag: the path scan runs under a
   * wall-clock budget, so a pathological pattern yields a PREFIX of the
   * matches rather than freezing the window. A prefix rendered as if it were
   * the whole answer is a tree that silently lies about what is in the
   * repository, so the count and the caption both say when it happened.
   */
  let filterResult = $derived.by(() => {
    const scanned = filterPathsByFileQuery(listedPaths, parsedQuery);
    let result = scanned.paths;

    const pillScope =
      statusFilter === "conflicted"
        ? "conflict"
        : statusFilter === "modified"
          ? "modified"
          : statusFilter;
    const scope = parsedQuery.status !== "all" ? parsedQuery.status : pillScope;
    if (scope !== "all") {
      result = result.filter((p) => statusMatchesScope(statusMap.get(p), scope));
    }

    const ext = selectedExt ?? parsedQuery.ext;
    if (ext) {
      result = result.filter((p) => p.toLowerCase().endsWith(ext));
    }

    return { paths: result, truncated: scanned.truncated };
  });

  let filteredPaths = $derived(filterResult.paths);
  /** The scan hit its time budget; the listing below is a prefix. */
  let filterTruncated = $derived(filterResult.truncated);

  let isFiltering = $derived(
    debouncedQuery.trim().length > 0 || statusFilter !== "all" || selectedExt !== null
  );

  /**
   * The query grammar, stated once. It used to live in the input's
   * placeholder, where a 288px rail truncated it to "Filter: name, *.ts, /re…"
   * — a syntax reference nobody could finish reading. As a caption under the
   * field it wraps into the space it has, and it steps aside as soon as there
   * is a query to look at.
   */
  const QUERY_SYNTAX = "name · /path/to/file · *.ts glob · /regex/ · ~fuzzy · is:staged";

  /**
   * `mark` is the same letter the row badges use, so the chip that filters to
   * modified files and the badge on a modified row say the same thing. The
   * full word lives in the accessible name and the tooltip — spelling it out
   * in the rail is what overflowed the old pills off the right edge.
   */
  const STATUS_SCOPES = [
    { id: "modified", label: "Modified", mark: statusBadgeLabel("unstaged"), tone: "warn" },
    { id: "staged", label: "Staged", mark: statusBadgeLabel("staged"), tone: "ok" },
    { id: "untracked", label: "Untracked", mark: statusBadgeLabel("untracked"), tone: "info" },
    { id: "conflicted", label: "Conflicted", mark: statusBadgeLabel("conflict"), tone: "danger" },
  ] as const satisfies readonly {
    id: Exclude<StatusFilter, "all">;
    label: string;
    mark: string;
    tone: "ok" | "warn" | "danger" | "info";
  }[];

  let anyChanges = $derived(
    statusCounts.modified + statusCounts.staged + statusCounts.untracked + statusCounts.conflicted >
      0,
  );

  // A filter the shelf is hiding would narrow the listing with nothing on
  // screen to explain it, so an applied filter forces the shelf open.
  let filtersOpen = $derived(filtersPinned || selectedExt !== null || sortOrder !== "name-asc");


  // Flattened rows
  // The tree depends only on the listing; a folder toggle re-flattens it
  // without rebuilding it. `flattenFileTree` reads the tree, never mutates it.
  let tree = $derived(buildFileTree(filteredPaths));
  let rows = $derived.by<FileRow[]>(() => {
    const flattened = flattenFileTree(tree, (dirPath) =>
      isFiltering ? false : collapsed[dirPath] === true,
    );
    if (sortOrder === "name-asc") return flattened;
    // Non-name sorts are flat file lists. Reset hierarchy metadata along with
    // removing directory rows so ARIA level and ArrowLeft remain truthful.
    const fileRows = flattened
      .filter((row) => row.kind === "file")
      .map((row) => ({ ...row, depth: 0 }));
    if (sortOrder === "name-desc") {
      return [...fileRows].reverse();
    }
    if (sortOrder === "status") {
      return [...fileRows].sort((a, b) => {
        const sA = statusMap.get(a.path)?.status_code || "zz";
        const sB = statusMap.get(b.path)?.status_code || "zz";
        return sA.localeCompare(sB);
      });
    }
    if (sortOrder === "churn") {
      return [...fileRows].sort((a, b) => {
        const chA = (statusMap.get(a.path)?.additions || 0) + (statusMap.get(a.path)?.deletions || 0);
        const chB = (statusMap.get(b.path)?.additions || 0) + (statusMap.get(b.path)?.deletions || 0);
        return chB - chA;
      });
    }
    return flattened;
  });

  /** Drives the header's one fold control, which flips to Expand when true. */
  let allCollapsed = $derived.by(() => {
    const dirs = rows.filter((row) => row.kind === "dir");
    return dirs.length > 0 && dirs.every((row) => collapsed[row.path] === true);
  });

  function isCollapsed(dirPath: string): boolean {
    return collapsed[dirPath] === true;
  }

  function toggle(dirPath: string) {
    collapsed = { ...collapsed, [dirPath]: !isCollapsed(dirPath) };
  }

  function expandAll() {
    collapsed = {};
  }

  function collapseAll() {
    const next: Record<string, boolean> = {};
    for (const row of rows) {
      if (row.kind === "dir") next[row.path] = true;
    }
    collapsed = next;
  }

  /**
   * Over another worktree, only the host's own handler can open one of its
   * files: the store's selection, diff and blame read the repository in front,
   * where the same path is a different file.
   */
  const unopenable = () => isOverrideRepo && typeof onSelectFile !== "function";

  /**
   * Opens `path`, at `line` when the reader typed one. The line goes the way
   * the file goes: to the host that opens it, or to the Code page's own
   * (unscoped) request when the Code page is where it opens.
   */
  function chooseFile(path: string, line: number | null = null, column: number | null = null) {
    if (unopenable()) return;
    if (isBrowseFolder && !supportsBrowseFolder) {
      if (line !== null) requestReveal(path, line, column);
      repoStore.selectFilePath(path);
      repoStore.setActiveTab("code", "explorer");
      return;
    }
    if (typeof onSelectFile === "function") {
      onSelectFile(path, line, column);
    } else {
      if (line !== null) requestReveal(path, line, column);
      repoStore.selectFilePath(path);
    }
  }

  /**
   * Select a path a mutation just produced. In a worktree shown by override
   * the store's selection belongs to the repository in front, so without the
   * host's own handler there is nowhere correct to select it.
   */
  function chooseMutated(path: string, overrideRepoPath: string | null) {
    if (overrideRepoPath !== null && typeof onSelectFile !== "function") return;
    chooseFile(path);
  }

  function openHtmlInMode(path: string, mode: HtmlViewMode) {
    if (mode === "preview") {
      consumeReveal(path);
    }
    if (unopenable()) return closeContextMenu();
    requestHtmlViewMode(effectiveRepoPath, path, mode);
    if (isBrowseFolder && !supportsBrowseFolder) {
      repoStore.selectFilePath(path);
      repoStore.setActiveTab("code", "explorer");
    } else if (typeof onSelectFile === "function") {
      onSelectFile(path);
    } else {
      repoStore.selectFilePath(path);
      repoStore.setActiveTab("code", "explorer");
    }
    closeContextMenu();
  }

  function openSvgInMode(path: string, mode: SvgViewMode) {
    if (mode === "preview") {
      consumeReveal(path);
    }
    if (unopenable()) return closeContextMenu();
    requestSvgViewMode(effectiveRepoPath, path, mode);
    if (isBrowseFolder && !supportsBrowseFolder) {
      repoStore.selectFilePath(path);
      repoStore.setActiveTab("code", "explorer");
    } else if (typeof onSelectFile === "function") {
      onSelectFile(path);
    } else {
      repoStore.selectFilePath(path);
      repoStore.setActiveTab("code", "explorer");
    }
    closeContextMenu();
  }

  function clearPicked() {
    pickAnchor = null;
    if (picked.size > 0) picked = new Set();
  }

  // Only what is on screen is acted on: a filter or a fold that hides a picked
  // row takes it out of the count and out of what is sent.
  const pickedRows = $derived(picked.size === 0 ? [] : rows.filter((row) => picked.has(row.key)));

  function pickTo(index: number) {
    if (index < 0 || index >= rows.length) return;
    pickAnchor ??= rows[selectedIndex]?.key ?? rows[index].key;
    picked = rangeKeys(rows, pickAnchor, index);
    selectedIndex = index;
    ensureVisible(index);
  }

  function togglePicked(index: number) {
    const key = rows[index].key;
    const next = new Set(picked);
    // The first Ctrl/Cmd click adds to the row the cursor is on, as in VS Code.
    const cursor = rows[selectedIndex];
    if (next.size === 0 && cursor && cursor.key !== key) next.add(cursor.key);
    if (!next.delete(key)) next.add(key);
    picked = next;
    pickAnchor = key;
    selectedIndex = index;
  }

  function handleRowClick(row: FileRow, index: number, event: MouseEvent) {
    if (event.shiftKey) pickTo(index);
    else if (event.ctrlKey || event.metaKey) togglePicked(index);
    else rowAction(row);
  }

  function rowAction(row: FileRow) {
    clearPicked();
    selectedIndex = rows.findIndex((candidate) => candidate.key === row.key);
    if (row.kind === "dir") {
      toggle(row.path);
    } else {
      chooseFile(row.path);
    }
  }

  function pinFile(path: string) {
    if (isBrowseFolder && !supportsBrowseFolder) {
      if (effectiveRepoPath) requestPin(effectiveRepoPath, path);
      repoStore.selectFilePath(path);
      repoStore.setActiveTab("code", "explorer");
      return;
    }
    if (typeof onPinFile === "function") {
      onPinFile(path);
    } else {
      chooseFile(path);
    }
  }



  function treeItemId(row: FileRow): string {
    return `file-tree-item-${encodeURIComponent(row.key).replaceAll("%", "_")}`;
  }

  function openContextMenu(
    row: FileRow,
    event: MouseEvent | KeyboardEvent,
    keyboardAnchor?: HTMLElement | null,
  ) {
    event.preventDefault();
    event.stopPropagation();
    // On a picked row the menu is for all of them; anywhere else it is for that row.
    if (!picked.has(row.key)) clearPicked();
    selectedIndex = rows.findIndex((candidate) => candidate.key === row.key);
    const eventAnchor = event.currentTarget instanceof HTMLElement ? event.currentTarget : null;
    const anchor = keyboardAnchor ?? eventAnchor;
    const rect = anchor?.getBoundingClientRect();
    const x = event instanceof MouseEvent && event.clientX > 0
      ? event.clientX
      : (rect?.left ?? 8) + Math.min(rect?.width ?? 0, 32);
    const y = event instanceof MouseEvent && event.clientY > 0
      ? event.clientY
      : (rect?.bottom ?? 8);
    const active = document.activeElement;
    contextMenuOpener = active instanceof HTMLElement && active !== document.body
      ? active
      : anchor;
    contextMenuRow = row;
    menuAnchor = { x, y };
  }

  function closeContextMenu(options?: { restoreFocus?: boolean }) {
    const opener = contextMenuOpener;
    contextMenuRow = null;
    menuAnchor = null;
    contextMenuOpener = null;
    if (options?.restoreFocus) restoreFocusTo(opener);
  }

  /**
   * Placement and dismissal, from the shared popover owner.
   *
   * The estimate is the size this menu used to be *assumed* to have: it
   * clamped once against 208×360 and never re-measured, so a menu whose
   * conditional items ran taller than that painted off the bottom edge. The
   * owner measures the real box instead and keeps the estimate only as the
   * no-layout fallback.
   *
   * Escape stays with `handleMenuKeydown`, which owns this menu's keyboard.
   */
  const dismissal = $derived({
    anchor: { kind: "point" as const, x: menuAnchor?.x ?? 0, y: menuAnchor?.y ?? 0 },
    estimate: { width: 208, height: 360 },
    revision: contextMenuRow?.key,
    dismiss: { inside: "[data-file-tree-menu]", resize: true, escape: "none" as const },
    onDismiss: () => closeContextMenu(),
  });

  $effect(() => {
    if (!contextMenuRow || !menuEl) return;
    const timer = window.setTimeout(() => {
      menuEl?.querySelector<HTMLElement>('[role="menuitem"]')?.focus();
    }, 0);
    return () => window.clearTimeout(timer);
  });

  // A menu opened on one checkout's row is not acted on against another's: the
  // dock can switch trees under it.
  $effect(() => {
    effectiveRepoPath;
    untrack(() => closeContextMenu());
    untrack(clearPicked);
  });

  function handleMenuKeydown(e: KeyboardEvent) {
    if (e.key === "Tab") {
      e.preventDefault();
      if (menuEl) focusAdjacentToMenuOpener(menuEl, contextMenuOpener, e.shiftKey);
      closeContextMenu();
      return;
    }
    if (e.key === "Escape") {
      e.preventDefault();
      closeContextMenu({ restoreFocus: true });
      return;
    }
    const items = menuEl
      ? [...menuEl.querySelectorAll<HTMLElement>('[role="menuitem"]')]
      : [];
    if (items.length === 0) return;
    const current = items.findIndex((item) => item === document.activeElement);
    let next: number | null = null;
    if (e.key === "ArrowDown") next = (current + 1 + items.length) % items.length;
    else if (e.key === "ArrowUp") next = (current - 1 + items.length) % items.length;
    else if (e.key === "Home") next = 0;
    else if (e.key === "End") next = items.length - 1;
    if (next === null) return;
    e.preventDefault();
    items[next]?.focus();
  }

  function moveTreeSelection(index: number) {
    clearPicked();
    if (rows.length === 0) {
      selectedIndex = -1;
      return;
    }
    selectedIndex = Math.max(0, Math.min(index, rows.length - 1));
    ensureVisible(selectedIndex);
  }

  function parentRowIndex(index: number): number {
    return parentDirectoryRowIndex(rows, index);
  }

  // A browsed folder is not a checkout an agent works in, so nothing is sent from one.
  const canSend = $derived(!isBrowseFolder && Boolean(effectiveRepoPath));

  async function sendToAgent(chosen: readonly FileRow[]) {
    closeContextMenu();
    const checkout = effectiveRepoPath;
    if (!checkout) return;
    await sendRowsToAgent(chosen, checkout);
  }

  async function addToContextTray(chosen: readonly FileRow[]) {
    closeContextMenu();
    // The tray belongs to the repository in front; each entry names its checkout.
    const repo = $currentRepoPath;
    const checkout = effectiveRepoPath;
    if (!repo || !checkout) return;
    const outcome = await addFilesToTray(chosen.map((row) => row.path), repo, checkout);
    if (outcome.refused.length > 0) toastStore.warning(describeTray(outcome));
    else toastStore.info(describeTray(outcome));
  }

  // Files an agent reported editing in the checkout on show. Read once here for
  // the whole tree; a row only looks itself up.
  agentFileActivity.start();
  const agentEdits = $derived(editsIn($agentFileActivity, isBrowseFolder ? null : effectiveRepoPath));

  async function copyPath(path: string) {
    closeContextMenu();
    if (!(await copyText(path))) {
      repoStore.setError("Couldn't copy path to clipboard");
    }
  }

  // File operations
  /**
   * Where a create, move or delete from this panel runs: the repository the
   * panel is SHOWING. A panel over another worktree (`repoPath` override) names
   * that checkout outright, because the same relative path in the repository
   * in front is a different file; otherwise the tab in front, held as a
   * target across the prompt.
   */
  type MutationScope = { repo: string; target: MutationTarget | null; repoPath: string | null };

  function mutationScope(): MutationScope | null {
    if (isOverrideRepo) return repoPath ? { repo: repoPath, target: null, repoPath } : null;
    const repo = $repoStore.currentPath;
    const target = repoStore.captureTarget();
    return repo && target ? { repo, target, repoPath: null } : null;
  }

  /** Whether the panel still shows the repository `scope` was taken for. */
  function stillShowing(scope: MutationScope): boolean {
    return scope.repoPath !== null
      ? isOverrideRepo && repoPath === scope.repoPath
      : !isOverrideRepo && scope.repo === $repoStore.currentPath;
  }

  /**
   * The untracked paths of a worktree shown by override, read from that
   * worktree: the store's statuses describe the repository in front, and a
   * delete confirmation built from them would call an untracked file
   * restorable. Null when the read failed, which the caller treats as "do not
   * delete".
   */
  async function untrackedIn(repo: string): Promise<Set<string> | null> {
    try {
      const shown = await invoke<FileStatus[]>("cmd_get_status", { repoPath: repo });
      return new Set(shown.filter((s) => isUntrackedStatusCode(s.status_code)).map((s) => s.path));
    } catch {
      return null;
    }
  }

  /**
   * Asks for a name and creates the empty file `toPath(name)` through the
   * create-only command, which never replaces anything. A name the listing
   * already holds is refused in the dialog; one the listing has not shown but
   * the disk has comes back `already_exists`, and the dialog reopens on the
   * name that was typed with that refusal under it. Resolves the created
   * path, or null when cancelled or failed.
   */
  async function promptAndCreate(
    scope: MutationScope,
    parentDir: string,
    prompt: { title: string; message: string; placeholder: string; confirmLabel: string },
    toPath: (name: string) => string,
  ): Promise<string | null> {
    let typed = "";
    let refusal: string | undefined;
    for (;;) {
      const name = await askText({
        ...prompt,
        initialValue: typed,
        error: refusal,
        validate: (value) => newPathProblem(value, parentDir, withAncestors(listedPaths)),
      });
      if (!name?.trim()) return null;
      if (!stillShowing(scope)) return null;
      const path = toPath(name.trim());
      const outcome = await repoStore.createFile(path, scope.target, scope.repoPath);
      if (outcome.ok) return path;
      const typedError = readFileWriteError(outcome.cause);
      // `surfaced` false: the store judged it the expected refusal for this path.
      if (typedError?.code === "already_exists" && !outcome.surfaced) {
        typed = name;
        refusal = typedError.message;
        continue;
      }
      reportFailure(outcome, "Couldn't create the file");
      return null;
    }
  }

  async function createNewFile(parentDir: string = "") {
    closeContextMenu();
    // The repository the prompt is raised for, held across it.
    const scope = mutationScope();
    if (!scope) return;
    const repo = scope.repo;
    const created = await promptAndCreate(
      scope,
      parentDir,
      {
        title: "New file",
        message: parentDir ? `Create file in ${parentDir}/` : "Create file in repository root",
        placeholder: "example.ts",
        confirmLabel: "Create",
      },
      (name) => (parentDir ? `${parentDir}/${name}` : name),
    );
    if (!created) return;
    await loadFiles(repo, true);
    chooseMutated(created, scope.repoPath);
  }

  async function createNewFolder(parentDir: string = "") {
    closeContextMenu();
    // The repository the prompt is raised for, held across it.
    const scope = mutationScope();
    if (!scope) return;
    const repo = scope.repo;
    const created = await promptAndCreate(
      scope,
      parentDir,
      {
        title: "New folder",
        message: parentDir ? `Create folder in ${parentDir}/` : "Create folder in repository root",
        placeholder: "components",
        confirmLabel: "Create folder",
      },
      (name) => (parentDir ? `${parentDir}/${name}/.gitkeep` : `${name}/.gitkeep`),
    );
    if (!created) return;
    await loadFiles(repo, true);
  }

  /** The row's file on the Code page, whichever surface this tree is on and whatever its clicks open. */
  function openInCodeView(path: string) {
    closeContextMenu();
    // A plain folder has no repository to bring forward; its host shows it.
    if (isBrowseFolder || !effectiveRepoPath) chooseFile(path);
    else void openFileInCode({ root: effectiveRepoPath, path });
  }

  function openInDock(path: string, mode: "tab" | "split") {
    closeContextMenu();
    if (effectiveRepoPath) void openFileInDock(path, effectiveRepoPath, mode);
  }

  /**
   * Rename or move a file or folder. The backend decides between a staged
   * `git mv` (tracked) and a plain rename (untracked) and gates whichever it
   * runs; a selection inside what moved follows it to the new place.
   */
  async function movePath(row: FileRow) {
    closeContextMenu();
    const scope = mutationScope();
    if (!scope) return;
    const repo = scope.repo;
    const answer = await askText({
      title: row.kind === "dir" ? "Rename or move folder" : "Rename or move file",
      message: `New repository-relative path for ${row.path}`,
      initialValue: row.path,
      confirmLabel: "Move",
    });
    const to = answer?.trim().replace(/\/+$/, "");
    if (!to || to === row.path) return;
    const moved = await repoStore.movePath(row.path, to, scope.target, scope.repoPath);
    if (!reportFailure(moved, "Couldn't move it")) return;
    publishPathMove(repo, row.path, to);
    // The mutation ran in the repository asked about; what follows reads the
    // one this panel shows now.
    if (!stillShowing(scope)) return;
    // The store's selection belongs to the repository in front, not to a
    // worktree shown by override.
    const selected = scope.repoPath === null ? $repoStore.selectedFilePath : null;
    await loadFiles(repo, true);
    if (row.kind === "file") chooseMutated(to, scope.repoPath);
    else if (selected && isAtOrUnder(selected, row.path)) chooseFile(remapPath(selected, row.path, to));
  }

  /**
   * Delete a file or folder after a confirmation that separates what git can
   * restore (tracked, removed with `git rm`) from what it cannot (untracked,
   * removed with `git clean`). Ignored files are never deleted.
   */
  async function deletePath(row: FileRow) {
    closeContextMenu();
    const scope = mutationScope();
    if (!scope) return;
    const repo = scope.repo;
    const untracked = new Set(
      statuses.filter((s) => isUntrackedStatusCode(s.status_code)).map((s) => s.path),
    );
    // That set is the repository in front. A worktree shown by override is
    // asked for its own, and nothing is deleted when it cannot say: an
    // untracked file is removed with `git clean`, which cannot be undone.
    const lostForGood = scope.repoPath === null ? untracked : await untrackedIn(repo);
    if (!lostForGood) {
      reportFailure(
        { ok: false, error: "Its status could not be read, so nothing was deleted.", surfaced: false },
        "Couldn't delete it",
      );
      return;
    }
    if (!stillShowing(scope)) return;
    const confirmed = await askConfirm({
      title: row.kind === "dir" ? "Delete folder" : "Delete file",
      message: describeDelete(row.path, row.kind === "dir" ? "dir" : "file", files, lostForGood),
      confirmLabel: "Delete",
      destructive: true,
    });
    if (!confirmed || !stillShowing(scope)) return;
    const deleted = await repoStore.deletePath(row.path, scope.target, scope.repoPath);
    if (!reportFailure(deleted, "Couldn't delete it")) {
      // A delete can fail part way, and nothing else reloads another
      // worktree's listing.
      if (scope.repoPath !== null && stillShowing(scope)) await loadFiles(repo, true);
      return;
    }
    if (!stillShowing(scope)) return;
    const outcome = deleted.output;
    // The store's selection belongs to the repository in front, not to a
    // worktree shown by override.
    const selected = scope.repoPath === null ? $repoStore.selectedFilePath : null;
    if (selected && isAtOrUnder(selected, row.path) && typeof onSelectFile !== "function") {
      repoStore.selectFilePath(null);
    }
    await loadFiles(repo, true);
    if (outcome?.left_behind) {
      const leftBehind = `${row.path} still holds ignored files, which Waylode does not delete.`;
      // The store's error belongs to the repository in front. A worktree
      // shown by override says it here instead of filing it on that one.
      if (scope.repoPath === null) repoStore.setError(leftBehind);
      else toastStore.warning(leftBehind);
    }
  }

  const flaggedFilesStore = repoStore.flaggedFiles;
  let flaggedByPath = $derived(
    new Map($flaggedFilesStore.map((entry) => [entry.path, entry])),
  );

  async function toggleIndexFlag(path: string, action: IndexFlagAction) {
    closeContextMenu();
    if (isOverrideRepo) return;
    const outcome = await repoStore.setIndexFlag([path], action);
    reportFailure(outcome, "Couldn't update index flag");
  }

  async function stageFile(path: string) {
    closeContextMenu();
    // The store's index actions run on the repository in front; a worktree
    // shown by override offers none of them.
    if (isOverrideRepo) return;
    return await repoStore.stageFile(path);
  }

  async function unstageFile(path: string) {
    closeContextMenu();
    if (isOverrideRepo) return;
    return await repoStore.unstageFile(path);
  }

  async function intentToAddFile(path: string) {
    closeContextMenu();
    if (isOverrideRepo) return;
    return await repoStore.intentToAddFile(path);
  }

  async function setExecutableMode(path: string, executable: boolean) {
    closeContextMenu();
    if (isOverrideRepo) return;
    return await repoStore.setExecutableMode(path, executable);
  }

  async function discardFile(path: string) {
    closeContextMenu();
    if (isOverrideRepo) return;
    await runFileDiscard({ store: repoStore, ask: askConfirm, say: toastStore.add, path });
  }

  // Only the open checkout's changes are listed: a tree of another folder offers no discard.
  let discardableCount = $derived(
    effectiveStatuses.filter((s) => hasUnstagedChanges(s)).length,
  );
  let untrackedCount = $derived(
    effectiveStatuses.filter((s) => isUntrackedStatusCode(s.status_code)).length,
  );

  /** The agents at work, by path. The Mavi store loads only here, so the panel does not pull it into boot. */
  async function editingAgents(repo: string) {
    const { maviStore } = await import("../../mavi/store.svelte");
    return new Map(maviStore.touchedIn(repo).map((e) => [e.path, e]));
  }

  async function discardBatch(newOnly: boolean) {
    closeContextMenu();
    const shownPath = effectiveRepoPath;
    if (!shownPath) return;
    await runBatchDiscard({
      store: { ...repoStore, discardShown: repoStore.discardChangesBatch },
      ask: askConfirm,
      say: toastStore.add,
      shownPath,
      newOnly,
      agentByPath: () => editingAgents(shownPath),
    });
  }

  async function openInSystem(filePath: string) {
    closeContextMenu();
    const repo = effectiveRepoPath;
    if (!repo) return;
    try {
      await openInDefaultApp(repo, filePath);
    } catch (openErr) {
      // No default application for this type is ordinary (an extensionless
      // file, say), so fall back to revealing it. If that fails too, the
      // original failure is the one worth showing — the fallback's error
      // describes the fallback, not why opening did not work.
      try {
        await revealInFileManager(repo, filePath);
      } catch {
        repoStore.setError(describeError(openErr, "repo"));
      }
    }
  }

  async function openInExternalEditor(filePath: string) {
    closeContextMenu();
    const repo = effectiveRepoPath;
    if (!repo) return;
    try {
      await openInPreferredEditor(repo, filePath);
    } catch (err) {
      reportEditorFailure(err);
    }
  }

  async function revealInFinder(filePath: string) {
    closeContextMenu();
    const repo = effectiveRepoPath;
    if (!repo) return;
    try {
      await revealInFileManager(repo, filePath);
    } catch (err) {
      repoStore.setError(describeError(err, "repo"));
    }
  }

  function handleKeydown(e: KeyboardEvent) {
    if (
      !(e.target instanceof HTMLInputElement) &&
      (e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey)) &&
      selectedIndex >= 0 &&
      selectedIndex < rows.length
    ) {
      const row = rows[selectedIndex];
      openContextMenu(row, e, document.getElementById(treeItemId(row)));
      return;
    }
    if (e.key === "Escape") {
      if (contextMenuRow) {
        e.preventDefault();
        closeContextMenu({ restoreFocus: true });
        return;
      }
      if (picked.size > 0 && !(e.target instanceof HTMLInputElement)) {
        e.preventDefault();
        clearPicked();
        return;
      }
      if (query) {
        e.preventDefault();
        query = "";
        applyQuery.cancel();
        debouncedQuery = "";
        return;
      }
    }
    if (e.target instanceof HTMLInputElement && e.key !== "ArrowDown" && e.key !== "ArrowUp") {
      return;
    }
    if (
      e.shiftKey &&
      (e.key === "ArrowDown" || e.key === "ArrowUp") &&
      !(e.target instanceof HTMLInputElement) &&
      rows.length > 0
    ) {
      e.preventDefault();
      const step = e.key === "ArrowDown" ? 1 : -1;
      pickTo(Math.max(0, Math.min(selectedIndex + step, rows.length - 1)));
      return;
    }
    if (e.key === "ArrowDown") {
      e.preventDefault();
      moveTreeSelection(selectedIndex + 1);
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      moveTreeSelection(selectedIndex - 1);
    } else if (e.key === "Home") {
      e.preventDefault();
      moveTreeSelection(0);
    } else if (e.key === "End") {
      e.preventDefault();
      moveTreeSelection(rows.length - 1);
    } else if (e.key === "Enter") {
      if (selectedIndex >= 0 && selectedIndex < rows.length) {
        e.preventDefault();
        rowAction(rows[selectedIndex]);
      }
    } else if (e.key === "ArrowRight") {
      if (selectedIndex >= 0 && selectedIndex < rows.length) {
        const row = rows[selectedIndex];
        e.preventDefault();
        if (row.kind !== "dir") return;
        if (isCollapsed(row.path)) {
          toggle(row.path);
          return;
        }
        const childIndex = selectedIndex + 1;
        if (rows[childIndex]?.depth === row.depth + 1) moveTreeSelection(childIndex);
      }
    } else if (e.key === "ArrowLeft") {
      if (selectedIndex >= 0 && selectedIndex < rows.length) {
        const row = rows[selectedIndex];
        e.preventDefault();
        if (row.kind === "dir" && !isCollapsed(row.path)) {
          toggle(row.path);
          return;
        }
        const parentIndex = parentRowIndex(selectedIndex);
        if (parentIndex >= 0) moveTreeSelection(parentIndex);
      }
    }
  }

  function ensureVisible(index: number) {
    if (index < 0) return;
    // VirtualList owns the actual scroll container, while this same-height
    // wrapper gives us its viewport. Update the binding minimally so routine
    // arrow navigation does not pin every selected row to the top.
    const itemTop = index * ROW_HEIGHT;
    const itemBottom = itemTop + ROW_HEIGHT;
    const viewportHeight = containerEl?.clientHeight ?? 0;
    if (viewportHeight <= 0 || itemTop < scrollTop) {
      scrollTop = itemTop;
    } else if (itemBottom > scrollTop + viewportHeight) {
      scrollTop = itemBottom - viewportHeight;
    }
  }

  let effectiveSelected = $derived(selectedFile ?? $repoStore.selectedFilePath);

  /**
   * Reveal the active file in the tree.
   *
   * The body reads and writes `collapsed`, so tracking it made this effect
   * re-run on every expand and collapse — and each re-run re-armed
   * `locatePath`, which scrolled the tree back to the open file. Opening a
   * folder anywhere in a large repository therefore threw away the position
   * the user had just navigated to. A new selection is the only thing that
   * should reveal anything, so the collapse bookkeeping is untracked.
   */
  $effect(() => {
    const selected = effectiveSelected;
    if (!selected) return;
    untrack(() => {
      locatePath = selected;
      let changed = false;
      const next = { ...collapsed };
      for (const dir of ancestorsOf(selected)) {
        if (next[dir] === true) {
          next[dir] = false;
          changed = true;
        }
      }
      if (changed) collapsed = next;
    });
  });

  $effect(() => {
    const target = locatePath;
    if (!target) return;
    const idx = rows.findIndex((row) => row.path === target);
    // Before the first listing the rows are the changed files alone, so the row is missing or its place is wrong.
    if (!hasLoaded && !errorMsg) return;
    untrack(() => {
      if (idx < 0) {
        locatePath = null;
        return;
      }
      locatePath = null;
      selectedIndex = idx;
      ensureVisible(idx);
    });
  });

  /**
   * Reveal a directory: open the path down to it, open the folder itself so
   * its contents are what the user lands on, then scroll it into view through
   * the same `locatePath` handshake a file selection uses.
   */
  let lastRevealNonce = 0;
  $effect(() => {
    const request = revealRequest;
    if (!request?.path || request.nonce === lastRevealNonce) return;
    lastRevealNonce = request.nonce;
    // A request made long before this tree mounted is not one anybody is waiting on.
    if (request.at !== undefined && Date.now() - request.at > REVEAL_TTL_MS) return;
    untrack(() => {
      const next = { ...collapsed };
      for (const dir of [...ancestorsOf(request.path), request.path]) next[dir] = false;
      collapsed = next;
      locatePath = request.path;
    });
  });

  $effect(() => {
    if (selectedIndex >= rows.length) {
      untrack(() => {
        selectedIndex = rows.length > 0 ? rows.length - 1 : -1;
      });
    }
  });


</script>

<div class="@container flex flex-col h-full font-sans text-xs min-h-0 overflow-hidden select-none">
  <!--
    Explorer chrome.

    This used to be four stacked rows — title, search, status pills, then
    extension chips beside a native `<select>` — roughly 118px of header above
    the first file in a 288px rail, with the last pill and the last chip both
    clipped off the right edge behind a scrollbar-less overflow. It is now two
    rows plus a shelf that opens on request. The shelf cannot hide an active
    filter: `filtersOpen` is the toggle OR'd with "a filter is actually
    applied", so a narrowed listing always shows what narrowed it.

    A host that routes clicks (the sidebar, the dock) adds its buttons to the
    title row and its "Open in" control as a row of its own above the filter,
    so the tree's chrome is the same everywhere and nothing shares a line it
    does not fit on.
  -->
  <div class="relative shrink-0" data-tip-place="above">
    <div bind:this={explorerChrome} class="gp-header-scroll">
      <!-- Wraps rather than scrolls: in a narrow rail (the dock's goes down to
           180px) with a host's buttons added, the buttons drop to a second
           line instead of hiding behind a scroll arrow. -->
      <div class="flex flex-wrap items-center justify-between gap-x-1 gap-y-0.5 px-2.5 py-1 min-h-9 w-full" data-explorer-title-row>
    <div class="flex items-baseline gap-1.5 min-w-0">
      <span class="gp-label @max-[15rem]:sr-only">Explorer</span>
      <span
        class="text-micro tabular-nums font-mono {filterTruncated ? 'text-warn' : 'text-textMuted'}"
        title={filterTruncated
          ? `At least ${filteredPaths.length} of ${listedPaths.length} files match — the filter stopped at its time budget, so this is a partial count`
          : `${filteredPaths.length} of ${listedPaths.length} files shown`}
      >
        {#if filterTruncated}≥{/if}{filteredPaths.length}{#if isFiltering}<span
            class="text-faint">/{listedPaths.length}</span
          >{/if}
      </span>
      {#if pickedRows.length > 0}
        <span class="text-micro text-accent whitespace-nowrap" role="status" data-testid="file-tree-picked"
          >{pickedRows.length} selected</span>
      {/if}
      {#if agentEdits.dropped > 0}
        <span
          class="text-micro text-warn whitespace-nowrap"
          data-testid="agent-edits-dropped"
          title="Agents edited more than {MAX_EDITED_FILES} files here. The {agentEdits.dropped} oldest markers were left out."
        >Agent markers partial</span>
      {/if}
    </div>
    <div class="flex flex-wrap items-center justify-end gap-0.5 min-w-0 ml-auto">
      {#if !isBrowseFolder}
      <button
        type="button"
        onclick={() => createNewFile("")}
        title="New file in repository root"
        aria-label="New file in repository root"
        class="gp-icon-btn"
        data-size="sm"
      >
        <FilePlus size={13} />
      </button>
      <button
        type="button"
        onclick={() => createNewFolder("")}
        title="New folder in repository root"
        aria-label="New folder in repository root"
        class="gp-icon-btn"
        data-size="sm"
      >
        <FolderPlus size={13} />
      </button>
      {#if discardableCount > 0}
        <button
          type="button"
          onclick={() => discardBatch(false)}
          title="Discard all working-tree changes"
          aria-label="Discard all working-tree changes"
          class="gp-icon-btn text-danger"
          data-size="sm"
        >
          <Undo2 size={13} />
        </button>
      {/if}
      {#if untrackedCount > 0}
        <button
          type="button"
          onclick={() => discardBatch(true)}
          title="Delete new files"
          aria-label="Delete new files"
          class="gp-icon-btn text-danger"
          data-size="sm"
        >
          <Trash2 size={13} />
        </button>
      {/if}
      {/if}
      <button
        type="button"
        onclick={allCollapsed ? expandAll : collapseAll}
        title={allCollapsed ? "Expand all folders" : "Collapse all folders"}
        aria-label={allCollapsed ? "Expand all folders" : "Collapse all folders"}
        class="gp-icon-btn"
        data-size="sm"
      >
        <FoldVertical size={13} />
      </button>
      <button
        type="button"
        onclick={() => (filtersPinned = !filtersOpen)}
        aria-expanded={filtersOpen}
        aria-controls="file-tree-filters"
        title="Sort and file-type filters"
        aria-label="Sort and file-type filters"
        class="gp-icon-btn {filtersOpen ? 'text-accent bg-accent/15' : ''}"
        data-size="sm"
      >
        <SlidersHorizontal size={13} />
      </button>
      {#if headerActions}
        <span class="mx-0.5 h-4 w-px bg-edge shrink-0" aria-hidden="true"></span>
        {@render headerActions()}
      {/if}
    </div>
      </div>
    </div>
    <ScrollCue target={explorerChrome} axis="x" />
  </div>

  {#if activeBrowseFolder}
    <div
      data-testid="explorer-browse-banner"
      data-waylode-protected="true"
      class="mx-2 mt-1 px-2 py-1 rounded-lg border border-edge bg-surface/80 shrink-0 min-w-0"
    >
      <div class="flex items-center justify-between gap-1.5 min-w-0">
        <div class="flex items-center gap-1.5 min-w-0" title={activeBrowseFolder.folderPath}>
          <FolderOpen size={12} class="text-warn shrink-0" />
          <span class="font-medium text-textPrimary truncate">{displayName(activeBrowseFolder.folderPath)}</span>
          <span class="px-1 py-0.2 rounded bg-background border border-edge text-micro text-textMuted shrink-0">Folder</span>
          {#if activeBrowseFolder.truncated}
            <span
              class="px-1 py-0.2 rounded bg-warn/15 text-warn text-micro font-medium shrink-0"
              title="Folder listing hit its file or depth limit; showing partial results"
              data-testid="explorer-browse-truncated"
            >Partial</span>
          {/if}
        </div>
        <button
          type="button"
          data-testid="explorer-browse-back"
          onclick={exitBrowseFolder}
          class="inline-flex items-center gap-1 px-1.5 py-0.5 rounded text-micro text-accent hover:bg-accent/15 transition-colors shrink-0"
          title={baseRepoPath ? "Return to active repository" : "Close this folder. Unsaved text is kept."}
        >
          {#if baseRepoPath}<ArrowLeft size={11} />{:else}<X size={11} />{/if}
          <span>{baseRepoPath ? "Back to repository" : "Close folder"}</span>
        </button>
      </div>
      <div class="mt-1 flex flex-wrap items-center gap-1.5 text-micro text-textMuted">
        {#if activeBrowseFolder.writable}
          <span data-testid="explorer-browse-writable">Editing allowed until Waylode quits</span>
        {:else}
          <span data-testid="explorer-browse-readonly">Read-only</span>
          <button
            type="button"
            data-testid="explorer-browse-allow-edits"
            onclick={() => void allowFolderEdits()}
            disabled={allowingEdits}
            class="gp-btn px-1.5! text-micro" data-size="sm"
            title="Let the editor save files in this folder until Waylode quits. You are asked first."
          >Allow editing…</button>
        {/if}
      </div>
      {#if allowEditsError}
        <p role="alert" class="mt-1 text-micro text-danger wrap-break-word">{allowEditsError}</p>
      {/if}
    </div>
  {/if}

  <div class="px-2 pt-2 pb-1.5 shrink-0 max-h-[min(16rem,45%)] overflow-y-auto overscroll-contain space-y-1.5">
    {#if toolbarRow}
      <div class="pb-0.5" data-explorer-toolbar-row>
        {@render toolbarRow()}
      </div>
    {/if}
    <!-- The pill is the field: its edge carries focus, the input inside it
         draws none. The clear button sits over the text's right end so the
         pill keeps one height whether or not there is a query. The contents
         toggle is one icon at the pill's right end, so the pill is one row at
         every rail width, the 264px sidebar included. -->
    <div class="file-tree-filter-pill relative flex items-center gap-1.5 bg-background border border-edge rounded-full pl-2.5 pr-1 py-0.5 focus-within:border-(--field-focus-edge) transition-colors">
      <Search size={12} class="pointer-events-none text-textMuted shrink-0" />
      <div class="relative flex-1 min-w-0">
        <input
          bind:this={fieldEl}
          type="text"
          value={fieldValue}
          oninput={handleFieldInput}
          onkeydown={handleFieldKeydown}
          onfocus={() => (queryFocused = true)}
          onblur={() => (queryFocused = false)}
          placeholder={fieldLabel}
          aria-label={fieldLabel}
          title={contentMode ? fieldLabel : QUERY_SYNTAX}
          spellcheck="false"
          class="file-tree-filter w-full min-w-0 bg-transparent text-xs text-textPrimary placeholder:text-faint {fieldValue ? 'pr-5' : ''} {contentMode ? 'font-mono' : ''}"
        />
        {#if fieldValue}
          <button
            type="button"
            onclick={clearField}
            aria-label={contentMode ? "Clear search" : "Clear filter"}
            title={contentMode ? "Clear search" : "Clear filter"}
            class="gp-icon-btn absolute right-0 top-1/2 -translate-y-1/2"
            data-size="sm"
          >
            <X size={11} />
          </button>
        {/if}
      </div>
      <button
        type="button"
        onclick={() => selectMode(toggledSearchMode(mode))}
        disabled={isBrowseFolder}
        aria-pressed={contentMode}
        aria-label={CONTENTS_TOGGLE_LABEL}
        title={isBrowseFolder ? "Content search is unavailable when browsing a plain folder" : contentsToggleTitle(mode)}
        class="gp-icon-btn shrink-0 rounded-full {contentMode ? 'text-accent bg-accent/15' : 'text-textMuted hover:text-textPrimary'} disabled:opacity-40 disabled:cursor-not-allowed"
        data-size="sm"
        data-explorer-contents-toggle
      >
        <TextSearch size={12} />
      </button>
    </div>

    <!--
      The grammar appears when someone is about to use it and costs nothing at
      rest. As a permanent caption it spent ~21px of a 288px rail on a line
      most users read once; as a placeholder before that, it was truncated
      mid-token and could not be read even once.
    -->
    {#if contentMode}
      <!-- Contents mode: the query has no grammar to teach, and its options and
           honesty notes sit with the results below. -->
    {:else if externalPathIntent}
      {@const probe = externalTarget}
      {@const target = probe?.target ?? null}
      <div class="space-y-1" data-testid="explorer-path-suggestion">
        {#if probe?.status === "resolved" && target && !target.exists}
          <div
            role="status"
            data-testid="explorer-path-missing"
            class="px-2 py-1.5 rounded-lg border border-warn/35 bg-warn/10 text-meta text-warn space-y-1"
          >
            <div class="flex items-center gap-1.5">
              <AlertCircle size={12} class="shrink-0" />
              <span class="font-medium">Path not found</span>
            </div>
            <div class="text-micro text-textMuted font-mono truncate" title={target.canonicalPath}>
              {target.canonicalPath}
            </div>
            {#if target.folderPath}
              <button
                type="button"
                data-testid="explorer-path-ancestor"
                disabled={pathOpening}
                onclick={() => void submitExternalPath(target.folderPath)}
                class="gp-btn w-full justify-between text-micro"
                data-size="sm"
              >
                <span class="truncate">Open nearest folder {displayName(target.folderPath)}</span>
                <CornerDownLeft size={10} class="shrink-0 opacity-70" />
              </button>
            {/if}
          </div>
        {:else if probe?.status === "error"}
          <div role="alert" data-testid="explorer-path-error" class="px-2 py-1.5 rounded-lg border border-danger/35 bg-danger/10 text-meta text-danger flex items-start gap-1.5">
            <AlertCircle size={12} class="shrink-0 mt-0.5" />
            <span class="wrap-break-word">{probe.error}</span>
          </div>
        {:else}
          <button
            type="button"
            data-testid="explorer-path-action"
            disabled={pathOpening}
            onclick={() => void submitExternalPath()}
            class="w-full text-left px-2 py-1.5 rounded-lg border border-accent/35 bg-accent/10 hover:bg-accent/15 transition-colors flex items-center gap-2 min-w-0 disabled:opacity-60"
            title={target?.canonicalPath ?? externalPathIntent.rawPath}
          >
            {#if target?.gitRoot}
              <FolderGit2 size={13} class="text-accent shrink-0" />
            {:else}
              <FolderOpen size={13} class="text-accent shrink-0" />
            {/if}
            <div class="flex-1 min-w-0">
              <div class="text-meta font-medium text-textPrimary truncate">
                {#if pathOpening}
                  Opening…
                {:else if target?.gitRoot}
                  Open repository {displayName(target.gitRoot)}
                {:else if target?.folderPath}
                  Open folder {displayName(target.folderPath)}
                {:else}
                  Open path {externalPathIntent.displayName}…
                {/if}
              </div>
              <div class="text-micro text-textMuted font-mono truncate">
                {#if target?.gitRoot && target.targetKind === "file" && target.relativeToGitRoot}
                  and open {target.relativeToGitRoot}
                {:else if target && !target.gitRoot && target.targetKind === "file" && target.fileName}
                  and open {target.fileName}
                {:else if target?.folderPath}
                  {target.folderPath}
                {:else}
                  {externalPathIntent.displayFolder || externalPathIntent.rawPath}
                {/if}
              </div>
            </div>
            <span
              class="px-1 py-0.5 rounded border border-edge bg-background/80 text-micro font-mono text-textMuted shrink-0 inline-flex items-center"
              aria-hidden="true"
            >
              <CornerDownLeft size={10} />
            </span>
          </button>
        {/if}
        {#if pathActionError}
          <p role="alert" data-testid="explorer-path-action-error" class="text-meta text-danger px-1">
            {pathActionError}
          </p>
        {/if}
      </div>
    {:else if parsedQuery.error}
      <p role="alert" class="text-meta text-danger px-1">{parsedQuery.error}</p>
    {:else if filterTruncated}
      <p class="text-meta text-warn px-1">
        Filter stopped at its time budget — showing partial results. Narrow the pattern.
      </p>
    {:else if queryFocused}
      <p class="text-meta text-faint px-1.5 leading-snug">{QUERY_SYNTAX}</p>
    {/if}

    <!--
      Status scopes. Each chip is as wide as its content and the row wraps,
      so four scopes never squeeze into one line and none is clipped (they
      used to stretch with flex-1 and truncate). The word joins the mark and
      count once the rail is wide enough to give it room; below that the name
      still reaches keyboard and screen-reader users through the accessible
      label, and the mouse through the tooltip.
    -->
    {#if anyChanges && !contentMode}
      <div class="flex flex-wrap items-center gap-1" role="group" aria-label="Filter by working-tree status">
        <button
          type="button"
          onclick={() => (statusFilter = "all")}
          aria-pressed={statusFilter === "all"}
          title="Show all files"
          class="gp-chip shrink-0 {statusFilter === 'all' ? 'font-semibold' : ''}"
          data-tone={statusFilter === "all" ? "accent" : "neutral"}
          data-kind="count"
        >All</button>
        {#each STATUS_SCOPES as scope (scope.id)}
          {@const count = statusCounts[scope.id]}
          {#if count > 0}
            <button
              type="button"
              onclick={() => (statusFilter = statusFilter === scope.id ? "all" : scope.id)}
              aria-pressed={statusFilter === scope.id}
              aria-label="{scope.label} ({count})"
              title="{scope.label} ({count})"
              class="gp-chip shrink-0 gap-1 font-mono {statusFilter === scope.id
                ? 'font-semibold ring-1 ring-inset ring-current'
                : ''}"
              data-tone={scope.tone}
              data-kind="count"
            >
              <span class="font-semibold" aria-hidden="true">{scope.mark}</span>
              <span class="tabular-nums">{count}</span>
              <span class="font-sans @max-[16rem]:hidden" aria-hidden="true">{scope.label}</span>
            </button>
          {/if}
        {/each}
      </div>
    {/if}

    {#if filtersOpen && !contentMode}
      <div id="file-tree-filters" class="space-y-1.5 pt-0.5">
        <label class="flex items-center gap-1.5">
          <span class="text-meta text-textMuted shrink-0">Sort</span>
          <select bind:value={sortOrder} class="gp-select flex-1">
            <option value="name-asc">Name, A to Z</option>
            <option value="name-desc">Name, Z to A</option>
            <option value="status">Git status</option>
            <option value="churn">Lines changed</option>
          </select>
        </label>

        {#if availableExts.length > 0}
          <div class="flex flex-wrap items-center gap-1" role="group" aria-label="Filter by file type">
            {#each availableExts as ext (ext)}
              <button
                type="button"
                onclick={() => (selectedExt = selectedExt === ext ? null : ext)}
                aria-pressed={selectedExt === ext}
                class="gp-chip font-mono {selectedExt === ext ? 'font-semibold' : ''}"
                data-tone={selectedExt === ext ? "accent" : "neutral"}
                data-kind="count"
              >{ext.replace('.', '')}</button>
            {/each}
          </div>
        {/if}
      </div>
    {/if}
  </div>

  <!-- Contents mode swaps the tree for the search results beneath the same
       field. The tree is hidden, not unmounted, so its folds, filter and
       scroll position survive a search. -->
  <div class="flex-1 min-h-0 flex flex-col" class:hidden={contentMode}>
  {#if errorMsg && hasLoaded}
    <div
      role="status"
      data-testid="file-tree-stale"
      class="gp-notice shrink-0 text-meta"
      data-tone="warn"
    >
      <div class="flex items-center justify-between gap-2">
        <span>{describeFailure({ verb: "refresh", object: "the file list" }, errorMsg).headline} Showing the last successful listing.</span>
        <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => { if (effectiveRepoPath) void loadFiles(effectiveRepoPath, true, isBrowseFolder); }}>Try again</button>
      </div>
      <div class="text-textMuted truncate" title={errorMsg}>{errorMsg}</div>
    </div>
  {/if}

  <!-- Main Tree Viewport -->
  <div
    class="flex-1 min-h-0 relative"
    role="tree"
    aria-label="Workspace files"
    aria-multiselectable="true"
    aria-activedescendant={selectedIndex >= 0 && selectedIndex < rows.length
      ? treeItemId(rows[selectedIndex])
      : undefined}
    tabindex="0"
    onfocus={() => {
      if (selectedIndex < 0 && rows.length > 0) selectedIndex = 0;
    }}
    onkeydown={handleKeydown}
  >
    {#if isLoading && !hasLoaded}
      <div class="p-3 space-y-1 overflow-hidden h-full">
        <Skeleton variant="tree-row" count={14} />
      </div>
    {:else if errorMsg && !hasLoaded}
      <div class="h-full flex flex-col items-center justify-center gap-2 text-xs p-4 text-center">
        <span class="font-medium text-danger">{describeFailure({ verb: "list", object: "the files" }, errorMsg).headline}</span>
        <span class="text-textMuted">{errorMsg}</span>
        <button type="button" class="gp-btn" data-size="sm" onclick={() => { if (effectiveRepoPath) void loadFiles(effectiveRepoPath, true, isBrowseFolder); }}>Try again</button>
      </div>
    {:else if rows.length === 0}
      {#if externalPathIntent}
        <EmptyState
          icon={FolderOpen}
          title="External path"
          hint="Press Enter or click the path action above to open this folder or file."
        />
      {:else}
        <EmptyState
          icon={Search}
          title={isFiltering ? "No matching files" : isBrowseFolder ? "Folder is empty" : "Workspace is empty"}
          hint={isFiltering ? "Try clearing or relaxing your search/status filter." : isBrowseFolder ? "No files detected in this folder." : "No files detected in this repository."}
        />
      {/if}
    {:else}
      <div bind:this={containerEl} class="h-full">
        <VirtualList
          items={rows}
          rowHeight={ROW_HEIGHT}
          overscan={OVERSCAN}
          contentWidth
          bind:scrollTop
          scrollCue
          class="h-full"
        >
          {#snippet row(r, index)}
            {#if r}
              {@const isOpen = effectiveSelected === r.path}
              {@const isPicked = picked.has(r.key)}
              {@const agentEdit = r.kind === "file" ? agentEdits.files.get(r.path) : undefined}
              {@const isCursor = rows[selectedIndex]?.key === r.key}
              {@const status = r.kind === "file" ? statusMap.get(r.path) : null}
              {@const changeKind = classifyFileChange(status)}
              {@const dirtyCount = r.kind === "dir" ? (dirtyDirs.get(r.path) ?? 0) : 0}
              <div
                id={treeItemId(r)}
                role="treeitem"
                tabindex="-1"
                draggable="true"
                aria-selected={picked.size > 0 ? isPicked : isOpen}
                aria-level={r.depth + 1}
                aria-setsize={rows.length}
                aria-posinset={index + 1}
                aria-expanded={r.kind === "dir" ? !isCollapsed(r.path) : undefined}
                ondragstart={(e) => {
                  startFileDrag(e.dataTransfer, terminalDropZones, effectiveRepoPath ?? "", [{ path: r.path, kind: r.kind }]);
                }}
                ondragend={() => {
                  terminalDropZones.endInAppDrag();
                }}
                onclick={(e) => handleRowClick(r, index, e)}
                ondblclick={(e) => { if (r.kind === "file" && !e.shiftKey && !e.ctrlKey && !e.metaKey) pinFile(r.path); }}
                onkeydown={(e) => { if (e.key === "Enter") rowAction(r); }}
                oncontextmenu={(e) => openContextMenu(r, e)}
                style="height: {ROW_HEIGHT}px;"
                class="relative flex items-center gap-1 w-max min-w-full pr-1.5 text-left cursor-pointer group transition-colors {isPicked
                  ? 'bg-accent/25 text-textPrimary'
                  : isOpen
                  ? 'bg-accent/15 text-textPrimary'
                  : isCursor
                    ? 'bg-surfaceHover text-textPrimary'
                    : 'hover:bg-surfaceHover/70 text-textPrimary/90'} {isCursor && !isOpen
                  ? 'ring-1 ring-inset ring-accent/40'
                  : ''}"
                title={r.path}
              >
                <!--
                  The height is stated, not inherited. VirtualList places row
                  n at n * rowHeight and renders the snippet with no sizing
                  wrapper, so a row whose content happens to measure something
                  else drifts out of its slot — which is exactly what the
                  previous `h-full` did the moment the density switch moved
                  ROW_HEIGHT off the 24px the old padding happened to produce.

                  Depth is drawn, not padded. Indent guides make a fifth-level
                  file traceable to its folder; the old rail only shifted the
                  row right and left the reader counting pixels. The bar and
                  the guides are both `inset` so neither adds to the box —
                  selection used to come with `border-l-2`, which widened the
                  row and nudged every glyph in it 2px sideways.

                  The name is one line and the row is as wide as that line.
                  A shrinking `truncate` child used to keep its content width
                  and paint the tail of `verdict.schema.json` through the
                  status marks. The list scrolls sideways to the rest of the
                  name instead.
                -->
                {#if isOpen}
                  <span class="absolute inset-y-0 left-0 w-0.5 bg-accent" aria-hidden="true"></span>
                {/if}
                {#each { length: r.depth } as _, level (level)}
                  <span
                    class="absolute inset-y-0 w-px bg-edgeSoft pointer-events-none"
                    style="left: {INDENT_BASE + level * INDENT_STEP}px;"
                    aria-hidden="true"
                  ></span>
                {/each}

                <div
                  class="flex items-center gap-1.5 shrink-0"
                  style="padding-left: {INDENT_BASE + r.depth * INDENT_STEP}px;"
                >
                  {#if r.kind === "dir"}
                    {#if isCollapsed(r.path)}
                      <ChevronRight size={12} class="shrink-0 text-textMuted" />
                      <Folder size={13} class="shrink-0 text-warn/80" />
                    {:else}
                      <ChevronDown size={12} class="shrink-0 text-textMuted" />
                      <FolderOpen size={13} class="shrink-0 text-warn" />
                    {/if}
                    <span class="whitespace-nowrap text-textPrimary font-medium">{r.name}</span>
                    {#if dirtyCount > 0}
                      <!-- A collapsed folder says how much it is hiding, not
                           merely that it hides something. -->
                      <span
                        class="gp-chip shrink-0 font-mono"
                        data-tone="warn"
                        data-kind="count"
                        title="{dirtyCount} changed {dirtyCount === 1 ? 'file' : 'files'} inside"
                      >{dirtyCount}</span>
                    {/if}
                  {:else}
                    <span class="w-3 shrink-0" aria-hidden="true"></span>
                    <LanguageLogo filePath={r.path} size={14} class="shrink-0" />
                    <span class="whitespace-nowrap {isOpen ? 'text-accent font-semibold' : status ? 'text-textPrimary' : 'text-textPrimary/80'}">
                      {#each highlightMatches(r.name, debouncedQuery) as chunk, i (`${i}:${chunk.matched}:${chunk.text}`)}{#if chunk.matched}<mark class="bg-accent/30 text-textPrimary rounded-sm font-semibold">{chunk.text}</mark>{:else}{chunk.text}{/if}{/each}
                    </span>
                  {/if}
                </div>

                <!-- Right: Git Status Badge & Churn -->
                <div class="ml-auto flex items-center gap-1 shrink-0 pl-2">
                  {#if agentEdit}
                    <span
                      class="gp-chip shrink-0"
                      data-tone="info"
                      data-kind="count"
                      data-testid="agent-edit-marker"
                      title={editTitle(agentEdit)}
                    ><Bot size={10} aria-hidden="true" /><span>Agent</span></span>
                  {/if}
                  {#if status && changeKind !== "clean"}
                    <span class="px-1 py-0.5 text-micro font-semibold rounded {statusBadgeClass(changeKind)}">{statusBadgeLabel(changeKind)}</span>
                    {@const churnTitle = understatedChurnTitle(status)}
                    <!-- A count the backend flagged as possibly understated
                         must not render identically to one it verified: the
                         tilde and amber say "at least this much". A flagged
                         row shows even at 0/0, which is what an uncounted
                         file (past the untracked budget, unreadable) carries. -->
                    {#if status.additions > 0 || status.deletions > 0 || churnTitle}
                      <span
                        class="text-micro font-mono {churnTitle ? 'text-warn' : 'text-ok'}"
                        title={churnTitle}>{churnTitle ? "~" : ""}+{status.additions}</span>
                      <span
                        class="text-micro font-mono {churnTitle ? 'text-warn' : 'text-danger'}">-{status.deletions}</span>
                    {/if}
                  {/if}

                  <button
                    type="button"
                    tabindex="-1"
                    onclick={(e) => { e.stopPropagation(); openContextMenu(r, e); }}
                    aria-label={`Actions for ${r.path}`}
                    class="opacity-0 group-hover:opacity-100 focus-visible:opacity-100 p-0.5 rounded hover:bg-surface text-textMuted hover:text-textPrimary transition-opacity"
                    title="Actions"
                  >
                    <MoreVertical size={11} />
                  </button>
                </div>
              </div>
            {/if}
          {/snippet}
        </VirtualList>
      </div>
    {/if}
  </div>
  </div>

  <div class="flex-1 min-h-0 flex flex-col" class:hidden={!contentMode}>
    {@render contents?.()}
  </div>
</div>

<!-- Context Menu Popover -->
{#if contextMenuRow && menuAnchor}
  {@const row = contextMenuRow}
  {@const status = row.kind === "file" ? statusMap.get(row.path) : null}
  <div
    bind:this={menuEl}
    use:portal={"body"}
    use:popover={dismissal} out:popoverExit
    data-file-tree-menu
    role="menu"
    aria-label={`File actions for ${row.path}`}
    tabindex="-1"
    onkeydown={handleMenuKeydown}
    class="fixed min-w-52 max-h-[calc(100vh-1rem)] overflow-y-auto gp-menu gp-pop text-xs text-textPrimary py-1"
    style="z-index: {LAYERS.MENU}"
  >
    {#if picked.has(row.key) && pickedRows.length > 1}
      {@const pickedFiles = pickedRows.filter((candidate) => candidate.kind === "file")}
      <!-- Only what works on every picked row. An action on one file among
           several picked would not say which file it means. -->
      <div class="px-2.5 py-1 text-micro text-textMuted font-semibold">{pickedRows.length} selected</div>
      <div class="gp-menu-sep" role="separator"></div>
      {#if canSend}
        <button type="button" role="menuitem" class="gp-menu-item" onclick={() => void sendToAgent(pickedRows)}>
          <Send size={13} class="text-accent" />
          <span>Send {pickedRows.length} items to agent</span>
        </button>
        {#if pickedFiles.length > 0}
          <button type="button" role="menuitem" class="gp-menu-item" onclick={() => void addToContextTray(pickedFiles)}>
            <ListPlus size={13} class="text-accent" />
            <span>Add {pickedFiles.length === 1 ? "1 file" : `${pickedFiles.length} files`} to context tray</span>
          </button>
        {/if}
      {/if}
      <button type="button" role="menuitem" class="gp-menu-item" onclick={() => void copyPath(pickedRows.map((candidate) => candidate.path).join("\n"))}>
        <Copy size={13} class="text-textMuted" />
        <span>Copy relative paths</span>
      </button>
      <button type="button" role="menuitem" class="gp-menu-item" onclick={() => { closeContextMenu({ restoreFocus: true }); clearPicked(); }}>
        <X size={13} class="text-textMuted" />
        <span>Clear selection</span>
      </button>
    {:else}
    <div class="px-2.5 py-1 text-micro text-textMuted font-mono truncate max-w-xs font-semibold">
      {row.path}
    </div>
    <div class="gp-menu-sep" role="separator"></div>

    {#if row.kind === "dir"}
      {#if !isBrowseFolder}
        <button type="button" role="menuitem" class="gp-menu-item" onclick={() => createNewFile(row.path)}>
          <FilePlus size={13} class="text-accent" />
          <span>New file in folder…</span>
        </button>
        <button type="button" role="menuitem" class="gp-menu-item" onclick={() => createNewFolder(row.path)}>
          <FolderPlus size={13} class="text-accent" />
          <span>New folder in folder…</span>
        </button>
        <div class="gp-menu-sep" role="separator"></div>
        <button type="button" role="menuitem" class="gp-menu-item" onclick={() => movePath(row)}>
          <PencilLine size={13} class="text-textMuted" />
          <span>Rename or move folder…</span>
        </button>
        <button type="button" role="menuitem" class="gp-menu-item text-danger" onclick={() => deletePath(row)}>
          <Trash2 size={13} />
          <span>Delete folder…</span>
        </button>
      {/if}
    {:else}
      {#if isHtmlFile(row.path)}
        <button
          type="button"
          role="menuitem"
          class="gp-menu-item"
          data-testid="file-ctx-html-preview"
          onclick={() => openHtmlInMode(row.path, "preview")}
        >
          <Eye size={13} class="text-accent" />
          <span>Open as Preview</span>
        </button>
        <button
          type="button"
          role="menuitem"
          class="gp-menu-item"
          data-testid="file-ctx-html-split"
          onclick={() => openHtmlInMode(row.path, "split")}
        >
          <Columns size={13} class="text-accent" />
          <span>Open Code &amp; Preview</span>
        </button>
        <button
          type="button"
          role="menuitem"
          class="gp-menu-item"
          data-testid="file-ctx-html-code"
          onclick={() => openHtmlInMode(row.path, "code")}
        >
          <FileCode size={13} class="text-textMuted" />
          <span>Open HTML Code</span>
        </button>
      {:else if isSvgFile(row.path)}
        <button
          type="button"
          role="menuitem"
          class="gp-menu-item"
          data-testid="file-ctx-svg-preview"
          onclick={() => openSvgInMode(row.path, "preview")}
        >
          <Eye size={13} class="text-accent" />
          <span>Open as Preview</span>
        </button>
        <button
          type="button"
          role="menuitem"
          class="gp-menu-item"
          data-testid="file-ctx-svg-split"
          onclick={() => openSvgInMode(row.path, "split")}
        >
          <Columns size={13} class="text-accent" />
          <span>Open Code &amp; Preview</span>
        </button>
        <button
          type="button"
          role="menuitem"
          class="gp-menu-item"
          data-testid="file-ctx-svg-code"
          onclick={() => openSvgInMode(row.path, "code")}
        >
          <FileCode size={13} class="text-textMuted" />
          <span>Open SVG Code</span>
        </button>
      {:else}
        <button type="button" role="menuitem" class="gp-menu-item" data-testid="file-ctx-open-code" onclick={() => openInCodeView(row.path)}>
          <FileCode size={13} class="text-accent" />
          <span>Open in Code</span>
        </button>
      {/if}
      {#if onOpenToSide && (!isBrowseFolder || supportsBrowseFolder)}
        <button type="button" role="menuitem" class="gp-menu-item" onclick={() => { onOpenToSide(row.path); closeContextMenu(); }}>
          <Columns size={13} class="text-textMuted" />
          <span>Open to the side</span>
        </button>
      {/if}
      {#if onOpenChanges && status && classifyFileChange(status) !== "clean"}
        <button type="button" role="menuitem" class="gp-menu-item" onclick={() => { onOpenChanges(row.path); closeContextMenu(); }}>
          <FileDiff size={13} class="text-info" />
          <span>Open changes</span>
        </button>
      {/if}
      {#if !isBrowseFolder}
        <button type="button" role="menuitem" class="gp-menu-item" onclick={() => openInExternalEditor(row.path)}>
          <SquareArrowOutUpRight size={13} class="text-textMuted" />
          <span>Open in editor</span>
        </button>
        <button type="button" role="menuitem" class="gp-menu-item" data-testid="file-ctx-open-dock" onclick={() => openInDock(row.path, "tab")}>
          <SquareTerminal size={13} class="text-textMuted" />
          <span>Open in the dock</span>
        </button>
        <button type="button" role="menuitem" class="gp-menu-item" data-testid="file-ctx-open-dock-split" onclick={() => openInDock(row.path, "split")}>
          <Columns size={13} class="text-textMuted" />
          <span>Open beside the terminal</span>
        </button>

        {#if status}
          {#if status.is_staged}
            <button type="button" role="menuitem" class="gp-menu-item text-warn" onclick={() => unstageFile(row.path)}>
              <Undo2 size={13} />
              <span>Unstage changes</span>
            </button>
          {/if}
          {#if hasUnstagedChanges(status)}
            <button type="button" role="menuitem" class="gp-menu-item text-ok" onclick={() => stageFile(row.path)}>
              <Check size={13} />
              <span>Stage file</span>
            </button>
            {#if isUntrackedStatusCode(status.status_code)}
              <button type="button" role="menuitem" class="gp-menu-item" onclick={() => intentToAddFile(row.path)}>
                <FilePlus size={13} class="text-info" />
                <span>Mark intent to add</span>
              </button>
            {/if}
            <button type="button" role="menuitem" class="gp-menu-item text-danger" onclick={() => discardFile(row.path)}>
              <Undo2 size={13} />
              <span>Discard changes…</span>
            </button>
          {/if}
        {/if}
        {#if !isOverrideRepo && (!status || !isUntrackedStatusCode(status.status_code))}
          <button type="button" role="menuitem" class="gp-menu-item" onclick={() => setExecutableMode(row.path, true)}>
            <SquareTerminal size={13} class="text-textMuted" />
            <span>Make executable (+x)</span>
          </button>
          <button type="button" role="menuitem" class="gp-menu-item" onclick={() => setExecutableMode(row.path, false)}>
            <FileCode size={13} class="text-textMuted" />
            <span>Remove executable (-x)</span>
          </button>
        {/if}

        {#if !isOverrideRepo}
          {@const rowFlagged = flaggedByPath.get(row.path)}
          {@const isUntracked = Boolean(status && isUntrackedStatusCode(status.status_code))}
          <div class="gp-menu-sep" role="separator"></div>

          <button
            type="button"
            role="menuitem"
            class="gp-menu-item"
            data-testid="file-ctx-assume-unchanged"
            disabled={isUntracked}
            title={isUntracked
              ? "Git index flags apply only to tracked files"
              : rowFlagged?.assume_unchanged
                ? "Clear --assume-unchanged on this tracked file"
                : "Mark this tracked file as --assume-unchanged"}
            onclick={() =>
              void toggleIndexFlag(
                row.path,
                rowFlagged?.assume_unchanged ? "no-assume-unchanged" : "assume-unchanged",
              )}
          >
            <EyeOff size={13} class="text-textMuted" />
            <span>{rowFlagged?.assume_unchanged ? "Clear assume-unchanged" : "Assume unchanged"}</span>
          </button>
          <button
            type="button"
            role="menuitem"
            class="gp-menu-item"
            data-testid="file-ctx-skip-worktree"
            disabled={isUntracked}
            title={isUntracked
              ? "Git index flags apply only to tracked files"
              : rowFlagged?.skip_worktree
                ? "Clear --skip-worktree on this tracked file"
                : "Mark this tracked file as --skip-worktree"}
            onclick={() =>
              void toggleIndexFlag(
                row.path,
                rowFlagged?.skip_worktree ? "no-skip-worktree" : "skip-worktree",
              )}
          >
            <Lock size={13} class="text-textMuted" />
            <span>{rowFlagged?.skip_worktree ? "Clear skip-worktree" : "Skip worktree"}</span>
          </button>

          <div class="gp-menu-sep" role="separator"></div>

          <button type="button" role="menuitem" class="gp-menu-item" onclick={() => { repoStore.selectFilePath(row.path); repoStore.setActiveTab('history', 'diff'); closeContextMenu(); }}>
            <Layers size={13} class="text-info" />
            <span>View in diff tab</span>
          </button>
          <button type="button" role="menuitem" class="gp-menu-item" onclick={() => { repoStore.selectFilePath(row.path); repoStore.setActiveTab('code', 'blame'); closeContextMenu(); }}>
            <GitCommit size={13} class="text-accent" />
            <span>View Git blame</span>
          </button>
        {/if}

        <div class="gp-menu-sep" role="separator"></div>

        <button type="button" role="menuitem" class="gp-menu-item" onclick={() => movePath(row)}>
          <PencilLine size={13} class="text-textMuted" />
          <span>Rename or move…</span>
        </button>
        <button type="button" role="menuitem" class="gp-menu-item text-danger" onclick={() => deletePath(row)}>
          <Trash2 size={13} />
          <span>Delete file…</span>
        </button>
      {/if}
    {/if}

    {#if canSend}
      <div class="gp-menu-sep" role="separator"></div>
      <button type="button" role="menuitem" class="gp-menu-item" onclick={() => void sendToAgent([row])}>
        <Send size={13} class="text-accent" />
        <span>{row.kind === "dir" ? "Send folder to agent" : "Send file to agent"}</span>
      </button>
      {#if row.kind === "file"}
        <button type="button" role="menuitem" class="gp-menu-item" onclick={() => void addToContextTray([row])}>
          <ListPlus size={13} class="text-accent" />
          <span>Add to context tray</span>
        </button>
      {/if}
    {/if}

    {#if !isBrowseFolder || row.kind !== "dir"}
      <div class="gp-menu-sep" role="separator"></div>
    {/if}

    <button type="button" role="menuitem" class="gp-menu-item" onclick={() => void copyPath(row.path)}>
      <Copy size={13} class="text-textMuted" />
      <span>Copy relative path</span>
    </button>

    {#if effectiveRepoPath}
      <button type="button" role="menuitem" class="gp-menu-item" onclick={() => void copyPath(`${effectiveRepoPath.replace(/[\\/]+$/, "")}/${row.path}`)}>
        <Copy size={13} class="text-textMuted" />
        <span>Copy full path</span>
      </button>
    {/if}

    {#if !isBrowseFolder}
      <button type="button" role="menuitem" class="gp-menu-item" onclick={() => openInSystem(row.path)}>
        <ExternalLink size={13} class="text-textMuted" />
        <span>Open with default app</span>
      </button>
    {/if}
    <button type="button" role="menuitem" class="gp-menu-item" onclick={() => revealInFinder(row.path)}>
      <FolderOpen size={13} class="text-textMuted" />
      <span>Reveal in file manager</span>
    </button>
    {/if}
  </div>
{/if}

<style>
  /*
   * The pill's focus-within edge is the only focus chrome. app.css no longer
   * rings a text box being typed in, but this input still cancels any ring,
   * outline or fill outright, so a later global focus rule cannot draw a
   * rectangle inside the rounded pill. Forced colours drop box-shadow and
   * author border colours, so the same pill, not the input, keeps a real
   * outline there.
   *
   * WKWebView ignores `color` on form controls in a transparent window; the
   * fill colour is what paints typed text and the placeholder (as gp-field).
   */
  .file-tree-filter {
    -webkit-text-fill-color: rgb(var(--c-text));
  }
  .file-tree-filter::placeholder {
    -webkit-text-fill-color: rgb(var(--c-text-faint));
  }
</style>
