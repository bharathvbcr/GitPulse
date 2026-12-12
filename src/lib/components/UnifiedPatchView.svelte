<script lang="ts">
  import { tick, untrack } from "svelte";
  import { Check, ChevronDown, ChevronRight, FileDiff, Funnel, MessageSquarePlus, Pencil, Trash } from "@lucide/svelte";
  import Checkbox from "./Checkbox.svelte";
  import MarkdownBody from "./MarkdownBody.svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { highlightDiffSides, resolveLineTokens, usesBackendHighlight } from "../diff/highlight";
  import {
    detectBackendLanguageFromPath,
    detectLanguageFromPath,
    tokenClass,
    type SyntaxToken,
  } from "../files/syntaxHighlight";
  import {
    extractIdentifierFromPointerEvent,
    resolveSymbolDefinitionDetailed,
    type ResolvedSymbolPeek,
    type SymbolPeekResult,
  } from "../codeintel/inlineNavigation";
  import { saveDiffReturnBookmark } from "../diff/returnBookmark";
  import { requestReveal } from "../files/revealRequests";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import type { PopoverAnchor } from "../ui/popover";
  import SymbolPeekPopover from "./SymbolPeekPopover.svelte";
  import type { PreReviewFinding } from "../diff/preReview";
  import PreReviewFindingCard from "./PreReviewFindingCard.svelte";
  import {
    buildUnifiedRangeAnchor,
    expandUnifiedPatchFile,
    splitUnifiedPatch,
    UNIFIED_CONTEXT_EXPAND_STEP,
    type UnifiedFileStatus,
    type UnifiedLinePosition,
    type UnifiedPatchFile,
  } from "../diff/unifiedPatch";
  import {
    buildCommentIndexes,
    lineCommentKey,
    flattenPatchDisplayRows,
    LINE_CHUNK_SIZE,
    SOFT_LINE_LIMIT,
    type DraftCommentAnchor,
    type PatchDisplayRow,
  } from "../diff/unifiedPatchRows";
  import type { AddReviewCommentInput, ReviewComment, ReviewCommentSide } from "../diff/reviewComments";
  import type { UnifiedDiffLine } from "../diff/unifiedPatch";
  import type { PendingReviewComment, PullRequestReviewThread } from "../github/types";
  import { formatRelativeTime } from "../format";
  import VirtualList from "./VirtualList.svelte";

  interface Props {
    patch?: string;
    files?: readonly UnifiedPatchFile[];
    repoPath?: string | null;
    truncated?: boolean;
    redacted?: boolean;
    totalBytes?: number;
    emptyMessage?: string;
    defaultExpandLimit?: number;
    comments?: readonly ReviewComment[];
    reviewThreads?: readonly PullRequestReviewThread[];
    threadBusyId?: string | null;
    onAddComment?: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
    onUpdateComment?: (id: string, note: string) => void;
    onRemoveComment?: (id: string) => void;
    onSymbolClick?: (symbolName: string, context: { filePath: string; lineNumber: number }) => void;
    findings?: readonly PreReviewFinding[];
    promotedFindingIds?: ReadonlySet<string>;
    onPromoteFinding?: (finding: PreReviewFinding, snippet: string) => void;
    onDismissFinding?: (findingId: string) => void;
    onReplyThread?: (threadId: string, body: string) => Promise<void> | void;
    onToggleThreadResolved?: (threadId: string, resolved: boolean) => Promise<void> | void;
    onLoadFilePatch?: (filePath: string) => void | Promise<void>;
    loadingFilePaths?: ReadonlySet<string>;
    filePatchErrors?: Readonly<Record<string, string>>;
    filePatchNotices?: Readonly<Record<string, string>>;
    totalFileCount?: number;
    hasMoreFiles?: boolean;
    loadingMoreFiles?: boolean;
    onLoadMoreFiles?: () => void;
    maxFilesNotice?: string | null;
    loadFileLines?: (filePath: string) => Promise<readonly string[] | null>;
    /** The viewer's synced GitHub PENDING draft review comments for this PR. */
    pendingComments?: readonly PendingReviewComment[];
    /** Whether the composer may add comments to the GitHub pending review (e.g. PR is open). */
    canGithubReview?: boolean;
    /** Pending comment IDs currently syncing with GitHub. */
    syncingIds?: readonly string[];
    onAddGithubComment?: (input: {
      filePath: string;
      line: number;
      side: ReviewCommentSide;
      body: string;
    }) => Promise<boolean> | void;
    onEditPendingComment?: (commentId: string, body: string) => Promise<boolean> | void;
    onDeletePendingComment?: (commentId: string) => Promise<boolean> | void;
    /** Paths the reviewer marked as viewed; viewed files start collapsed. */
    viewedPaths?: ReadonlySet<string>;
    /** Enables the per-file "Viewed" checkbox; the host owns the viewed set. */
    onToggleViewed?: (filePath: string, viewed: boolean) => void;
  }

  let {
    patch = "",
    files: structuredFiles,
    repoPath = null,
    truncated = false,
    redacted = false,
    totalBytes,
    emptyMessage = "No textual changes in this diff.",
    defaultExpandLimit = 6,
    comments = [],
    reviewThreads = [],
    threadBusyId = null,
    onAddComment,
    onUpdateComment,
    onRemoveComment,
    onSymbolClick,
    findings = [],
    promotedFindingIds = new Set<string>(),
    onPromoteFinding,
    onDismissFinding,
    onReplyThread,
    onToggleThreadResolved,
    onLoadFilePatch,
    loadingFilePaths,
    filePatchErrors,
    filePatchNotices,
    totalFileCount,
    hasMoreFiles = false,
    loadingMoreFiles = false,
    onLoadMoreFiles,
    maxFilesNotice = null,
    loadFileLines,
    pendingComments = [],
    canGithubReview = false,
    syncingIds = [],
    onAddGithubComment,
    onEditPendingComment,
    onDeletePendingComment,
    viewedPaths,
    onToggleViewed,
  }: Props = $props();

  const githubComposerEnabled = $derived(Boolean(onAddGithubComment && canGithubReview));
  const canOpenLineComposer = $derived(Boolean(onAddComment || githubComposerEnabled));
  let submittingGithubDraft = $state(false);
  let editingPendingId = $state<string | null>(null);
  let editingPendingBody = $state("");

  function isSyncing(id: string): boolean {
    return syncingIds.includes(id);
  }

  /** Index pending comments by `path:old|new:line` for O(1) row emission. */
  const pendingByLine = $derived.by(() => {
    const byLine = new Map<string, PendingReviewComment[]>();
    for (const comment of pendingComments) {
      const line = comment.line ?? comment.original_line;
      if (line === null || line === undefined) continue;
      const side = comment.side === "old" ? "old" : "new";
      const key = `${comment.path}:${side}:${line}`;
      const list = byLine.get(key) ?? [];
      list.push(comment);
      byLine.set(key, list);
    }
    return byLine;
  });

  function pendingForDiffLine(filePath: string, line: UnifiedDiffLine): readonly PendingReviewComment[] {
    if (pendingByLine.size === 0) return [];
    if (line.kind === "del") {
      return line.oldLine ? (pendingByLine.get(`${filePath}:old:${line.oldLine}`) ?? []) : [];
    }
    if (line.kind === "add" || line.kind === "ctx") {
      return line.newLine ? (pendingByLine.get(`${filePath}:new:${line.newLine}`) ?? []) : [];
    }
    return [];
  }

  /** Adds the draft (single line) to the viewer's GitHub pending review. */
  async function submitDraftToGithub() {
    if (!draftAnchor || !onAddGithubComment || !canGithubReview || submittingGithubDraft) return;
    const body = draftNote.trim();
    if (!body) return;
    submittingGithubDraft = true;
    try {
      const ok = await onAddGithubComment({
        filePath: draftAnchor.filePath,
        line: draftAnchor.endLine,
        side: draftAnchor.side,
        body,
      });
      if (ok !== false) {
        draftAnchor = null;
        draftNote = "";
      }
    } finally {
      submittingGithubDraft = false;
    }
  }

  async function saveEditedPendingComment(commentId: string) {
    const body = editingPendingBody.trim();
    if (!onEditPendingComment || !body) return;
    const ok = await onEditPendingComment(commentId, body);
    if (ok !== false) {
      editingPendingId = null;
      editingPendingBody = "";
    }
  }

  const activeRepoPath = $derived(repoPath ?? $currentRepoPath ?? "");

  let peekOpen = $state(false);
  let peekLoading = $state(false);
  let peekSymbolName = $state("");
  let peekFilePath = $state("");
  let peekLineNumber = $state(0);
  let peekResult = $state<SymbolPeekResult | null>(null);
  let peekAnchor = $state<PopoverAnchor | null>(null);
  let peekGuard: AsyncGuard | null = null;

  function closeSymbolPeek(): void {
    peekGuard?.cancel();
    peekGuard = null;
    peekOpen = false;
    peekLoading = false;
  }

  async function openSymbolPeek(
    symbolName: string,
    filePath: string,
    anchor: PopoverAnchor,
    lineNumber = 0,
  ): Promise<void> {
    const repo = activeRepoPath;
    if (!repo || !symbolName) return;
    peekGuard?.cancel();
    const guard = createAsyncGuard();
    peekGuard = guard;
    peekSymbolName = symbolName;
    peekFilePath = filePath;
    peekLineNumber = lineNumber;
    peekAnchor = anchor;
    peekResult = null;
    peekLoading = true;
    peekOpen = true;

    const resolved = await resolveSymbolDefinitionDetailed(repo, symbolName, filePath);
    if (!guard.isLive()) return;
    peekResult = resolved;
    peekLoading = false;
  }

  function retrySymbolPeek(): void {
    if (!peekSymbolName || !peekAnchor) return;
    void openSymbolPeek(peekSymbolName, peekFilePath, peekAnchor, peekLineNumber);
  }

  function handlePatchLineClick(event: MouseEvent, filePath: string, lineNumber: number): void {
    if (!(event.metaKey || event.ctrlKey) || event.altKey) return;
    if (!activeRepoPath && !onSymbolClick) return;
    const extracted = extractIdentifierFromPointerEvent(event);
    if (!extracted) return;
    event.preventDefault();
    event.stopPropagation();
    if (!activeRepoPath) {
      // No repository to resolve against here: hand the jump straight to the host.
      onSymbolClick?.(extracted.name, { filePath, lineNumber });
      return;
    }
    void openSymbolPeek(
      extracted.name,
      filePath,
      {
        kind: "point",
        x: event.clientX,
        y: event.clientY + 10,
      },
      lineNumber,
    );
  }

  function openPeekInCode(resolved: ResolvedSymbolPeek): void {
    const repo = activeRepoPath;
    const state = $repoStore;
    if (repo) {
      const activeTab = state.activeTab;
      saveDiffReturnBookmark({
        repoPath: repo,
        sourceTab: activeTab,
        sourceSection: state.viewSections[activeTab] ?? null,
        filePath: peekFilePath || null,
        commitId: null,
        isStaged: false,
        unifiedScroll: 0,
        splitScroll: 0,
        viewMode: "unified",
      });
    }
    if (onSymbolClick) {
      // The host owns cross-tab navigation (return stack with PR context,
      // DevMap build/refresh notices), so let it perform the jump.
      const symbolName = peekSymbolName || resolved.symbolName;
      const context = { filePath: peekFilePath, lineNumber: peekLineNumber };
      closeSymbolPeek();
      onSymbolClick(symbolName, context);
      return;
    }
    closeSymbolPeek();
    requestReveal(resolved.filePath, resolved.line, 1);
    repoStore.selectFilePath(resolved.filePath);
    repoStore.setActiveTab("code", "explorer");
  }

  $effect(() => () => {
    peekGuard?.cancel();
  });

  let draftAnchor = $state<DraftCommentAnchor | null>(null);
  let draftNote = $state("");
  let lastClickedLine = $state<{
    fileKey: string;
    pos: UnifiedLinePosition;
  } | null>(null);

  let editingCommentId = $state<string | null>(null);
  let editingCommentNote = $state("");
  let highlightedRowKey = $state<string | null>(null);
  let highlightTimer: ReturnType<typeof setTimeout> | null = null;
  let virtualList = $state<{
    scrollToIndex: (index: number, options?: { align?: "start" | "center" | "end"; behavior?: ScrollBehavior }) => void;
  }>();

  /**
   * Opens the composer on a line, or on the range from the last clicked line
   * of the same file when Shift is held.
   */
  function openLineAnchor(
    file: UnifiedPatchFile,
    fileKey: string,
    hunkIdx: number,
    lineIdx: number,
    shiftKey: boolean,
  ) {
    if (!onAddComment && !githubComposerEnabled) return;
    const currentPos: UnifiedLinePosition = { hunkIdx, lineIdx };
    const fromPos =
      shiftKey && lastClickedLine?.fileKey === fileKey
        ? lastClickedLine.pos
        : currentPos;
    const anchor = buildUnifiedRangeAnchor(file, fromPos, currentPos);
    if (!anchor) return;
    if (!shiftKey || lastClickedLine?.fileKey !== fileKey) {
      lastClickedLine = { fileKey, pos: currentPos };
    }
    draftAnchor = {
      fileKey,
      filePath: anchor.filePath,
      startLine: anchor.startLine,
      endLine: anchor.endLine,
      side: anchor.side,
      snippet: anchor.snippet,
      startPos: anchor.startPos,
      endPos: anchor.endPos,
      rowKey: `${fileKey}:${anchor.endPos.hunkIdx}:${anchor.endPos.lineIdx}`,
    };
    draftNote = "";
  }

  function isInDraftRange(fileKey: string, hunkIdx: number, lineIdx: number): boolean {
    if (!draftAnchor || draftAnchor.fileKey !== fileKey) return false;
    const { startPos, endPos } = draftAnchor;
    if (hunkIdx < startPos.hunkIdx || hunkIdx > endPos.hunkIdx) return false;
    if (hunkIdx === startPos.hunkIdx && lineIdx < startPos.lineIdx) return false;
    if (hunkIdx === endPos.hunkIdx && lineIdx > endPos.lineIdx) return false;
    return true;
  }

  function lineHasCommentRange(filePath: string, lineNumber: number, side: ReviewCommentSide): boolean {
    return commentIndexes.byLine.has(lineCommentKey(filePath, side, lineNumber));
  }

  function fileForKey(fileKey: string): UnifiedPatchFile | null {
    return contextFiles.find((entry) => entry.key === fileKey)?.file ?? null;
  }

  function startInlineEdit(comment: ReviewComment) {
    editingCommentId = comment.id;
    editingCommentNote = comment.note;
  }

  function cancelInlineEdit() {
    editingCommentId = null;
    editingCommentNote = "";
  }

  function saveInlineEdit() {
    if (!editingCommentId || !onUpdateComment) return;
    const trimmed = editingCommentNote.trim();
    if (!trimmed) return;
    onUpdateComment(editingCommentId, trimmed);
    editingCommentId = null;
    editingCommentNote = "";
  }

  $effect(() => () => {
    if (highlightTimer) clearTimeout(highlightTimer);
  });

  /**
   * Expands the target file (and its line limit if needed) and scrolls the
   * anchored diff row into view. Used by `PullRequestDetail` when clicking a
   * comment in `ReviewCommentsDrawer`.
   */
  export async function jumpToComment(
    comment: Pick<ReviewComment, "filePath" | "startLine" | "side">,
  ): Promise<void> {
    const entry = indexedFiles.find(({ file }) => file.path === comment.filePath);
    if (!entry) {
      if (fileFilter.trim()) fileFilter = "";
      await tick();
    }
    const target = indexedFiles.find(({ file }) => file.path === comment.filePath);
    if (!target) return;
    const { file, key } = target;
    expandedMap = { ...expandedMap, [key]: true };

    let chosenRowKey: string | null = null;
    let fallbackRowKey: string | null = null;
    let targetFlatIdx = 0;
    let flatIdx = 0;
    for (let h = 0; h < file.hunks.length && !chosenRowKey; h += 1) {
      const hunk = file.hunks[h];
      for (let l = 0; l < hunk.lines.length; l += 1) {
        const line = hunk.lines[l];
        const side: ReviewCommentSide =
          line.kind === "del" ? "old" : line.kind === "add" ? "new" : "ctx";
        const lineNum = side === "old" ? (line.oldLine ?? 0) : (line.newLine ?? line.oldLine ?? 0);
        if (lineNum === comment.startLine) {
          const candidateKey = `${key}:${h}:${l}`;
          if (side === comment.side) {
            chosenRowKey = candidateKey;
            targetFlatIdx = flatIdx;
            break;
          }
          if (!fallbackRowKey) {
            fallbackRowKey = candidateKey;
            targetFlatIdx = flatIdx;
          }
        }
        flatIdx += 1;
      }
    }
    chosenRowKey = chosenRowKey ?? fallbackRowKey;
    if (chosenRowKey) {
      const currentLimit = lineLimits[key] ?? SOFT_LINE_LIMIT;
      if (targetFlatIdx >= currentLimit) {
        lineLimits = { ...lineLimits, [key]: targetFlatIdx + LINE_CHUNK_SIZE };
      }
    }

    await tick();
    const wantedKey = chosenRowKey ? `dl:${chosenRowKey}` : null;
    let rowIndex = wantedKey ? displayRows.findIndex((row) => row.key === wantedKey) : -1;
    if (rowIndex < 0) {
      rowIndex = displayRows.findIndex((row) => row.kind === "file-header" && row.fileKey === key);
    }
    if (rowIndex >= 0) virtualList?.scrollToIndex(rowIndex, { align: "center" });

    if (chosenRowKey) {
      highlightedRowKey = chosenRowKey;
      if (highlightTimer) clearTimeout(highlightTimer);
      highlightTimer = setTimeout(() => {
        highlightedRowKey = null;
        highlightTimer = null;
      }, 2200);
    }
  }
  let outdatedOpen = $state(false);
  let replyingThreadId = $state<string | null>(null);
  let replyDraft = $state("");

  function formatIsoRelative(iso: string): string {
    const ms = Date.parse(iso);
    if (!Number.isFinite(ms)) return "";
    return formatRelativeTime(Math.floor(ms / 1000));
  }

  async function submitThreadReply(threadId: string) {
    const body = replyDraft.trim();
    if (!body || !onReplyThread) return;
    await onReplyThread(threadId, body);
    replyingThreadId = null;
    replyDraft = "";
  }

  function submitDraftComment() {
    if (!draftAnchor || !onAddComment || !draftNote.trim()) return;
    onAddComment({
      filePath: draftAnchor.filePath,
      startLine: draftAnchor.startLine,
      endLine: draftAnchor.endLine,
      side: draftAnchor.side,
      snippet: draftAnchor.snippet,
      note: draftNote.trim(),
    });
    draftAnchor = null;
    draftNote = "";
  }

  function findingsForLine(
    filePath: string,
    lineNumber: number,
    side: ReviewCommentSide,
  ): PreReviewFinding[] {
    if (findings.length === 0) return [];
    return findings.filter((f) => {
      if (f.anchor_status !== "line" || f.file_path !== filePath || f.start_line == null) return false;
      const sideMatches = f.side === side || (f.side === "new" && side === "ctx");
      return sideMatches && f.start_line === lineNumber;
    });
  }

  function fileLevelFindings(filePath: string): PreReviewFinding[] {
    if (findings.length === 0) return [];
    return findings.filter((f) => f.anchor_status === "file" && f.file_path === filePath);
  }

  function fileFindingCount(filePath: string): number {
    return findings.filter((f) => f.file_path === filePath).length;
  }

  const commentIndexes = $derived(buildCommentIndexes(comments));
  const files = $derived(structuredFiles ?? splitUnifiedPatch(patch));
  let fileFilter = $state("");

  const anchoredLineIndex = $derived.by(() => {
    const present = new Set<string>();
    if (reviewThreads.length === 0) return present;
    for (const file of files) {
      for (const hunk of file.hunks) {
        for (const line of hunk.lines) {
          if (line.kind === "del" && line.oldLine) {
            present.add(`${file.path}:LEFT:${line.oldLine}`);
          } else if (line.kind === "add" && line.newLine) {
            present.add(`${file.path}:RIGHT:${line.newLine}`);
          } else if (line.kind === "ctx") {
            if (line.newLine) present.add(`${file.path}:RIGHT:${line.newLine}`);
            if (line.oldLine) present.add(`${file.path}:LEFT:${line.oldLine}`);
          }
        }
      }
    }
    return present;
  });

  const partitionedThreads = $derived.by(() => {
    const byLine = new Map<string, PullRequestReviewThread[]>();
    const byFile = new Map<string, number>();
    const outdated: PullRequestReviewThread[] = [];
    for (const thread of reviewThreads) {
      const key =
        !thread.is_outdated && thread.line !== null
          ? `${thread.path}:${thread.side}:${thread.line}`
          : null;
      if (key && anchoredLineIndex.has(key)) {
        const list = byLine.get(key) ?? [];
        list.push(thread);
        byLine.set(key, list);
        byFile.set(thread.path, (byFile.get(thread.path) ?? 0) + 1);
      } else {
        outdated.push(thread);
      }
    }
    return { byLine, byFile, outdated };
  });

  function threadsForDiffLine(filePath: string, line: UnifiedDiffLine): readonly PullRequestReviewThread[] {
    const { kind, oldLine, newLine } = line;
    if (kind === "del") {
      return oldLine ? (partitionedThreads.byLine.get(`${filePath}:LEFT:${oldLine}`) ?? []) : [];
    }
    if (kind === "add") {
      return newLine ? (partitionedThreads.byLine.get(`${filePath}:RIGHT:${newLine}`) ?? []) : [];
    }
    if (kind === "ctx") {
      const right = newLine ? (partitionedThreads.byLine.get(`${filePath}:RIGHT:${newLine}`) ?? []) : [];
      const left = oldLine ? (partitionedThreads.byLine.get(`${filePath}:LEFT:${oldLine}`) ?? []) : [];
      return left.length === 0 ? right : [...right, ...left];
    }
    return [];
  }

  function threadCountForFile(filePath: string): number {
    return partitionedThreads.byFile.get(filePath) ?? 0;
  }

  const allIndexedFiles = $derived(files.map((file, idx) => ({ file, key: `${idx}:${file.path}` })));
  const indexedFiles = $derived.by(() => {
    const query = fileFilter.trim().toLowerCase();
    return allIndexedFiles.filter(({ file }) => {
      if (!query) return true;
      return (
        file.path.toLowerCase().includes(query) ||
        (file.oldPath?.toLowerCase().includes(query) ?? false)
      );
    });
  });

  const hasViewedTracking = $derived(viewedPaths !== undefined || onToggleViewed !== undefined);
  const viewedStats = $derived.by(() => {
    let viewed = 0;
    for (const file of files) {
      if (viewedPaths?.has(file.path)) viewed += 1;
    }
    return { viewed, unviewed: files.length - viewed };
  });

  function isFileViewed(filePath: string): boolean {
    return viewedPaths?.has(filePath) ?? false;
  }

  function fileBasename(filePath: string): string {
    const idx = filePath.lastIndexOf("/");
    return idx >= 0 ? filePath.slice(idx + 1) : filePath;
  }

  let lastFocusedFileKey = $state<string | null>(null);

  const totals = $derived.by(() => {
    let additions = 0;
    let deletions = 0;
    for (const file of files) {
      additions += file.additions;
      deletions += file.deletions;
    }
    return { additions, deletions };
  });

  let expandedMap = $state<Record<string, boolean>>({});
  let lineLimits = $state<Record<string, number>>({});
  let backendTokensByLine = new WeakMap<UnifiedDiffLine, SyntaxToken[]>();
  let backendTokenRev = $state(0);
  let requestedFileKeys = new Set<string>();
  let patchHighlightGuard: AsyncGuard | null = createAsyncGuard();

  /** Drops backend syntax tokens from a previous diff and discards any in-flight highlight. */
  function resetPatchHighlight() {
    patchHighlightGuard?.cancel();
    patchHighlightGuard = createAsyncGuard();
    backendTokensByLine = new WeakMap();
    requestedFileKeys = new Set();
  }

  $effect(() => () => {
    patchHighlightGuard?.cancel();
  });

  function formatByteCount(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  // Reset expansion state when a raw patch string changes; preserve user
  // expansion state when structured paginated files append pages or fill in patches.
  $effect(() => {
    if (structuredFiles === undefined) {
      void patch;
      const initialViewed = untrack(() => viewedPaths);
      const initial: Record<string, boolean> = {};
      const expandAll = files.length <= defaultExpandLimit;
      for (let i = 0; i < files.length; i += 1) {
        const viewed = initialViewed?.has(files[i].path) ?? false;
        initial[`${i}:${files[i].path}`] = !viewed && (expandAll || i < 2);
      }
      expandedMap = initial;
      lineLimits = {};
      fileFilter = "";
      lastFocusedFileKey = null;
      resetContextExpansion();
      untrack(resetPatchHighlight);
      draftAnchor = null;
    } else if (structuredFiles.length === 0) {
      expandedMap = {};
      lineLimits = {};
      fileFilter = "";
      resetContextExpansion();
      untrack(resetPatchHighlight);
    }
  });

  $effect(() => {
    const currentFiles = files;
    const guard = patchHighlightGuard;
    if (!guard) return;
    void expandedMap;

    for (let i = 0; i < currentFiles.length; i += 1) {
      const file = currentFiles[i];
      const key = `${i}:${file.path}`;
      if (!isExpanded(key) || file.binary || file.hunks.length === 0) continue;
      if (requestedFileKeys.has(key)) continue;
      requestedFileKeys.add(key);

      const backendLang = detectBackendLanguageFromPath(file.path);
      if (!usesBackendHighlight(backendLang)) continue;

      const fileLines: UnifiedDiffLine[] = [];
      for (const hunk of file.hunks) {
        for (const line of hunk.lines) {
          fileLines.push(line);
        }
      }
      if (fileLines.length === 0) continue;

      void highlightDiffSides(backendLang, fileLines).then((tokens) => {
        if (!guard.isLive() || !tokens) return;
        let updated = false;
        for (let j = 0; j < fileLines.length; j += 1) {
          const lineTokens = tokens[j];
          if (lineTokens) {
            backendTokensByLine.set(fileLines[j], lineTokens);
            updated = true;
          }
        }
        if (updated) untrack(() => (backendTokenRev += 1));
      });
    }
  });

  function tokensForLine(filePath: string, line: UnifiedDiffLine): SyntaxToken[] {
    void backendTokenRev;
    const documentTokens = backendTokensByLine.get(line);
    return resolveLineTokens(line.text, detectLanguageFromPath(filePath), { documentTokens });
  }

  let fileLinesCache = $state<Map<string, readonly string[]>>(new Map());
  let expandedAboveByFile = $state<Map<string, Map<number, number>>>(new Map());
  let expandedBelowByFile = $state<Map<string, Map<number, number>>>(new Map());
  let expandingKey = $state<string | null>(null);
  /** Bumped whenever the diff resets, so an in-flight context load is discarded. */
  let expandGeneration = 0;

  const EMPTY_EXPAND_MAP: ReadonlyMap<number, number> = new Map();
  const canExpandContext = $derived(Boolean(loadFileLines && !truncated));

  function resetContextExpansion() {
    fileLinesCache = new Map();
    expandedAboveByFile = new Map();
    expandedBelowByFile = new Map();
    expandingKey = null;
    expandGeneration += 1;
  }

  async function expandHunk(
    fileKey: string,
    filePath: string,
    hunkIdx: number,
    direction: "above" | "below",
  ): Promise<void> {
    if (!canExpandContext || !loadFileLines || !filePath) return;
    const opKey = `${fileKey}:${hunkIdx}`;
    if (expandingKey === opKey) return;
    const generation = expandGeneration;
    expandingKey = opKey;
    try {
      if (!fileLinesCache.has(filePath)) {
        const loaded = await loadFileLines(filePath);
        if (generation !== expandGeneration || !loaded) return;
        const nextCache = new Map(fileLinesCache);
        nextCache.set(filePath, loaded);
        fileLinesCache = nextCache;
      }
      if (generation !== expandGeneration) return;
      if (direction === "above") {
        const nextOuter = new Map(expandedAboveByFile);
        const nextInner = new Map(nextOuter.get(fileKey) ?? []);
        nextInner.set(hunkIdx, (nextInner.get(hunkIdx) ?? 0) + UNIFIED_CONTEXT_EXPAND_STEP);
        nextOuter.set(fileKey, nextInner);
        expandedAboveByFile = nextOuter;
      } else {
        const nextOuter = new Map(expandedBelowByFile);
        const nextInner = new Map(nextOuter.get(fileKey) ?? []);
        nextInner.set(hunkIdx, (nextInner.get(hunkIdx) ?? 0) + UNIFIED_CONTEXT_EXPAND_STEP);
        nextOuter.set(fileKey, nextInner);
        expandedBelowByFile = nextOuter;
      }
      draftAnchor = null;
    } finally {
      if (expandingKey === opKey) expandingKey = null;
    }
  }

  function isExpanded(key: string): boolean {
    if (key in expandedMap) return expandedMap[key];
    const sep = key.indexOf(":");
    const index = sep > 0 ? Number(key.slice(0, sep)) : -1;
    if (sep >= 0 && viewedPaths?.has(key.slice(sep + 1))) return false;
    return files.length <= defaultExpandLimit || (index >= 0 && index < 2);
  }

  function toggleFile(key: string, file: UnifiedPatchFile) {
    lastFocusedFileKey = key;
    const nextOpen = !isExpanded(key);
    expandedMap = { ...expandedMap, [key]: nextOpen };
    if (
      nextOpen &&
      file.patchLoaded === false &&
      onLoadFilePatch &&
      !loadingFilePaths?.has(file.path)
    ) {
      void onLoadFilePatch(file.path);
    }
  }

  /** Marks a file viewed (collapsing it) or unviewed (re-expanding it). */
  function handleToggleViewed(key: string, file: UnifiedPatchFile, next: boolean) {
    lastFocusedFileKey = key;
    onToggleViewed?.(file.path, next);
    expandedMap = { ...expandedMap, [key]: !next };
    if (
      !next &&
      file.patchLoaded === false &&
      onLoadFilePatch &&
      !loadingFilePaths?.has(file.path)
    ) {
      void onLoadFilePatch(file.path);
    }
  }

  /** Expands a file and scrolls its header into view in the virtual list. */
  async function jumpToFile(key: string): Promise<void> {
    if (fileFilter.trim() && !indexedFiles.some((entry) => entry.key === key)) {
      fileFilter = "";
    }
    lastFocusedFileKey = key;
    const target = allIndexedFiles.find((entry) => entry.key === key);
    if (!isExpanded(key)) {
      expandedMap = { ...expandedMap, [key]: true };
      if (
        target &&
        target.file.patchLoaded === false &&
        onLoadFilePatch &&
        !loadingFilePaths?.has(target.file.path)
      ) {
        void onLoadFilePatch(target.file.path);
      }
    }
    await tick();
    const rowIndex = displayRows.findIndex((row) => row.kind === "file-header" && row.fileKey === key);
    if (rowIndex >= 0) virtualList?.scrollToIndex(rowIndex, { align: "start", behavior: "smooth" });
  }

  function jumpToNextUnviewed() {
    if (allIndexedFiles.length === 0 || viewedStats.unviewed === 0) return;
    const currentIdx = lastFocusedFileKey
      ? allIndexedFiles.findIndex((entry) => entry.key === lastFocusedFileKey)
      : -1;
    for (let step = 1; step <= allIndexedFiles.length; step += 1) {
      const idx = (currentIdx + step + allIndexedFiles.length) % allIndexedFiles.length;
      const candidate = allIndexedFiles[idx];
      if (candidate && !isFileViewed(candidate.file.path)) {
        void jumpToFile(candidate.key);
        return;
      }
    }
  }

  function setAllExpanded(open: boolean) {
    const next: Record<string, boolean> = {};
    for (let i = 0; i < files.length; i += 1) {
      next[`${i}:${files[i].path}`] = open;
    }
    expandedMap = next;
  }

  function statusTone(status: UnifiedFileStatus): string {
    switch (status) {
      case "added":
        return "ok";
      case "deleted":
        return "danger";
      case "renamed":
        return "accent";
      default:
        return "neutral";
    }
  }

  /** Visible files with any requested hunk context spliced in. */
  const contextFiles = $derived.by(() => {
    if (!canExpandContext) return indexedFiles;
    return indexedFiles.map(({ file, key }) => ({
      key,
      file: expandUnifiedPatchFile(
        file,
        fileLinesCache.get(file.path),
        expandedAboveByFile.get(key) ?? EMPTY_EXPAND_MAP,
        expandedBelowByFile.get(key) ?? EMPTY_EXPAND_MAP,
      ),
    }));
  });

  const displayRows = $derived(
    flattenPatchDisplayRows({
      indexedFiles: contextFiles,
      isExpanded,
      lineLimits,
      commentIndexes,
      draftAnchor,
      loadingFilePaths,
      filePatchErrors,
      filePatchNotices,
      hasOnLoadFilePatch: Boolean(onLoadFilePatch),
      softLineLimit: SOFT_LINE_LIMIT,
      lineChunkSize: LINE_CHUNK_SIZE,
      threadsForLine: threadsForDiffLine,
      threadCountForFile,
      pendingForLine: pendingForDiffLine,
      contextExpansion: canExpandContext,
    }),
  );

  function rowKeyFn(item: PatchDisplayRow): string {
    return item.key;
  }
</script>

<div class="space-y-2 text-meta">
  {#if redacted || truncated || maxFilesNotice}
    <div class="flex flex-wrap items-center gap-2 rounded border border-warn/35 bg-warn/10 px-2.5 py-1.5 text-micro text-text">
      {#if redacted}
        <span>Potential secrets/env values were redacted before rendering this diff.</span>
      {/if}
      {#if truncated}
        <span>
          {#if totalBytes && totalBytes > 0}
            Diff preview truncated (total size {formatByteCount(totalBytes)}).
          {:else}
            Diff output exceeded the inline preview cap and was truncated.
          {/if}
        </span>
      {/if}
      {#if maxFilesNotice}
        <span data-testid="unified-max-files-notice">{maxFilesNotice}</span>
      {/if}
    </div>
  {/if}

  {#if partitionedThreads.outdated.length > 0}
    <div class="rounded-lg border border-border bg-surface/60 overflow-hidden" data-testid="unified-outdated-threads">
      <button
        type="button"
        class="w-full flex items-center gap-1.5 px-2.5 py-1.5 text-left text-micro font-medium text-textMuted hover:text-textPrimary transition-colors"
        aria-expanded={outdatedOpen}
        data-testid="unified-outdated-threads-toggle"
        onclick={() => (outdatedOpen = !outdatedOpen)}
      >
        {#if outdatedOpen}
          <ChevronDown size={13} class="shrink-0" />
        {:else}
          <ChevronRight size={13} class="shrink-0" />
        {/if}
        <span>Outdated threads ({partitionedThreads.outdated.length})</span>
      </button>
      {#if outdatedOpen}
        <div class="px-2 pb-2 space-y-2">
          {#each partitionedThreads.outdated as thread (thread.id)}
            {@const firstComment = thread.comments[0]}
            {@const busyThread = threadBusyId === thread.id}
            <div class="rounded-lg border border-border bg-surface p-2.5 font-sans text-micro text-textPrimary space-y-2" data-testid="unified-github-thread-outdated">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="flex flex-wrap items-center gap-1.5 min-w-0">
                  <span class="font-mono text-textMuted truncate">
                    {thread.path}{thread.original_line ? `:${thread.original_line}` : ""}
                  </span>
                  {#if firstComment}
                    <span class="font-medium text-textPrimary">@{firstComment.author}</span>
                    {#if formatIsoRelative(firstComment.created_at)}
                      <span class="text-textMuted">· {formatIsoRelative(firstComment.created_at)}</span>
                    {/if}
                  {/if}
                  <span class="gp-chip" data-tone={thread.is_resolved ? "ok" : "neutral"}>
                    {thread.is_resolved ? "Resolved" : "Unresolved"}
                  </span>
                </div>
                <div class="flex items-center gap-1 shrink-0">
                  {#if onReplyThread}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={busyThread}
                      onclick={() => {
                        replyingThreadId = replyingThreadId === thread.id ? null : thread.id;
                        replyDraft = "";
                      }}
                    >Reply</button>
                  {/if}
                  {#if onToggleThreadResolved}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={busyThread}
                      onclick={() => void onToggleThreadResolved?.(thread.id, !thread.is_resolved)}
                    >{thread.is_resolved ? "Unresolve" : "Resolve"}</button>
                  {/if}
                </div>
              </div>
              <div class="space-y-2">
                {#each thread.comments as comment, cIdx (comment.id)}
                  <div class={cIdx > 0 ? "rounded bg-background/60 p-2" : ""}>
                    {#if cIdx > 0}
                      <div class="text-textMuted mb-0.5">
                        <span class="font-medium text-textPrimary">@{comment.author}</span>
                        {#if formatIsoRelative(comment.created_at)} · {formatIsoRelative(comment.created_at)}{/if}
                      </div>
                    {/if}
                    <p class="whitespace-pre-wrap break-words text-textPrimary/90">{comment.body}</p>
                  </div>
                {/each}
              </div>
              {#if replyingThreadId === thread.id}
                <div class="space-y-1.5 pt-1">
                  <textarea
                    class="gp-field-multi w-full min-h-12 text-xs"
                    placeholder="Write a reply…"
                    aria-label="Reply to review thread"
                    bind:value={replyDraft}
                    disabled={busyThread}
                    onkeydown={(e) => {
                      if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                        e.preventDefault();
                        void submitThreadReply(thread.id);
                      } else if (e.key === "Escape") {
                        e.preventDefault();
                        replyingThreadId = null;
                      }
                    }}
                  ></textarea>
                  <div class="flex items-center justify-end gap-1.5">
                    <button type="button" class="gp-btn" data-size="sm" data-variant="ghost" disabled={busyThread} onclick={() => (replyingThreadId = null)}>Cancel</button>
                    <button type="button" class="gp-btn" data-size="sm" data-variant="primary" disabled={busyThread || !replyDraft.trim()} onclick={() => void submitThreadReply(thread.id)}>Reply</button>
                  </div>
                </div>
              {/if}
            </div>
          {/each}
        </div>
      {/if}
    </div>
  {/if}

  {#if files.length === 0}
    <div class="flex items-center gap-2 rounded border border-border px-3 py-3 text-textMuted">
      <FileDiff size={14} />
      <span>{emptyMessage}</span>
    </div>
  {:else}
    <div class="flex flex-wrap items-center justify-between gap-2 text-micro font-mono text-textMuted">
      <span>
        {#if totalFileCount && totalFileCount > files.length}
          Showing {files.length} of {totalFileCount} files ·
        {:else}
          {files.length} {files.length === 1 ? "file" : "files"} ·
        {/if}
        <span class="text-ok">+{totals.additions}</span>
        <span class="mx-0.5">/</span>
        <span class="text-danger">−{totals.deletions}</span>
        {#if hasViewedTracking}
          <span class="gp-chip ml-1" data-tone={viewedStats.unviewed === 0 ? "ok" : "neutral"} data-testid="unified-viewed-summary">
            {viewedStats.viewed}/{files.length} viewed · {viewedStats.unviewed} unviewed
          </span>
        {/if}
      </span>
      {#if files.length > 1 || hasViewedTracking}
        <span class="flex flex-wrap items-center gap-1">
          {#if hasViewedTracking}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={viewedStats.unviewed === 0}
              data-testid="unified-next-unviewed-btn"
              onclick={jumpToNextUnviewed}
            >
              Next unviewed
            </button>
          {/if}
          {#if files.length > 1}
            <button type="button" class="gp-btn" data-size="sm" onclick={() => setAllExpanded(true)}>
              Expand all
            </button>
            <button type="button" class="gp-btn" data-size="sm" onclick={() => setAllExpanded(false)}>
              Collapse all
            </button>
          {/if}
        </span>
      {/if}
    </div>

    {#if files.length > 1}
      <nav
        class="flex items-center gap-1 overflow-x-auto pb-1"
        aria-label="Jump to changed file"
        data-testid="unified-file-jump-strip"
      >
        {#each allIndexedFiles as { file, key } (key)}
          {@const viewed = isFileViewed(file.path)}
          <button
            type="button"
            class="gp-btn shrink-0 max-w-48 font-mono text-micro {viewed ? 'opacity-65' : ''}"
            data-size="sm"
            title={file.path}
            data-testid="unified-file-jump-chip"
            onclick={() => void jumpToFile(key)}
          >
            {#if viewed}
              <Check size={11} class="shrink-0 text-ok" />
            {/if}
            <span class="truncate">{fileBasename(file.path)}</span>
          </button>
        {/each}
      </nav>
    {/if}

    {#if files.length > 4}
      <div class="gp-field-shell flex items-center gap-1.5 rounded border border-border/65 bg-background px-2 py-1">
        <Funnel size={11} class="shrink-0 text-textMuted" />
        <input
          bind:value={fileFilter}
          type="text"
          placeholder="Filter files…"
          aria-label="Filter changed files"
          class="flex-1 min-w-0 bg-transparent text-micro text-text placeholder:text-textMuted"
        />
      </div>
    {/if}

    <VirtualList
      bind:this={virtualList}
      items={displayRows}
      rowHeight={22}
      virtualize={true}
      variableHeight={true}
      overscan={12}
      key={rowKeyFn}
      class="max-h-[65vh] rounded border border-border bg-background"
    >
      {#snippet row(item)}
        {#if item}
          {#if item.kind === "file-header"}
            {@const headerViewed = isFileViewed(item.file.path)}
            <div class="flex items-center bg-surface/40 hover:bg-background/80 transition-colors" data-file-path={item.file.path}>
            <button
              type="button"
              class="flex-1 min-w-0 flex items-center justify-between gap-2 px-2.5 py-1.5 text-left"
              aria-expanded={item.expanded}
              data-patch-file-key={item.fileKey}
              data-testid="unified-file-header"
              onclick={() => toggleFile(item.fileKey, item.file)}
            >
              <span class="flex items-center gap-1.5 min-w-0 font-mono text-micro {headerViewed ? 'text-textMuted' : 'text-text'}">
                {#if item.expanded}
                  <ChevronDown size={13} class="shrink-0 text-textMuted" />
                {:else}
                  <ChevronRight size={13} class="shrink-0 text-textMuted" />
                {/if}
                <span class="truncate">
                  {#if item.file.oldPath && item.file.status === "renamed"}
                    {item.file.oldPath} → {item.file.path}
                  {:else}
                    {item.file.path}
                  {/if}
                </span>
              </span>
              <span class="flex items-center gap-2 shrink-0 font-mono text-micro">
                {#if fileFindingCount(item.file.path) > 0}
                  <span class="gp-chip" data-tone="danger" data-testid="unified-file-finding-count">
                    {fileFindingCount(item.file.path)} finding{fileFindingCount(item.file.path) === 1 ? "" : "s"}
                  </span>
                {/if}
                {#if item.commentCount > 0}
                  <span class="gp-chip" data-tone="accent" data-testid="unified-file-comment-count">
                    {item.commentCount} note{item.commentCount === 1 ? "" : "s"}
                  </span>
                {/if}
                {#if item.file.status !== "modified"}
                  <span class="gp-chip" data-tone={statusTone(item.file.status)}>{item.file.status}</span>
                {/if}
                {#if !item.file.binary}
                  <span class="text-ok">+{item.file.additions}</span>
                  <span class="text-danger">−{item.file.deletions}</span>
                {/if}
              </span>
            </button>
            {#if hasViewedTracking}
              <label
                class="flex items-center gap-1 shrink-0 font-sans text-micro text-textMuted cursor-pointer select-none pl-2 pr-2.5"
                data-testid="unified-file-viewed-label"
              >
                <Checkbox
                  ariaLabel={`Mark ${item.file.path} as viewed`}
                  checked={headerViewed}
                  disabled={!onToggleViewed}
                  testId="unified-file-viewed-checkbox"
                  onchange={(next) => handleToggleViewed(item.fileKey, item.file, next)}
                />
                <span>Viewed</span>
              </label>
            {/if}
            </div>
            {#if item.expanded}
              {#each fileLevelFindings(item.file.path) as finding (finding.id)}
                <div class="mx-3 my-1.5 font-sans">
                  <PreReviewFindingCard
                    {finding}
                    compact={true}
                    promoted={promotedFindingIds.has(finding.id)}
                    onPromote={onPromoteFinding ? (f) => onPromoteFinding?.(f, "") : undefined}
                    onDismiss={onDismissFinding}
                  />
                </div>
              {/each}
            {/if}
          {:else if item.kind === "file-message"}
            <div
              class="px-3 py-2 flex items-center justify-between gap-2 text-micro font-mono {item.tone === 'danger'
                ? 'text-danger bg-danger/10'
                : item.tone === 'warn'
                  ? 'text-warn bg-warn/10'
                  : 'text-textMuted'}"
              data-testid="unified-file-message"
            >
              <span class="min-w-0 flex-1">{item.message}</span>
              {#if item.actionLabel && onLoadFilePatch}
                <button
                  type="button"
                  class="gp-btn shrink-0"
                  data-size="sm"
                  data-testid="unified-load-file-patch"
                  onclick={() => void onLoadFilePatch?.(item.filePath)}
                >
                  {item.actionLabel}
                </button>
              {/if}
            </div>
          {:else if item.kind === "hunk-header"}
            <div class="flex items-center gap-2 bg-accent/5 text-textMuted px-2.5 py-0.5 font-mono text-micro leading-[18px] select-none">
              <span class="truncate">{item.header}</span>
              {#if item.expandable}
                {#if item.canExpandAbove > 0}
                  <button
                    type="button"
                    class="gp-btn shrink-0 px-1.5! font-sans text-micro"
                    data-size="sm"
                    data-variant="ghost"
                    data-testid="unified-expand-above"
                    disabled={expandingKey === `${item.fileKey}:${item.hunkIdx}`}
                    aria-label="Expand context above hunk"
                    title={`Expand ${Math.min(UNIFIED_CONTEXT_EXPAND_STEP, item.canExpandAbove)} context lines above`}
                    onclick={() => void expandHunk(item.fileKey, item.filePath, item.hunkIdx, "above")}
                  >
                    ↑ +{Math.min(UNIFIED_CONTEXT_EXPAND_STEP, item.canExpandAbove)}
                  </button>
                {/if}
                {#if item.canExpandBelow}
                  <button
                    type="button"
                    class="gp-btn shrink-0 px-1.5! font-sans text-micro"
                    data-size="sm"
                    data-variant="ghost"
                    data-testid="unified-expand-below"
                    disabled={expandingKey === `${item.fileKey}:${item.hunkIdx}`}
                    aria-label="Expand context below hunk"
                    title="Expand context lines below"
                    onclick={() => void expandHunk(item.fileKey, item.filePath, item.hunkIdx, "below")}
                  >
                    ↓ +{item.canExpandBelowCount !== null ? Math.min(UNIFIED_CONTEXT_EXPAND_STEP, item.canExpandBelowCount) : UNIFIED_CONTEXT_EXPAND_STEP}
                  </button>
                {/if}
              {/if}
            </div>
          {:else if item.kind === "diff-line"}
            {@const line = item.line}
            {@const rowKey = `${item.fileKey}:${item.hunkIdx}:${item.lineIdx}`}
            {@const lineFindings = item.lineNum > 0 ? findingsForLine(item.filePath, item.lineNum, item.side) : []}
            {@const lineSnippet = `${line.kind === "add" ? "+" : line.kind === "del" ? "-" : " "} ${line.text}`}
            {@const inDraftRange = isInDraftRange(item.fileKey, item.hunkIdx, item.lineIdx)}
            {@const inSavedRange = item.lineNum > 0 && lineHasCommentRange(item.filePath, item.lineNum, item.side)}
            {@const isJumped = highlightedRowKey === rowKey}
            <div
              data-patch-row-key={rowKey}
              class="group flex items-stretch whitespace-pre overflow-x-auto font-mono text-micro leading-[18px] {isJumped
                ? 'bg-accent/20 text-text'
                : inDraftRange
                  ? 'bg-accent/15 text-text'
                  : line.kind === 'add'
                    ? 'bg-ok/10 text-text'
                    : line.kind === 'del'
                      ? 'bg-danger/10 text-text'
                      : line.kind === 'meta'
                        ? 'text-textMuted italic'
                        : inSavedRange
                          ? 'bg-accent/5 text-text'
                          : 'text-textMuted'}"
              data-testid="unified-diff-line"
            >
              {#if canOpenLineComposer && item.lineNum > 0 && line.kind !== "meta"}
                <button
                  type="button"
                  class="w-5 shrink-0 flex items-center justify-center opacity-0 group-hover:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15"
                  aria-label={`Comment on ${item.filePath}:${item.lineNum}`}
                  title={`Click to comment on ${item.filePath}:${item.lineNum} (Shift-click to select range)`}
                  data-testid="unified-line-comment-btn"
                  onclick={(e) => {
                    const lineFile = fileForKey(item.fileKey);
                    if (lineFile) openLineAnchor(lineFile, item.fileKey, item.hunkIdx, item.lineIdx, e.shiftKey);
                  }}
                >
                  <MessageSquarePlus size={11} />
                </button>
              {/if}
              {#if canOpenLineComposer && item.lineNum > 0 && line.kind !== "meta"}
                <button
                  type="button"
                  class="w-10 shrink-0 px-1.5 text-right select-none opacity-60 hover:opacity-100 tabular-nums"
                  tabindex={-1}
                  title={`Select ${item.filePath}:${item.lineNum} (Shift-click for multi-line range)`}
                  onclick={(e) => {
                    const lineFile = fileForKey(item.fileKey);
                    if (lineFile) openLineAnchor(lineFile, item.fileKey, item.hunkIdx, item.lineIdx, e.shiftKey);
                  }}
                >{line.oldLine ?? ""}</button>
                <button
                  type="button"
                  class="w-10 shrink-0 pr-2 pl-1.5 text-right select-none opacity-60 hover:opacity-100 tabular-nums"
                  tabindex={-1}
                  title={`Select ${item.filePath}:${item.lineNum} (Shift-click for multi-line range)`}
                  onclick={(e) => {
                    const lineFile = fileForKey(item.fileKey);
                    if (lineFile) openLineAnchor(lineFile, item.fileKey, item.hunkIdx, item.lineIdx, e.shiftKey);
                  }}
                >{line.newLine ?? ""}</button>
              {:else}
                <span class="w-10 shrink-0 px-1.5 text-right select-none opacity-60 tabular-nums">{line.oldLine ?? ""}</span>
                <span class="w-10 shrink-0 pr-2 pl-1.5 text-right select-none opacity-60 tabular-nums">{line.newLine ?? ""}</span>
              {/if}
              <span class="w-5 shrink-0 text-center select-none">{line.kind === "add" ? "+" : line.kind === "del" ? "-" : line.kind === "meta" ? "\\" : " "}</span>
              <!-- Justified: Cmd/Ctrl+click opens the inline symbol definition peek without adding thousands of tab stops. -->
              <!-- svelte-ignore a11y_no_static_element_interactions -->
              <!-- svelte-ignore a11y_click_events_have_key_events -->
              <span
                class="px-1.5 flex-1 {(onSymbolClick || activeRepoPath) && line.kind !== 'meta' ? 'cursor-text' : ''}"
                data-diff-line-text
                onclick={(e) => {
                  if (line.kind !== "meta") handlePatchLineClick(e, item.filePath, item.lineNum);
                }}
              >{#if line.kind === "meta"}{line.text}{:else}{#each tokensForLine(item.filePath, line) as token}<span class={tokenClass(token.type)}>{token.text}</span>{/each}{/if}</span>
            </div>
            {#each lineFindings as finding (finding.id)}
              <div class="mx-4 my-1.5 font-sans" data-testid="unified-inline-finding">
                <PreReviewFindingCard
                  {finding}
                  compact={true}
                  promoted={promotedFindingIds.has(finding.id)}
                  onPromote={onPromoteFinding ? (f) => onPromoteFinding?.(f, lineSnippet) : undefined}
                  onDismiss={onDismissFinding}
                />
              </div>
            {/each}
          {:else if item.kind === "inline-comment"}
            {@const c = item.comment}
            {@const isEditingInline = editingCommentId === c.id}
            <div class="mx-4 my-1.5 max-w-3xl flex items-start justify-between gap-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-2 font-sans text-micro text-textPrimary" data-testid="unified-inline-comment">
              <div class="min-w-0 flex-1 space-y-1">
                <span class="font-mono text-accent">Draft · {c.filePath}:{c.startLine}{c.endLine > c.startLine ? `-${c.endLine}` : ""}</span>
                {#if isEditingInline}
                  <div class="space-y-1.5" data-testid="unified-inline-editor">
                    <textarea
                      class="gp-field-multi w-full min-h-12 text-xs"
                      aria-label={`Edit review note for ${c.filePath}:${c.startLine}`}
                      bind:value={editingCommentNote}
                      onkeydown={(e) => {
                        if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                          e.preventDefault();
                          saveInlineEdit();
                        } else if (e.key === "Escape") {
                          e.preventDefault();
                          cancelInlineEdit();
                        }
                      }}
                    ></textarea>
                    <div class="flex items-center justify-end gap-1.5">
                      <button type="button" class="gp-btn" data-size="sm" data-variant="ghost" onclick={cancelInlineEdit}>Cancel</button>
                      <button type="button" class="gp-btn" data-size="sm" data-variant="primary" disabled={!editingCommentNote.trim()} onclick={saveInlineEdit}>Save</button>
                    </div>
                  </div>
                {:else}
                  <MarkdownBody source={c.note} density="dense" class="text-micro text-textPrimary select-text" />
                {/if}
              </div>
              <div class="flex items-center gap-1 shrink-0">
                {#if onUpdateComment}
                  <button
                    type="button"
                    class="gp-icon-btn text-textMuted hover:text-accent shrink-0"
                    data-size="sm"
                    aria-label="Edit review comment"
                    data-testid="unified-inline-edit-btn"
                    onclick={() => (isEditingInline ? cancelInlineEdit() : startInlineEdit(c))}
                  >
                    <Pencil size={11} />
                  </button>
                {/if}
                {#if onRemoveComment}
                  <button
                    type="button"
                    class="gp-icon-btn text-textMuted hover:text-danger shrink-0"
                    data-size="sm"
                    aria-label="Remove review comment"
                    onclick={() => {
                      if (editingCommentId === c.id) cancelInlineEdit();
                      onRemoveComment?.(c.id);
                    }}
                  >
                    <Trash size={11} />
                  </button>
                {/if}
              </div>
            </div>
          {:else if item.kind === "review-thread"}
            {@const thread = item.thread}
            {@const firstComment = thread.comments[0]}
            {@const busyThread = threadBusyId === thread.id}
            <div class="mx-4 my-1.5 max-w-3xl rounded-lg border border-border bg-surface p-2.5 font-sans text-micro text-textPrimary space-y-2" data-testid="unified-github-thread">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="flex items-center gap-1.5 min-w-0">
                  {#if firstComment?.avatar_url}
                    <img src={firstComment.avatar_url} alt="@{firstComment.author}" class="w-4 h-4 rounded-full object-cover border border-border shrink-0" />
                  {/if}
                  {#if firstComment}
                    <span class="font-medium text-textPrimary">@{firstComment.author}</span>
                    {#if formatIsoRelative(firstComment.created_at)}
                      <span class="text-textMuted">· {formatIsoRelative(firstComment.created_at)}</span>
                    {/if}
                  {/if}
                  <span class="gp-chip" data-tone={thread.is_resolved ? "ok" : "neutral"} data-testid="unified-github-thread-status">
                    {thread.is_resolved ? "Resolved" : "Unresolved"}
                  </span>
                </div>
                <div class="flex items-center gap-1 shrink-0">
                  {#if onReplyThread}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={busyThread}
                      data-testid="unified-github-thread-reply-btn"
                      onclick={() => {
                        replyingThreadId = replyingThreadId === thread.id ? null : thread.id;
                        replyDraft = "";
                      }}
                    >Reply</button>
                  {/if}
                  {#if onToggleThreadResolved}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={busyThread}
                      data-testid="unified-github-thread-resolve-btn"
                      onclick={() => void onToggleThreadResolved?.(thread.id, !thread.is_resolved)}
                    >{thread.is_resolved ? "Unresolve" : "Resolve"}</button>
                  {/if}
                </div>
              </div>
              <div class="space-y-2">
                {#each thread.comments as comment, cIdx (comment.id)}
                  <div class={cIdx > 0 ? "rounded bg-background/60 p-2" : ""}>
                    {#if cIdx > 0}
                      <div class="text-textMuted mb-0.5">
                        <span class="font-medium text-textPrimary">@{comment.author}</span>
                        {#if formatIsoRelative(comment.created_at)} · {formatIsoRelative(comment.created_at)}{/if}
                      </div>
                    {/if}
                    <p class="whitespace-pre-wrap break-words text-textPrimary/90">{comment.body}</p>
                  </div>
                {/each}
              </div>
              {#if replyingThreadId === thread.id}
                <div class="space-y-1.5 pt-1" data-testid="unified-github-thread-reply-composer">
                  <textarea
                    class="gp-field-multi w-full min-h-12 text-xs"
                    placeholder="Write a reply…"
                    aria-label="Reply to review thread"
                    bind:value={replyDraft}
                    disabled={busyThread}
                    onkeydown={(e) => {
                      if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                        e.preventDefault();
                        void submitThreadReply(thread.id);
                      } else if (e.key === "Escape") {
                        e.preventDefault();
                        replyingThreadId = null;
                      }
                    }}
                  ></textarea>
                  <div class="flex items-center justify-end gap-1.5">
                    <button type="button" class="gp-btn" data-size="sm" data-variant="ghost" disabled={busyThread} onclick={() => (replyingThreadId = null)}>Cancel</button>
                    <button type="button" class="gp-btn" data-size="sm" data-variant="primary" disabled={busyThread || !replyDraft.trim()} onclick={() => void submitThreadReply(thread.id)}>Reply</button>
                  </div>
                </div>
              {/if}
            </div>
          {:else if item.kind === "pending-comment"}
            {@const pc = item.comment}
            <div
              class="mx-4 my-1.5 max-w-3xl rounded-lg border border-warn/35 bg-surface px-2.5 py-2 font-sans text-micro text-textPrimary space-y-1.5"
              data-testid="unified-pending-comment"
            >
              <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="flex items-center gap-1.5 min-w-0">
                  <span class="gp-chip" data-tone="warn">Pending</span>
                  <span class="font-medium text-textPrimary">@{pc.author || "you"}</span>
                  <span class="text-textMuted">· draft on GitHub, published when the review is submitted</span>
                </div>
                {#if editingPendingId !== pc.id}
                  <div class="flex items-center gap-1 shrink-0">
                    {#if onEditPendingComment}
                      <button
                        type="button"
                        class="gp-icon-btn text-textMuted hover:text-accent"
                        data-size="sm"
                        aria-label="Edit pending review comment"
                        disabled={isSyncing(pc.id)}
                        data-testid="pending-comment-edit-btn"
                        onclick={() => {
                          editingPendingId = pc.id;
                          editingPendingBody = pc.body;
                        }}
                      >
                        <Pencil size={11} />
                      </button>
                    {/if}
                    {#if onDeletePendingComment}
                      <button
                        type="button"
                        class="gp-icon-btn text-textMuted hover:text-danger"
                        data-size="sm"
                        aria-label="Delete pending review comment"
                        disabled={isSyncing(pc.id)}
                        data-testid="pending-comment-delete-btn"
                        onclick={() => void onDeletePendingComment?.(pc.id)}
                      >
                        <Trash size={11} />
                      </button>
                    {/if}
                  </div>
                {/if}
              </div>
              {#if editingPendingId === pc.id}
                <div class="space-y-1.5">
                  <textarea
                    class="gp-field-multi w-full min-h-12 text-xs"
                    aria-label="Edit pending review comment"
                    bind:value={editingPendingBody}
                    onkeydown={(e) => {
                      if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                        e.preventDefault();
                        void saveEditedPendingComment(pc.id);
                      } else if (e.key === "Escape") {
                        e.preventDefault();
                        editingPendingId = null;
                      }
                    }}
                  ></textarea>
                  <div class="flex items-center justify-end gap-1.5">
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-variant="ghost"
                      onclick={() => {
                        editingPendingId = null;
                        editingPendingBody = "";
                      }}
                    >Cancel</button>
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-variant="primary"
                      disabled={!editingPendingBody.trim() || isSyncing(pc.id)}
                      onclick={() => void saveEditedPendingComment(pc.id)}
                    >Save</button>
                  </div>
                </div>
              {:else}
                <p class="whitespace-pre-wrap break-words text-textPrimary/90 {isSyncing(pc.id) ? 'opacity-60' : ''}">{pc.body}</p>
              {/if}
            </div>
          {:else if item.kind === "comment-composer"}
            <div class="mx-4 my-1 rounded border border-accent/35 bg-surface p-2 font-sans space-y-1.5" data-testid="unified-comment-composer">
              <div class="flex items-center justify-between gap-2 text-micro font-mono text-textMuted">
                <span>
                  Comment on {item.anchor.filePath}:{item.anchor.startLine}{item.anchor.endLine > item.anchor.startLine ? `-${item.anchor.endLine}` : ""}
                </span>
                {#if item.anchor.startLine === item.anchor.endLine}
                  <span class="font-sans text-textMuted">Shift-click another line for a range</span>
                {/if}
              </div>
              <textarea
                class="gp-field-multi w-full min-h-12 text-xs"
                placeholder="Write review note for the agent…"
                aria-label={`Review note for ${item.anchor.filePath}:${item.anchor.startLine}${item.anchor.endLine > item.anchor.startLine ? `-${item.anchor.endLine}` : ""}`}
                bind:value={draftNote}
                onkeydown={(e) => {
                  if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                    e.preventDefault();
                    submitDraftComment();
                  } else if (e.key === "Escape") {
                    e.preventDefault();
                    draftAnchor = null;
                  }
                }}
              ></textarea>
              <div class="flex items-center justify-end gap-1.5">
                <button type="button" class="gp-btn" data-size="sm" data-variant="ghost" disabled={submittingGithubDraft} onclick={() => (draftAnchor = null)}>Cancel</button>
                {#if githubComposerEnabled && item.anchor.startLine === item.anchor.endLine}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={!draftNote.trim() || submittingGithubDraft}
                    title="Save as a Pending draft comment on your GitHub review"
                    data-testid="composer-submit-github"
                    onclick={() => void submitDraftToGithub()}
                  >
                    {pendingComments.length > 0 ? "Add to GitHub pending review" : "Start GitHub pending review"}
                  </button>
                {/if}
                {#if onAddComment}
                  <button type="button" class="gp-btn" data-size="sm" data-variant="primary" disabled={!draftNote.trim() || submittingGithubDraft} onclick={submitDraftComment}>Add comment</button>
                {/if}
              </div>
            </div>
          {:else if item.kind === "file-expand-lines"}
            <div class="px-2.5 py-1.5 flex flex-wrap items-center justify-between gap-2 text-micro text-textMuted bg-surface/30" data-testid="unified-expand-lines">
              <span>Showing first {item.shownLines} of {item.totalLines} lines in {item.filePath}</span>
              <span class="flex items-center gap-1.5 shrink-0">
                <button
                  type="button"
                  class="gp-btn shrink-0"
                  data-size="sm"
                  onclick={() => (lineLimits = { ...lineLimits, [item.fileKey]: item.shownLines + item.nextStep })}
                >
                  Show {item.nextStep} more
                </button>
                {#if item.remaining > item.nextStep}
                  <button
                    type="button"
                    class="gp-btn shrink-0"
                    data-size="sm"
                    data-testid="unified-show-all-lines"
                    onclick={() => (lineLimits = { ...lineLimits, [item.fileKey]: item.totalLines })}
                  >
                    Show all ({item.remaining} more)
                  </button>
                {/if}
              </span>
            </div>
          {/if}
        {/if}
      {/snippet}
    </VirtualList>

    {#if hasMoreFiles && onLoadMoreFiles}
      <div class="flex items-center justify-between gap-2 rounded border border-border/65 bg-surface/50 px-2.5 py-1.5 text-micro text-textMuted" data-testid="unified-load-more-files-bar">
        <span>
          Loaded {files.length}{totalFileCount ? ` of ${totalFileCount}` : ""} changed files
        </span>
        <button
          type="button"
          class="gp-btn shrink-0"
          data-size="sm"
          disabled={loadingMoreFiles}
          data-testid="unified-load-more-files"
          onclick={onLoadMoreFiles}
        >
          {loadingMoreFiles ? "Loading…" : "Load more files"}
        </button>
      </div>
    {/if}
  {/if}

  <SymbolPeekPopover
    open={peekOpen}
    repoPath={activeRepoPath}
    symbolName={peekSymbolName}
    anchor={peekAnchor}
    loading={peekLoading}
    result={peekResult}
    onClose={closeSymbolPeek}
    onOpenInCode={openPeekInCode}
    onRetry={retrySymbolPeek}
  />
</div>
