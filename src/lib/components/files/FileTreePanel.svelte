<script lang="ts">
  import { getContext, tick, untrack, type Snippet } from "svelte";
  import {
    FILE_TREE_COLUMN_RESIZE_KEY,
    type FileTreeColumnResizeContext,
  } from "../../files/fileTreeColumnContext";
  import { densityStore } from "../../stores/densityStore";
  import { rowHeight } from "../../ui/density";
  import { currentRepoPath, repoStore, type FileStatus } from "../../stores/repoStore";
  import { currentHeadTip } from "../../stores/headTip";
  import { invoke } from "../../ipc/invoke";
  import { evictDocuments, remapDocuments } from "../../files/openDocuments";
  import { listFolderFiles } from "../../files/repoListing";
  import {
    getTreeWindow,
    queryWorkspaceFiles,
    toggleTreeDir,
    type TreeFileStatusInput,
    type TreeRowDto,
  } from "../../files/workspaceTreeClient";
  import { rowIndexToScrollTop, type VirtualWindow } from "../../dom/virtualWindow";
  import {
    CircleAlert,
    ArrowLeft,
    ChevronDown,
    ChevronRight,
    CornerDownLeft,
    Folder,
    FolderGit2,
    FolderOpen,
    Search,
    FilePlus,
    FolderPlus,
    Copy,
    ExternalLink,
    GitCommitHorizontal,
    Layers,
    FileCode,
    Eye,
    Columns2,
    EllipsisVertical,
    Check,
    Undo2,
    ArrowsToAxisDashedHorizontal,
    SlidersHorizontal,
    X,
    PencilLine,
    Trash,
    TextSearch,
    SquareArrowUpRightExit,
  } from "@lucide/svelte";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { debounce } from "../../async/debounce";
  import { formatError } from "../../ui/formatError";
  import { accessibleName } from "../../ui/accessibleName";
  import { describeError } from "../../ui/copy/describeFailure";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import { highlightMatches } from "../../branches/groupBranches";
  import {
    parentDirectoryRowIndex,
    type FileRow,
  } from "../../files/fileTree";
  import {
    classifyExplorerPathInput,
    parseFileQuery,
  } from "../../files/fileQuery";
  import {
    clearExplorerBrowseFolder,
    explorerBrowseFolder,
    resolvePathTarget,
    setExplorerBrowseFolder,
    syncBrowseFolderWithRepo,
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
    statusBadgeClass,
    statusBadgeLabel,
    statusPathKey,
    summarizeStatuses,
  } from "../../files/fileStatus";
  import { copyText } from "../../desktop/clipboard";
  import { openInDefaultApp, revealInFileManager } from "../../desktop/openInShell";
  import { openInPreferredEditor, reportEditorFailure } from "../../desktop/openInEditor";
  import { askConfirm, askText } from "../../stores/modalStore";
  import { reportFailure } from "../../stores/mutationOutcome";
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
  import AccessibleTree from "../a11y/AccessibleTree.svelte";
  import ScrollCue from "../ScrollCue.svelte";
  import EmptyState from "../EmptyState.svelte";
  import LanguageLogo from "../LanguageLogo.svelte";
  import { terminalDropZones } from "../../terminal/dropZoneRegistry";

  let {
    repoPath = null,
    onSelectFile,
    onPinFile,
    onPathMoved,
    onPathDeleted,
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
    onSelectFile?: (path: string) => void;
    onPinFile?: (path: string) => void;
    /** Called after a file or folder is renamed/moved so hosts can remap open tabs and selections. */
    onPathMoved?: (from: string, to: string, kind: "file" | "dir") => void;
    /** Called after a file or folder is deleted so hosts can close affected tabs and selections. */
    onPathDeleted?: (path: string, kind: "file" | "dir") => void;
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

  const columnResizeAction = getContext<FileTreeColumnResizeContext | undefined>(FILE_TREE_COLUMN_RESIZE_KEY);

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

  // Windowed viewport state served by Rust WorkspaceTreeService.
  // Million-file monorepos never materialize a full path array in JS.
  const WINDOW_PREFETCH = 80;
  let windowOffset = $state(0);
  let windowRows = $state.raw<readonly TreeRowDto[]>([]);
  let totalRows = $state(0);
  let totalFiles = $state(0);
  let availableExts = $state.raw<readonly string[]>([]);
  let allCollapsed = $state(false);
  let backendQueryError = $state<string | null>(null);
  let filterTruncated = $state(false);
  let viewportStart = 0;
  let viewportEnd = 120;
  let viewportHeightPx = 0;
  let treeQuerySeq = 0;
  let isLoading = $state(false);
  let errorMsg = $state<string | null>(null);
  /**
   * A listing of the current repository has succeeded. Until then the tree has
   * nothing to show and says so with a skeleton or an error; afterwards a
   * re-list (an agent writing files, a commit) refreshes in place, and a failed
   * one keeps the last rows under a banner that labels them stale.
   */
  let hasLoaded = $state(false);
  /** The repository `windowRows` was listed for, so a switch never shows its rows. */
  let listedRepo: string | null = null;
  let inflight: AsyncGuard | null = null;

  let query = $state("");
  let debouncedQuery = $state("");
  let statusFilter = $state<StatusFilter>("all");
  let sortOrder = $state<SortOrder>("name-asc");
  let selectedExt = $state<string | null>(null);
  let filtersPinned = $state(false);
  let queryFocused = $state(false);

  let selectedIndex = $state<number>(-1);
  let locatePath = $state<string | null>(null);

  function rowAt(index: number): TreeRowDto | undefined {
    if (index < windowOffset || index >= windowOffset + windowRows.length) return undefined;
    return windowRows[index - windowOffset];
  }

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
  let overrideStatuses = $state.raw<readonly FileStatus[]>([]);
  let overrideStatusGuard: AsyncGuard | null = null;

  async function loadOverrideStatuses(repo: string) {
    overrideStatusGuard?.cancel();
    const guard = createAsyncGuard();
    overrideStatusGuard = guard;
    try {
      const next = await invoke<FileStatus[]>("cmd_get_status", { repoPath: repo });
      if (!guard.isLive()) return;
      overrideStatuses = Array.isArray(next) ? next : EMPTY_STATUSES;
    } catch {
      if (!guard.isLive()) return;
      overrideStatuses = EMPTY_STATUSES;
    }
  }

  $effect(() => {
    const repo = effectiveRepoPath;
    const override = isOverrideRepo;
    const folderMode = isBrowseFolder;
    untrack(() => {
      if (!override || folderMode || !repo) {
        overrideStatusGuard?.cancel();
        overrideStatusGuard = null;
        overrideStatuses = EMPTY_STATUSES;
        return;
      }
      void loadOverrideStatuses(repo);
    });
  });

  const effectiveStatuses = $derived(
    isBrowseFolder ? EMPTY_STATUSES : isOverrideRepo ? overrideStatuses : statuses,
  );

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

  let dirtyDirs = $derived.by(() => dirtyAncestorCounts(effectiveStatuses));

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

  function exitBrowseFolder() {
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
    locatePath = clean;
    const repo = effectiveRepoPath;
    if (!repo) return;
    void toggleTreeDir(repo, "reveal-path", clean).then(() => {
      if (effectiveRepoPath === repo) {
        void fetchTreeWindow(repo, false, isBrowseFolder, viewportStart, Math.max(120, viewportEnd - viewportStart + WINDOW_PREFETCH));
      }
    }).catch(() => {});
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
      listedRepo = null;
      hasLoaded = false;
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
    if (fileName) {
      if (line !== null) requestReveal(fileName, line, column);
      chooseFile(fileName);
    }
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
            if (intent.line !== null) {
              requestReveal(target.relativeToGitRoot, intent.line, intent.column);
            }
            chooseFile(target.relativeToGitRoot);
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
    for (const row of windowRows) {
      if (row.kind !== "file") continue;
      if (row.path === relativePath) return row.path;
      if (pathOpts.caseInsensitive && row.path.toLowerCase() === relativePath.toLowerCase()) {
        return row.path;
      }
    }
    return null;
  }

  function findExactListedDir(relativePath: string): string | null {
    const clean = relativePath.replace(/^\/+|\/+$/g, "");
    if (!clean) return null;
    for (const row of windowRows) {
      if (row.kind === "dir") {
        if (row.path === clean) return row.path;
        if (pathOpts.caseInsensitive && row.path.toLowerCase() === clean.toLowerCase()) {
          return row.path;
        }
      }
    }
    const prefix = `${clean}/`;
    const match = windowRows.find((candidate) =>
      pathOpts.caseInsensitive
        ? candidate.path.toLowerCase().startsWith(prefix.toLowerCase())
        : candidate.path.startsWith(prefix),
    );
    if (!match) return null;
    return match.path.slice(0, clean.length);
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
        if (pathIntent.line !== null) {
          requestReveal(exactFile, pathIntent.line, pathIntent.column);
        }
        clearNames();
        chooseFile(exactFile);
        return;
      }
      const exactDir = findExactListedDir(pathIntent.relativePath);
      if (exactDir) {
        clearNames();
        openDirectoryInTree(exactDir);
        return;
      }
    }
    const activeRow = rowAt(selectedIndex);
    if (activeRow) {
      rowAction(activeRow);
      return;
    }
    if (totalRows === 1 && windowRows.length === 1) {
      rowAction(windowRows[0]);
      return;
    }
    const repo = effectiveRepoPath;
    if (repo && query.trim().length > 0) {
      const submittedQuery = query;
      const submittedIntent = pathIntent;
      void queryWorkspaceFiles(repo, submittedQuery, 2).then((res) => {
        if (effectiveRepoPath !== repo || query !== submittedQuery) return;
        if (res.files.length === 1) {
          if (submittedIntent?.line != null) {
            requestReveal(res.files[0], submittedIntent.line, submittedIntent.column);
          }
          chooseFile(res.files[0]);
        }
      }).catch(() => {});
    }
  }

  let treeStatuses = $derived.by<TreeFileStatusInput[]>(() =>
    effectiveStatuses.map((s) => ({
      path: s.path,
      status_code: s.status_code,
      is_staged: s.is_staged,
      is_conflicted: s.is_conflicted,
      additions: s.additions,
      deletions: s.deletions,
    })),
  );

  async function fetchTreeWindow(
    repo: string,
    forceReload: boolean,
    folderMode: boolean,
    offset: number,
    limit: number,
  ) {
    inflight?.cancel();
    const guard = createAsyncGuard();
    inflight = guard;
    const seq = ++treeQuerySeq;
    const cancelToken = `file-tree:${repo}`;
    if (repo !== listedRepo) {
      windowOffset = 0;
      windowRows = [];
      totalRows = 0;
      totalFiles = 0;
      availableExts = [];
      allCollapsed = false;
      backendQueryError = null;
      filterTruncated = false;
      hasLoaded = false;
    }
    if (!hasLoaded || forceReload) {
      isLoading = true;
    }
    errorMsg = null;
    try {
      const res = await getTreeWindow({
        repo_path: repo,
        folder_mode: folderMode,
        force_reload: forceReload,
        query: debouncedQuery,
        status_filter: statusFilter,
        selected_ext: selectedExt,
        sort_order: sortOrder,
        statuses: treeStatuses,
        offset: Math.max(0, offset),
        limit: Math.max(60, limit),
        cancel_token: cancelToken,
      });
      if (!guard.isLive() || seq !== treeQuerySeq) return;
      windowOffset = Math.max(0, offset);
      windowRows = res.rows;
      totalRows = res.total_rows;
      totalFiles = res.total_files;
      availableExts = res.available_exts;
      allCollapsed = res.all_collapsed;
      backendQueryError = res.query_error;
      filterTruncated = res.truncated;
      listedRepo = repo;
      hasLoaded = true;
      if (
        folderMode &&
        activeBrowseFolder &&
        activeBrowseFolder.truncated !== res.folder_truncated
      ) {
        setExplorerBrowseFolder({
          ...activeBrowseFolder,
          truncated: res.folder_truncated,
        });
      }
    } catch (err: unknown) {
      if (!guard.isLive() || seq !== treeQuerySeq) return;
      errorMsg = formatError(err);
    } finally {
      if (guard.isLive() && seq === treeQuerySeq) isLoading = false;
    }
  }

  /**
   * `force` is for a caller that knows the tree changed behind the store's
   * back (this panel's own create, move and delete) or is retrying a failure.
   */
  async function loadFiles(repo: string, force = false, folderMode = false) {
    const start = Math.max(0, viewportStart - WINDOW_PREFETCH);
    const limit = Math.max(160, viewportEnd - viewportStart + WINDOW_PREFETCH * 2);
    await fetchTreeWindow(repo, force, folderMode, start, limit);
  }

  function handleWindowChange(win: VirtualWindow, vh: number) {
    viewportStart = win.start;
    viewportEnd = win.end;
    viewportHeightPx = vh;
    const repo = effectiveRepoPath;
    if (!repo || !hasLoaded || totalRows === 0) return;
    if (win.start < windowOffset || win.end > windowOffset + windowRows.length) {
      const nextOffset = Math.max(0, win.start - WINDOW_PREFETCH);
      const nextLimit = Math.max(160, win.end - win.start + WINDOW_PREFETCH * 2);
      void fetchTreeWindow(repo, false, isBrowseFolder, nextOffset, nextLimit);
    }
  }

  $effect(() => {
    return () => {
      inflight?.cancel();
      overrideStatusGuard?.cancel();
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

  let lastReloadRepo: string | null = null;
  let lastReloadHead: string | null = null;
  let lastReloadStatus = "";

  // No teardown: `loadFiles` cancels its predecessor itself, and unmount is
  // the effect above.
  $effect(() => {
    const repo = effectiveRepoPath;
    const folderMode = isBrowseFolder;
    const statusKey = statusMembership;
    const head = $currentHeadTip;
    untrack(() => {
      if (!repo) {
        inflight?.cancel();
        windowOffset = 0;
        windowRows = [];
        totalRows = 0;
        totalFiles = 0;
        availableExts = [];
        allCollapsed = false;
        backendQueryError = null;
        filterTruncated = false;
        listedRepo = null;
        lastReloadRepo = null;
        hasLoaded = false;
        errorMsg = null;
        isLoading = false;
        selectedIndex = -1;
        return;
      }
      const sameRepoAsLast = repo === lastReloadRepo;
      const headOrStatusChanged =
        sameRepoAsLast && !folderMode && (head !== lastReloadHead || statusKey !== lastReloadStatus);
      lastReloadRepo = repo;
      lastReloadHead = head;
      lastReloadStatus = statusKey;
      if (folderMode && repo === listedRepo && hasLoaded && !errorMsg) {
        inflight?.cancel();
        return;
      }
      if (!sameRepoAsLast) {
        scrollTop = 0;
        viewportStart = 0;
        viewportEnd = 120;
      }
      void loadFiles(repo, headOrStatusChanged, folderMode);
    });
  });

  // Re-query the Rust viewport whenever filter/sort/query parameters change.
  $effect(() => {
    void debouncedQuery;
    void statusFilter;
    void selectedExt;
    void sortOrder;
    untrack(() => {
      const repo = effectiveRepoPath;
      if (!repo || !hasLoaded) return;
      scrollTop = 0;
      viewportStart = 0;
      viewportEnd = 120;
      void fetchTreeWindow(repo, false, isBrowseFolder, 0, 160);
    });
  });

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


  function refreshCurrentWindow() {
    const repo = effectiveRepoPath;
    if (!repo) return;
    const start = Math.max(0, viewportStart - WINDOW_PREFETCH);
    const limit = Math.max(160, viewportEnd - viewportStart + WINDOW_PREFETCH * 2);
    void fetchTreeWindow(repo, false, isBrowseFolder, start, limit);
  }

  function toggle(dirPath: string) {
    const repo = effectiveRepoPath;
    if (!repo) return;
    void toggleTreeDir(repo, "toggle", dirPath).then(() => {
      if (effectiveRepoPath === repo) refreshCurrentWindow();
    }).catch(() => {});
  }

  function expandAll() {
    const repo = effectiveRepoPath;
    if (!repo) return;
    void toggleTreeDir(repo, "expand-all").then(() => {
      if (effectiveRepoPath === repo) refreshCurrentWindow();
    }).catch(() => {});
  }

  function collapseAll() {
    const repo = effectiveRepoPath;
    if (!repo) return;
    void toggleTreeDir(repo, "collapse-all").then(() => {
      if (effectiveRepoPath === repo) refreshCurrentWindow();
    }).catch(() => {});
  }

  function chooseFile(path: string) {
    if (isBrowseFolder && !supportsBrowseFolder) {
      repoStore.selectFilePath(path);
      repoStore.setActiveTab("code", "explorer");
      return;
    }
    if (typeof onSelectFile === "function") {
      onSelectFile(path);
    } else {
      repoStore.selectFilePath(path);
    }
  }

  function openHtmlInMode(path: string, mode: HtmlViewMode) {
    if (mode === "preview") {
      consumeReveal(path);
    }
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

  function rowAction(row: FileRow) {
    const localIdx = windowRows.findIndex((candidate) => candidate.key === row.key);
    if (localIdx >= 0) selectedIndex = windowOffset + localIdx;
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
    const localIdx = windowRows.findIndex((candidate) => candidate.key === row.key);
    if (localIdx >= 0) selectedIndex = windowOffset + localIdx;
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
    if (totalRows === 0) {
      selectedIndex = -1;
      return;
    }
    selectedIndex = Math.max(0, Math.min(index, totalRows - 1));
    ensureVisible(selectedIndex);
  }

  function parentRowIndex(index: number): number {
    const localIndex = index - windowOffset;
    if (localIndex < 0 || localIndex >= windowRows.length) return -1;
    const localParent = parentDirectoryRowIndex(windowRows, localIndex);
    return localParent >= 0 ? windowOffset + localParent : -1;
  }

  async function copyPath(path: string) {
    closeContextMenu();
    if (!(await copyText(path))) {
      repoStore.setError("Couldn't copy path to clipboard");
    }
  }

  // File operations
  let draggedRow = $state<FileRow | null>(null);
  let dropTargetDir = $state<string | null>(null);

  function parentDirOf(path: string): string {
    const idx = path.lastIndexOf("/");
    return idx > 0 ? path.slice(0, idx) : "";
  }

  function canDropInto(source: FileRow | null, targetDir: string): boolean {
    if (!source || isBrowseFolder) return false;
    if (targetDir === parentDirOf(source.path)) return false;
    if (source.kind === "dir" && targetDir !== "" && isAtOrUnder(targetDir, source.path)) {
      return false;
    }
    return true;
  }

  /**
   * Asks for a name and creates the empty file or directory `toPath(name)`
   * through the create-only command, which never replaces anything. A name the
   * listing already holds is refused in the dialog; one the listing has not
   * shown but the disk has comes back `already_exists`, and the dialog reopens
   * on the name that was typed with that refusal under it. Resolves the created
   * path, or null when cancelled or failed.
   */
  async function promptAndCreate(
    repo: string,
    override: boolean,
    target: MutationTarget | null,
    kind: "file" | "dir",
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
        validate: (value) => newPathProblem(value, parentDir, withAncestors(windowRows.filter((r) => r.kind === "file").map((r) => r.path))),
      });
      if (!name?.trim()) return null;
      if (repo !== effectiveRepoPath) return null;
      const path = toPath(name.trim());
      const outcome =
        kind === "dir"
          ? override
            ? await repoStore.createDir(path, null, repo)
            : await repoStore.createDir(path, target)
          : override
            ? await repoStore.createFile(path, null, repo)
            : await repoStore.createFile(path, target);
      if (outcome.ok) return path;
      const typedError = readFileWriteError(outcome.cause);
      // `surfaced` false: the store judged it the expected refusal for this path.
      if (typedError?.code === "already_exists" && !outcome.surfaced) {
        typed = name;
        refusal = typedError.message;
        continue;
      }
      reportFailure(outcome, kind === "dir" ? "Couldn't create the folder" : "Couldn't create the file");
      return null;
    }
  }

  async function createNewFile(parentDir: string = "") {
    closeContextMenu();
    if (isBrowseFolder) return;
    const repo = effectiveRepoPath;
    const override = isOverrideRepo;
    // The repository the prompt is raised for, held across it.
    const target = override ? null : repoStore.captureTarget();
    if (!repo || (!override && !target)) return;
    const created = await promptAndCreate(
      repo,
      override,
      target,
      "file",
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
    if (override) void loadOverrideStatuses(repo);
    chooseFile(created);
  }

  async function createNewFolder(parentDir: string = "") {
    closeContextMenu();
    if (isBrowseFolder) return;
    const repo = effectiveRepoPath;
    const override = isOverrideRepo;
    // The repository the prompt is raised for, held across it.
    const target = override ? null : repoStore.captureTarget();
    if (!repo || (!override && !target)) return;
    const created = await promptAndCreate(
      repo,
      override,
      target,
      "dir",
      parentDir,
      {
        title: "New folder",
        message: parentDir ? `Create folder in ${parentDir}/` : "Create folder in repository root",
        placeholder: "components",
        confirmLabel: "Create folder",
      },
      (name) => (parentDir ? `${parentDir}/${name}` : name),
    );
    if (!created) return;
    await loadFiles(repo, true);
    if (override) void loadOverrideStatuses(repo);
    openDirectoryInTree(created);
  }

  async function moveRowTo(
    row: FileRow,
    to: string,
    repo: string,
    override: boolean,
    target: MutationTarget | null,
  ) {
    if (!to || to === row.path) return;
    if (row.kind === "dir" && isAtOrUnder(to, row.path)) return;
    const moved = override
      ? await repoStore.movePath(row.path, to, null, repo)
      : await repoStore.movePath(row.path, to, target);
    if (!reportFailure(moved, "Couldn't move it")) return;
    remapDocuments(repo, row.path, to);
    // The mutation ran in the repository asked about; what follows reads the
    // one in front.
    if (repo !== effectiveRepoPath) return;
    const selected = effectiveSelected;
    onPathMoved?.(row.path, to, row.kind);
    await loadFiles(repo, true);
    if (override) void loadOverrideStatuses(repo);
    if (row.kind === "file") chooseFile(to);
    else if (selected && isAtOrUnder(selected, row.path)) chooseFile(remapPath(selected, row.path, to));
  }

  async function dropIntoDir(targetDir: string) {
    const source = draggedRow;
    draggedRow = null;
    dropTargetDir = null;
    if (!source || !canDropInto(source, targetDir)) return;
    const repo = effectiveRepoPath;
    const override = isOverrideRepo;
    const target = override ? null : repoStore.captureTarget();
    if (!repo || (!override && !target)) return;
    const dest = targetDir ? `${targetDir}/${source.name}` : source.name;
    await moveRowTo(source, dest, repo, override, target);
  }

  /**
   * Rename or move a file or folder. The backend decides between a staged
   * `git mv` (tracked) and a plain rename (untracked) and gates whichever it
   * runs; a selection inside what moved follows it to the new place.
   */
  async function movePath(row: FileRow) {
    closeContextMenu();
    if (isBrowseFolder) return;
    const repo = effectiveRepoPath;
    const override = isOverrideRepo;
    const target = override ? null : repoStore.captureTarget();
    if (!repo || (!override && !target)) return;
    const answer = await askText({
      title: row.kind === "dir" ? "Rename or move folder" : "Rename or move file",
      message: `New repository-relative path for ${row.path}`,
      initialValue: row.path,
      confirmLabel: "Move",
    });
    const to = answer?.trim().replace(/\/+$/, "");
    if (!to || to === row.path) return;
    await moveRowTo(row, to, repo, override, target);
  }

  /**
   * Delete a file or folder after a confirmation that separates what git can
   * restore (tracked, removed with `git rm`) from what it cannot (untracked,
   * removed with `git clean`). Ignored files are never deleted.
   */
  async function deletePath(row: FileRow) {
    closeContextMenu();
    if (isBrowseFolder) return;
    const repo = effectiveRepoPath;
    const override = isOverrideRepo;
    const target = override ? null : repoStore.captureTarget();
    if (!repo || (!override && !target)) return;
    const untracked = new Set(
      effectiveStatuses.filter((s) => isUntrackedStatusCode(s.status_code)).map((s) => s.path),
    );
    const confirmed = await askConfirm({
      title: row.kind === "dir" ? "Delete folder" : "Delete file",
      message: describeDelete(
        row.path,
        row.kind === "dir" ? "dir" : "file",
        windowRows.filter((r) => r.kind === "file").map((r) => r.path),
        untracked,
      ),
      confirmLabel: "Delete",
      destructive: true,
    });
    if (!confirmed || repo !== effectiveRepoPath) return;
    const deleted = override
      ? await repoStore.deletePath(row.path, null, repo)
      : await repoStore.deletePath(row.path, target);
    if (!reportFailure(deleted, "Couldn't delete it")) return;
    evictDocuments(repo, row.path);
    if (repo !== effectiveRepoPath) return;
    const outcome = deleted.output;
    const selected = $repoStore.selectedFilePath;
    if (!override && selected && isAtOrUnder(selected, row.path)) {
      repoStore.selectFilePath(null);
    }
    onPathDeleted?.(row.path, row.kind);
    await loadFiles(repo, true);
    if (override) void loadOverrideStatuses(repo);
    if (outcome?.left_behind) {
      repoStore.setError(`${row.path} still holds ignored files, which Waylode does not delete.`);
    }
  }

  async function stageFile(path: string) {
    closeContextMenu();
    return await repoStore.stageFile(path);
  }

  async function unstageFile(path: string) {
    closeContextMenu();
    return await repoStore.unstageFile(path);
  }

  async function discardFile(path: string) {
    closeContextMenu();
    // The repository this file belongs to, held across the confirm.
    const target = repoStore.captureTarget();
    const confirmed = await askConfirm({
      title: "Discard changes",
      message: `Discard all uncommitted changes to ${path}? This cannot be undone.`,
      confirmLabel: "Discard changes",
    });
    if (!confirmed) return;
    const outcome = await repoStore.discardChanges(path, target);
    reportFailure(outcome, "Couldn't discard the changes");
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
    const activeRow = rowAt(selectedIndex);
    if (
      !(e.target instanceof HTMLInputElement) &&
      (e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey)) &&
      activeRow
    ) {
      openContextMenu(activeRow, e, document.getElementById(treeItemId(activeRow)));
      return;
    }
    if (e.key === "Escape") {
      if (contextMenuRow) {
        e.preventDefault();
        closeContextMenu({ restoreFocus: true });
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
    if (
      (e.target instanceof HTMLInputElement ||
        e.target instanceof HTMLTextAreaElement ||
        (e.target instanceof HTMLElement && e.target.isContentEditable)) &&
      e.key !== "ArrowDown" &&
      e.key !== "ArrowUp"
    ) {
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
      moveTreeSelection(totalRows - 1);
    } else if (e.key === "Enter") {
      if (activeRow) {
        e.preventDefault();
        rowAction(activeRow);
      }
    } else if (e.key === "F2" && !e.ctrlKey && !e.metaKey && !e.altKey) {
      if (!isBrowseFolder && activeRow) {
        e.preventDefault();
        void movePath(activeRow);
      }
    } else if (e.key === "Delete" && !e.ctrlKey && !e.metaKey && !e.altKey) {
      if (!isBrowseFolder && activeRow) {
        e.preventDefault();
        void deletePath(activeRow);
      }
    } else if (e.key === "ArrowRight") {
      if (activeRow) {
        e.preventDefault();
        if (activeRow.kind !== "dir") return;
        if (activeRow.collapsed) {
          toggle(activeRow.path);
          return;
        }
        const childIndex = selectedIndex + 1;
        if (rowAt(childIndex)?.depth === activeRow.depth + 1) moveTreeSelection(childIndex);
      }
    } else if (e.key === "ArrowLeft") {
      if (activeRow) {
        e.preventDefault();
        if (activeRow.kind === "dir" && !activeRow.collapsed) {
          toggle(activeRow.path);
          return;
        }
        const parentIndex = parentRowIndex(selectedIndex);
        if (parentIndex >= 0) moveTreeSelection(parentIndex);
      }
    }
  }

  function ensureVisible(index: number) {
    if (index < 0) return;
    const viewportHeight = viewportHeightPx || containerEl?.clientHeight || 0;
    const targetTop = rowIndexToScrollTop(index, totalRows, ROW_HEIGHT, viewportHeight);
    const itemBottom = targetTop + ROW_HEIGHT;
    if (viewportHeight <= 0 || targetTop < scrollTop) {
      scrollTop = targetTop;
    } else if (itemBottom > scrollTop + viewportHeight) {
      scrollTop = Math.max(0, itemBottom - viewportHeight);
    }
  }

  let effectiveSelected = $derived(selectedFile ?? $repoStore.selectedFilePath);

  $effect(() => {
    const selected = effectiveSelected;
    if (!selected) return;
    untrack(() => {
      locatePath = selected;
      const repo = effectiveRepoPath;
      if (!repo) return;
      void toggleTreeDir(repo, "reveal-path", selected).then((changed) => {
        if (changed && effectiveRepoPath === repo) refreshCurrentWindow();
      }).catch(() => {});
    });
  });

  $effect(() => {
    const target = locatePath;
    if (!target) return;
    const localIdx = windowRows.findIndex((row) => row.path === target);
    untrack(() => {
      if (localIdx < 0) {
        locatePath = null;
        return;
      }
      locatePath = null;
      const idx = windowOffset + localIdx;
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
      locatePath = request.path;
      const repo = effectiveRepoPath;
      if (!repo) return;
      void toggleTreeDir(repo, "reveal-path", request.path).then(() => {
        if (effectiveRepoPath === repo) refreshCurrentWindow();
      }).catch(() => {});
    });
  });

  $effect(() => {
    if (selectedIndex >= totalRows) {
      untrack(() => {
        selectedIndex = totalRows > 0 ? totalRows - 1 : -1;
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
          ? `At least ${totalRows} of ${totalFiles} items match — the filter stopped at its time budget, so this is a partial count`
          : isFiltering
            ? `${totalRows} matching rows of ${totalFiles} files`
            : `${totalFiles} files shown`}
      >
        {#if filterTruncated}≥{/if}{isFiltering ? totalRows : totalFiles}{#if isFiltering}<span
            class="text-faint">/{totalFiles}</span
          >{/if}
      </span>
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
      {/if}
      <button
        type="button"
        onclick={allCollapsed ? expandAll : collapseAll}
        title={allCollapsed ? "Expand all folders" : "Collapse all folders"}
        aria-label={allCollapsed ? "Expand all folders" : "Collapse all folders"}
        class="gp-icon-btn"
        data-size="sm"
      >
        <ArrowsToAxisDashedHorizontal size={13} />
      </button>
      <button
        type="button"
        onclick={() => (filtersPinned = !filtersOpen)}
        aria-expanded={filtersOpen}
        aria-controls={filtersOpen && !contentMode ? "file-tree-filters" : undefined}
        title="Sort and file-type filters"
        aria-label="Sort and file-type filters"
        class="gp-icon-btn {filtersOpen ? 'text-accent bg-accent/15' : ''}"
        data-size="sm"
      >
        <SlidersHorizontal size={13} />
      </button>
      {#if headerActions || columnResizeAction}
        <span class="mx-0.5 h-4 w-px bg-edge shrink-0" aria-hidden="true"></span>
        {#if columnResizeAction}
          {@render columnResizeAction()}
        {/if}
        {#if headerActions}
          {@render headerActions()}
        {/if}
      {/if}
    </div>
      </div>
    </div>
    <ScrollCue target={explorerChrome} axis="x" />
  </div>

  {#if activeBrowseFolder}
    <div
      data-testid="explorer-browse-banner"
      class="mx-2 mt-1 px-2 py-1 rounded-lg border border-edge bg-surface/80 flex items-center justify-between gap-1.5 shrink-0 min-w-0"
    >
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
      {#if baseRepoPath}
        <button
          type="button"
          data-testid="explorer-browse-back"
          onclick={exitBrowseFolder}
          class="inline-flex items-center gap-1 px-1.5 py-0.5 rounded text-micro text-accent hover:bg-accent/15 transition-colors shrink-0"
          title="Return to active repository"
        >
          <ArrowLeft size={11} />
          <span>Back to repository</span>
        </button>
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
    <div class="file-tree-filter-pill gp-field-shell relative flex items-center gap-1.5 bg-background border border-edge rounded-full pl-2.5 pr-1 py-0.5 focus-within:border-(--field-focus-edge) transition-colors">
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
              <CircleAlert size={12} class="shrink-0" />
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
            <CircleAlert size={12} class="shrink-0 mt-0.5" />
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
    {:else if parsedQuery.error || backendQueryError}
      <p class="text-meta text-danger px-1">{parsedQuery.error || backendQueryError}</p>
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
              aria-label={accessibleName([scope.mark, count, scope.label])}
              title="{scope.label} ({count})"
              class="gp-chip shrink-0 gap-1 font-mono {statusFilter === scope.id
                ? 'font-semibold ring-1 ring-inset ring-current'
                : ''}"
              data-tone={scope.tone}
              data-kind="count"
            >
              <span class="font-semibold">{scope.mark}</span>
              <span class="tabular-nums">{count}</span>
              <span class="font-sans @max-[16rem]:hidden">{scope.label}</span>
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
  <!-- The rows come from the Rust workspace index a window at a time
       (`fetchTreeWindow` via `onWindowChange`); this wrapper takes drops onto
       the repository root, outside the tree the primitive owns. -->
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <div
    class="flex-1 min-h-0 relative flex flex-col"
    data-drop-target={dropTargetDir === "" ? "root" : undefined}
    ondragover={(e) => {
      if (!canDropInto(draggedRow, "")) return;
      e.preventDefault();
      if (e.dataTransfer) e.dataTransfer.dropEffect = "move";
      dropTargetDir = "";
    }}
    ondragleave={(e) => {
      if (e.currentTarget === e.target && dropTargetDir === "") {
        dropTargetDir = null;
      }
    }}
    ondrop={(e) => {
      if (!canDropInto(draggedRow, "")) return;
      e.preventDefault();
      void dropIntoDir("");
    }}
  >
  <AccessibleTree
    itemCount={totalRows}
    itemAt={rowAt}
    onWindowChange={handleWindowChange}
    ariaLabel="Workspace files"
    activeItemId={rowAt(selectedIndex)
      ? treeItemId(rowAt(selectedIndex)!)
      : undefined}
    rowHeight={ROW_HEIGHT}
    overscan={OVERSCAN}
    contentWidth
    bind:scrollTop
    bind:scrollerEl={containerEl}
    scrollCue
    isLoading={isLoading && !hasLoaded}
    isError={Boolean(errorMsg && !hasLoaded)}
    class="flex-1 min-h-0 relative"
    viewportClass="flex-1 min-h-0 h-full"
    itemMeta={(r, index) => ({
      id: treeItemId(r),
      level: r.depth + 1,
      setSize: totalRows,
      posInSet: index + 1,
      selected: effectiveSelected === r.path,
      expanded: r.kind === "dir" ? !r.collapsed : undefined,
    })}
    onfocus={() => {
      if (selectedIndex < 0 && totalRows > 0) selectedIndex = 0;
    }}
    onkeydown={handleKeydown}
  >
    {#snippet loading()}
      <div class="p-3 space-y-1 overflow-hidden h-full">
        <Skeleton variant="tree-row" count={14} />
      </div>
    {/snippet}
    {#snippet error()}
      <div class="h-full flex flex-col items-center justify-center gap-2 text-xs p-4 text-center">
        <span class="font-medium text-danger">{describeFailure({ verb: "list", object: "the files" }, errorMsg ?? "").headline}</span>
        <span class="text-textMuted">{errorMsg}</span>
        <button type="button" class="gp-btn" data-size="sm" onclick={() => { if (effectiveRepoPath) void loadFiles(effectiveRepoPath, true, isBrowseFolder); }}>Try again</button>
      </div>
    {/snippet}
    {#snippet empty()}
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
    {/snippet}
    {#snippet placeholder()}
      <div style="height: {ROW_HEIGHT}px;" aria-hidden="true"></div>
    {/snippet}
    {#snippet row(r, index, treeItemAttrs)}
      {@const isOpen = effectiveSelected === r.path}
      {@const isCursor = selectedIndex === index}
      {@const status = r.kind === "file" ? statusMap.get(r.path) : null}
      {@const changeKind = classifyFileChange(status)}
      {@const dirtyInfo = r.kind === "dir" ? dirtyDirs.get(r.path) : undefined}
      <!-- Justified: role="treeitem" and keyboard/focus semantics are spread
           dynamically via treeItemAttrs from AccessibleTree, which Svelte's
           static a11y analyzer cannot resolve at compile time. -->
      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <div
        {...treeItemAttrs}
        draggable="true"
        ondragstart={(e) => {
          draggedRow = r;
          const base = (effectiveRepoPath ?? "").replace(/[\\/]+$/, "");
          const sep = base.includes("\\") ? "\\" : "/";
          const fullPath = base ? `${base}${sep}${r.path}` : r.path;
          e.dataTransfer?.setData("application/x-waylode-filepath", fullPath);
          e.dataTransfer?.setData("text/plain", r.path);
          if (e.dataTransfer) e.dataTransfer.effectAllowed = "copyMove";
          terminalDropZones.beginInAppDrag([fullPath], r.kind === "file");
        }}
        ondragover={(e) => {
          if (r.kind !== "dir" || !canDropInto(draggedRow, r.path)) return;
          e.preventDefault();
          e.stopPropagation();
          if (e.dataTransfer) e.dataTransfer.dropEffect = "move";
          dropTargetDir = r.path;
        }}
        ondragleave={() => {
          if (r.kind === "dir" && dropTargetDir === r.path) {
            dropTargetDir = null;
          }
        }}
        ondrop={(e) => {
          if (r.kind !== "dir" || !canDropInto(draggedRow, r.path)) return;
          e.preventDefault();
          e.stopPropagation();
          void dropIntoDir(r.path);
        }}
        ondragend={() => {
          draggedRow = null;
          dropTargetDir = null;
          terminalDropZones.endInAppDrag();
        }}
        data-drop-target={r.kind === "dir" && dropTargetDir === r.path ? "dir" : undefined}
        onclick={() => rowAction(r)}
        ondblclick={() => { if (r.kind === "file") pinFile(r.path); }}
        onkeydown={(e) => { if (e.key === "Enter") rowAction(r); }}
        oncontextmenu={(e) => openContextMenu(r, e)}
        style="height: {ROW_HEIGHT}px;"
        class="relative flex items-center gap-1 w-max min-w-full pr-1.5 text-left cursor-pointer group transition-colors {isOpen
          ? 'bg-accent/15 text-textPrimary'
          : isCursor
            ? 'bg-surfaceHover text-textPrimary'
            : 'hover:bg-surfaceHover/70 text-textPrimary/90'} {isCursor && !isOpen
          ? 'ring-1 ring-inset ring-accent/40'
          : ''} {r.kind === 'dir' && dropTargetDir === r.path
          ? 'ring-1 ring-inset ring-accent bg-accent/10'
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
                    {#if r.collapsed}
                      <ChevronRight size={12} class="shrink-0 text-textMuted" />
                      <Folder size={13} class="shrink-0 text-warn/80" />
                    {:else}
                      <ChevronDown size={12} class="shrink-0 text-textMuted" />
                      <FolderOpen size={13} class="shrink-0 text-warn" />
                    {/if}
                    <span class="whitespace-nowrap text-textPrimary font-medium">{r.name}</span>
                    {#if dirtyInfo && dirtyInfo.count > 0}
                      <!-- A collapsed folder says how much it is hiding and its
                           highest descendant severity, not a fixed amber tone. -->
                      <span
                        class="gp-chip shrink-0 font-mono"
                        data-tone={dirtyInfo.tone}
                        data-kind="count"
                        title="{dirtyInfo.count} changed {dirtyInfo.count === 1 ? 'file' : 'files'} inside"
                      >{dirtyInfo.count}</span>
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
                  {#if status && changeKind !== "clean"}
                    {#if changeKind === "partial"}
                      <span
                        class="inline-flex items-center text-micro font-semibold rounded overflow-hidden"
                        title="Staged and modified (partially staged)"
                        data-status-badge="partial"
                      ><span class="px-1 py-0.5 bg-ok/15 text-ok">S</span><span class="px-0.5 py-0.5 bg-surface text-textMuted">·</span><span class="px-1 py-0.5 bg-warn/15 text-warn">M</span></span>
                    {:else}
                      <span class="px-1 py-0.5 text-micro font-semibold rounded {statusBadgeClass(changeKind)}">{statusBadgeLabel(changeKind)}</span>
                    {/if}
                    {#if status.additions > 0 || status.deletions > 0}
                      {@const churnWarnings = status.warnings ?? []}
                      <!-- A count the backend flagged as possibly understated
                           must not render identically to one it verified: the
                           tilde and amber say "at least this much". -->
                      <span
                        class="text-micro font-mono {churnWarnings.length > 0
                          ? 'text-warn'
                          : 'text-ok'}"
                        title={churnWarnings.length > 0
                          ? `Line counts may understate this file — ${churnWarnings.join("; ")}`
                          : undefined}>{churnWarnings.length > 0 ? "~" : ""}+{status.additions}</span>
                      <span
                        class="text-micro font-mono {churnWarnings.length > 0
                          ? 'text-warn'
                          : 'text-danger'}">-{status.deletions}</span>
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
                    <EllipsisVertical size={11} />
                  </button>
                </div>
              </div>
    {/snippet}
  </AccessibleTree>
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
          <Trash size={13} />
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
          <Columns2 size={13} class="text-accent" />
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
          <Columns2 size={13} class="text-accent" />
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
        <button type="button" role="menuitem" class="gp-menu-item" onclick={() => { chooseFile(row.path); repoStore.setActiveTab('code', 'explorer'); closeContextMenu(); }}>
          <FileCode size={13} class="text-accent" />
          <span>Open in viewer</span>
        </button>
      {/if}
      {#if !isBrowseFolder}
        <button type="button" role="menuitem" class="gp-menu-item" onclick={() => openInExternalEditor(row.path)}>
          <SquareArrowUpRightExit size={13} class="text-textMuted" />
          <span>Open in editor</span>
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
            <button type="button" role="menuitem" class="gp-menu-item text-danger" onclick={() => discardFile(row.path)}>
              <Undo2 size={13} />
              <span>Discard changes…</span>
            </button>
          {/if}
        {/if}

        <div class="gp-menu-sep" role="separator"></div>

        <button type="button" role="menuitem" class="gp-menu-item" onclick={() => { repoStore.selectFilePath(row.path); repoStore.setActiveTab('history', 'diff'); closeContextMenu(); }}>
          <Layers size={13} class="text-info" />
          <span>View in diff tab</span>
        </button>
        <button type="button" role="menuitem" class="gp-menu-item" onclick={() => { repoStore.selectFilePath(row.path); repoStore.setActiveTab('code', 'blame'); closeContextMenu(); }}>
          <GitCommitHorizontal size={13} class="text-accent" />
          <span>View Git blame</span>
        </button>

        <div class="gp-menu-sep" role="separator"></div>

        <button type="button" role="menuitem" class="gp-menu-item" onclick={() => movePath(row)}>
          <PencilLine size={13} class="text-textMuted" />
          <span>Rename or move…</span>
        </button>
        <button type="button" role="menuitem" class="gp-menu-item text-danger" onclick={() => deletePath(row)}>
          <Trash size={13} />
          <span>Delete file…</span>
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
