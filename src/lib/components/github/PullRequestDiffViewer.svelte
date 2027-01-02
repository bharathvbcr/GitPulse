<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { tick, untrack } from "svelte";
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import ChevronLeft from "@lucide/svelte/icons/chevron-left";
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import Columns2 from "@lucide/svelte/icons/columns-2";
  import FileCode from "@lucide/svelte/icons/file-code";
  import FileDiff from "@lucide/svelte/icons/file-diff";
  import Filter from "@lucide/svelte/icons/filter";
  import GitCommitHorizontal from "@lucide/svelte/icons/git-commit-horizontal";
  import MessageSquarePlus from "@lucide/svelte/icons/message-square-plus";
  import Rows2 from "@lucide/svelte/icons/rows-2";
  import Sparkles from "@lucide/svelte/icons/sparkles";
  import Trash2 from "@lucide/svelte/icons/trash-2";
  import UnfoldVertical from "@lucide/svelte/icons/unfold-vertical";
  import WrapText from "@lucide/svelte/icons/wrap-text";
  import VirtualList from "../VirtualList.svelte";
  import Checkbox from "../Checkbox.svelte";
  import ReviewThreadCard from "./ReviewThreadCard.svelte";
  import {
    splitUnifiedPatch,
    type UnifiedFileStatus,
    type UnifiedPatchFile,
    type UnifiedPatchFileState,
  } from "../../diff/unifiedPatch";
  import {
    contextLinesOf,
    moveDraftNote,
    settledDraftNote,
    buildRemoteFileDiffModel,
    buildRemoteFileRail,
    DEFAULT_REMOTE_DIFF_CACHE_LIMIT,
    LruCache,
    REMOTE_CONTEXT_EXPAND_STEP,
    type RemoteDiffLine,
    type RemoteFileDiffModel,
    type RemoteHunkMeta,
  } from "../../diff/remoteDiffModel";
  import { composeLineSpans, type DiffSpan } from "../../diff/highlight";
  import { detectLanguageFromPath, tokenClass, type SupportedLanguage } from "../../files/syntaxHighlight";
  import { stepUnviewedFile } from "../../diff/viewedFiles";
  import type { AnnotatedDiffLine } from "../../diff/wordDiff";
  import {
    annotationsByPath,
    annotationsOnRow,
    annotationTone,
    rowOfNewLine,
    worstAnnotationTone,
    type AnnotationTone,
  } from "../../diff/checkAnnotations";
  import { SEVERITY_LABELS, severityTone } from "../../diff/aiReview";
  import { partitionManviFindings, worstFindingTone } from "../../diff/manviFindings";
  import { confidenceLabel, findingPlace, type ManviReviewFinding } from "../../github/manviReview";
  import type { AddReviewCommentInput, ReviewComment, ReviewCommentSide } from "../../diff/reviewComments";
  import { computeLineRange, formatLineRange, isCompatibleDiffSide } from "../../diff/lineSelection";
  import { annotatedLineNumber, annotatedRangeSnippet } from "../../diff/remoteDiffModel";
  import type { ApplyLocalSuggestionOutcome, ApplySuggestionRequest } from "../../github/suggestions";
  import type {
    CheckRunAnnotation,
    DiffJumpTarget,
    PullRequestCommit,
    PullRequestFileContent,
    PullRequestReviewThread,
  } from "../../github/types";
  import {
    composerDraftStore,
    confirmDiscardDraft,
    diffCommentDraftKey,
    type DiffCommentDraft,
  } from "../../stores/composerDraftStore";
  import { interfaceStore } from "../../stores/interfaceStore";

  export interface RemoteCommitRangeSelection {
    mode: "all" | "commit" | "range";
    baseSha?: string;
    headSha?: string;
    label?: string;
  }

  interface Props {
    patch: string;
    fileList?: readonly UnifiedPatchFile[] | null;
    fileStates?: Readonly<Record<string, UnifiedPatchFileState>>;
    onLoadFile?: (path: string) => void;
    onLoadFileContent?: (path: string, blobSha?: string) => Promise<PullRequestFileContent | null>;
    truncated?: boolean;
    totalBytes?: number;
    emptyMessage?: string;
    draftScopeKey?: string;
    comments?: readonly ReviewComment[];
    onAddComment?: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
    onRemoveComment?: (id: string) => void;
    reviewThreads?: readonly PullRequestReviewThread[];
    threadsBusy?: boolean;
    threadDraftKey?: (threadId: string) => string;
    onReplyThread?: (threadId: string, body: string) => Promise<boolean>;
    onResolveThread?: (threadId: string, resolved: boolean) => Promise<boolean>;
    /** Applies a fenced suggestion block in a review thread to the local checkout. */
    onApplySuggestion?: (request: ApplySuggestionRequest) => Promise<ApplyLocalSuggestionOutcome>;
    viewedPaths?: ReadonlySet<string>;
    changedSinceViewed?: ReadonlySet<string>;
    onToggleViewed?: (path: string, viewed: boolean, blobSha?: string) => void;
    onSendThread?: (thread: PullRequestReviewThread) => void;
    sendingThread?: boolean;
    threadsRepoPath?: string;
    /** Commits in the pull request for single-commit or incremental range filtering. */
    commits?: readonly PullRequestCommit[];
    /** More commits exist than the ones listed. */
    commitsTruncated?: boolean;
    activeRange?: RemoteCommitRangeSelection;
    rangeLoading?: boolean;
    onSelectRange?: (selection: RemoteCommitRangeSelection) => void;
    /** What the checks said about lines of the new files; shown on the full diff only. */
    annotations?: readonly CheckRunAnnotation[];
    /** Filtered Manvi review findings to anchor inline or show in the unanchored tray. */
    manviFindings?: readonly ManviReviewFinding[];
    /** Finding IDs Manvi explicitly marked as unanchored. */
    manviUnanchoredIds?: readonly string[];
    onDismissManviFinding?: (id: string) => void;
    onPostManviFinding?: (finding: ManviReviewFinding) => void;
    onSendManviFinding?: (finding: ManviReviewFinding) => void;
    onJumpToManviFinding?: (path: string, line: number) => void;
    /** The line to bring on screen, until `onJumpHandled` says it is there or can't be. */
    jumpTarget?: DiffJumpTarget | null;
    onJumpHandled?: () => void;
    /** Initial diff layout mode ("unified" or "split"). */
    initialViewMode?: "unified" | "split";
    /** Initial scroll position for the virtualized diff viewport (useful for jumping/testing). */
    initialScrollTop?: number;
  }

  let {
    patch,
    fileList = null,
    fileStates = {},
    onLoadFile,
    onLoadFileContent,
    truncated = false,
    totalBytes,
    emptyMessage = "No textual file changes in this pull request.",
    draftScopeKey,
    comments = [],
    onAddComment,
    onRemoveComment,
    reviewThreads = [],
    threadsBusy = false,
    threadDraftKey,
    onReplyThread,
    onResolveThread,
    onApplySuggestion,
    viewedPaths,
    changedSinceViewed,
    onToggleViewed,
    onSendThread,
    sendingThread = false,
    threadsRepoPath,
    commits = [],
    commitsTruncated = false,
    activeRange = { mode: "all" },
    rangeLoading = false,
    onSelectRange,
    annotations = [],
    manviFindings = [],
    manviUnanchoredIds = [],
    onDismissManviFinding,
    onPostManviFinding,
    onSendManviFinding,
    onJumpToManviFinding,
    jumpTarget = null,
    onJumpHandled,
    initialViewMode = "unified",
    initialScrollTop = 0,
  }: Props = $props();

  const ROW_HEIGHT = 20;

  // Bounded LRU caches so switching across hundreds of files never exhausts WebView memory.
  // A model stands for one parsed file. Path, counts and even hunks can be the same
  // after a push, so the entry keeps the file it was built from and is checked against it.
  const modelCache = new LruCache<string, { file: UnifiedPatchFile; model: RemoteFileDiffModel }>(DEFAULT_REMOTE_DIFF_CACHE_LIMIT);
  const contentCache = new LruCache<string, string[]>(DEFAULT_REMOTE_DIFF_CACHE_LIMIT);
  const blobPreviewCache = new LruCache<string, PullRequestFileContent>(DEFAULT_REMOTE_DIFF_CACHE_LIMIT);

  let viewMode = $state<"unified" | "split">(untrack(() => initialViewMode));
  let wordWrap = $state(false);
  let syntaxOverride = $state<boolean | null>(null);
  const syntaxOn = $derived(syntaxOverride ?? $interfaceStore.diffSyntaxHighlight);
  let scrollTop = $state(untrack(() => initialScrollTop));

  let fileFilter = $state("");
  let selectedPath = $state<string | null>(null);
  let expandedAbove = $state<Map<string, number>>(new Map());
  let expandedBelow = $state<Map<string, number>>(new Map());
  let expandingHunkKey = $state<string | null>(null);
  let expandError = $state<string | null>(null);
  let contentVersion = $state(0);
  let loadingBlobPath = $state<string | null>(null);
  let blobError = $state<string | null>(null);
  let unplacedOpen = $state(true);
  let unanchoredOpen = $state(true);
  let viewer = $state<HTMLElement>();
  /** The line the last jump ended on, marked until another file is opened. */
  let jumpedTo = $state<DiffJumpTarget | null>(null);
  let jumpNotice = $state<string | null>(null);

  // Incremental range picker state when commits.length >= 2
  let rangeBaseSha = $state("");
  let rangeHeadSha = $state("");

  const files = $derived(fileList ?? splitUnifiedPatch(patch));
  const filteredFiles = $derived.by(() => {
    const query = fileFilter.trim().toLowerCase();
    if (!query) return files;
    return files.filter(
      (file) =>
        file.path.toLowerCase().includes(query) ||
        (file.oldPath?.toLowerCase().includes(query) ?? false),
    );
  });

  const totals = $derived.by(() => {
    let additions = 0;
    let deletions = 0;
    for (const file of files) {
      additions += file.additions;
      deletions += file.deletions;
    }
    return { additions, deletions };
  });

  const viewedCount = $derived(files.filter((file) => viewedPaths?.has(file.path)).length);
  const fileRail = $derived(buildRemoteFileRail(files));

  const activeFile = $derived.by<UnifiedPatchFile | null>(() => {
    if (files.length === 0) return null;
    if (selectedPath) {
      const found = files.find((file) => file.path === selectedPath);
      if (found) return found;
    }
    return files[0] ?? null;
  });

  const activeFileState = $derived(activeFile ? fileStates[activeFile.path] : undefined);
  const activeLanguage = $derived<SupportedLanguage>(
    activeFile ? detectLanguageFromPath(activeFile.path) : "plaintext",
  );

  /** Moves on when the caches start over, so a read still under way is not kept for the wrong commit. */
  let readEpoch = 0;

  // What was read of a file belongs to one commit: another scope, patch or range starts over.
  $effect(() => {
    void draftScopeKey;
    void patch;
    void activeRange;
    untrack(() => {
      readEpoch += 1;
      modelCache.clear();
      contentCache.clear();
      blobPreviewCache.clear();
      expandedAbove = new Map();
      expandedBelow = new Map();
      expandError = null;
      blobError = null;
      contentVersion += 1;
    });
  });

  // Build or fetch from LRU cache the parsed diff model for the currently selected file.
  const activeModel = $derived.by<RemoteFileDiffModel | null>(() => {
    const file = activeFile;
    if (!file || file.binary || file.hunks.length === 0) return null;
    void contentVersion;
    const aboveKey = file.hunks
      .map((_, i) => expandedAbove.get(`${file.path}:${i}`) ?? 0)
      .join(",");
    const belowKey = file.hunks
      .map((_, i) => expandedBelow.get(`${file.path}:${i}`) ?? 0)
      .join(",");
    const remoteLines = contentCache.get(file.path);
    const cacheKey = `${file.path}|${file.sha ?? ""}|${file.hunks.length}|${file.additions}|${file.deletions}|${remoteLines?.length ?? 0}|${aboveKey}|${belowKey}`;
    const cached = modelCache.get(cacheKey);
    if (cached?.file === file) return cached.model;
    const built = buildRemoteFileDiffModel(file, {
      remoteFileLines: remoteLines,
      expandedAbove,
      expandedBelow,
    });
    modelCache.set(cacheKey, { file, model: built });
    return built;
  });

  const activeBlobPreview = $derived.by<PullRequestFileContent | null>(() => {
    void contentVersion;
    return activeFile ? (blobPreviewCache.get(activeFile.path) ?? null) : null;
  });

  function selectFile(path: string) {
    selectedPath = path;
    scrollTop = 0;
    jumpedTo = null;
    jumpNotice = null;
    expandError = null;
    blobError = null;
    const state = fileStates[path];
    if (state?.missing && !state.loading && !state.error) {
      onLoadFile?.(path);
    }
  }

  // An annotation counts lines at the head, and in a commit range the same number can be other code.
  const annotationsOfPath = $derived(activeRange.mode === "all" ? annotationsByPath(annotations) : new Map<string, CheckRunAnnotation[]>());
  const activeFileAnnotations = $derived((activeFile && annotationsOfPath.get(activeFile.path)) ?? []);

  const partitionedManvi = $derived(
    partitionManviFindings(
      activeRange.mode === "all" ? manviFindings : [],
      manviUnanchoredIds,
      files,
    ),
  );
  const activeFileManviByLine = $derived(
    activeFile ? partitionedManvi.byPathAndLine.get(activeFile.path) : undefined,
  );
  const activeFileHasManviFindings = $derived((activeFileManviByLine?.size ?? 0) > 0);

  function endJump(notice: string | null): void {
    jumpNotice = notice;
    // The link can be far above the diff, and the notice says why nothing moved.
    if (notice) void tick().then(() => viewer?.querySelector('[data-testid="pr-diff-jump-notice"]')?.scrollIntoView({ block: "nearest" }));
    onJumpHandled?.();
  }

  // A jump can wait for its file: for the full diff to replace a range, or for a
  // patch GitHub left out to be read. Each arrival runs this again.
  $effect(() => {
    const target = jumpTarget;
    if (!target || activeRange.mode !== "all" || files.length === 0) return;
    const { path, line } = target;
    if (!files.some((file) => file.path === path)) {
      endJump(`${path} is not among the files listed here.`);
      return;
    }
    const waiting = fileStates[path]?.missing && !fileStates[path]?.error;
    if (activeFile?.path !== path || (waiting && !fileStates[path]?.loading)) {
      untrack(() => {
        fileFilter = "";
        selectFile(path);
      });
    }
    if (activeFile?.path !== path || waiting) return;
    const row = activeModel ? rowOfNewLine(activeModel, line, viewMode) : -1;
    if (row < 0) {
      endJump(`This diff does not show line ${line} of ${path}.`);
      return;
    }
    scrollTop = Math.max(0, row - 3) * ROW_HEIGHT;
    jumpedTo = target;
    endJump(null);
    void tick().then(() => viewer?.querySelector('[data-jump-target="true"]')?.scrollIntoView({ block: "center" }));
  });

  function jumpedToRow(path: string, line: RemoteDiffLine | null | undefined): boolean {
    return jumpedTo?.path === path && line?.type !== "del" && line?.newNo === jumpedTo.line;
  }

  const ANNOTATION_TEXT: Record<AnnotationTone, string> = {
    danger: "bg-danger/20 text-danger",
    warn: "bg-warn/20 text-warn",
    neutral: "bg-surface text-textMuted",
  };

  function stepUnviewed(delta: 1 | -1) {
    const target = stepUnviewedFile(
      fileRail,
      activeFile?.path ?? null,
      false,
      viewedPaths ?? new Set(),
      delta,
    );
    if (target) selectFile(target.path);
  }

  async function expandHunkContext(meta: RemoteHunkMeta, direction: "above" | "below"): Promise<void> {
    if (!onLoadFileContent || !activeFile || expandingHunkKey === meta.key) return;
    expandingHunkKey = meta.key;
    expandError = null;
    const epoch = readEpoch;
    try {
      if (!contentCache.has(meta.filePath)) {
        const fetched = await onLoadFileContent(meta.filePath, activeFile.sha);
        if (epoch !== readEpoch) return;
        if (!fetched) {
          expandError = `Could not load ${meta.filePath} from GitHub for context expansion.`;
          return;
        }
        const context = contextLinesOf(meta.filePath, fetched);
        if ("error" in context) {
          expandError = context.error;
          return;
        }
        contentCache.set(meta.filePath, context.lines);
        contentVersion += 1;
      }
      if (direction === "above") {
        const next = new Map(expandedAbove);
        next.set(meta.key, (next.get(meta.key) ?? 0) + REMOTE_CONTEXT_EXPAND_STEP);
        expandedAbove = next;
      } else {
        const next = new Map(expandedBelow);
        next.set(meta.key, (next.get(meta.key) ?? 0) + REMOTE_CONTEXT_EXPAND_STEP);
        expandedBelow = next;
      }
    } catch (error) {
      if (epoch === readEpoch) expandError = error instanceof Error ? error.message : String(error);
    } finally {
      if (expandingHunkKey === meta.key) expandingHunkKey = null;
    }
  }

  async function loadMissingBlob(file: UnifiedPatchFile): Promise<void> {
    if (!onLoadFileContent || loadingBlobPath === file.path) return;
    loadingBlobPath = file.path;
    blobError = null;
    const epoch = readEpoch;
    try {
      const loaded = await onLoadFileContent(file.path, file.sha);
      if (epoch !== readEpoch) return;
      if (!loaded) {
        blobError = `Could not load blob for ${file.path}.`;
        return;
      }
      blobPreviewCache.set(file.path, loaded);
      const context = contextLinesOf(file.path, loaded);
      if ("lines" in context) contentCache.set(file.path, context.lines);
      contentVersion += 1;
    } catch (error) {
      if (epoch === readEpoch) blobError = error instanceof Error ? error.message : String(error);
    } finally {
      if (loadingBlobPath === file.path) loadingBlobPath = null;
    }
  }

  // Inline review comment composer with composerDraftStore persistence.
  interface DraftAnchor {
    filePath: string;
    startLine: number;
    endLine: number;
    /** The line where the current single- or multi-line selection started. */
    anchorLine: number;
    /** The hunk the lines are in: GitHub refuses a range that leaves it. */
    hunk: number;
    side: ReviewCommentSide;
    snippet: string;
    /** `draftScopeKey` when it was opened: its line number means nothing in another. */
    scopeKey: string | undefined;
  }

  let draftAnchor = $state<DraftAnchor | null>(null);
  let draftNote = $state("");
  let hydratedDraftKey: string | null = null;

  function anchorDraftKey(anchor: DraftAnchor | null): string | null {
    if (!anchor?.scopeKey) return null;
    return diffCommentDraftKey(
      anchor.scopeKey,
      anchor.filePath,
      anchor.side,
      anchor.startLine,
      anchor.endLine,
    );
  }

  const activeDraftKey = $derived(anchorDraftKey(draftAnchor));

  $effect(() => {
    const key = activeDraftKey;
    // Read before the guard: an effect that returns first stops watching the note.
    const note = draftNote;
    if (!key || hydratedDraftKey !== key) return;
    if (note !== "") {
      composerDraftStore.set(key, { kind: "diff-comment", note });
    } else if (composerDraftStore.has(key)) {
      composerDraftStore.delete(key);
    }
  });

  $effect(() => {
    const scope = draftScopeKey;
    untrack(() => {
      if (!draftAnchor || draftAnchor.scopeKey === scope) return;
      hydratedDraftKey = null;
      draftAnchor = null;
      draftNote = "";
    });
  });

  interface DragSelectionState {
    filePath: string;
    anchorLine: number;
    hunk: number;
    side: ReviewCommentSide;
    moved: boolean;
  }

  let dragSelection = $state<DragSelectionState | null>(null);
  let suppressNextClick = false;

  const dragging = $derived(dragSelection !== null);

  /** Reads the note already stored for the lines the selection now rests on. */
  function settleDraftRange(): void {
    const key = anchorDraftKey(draftAnchor);
    if (!key || hydratedDraftKey === key) return;
    hydratedDraftKey = key;
    draftNote = settledDraftNote(draftNote, composerDraftStore.get<DiffCommentDraft>(key)?.note ?? "");
  }

  function endLineDrag(): void {
    if (dragSelection?.moved) {
      settleDraftRange();
      // The click that ends a drag comes right after this event, if at all.
      suppressNextClick = true;
      setTimeout(() => (suppressNextClick = false), 0);
    }
    dragSelection = null;
  }

  $effect(() => {
    if (!dragging) return;
    window.addEventListener("pointerup", endLineDrag);
    window.addEventListener("pointercancel", endLineDrag);
    return () => {
      window.removeEventListener("pointerup", endLineDrag);
      window.removeEventListener("pointercancel", endLineDrag);
    };
  });

  /** Stretches the open comment to `targetLine`. The note typed so far stays. */
  function applyRangeUpdate(
    filePath: string,
    { anchorLine, hunk, side }: Pick<DraftAnchor, "anchorLine" | "hunk" | "side">,
    targetLine: number,
  ): void {
    const { startLine, endLine } = computeLineRange(anchorLine, targetLine);
    const prevKey = anchorDraftKey(draftAnchor);
    const next: DraftAnchor = {
      filePath,
      startLine,
      endLine,
      anchorLine,
      hunk,
      side,
      snippet: annotatedRangeSnippet(activeModel?.lines ?? [], side, startLine, endLine),
      scopeKey: draftScopeKey,
    };
    const nextKey = anchorDraftKey(next);
    hydratedDraftKey = moveDraftNote(composerDraftStore, prevKey, nextKey, hydratedDraftKey);
    draftAnchor = next;
  }

  /**
   * The side and line GitHub gives a row: a context line is known by its number
   * in the new file. Null for a row it takes no comment on, as a revealed one.
   */
  function rowAnchor(
    line: RemoteDiffLine | null | undefined,
  ): { line: number; hunk: number; side: ReviewCommentSide } | null {
    if (!line || (line.type !== "add" && line.type !== "del" && line.type !== "ctx")) return null;
    const side: ReviewCommentSide = line.type === "del" ? "old" : line.type === "add" ? "new" : "ctx";
    const number = annotatedLineNumber(line, side);
    return number > 0 ? { line: number, hunk: line.hunk ?? 0, side } : null;
  }

  async function openDraftAnchor(filePath: string, line: AnnotatedDiffLine, extendRange: boolean): Promise<void> {
    const at = rowAnchor(line);
    if (!at) return;
    if (extendRange && draftAnchor && draftAnchor.filePath === filePath) {
      // GitHub refuses a review with a range across hunks, so the range stays as it was.
      if (at.hunk !== draftAnchor.hunk) return;
      if (isCompatibleDiffSide(draftAnchor.side, at.side)) {
        applyRangeUpdate(filePath, draftAnchor, at.line);
        settleDraftRange();
        return;
      }
    }
    const next: DraftAnchor = {
      filePath,
      startLine: at.line,
      endLine: at.line,
      anchorLine: at.line,
      hunk: at.hunk,
      side: at.side,
      snippet: line.content,
      scopeKey: draftScopeKey,
    };
    if (
      draftAnchor?.filePath === filePath &&
      draftAnchor.side === at.side &&
      draftAnchor.startLine === at.line &&
      draftAnchor.endLine === at.line
    ) {
      return;
    }
    if (draftAnchor && draftNote.trim().length > 0) {
      const ok = await confirmDiscardDraft({
        dirty: true,
        title: "Switch review comment?",
        message: "Discard your unsaved comment on the current line to comment on another line?",
        confirmLabel: "Discard and switch",
      });
      if (!ok || next.scopeKey !== draftScopeKey) return;
      const prevKey = anchorDraftKey(draftAnchor);
      if (prevKey) composerDraftStore.delete(prevKey);
    }
    const nextKey = anchorDraftKey(next);
    hydratedDraftKey = nextKey;
    draftAnchor = next;
    draftNote = nextKey ? (composerDraftStore.get<DiffCommentDraft>(nextKey)?.note ?? "") : "";
  }

  function clickLine(event: MouseEvent, filePath: string, line: AnnotatedDiffLine): void {
    if (suppressNextClick) {
      suppressNextClick = false;
      return;
    }
    void openDraftAnchor(filePath, line, event.shiftKey);
  }

  function startLineDrag(event: PointerEvent, filePath: string, line: AnnotatedDiffLine): void {
    const at = rowAnchor(line);
    if (event.button !== 0 || event.shiftKey || !onAddComment || !at) return;
    dragSelection = { filePath, anchorLine: at.line, hunk: at.hunk, side: at.side, moved: false };
  }

  function extendLineDrag(filePath: string, line: AnnotatedDiffLine | null | undefined): void {
    if (!dragSelection || dragSelection.filePath !== filePath) return;
    const at = rowAnchor(line);
    if (!at || at.hunk !== dragSelection.hunk || !isCompatibleDiffSide(dragSelection.side, at.side)) return;
    if (!dragSelection.moved) {
      if (at.line === dragSelection.anchorLine) return;
      // A drag must not take over a note written for other lines; a click asks first.
      const same =
        draftAnchor?.filePath === filePath &&
        draftAnchor.anchorLine === dragSelection.anchorLine &&
        isCompatibleDiffSide(draftAnchor.side, dragSelection.side);
      if (draftAnchor && !same && draftNote.trim().length > 0) return;
      if (!same) draftNote = "";
      dragSelection.moved = true;
    }
    applyRangeUpdate(filePath, dragSelection, at.line);
  }

  function lineInDraftRange(filePath: string, line: AnnotatedDiffLine | null | undefined): boolean {
    const at = rowAnchor(line);
    if (!onAddComment || !at || !draftAnchor || draftAnchor.filePath !== filePath) return false;
    if (!isCompatibleDiffSide(draftAnchor.side, at.side)) return false;
    return at.line >= draftAnchor.startLine && at.line <= draftAnchor.endLine;
  }

  async function closeDraftAnchor(): Promise<void> {
    const ok = await confirmDiscardDraft({
      dirty: draftNote.trim().length > 0,
      title: "Discard review comment?",
      message: "Your unsaved review comment will be discarded.",
      confirmLabel: "Discard comment",
    });
    if (!ok) return;
    if (activeDraftKey) composerDraftStore.delete(activeDraftKey);
    hydratedDraftKey = null;
    draftAnchor = null;
    draftNote = "";
  }

  function submitDraftComment() {
    if (!draftAnchor || !onAddComment || !draftNote.trim()) return;
    const key = activeDraftKey;
    onAddComment({
      filePath: draftAnchor.filePath,
      startLine: draftAnchor.startLine,
      endLine: draftAnchor.endLine,
      side: draftAnchor.side,
      snippet: draftAnchor.snippet,
      note: draftNote.trim(),
    });
    if (key) composerDraftStore.delete(key);
    hydratedDraftKey = null;
    draftAnchor = null;
    draftNote = "";
  }

  function fileCommentCount(path: string): number {
    return comments.filter((c) => c.filePath === path).length;
  }

  function fileThreadCounts(path: string): { total: number; unresolved: number } | null {
    const matching = reviewThreads.filter((t) => t.path === path && !t.is_outdated);
    if (matching.length === 0) return null;
    return {
      total: matching.length,
      unresolved: matching.filter((t) => !t.is_resolved).length,
    };
  }

  const activeFileComments = $derived(
    activeFile ? comments.filter((c) => c.filePath === activeFile.path) : [],
  );

  const activeFileThreads = $derived(
    activeFile ? reviewThreads.filter((t) => t.path === activeFile.path && !t.is_outdated) : [],
  );

  const unplacedThreads = $derived.by(() => {
    const knownPaths = new Set(files.map((f) => f.path));
    return reviewThreads.filter((t) => t.is_outdated || !knownPaths.has(t.path));
  });

  function lineHasComments(filePath: string, lineNo: number | undefined, side: ReviewCommentSide): boolean {
    // In a commit range the same number can be other code.
    if (!lineNo || activeRange.mode !== "all") return false;
    return comments.some(
      (c) => c.filePath === filePath && isCompatibleDiffSide(c.side, side) && lineNo >= c.startLine && lineNo <= c.endLine,
    );
  }

  function codeText(line: AnnotatedDiffLine): string {
    if (line.type === "add" || line.type === "del" || line.type === "ctx") {
      return line.content.slice(1);
    }
    return line.content;
  }

  function lineSpans(language: SupportedLanguage, line: AnnotatedDiffLine): DiffSpan[] {
    const text = codeText(line);
    return composeLineSpans(
      text,
      language,
      line.segments,
      line.type === "del" ? "Removed" : "Added",
      [],
      { syntax: line.type !== "meta" && line.type !== "hdr" && syntaxOn },
    );
  }

  function formatByteCount(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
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

  function handleCommitSelect(value: string) {
    if (!onSelectRange) return;
    if (value === "all") {
      onSelectRange({ mode: "all" });
      return;
    }
    const commit = commits.find((c) => c.sha === value);
    if (!commit) return;
    const parent = commit.parents[0];
    onSelectRange({
      mode: "commit",
      baseSha: parent,
      headSha: commit.sha,
      label: `${commit.short_sha} ${commit.message_subject}`,
    });
  }

  function applyCustomRange() {
    if (!onSelectRange || !rangeBaseSha || !rangeHeadSha || rangeBaseSha === rangeHeadSha) return;
    const baseShort = rangeBaseSha.slice(0, 7);
    const headShort = rangeHeadSha.slice(0, 7);
    onSelectRange({
      mode: "range",
      baseSha: rangeBaseSha,
      headSha: rangeHeadSha,
      label: `${baseShort}...${headShort}`,
    });
  }
</script>

{#snippet renderSpans(line: AnnotatedDiffLine)}
  {#each lineSpans(activeLanguage, line) as span, spanIdx (spanIdx)}{#if span.token === "text"}{span.text}{:else}<span class={tokenClass(span.token)}>{span.text}</span>{/if}{/each}
{/snippet}

{#snippet annotationMark(line: RemoteDiffLine)}
  {@const here = annotationsOnRow(activeFileAnnotations, line)}
  {#if here.length > 0}
    <span
      class="ml-2 inline-block rounded px-1 text-micro font-sans {ANNOTATION_TEXT[worstAnnotationTone(here)]}"
      title={here.map((annotation) => annotation.title || annotation.message).join("\n")}
      data-testid="pr-diff-line-annotation"
    >{here.length === 1 ? here[0].annotation_level || "notice" : `${here.length} annotations`}</span>
  {/if}
{/snippet}

{#snippet manviFindingCard(finding: ManviReviewFinding)}
  {@const conf = confidenceLabel(finding.confidence)}
  <article
    class="my-2 mx-3 rounded-lg border border-accent/35 bg-surface p-2.5 font-sans space-y-1.5 whitespace-normal"
    data-testid="pr-diff-manvi-finding"
  >
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="flex flex-wrap items-center gap-1.5">
        <span class="gp-chip" data-tone={severityTone(finding.severity)}>{SEVERITY_LABELS[finding.severity]}</span>
        {#if finding.persona}
          <span class="gp-chip" data-tone="neutral">{finding.persona}</span>
        {/if}
        {#if conf}
          <span class="gp-chip" data-tone="accent" data-testid="manvi-finding-confidence">{conf}</span>
        {/if}
      </div>
      <span class="text-micro text-textMuted font-mono">
        Manvi AI{finding.line !== null ? ` · Line ${finding.line}` : ""}
      </span>
    </div>
    <h4 class="text-meta font-semibold text-textPrimary break-words">{finding.summary}</h4>
    {#if finding.note}
      <p class="text-meta text-textMuted whitespace-pre-wrap break-words">{finding.note}</p>
    {/if}
    {#if finding.quote}
      <pre class="max-h-36 overflow-auto rounded border border-edge bg-background px-2 py-1 font-mono text-micro text-textPrimary whitespace-pre-wrap break-words">{finding.quote}</pre>
    {/if}
    {#if onPostManviFinding || onSendManviFinding || onDismissManviFinding}
      <div class="flex flex-wrap items-center gap-1.5 pt-1">
        {#if onPostManviFinding && finding.path}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-variant="primary"
            data-testid="pr-diff-manvi-post-review"
            onclick={() => onPostManviFinding?.(finding)}
          >Post to GitHub review</button>
        {/if}
        {#if onSendManviFinding}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="pr-diff-manvi-send-agent"
            onclick={() => onSendManviFinding?.(finding)}
          >Send to agent</button>
        {/if}
        {#if onDismissManviFinding}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-variant="ghost"
            data-testid="pr-diff-manvi-dismiss"
            onclick={() => onDismissManviFinding?.(finding.id)}
          >Dismiss</button>
        {/if}
      </div>
    {/if}
  </article>
{/snippet}

{#snippet hunkExpandBar(meta: RemoteHunkMeta, label: string, onlyBelow: boolean)}
  <div
    class="flex items-center justify-between gap-2 bg-accent/5 px-2.5 text-micro font-mono text-textMuted select-none"
    style:height="{ROW_HEIGHT}px"
    data-testid="pr-diff-hunk-header"
  >
    <span class="truncate">{label || "Expand remaining lines"}</span>
    {#if onLoadFileContent}
      <span class="flex items-center gap-1 shrink-0">
        {#if !onlyBelow && meta.canExpandAbove}
          <button
            type="button"
            class="inline-flex items-center gap-0.5 rounded px-1.5 text-micro text-accent hover:bg-accent/15 disabled:opacity-50"
            data-testid="pr-diff-expand-above"
            disabled={expandingHunkKey === meta.key}
            onclick={() => void expandHunkContext(meta, "above")}
          >
            <UnfoldVertical size={10} />
            Expand above
          </button>
        {/if}
        {#if meta.canExpandBelow}
          <button
            type="button"
            class="inline-flex items-center gap-0.5 rounded px-1.5 text-micro text-accent hover:bg-accent/15 disabled:opacity-50"
            data-testid="pr-diff-expand-below"
            disabled={expandingHunkKey === meta.key}
            onclick={() => void expandHunkContext(meta, "below")}
          >
            <UnfoldVertical size={10} />
            Expand below
          </button>
        {/if}
      </span>
    {/if}
  </div>
{/snippet}

<div class="space-y-2 text-meta" data-testid="pr-diff-viewer" bind:this={viewer}>
  {#if truncated}
    <div class="flex flex-wrap items-center gap-2 rounded border border-warn/35 bg-warn/10 px-2.5 py-1.5 text-micro text-textPrimary">
      <span>
        {#if totalBytes && totalBytes > 0}
          Diff preview truncated (total size {formatByteCount(totalBytes)}).
        {:else}
          {activeRange.mode === "all" ? "Diff output exceeded the inline preview cap and was truncated." : "GitHub lists only the first files of this range."}
        {/if}
      </span>
    </div>
  {/if}

  {#if unplacedThreads.length > 0}
    <div class="overflow-hidden rounded border border-border bg-background" data-testid="pr-diff-unplaced-threads">
      <button
        type="button"
        class="flex w-full items-center gap-1.5 px-2.5 py-1.5 text-left text-micro text-textPrimary transition-colors hover:bg-background/80"
        aria-expanded={unplacedOpen}
        onclick={() => (unplacedOpen = !unplacedOpen)}
      >
        {#if unplacedOpen}
          <ChevronDown size={13} class="shrink-0 text-textMuted" />
        {:else}
          <ChevronRight size={13} class="shrink-0 text-textMuted" />
        {/if}
        <span>
          {unplacedThreads.length} outdated or other-file review {unplacedThreads.length === 1 ? "thread" : "threads"}
        </span>
      </button>
      {#if unplacedOpen}
        {#each unplacedThreads as thread (thread.id)}
          <ReviewThreadCard
            {thread}
            showLocation
            busy={threadsBusy}
            draftKey={threadDraftKey?.(thread.id)}
            onReply={onReplyThread}
            onResolve={onResolveThread}
            {onApplySuggestion}
            onSend={onSendThread}
            sending={sendingThread}
            repoPath={threadsRepoPath}
          />
        {/each}
      {/if}
    </div>
  {/if}

  {#if partitionedManvi.unanchored.length > 0}
    <div class="overflow-hidden rounded border border-border bg-background" data-testid="pr-diff-unanchored-findings">
      <button
        type="button"
        class="flex w-full items-center justify-between gap-2 px-2.5 py-1.5 text-left text-micro text-textPrimary transition-colors hover:bg-surface/60"
        aria-expanded={unanchoredOpen}
        onclick={() => (unanchoredOpen = !unanchoredOpen)}
      >
        <span class="flex items-center gap-1.5 min-w-0">
          {#if unanchoredOpen}
            <ChevronDown size={13} class="shrink-0 text-textMuted" />
          {:else}
            <ChevronRight size={13} class="shrink-0 text-textMuted" />
          {/if}
          <span class="font-medium">Unanchored findings ({partitionedManvi.unanchored.length})</span>
          <span class="text-textMuted truncate">Findings spanning multiple files or deleted hunks</span>
        </span>
        <span class="text-textMuted shrink-0">{unanchoredOpen ? "Click to collapse" : "Click to expand"}</span>
      </button>
      {#if unanchoredOpen}
        <div class="p-2 space-y-1.5">
          {#each partitionedManvi.unanchored as finding (finding.id)}
            {@const conf = confidenceLabel(finding.confidence)}
            {@const place = findingPlace(finding)}
            <article class="rounded-lg border border-edge bg-surface/60 px-2.5 py-2 space-y-1" data-testid="pr-diff-unanchored-item">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <div class="flex flex-wrap items-center gap-1.5 min-w-0">
                  <span class="gp-chip" data-tone={severityTone(finding.severity)}>{SEVERITY_LABELS[finding.severity]}</span>
                  {#if finding.persona}
                    <span class="gp-chip" data-tone="neutral">{finding.persona}</span>
                  {/if}
                  {#if conf}
                    <span class="gp-chip" data-tone="accent" data-testid="manvi-finding-confidence">{conf}</span>
                  {/if}
                  <span class="text-meta font-medium text-textPrimary break-words">{finding.summary}</span>
                </div>
                <div class="flex flex-wrap items-center gap-1 shrink-0">
                  {#if onJumpToManviFinding && place}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-testid="pr-diff-unanchored-jump"
                      onclick={() => onJumpToManviFinding?.(place.path, place.line)}
                    >Jump to line</button>
                  {/if}
                  <!-- No comment from here: GitHub refuses a whole review over one line its diff does not show. -->
                  {#if onSendManviFinding}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      onclick={() => onSendManviFinding?.(finding)}
                    >Send to agent</button>
                  {/if}
                  {#if onDismissManviFinding}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-variant="ghost"
                      onclick={() => onDismissManviFinding?.(finding.id)}
                    >Dismiss</button>
                  {/if}
                </div>
              </div>
              {#if finding.path}
                <div class="font-mono text-micro text-textMuted break-all">
                  {finding.path}{finding.line === null ? "" : `:${finding.line}`}
                </div>
              {/if}
              {#if finding.note}
                <p class="text-micro text-textMuted whitespace-pre-wrap break-words">{finding.note}</p>
              {/if}
              {#if finding.quote}
                <pre class="max-h-32 overflow-auto rounded border border-edge bg-background px-2 py-1 font-mono text-micro text-textPrimary whitespace-pre-wrap break-words">{finding.quote}</pre>
              {/if}
            </article>
          {/each}
        </div>
      {/if}
    </div>
  {/if}

  <!-- Shared review toolbar: commit/range filter, unified/split, syntax, wrap, unviewed stepper -->
  <div class="flex flex-wrap items-center justify-between gap-2 rounded border border-border bg-surface/60 px-2.5 py-1.5 text-micro">
    <div class="flex flex-wrap items-center gap-2 font-mono text-textMuted">
      <span data-testid="pr-diff-totals">
        {files.length} {files.length === 1 ? "file" : "files"} ·
        <span class="text-ok">+{totals.additions}</span>
        <span class="mx-0.5">/</span>
        <span class="text-danger">−{totals.deletions}</span>
      </span>
      {#if onToggleViewed}
        <span data-testid="pr-diff-viewed-count">{viewedCount}/{files.length} viewed</span>
      {/if}
    </div>

    <div class="flex flex-wrap items-center gap-1.5">
      {#if commits.length > 0 && onSelectRange}
        <label class="inline-flex items-center gap-1 text-textMuted">
          <GitCommitHorizontal size={12} class="shrink-0" />
          <select
            class="gp-select text-micro! py-0.5!"
            aria-label="Filter pull request by commit"
            data-testid="pr-diff-commit-filter"
            disabled={rangeLoading}
            value={activeRange.mode === "commit" && activeRange.headSha ? activeRange.headSha : "all"}
            onchange={(e) => handleCommitSelect((e.currentTarget as HTMLSelectElement).value)}
          >
            <option value="all">All commits ({commits.length}{commitsTruncated ? "+" : ""})</option>
            {#each commits as commit (commit.sha)}
              <option value={commit.sha}>
                {commit.short_sha} · {commit.message_subject || "(no message)"}
              </option>
            {/each}
          </select>
        </label>
        {#if commits.length >= 2}
          <div class="inline-flex items-center gap-1" data-testid="pr-diff-range-picker">
            <select
              class="gp-select text-micro! py-0.5! w-24"
              aria-label="Incremental compare base commit"
              disabled={rangeLoading}
              bind:value={rangeBaseSha}
            >
              <option value="">From…</option>
              {#each commits as commit (commit.sha)}
                <option value={commit.sha}>{commit.short_sha}</option>
              {/each}
            </select>
            <span class="text-textMuted">→</span>
            <select
              class="gp-select text-micro! py-0.5! w-24"
              aria-label="Incremental compare head commit"
              disabled={rangeLoading}
              bind:value={rangeHeadSha}
            >
              <option value="">To…</option>
              {#each commits as commit (commit.sha)}
                <option value={commit.sha}>{commit.short_sha}</option>
              {/each}
            </select>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={rangeLoading || !rangeBaseSha || !rangeHeadSha || rangeBaseSha === rangeHeadSha}
              onclick={applyCustomRange}
            >
              Compare
            </button>
          </div>
        {/if}
      {/if}

      <div class="gp-segmented inline-flex p-0.5!" role="group" aria-label="Diff layout">
        <button
          type="button"
          class="gp-seg-btn px-2! text-micro inline-flex items-center gap-1"
          aria-pressed={viewMode === "unified"}
          data-active={viewMode === "unified" ? "true" : "false"}
          data-testid="pr-diff-mode-unified"
          onclick={() => (viewMode = "unified")}
        >
          <Rows2 size={11} />
          Unified
        </button>
        <button
          type="button"
          class="gp-seg-btn px-2! text-micro inline-flex items-center gap-1"
          aria-pressed={viewMode === "split"}
          data-active={viewMode === "split" ? "true" : "false"}
          data-testid="pr-diff-mode-split"
          onclick={() => (viewMode = "split")}
        >
          <Columns2 size={11} />
          Split
        </button>
      </div>

      <button
        type="button"
        class="gp-btn inline-flex items-center gap-1"
        data-size="sm"
        data-variant={syntaxOn ? "primary" : undefined}
        aria-pressed={syntaxOn}
        data-testid="pr-diff-toggle-syntax"
        title="Toggle syntax highlighting"
        onclick={() => (syntaxOverride = !syntaxOn)}
      >
        <Sparkles size={11} />
        Syntax
      </button>

      <button
        type="button"
        class="gp-btn inline-flex items-center gap-1"
        data-size="sm"
        data-variant={wordWrap ? "primary" : undefined}
        aria-pressed={wordWrap}
        data-testid="pr-diff-toggle-wrap"
        title="Toggle word wrap"
        onclick={() => (wordWrap = !wordWrap)}
      >
        <WrapText size={11} />
        Wrap
      </button>

      {#if onToggleViewed && files.length > 1}
        <button
          type="button"
          class="gp-btn inline-flex items-center gap-0.5"
          data-size="sm"
          data-testid="pr-diff-prev-unviewed"
          title="Previous unviewed file"
          onclick={() => stepUnviewed(-1)}
        >
          <ChevronLeft size={12} />
          Prev unviewed
        </button>
        <button
          type="button"
          class="gp-btn inline-flex items-center gap-0.5"
          data-size="sm"
          data-testid="pr-diff-next-unviewed"
          title="Next unviewed file"
          onclick={() => stepUnviewed(1)}
        >
          Next unviewed
          <ChevronRight size={12} />
        </button>
      {/if}
    </div>
  </div>

  {#if activeRange.mode !== "all"}
    <div class="flex items-center justify-between gap-2 rounded border border-accent/35 bg-accent/10 px-2.5 py-1 text-micro text-textPrimary" data-testid="pr-diff-active-range">
      <span>Showing range: <span class="font-mono">{activeRange.label ?? `${activeRange.baseSha?.slice(0, 7)}...${activeRange.headSha?.slice(0, 7)}`}</span></span>
      {#if onSelectRange}
        <button type="button" class="gp-btn" data-size="sm" onclick={() => onSelectRange?.({ mode: "all" })}>
          Show full PR
        </button>
      {/if}
    </div>
  {/if}

  {#if files.length === 0}
    <div class="flex items-center gap-2 rounded border border-border px-3 py-3 text-textMuted">
      <FileDiff size={14} />
      <span>{emptyMessage}</span>
    </div>
  {:else}
    <div class="flex flex-col gap-2 lg:flex-row">
      <!-- File rail -->
      <aside class="flex flex-col rounded border border-border bg-background overflow-hidden lg:w-56 shrink-0" style="max-height: 600px;" data-testid="pr-diff-file-rail">
        <div class="flex items-center gap-1.5 bg-surface/50 px-2 py-1.5">
          <Filter size={11} class="shrink-0 text-textMuted" />
          <input
            bind:value={fileFilter}
            type="text"
            placeholder="Filter files…"
            aria-label="Filter changed files"
            class="flex-1 min-w-0 bg-transparent text-micro text-textPrimary outline-none placeholder:text-textMuted"
          />
        </div>
        <div class="overflow-y-auto flex flex-col">
          {#each filteredFiles as file (file.path)}
            {@const isSelected = activeFile?.path === file.path}
            {@const isViewed = viewedPaths?.has(file.path) ?? false}
            {@const isChanged = changedSinceViewed?.has(file.path) ?? false}
            {@const tCounts = fileThreadCounts(file.path)}
            {@const cCount = fileCommentCount(file.path)}
            {@const fileAnnotations = annotationsOfPath.get(file.path) ?? []}
            {@const fileManvi = partitionedManvi.byPath.get(file.path) ?? []}
            <div
              class="flex items-center gap-1.5 px-2 py-1.5 text-micro transition-colors {isSelected
                ? 'bg-accent/15 text-textPrimary'
                : 'hover:bg-surface/60 text-textMuted'}"
              data-testid="pr-diff-rail-item"
              data-selected={isSelected ? "true" : "false"}
            >
              {#if onToggleViewed}
                <Checkbox
                  ariaLabel="Viewed: {file.path}"
                  testId="pr-diff-file-viewed"
                  checked={isViewed}
                  onchange={(next) => onToggleViewed?.(file.path, next, file.sha)}
                />
              {/if}
              <button
                type="button"
                class="min-w-0 flex-1 text-left"
                onclick={() => selectFile(file.path)}
              >
                <div class="truncate font-mono {isViewed ? 'line-through opacity-70' : 'text-textPrimary'}">
                  {file.path}
                </div>
                <div class="mt-0.5 flex flex-wrap items-center gap-1.5 font-mono text-micro">
                  {#if !file.binary}
                    <span class="text-ok">+{file.additions}</span>
                    <span class="text-danger">−{file.deletions}</span>
                  {:else}
                    <span>binary</span>
                  {/if}
                  {#if isChanged}
                    <span class="gp-chip" data-tone="warn" data-testid="pr-diff-file-changed-since">changed</span>
                  {/if}
                  {#if tCounts}
                    <span class="gp-chip" data-tone={tCounts.unresolved > 0 ? "warn" : "ok"}>{tCounts.total}t</span>
                  {/if}
                  {#if cCount > 0}
                    <span class="gp-chip" data-tone="accent">{cCount}n</span>
                  {/if}
                  {#if fileAnnotations.length > 0}
                    <span
                      class="gp-chip"
                      data-tone={worstAnnotationTone(fileAnnotations)}
                      title="{fileAnnotations.length} check {fileAnnotations.length === 1 ? 'annotation' : 'annotations'}"
                      data-testid="pr-diff-file-annotation-count"
                    >{fileAnnotations.length}a</span>
                  {/if}
                  {#if fileManvi.length > 0}
                    <span
                      class="gp-chip"
                      data-tone={worstFindingTone(fileManvi)}
                      title="{fileManvi.length} Manvi {fileManvi.length === 1 ? 'finding' : 'findings'}"
                      data-testid="pr-diff-file-manvi-count"
                    >{fileManvi.length}</span>
                  {/if}
                </div>
              </button>
            </div>
          {/each}
        </div>
      </aside>

      <!-- Active file diff viewport -->
      <section class="min-w-0 flex-1 rounded border border-border bg-background overflow-hidden flex flex-col">
        {#if activeFile}
          <div class="flex flex-wrap items-center justify-between gap-2 bg-surface/50 px-3 py-1.5 text-micro">
            <div class="min-w-0 flex items-center gap-1.5 font-mono text-textPrimary">
              <FileCode size={13} class="shrink-0 text-textMuted" />
              <span class="truncate" data-testid="pr-diff-active-path">
                {#if activeFile.oldPath && activeFile.status === "renamed"}
                  {activeFile.oldPath} → {activeFile.path}
                {:else}
                  {activeFile.path}
                {/if}
              </span>
              {#if activeFile.status !== "modified"}
                <span class="gp-chip" data-tone={statusTone(activeFile.status)}>{activeFile.status}</span>
              {/if}
              {#if activeFile.sha}
                <span class="text-textMuted text-micro" title="Blob SHA">{activeFile.sha.slice(0, 7)}</span>
              {/if}
            </div>
            <div class="flex items-center gap-2 shrink-0">
              {#if !activeFile.binary}
                <span class="font-mono text-ok">+{activeFile.additions}</span>
                <span class="font-mono text-danger">−{activeFile.deletions}</span>
              {/if}
              {#if onToggleViewed}
                <Checkbox
                  label="Viewed"
                  ariaLabel="Mark {activeFile.path} viewed"
                  testId="pr-diff-active-viewed"
                  checked={viewedPaths?.has(activeFile.path) ?? false}
                  onchange={(next) => onToggleViewed?.(activeFile.path, next, activeFile.sha)}
                />
              {/if}
            </div>
          </div>

          {#if expandError}
            <div class="gp-notice m-2" data-tone="danger" role="alert">{expandError}</div>
          {/if}

          {#if jumpNotice}
            <div class="gp-notice m-2" data-tone="unknown" role="status" data-testid="pr-diff-jump-notice">{jumpNotice}</div>
          {/if}

          {#if activeFileState?.truncated}
            <div class="px-3 py-1.5 text-micro text-warn bg-warn/10" data-testid="pr-diff-file-truncated">
              This file's diff was cut{activeFileState.totalBytes ? ` (total size ${formatByteCount(activeFileState.totalBytes)})` : ""}.
            </div>
          {/if}

          {#if activeFileState?.missing}
            <div class="p-3 space-y-2 text-micro text-textMuted" data-testid="pr-diff-file-missing">
              <div class="flex flex-wrap items-center justify-between gap-2">
                <span>
                  {#if activeFileState.error}
                    <span class="text-danger" role="alert">{activeFileState.error}</span>
                  {:else if activeFileState.loading}
                    Loading diff for {activeFile.path}…
                  {:else}
                    GitHub omitted the inline patch for {activeFile.path} (+{activeFile.additions} / −{activeFile.deletions}).
                  {/if}
                </span>
                <div class="flex items-center gap-1.5 shrink-0">
                  {#if onLoadFile && !activeFileState.loading}
                    <button type="button" class="gp-btn" data-size="sm" onclick={() => onLoadFile?.(activeFile.path)}>
                      {activeFileState.error ? "Try again" : "Load diff"}
                    </button>
                  {/if}
                  {#if onLoadFileContent}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-testid="pr-diff-load-blob"
                      disabled={loadingBlobPath === activeFile.path}
                      onclick={() => void loadMissingBlob(activeFile)}
                    >
                      {loadingBlobPath === activeFile.path ? "Loading blob…" : "Load head content"}
                    </button>
                  {/if}
                </div>
              </div>
              {#if blobError}
                <div class="text-danger" role="alert">{blobError}</div>
              {/if}
              {#if activeBlobPreview}
                {#if activeBlobPreview.is_binary}
                  <div class="rounded border border-border p-2 font-mono">
                    Binary file ({formatByteCount(activeBlobPreview.size)}).
                  </div>
                {:else}
                  {#if activeBlobPreview.truncated}
                    <div class="text-warn" data-testid="pr-diff-blob-cut">Cut at 2 MB: the rest of the file is not shown.</div>
                  {/if}
                  <pre class="max-h-96 overflow-auto rounded border border-border bg-surface/40 p-2 font-mono text-micro text-textPrimary">{activeBlobPreview.content}</pre>
                {/if}
              {/if}
            </div>
          {:else if activeFile.binary}
            <div class="p-3 text-micro font-mono text-textMuted">Binary file differs.</div>
          {:else if !activeModel || activeModel.lines.length === 0}
            <div class="p-3 text-micro font-mono text-textMuted">No line hunks (mode/rename change only).</div>
          {:else if viewMode === "unified"}
            <div class="font-mono text-micro leading-5" style="height: 520px;" data-testid="pr-diff-unified-viewport">
              <VirtualList
                items={activeModel.lines}
                rowHeight={ROW_HEIGHT}
                virtualize={!wordWrap && !activeFileHasManviFindings}
                contentWidth={!wordWrap && !activeFileHasManviFindings}
                overscan={16}
                bind:scrollTop
                class="h-full"
              >
                {#snippet row(item, index)}
                  {#if item}
                    {@const headerMeta = activeModel.hunkByHeaderIndex.get(index)}
                    {@const trailingMeta = activeModel.trailingExpandByRowIndex.get(index)}
                    {#if headerMeta}
                      {@render hunkExpandBar(headerMeta, item.content, false)}
                    {:else if trailingMeta}
                      {@render hunkExpandBar(trailingMeta, "", true)}
                    {:else}
                      {@const side = item.type === "del" ? "old" : item.type === "add" ? "new" : "ctx"}
                      {@const lineNum = side === "old" ? (item.oldNo ?? 0) : (item.newNo ?? item.oldNo ?? 0)}
                      {@const selected = lineInDraftRange(activeFile.path, item)}
                      {@const jumped = jumpedToRow(activeFile.path, item)}
                      <div
                        role="presentation"
                        class="group flex items-stretch {wordWrap ? 'whitespace-pre-wrap break-all' : 'whitespace-pre'} {selected
                          ? 'bg-accent/15 text-textPrimary'
                          : jumped
                          ? 'bg-warn/25 text-textPrimary'
                          : item.type === 'add'
                          ? 'bg-ok/10 text-textPrimary'
                          : item.type === 'del'
                            ? 'bg-danger/10 text-textPrimary'
                            : item.type === 'meta'
                              ? 'text-textMuted italic'
                              : 'text-textMuted'}"
                        style:min-height="{ROW_HEIGHT}px"
                        data-testid="pr-diff-row"
                        data-line-new={item.newNo ?? undefined}
                        data-line-old={item.oldNo ?? undefined}
                        data-selected-range={selected ? "true" : undefined}
                        data-jump-target={jumped ? "true" : undefined}
                        onpointerenter={() => extendLineDrag(activeFile.path, item)}
                      >
                        {#if onAddComment && rowAnchor(item)}
                          <button
                            type="button"
                            class="w-5 shrink-0 flex items-center justify-center opacity-0 group-hover:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15"
                            aria-label={`Comment on ${activeFile.path}:${lineNum}`}
                            data-testid="pr-diff-line-comment-btn"
                            title={`Add review comment at ${activeFile.path}:${lineNum} (Shift-click or drag to select multiple lines)`}
                            onpointerdown={(e) => startLineDrag(e, activeFile.path, item)}
                            onclick={(e) => clickLine(e, activeFile.path, item)}
                          >
                            <MessageSquarePlus size={11} />
                          </button>
                        {:else if onAddComment}
                          <span class="w-5 shrink-0"></span>
                        {/if}
                        <span class="w-10 shrink-0 px-1.5 text-right select-none opacity-60">{item.oldNo ?? ""}</span>
                        <span class="w-10 shrink-0 pr-2 pl-1.5 text-right select-none opacity-60">{item.newNo ?? ""}</span>
                        <span class="w-5 shrink-0 text-center select-none">{item.type === "add" ? "+" : item.type === "del" ? "-" : item.type === "meta" ? "\\" : " "}</span>
                        <span class="px-1.5 flex-1">
                          {@render renderSpans(item)}
                          {#if lineHasComments(activeFile.path, lineNum, side)}
                            <span class="ml-2 inline-block rounded bg-accent/20 px-1 text-micro font-sans text-accent">commented</span>
                          {/if}
                          {@render annotationMark(item)}
                        </span>
                      </div>
                      {#if item.type !== "del" && item.newNo && activeFileManviByLine?.has(item.newNo)}
                        {#each activeFileManviByLine.get(item.newNo) ?? [] as finding (finding.id)}
                          {@render manviFindingCard(finding)}
                        {/each}
                      {/if}
                    {/if}
                  {/if}
                {/snippet}
              </VirtualList>
            </div>
          {:else}
            <div class="font-mono text-micro leading-5" style="height: 520px;" data-testid="pr-diff-split-viewport">
              <VirtualList
                items={activeModel.split.rows}
                rowHeight={ROW_HEIGHT}
                virtualize={!wordWrap && !activeFileHasManviFindings}
                contentWidth={false}
                overscan={16}
                bind:scrollTop
                class="h-full"
              >
                {#snippet row(splitRow)}
                  {#if splitRow}
                    {#if splitRow.kind === "span"}
                      {@const headerMeta = activeModel.hunkByHeaderIndex.get(splitRow.index)}
                      {@const trailingMeta = activeModel.trailingExpandByRowIndex.get(splitRow.index)}
                      {#if headerMeta}
                        {@render hunkExpandBar(headerMeta, splitRow.line.content, false)}
                      {:else if trailingMeta}
                        {@render hunkExpandBar(trailingMeta, "", true)}
                      {:else}
                        <div class="bg-surface/40 px-2.5 text-textMuted italic" style:min-height="{ROW_HEIGHT}px">
                          {splitRow.line.content}
                        </div>
                      {/if}
                    {:else}
                      <div
                        class="grid grid-cols-2"
                        style:min-height="{ROW_HEIGHT}px"
                        data-testid="pr-diff-split-row"
                        data-line-old={splitRow.left?.oldNo ?? undefined}
                        data-line-new={splitRow.right?.newNo ?? undefined}
                      >
                        <!-- Left (old) column -->
                        <div
                          role="presentation"
                          data-selected-range={lineInDraftRange(activeFile.path, splitRow.left) ? "true" : undefined}
                          onpointerenter={() => extendLineDrag(activeFile.path, splitRow.left)}
                          class="group flex items-stretch min-w-0 {wordWrap ? 'whitespace-pre-wrap break-all' : 'whitespace-pre overflow-hidden'} {lineInDraftRange(activeFile.path, splitRow.left)
                            ? 'bg-accent/15 text-textPrimary'
                            : splitRow.left?.type === 'del'
                            ? 'bg-danger/10 text-textPrimary'
                            : splitRow.left
                              ? 'text-textMuted'
                              : 'bg-surface/30'}"
                        >
                          {#if onAddComment && splitRow.left?.oldNo && rowAnchor(splitRow.left)}
                            <button
                              type="button"
                              class="w-5 shrink-0 flex items-center justify-center opacity-0 group-hover:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15"
                              aria-label={`Comment on old line ${activeFile.path}:${splitRow.left.oldNo}`}
                              data-testid="pr-diff-split-comment-left"
                              onpointerdown={(e) => splitRow.left && startLineDrag(e, activeFile.path, splitRow.left)}
                              onclick={(e) => splitRow.left && clickLine(e, activeFile.path, splitRow.left)}
                            >
                              <MessageSquarePlus size={11} />
                            </button>
                          {:else if onAddComment}
                            <span class="w-5 shrink-0"></span>
                          {/if}
                          <span class="w-10 shrink-0 px-1.5 text-right select-none opacity-60">{splitRow.left?.oldNo ?? ""}</span>
                          <span class="px-1.5 flex-1 min-w-0">{#if splitRow.left}{@render renderSpans(splitRow.left)}{/if}</span>
                        </div>

                        <!-- Right (new) column -->
                        <div
                          role="presentation"
                          data-selected-range={lineInDraftRange(activeFile.path, splitRow.right) ? "true" : undefined}
                          data-jump-target={jumpedToRow(activeFile.path, splitRow.right) ? "true" : undefined}
                          onpointerenter={() => extendLineDrag(activeFile.path, splitRow.right)}
                          class="group flex items-stretch min-w-0 {wordWrap ? 'whitespace-pre-wrap break-all' : 'whitespace-pre overflow-hidden'} {lineInDraftRange(activeFile.path, splitRow.right)
                            ? 'bg-accent/15 text-textPrimary'
                            : jumpedToRow(activeFile.path, splitRow.right)
                            ? 'bg-warn/25 text-textPrimary'
                            : splitRow.right?.type === 'add'
                            ? 'bg-ok/10 text-textPrimary'
                            : splitRow.right
                              ? 'text-textMuted'
                              : 'bg-surface/30'}"
                        >
                          {#if onAddComment && splitRow.right?.newNo && rowAnchor(splitRow.right)}
                            <button
                              type="button"
                              class="w-5 shrink-0 flex items-center justify-center opacity-0 group-hover:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15"
                              aria-label={`Comment on new line ${activeFile.path}:${splitRow.right.newNo}`}
                              data-testid="pr-diff-split-comment-right"
                              onpointerdown={(e) => splitRow.right && startLineDrag(e, activeFile.path, splitRow.right)}
                              onclick={(e) => splitRow.right && clickLine(e, activeFile.path, splitRow.right)}
                            >
                              <MessageSquarePlus size={11} />
                            </button>
                          {:else if onAddComment}
                            <span class="w-5 shrink-0"></span>
                          {/if}
                          <span class="w-10 shrink-0 px-1.5 text-right select-none opacity-60">{splitRow.right?.newNo ?? ""}</span>
                          <span class="px-1.5 flex-1 min-w-0">{#if splitRow.right}{@render renderSpans(splitRow.right)}{@render annotationMark(splitRow.right)}{/if}</span>
                        </div>
                      </div>
                      {#if splitRow.right?.newNo && activeFileManviByLine?.has(splitRow.right.newNo)}
                        {#each activeFileManviByLine.get(splitRow.right.newNo) ?? [] as finding (finding.id)}
                          {@render manviFindingCard(finding)}
                        {/each}
                      {/if}
                    {/if}
                  {/if}
                {/snippet}
              </VirtualList>
            </div>
          {/if}

          <!-- Inline comment composer & anchored comments / review threads for active file -->
          <!-- A commit range takes no comments: the note waits, and is back with the full diff. -->
          {#if onAddComment && draftAnchor && draftAnchor.filePath === activeFile.path}
            {@const rangeLabel = formatLineRange(draftAnchor.filePath, draftAnchor.startLine, draftAnchor.endLine)}
            <div class="bg-surface p-2.5 font-sans space-y-1.5" data-testid="pr-diff-comment-composer">
              <div class="text-micro font-mono text-textMuted">
                Comment on {rangeLabel} ({draftAnchor.side})
              </div>
              <textarea
                class="gp-field-multi w-full min-h-12 text-xs"
                placeholder="Write a review comment…"
                aria-label={`Review note for ${rangeLabel}`}
                bind:value={draftNote}
                onkeydown={(e) => {
                  if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                    e.preventDefault();
                    submitDraftComment();
                  } else if (e.key === "Escape") {
                    e.preventDefault();
                    void closeDraftAnchor();
                  }
                }}
              ></textarea>
              <div class="flex items-center justify-end gap-1.5">
                <button type="button" class="gp-btn" data-size="sm" data-variant="ghost" onclick={() => void closeDraftAnchor()}>Cancel</button>
                <button type="button" class="gp-btn" data-size="sm" data-variant="primary" disabled={!draftNote.trim()} onclick={submitDraftComment}>Add comment</button>
              </div>
            </div>
          {/if}

          {#if activeFileComments.length > 0 || activeFileThreads.length > 0 || activeFileAnnotations.length > 0}
            <div class="bg-surface/30 p-2 space-y-1.5" data-testid="pr-diff-file-annotations">
              {#each activeFileAnnotations as annotation, annotationIndex (annotationIndex)}
                <div class="rounded border border-border bg-background px-2.5 py-1.5 font-sans text-micro text-textPrimary" data-testid="pr-diff-check-annotation">
                  <div class="flex flex-wrap items-center gap-1.5">
                    <span class="gp-chip" data-tone={annotationTone(annotation.annotation_level)}>{annotation.annotation_level || "notice"}</span>
                    <span class="font-mono text-textMuted">{annotation.path}{annotation.start_line ? `:${annotation.start_line}` : ""}{annotation.end_line > annotation.start_line ? `-${annotation.end_line}` : ""}</span>
                    {#if annotation.title}<span class="font-medium">{annotation.title}</span>{/if}
                  </div>
                  {#if annotation.message}<p class="mt-0.5 whitespace-pre-wrap break-words">{annotation.message}</p>{/if}
                </div>
              {/each}
              {#each activeFileComments as c (c.id)}
                <div class="flex items-start justify-between gap-2 rounded border border-accent/35 bg-accent/10 px-2.5 py-1.5 font-sans text-micro text-textPrimary" data-testid="pr-diff-inline-comment">
                  <div class="min-w-0 flex-1">
                    <span class="font-mono text-accent">{c.filePath}:{c.startLine}{c.endLine > c.startLine ? `-${c.endLine}` : ""}</span>
                    <p class="mt-0.5 whitespace-pre-wrap break-words">{c.note}</p>
                  </div>
                  {#if onRemoveComment}
                    <button
                      type="button"
                      class="gp-icon-btn text-textMuted hover:text-danger shrink-0"
                      data-size="sm"
                      aria-label="Remove review comment"
                      onclick={() => onRemoveComment?.(c.id)}
                    >
                      <Trash2 size={11} />
                    </button>
                  {/if}
                </div>
              {/each}
              {#each activeFileThreads as thread (thread.id)}
                <ReviewThreadCard
                  {thread}
                  showLocation
                  busy={threadsBusy}
                  draftKey={threadDraftKey?.(thread.id)}
                  onReply={onReplyThread}
                  onResolve={onResolveThread}
                  {onApplySuggestion}
                  onSend={onSendThread}
                  sending={sendingThread}
                  repoPath={threadsRepoPath}
                />
              {/each}
            </div>
          {/if}
        {/if}
      </section>
    </div>
  {/if}
</div>
