<script lang="ts" module>
  import { type AnnotatedDiffLine } from "../diff/wordDiff";
  import {
    CONTEXT_EXPAND_STEP,
    expandDiffLinesWithContext,
    type HunkExpansionMeta,
  } from "../diff/contextExpand";
  import { parseHunkHeaderNumbers } from "../diff/patchBuilder";
  import { hostPlatform } from "../stores/platformStore";
  import { shortcutTextLabel } from "../ui/platformCopy";
  import { formatLabelInName } from "../ui/accessibleName";
  import {
    composeLineSpans,
    highlightDiffSides,
    shiftMatches,
    usesBackendHighlight,
    type DiffHighlightLine,
    type DiffSpan,
    type Range,
  } from "../diff/highlight";
  import type { SupportedLanguage, SyntaxToken } from "../files/syntaxHighlight";
  import { get } from "svelte/store";
  import { interfaceStore } from "../stores/interfaceStore";
  import { resolveRowHeight } from "../ui/density";
  import { effectiveCssScale } from "../ui/uiScale";
  import { extendVisibleLabel } from "../ui/accessibleLabel";
  import { isSurfaceShortcutEligible, isSurfaceShortcutVisible } from "../ui/shortcutGuards";

  /**
   * Composed spans, memoized per parsed line.
   *
   * A virtual scroll re-renders its whole window on every frame, so without
   * this the tokenizer runs on ~100 lines per frame. The parse cache keeps
   * line objects reference-stable across store publications, which is what
   * makes a WeakMap key work here; the signature covers everything that
   * changes what the spans should be.
   */
  const spanCache = new WeakMap<AnnotatedDiffLine, { sig: string; spans: DiffSpan[] }>();

  function spansFor(
    line: AnnotatedDiffLine,
    text: string,
    language: SupportedLanguage,
    syntax: boolean,
    matches: Range[],
    documentTokens?: readonly SyntaxToken[],
    tokenRev = 0,
  ): DiffSpan[] {
    const sig = `${language}|${syntax ? 1 : 0}|${tokenRev}|${line.segments ? 1 : 0}|${matches
      .map((r) => `${r.start}:${r.end}`)
      .join(",")}`;
    const hit = spanCache.get(line);
    if (hit && hit.sig === sig) return hit.spans;
    const spans = composeLineSpans(
      text,
      language,
      line.segments,
      line.type === "del" ? "Removed" : "Added",
      matches,
      { syntax, documentTokens },
    );
    spanCache.set(line, { sig, spans });
    return spans;
  }

  export {
    CONTEXT_EXPAND_STEP,
    expandDiffLinesWithContext,
    type HunkExpansionMeta,
  } from "../diff/contextExpand";
</script>

<script lang="ts">
  import { onMount, tick, untrack } from "svelte";
  import type { FileBlob } from "../files/types";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { themeStore } from "../stores/themeStore";
  import { currentHeadTip } from "../stores/headTip";
  import { graphStore } from "../stores/graphStore";
  import { liveIndex } from "../codeintel/liveIndex";
  import type { CommitFileChange } from "../stores/graphStore";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import DiffFileRail from "./DiffFileRail.svelte";
  import {
    buildFileRail,
    railPosition,
    stepFile,
    type RailEntry,
  } from "../diff/fileRail";
  import { createCommitPicker, type CommitFilesRead } from "../diff/commitPick";
  import { commitLabel, compareLabel, toggleHistoryView, toggleTurnsView, type RailTab } from "../diff/historyRail";
  import { shortHash } from "../format";
  import type { CompareFiles, CompareMode } from "../diff/compareTypes";
  import CommitGraphRail from "./CommitGraphRail.svelte";
  import { formatError } from "../ui/formatError";
  import { invoke } from "../ipc/invoke";
  import { coverageMetric, scanCoverageForBase } from "../metrics/repoMetrics";
  import { buildHitMap, hitBadgeClass } from "../coverage/fileCoverage";
  import { formatCoveragePercent } from "../coverage/format";
  import type { CoverageReport, DiffCoverageReport, DiffFileCoverage } from "../coverage/types";
  import {
    ArrowDownWideNarrow,
    ArrowLeft,
    ArrowUpWideNarrow,
    Check,
    CheckCircle2,
    ChevronDown,
    ChevronUp,
    Code,
    Copy,
    ExternalLink,
    Eye,
    FileCode,
    GitBranch,
    RotateCcwClock,
    MessageSquare,
    MessageSquarePlus,
    TriangleAlert,
    Palette,
    PanelLeftOpen,
    PictureInPicture2,
    Send,
    ShieldCheck,
    Trash,
    TextWrap,
    Undo2,
    X,
  } from "@lucide/svelte";
  import { harnessStore } from "../stores/harnessStore";
  import PreReviewRail from "./PreReviewRail.svelte";
  import PreReviewFindingCard from "./PreReviewFindingCard.svelte";
  import {
    promoteFindingToReviewComment,
    severityLabel,
    type PreReviewFinding,
    type PreReviewResult,
    type PreReviewTarget,
  } from "../diff/preReview";
  import { openPopoutWindow } from "../windowing/popout";
  import LazyMount from "./LazyMount.svelte";
  import FindField from "./FindField.svelte";
  import { pageSearchScope, registerPageSearch } from "../search/pageSearch.svelte";
  // Only an image diff reaches this pane; it does not belong in the chunk
  // every launch parses.
  const loadImageDiffViewer = () => import("./ImageDiffViewer.svelte");
  import type { ImageDiffCanvas } from "./ImageDiffViewer.svelte";
  const loadTurnCheckpointsPanel = () => import("./TurnCheckpointsPanel.svelte");
  import CheckpointTimelineDrawer from "./CheckpointTimelineDrawer.svelte";
  import type { TurnCheckpointRestoredEvent } from "./TurnCheckpointsPanel.svelte";
  import { undoTurnCheckpointRestore } from "../diff/turnCheckpoints";
  import EmptyState from "./EmptyState.svelte";
  import Checkbox from "./Checkbox.svelte";
  import Skeleton from "./Skeleton.svelte";
  import { LAYERS } from "../ui/layers";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { askConfirm } from "../stores/modalStore";
  import LanguageLogo from "./LanguageLogo.svelte";
  import VirtualList from "./VirtualList.svelte";
  import { computeDiffDocument, type ParsedDiffDocument } from "../diff/diffWorker";
  import {
    DiffRequestCancelledError,
    getSharedDiffWorkerClient,
  } from "../diff/diffWorkerClient";
  import {
    annotateAround as annotateWordDiffAround,
    emptyDiffCopy,
    isImagePath,
    replacementBlock,
    type ReplacementBlock,
  } from "../diff/wordDiff";
  import {
    isSvgFile,
    svgBlobToPreviewResult,
    type SvgCanvasSurface,
  } from "../files/svgPreview";
  import {
    buildFilePatchForHunk,
    buildFilePatchFromLines,
  } from "../diff/patchBuilder";
  import {
    buildSplitRows,
    lineForSplitRow,
    lineTones,
    nextChangeRow,
    splitRowForLine,
    splitTones,
    type SplitRow,
  } from "../diff/rowModel";
  import {
    buildOutline,
    churnSummary,
    hunkAt,
    languagePathForLine,
    outlineLanguagePath,
    outlineTitle,
    sectionAt,
    sectionStatus,
  } from "../diff/outline";
  import {
    buildTicks,
    fileMarks,
    ratioFromPointer,
    scrollForRatio,
    scrollForRow,
    viewportBand,
  } from "../diff/minimap";
  import { TONE_ADD, TONE_DEL, TONE_FILE, TONE_MOD } from "../diff/rowModel";
  import {
    findMatches,
    firstMatchFrom,
    matchLabel,
    stepMatch,
    type LineMatch,
  } from "../text/lineSearch";
  import {
    detectBackendLanguageFromPath,
    detectLanguageFromPath,
    tokenClass,
  } from "../files/syntaxHighlight";
  import {
    buildDevmap,
    getImpactAtRung,
    getImpactLayeredMany,
    getNeighbors,
    cancelCodeintelQuery,
    newCodeintelCancelToken,
    refreshDevmap,
    symbolsForFile,
  } from "../codeintel/client";
  import {
    extractIdentifierFromPointerEvent,
    isStaleSourceFreshness,
    pickIdentifierOnLine,
    resolveSymbolDefinitionDetailed,
    resolveSymbolDefinitionResult,
    type ResolvedSymbolPeek,
    type SymbolPeekResult,
  } from "../codeintel/inlineNavigation";
  import { requestReveal } from "../files/revealRequests";
  import { symbolNavigationStore } from "../stores/symbolNavigationStore";
  import {
    consumeDiffReturnRestore,
    saveDiffReturnBookmark,
  } from "../diff/returnBookmark";
  import SymbolPeekPopover from "./SymbolPeekPopover.svelte";
  import type { PopoverAnchor } from "../ui/popover";
  import { hunkSymbolLabels, type HunkLineRange } from "../diff/symbolGroups";
  import { openSuspectsFor } from "../codeintel/openSuspects";
  import { previewMarkers } from "../codeintel/previewStore";
  import {
    composeLayeredImpacts,
    emptyComposedBlast,
    type ComposedBlastRadius,
  } from "../codeintel/blastCompose";
  import { capFanout, omittedLayeredImpact } from "../codeintel/fanout";
  import { hedgedCount } from "../codeintel/blastGlance";
  import { rungParam } from "../codeintel/rungFilter";
  import { boundText, summarizeWalkIncomplete, tooltipWalkIncomplete } from "../codeintel/walkIncomplete";
  import { buildFailureReason, type CodeintelRung, type CodeintelRungHistogram } from "../codeintel/types";
  import BlastRadiusPanel from "./BlastRadiusPanel.svelte";
  import RungFilterControl from "./RungFilterControl.svelte";
  import AgentCommitMenu from "./AgentCommitMenu.svelte";
  import { copyText } from "../desktop/clipboard";
  import { openInPreferredEditor, reportEditorFailure } from "../desktop/openInEditor";
  import { sendToAgentFromPage } from "../terminal/sendFromPage";
  import {
    clearDiffMaviOrigin,
    composeMaviThread,
    sendToMaviThread,
    showMaviThread,
  } from "../mavi/navigate";
  import { maviStore } from "../mavi/store.svelte";
  import { stepUnviewedFile, viewedFilesStore } from "../diff/viewedFiles";
  import ReviewCommentsDrawer from "./ReviewCommentsDrawer.svelte";
  import {
    dispatchReviewCommentsToAgent,
    partitionReviewCommentsForAgent,
    reviewCommentsStore,
    type AddReviewCommentInput,
    type ReviewComment,
    type ReviewCommentSide,
  } from "../diff/reviewComments";
  import {
    commentsForAnchoredLine,
    composerTargetFromLine,
    composerTargetFromSelection,
    countReviewCommentsByFile,
    type CommentComposerTarget,
    type LineAnchor,
  } from "../diff/reviewCommentAnchor";
  import ReviewCommentComposer from "./diff/ReviewCommentComposer.svelte";
  import { toastStore } from "../stores/toastStore";
  import { KEYMAP_ACTION_EVENT, keymapStore } from "../stores/keymapStore";
  import { isMacOS } from "../platform";
  import { reportFailure } from "../stores/mutationOutcome";
  import { observeResize } from "../dom/observeResize";
  import { confirmAndDiscardFile } from "../files/discardFile";
  import { hasUnstagedChanges } from "../files/fileStatus";

  // Fixed row geometry keeps the virtualized window math trivial and lets a
  // half-million-line agent diff render exactly like a twenty-line one.
  // Row height follows both Density and UI font scale so zoomed code never clips.
  let ROW_HEIGHT = $derived(
    resolveRowHeight("diff", $interfaceStore.density, $effectiveCssScale),
  );
  const OVERSCAN = 20;
  /** Beyond this, even the light parse stops being worth its memory. */
  const MAX_RENDER_LINES = 300_000;
  /**
   * How many diff lines may be wrapped at once.
   *
   * VirtualList now supports variable-height virtualization via `variableHeight`,
   * so wrapped diffs stay windowed all the way up to `MAX_RENDER_LINES` without
   * falling back to mounting every row in normal flow.
   */
  const WRAP_MAX_LINES = MAX_RENDER_LINES;
  /**
   * Syntax highlighting is per visible row, but the tokenizer still has to
   * run over every row that scrolls past. Past this the diff is being
   * skimmed and the colour is not what makes it readable.
   */
  const SYNTAX_MAX_LINES = 60_000;

  /**
   * Layout, wrap and syntax start from the Settings > Diff & code defaults
   * and are the reader's to change from the toolbar afterwards.
   *
   * Read once at mount rather than bound to the store: the toolbar has to
   * win for the file in front of you, and a live binding would snap the pane
   * back to the preference the moment anything else touched it. The pane is
   * remounted per view switch, so a changed preference is picked up the next
   * time a diff is opened.
   */
  const diffDefaults = get(interfaceStore);
  let viewMode = $state<"unified" | "split">(diffDefaults.diffLayout);
  /**
   * The file list travels with the diff.
   *
   * Before this, opening a commit's file switched to this view and left its
   * file list behind in the Graph view that owned it — reading a second file
   * meant going back, finding the commit again, and clicking the next row.
   */
  let railOpen = $state(true);
  // Reads primitives (`pending`, `currentCommitId`, both declared below), not
  // `$repoStore.x`: that would re-run on every keystroke and status poll and
  // reopen a rail the reader had just closed while a read was in flight. It
  // runs when a working-tree read starts, which is what it is for.
  $effect(() => {
    if (pending && !currentCommitId) railOpen = true;
  });
  let railWidth = $state(248);
  /** Owned here so the rail's tab survives a file switch and ⌥H can flip it. */
  let railTab = $state<RailTab>("files");
  let timelineDrawerOpen = $state(false);
  let timelineInitialTurnId = $state<string | null>(null);

  function openTimelineDrawer(turnId?: string): void {
    timelineInitialTurnId = turnId ?? null;
    timelineDrawerOpen = true;
  }

  interface RewindBannerState {
    repoPath: string;
    label: string;
    commit: string;
    opSnapshotRef: string;
    opSnapshotSeq: number;
    restoredFiles: number;
  }

  let rewindBanner = $state<RewindBannerState | null>(null);
  let rewindUndoing = $state(false);
  let rewindUndoError = $state<string | null>(null);

  function handleTurnCheckpointRestored(event: TurnCheckpointRestoredEvent) {
    const repo = $repoStore.currentPath;
    if (!repo) return;
    rewindUndoError = null;
    rewindBanner = {
      repoPath: repo,
      label: event.checkpoint.label || event.checkpoint.id,
      commit: event.restore.commit,
      opSnapshotRef: event.restore.op_snapshot_ref,
      opSnapshotSeq: event.restore.op_snapshot_seq,
      restoredFiles: event.restoredFiles,
    };
    void repoStore.refresh(repo);
  }

  async function handleUndoRewind() {
    const banner = rewindBanner;
    const repo = $repoStore.currentPath;
    if (!banner || !repo || banner.repoPath !== repo || rewindUndoing) return;
    rewindUndoing = true;
    rewindUndoError = null;
    try {
      await undoTurnCheckpointRestore(repo, banner.opSnapshotSeq);
      if ($repoStore.currentPath === repo) {
        rewindBanner = null;
        await repoStore.refresh(repo);
      }
    } catch (err) {
      if ($repoStore.currentPath === repo) {
        rewindUndoError = describeFailure({ verb: "undo", object: "this rewind" }, err).headline;
      }
    } finally {
      rewindUndoing = false;
    }
  }
  let wordWrap = $state(diffDefaults.diffWordWrap);
  let syntaxOn = $state(diffDefaults.diffSyntaxHighlight);
  interface LoadedImageSide {
    readonly blob: FileBlob | null;
    readonly path: string;
    readonly readError: string | null;
  }

  let svgDiffView = $state<"visual" | "code">("visual");
  let imageCanvasOverride = $state<ImageDiffCanvas | null>(null);
  let oldImageSide = $state<LoadedImageSide | null>(null);
  let newImageSide = $state<LoadedImageSide | null>(null);
  /** Whether the pictures are in flight; settled errors/absences are derived from each side. */
  let imageLoading = $state(false);
  const effectiveImageCanvas = $derived<ImageDiffCanvas>(
    imageCanvasOverride ?? ($themeStore === "dark" ? "dark" : "light"),
  );
  const effectiveSvgCanvas = $derived<SvgCanvasSurface>(
    effectiveImageCanvas === "grid"
      ? $themeStore === "dark"
        ? "dark-grid"
        : "grid"
      : effectiveImageCanvas,
  );

  function resolveImageSide(
    side: LoadedImageSide | null,
    svgCanvas: SvgCanvasSurface,
  ): { readonly src: string | null; readonly error: string | null } {
    if (!side) return { src: null, error: null };
    if (side.readError) return { src: null, error: side.readError };
    const blob = side.blob;
    if (!blob) return { src: null, error: null };
    if (blob.mime === "image/svg+xml" || isSvgFile(side.path)) {
      const result = svgBlobToPreviewResult(blob, svgCanvas);
      return { src: result.dataUrl, error: result.error };
    }
    if (blob.base64) {
      return {
        src: `data:${blob.mime || "image/png"};base64,${blob.base64}`,
        error: null,
      };
    }
    return { src: null, error: null };
  }

  const resolvedOldImage = $derived(resolveImageSide(oldImageSide, effectiveSvgCanvas));
  const resolvedNewImage = $derived(resolveImageSide(newImageSide, effectiveSvgCanvas));
  const oldSrc = $derived(resolvedOldImage.src);
  const newSrc = $derived(resolvedNewImage.src);
  const oldError = $derived(resolvedOldImage.src ? null : resolvedOldImage.error);
  const newError = $derived(resolvedNewImage.src ? null : resolvedNewImage.error);
  const imageStatus = $derived<"loading" | "ready" | "failed">(
    imageLoading
      ? "loading"
      : !resolvedOldImage.src && !resolvedNewImage.src && (resolvedNewImage.error || resolvedOldImage.error)
        ? "failed"
        : "ready",
  );
  const imageError = $derived<string | null>(
    !imageLoading && !resolvedOldImage.src && !resolvedNewImage.src
      ? (resolvedNewImage.error ?? resolvedOldImage.error)
      : null,
  );
  let selectedLines = $state<Set<number>>(new Set());
  let dragAnchor = $state<number | null>(null);
  let isDragging = $state(false);
  let copiedPatch = $state(false);

  /**
   * Mounted as a page's own pane (History's Diff section), the view bar's
   * search field is this diff's find: the viewer registers as its provider
   * and draws no Find of its own. Mounted anywhere else it keeps its own.
   */
  const searchScope = pageSearchScope();
  let searchOpen = $state(searchScope !== null);
  let searchQuery = $state("");
  let searchCase = $state(false);
  let searchRegex = $state(false);
  let searchIndex = $state(0);
  let searchInput = $state<HTMLInputElement>();

  let impactEdges = $state(0);
  let impactAvailable = $state(false);
  let impactSettled = $state(false);
  let impactReason = $state<string | null>(null);
  let impactWalkIncomplete = $state<string | null>(null);
  let impactRungs = $state<CodeintelRungHistogram | null>(null);
  let impactGuard: AsyncGuard | null = null;
  /** Flat impact uses min_rung; change-set layered blast does not. */
  let minRung = $state<"all" | CodeintelRung>("all");

  let changeSetBlast = $state<ComposedBlastRadius | null>(null);
  let changeSetBlastLoading = $state(false);
  let changeSetBlastGuard: AsyncGuard | null = null;
  /**
   * Collapsed until asked for, and held open once asked.
   *
   * The pane is remounted per view switch, so this is per-visit rather than a
   * stored preference — the reader who opens it to study one change-set does
   * not have to reopen it for every file in that change-set.
   */
  let blastOpen = $state(false);
  let impactWalkTitle = $derived(tooltipWalkIncomplete([impactWalkIncomplete]));
  let impactUnavailableTitle = $derived(
    tooltipWalkIncomplete([impactReason, impactWalkIncomplete]) ?? "Impact unavailable",
  );
  let impactEdgesTitle = $derived(
    boundText(
      `${impactEdges} downstream callers/dependencies affected by this file in the code map — the panel below counts the whole change set${
        impactWalkTitle ? ` · walk incomplete: ${impactWalkTitle}` : ""
      }`,
    ),
  );

  /**
   * Selection fields as primitives, for the query effects below.
   *
   * repoStore publishes a fresh object on every change — every ~6s status
   * poll, loading flag and error — and an effect that reads `$repoStore.x`
   * directly re-runs on each of those publishes. A `$derived` of a primitive
   * compares with strict equality, so an effect that reads these (and the
   * shared `$currentRepoPath`) re-runs only when the repository, the file or
   * the commit actually changed — not on every poll.
   */
  const currentFilePath = $derived($repoStore.selectedFilePath);
  const currentCommitId = $derived($repoStore.selectedCommitId);
  // Read by effects, which must not subscribe to every store publish.
  const currentSelectionKind = $derived($repoStore.selectionKind);
  const activeViewTab = $derived($repoStore.activeTab);
  /** The comparison's base while one is on screen; a primitive, so effects re-run only when it moves. */
  const compareBase = $derived(
    $repoStore.selectionKind === "compare" ? $repoStore.selectedCompareBase : null,
  );
  /** Active comparison mode (`two_dot` or `three_dot`) while comparing. */
  const compareMode = $derived<CompareMode>(
    $repoStore.selectionKind === "compare" ? ($repoStore.selectedCompareMode ?? "two_dot") : "two_dot",
  );

  // Backend diff-coverage state: working-tree diffs reuse the shared
  // coverageMetric cache; branch comparisons fetch a base-scoped report.
  let workingCoverageReport = $state<CoverageReport | null>(null);
  let branchCoverageReport = $state<CoverageReport | null>(null);
  let branchCoverageGuard: AsyncGuard | null = null;

  $effect(() => {
    const repoPath = $currentRepoPath;
    const base = compareBase;
    const commitId = currentCommitId;
    void $currentHeadTip;
    branchCoverageGuard?.cancel();
    branchCoverageGuard = null;
    if (!repoPath) {
      workingCoverageReport = null;
      branchCoverageReport = null;
      return;
    }
    if (base) {
      workingCoverageReport = null;
      const guard = createAsyncGuard();
      branchCoverageGuard = guard;
      void scanCoverageForBase(repoPath, base)
        .then((report) => {
          if (!guard.isLive()) return;
          branchCoverageReport = report;
        })
        .catch(() => {
          if (!guard.isLive()) return;
          branchCoverageReport = null;
        });
      return () => guard.cancel();
    }
    branchCoverageReport = null;
    if (commitId === null) {
      workingCoverageReport = coverageMetric.snapshot(repoPath).value;
      const unsubscribe = coverageMetric.subscribe(repoPath, (snap) => {
        workingCoverageReport = snap.value;
      });
      return () => unsubscribe();
    }
    workingCoverageReport = null;
  });

  const activeDiffCoverage = $derived<DiffCoverageReport | null>(
    compareBase !== null
      ? (branchCoverageReport?.diff_coverage ?? null)
      : currentCommitId === null
        ? (workingCoverageReport?.diff_coverage ?? null)
        : null,
  );

  const diffCoverageIndex = $derived.by(() => {
    const exact = new Map<string, DiffFileCoverage>();
    const lower = new Map<string, DiffFileCoverage>();
    const hitsByPath = new Map<string, Map<number, number>>();
    if (!activeDiffCoverage) return { exact, lower, hitsByPath };
    for (const file of activeDiffCoverage.files) {
      exact.set(file.path, file);
      lower.set(file.path.toLowerCase(), file);
      if (file.changed_lines && file.changed_lines.length > 0) {
        hitsByPath.set(file.path, buildHitMap(file.changed_lines));
      }
    }
    return { exact, lower, hitsByPath };
  });

  function diffFileForPath(filePath: string | null | undefined): DiffFileCoverage | null {
    if (!filePath) return null;
    const normalized = filePath.replace(/\\/g, "/").replace(/^\.\//, "");
    return (
      diffCoverageIndex.exact.get(normalized) ??
      diffCoverageIndex.lower.get(normalized.toLowerCase()) ??
      null
    );
  }

  function diffLineHits(
    filePath: string | null | undefined,
    lineNo: number | null | undefined,
  ): number | undefined {
    if (!filePath || lineNo == null) return undefined;
    const file = diffFileForPath(filePath);
    if (!file) return undefined;
    return diffCoverageIndex.hitsByPath.get(file.path)?.get(lineNo);
  }

  function diffCoverageTone(file: DiffFileCoverage): "ok" | "warn" | "danger" | "neutral" {
    if (!file.instrumented || file.changed_lines_found === 0) return "neutral";
    if (file.percentage >= 80) return "ok";
    if (file.percentage >= 50) return "warn";
    return "danger";
  }

  function diffCoverageBadgeText(file: DiffFileCoverage): string {
    if (!file.instrumented || file.changed_lines_found === 0) return "Unmeasured";
    return `${formatCoveragePercent(file.percentage)} (${file.changed_lines_hit}/${file.changed_lines_found})`;
  }

  function diffCoverageBadgeTitle(file: DiffFileCoverage): string {
    if (!file.instrumented || file.changed_lines_found === 0) {
      return "No instrumented coverage lines matched the changed lines in this file";
    }
    return `Changed-line coverage: ${formatCoveragePercent(file.percentage)} (${file.changed_lines_hit}/${file.changed_lines_found} changed lines hit)`;
  }

  const showDiffCoverageColumn = $derived(
    activeDiffCoverage !== null &&
      activeDiffCoverage.files.some((file) => (file.changed_lines?.length ?? 0) > 0),
  );

  /**
   * Refresh signals for the codeintel answers below, which no longer re-run
   * on every poll — so an index that was stale when the file was opened
   * would otherwise keep its labels until the selection changed.
   *
   * HEAD: `currentHeadTip`. The index: the live index's per-repository count
   * of successful publications. Both are existing published state; neither
   * polls anything.
   */
  const indexSnapshots = liveIndex.snapshots;
  const indexRevision = $derived(
    $currentRepoPath ? ($indexSnapshots[$currentRepoPath]?.revision ?? 0) : 0,
  );

  $effect(() => {
    const repoPath = $currentRepoPath;
    const filePath = currentFilePath;
    const rung = rungParam(minRung);
    // Re-ask when HEAD moves or the index publishes a new generation.
    void $currentHeadTip;
    void indexRevision;
    impactGuard?.cancel();
    if (!repoPath || !filePath) {
      impactEdges = 0;
      impactAvailable = false;
      impactSettled = false;
      impactReason = null;
      impactWalkIncomplete = null;
      impactRungs = null;
      return;
    }
    impactAvailable = false;
    impactSettled = false;
    // Guarded: a slow answer for the file you just left must not overwrite
    // the badge for the file you are now reading. Cancel the Rust walk too —
    // ignoring the answer alone leaves the traversal on the blocking pool.
    const guard = createAsyncGuard();
    const cancelToken = newCodeintelCancelToken();
    impactGuard = {
      isLive: () => guard.isLive(),
      cancel: () => {
        guard.cancel();
        void cancelCodeintelQuery(cancelToken);
      },
    };
    void getImpactAtRung(repoPath, filePath, 20, rung, cancelToken)
      .then((res) => {
        if (!guard.isLive()) return;
        impactAvailable = res.available;
        impactSettled = true;
        impactReason = summarizeWalkIncomplete([res.reason]) ?? res.reason ?? null;
        impactEdges = res.available ? res.total : 0;
        impactWalkIncomplete = summarizeWalkIncomplete([res.walk_incomplete]);
        impactRungs = res.rungs ?? null;
      })
      .catch(() => {
        if (!guard.isLive()) return;
        impactEdges = 0;
        impactAvailable = false;
        impactSettled = true;
        impactReason = "impact request failed";
        impactWalkIncomplete = null;
        impactRungs = null;
      });
  });

  $effect(() => () => impactGuard?.cancel());

  const EMPTY_PARSED_DOC: ParsedDiffDocument = {
    allLineCount: 0,
    cutByRenderer: false,
    lines: [],
    outline: { files: [], additions: 0, deletions: 0, headerless: false },
    splitModel: { rows: [], lineToRow: new Int32Array(0) },
    unifiedTones: new Uint8Array(0),
    splitToneList: new Uint8Array(0),
    contentLineCount: 0,
    gutterDigits: 3,
  };

  const diffWorkerClient = getSharedDiffWorkerClient();
  let rawSelectedDiff = $derived($repoStore.selectedDiff);
  // Raw, not deep state: the document is replaced whole, never edited in place
  // by a reader, and word-diff annotation writes onto its line objects while a
  // row renders. A deep proxy turns that write into state_unsafe_mutation and
  // no diff draws at all.
  let workerParsedDoc = $state.raw<ParsedDiffDocument>(EMPTY_PARSED_DOC);
  let activeDiffParseId: number | null = null;

  // Synchronous fallback for test/SSR environments without Web Workers.
  let syncParsedDoc = $derived(
    typeof Worker !== "undefined"
      ? null
      : rawSelectedDiff
        ? computeDiffDocument(rawSelectedDiff, MAX_RENDER_LINES)
        : EMPTY_PARSED_DOC,
  );

  $effect(() => {
    const raw = rawSelectedDiff;
    if (typeof Worker === "undefined") return;
    if (activeDiffParseId !== null) {
      diffWorkerClient.cancel(activeDiffParseId);
      activeDiffParseId = null;
    }
    if (!raw) {
      workerParsedDoc = EMPTY_PARSED_DOC;
      return;
    }
    const { id, promise } = diffWorkerClient.parseDiff(raw, MAX_RENDER_LINES);
    activeDiffParseId = id;
    promise
      .then((doc) => {
        if (activeDiffParseId === id) {
          workerParsedDoc = doc;
          activeDiffParseId = null;
        }
      })
      .catch((err) => {
        if (err instanceof DiffRequestCancelledError) return;
        if (activeDiffParseId === id) {
          workerParsedDoc = computeDiffDocument(raw, MAX_RENDER_LINES);
          activeDiffParseId = null;
        }
      });
    return () => {
      if (activeDiffParseId === id) {
        diffWorkerClient.cancel(id);
        activeDiffParseId = null;
      }
    };
  });

  let parsedDoc = $derived(syncParsedDoc ?? workerParsedDoc);
  // Secret findings from the backend (`dc_redact::find_secret` per raw diff line).
  // Mapped by `AnnotatedDiffLine` object identity so expanding context lines
  // never shifts a badge onto the wrong row, and `DiffPayload.text` stays
  // unmodified so hunk/line staging remains active.
  let secretFindings = $derived($repoStore.selectedDiffSecretFindings);
  let secretFindingsTotal = $derived(
    $repoStore.selectedDiffSecretFindingsTotal || secretFindings.length,
  );
  let secretRuleByLine = $derived.by(() => {
    const map = new Map<AnnotatedDiffLine, string>();
    for (const finding of secretFindings) {
      const line = parsedDoc.lines[finding.line_index];
      if (line) map.set(line, finding.rule);
    }
    return map;
  });
  let secretRulesSummary = $derived.by(() => {
    const unique: string[] = [];
    for (const finding of secretFindings) {
      if (!unique.includes(finding.rule)) unique.push(finding.rule);
    }
    return unique.join(", ");
  });
  // Two independent cuts, one meaning. The backend caps what it reads at its
  // payload budget; this view caps what it renders. Either one makes the rows
  // on screen a prefix, and every consequence — the notice, the staging
  // lockout — follows from that fact rather than from which cut caused it.
  let cutByBackend = $derived($repoStore.selectedDiffTruncated);
  /** Falls back to the cause-neutral phrasing rather than inventing one. */
  let backendCutReason = $derived(
    $repoStore.selectedDiffTruncationReason ?? "is incomplete",
  );
  let cutByRenderer = $derived(parsedDoc.cutByRenderer);
  let truncatedSource = $derived(cutByBackend || cutByRenderer);
  /**
   * Whitespace mode reads `git diff -w`, which leaves out whitespace-only edits
   * and prints some changed lines as context. A hunk or line patch built from
   * it is not a patch of the file: git refuses it where the omitted edit sits
   * in the hunk's context, and where it does not the patch stages less than
   * the file's real change. The rows are fine to read; they are not a base to
   * stage from.
   */
  let whitespaceView = $derived($repoStore.selectedIgnoreWhitespace);
  /** Hunk and line staging is off. Stage File works from the path, not these rows, so it stays on. */
  let stagingBlocked = $derived(truncatedSource || whitespaceView);
  const mutationActivity = repoStore.mutationActivity;
  let localPatchStaging = $state<{ repo: string | null; kind: "stage" | "unstage" } | null>(null);
  let activePatchMutations = $derived(
    $currentRepoPath ? ($mutationActivity[$currentRepoPath] ?? []) : [],
  );
  let isStagingPatch = $derived(
    (localPatchStaging?.repo === $currentRepoPath && localPatchStaging.kind === "stage") ||
      activePatchMutations.includes("stage-patch"),
  );
  let isUnstagingPatch = $derived(
    (localPatchStaging?.repo === $currentRepoPath && localPatchStaging.kind === "unstage") ||
      activePatchMutations.includes("unstage-patch"),
  );
  let isPatchStaging = $derived(isStagingPatch || isUnstagingPatch);
  let stagingBlockedReason = $derived(
    whitespaceView
      ? "Turn off Ignore whitespace to stage — this view hides whitespace-only changes"
      : truncatedSource
        ? "Partial data — the diff is truncated, so staging would silently stage less than this hunk shows"
        : undefined,
  );
  let baseLines = $derived(parsedDoc.lines);
  let fileContextCache = $state<Map<string, readonly string[]>>(new Map());
  let expandedAbove = $state<Map<string, number>>(new Map());
  let expandedBelow = $state<Map<string, number>>(new Map());
  let expandingHunkKey = $state<string | null>(null);

  $effect(() => {
    void baseLines;
    void isStaged;
    void currentCommitId;
    void currentSelectionKind;
    void currentFilePath;
    untrack(() => {
      if (fileContextCache.size > 0) fileContextCache = new Map();
      if (expandedAbove.size > 0) expandedAbove = new Map();
      if (expandedBelow.size > 0) expandedBelow = new Map();
      expandingHunkKey = null;
    });
  });

  let hasContextExpansion = $derived(expandedAbove.size > 0 || expandedBelow.size > 0);
  let expandedDiff = $derived(
    expandDiffLinesWithContext(baseLines, currentFilePath, fileContextCache, expandedAbove, expandedBelow),
  );
  let lines = $derived(expandedDiff.lines);
  // Only add/del/ctx rows are diff lines: hdr/meta/binary are chrome, so the
  // "N lines" stat means what a diff reader expects it to mean (and an empty
  // parse — no rows at all — reaches the EmptyState branch).
  let contentLineCount = $derived(
    hasContextExpansion
      ? lines.reduce(
          (count, line) =>
            line.type === "add" || line.type === "del" || line.type === "ctx" ? count + 1 : count,
          0
        )
      : parsedDoc.contentLineCount,
  );

  /**
   * What this diff is about, read from the diff itself.
   *
   * The header used to print `selectedFilePath` whatever the body held, so a
   * commit-wide or worktree-wide diff was labelled with the last file the
   * reader had clicked — its name, its language icon, its line count — above
   * a body showing something else entirely.
   */
  const outline = $derived(hasContextExpansion ? buildOutline(lines) : parsedDoc.outline);
  const languagePath = $derived(outlineLanguagePath(outline, $repoStore.selectedFilePath));

  /**
   * The language of the file THIS line came from, not the diff's one language.
   *
   * Keyed by path, which is a pure function of the path, so the map never
   * goes stale and is bounded by the number of files in the diff.
   */
  const languageByPath = new Map<string, SupportedLanguage>();
  function languageForLine(index: number): SupportedLanguage {
    const path = languagePathForLine(outline, index, $repoStore.selectedFilePath) ?? "";
    let language = languageByPath.get(path);
    if (language === undefined) {
      language = detectLanguageFromPath(path);
      languageByPath.set(path, language);
    }
    return language;
  }
  const title = $derived(
    outlineTitle(
      outline,
      $repoStore.selectedFilePath ||
        (compareBase && $repoStore.selectedCommitId
          ? `compare ${compareLabel(compareBase, $repoStore.selectedCommitId, compareMode, $repoStore.branches)}`
          : $repoStore.selectedCommitId
            ? `commit ${$repoStore.selectedCommitId.slice(0, 8)}`
            : "Diff"),
    ),
  );
  const churn = $derived(churnSummary(outline.additions, outline.deletions));
  const singleSection = $derived(outline.files.length === 1 && !outline.headerless ? outline.files[0] : null);
  const activeViewedPath = $derived(singleSection?.path ?? currentFilePath);
  const currentFileDiffCoverage = $derived(
    diffFileForPath(currentFilePath ?? singleSection?.path ?? null),
  );

  const splitModel = $derived(hasContextExpansion ? buildSplitRows(lines) : parsedDoc.splitModel);
  const splitRows = $derived(splitModel.rows);

  const unifiedTones = $derived(hasContextExpansion ? lineTones(lines) : parsedDoc.unifiedTones);
  const splitToneList = $derived(hasContextExpansion ? splitTones(splitModel) : parsedDoc.splitToneList);
  const tones = $derived(viewMode === "split" ? splitToneList : unifiedTones);
  const renderedRowCount = $derived(viewMode === "split" ? splitRows.length : lines.length);

  /**
   * Widest line number in the diff, so the gutter is sized for the file
   * rather than to a guess. A 40px column silently clipped six-digit numbers.
   */
  const gutterDigits = $derived.by(() => {
    if (!hasContextExpansion) return parsedDoc.gutterDigits;
    let max = 0;
    for (const line of lines) {
      if (line.oldNo && line.oldNo > max) max = line.oldNo;
      if (line.newNo && line.newNo > max) max = line.newNo;
    }
    return Math.max(3, String(max).length);
  });

  const syntaxAvailable = $derived(lines.length <= SYNTAX_MAX_LINES);
  const syntaxActive = $derived(syntaxOn && syntaxAvailable);

  let backendTokensByLine = new WeakMap<AnnotatedDiffLine, SyntaxToken[]>();
  let backendTokenRev = $state(0);
  let backendHighlightGuard: AsyncGuard | null = null;

  $effect(() => {
    const active = syntaxActive;
    const currentLines = lines;
    const currentOutline = outline;
    const fallbackPath = currentFilePath ?? "";

    backendHighlightGuard?.cancel();
    backendHighlightGuard = null;
    backendTokensByLine = new WeakMap();
    untrack(() => {
      backendTokenRev += 1;
    });
    if (!active || currentLines.length === 0 || currentOutline.files.length === 0) return;

    const guard = createAsyncGuard();
    backendHighlightGuard = guard;

    for (const section of currentOutline.files) {
      if (section.binary) continue;
      const sectionPath = currentOutline.headerless
        ? fallbackPath || section.path
        : section.path || fallbackPath;
      const backendLang = detectBackendLanguageFromPath(sectionPath);
      if (!usesBackendHighlight(backendLang)) continue;

      const sectionLines: AnnotatedDiffLine[] = [];
      const inputLines: DiffHighlightLine[] = [];
      for (let i = section.index; i < section.end; i += 1) {
        const line = currentLines[i];
        if (!line) continue;
        if (line.type === "add" || line.type === "del" || line.type === "ctx") {
          sectionLines.push(line);
          inputLines.push({ kind: line.type, text: renderedText(line) });
        }
      }
      if (inputLines.length === 0) continue;

      void highlightDiffSides(backendLang, inputLines).then((tokens) => {
        if (!guard.isLive() || !tokens) return;
        let updated = false;
        for (let i = 0; i < sectionLines.length; i += 1) {
          const lineTokens = tokens[i];
          if (lineTokens) {
            backendTokensByLine.set(sectionLines[i], lineTokens);
            updated = true;
          }
        }
        if (updated) untrack(() => (backendTokenRev += 1));
      });
    }

    return () => {
      guard.cancel();
    };
  });

  // --- search --------------------------------------------------------------

  /** The text a row actually shows, which is what a search should match. */
  function renderedText(line: AnnotatedDiffLine | undefined): string {
    if (!line) return "";
    if (line.type === "add" || line.type === "del") return line.content.slice(1);
    if (line.type === "ctx") {
      return line.content.startsWith(" ") ? line.content.slice(1) : line.content;
    }
    return line.content;
  }

  function markerOffset(line: AnnotatedDiffLine | undefined): number {
    if (!line) return 0;
    if (line.type === "add" || line.type === "del") return 1;
    if (line.type === "ctx" && line.content.startsWith(" ")) return 1;
    return 0;
  }

  const search = $derived(
    searchOpen && searchQuery.trim()
      ? findMatches(
          { length: lines.length, at: (i: number) => renderedText(lines[i]) },
          searchQuery,
          { caseSensitive: searchCase, regex: searchRegex },
        )
      : { matches: [] as LineMatch[], truncated: false, invalid: false },
  );

  const matchesByLine = $derived.by(() => {
    const map = new Map<number, LineMatch[]>();
    for (const match of search.matches) {
      const bucket = map.get(match.lineIndex);
      if (bucket) bucket.push(match);
      else map.set(match.lineIndex, [match]);
    }
    return map;
  });

  const activeMatch = $derived(search.matches[searchIndex] ?? null);

  function goToMatch(next: number): void {
    if (search.matches.length === 0) return;
    searchIndex = next;
    const match = search.matches[next];
    if (match) scrollToLine(match.lineIndex);
  }

  function stepSearch(delta: 1 | -1): void {
    goToMatch(stepMatch(searchIndex, search.matches.length, delta));
  }

  function openSearch(): void {
    searchOpen = true;
    // Resume from what the reader is looking at, not from the top of a diff
    // they have already scrolled through. Wait for `tick()` so a conditional
    // transition (e.g. SVG Visual -> Code) mounts `<FindField>` before focus.
    void tick().then(() => {
      searchInput?.focus();
      searchInput?.select();
    });
  }

  function closeSearch(): void {
    searchOpen = searchScope !== null;
    searchQuery = "";
    searchIndex = 0;
  }

  // The scope is fixed for the life of the pane, so the find registers once,
  // on mount. Not an $effect: its getters and setters read and write this
  // pane's search state, which an effect would then depend on.
  onMount(() => {
    if (!searchScope) return;
    return registerPageSearch(searchScope, {
      kind: "find",
      label: "Find in this diff",
      placeholder: "Find in this diff…",
      query: () => searchQuery,
      setQuery: (next) => {
        searchQuery = next;
        if (next && showingImage && isTextSvgDiff) {
          svgDiffView = "code";
        }
      },
      caseSensitive: () => searchCase,
      setCaseSensitive: (next) => (searchCase = next),
      regex: () => searchRegex,
      setRegex: (next) => (searchRegex = next),
      status: () => ({ text: matchLabel(search, searchIndex), invalid: search.invalid, hasMatches: search.matches.length > 0 }),
      step: stepSearch,
    });
  });

  // Re-anchor on the visible row whenever the result set changes, so typing
  // another character does not throw the reader back to match one.
  /** Last search-result signature. A plain `let`, never $state: the
   *  re-anchor effect reads and writes it. */
  let lastMatchSignature = "";
  $effect(() => {
    const signature = `${searchQuery}|${searchCase}|${searchRegex}|${search.matches.length}`;
    if (signature === lastMatchSignature) return;
    lastMatchSignature = signature;
    if (search.matches.length === 0) {
      searchIndex = 0;
      return;
    }
    const anchor = firstMatchFrom(search.matches, topLineIndex);
    searchIndex = anchor < 0 ? 0 : anchor;
  });

  // --- minimap -------------------------------------------------------------

  const ticks = $derived(buildTicks(tones));
  const marks = $derived(
    fileMarks(
      outline.files.map((file) => file.index),
      renderedRowCount,
      viewMode === "split" ? (line) => splitRowForLine(splitModel, line) : undefined,
    ),
  );
  /** A toolbar toggle that is on: the accent edge, fill and ink. */
  const PRESSED = "border-accent bg-accent/10 text-accent";
  /** The chip tone for a file's status letter: a letter always rides with it. */
  function statusTone(code: string): "ok" | "danger" | "info" | "warn" {
    return code === "A" ? "ok" : code === "D" ? "danger" : code === "R" ? "info" : "warn";
  }
  function toneClass(tone: number): string {
    if (tone === TONE_ADD) return "bg-ok";
    if (tone === TONE_DEL) return "bg-danger";
    if (tone === TONE_MOD) return "bg-warn";
    if (tone === TONE_FILE) return "bg-accent/70";
    return "bg-accent/40";
  }

  function onMinimapPointer(event: PointerEvent): void {
    const rect = (event.currentTarget as HTMLElement).getBoundingClientRect();
    const ratio = ratioFromPointer(event.clientY, rect.top, rect.height);
    setScroll(scrollForRatio(ratio, renderedRowCount, ROW_HEIGHT, viewportHeight));
  }

  // --- scrolling -----------------------------------------------------------

  let unifiedScroll = $state(0);
  let splitScroll = $state(0);
  let viewportHeight = $state(0);
  let bodyEl = $state<HTMLElement>();
  /** The whole pane: what the window-level Escape and Enter rules are scoped to. */
  let rootEl = $state<HTMLElement>();

  const activeScroll = $derived(viewMode === "split" ? splitScroll : unifiedScroll);

  /** The band on the minimap marking what is currently on screen. */
  const band = $derived(
    viewportBand(activeScroll, viewportHeight, renderedRowCount, ROW_HEIGHT),
  );

  function setScroll(next: number): void {
    if (viewMode === "split") splitScroll = next;
    else unifiedScroll = next;
  }

  /** Topmost rendered row, as an index into the source line list. */
  const topLineIndex = $derived.by(() => {
    const row = Math.floor(activeScroll / ROW_HEIGHT);
    return viewMode === "split" ? lineForSplitRow(splitModel, row) : Math.min(row, Math.max(0, lines.length - 1));
  });

  /** Scrolls so a source line is centred, in whichever view is on screen. */
  function scrollToLine(lineIndex: number): void {
    const row =
      viewMode === "split" ? splitRowForLine(splitModel, lineIndex) : lineIndex;
    setScroll(scrollForRow(row, renderedRowCount, ROW_HEIGHT, viewportHeight));
  }

  function stepChange(delta: 1 | -1): void {
    const currentRow =
      viewMode === "split" ? splitRowForLine(splitModel, topLineIndex) : topLineIndex;
    const next = nextChangeRow(tones, currentRow, delta);
    if (next === null) return;
    setScroll(scrollForRow(next, renderedRowCount, ROW_HEIGHT, viewportHeight));
  }

  $effect(() => {
    const el = bodyEl;
    if (!el || typeof ResizeObserver === "undefined") return;
    return observeResize(el, (entries) => {
      const measured = entries[0]?.contentRect.height;
      viewportHeight = Number.isFinite(measured) && measured > 0 ? measured : 0;
    });
  });

  // --- context strip -------------------------------------------------------

  const currentSection = $derived(sectionAt(outline, topLineIndex));
  const currentHunk = $derived(hunkAt(currentSection, topLineIndex));

  /**
   * Symbol labels for the current single-file diff, from `symbols_for_file`.
   * Empty when the index head_sha does not match the revision we asked for —
   * never invent groups from a stale generation.
   */
  let hunkSymbols = $state<Map<string, string>>(new Map());
  let hunkSymbolCounts = $state<Map<string, { callers: number; callees: number; incomplete: boolean }>>(new Map());
  const currentHunkSymbol = $derived.by(() => {
    if (!currentSection || !currentHunk) return "";
    const key = `${currentSection.path}#${currentHunk.index}`;
    return hunkSymbols.get(key) ?? "";
  });
  const currentHunkCounts = $derived(currentHunkSymbol ? (hunkSymbolCounts.get(currentHunkSymbol) ?? null) : null);

  /**
   * Last (repo, path, commit, hunk headers) the symbol lookup ran for. A plain
   * `let`, never $state.
   *
   * The memo hit returns early, and Svelte runs an effect's teardown before
   * every re-run — so cancellation lives in `hunkSymbolsGuard`, cancelled only
   * when the key changes (or on destroy), never in a teardown that a memo hit
   * would fire and leave the in-flight lookup dead with nothing to replace it.
   */
  let hunkSymbolsKey: string | null = null;
  let hunkSymbolsGuard: AsyncGuard | null = null;

  $effect(() => {
    const repo = $currentRepoPath;
    const section = singleSection;
    const commitId = currentCommitId;
    // A working-tree diff is labelled from HEAD, so a moved HEAD re-asks; a
    // commit's labels are pinned to that commit. A new index generation can
    // turn a head mismatch into labels for either.
    const head = commitId ? "" : $currentHeadTip;
    const index = indexRevision;
    const key =
      repo && section?.path
        ? [repo, section.path, commitId ?? "", compareBase ?? "", compareBase !== null ? compareMode : "", head, String(index), ...section.hunks.map((h) => h.header)].join("\u0000")
        : null;
    if (key === hunkSymbolsKey) return;
    hunkSymbolsKey = key;
    hunkSymbolsGuard?.cancel();
    hunkSymbolsGuard = null;
    if (!repo || !section?.path) {
      hunkSymbols = new Map();
      return;
    }
    const path = section.path;
    const hunks: HunkLineRange[] = section.hunks.map((hunk) => {
      const nums = parseHunkHeaderNumbers(hunk.header);
      return {
        key: `${path}#${hunk.index}`,
        old_start: nums.old_start,
        old_lines: nums.old_lines,
        new_start: nums.new_start,
        new_lines: nums.new_lines,
      };
    });
    const guard = createAsyncGuard();
    hunkSymbolsGuard = guard;
    void (async () => {
      try {
        // Work: HEAD. History: the old side first (a comparison's base, else
        // the commit's parent), then the commit itself.
        const oldSide = compareBase ?? `${commitId}^`;
        const candidates = commitId
          ? [oldSide, commitId]
          : [await invoke<string>("cmd_get_head_id", { repoPath: repo })];
        for (const headSha of candidates) {
          if (!guard.isLive() || !headSha) continue;
          const page = await symbolsForFile(repo, path, headSha);
          if (!guard.isLive()) return;
          if (!page.available || !page.head_matches) continue;
          const labels = hunkSymbolLabels(hunks, page.items);
          hunkSymbols = labels;
          const uniqueTargets = [...new Set([...labels.values()].filter(Boolean))].slice(0, 12);
          if (uniqueTargets.length > 0) {
            void getNeighbors(repo, uniqueTargets)
              .then((rows) => {
                if (!guard.isLive()) return;
                const nextCounts = new Map<string, { callers: number; callees: number; incomplete: boolean }>();
                for (const row of rows) {
                  nextCounts.set(row.target, {
                    callers: row.callers.total,
                    callees: row.callees.total,
                    incomplete: Boolean(
                      row.callers.walk_incomplete ||
                        row.callers.truncated ||
                        row.callees.walk_incomplete ||
                        row.callees.truncated,
                    ),
                  });
                }
                hunkSymbolCounts = nextCounts;
              })
              .catch(() => {
                if (guard.isLive()) hunkSymbolCounts = new Map();
              });
          } else {
            hunkSymbolCounts = new Map();
          }
          return;
        }
        if (guard.isLive()) {
          hunkSymbols = new Map();
          hunkSymbolCounts = new Map();
        }
      } catch {
        if (guard.isLive()) {
          hunkSymbols = new Map();
          hunkSymbolCounts = new Map();
        }
      }
    })();
  });

  $effect(() => () => hunkSymbolsGuard?.cancel());

  // --- selection and staging ----------------------------------------------

  let isWorkingTreeFile = $derived(
    $repoStore.selectedCommitId === null &&
      $repoStore.statuses.some((s) => s.path === $repoStore.selectedFilePath)
  );
  let isStaged = $derived($repoStore.selectedIsStaged);
  let canDiscardSelectedFile = $derived(
    isWorkingTreeFile &&
      !isStaged &&
      $repoStore.statuses.some(
        (s) => s.path === $repoStore.selectedFilePath && hasUnstagedChanges(s),
      )
  );

  const viewedScopeKey = $derived(
    `${$currentRepoPath ?? ""}\u0000${currentCommitId ?? ""}\u0000${compareBase ?? ""}\u0000${compareBase !== null ? compareMode : ""}\u0000${isStaged ? "1" : "0"}`,
  );
  const viewedFiles = $derived(new Set($viewedFilesStore[viewedScopeKey] ?? []));
  let collapseViewed = $state(false);

  function setFileViewed(path: string, viewed: boolean): void {
    viewedFilesStore.setViewed(viewedScopeKey, path, viewed);
  }

  const reviewScopeKey = $derived(
    `diff:${$currentRepoPath ?? ""}\u0000${currentCommitId ?? ""}\u0000${compareBase ?? ""}${compareBase !== null ? `\u0000${compareMode}` : ""}`,
  );
  const reviewComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);
  const reviewCommentsByFile = $derived(countReviewCommentsByFile(reviewComments));
  let commentComposer = $state<CommentComposerTarget | null>(null);
  let commentDraftNote = $state("");
  let commentsDrawerOpen = $state(false);
  let sendingReviewComments = $state(false);
  let activeReviewBatchIndex = $state(0);
  let pendingJumpComment = $state<ReviewComment | null>(null);

  $effect(() => {
    // Clamp when the batch list changes; the index itself is not a trigger.
    const index = untrack(() => activeReviewBatchIndex);
    if (reviewCommentBatches.length === 0) {
      if (index !== 0) activeReviewBatchIndex = 0;
    } else if (index >= reviewCommentBatches.length) {
      activeReviewBatchIndex = reviewCommentBatches.length - 1;
    }
  });

  function findLineIndexForComment(comment: ReviewComment): number | null {
    let fallback: number | null = null;
    for (let i = 0; i < lines.length; i += 1) {
      const info = lineAnchorInfo(i);
      if (!info || info.filePath !== comment.filePath) continue;
      if (info.lineNumber === comment.startLine) {
        if (info.side === comment.side) return i;
        if (fallback === null) fallback = i;
      }
    }
    if (fallback !== null) return fallback;
    const section = outline.files.find((f) => f.path === comment.filePath);
    return section ? section.index : null;
  }

  function jumpToReviewComment(comment: ReviewComment): void {
    const lineIdx = findLineIndexForComment(comment);
    if (lineIdx !== null) {
      scrollToLine(lineIdx);
      return;
    }
    const entry = rail.entries.find((e) => e.path === comment.filePath);
    if (!entry) return;
    pendingJumpComment = comment;
    openRailEntry(entry);
  }

  /** The jump landed: clearing the request re-runs the effect once, which then has nothing to do. */
  function clearPendingJump() {
    pendingJumpComment = null;
  }

  $effect(() => {
    const target = pendingJumpComment;
    if (!target) return;
    void lines;
    const lineIdx = findLineIndexForComment(target);
    if (lineIdx !== null) {
      scrollToLine(lineIdx);
      clearPendingJump();
    } else if (activeViewedPath === target.filePath && lines.length > 0) {
      scrollToLine(0);
      clearPendingJump();
    }
  });

  function lineAnchorInfo(index: number): LineAnchor | null {
    const line = lines[index];
    if (!line || line.type === "hdr" || line.type === "meta" || line.type === "binary") return null;
    const filePath = languagePathForLine(outline, index, activeViewedPath) ?? activeViewedPath ?? "";
    if (!filePath) return null;
    const side: ReviewCommentSide = line.type === "del" ? "old" : line.type === "add" ? "new" : "ctx";
    const lineNumber = side === "old" ? (line.oldNo ?? line.newNo ?? 0) : (line.newNo ?? line.oldNo ?? 0);
    if (lineNumber <= 0) return null;
    return { filePath, lineNumber, side, snippet: line.content };
  }

  function openCommentForLine(index: number): void {
    const info = lineAnchorInfo(index);
    if (!info) return;
    commentComposer = composerTargetFromLine(info);
    commentDraftNote = "";
  }

  function openCommentForSelection(): void {
    if (selectedLines.size === 0) return;
    const indices = [...selectedLines].sort((a, b) => a - b);
    const infos = indices.map((idx) => lineAnchorInfo(idx)).filter((v): v is LineAnchor => v !== null);
    const target = composerTargetFromSelection(infos);
    if (!target) return;
    commentComposer = target;
    commentDraftNote = "";
  }

  function submitReviewComment(): void {
    if (!commentComposer || !commentDraftNote.trim()) return;
    const input: AddReviewCommentInput = {
      scopeKey: reviewScopeKey,
      filePath: commentComposer.filePath,
      startLine: commentComposer.startLine,
      endLine: commentComposer.endLine,
      side: commentComposer.side,
      snippet: commentComposer.snippet,
      note: commentDraftNote.trim(),
    };
    reviewCommentsStore.add(input);
    commentComposer = null;
    commentDraftNote = "";
  }

  function lineCommentCount(index: number): number {
    if (reviewComments.length === 0) return 0;
    const info = lineAnchorInfo(index);
    if (!info) return 0;
    return commentsForAnchoredLine(reviewComments, info.filePath, info.lineNumber, info.side).length;
  }

  function normalizeRepoPath(path: string | null | undefined): string {
    return (path ?? "").replace(/[\\/]+$/, "");
  }

  let originMaviThread = $derived.by(() => {
    const origin = maviStore.diffOrigin;
    const repo = normalizeRepoPath($currentRepoPath);
    if (!origin || !repo) return null;
    if (normalizeRepoPath(origin.repoPath) !== repo) return null;
    return maviStore.record(origin.threadKey) ?? null;
  });

  let targetMaviThread = $derived.by(() => {
    if (originMaviThread) return originMaviThread;
    const repo = $currentRepoPath;
    if (!repo) return null;
    return maviStore.findActiveThreadForRepo(repo);
  });

  async function sendReviewComments(
    target: "terminal" | "mavi",
    batchIndex = activeReviewBatchIndex,
  ): Promise<void> {
    if (reviewComments.length === 0 || sendingReviewComments) return;
    sendingReviewComments = true;
    const activeThread = targetMaviThread;
    let maviDelivery: { mode: "sent" | "draft" | "compose"; queued?: boolean; title?: string } = {
      mode: "compose",
    };
    try {
      const res = await dispatchReviewCommentsToAgent(
        reviewComments,
        {
          target,
          checkout: $currentRepoPath ?? undefined,
          label: changeLabel,
          batchIndex,
        },
        {
          sendToTerminal: (text, checkout) => sendToAgentFromPage(text, checkout),
          sendToMavi: async (text) => {
            if (activeThread) {
              const delivered = await sendToMaviThread(activeThread.key, text);
              if (delivered.ok) {
                maviDelivery = {
                  mode: delivered.mode,
                  queued: delivered.mode === "sent" ? delivered.queued : undefined,
                  title: activeThread.title,
                };
                return true;
              }
            }
            composeMaviThread(text);
            maviDelivery = { mode: "compose" };
            return true;
          },
        },
      );
      if (res.sent) {
        const countLabel = `${res.includedCount} review comment${res.includedCount === 1 ? "" : "s"}`;
        // Where the Mavi copy went: straight into the targeted thread (sent or
        // queued), prefilled into its composer, or a fresh composer.
        const maviMessage = (what: string): string => {
          if (maviDelivery.mode === "sent") {
            const verb = maviDelivery.queued ? "Queued" : "Sent";
            return `${verb} ${what} to "${maviDelivery.title}".`;
          }
          if (maviDelivery.mode === "draft") {
            return `Prefilled "${maviDelivery.title}" composer with ${what}.`;
          }
          return `Opened Mavi composer with ${what}.`;
        };
        if (res.omittedCount > 0) {
          const remainingBatches = res.batchCount - 1;
          const remainingLabel = `${res.omittedCount} comment${res.omittedCount === 1 ? "" : "s"} remaining in ${remainingBatches} other batch${remainingBatches === 1 ? "" : "es"}.`;
          toastStore.warning(
            target === "mavi"
              ? `${maviMessage(`batch ${res.batchIndex + 1} of ${res.batchCount} (${countLabel})`)} ${remainingLabel}`
              : `Sent batch ${res.batchIndex + 1} of ${res.batchCount} (${countLabel}) to agent. ${remainingLabel}`,
          );
          if (res.batchIndex + 1 < res.batchCount) {
            activeReviewBatchIndex = res.batchIndex + 1;
          }
        } else {
          toastStore.success(
            target === "mavi"
              ? maviMessage(countLabel)
              : `Sent ${countLabel} to agent.`,
          );
        }
      }
    } finally {
      sendingReviewComments = false;
    }
  }

  let preReviewLoading = $state(false);
  let preReviewError = $state<string | null>(null);
  let preReviewResult = $state<PreReviewResult | null>(null);
  let preReviewRailOpen = $state(false);
  let selectedPreReviewFindingId = $state<string | null>(null);
  let dismissedPreReviewIds = $state<Set<string>>(new Set());
  let promotedPreReviewIds = $state<Set<string>>(new Set());

  const visiblePreReviewFindings = $derived(
    preReviewResult
      ? preReviewResult.findings.filter((f) => !dismissedPreReviewIds.has(f.id))
      : [],
  );

  const selectedPreReviewFinding = $derived(
    visiblePreReviewFindings.find((f) => f.id === selectedPreReviewFindingId) ?? null,
  );

  $effect(() => {
    void reviewScopeKey;
    preReviewLoading = false;
    preReviewError = null;
    preReviewResult = null;
    preReviewRailOpen = false;
    selectedPreReviewFindingId = null;
    dismissedPreReviewIds = new Set();
    promotedPreReviewIds = new Set();
  });

  function preReviewTargetForCurrentView(): PreReviewTarget {
    if (currentCommitId && !compareBase) {
      return { kind: "commit_id", commit_id: currentCommitId };
    }
    if (!currentCommitId && !compareBase) {
      return { kind: "working_tree" };
    }
    return { kind: "raw_patch", patch: $repoStore.selectedDiff ?? "" };
  }

  async function runDiffPreReview(): Promise<void> {
    const repo = $currentRepoPath;
    if (!repo || preReviewLoading) return;
    preReviewLoading = true;
    preReviewError = null;
    preReviewRailOpen = true;
    try {
      const res = await harnessStore.preReview(repo, preReviewTargetForCurrentView());
      preReviewResult = res;
      dismissedPreReviewIds = new Set();
      promotedPreReviewIds = new Set();
      selectedPreReviewFindingId = res.findings[0]?.id ?? null;
      if (res.findings[0]) {
        jumpToPreReviewFinding(res.findings[0]);
      }
    } catch (error) {
      preReviewError = formatError(error);
    } finally {
      preReviewLoading = false;
    }
  }

  function findLineIndexForFinding(finding: PreReviewFinding): number {
    if (finding.anchor_status !== "line" || finding.start_line == null) return -1;
    for (let i = 0; i < lines.length; i += 1) {
      const info = lineAnchorInfo(i);
      if (!info) continue;
      if (info.filePath !== finding.file_path) continue;
      const sideMatches = info.side === finding.side || (finding.side === "new" && info.side === "ctx");
      if (sideMatches && info.lineNumber === finding.start_line) {
        return i;
      }
    }
    return -1;
  }

  function jumpToPreReviewFinding(finding: PreReviewFinding): void {
    selectedPreReviewFindingId = finding.id;
    const idx = findLineIndexForFinding(finding);
    if (idx >= 0) {
      scrollToLine(idx);
    }
  }

  function linePreReviewFindings(index: number): PreReviewFinding[] {
    if (visiblePreReviewFindings.length === 0) return [];
    const info = lineAnchorInfo(index);
    if (!info) return [];
    return visiblePreReviewFindings.filter((f) => {
      if (f.anchor_status !== "line" || f.start_line == null) return false;
      if (f.file_path !== info.filePath) return false;
      const sideMatches = f.side === info.side || (f.side === "new" && info.side === "ctx");
      return sideMatches && f.start_line === info.lineNumber;
    });
  }

  function promoteDiffPreReviewFinding(finding: PreReviewFinding): void {
    if (promotedPreReviewIds.has(finding.id)) return;
    const idx = findLineIndexForFinding(finding);
    const snippet = idx >= 0 ? (lines[idx]?.content ?? "") : "";
    const added = promoteFindingToReviewComment(reviewScopeKey, finding, snippet);
    if (added) {
      promotedPreReviewIds = new Set([...promotedPreReviewIds, finding.id]);
      toastStore.success("Added pre-review finding to review queue.");
    }
  }

  function dismissDiffPreReviewFinding(findingId: string): void {
    dismissedPreReviewIds = new Set([...dismissedPreReviewIds, findingId]);
    if (selectedPreReviewFindingId === findingId) {
      const next = visiblePreReviewFindings.find((f) => f.id !== findingId);
      selectedPreReviewFindingId = next?.id ?? null;
    }
  }

  async function openActiveInPreferredEditor(): Promise<void> {
    const repo = $currentRepoPath;
    const path = activeViewedPath ?? currentSection?.path ?? currentFilePath;
    if (!repo || !path) return;
    let line: number | undefined;
    if (selectedLines.size > 0) {
      const firstIdx = Math.min(...selectedLines);
      const selected = lines[firstIdx];
      line = selected?.newNo ?? selected?.oldNo;
    } else if (currentHunk) {
      line = parseHunkHeaderNumbers(currentHunk.header).new_start;
    } else {
      const top = lines[topLineIndex];
      line = top?.newNo ?? top?.oldNo;
    }
    try {
      await openInPreferredEditor(repo, path, { line: line && line > 0 ? line : undefined });
    } catch (err) {
      reportEditorFailure(err);
    }
  }

  function stepUnviewed(delta: 1 | -1): void {
    const entry = stepUnviewedFile(
      rail,
      $repoStore.selectedFilePath,
      $repoStore.selectedIsStaged,
      viewedFiles,
      delta,
    );
    if (!entry) {
      toastStore.info("All files in this diff are marked viewed.");
      return;
    }
    openRailEntry(entry);
  }

  let canExpandContext = $derived(
    Boolean($currentRepoPath && !truncatedSource),
  );

  async function expandHunkContext(meta: HunkExpansionMeta, direction: "above" | "below"): Promise<void> {
    if (!canExpandContext || !meta.filePath || expandingHunkKey === meta.key) return;
    const repoPath = $currentRepoPath;
    if (!repoPath) return;
    expandingHunkKey = meta.key;
    try {
      if (!fileContextCache.has(meta.filePath)) {
        const targetCommitId = currentCommitId || null;
        const raw = await invoke<string>("cmd_get_file_content", {
          repoPath,
          filePath: meta.filePath,
          commitId: targetCommitId,
          fromIndex: !targetCommitId && isWorkingTreeFile && isStaged,
        });
        const split = raw.split(/\r?\n/);
        if (split.length > 0 && split[split.length - 1] === "") split.pop();
        const nextCache = new Map(fileContextCache);
        nextCache.set(meta.filePath, split);
        fileContextCache = nextCache;
      }
      if (direction === "above") {
        const next = new Map(expandedAbove);
        next.set(meta.key, (next.get(meta.key) ?? 0) + CONTEXT_EXPAND_STEP);
        expandedAbove = next;
      } else {
        const next = new Map(expandedBelow);
        next.set(meta.key, (next.get(meta.key) ?? 0) + CONTEXT_EXPAND_STEP);
        expandedBelow = next;
      }
      selectedLines = new Set();
    } catch (err) {
      toastStore.error(`Couldn't load context for ${meta.filePath}: ${formatError(err)}`);
    } finally {
      if (expandingHunkKey === meta.key) expandingHunkKey = null;
    }
  }

  const details = $derived($graphStore.selectedCommitDetails);

  /**
   * The commit's files, fetched when the graph store does not already hold
   * them.
   *
   * The rail cannot depend on the Graph view having run first. A restored
   * session opens straight onto a persisted commit selection, and any future
   * caller that selects a commit file without going through
   * `graphStore.selectCommit` lands here too — in both cases the store is
   * empty and the rail would silently render nothing, which looks exactly
   * like a commit that touched one file.
   */
  let fetchedFiles = $state<CommitFilesRead | null>(null);
  /** Bumped by Retry so the effect below asks again for a commit whose list failed. */
  let filesRetry = $state(0);
  /** Last commit this effect asked for. A plain `let`, never $state. */
  let fetchedFor: string | null = null;
  let filesGuard: AsyncGuard | null = null;

  $effect(() => {
    const repo = $currentRepoPath;
    const commitId = currentCommitId;
    void filesRetry;
    // Nothing to fetch when there is no commit, when the graph store's
    // details already cover this one, or when a comparison is on screen (its
    // files are the comparison's, read below, not the target commit's own).
    if (!repo || !commitId || compareBase !== null || details?.id === commitId) return;
    if (fetchedFor === commitId) return;
    fetchedFor = commitId;
    filesGuard?.cancel();
    const guard = createAsyncGuard();
    filesGuard = guard;
    void (async () => {
      try {
        const files = await invoke<CommitFileChange[]>("cmd_get_commit_files", {
          repoPath: repo,
          commitId,
        });
        if (!guard.isLive()) return;
        fetchedFiles = { commitId, files, error: null };
      } catch (error) {
        // The rail is an aid, not the content: the diff itself stays as it
        // is. But a failed list is not an empty one, so it is recorded as an
        // error (shown beside the rail, with a retry) rather than cached as
        // "no files" for good.
        if (guard.isLive()) fetchedFiles = { commitId, files: null, error: formatError(error) };
      }
    })();
  });

  $effect(() => () => filesGuard?.cancel());

  /**
   * The comparison's file list, while a comparison is on screen. Read once
   * per pair (and again on Retry); a failed read is recorded as one, never as
   * "these commits differ by nothing".
   */
  let fetchedCompare = $state<
    | { key: string; files: CompareFiles; error: null }
    | { key: string; files: null; error: string }
    | null
  >(null);
  let compareFetchedFor: string | null = null;
  let compareGuard: AsyncGuard | null = null;
  const compareKey = $derived(
    compareBase !== null && currentCommitId
      ? `${compareBase}\u0000${currentCommitId}\u0000${compareMode}`
      : null,
  );

  $effect(() => {
    const repo = $currentRepoPath;
    const key = compareKey;
    const base = compareBase;
    const target = currentCommitId;
    const mode = compareMode;
    void filesRetry;
    if (!repo || !key || !base || !target || compareFetchedFor === key) return;
    compareFetchedFor = key;
    compareGuard?.cancel();
    const guard = createAsyncGuard();
    compareGuard = guard;
    void (async () => {
      try {
        const files = await invoke<CompareFiles>("cmd_get_compare_files", {
          repoPath: repo,
          from: base,
          to: target,
          mode,
        });
        if (guard.isLive()) fetchedCompare = { key, files, error: null };
      } catch (error) {
        if (guard.isLive()) fetchedCompare = { key, files: null, error: formatError(error) };
      }
    })();
  });

  $effect(() => () => compareGuard?.cancel());

  /** The current comparison's read, when it has landed for this pair. */
  const compareRead = $derived(
    compareKey !== null && fetchedCompare?.key === compareKey ? fetchedCompare : null,
  );

  /** The files of the change on screen, from whichever source has them. */
  const commitFiles = $derived.by<CommitFileChange[] | null>(() => {
    if (compareKey !== null) return compareRead?.files?.files ?? null;
    const commitId = $repoStore.selectedCommitId;
    if (!commitId) return null;
    if (details?.id === commitId) return details.changed_files;
    if (fetchedFiles?.commitId === commitId) return fetchedFiles.files;
    return null;
  });

  /** Why the file list of the change on screen is missing, when its read failed. */
  const filesError = $derived(
    compareKey !== null
      ? (compareRead?.error ?? null)
      : fetchedFiles?.commitId === $repoStore.selectedCommitId
        ? (fetchedFiles?.error ?? null)
        : null,
  );

  const filesFailure = $derived(
    filesError
      ? describeFailure(
          { verb: "list", object: compareBase !== null ? "the files of the compared commits" : "the files of this commit" },
          filesError,
        )
      : null,
  );

  function retryCommitFiles(): void {
    fetchedFor = null;
    compareFetchedFor = null;
    filesRetry += 1;
  }

  const rail = $derived(
    buildFileRail({
      // The store's own record of how the selection was made. Inferring it
      // from which ids are set read a range selection (`filePath` holding
      // `from...to`, no commit) as a worktree file, and offered the working
      // tree's files beside a branch comparison.
      selectionKind: $repoStore.selectionKind,
      // Only this change's own file list may be shown: a stale one from the
      // previously selected commit would offer files that are not in the diff
      // on screen.
      commitFiles,
      commitFilesTruncated:
        compareKey !== null
          ? compareRead?.files?.truncated === true
          : details?.files_list_truncated === true,
      commitFilesTotal: compareKey !== null ? 0 : (details?.files_total_count ?? 0),
      statuses: $repoStore.statuses,
    }),
  );
  const position = $derived(
    railPosition(rail, $repoStore.selectedFilePath, $repoStore.selectedIsStaged),
  );
  const prevFile = $derived(
    stepFile(rail, $repoStore.selectedFilePath, $repoStore.selectedIsStaged, -1),
  );
  const nextFile = $derived(
    stepFile(rail, $repoStore.selectedFilePath, $repoStore.selectedIsStaged, 1),
  );

  // --- History tab ----------------------------------------------------------
  // The rows the Graph view draws; `CommitGraphRail` reads the rest (refs,
  // decorations, older pages, the hover card's reads) from the same stores.
  const historyRows = $derived($graphStore.rows);

  const comparingLabel = $derived(
    compareBase !== null && currentCommitId
      ? compareLabel(compareBase, currentCommitId, compareMode, $repoStore.branches)
      : null,
  );
  /** What the rail's change line says is on screen. */
  const changeLabel = $derived.by(() => {
    if (comparingLabel) return comparingLabel;
    const commitId = currentCommitId;
    if (!commitId) {
      return "Uncommitted changes";
    }
    const row = historyRows.find((r) => r.id === commitId || r.id.startsWith(commitId));
    if (row) return commitLabel(row.summary);
    if (details?.id === commitId) return commitLabel(details.summary);
    return shortHash(commitId);
  });

  const reviewCommentBatches = $derived(
    partitionReviewCommentsForAgent(reviewComments, { label: changeLabel }),
  );

  const hasRail = $derived(rail.entries.length > 0 || historyRows.length > 0 || $repoStore.currentPath !== null);

  // A3: layered blast over the files in this change set (no min_rung).
  let changeSetPathsKey = $derived(
    rail.entries
      .map((e) => e.path)
      .sort()
      .join("\0"),
  );

  $effect(() => {
    // Both dependencies are strings compared by value, so a repoStore publish
    // that changed neither the repository nor the change-set's paths does not
    // re-issue the layered walk.
    const repo = $currentRepoPath;
    void changeSetPathsKey;
    untrack(() => {
      const paths = rail.entries.map((e) => e.path);
      changeSetBlastGuard?.cancel();
      if (!repo || paths.length === 0) {
        changeSetBlast = null;
        changeSetBlastLoading = false;
        return;
      }
      const guard = createAsyncGuard();
      const cancelToken = newCodeintelCancelToken();
      changeSetBlastGuard = {
        isLive: () => guard.isLive(),
        cancel: () => {
          guard.cancel();
          void cancelCodeintelQuery(cancelToken);
        },
      };
      changeSetBlastLoading = true;
      const { kept, omitted } = capFanout(paths);
      void getImpactLayeredMany(repo, kept, 800, cancelToken)
        .then((results) => {
          if (!guard.isLive()) return;
          changeSetBlast = composeLayeredImpacts(
            [...results, ...omitted.map(omittedLayeredImpact)],
            paths,
          );
          changeSetBlastLoading = false;
        })
        .catch(() => {
          if (!guard.isLive()) return;
          changeSetBlast = emptyComposedBlast("layered impact request failed");
          changeSetBlastLoading = false;
        });
    });
  });

  $effect(() => () => changeSetBlastGuard?.cancel());

  /**
   * Alt+Arrow steps between files; Alt+PageUp/PageDown between changes.
   *
   * Alt is the modifier because bare arrows scroll the diff and Cmd/Ctrl+Arrow
   * is the OS word/line jump; both are things a reader is doing inside the
   * diff already. Typing targets are excluded so the commit-message box and
   * the search field keep their own arrow behaviour.
   */
  let bracketPrefix: "[" | "]" | null = null;
  let bracketTimer: ReturnType<typeof setTimeout> | null = null;

  function setBracketPrefix(prefix: "[" | "]"): void {
    bracketPrefix = prefix;
    if (bracketTimer !== null) clearTimeout(bracketTimer);
    bracketTimer = setTimeout(() => {
      bracketPrefix = null;
      bracketTimer = null;
    }, 800);
  }

  let pendingDiffGdPrefix = false;
  let pendingDiffGdTimer: ReturnType<typeof setTimeout> | null = null;
  let devmapJumpNotice = $state<{
    kind: "unavailable" | "stale_not_found";
    symbolName: string;
    reason: string;
    busy: boolean;
  } | null>(null);

  async function runDevmapIndexAction(mode: "build" | "refresh"): Promise<void> {
    const repo = $currentRepoPath;
    if (!repo || !devmapJumpNotice || devmapJumpNotice.busy) return;
    const notice = { ...devmapJumpNotice, busy: true };
    devmapJumpNotice = notice;
    try {
      const outcome = mode === "build" ? await buildDevmap(repo) : await refreshDevmap(repo);
      if (outcome.ok) {
        toastStore.success(mode === "build" ? "DevMap index built." : "DevMap index refreshed.");
        devmapJumpNotice = null;
      } else {
        const msg = buildFailureReason(outcome, `Failed to ${mode} DevMap index.`);
        toastStore.error(msg);
        devmapJumpNotice = { ...notice, busy: false, reason: msg };
      }
    } catch (err) {
      const msg = err instanceof Error ? err.message : `Failed to ${mode} DevMap index.`;
      toastStore.error(msg);
      devmapJumpNotice = { ...notice, busy: false, reason: msg };
    }
  }

  function activeDiffOriginLine(): number | undefined {
    const firstSelectedIdx = selectedLines.size > 0 ? Math.min(...selectedLines) : -1;
    if (firstSelectedIdx >= 0 && lines[firstSelectedIdx]) {
      return lines[firstSelectedIdx].newNo ?? lines[firstSelectedIdx].oldNo;
    }
    return undefined;
  }

  async function jumpToDiffSymbol(symbolName: string, originLineNumber?: number): Promise<void> {
    const repo = $currentRepoPath;
    if (!repo || !symbolName) return;
    const currentPath = activeViewedPath ?? currentSection?.path ?? currentFilePath ?? "";
    const result = await resolveSymbolDefinitionResult(repo, symbolName, currentPath);
    if (result.status === "unavailable") {
      devmapJumpNotice = {
        kind: "unavailable",
        symbolName,
        reason: result.reason,
        busy: false,
      };
      return;
    }
    if (result.status === "not_found") {
      if (isStaleSourceFreshness(result.source_freshness)) {
        devmapJumpNotice = {
          kind: "stale_not_found",
          symbolName,
          reason: result.source_freshness.reason || "DevMap index is behind the working tree.",
          busy: false,
        };
      } else {
        devmapJumpNotice = null;
        toastStore.info(`No DevMap definition found for "${symbolName}".`);
      }
      return;
    }

    devmapJumpNotice = null;
    symbolNavigationStore.push({
      repoPath: repo,
      tab: "history",
      section: "diff",
      filePath: currentPath,
      lineNumber: originLineNumber ?? activeDiffOriginLine(),
      symbolName,
      unifiedScroll,
      splitScroll,
      viewMode,
      selectedLines: [...selectedLines],
      sourceFreshness: result.source_freshness,
      staleReason: result.source_freshness.reason ?? null,
    });
    requestReveal(result.definition.filePath, result.definition.line, 1);
    repoStore.setActiveTab("code");
  }

  let peekOpen = $state(false);
  let peekLoading = $state(false);
  let peekSymbolName = $state("");
  let peekResult = $state<SymbolPeekResult | null>(null);
  let peekAnchor = $state<PopoverAnchor | null>(null);
  let peekOriginLine: number | undefined = undefined;
  let peekGuard: AsyncGuard | null = null;

  function closeSymbolPeek(): void {
    peekGuard?.cancel();
    peekGuard = null;
    peekOpen = false;
    peekLoading = false;
  }

  function defaultKeyboardPeekAnchor(): PopoverAnchor {
    const rect = bodyEl?.getBoundingClientRect();
    if (rect) {
      return {
        kind: "point",
        x: Math.round(rect.left + Math.min(220, rect.width * 0.25)),
        y: Math.round(rect.top + Math.min(120, rect.height * 0.2)),
      };
    }
    return { kind: "point", x: 160, y: 160 };
  }

  /**
   * Opens the inline definition peek for `symbolName`. Missing or stale DevMap
   * results also raise the Build / Refresh DevMap notice so the index action
   * stays one click away while the popover explains the state.
   */
  async function peekDiffSymbol(
    symbolName: string,
    anchor: PopoverAnchor = defaultKeyboardPeekAnchor(),
    originLineNumber?: number,
  ): Promise<void> {
    const repo = $currentRepoPath;
    if (!repo || !symbolName) return;
    const currentPath = activeViewedPath ?? currentSection?.path ?? currentFilePath ?? "";
    peekGuard?.cancel();
    const guard = createAsyncGuard();
    peekGuard = guard;
    peekSymbolName = symbolName;
    peekAnchor = anchor;
    peekOriginLine = originLineNumber ?? activeDiffOriginLine();
    peekResult = null;
    peekLoading = true;
    peekOpen = true;

    const resolved = await resolveSymbolDefinitionDetailed(repo, symbolName, currentPath);
    if (!guard.isLive()) return;
    peekResult = resolved;
    peekLoading = false;
    if (resolved.status === "unavailable") {
      devmapJumpNotice = { kind: "unavailable", symbolName, reason: resolved.reason, busy: false };
    } else if (resolved.status === "not_found" && isStaleSourceFreshness(resolved.sourceFreshness)) {
      devmapJumpNotice = {
        kind: "stale_not_found",
        symbolName,
        reason: resolved.sourceFreshness.reason || "DevMap index is behind the working tree.",
        busy: false,
      };
    } else {
      devmapJumpNotice = null;
    }
  }

  function retryDiffSymbolPeek(): void {
    if (!peekSymbolName || !peekAnchor) return;
    void peekDiffSymbol(peekSymbolName, peekAnchor, peekOriginLine);
  }

  function openPeekInCode(resolved: ResolvedSymbolPeek): void {
    const repo = $currentRepoPath;
    const state = $repoStore;
    if (repo) {
      const activeTab = state.activeTab;
      const sourceSection = state.viewSections[activeTab] ?? (activeTab === "history" ? "diff" : null);
      saveDiffReturnBookmark({
        repoPath: repo,
        sourceTab: activeTab,
        sourceSection,
        filePath: activeViewedPath ?? currentSection?.path ?? currentFilePath ?? state.selectedFilePath ?? null,
        commitId: currentCommitId ?? state.selectedCommitId ?? null,
        isStaged,
        unifiedScroll,
        splitScroll,
        viewMode,
      });
      // Also record the origin on the cross-tab return stack so the Code
      // view's Back to Diff bar and Alt+Left restore this exact spot.
      symbolNavigationStore.push({
        repoPath: repo,
        tab: "history",
        section: "diff",
        filePath: activeViewedPath ?? currentSection?.path ?? currentFilePath ?? "",
        lineNumber: peekOriginLine,
        symbolName: resolved.symbolName,
        unifiedScroll,
        splitScroll,
        viewMode,
        selectedLines: [...selectedLines],
        sourceFreshness: resolved.sourceFreshness,
        staleReason: resolved.sourceFreshness.reason ?? null,
      });
    }
    closeSymbolPeek();
    requestReveal(resolved.filePath, resolved.line, 1);
    repoStore.selectFilePath(resolved.filePath);
    repoStore.setActiveTab("code", "explorer");
  }

  function handleDiffTokenClick(event: MouseEvent, line: AnnotatedDiffLine, spanText: string): void {
    if (!(event.metaKey || event.ctrlKey) || event.altKey) return;
    const extracted = extractIdentifierFromPointerEvent(event, spanText);
    if (!extracted) return;
    event.preventDefault();
    event.stopPropagation();
    void peekDiffSymbol(
      extracted.name,
      {
        kind: "point",
        x: event.clientX,
        y: event.clientY + 10,
      },
      line.newNo ?? line.oldNo,
    );
  }

  function activeDiffIdentifier(): string | null {
    const firstSelectedIdx = selectedLines.size > 0 ? Math.min(...selectedLines) : -1;
    if (firstSelectedIdx >= 0 && lines[firstSelectedIdx]) {
      const text = lines[firstSelectedIdx].content.slice(1);
      const ident = pickIdentifierOnLine(text, 1);
      if (ident) return ident;
    }
    if (currentHunkSymbol) return currentHunkSymbol;
    return null;
  }

  // Restore exact diff scroll offsets and selected lines when returning from
  // `FileViewer` via Back to Diff or `Alt+Left`.
  $effect(() => {
    const pending = $symbolNavigationStore.pendingRestore;
    const activeTab = activeViewTab;
    if (!pending || activeTab !== "history" || pending.origin.tab !== "history") return;
    const { nonce, origin } = pending;
    untrack(() => {
      if (origin.viewMode) viewMode = origin.viewMode;
      if (origin.selectedLines) selectedLines = new Set(origin.selectedLines);
      if (typeof origin.unifiedScroll === "number") unifiedScroll = origin.unifiedScroll;
      if (typeof origin.splitScroll === "number") splitScroll = origin.splitScroll;
      if (typeof requestAnimationFrame === "function") {
        requestAnimationFrame(() => {
          if (typeof origin.unifiedScroll === "number") unifiedScroll = origin.unifiedScroll;
          if (typeof origin.splitScroll === "number") splitScroll = origin.splitScroll;
          symbolNavigationStore.consumeRestore(nonce);
        });
      } else {
        symbolNavigationStore.consumeRestore(nonce);
      }
    });
  });

  $effect(() => () => {
    peekGuard?.cancel();
    if (pendingDiffGdTimer !== null) clearTimeout(pendingDiffGdTimer);
  });

  const DIFF_OWNED_ACTIONS = new Set([
    "diff.next_file",
    "diff.prev_file",
    "diff.next_hunk",
    "diff.prev_hunk",
    "diff.stage_line",
    "diff.unstage_line",
    "code.goto_definition",
  ]);

  function runDiffKeyAction(action: string): boolean {
    switch (action) {
      case "diff.next_file":
        stepUnviewed(1);
        return true;
      case "diff.prev_file":
        stepUnviewed(-1);
        return true;
      case "diff.next_hunk":
        stepChange(1);
        return true;
      case "diff.prev_hunk":
        stepChange(-1);
        return true;
      case "diff.stage_line":
        if (!isWorkingTreeFile || isStaged || stagingBlocked || isPatchStaging) return false;
        if (selectedLines.size > 0) void stageSelected(true);
        else if (currentHunk) void stageHunk(currentHunk.index);
        return true;
      case "diff.unstage_line":
        if (!isWorkingTreeFile || !isStaged || stagingBlocked || isPatchStaging) return false;
        if (selectedLines.size > 0) void stageSelected(false);
        else if (currentHunk) void stageHunk(currentHunk.index);
        return true;
      case "code.goto_definition": {
        const ident = activeDiffIdentifier();
        if (ident) {
          void jumpToDiffSymbol(ident);
          return true;
        }
        return false;
      }
      default:
        return false;
    }
  }

  $effect(() => {
    if (typeof window === "undefined") return;
    const onKeymapAction = (rawEvent: Event) => {
      if (rawEvent.defaultPrevented || !isSurfaceShortcutVisible(rootEl)) return;
      const action = (rawEvent as CustomEvent<{ action?: string }>).detail?.action;
      if (action && runDiffKeyAction(action)) {
        rawEvent.preventDefault();
      }
    };
    window.addEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
    return () => window.removeEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
  });

  function onWindowKeydown(event: KeyboardEvent): void {
    // A handler nearer the key (the find box, a popover, a dialog) has already
    // answered it; this one is on the window and must not answer it twice.
    if (event.defaultPrevented) return;
    const macos = isMacOS();
    if (keymapStore.getState().leaderActive || keymapStore.isLeaderTrigger(event, macos)) return;
    if (!isSurfaceShortcutVisible(rootEl)) return;
    const target = event.target as HTMLElement | null;
    const tag = target?.tagName;
    const typing =
      target?.isContentEditable === true ||
      tag === "INPUT" ||
      tag === "TEXTAREA" ||
      tag === "SELECT";
    // Where the diff owns Enter and Escape: nothing focused (the reader just
    // clicked the diff), or focus somewhere inside this pane. Anything else is
    // another surface's key — a dialog's confirm button, a popover.
    const nothingFocused = target === document.body;
    const inPane = target instanceof Node && rootEl?.contains(target) === true;
    const onControl =
      target?.closest?.('button, a, input, textarea, select, [role="button"], [contenteditable="true"]') != null;

    // As a page's pane, ⌘F is the view bar field's (App routes it there).
    if (!searchScope && (event.metaKey || event.ctrlKey) && !event.altKey && event.key.toLowerCase() === "f") {
      if (showingImage) {
        if (!isTextSvgDiff) return;
        svgDiffView = "code";
      }
      event.preventDefault();
      openSearch();
      return;
    }
    if (event.key === "Escape" && searchOpen && !searchScope && (nothingFocused || inPane)) {
      event.preventDefault();
      closeSearch();
      return;
    }
    // Enter steps only from the diff body itself: on a focused button it is
    // that button's activation (Stage Hunk, Close find), and it is the find
    // box's own business inside the box (FindField owns Enter and Escape).
    const enterInDiff =
      searchOpen &&
      event.key === "Enter" &&
      !onControl &&
      (nothingFocused || (target instanceof Node && bodyEl?.contains(target) === true));
    if (event.key === "F3" || enterInDiff) {
      event.preventDefault();
      stepSearch(event.shiftKey ? -1 : 1);
      return;
    }
    if (
      !typing &&
      !onControl &&
      isSurfaceShortcutEligible(rootEl, target) &&
      (nothingFocused || inPane)
    ) {
      if (!event.metaKey && !event.ctrlKey && !event.altKey) {
        if (pendingDiffGdPrefix) {
          const gdSeqHit =
            keymapStore.resolveSequence("g", event, "diff") ??
            keymapStore.resolveSequence("g", event, "view:code");
          if (gdSeqHit?.kind === "unbound") {
            pendingDiffGdPrefix = false;
            if (pendingDiffGdTimer !== null) {
              clearTimeout(pendingDiffGdTimer);
              pendingDiffGdTimer = null;
            }
            event.preventDefault();
            return;
          }
          if (gdSeqHit?.kind === "action" && DIFF_OWNED_ACTIONS.has(gdSeqHit.action)) {
            pendingDiffGdPrefix = false;
            if (pendingDiffGdTimer !== null) {
              clearTimeout(pendingDiffGdTimer);
              pendingDiffGdTimer = null;
            }
            if (runDiffKeyAction(gdSeqHit.action)) {
              event.preventDefault();
            }
            return;
          }
        }
        if (bracketPrefix) {
          const seqHit = keymapStore.resolveSequence(bracketPrefix, event, "diff");
          if (seqHit?.kind === "unbound") {
            bracketPrefix = null;
            event.preventDefault();
            return;
          }
          if (seqHit?.kind === "action" && DIFF_OWNED_ACTIONS.has(seqHit.action)) {
            if (runDiffKeyAction(seqHit.action)) {
              bracketPrefix = null;
              event.preventDefault();
              return;
            }
          }
        }
      }
      const keyHit = keymapStore.resolve(event, "diff", macos);
      if (keyHit?.kind === "unbound") {
        event.preventDefault();
        return;
      }
      if (keyHit?.kind === "action" && DIFF_OWNED_ACTIONS.has(keyHit.action)) {
        if (runDiffKeyAction(keyHit.action)) {
          event.preventDefault();
          return;
        }
      }
    }
    if (event.key === "F12" && !typing && !event.metaKey && !event.ctrlKey && !event.altKey && isSurfaceShortcutEligible(rootEl, target) && (nothingFocused || inPane)) {
      const ident = activeDiffIdentifier();
      if (ident) {
        event.preventDefault();
        void jumpToDiffSymbol(ident);
      }
      return;
    }
    if (
      !event.metaKey &&
      !event.ctrlKey &&
      !event.altKey &&
      !typing &&
      !onControl &&
      isSurfaceShortcutEligible(rootEl, target) &&
      (nothingFocused || inPane)
    ) {
      const lower = event.key.toLowerCase();
      if (lower === "g" && !event.shiftKey && !pendingDiffGdPrefix) {
        pendingDiffGdPrefix = true;
        if (pendingDiffGdTimer !== null) clearTimeout(pendingDiffGdTimer);
        pendingDiffGdTimer = setTimeout(() => {
          pendingDiffGdPrefix = false;
          pendingDiffGdTimer = null;
        }, 600);
        return;
      }
      if (lower === "d" && !event.shiftKey && pendingDiffGdPrefix) {
        pendingDiffGdPrefix = false;
        if (pendingDiffGdTimer !== null) {
          clearTimeout(pendingDiffGdTimer);
          pendingDiffGdTimer = null;
        }
        const ident = activeDiffIdentifier();
        if (ident) {
          event.preventDefault();
          void jumpToDiffSymbol(ident);
        }
        return;
      }
      pendingDiffGdPrefix = false;
      if (event.key === "[" || event.key === "]") {
        setBracketPrefix(event.key);
        return;
      }
      if (lower === "f" && bracketPrefix) {
        const delta = bracketPrefix === "]" ? 1 : -1;
        bracketPrefix = null;
        event.preventDefault();
        stepUnviewed(delta);
        return;
      }
      bracketPrefix = null;
      if (lower === "o") {
        event.preventDefault();
        void openActiveInPreferredEditor();
        return;
      }
      if (lower === "s" && isWorkingTreeFile && !isStaged && !stagingBlocked && !isPatchStaging) {
        event.preventDefault();
        if (selectedLines.size > 0) void stageSelected(true);
        else if (currentHunk) void stageHunk(currentHunk.index);
        return;
      }
      if (lower === "u" && isWorkingTreeFile && isStaged && !stagingBlocked && !isPatchStaging) {
        event.preventDefault();
        if (selectedLines.size > 0) void stageSelected(false);
        else if (currentHunk) void stageHunk(currentHunk.index);
        return;
      }
    } else if (!event.altKey) {
      bracketPrefix = null;
    }
    if (!event.altKey || event.ctrlKey || event.metaKey) return;
    // ⌥H: the rail's History tab, and back. By physical key: on macOS Option+H
    // types "˙", so `event.key` never reads "h".
    if (event.code === "KeyH" && !event.shiftKey) {
      if (typing) return;
      event.preventDefault();
      toggleHistory();
      return;
    }
    if (event.code === "KeyT" && !event.shiftKey && $repoStore.currentPath !== null) {
      if (typing) return;
      event.preventDefault();
      toggleTurns();
      return;
    }
    if (event.key === "PageDown" || event.key === "PageUp") {
      if (typing) return;
      event.preventDefault();
      stepChange(event.key === "PageDown" ? 1 : -1);
      return;
    }
    if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
    if (typing) return;
    const entry = event.key === "ArrowDown" ? nextFile : prevFile;
    if (!entry) return;
    event.preventDefault();
    openRailEntry(entry);
  }

  /**
   * Switches the diff to another commit, and opens one of its files.
   *
   * Selecting the commit alone would leave the pane showing the previous
   * commit's file, so the first changed file is opened with it — the reader
   * asked to look at this change, not to be told it is selected.
   */
  const pickCommitId = createCommitPicker({
    repo: () => $repoStore.currentPath,
    listFiles: (repo, commitId) => invoke<CommitFileChange[]>("cmd_get_commit_files", { repoPath: repo, commitId }),
    cached: (commitId) => (fetchedFiles?.commitId === commitId ? fetchedFiles.files : null),
    remember: (read) => (fetchedFiles = read),
    openFile: (commitId, path) => void repoStore.selectCommitFileDiff(commitId, path),
    openCommit: (commitId) => void repoStore.selectCommitDiff(commitId),
  });

  /** ⌥H and the toolbar's History button: one rule, {@link toggleHistoryView}. */
  function toggleHistory(): void {
    ({ open: railOpen, tab: railTab } = toggleHistoryView({ open: railOpen, tab: railTab }));
  }

  /** ⌥T and the toolbar's Turns button: one rule, {@link toggleTurnsView}. */
  function toggleTurns(): void {
    ({ open: railOpen, tab: railTab } = toggleTurnsView({ open: railOpen, tab: railTab }));
  }

  /** The empty diff's way into History: always lands on it, never toggles away. */
  function showHistory(): void {
    railOpen = true;
    railTab = "history";
  }

  /** Whether the History tab is what the rail is showing right now. */
  const historyShowing = $derived(railOpen && hasRail && railTab === "history");
  /** Whether the Turns tab is what the rail is showing right now. */
  const turnsShowing = $derived(railOpen && hasRail && railTab === "turns");

  /**
   * A diff with nothing in it is where a reader is most likely to be looking
   * for a commit to open, so it offers the graph rather than only describing
   * where else to go. Not offered when History is already beside it.
   */
  const emptyAction = $derived(
    historyRows.length > 0 && !historyShowing
      ? { label: "Browse commit history", icon: GitBranch, onClick: showHistory }
      : undefined,
  );

  /**
   * A commit picked in the History tab. The Files tab comes forward with it:
   * the next question after "which change" is "which file".
   */
  function pickHistoryCommit(commitId: string): void {
    railTab = "files";
    void pickCommitId(commitId);
  }

  /** Two commits picked in the History tab: their direct change, `base..target`. */
  function compareCommits(base: string, target: string): void {
    railTab = "files";
    void repoStore.selectCompareDiff(base, target, "two_dot");
  }

  /** Switches the active comparison between two-dot (`..`) and three-dot (`...`) modes. */
  function switchCompareMode(next: CompareMode): void {
    if (!compareBase || !currentCommitId || next === compareMode) return;
    const path = currentFilePath;
    if (path) void repoStore.selectCompareFileDiff(compareBase, currentCommitId, path, next);
    else void repoStore.selectCompareDiff(compareBase, currentCommitId, next);
  }

  /** Leaves a comparison for its target commit (or branch tip, or working tree). */
  function exitCompare(): void {
    const target = currentCommitId;
    if (!target) return;
    if (/^[0-9a-f]{4,64}$/i.test(target)) {
      void pickCommitId(target);
      return;
    }
    const branch = $repoStore.branches.find((b) => b.name === target || b.name.endsWith(`/${target}`));
    if (branch?.tip_commit_id) {
      void pickCommitId(branch.tip_commit_id);
      return;
    }
    pickWorkingTree();
  }

  /** Reuse the same working-tree preview as the workspace's change counts. */
  function pickWorkingTree(): void {
    railOpen = true;
    railTab = "files";
    void repoStore.previewUncommitted();
  }

  /** Opens a rail entry through whichever command its source requires. */
  function openRailEntry(entry: RailEntry): void {
    const commitId = $repoStore.selectedCommitId;
    if (rail.source === "compare" && commitId && compareBase) {
      void repoStore.selectCompareFileDiff(compareBase, commitId, entry.path, compareMode);
      return;
    }
    if (rail.source === "commit" && commitId) {
      void repoStore.selectCommitFileDiff(commitId, entry.path);
      return;
    }
    void repoStore.selectFileDiff(entry.path, entry.isStaged);
  }

  function lineSelectable(index: number): boolean {
    const line = lines[index];
    return !!line && (line.type === "add" || line.type === "del");
  }

  function toggleLine(index: number) {
    // A selection nobody can act on is a trap: in whitespace mode the bar's
    // stage buttons are off, so no line is offered for selecting at all.
    if (whitespaceView || !lineSelectable(index)) return;
    const next = new Set(selectedLines);
    if (next.has(index)) next.delete(index);
    else next.add(index);
    selectedLines = next;
  }

  function selectRange(from: number, to: number) {
    if (whitespaceView) return;
    const lo = Math.min(from, to);
    const hi = Math.max(from, to);
    const next = new Set<number>();
    for (let i = lo; i <= hi; i++) {
      if (lineSelectable(i)) next.add(i);
    }
    selectedLines = next;
  }

  function onLinePointerDown(index: number, event: PointerEvent) {
    if (whitespaceView || !isWorkingTreeFile || !lineSelectable(index)) return;
    // A drag that starts on the code itself is a TEXT selection, not a
    // line-range selection. Both gestures live on the same row, so the split
    // is by where the pointer went down: the gutter (checkbox, line number,
    // +/- marker) drags a staging range, the text drags a selection. Without
    // this the row's preventDefault below suppresses native selection and the
    // diff stays uncopyable exactly where people copy from most.
    if ((event.target as Element | null)?.closest?.(".gp-diff-text")) return;
    event.preventDefault();
    isDragging = true;
    dragAnchor = index;
    selectedLines = new Set([index]);
    (event.currentTarget as HTMLElement | null)?.setPointerCapture?.(event.pointerId);
  }

  function onLinePointerEnter(index: number) {
    if (!isDragging || dragAnchor === null || !lineSelectable(index)) return;
    selectRange(dragAnchor, index);
  }

  function onLinePointerUp() {
    isDragging = false;
    dragAnchor = null;
  }

  async function toggleSelectedFileStaged() {
    const path = $repoStore.selectedFilePath;
    if (!path) return;
    const outcome = await (isStaged ? repoStore.unstageFile(path) : repoStore.stageFile(path));
    reportFailure(outcome, isStaged ? "Couldn't unstage the file" : "Couldn't stage the file");
  }

  async function discardSelectedFile() {
    const path = $repoStore.selectedFilePath;
    if (!path || !canDiscardSelectedFile) return;
    await confirmAndDiscardFile(path);
  }

  async function stageHunk(hunkIndex: number) {
    if (stagingBlocked || !$repoStore.selectedFilePath) return;
    if (isPatchStaging) return;
    const patch = buildFilePatchForHunk(lines, $repoStore.selectedFilePath, hunkIndex);
    if (!patch) return;
    const repo = $currentRepoPath;
    const unstaging = isStaged;
    localPatchStaging = { repo, kind: unstaging ? "unstage" : "stage" };
    try {
      const outcome = await repoStore.stageSelectivePatch(patch, !unstaging);
      if (
        !reportFailure(
          outcome,
          unstaging ? "Couldn't unstage the hunk" : "Couldn't stage the hunk",
        )
      ) {
        return;
      }
      if ($currentRepoPath === repo) selectedLines = new Set();
    } finally {
      if (localPatchStaging?.repo === repo) localPatchStaging = null;
    }
  }

  async function discardHunk(hunkIndex: number) {
    if (stagingBlocked || isStaged || !isWorkingTreeFile || !$repoStore.selectedFilePath) return;
    const filePath = $repoStore.selectedFilePath;
    const patch = buildFilePatchForHunk(lines, filePath, hunkIndex);
    if (!patch) return;
    // Capture the repository target before the confirmation dialog yields.
    const target = repoStore.captureTarget();
    const confirmed = await askConfirm({
      title: "Discard hunk",
      message: `Discard this unstaged hunk in ${filePath}? A restore snapshot will be saved before modifying the working tree.`,
      confirmLabel: "Discard hunk",
      destructive: true,
    });
    if (!confirmed) return;
    const outcome = await repoStore.discardSelectivePatch(patch, target);
    if (!reportFailure(outcome, "Couldn't discard the hunk")) return;
    selectedLines = new Set();
  }

  /**
   * Copies the selected lines as plain source, without the +/- markers.
   *
   * The markers are diff notation, not part of the code — pasting them into an
   * editor makes the snippet uncompilable, which is the whole reason someone
   * copies a line out of a diff.
   */
  async function copySelectedLines() {
    if (selectedLines.size === 0) return;
    const text = [...selectedLines]
      .sort((a, b) => a - b)
      .map((index) => {
        const line = lines[index];
        if (!line) return "";
        return line.type === "add" || line.type === "del"
          ? line.content.slice(1)
          : line.content;
      })
      .join("\n");
    const copied = await copyText(text);
    if (copied) toastStore.success(`Copied ${selectedLines.size} line${selectedLines.size === 1 ? "" : "s"}`);
    else toastStore.error("Couldn't reach the clipboard");
  }

  async function stageSelected(isStaging: boolean) {
    if (stagingBlocked || isPatchStaging || !$repoStore.selectedFilePath || selectedLines.size === 0) return;
    const patch = buildFilePatchFromLines(lines, $repoStore.selectedFilePath, selectedLines);
    if (!patch) return;
    const repo = $currentRepoPath;
    localPatchStaging = { repo, kind: isStaging ? "stage" : "unstage" };
    try {
      const outcome = await repoStore.stageSelectivePatch(patch, isStaging);
      if (
        !reportFailure(
          outcome,
          isStaging ? "Couldn't stage the selected lines" : "Couldn't unstage the selected lines",
        )
      ) {
        return;
      }
      if ($currentRepoPath === repo) selectedLines = new Set();
    } finally {
      if (localPatchStaging?.repo === repo) localPatchStaging = null;
    }
  }

  async function discardSelected() {
    if (stagingBlocked || isStaged || !isWorkingTreeFile || !$repoStore.selectedFilePath || selectedLines.size === 0) return;
    const filePath = $repoStore.selectedFilePath;
    const count = selectedLines.size;
    const patch = buildFilePatchFromLines(lines, filePath, selectedLines);
    if (!patch) return;
    // Capture the repository target before the confirmation dialog yields.
    const target = repoStore.captureTarget();
    const confirmed = await askConfirm({
      title: "Discard selected lines",
      message: `Discard ${count} selected line${count === 1 ? "" : "s"} in ${filePath}? A restore snapshot will be saved before modifying the working tree.`,
      confirmLabel: "Discard selected",
      destructive: true,
    });
    if (!confirmed) return;
    const outcome = await repoStore.discardSelectivePatch(patch, target);
    if (!reportFailure(outcome, "Couldn't discard the selected lines")) return;
    selectedLines = new Set();
  }

  async function copyPatch(): Promise<void> {
    const text = $repoStore.selectedDiff;
    if (!text) return;
    if (!(await copyText(text))) {
      toastStore.error("Couldn't copy the patch to the clipboard");
      return;
    }
    // A backend cut makes the clipboard text a prefix of the patch. The button
    // already says so before the click; the toast says so after it, because the
    // reader is about to paste it somewhere that will treat it as whole.
    if (cutByBackend) toastStore.warning(`Copied a partial patch — this diff ${backendCutReason}.`);
    copiedPatch = true;
    setTimeout(() => (copiedPatch = false), 1600);
  }

  let selectedGraphRow = $derived.by(() => {
    const id = $repoStore.selectedCommitId;
    if (!id) return null;
    return (
      $graphStore.rows.find((row) => row.id === id) ??
      ($graphStore.selectedCommit?.id === id ? $graphStore.selectedCommit : null)
    );
  });
  let emptyCopy = $derived(
    emptyDiffCopy(
      $repoStore.selectedCommitId !== null && compareBase === null && selectedGraphRow?.is_merge === true,
    )
  );

  let lastBoundsBlock: (ReplacementBlock & { source: AnnotatedDiffLine[] }) | null = null;

  /**
   * Annotates the replacement pairs around one line, once each.
   *
   * Both views call this, so the intra-line pairing they show comes from one
   * pass over one block. Split view used to run its own pairing (last
   * deletion against first addition) over the same shared line objects, and
   * whichever view a reader opened first decided what the other one showed.
   */
  function annotateAround(index: number): void {
    const line = lines[index];
    if (!line) return;
    const cached =
      lastBoundsBlock &&
      lastBoundsBlock.source === lines &&
      index >= lastBoundsBlock.start &&
      index < lastBoundsBlock.end
        ? lastBoundsBlock
        : null;
    const block = cached ?? replacementBlock(lines, index);
    if (!block) return;
    if (!cached) lastBoundsBlock = { source: lines, ...block };
    // Only this row's pair and a bounded halo: a block of thousands of long
    // lines must not run one LCS per pair before its first row paints.
    annotateWordDiffAround(lines, index, block);
  }

  function unifiedRow(index: number): AnnotatedDiffLine | undefined {
    const line = lines[index];
    if (!line) return undefined;
    annotateAround(index);
    return line;
  }

  function splitRow(index: number): SplitRow | undefined {
    const row = splitRows[index];
    if (!row) return undefined;
    if (row.kind === "code") {
      if (row.leftIndex >= 0) annotateAround(row.leftIndex);
      else if (row.rightIndex >= 0) annotateAround(row.rightIndex);
    }
    return row;
  }

  /** Spans for one rendered line, with its search hits marked. */
  function rowSpans(line: AnnotatedDiffLine | undefined, index: number): DiffSpan[] {
    if (!line) return [];
    const text = renderedText(line);
    const hits = matchesByLine.get(index);
    const ranges = hits ? shiftMatches(hits, markerOffset(line), text.length) : [];
    const tokenRev = backendTokenRev;
    const documentTokens = syntaxActive ? backendTokensByLine.get(line) : undefined;
    return spansFor(line, text, languageForLine(index), syntaxActive, ranges, documentTokens, tokenRev);
  }

  /**
   * Whether wrapping is offered at all for this diff.
   *
   * Counted over whichever list is on screen, because split rows pair lines
   * and are therefore fewer than the unified lines they came from.
   */
  let forceWrapOverride = $state(false);
  const wrapAvailable = $derived(renderedRowCount <= WRAP_MAX_LINES);
  /** Wrapping actually in effect — asked for, and either under limit or explicitly overridden. */
  const wrapping = $derived(wordWrap && (wrapAvailable || forceWrapOverride));

  const activeImagePath = $derived(singleSection?.path ?? $repoStore.selectedFilePath);
  const isSingleImageCandidate = $derived(
    isImagePath(activeImagePath) &&
      (singleSection?.binary === true || lines.length === 0 || outline.files.length <= 1),
  );
  const isTextSvgDiff = $derived(
    isSingleImageCandidate &&
      isSvgFile(activeImagePath) &&
      singleSection?.binary !== true &&
      lines.length > 0,
  );
  let showingImage = $derived(
    isSingleImageCandidate && (!isTextSvgDiff || svgDiffView === "visual"),
  );

  /**
   * Two reset keys, not one.
   *
   * `viewSelectionKey` covers what the reader chose — a different file, side of the
   * index, or whitespace mode — and resets scroll with the selection, because
   * a new file starts at its top.
   *
   * `selectedDiffText` covers the diff TEXT changing under a selection that did
   * not: the watcher refetches after an external edit, and a mutation
   * refetches after staging. Line indices are what a patch is built from, so
   * a stale selection would stage lines the reader never picked. It clears
   * the selection and leaves the scroll alone, because the reader has not
   * gone anywhere.
   */
  const viewSelectionKey = $derived(
    [
      $repoStore.selectedFilePath,
      $repoStore.selectedCommitId,
      compareBase ?? "",
      compareBase !== null ? compareMode : "",
      $repoStore.selectedIsStaged,
      $repoStore.selectedIgnoreWhitespace,
    ].join("\u0000"),
  );
  const selectedDiffText = $derived($repoStore.selectedDiff);

  $effect(() => {
    void viewSelectionKey;
    untrack(() => {
      const restored = consumeDiffReturnRestore(
        $currentRepoPath,
        currentFilePath,
        currentCommitId,
      );
      selectedLines = new Set();
      isDragging = false;
      dragAnchor = null;
      if (restored) {
        viewMode = restored.viewMode;
        unifiedScroll = restored.unifiedScroll;
        splitScroll = restored.splitScroll;
      } else {
        unifiedScroll = 0;
        splitScroll = 0;
      }
      forceWrapOverride = false;
      commentComposer = null;
      closeSymbolPeek();
    });
  });

  $effect(() => {
    // Compared by value: the store hands back the same string for an
    // unchanged diff, and an equal refetch is not new content either.
    void selectedDiffText;
    untrack(() => {
      selectedLines = new Set();
      isDragging = false;
      dragAnchor = null;
    });
  });

  /** Toggling layout keeps the reader's place instead of jumping to the top. */
  function setViewMode(next: "unified" | "split"): void {
    if (next === viewMode) return;
    const anchor = topLineIndex;
    viewMode = next;
    const row = next === "split" ? splitRowForLine(splitModel, anchor) : anchor;
    const count = next === "split" ? splitRows.length : lines.length;
    const offset = Math.max(0, row * ROW_HEIGHT);
    if (next === "split") splitScroll = Math.min(offset, Math.max(0, count * ROW_HEIGHT - viewportHeight));
    else unifiedScroll = Math.min(offset, Math.max(0, count * ROW_HEIGHT - viewportHeight));
  }

  let imageBlobKey: string | null = null;
  /** What the current key reads, kept so Retry asks again for exactly that. */
  let imageRequest: {
    key: string;
    repo: string;
    path: string;
    commitId: string | null;
    /** The old side's commit when a comparison is on screen; else the commit's parent. */
    baseId: string | null;
  } | null = null;

  $effect(() => {
    const path = singleSection?.path ?? currentFilePath;
    const repo = $currentRepoPath;
    const commitId = currentCommitId;
    const baseId = compareBase;
    const key =
      showingImage && path && repo
        ? `${repo}\u0000${path}\u0000${commitId ?? ""}\u0000${baseId ?? ""}\u0000${baseId !== null ? compareMode : ""}`
        : null;
    if (key === imageBlobKey) return;
    imageBlobKey = key;
    // The previous file's pictures must not sit under the new file's title
    // while the new ones are read, so every side is cleared the moment the
    // selection changes, not when the next read lands.
    oldImageSide = null;
    newImageSide = null;
    if (!key || !path || !repo) {
      imageRequest = null;
      imageLoading = false;
      return;
    }
    const request = { key, repo, path, commitId: commitId || null, baseId };
    imageRequest = request;
    void loadImageBlobs(request);
  });

  /** One side's read, settled either way: a throw is a reason, not a lost picture. */
  async function readImageSide(
    repo: string,
    path: string,
    commitId: string | null,
  ): Promise<LoadedImageSide> {
    try {
      const blob = await invoke<FileBlob>("cmd_get_file_blob", {
        repoPath: repo,
        filePath: path,
        commitId,
        // Only displayed here, never saved from: skip the digest pass.
        withDigest: false,
      });
      return {
        blob: blob ?? null,
        path,
        readError: null,
      };
    } catch (err) {
      return { blob: null, path, readError: formatError(err) };
    }
  }

  /**
   * Reads both sides, each in its own try so one failing does not discard the
   * other. A reader that lands after the selection moved on is dropped. Both
   * staged states read the same pair (worktree against HEAD): the backend has
   * no index-read mode, so the index is not compared.
   */
  async function loadImageBlobs(request: {
    key: string;
    repo: string;
    path: string;
    commitId: string | null;
    baseId: string | null;
  }): Promise<void> {
    imageLoading = true;
    // A comparison's old side is its base; a commit's is its first parent;
    // the working tree's is HEAD.
    const previousRev = request.baseId ?? (request.commitId ? `${request.commitId}^` : "HEAD");
    const [current, previous] = await Promise.all([
      readImageSide(request.repo, request.path, request.commitId),
      readImageSide(request.repo, request.path, previousRev),
    ]);
    if (imageBlobKey !== request.key) return;
    newImageSide = current;
    oldImageSide = previous;
    imageLoading = false;
  }

  function retryImage(): void {
    if (imageRequest) void loadImageBlobs(imageRequest);
  }

  const pending = $derived($repoStore.selectedDiffPending);
  /** Why the selected diff could not be read; per selection, not the repository's `error`. */
  const diffError = $derived($repoStore.selectedDiffError);
  const diffFailure = $derived(diffError ? describeFailure({ verb: "read", object: "this diff" }, diffError) : null);
  const showEmpty = $derived(!pending && !diffError && lines.length === 0);

  /** Asks again for the selection whose read failed, through the same store call that failed. */
  function retryDiff(): void {
    const {
      selectedCommitId: commitId,
      selectedCompareBase: base,
      selectedCompareMode: mode,
      selectedFilePath: path,
      selectedIsStaged: staged,
      selectionKind,
    } = $repoStore;
    if (selectionKind === "compare" && base && commitId) {
      const activeMode = mode ?? "two_dot";
      if (path) void repoStore.selectCompareFileDiff(base, commitId, path, activeMode);
      else void repoStore.selectCompareDiff(base, commitId, activeMode);
    } else if (commitId && path) void repoStore.selectCommitFileDiff(commitId, path);
    else if (commitId) void repoStore.selectCommitDiff(commitId);
    else if (path) void repoStore.selectFileDiff(path, staged);
  }
</script>

<!-- Root-level: `svelte:window` may not sit inside a block, and the
     shortcuts must work in every body branch. -->
<svelte:window onkeydown={onWindowKeydown} />

<div bind:this={rootEl} class="flex h-full flex-1 flex-col overflow-hidden bg-background text-xs">
  {#if originMaviThread}
    <div
      class="flex shrink-0 items-center gap-2 bg-surface/85 px-3 py-1.5 font-sans text-xs"
      data-testid="diff-mavi-origin-banner"
    >
      <MessageSquare size={13} class="shrink-0 text-accent" aria-hidden="true" />
      <span class="min-w-0 flex-1 truncate text-textMuted">
        Reviewing changes from Mavi thread
        <span class="font-medium text-textPrimary">{originMaviThread.title}</span>
      </span>
      <button
        type="button"
        class="gp-btn shrink-0"
        data-variant="primary"
        data-size="sm"
        data-testid="diff-return-to-mavi-thread"
        onclick={() => void showMaviThread(originMaviThread.key)}
      >
        <ArrowLeft size={12} aria-hidden="true" />
        <span>Return to thread</span>
      </button>
      <button
        type="button"
        class="gp-icon-btn shrink-0"
        data-size="sm"
        aria-label="Dismiss Mavi thread banner"
        title="Dismiss"
        onclick={() => clearDiffMaviOrigin()}
      >
        <X size={12} aria-hidden="true" />
      </button>
    </div>
  {/if}
  <!-- Identity: what is on screen, taken from the diff itself.

       `flex-wrap` is the narrow-pane behaviour, not the normal one. Every
       chip here is `shrink-0`, so below roughly 500px their combined width
       exceeds the row and the tail — the stage button, the impact chip — ran
       off the edge with no scrollbar to reach it. Measured in the impact
       harness at 420px. Wrapping to a second line costs a line only when the
       row genuinely cannot fit, and beats silently amputating the controls.

       This is not the wrap that was removed: that one was a `<p>` of prose
       reflowing its own text at EVERY width. Each item here still refuses to
       wrap internally. -->
  <div
    class="flex shrink-0 select-none flex-wrap items-center gap-x-2 gap-y-1 px-3 py-1.5 font-sans"
  >
    {#if languagePath}
      <LanguageLogo filePath={languagePath} size={15} class="shrink-0" />
    {:else}
      <FileCode size={15} class="shrink-0 text-accent" />
    {/if}
    <button
      type="button"
      class="min-w-0 truncate text-left font-medium text-textPrimary hover:text-accent"
      title={`${title} — click to copy`}
      onclick={() => void copyText(title)}
    >
      {title}
    </button>
    {#if singleSection}
      <span
        class="gp-chip shrink-0 font-mono"
        data-kind="count"
        data-tone={statusTone(sectionStatus(singleSection))}
        title={singleSection.oldPath ? `renamed from ${singleSection.oldPath}` : undefined}
      >
        {sectionStatus(singleSection)}
      </span>
    {/if}
    {#if churn}
      <span class="shrink-0 font-mono text-micro tabular-nums text-textMuted">{churn}</span>
    {/if}
    {#if contentLineCount > 0}
      <span class="shrink-0 text-micro text-textMuted">{contentLineCount.toLocaleString()} lines</span>
    {/if}
    {#if isWorkingTreeFile}
      <span class="gp-chip shrink-0" data-kind="label" data-tone={isStaged ? "ok" : "neutral"}>
        {isStaged ? "Staged" : "Unstaged"}
      </span>
    {/if}
    {#if currentFileDiffCoverage}
      <span
        class="gp-chip shrink-0 font-mono tabular-nums"
        data-kind="label"
        data-tone={diffCoverageTone(currentFileDiffCoverage)}
        data-testid="diff-file-coverage-badge"
        title={diffCoverageBadgeTitle(currentFileDiffCoverage)}
      >
        Cov {diffCoverageBadgeText(currentFileDiffCoverage)}
      </span>
    {/if}
    {#if compareBase !== null && currentCommitId}
      <div
        class="gp-segmented shrink-0 p-0.5!"
        role="group"
        aria-label="Comparison mode"
        data-testid="compare-mode-toggle"
      >
        <button
          type="button"
          class="gp-seg-btn px-1.5! font-mono text-micro"
          aria-pressed={compareMode === "two_dot"}
          data-active={compareMode === "two_dot" ? "true" : "false"}
          title="Direct diff between both refs (two-dot)"
          onclick={() => switchCompareMode("two_dot")}
        >
          2-dot
        </button>
        <button
          type="button"
          class="gp-seg-btn px-1.5! font-mono text-micro"
          aria-pressed={compareMode === "three_dot"}
          data-active={compareMode === "three_dot" ? "true" : "false"}
          title="Changes on target since merge base (three-dot)"
          onclick={() => switchCompareMode("three_dot")}
        >
          3-dot
        </button>
      </div>
    {/if}
    {#if currentFilePath && impactSettled && !impactAvailable}
      <span class="gp-chip shrink-0" data-kind="label" data-tone="unknown" title={impactUnavailableTitle}>
        Impact unavailable
      </span>
    {:else if currentFilePath && impactAvailable && impactEdges > 0}
      <!-- Scope is stated on the chip because the panel below answers the same
           question for the whole change set. Two unlabelled impact numbers on
           one screen read as a contradiction rather than as two scopes.
           The walk qualification rides in the wording ("at least N") instead
           of a separate warning word beside it: same disclosure, one chip. -->
      <span class="gp-chip shrink-0" data-kind="label" data-tone="accent" title={impactEdgesTitle}>
        {hedgedCount(impactEdges, Boolean(impactWalkIncomplete), "caller")}
        <span class="text-faint">· this file</span>
      </span>
    {/if}
    {#if currentFilePath && impactAvailable}
      <RungFilterControl bind:minRung histogram={impactRungs} layeredImpactActive={false} />
    {/if}

    <div class="ml-auto flex shrink-0 items-center gap-2">
      <!-- Step between the files of this commit (or of the working tree)
           without leaving the diff. Disabled rather than wrapping at the
           edges: silently jumping back to the first file reads as a broken
           button, not as the end of a list. -->
      {#if rail.entries.length > 1}
        <div class="flex items-center gap-1">
          <button
            type="button"
            class="gp-icon-btn disabled:opacity-40"
            data-size="sm"
            disabled={!prevFile}
            onclick={() => prevFile && openRailEntry(prevFile)}
            title="Previous file (Alt+↑)"
            aria-label="Previous file"
          >
            <ChevronUp size={13} />
          </button>
          <span class="text-micro tabular-nums text-textMuted">
            {position.index || "–"}/{position.total}
          </span>
          <button
            type="button"
            class="gp-icon-btn disabled:opacity-40"
            data-size="sm"
            disabled={!nextFile}
            onclick={() => nextFile && openRailEntry(nextFile)}
            title="Next file (Alt+↓)"
            aria-label="Next file"
          >
            <ChevronDown size={13} />
          </button>
        </div>
      {/if}

      {#if isWorkingTreeFile}
        {#if canDiscardSelectedFile}
          <button
            type="button"
            onclick={() => void discardSelectedFile()}
            class="gp-btn text-danger"
            data-size="sm"
            title="Discard all uncommitted changes to this file"
          >
            <Undo2 size={13} />
            <span>Discard file</span>
          </button>
        {/if}
        <button
          onclick={() => void toggleSelectedFileStaged()}
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
        >
          <Check size={13} />
          <span>{isStaged ? "Unstage file" : "Stage file"}</span>
        </button>
      {/if}

      {#if $repoStore.statuses.length > 0 && $repoStore.selectedCommitId === null}
        <AgentCommitMenu align="right" />
      {/if}
    </div>
  </div>

  <!-- Controls: how the diff is read. Separated from identity so neither row
       has to shed labels at a narrow width. Wraps for the identity row's
       reason: at a 420px pane the controls measured 694px wide and the
       layout toggles ran off an edge no scrollbar reaches. -->
  <div
    class="flex shrink-0 select-none flex-wrap items-center gap-x-2 gap-y-1 px-3 py-1 font-sans"
  >
    {#if !railOpen && hasRail}
      <button
        type="button"
        class="gp-btn text-textMuted"
        data-size="sm"
        onclick={() => (railOpen = true)}
        title="Show the file list"
      >
        <PanelLeftOpen size={13} />
        Files
      </button>
    {/if}

    <!-- The commit graph's way in from the toolbar. The rail's own History
         tab is only reachable while the rail is open, and ⌥H is invisible
         until someone tells you about it; this is on screen either way. -->
    {#if historyRows.length > 0}
      <button
        type="button"
        class="gp-btn {historyShowing ? PRESSED : 'text-textMuted'}"
        data-size="sm"
        aria-pressed={historyShowing}
        onclick={toggleHistory}
        aria-label="Commit history"
        title="{historyShowing ? 'Back to the file list' : 'Commit history — pick or compare commits'} ({shortcutTextLabel('⌥H', $hostPlatform.os)})"
        data-diff-history-toggle
      >
        <GitBranch size={13} />
        <span class="hidden sm:inline">History</span>
      </button>
    {/if}

    {#if $repoStore.currentPath !== null}
      <button
        type="button"
        class="gp-btn {turnsShowing ? PRESSED : 'text-textMuted'}"
        data-size="sm"
        aria-pressed={turnsShowing}
        onclick={toggleTurns}
        aria-label={extendVisibleLabel("Turns", "— agent checkpoints")}
        title="{turnsShowing ? 'Back to the file list' : 'Agent turn checkpoints'} ({shortcutTextLabel('⌥T', $hostPlatform.os)})"
        data-diff-turns-toggle
      >
        <RotateCcwClock size={13} />
        <span class="hidden sm:inline">Turns</span>
      </button>
      <button
        type="button"
        class="gp-btn {timelineDrawerOpen ? `${PRESSED} font-semibold` : 'text-textMuted'}"
        data-size="sm"
        aria-pressed={timelineDrawerOpen}
        onclick={() => openTimelineDrawer()}
        aria-label="Open Checkpoint Timeline drawer"
        title="Open Checkpoint Timeline drawer with selective file restore and per-repository policy"
        data-testid="diff-checkpoint-timeline-btn"
      >
        <RotateCcwClock size={13} />
        <span class="hidden md:inline">Timeline</span>
      </button>
    {/if}

    {#if !showingImage}
      {#if !searchScope}
      <FindField
        bind:open={searchOpen}
        bind:query={searchQuery}
        bind:caseSensitive={searchCase}
        bind:regex={searchRegex}
        bind:input={searchInput}
        label="Find in this diff"
        placeholder="Find in this diff…"
        shortcut={shortcutTextLabel("⌘F", $hostPlatform.os)}
        status={matchLabel(search, searchIndex)}
        invalid={search.invalid}
        hasMatches={search.matches.length > 0}
        onstep={stepSearch}
        onclose={closeSearch}
      />
      {/if}

      <div class="flex items-center gap-1">
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          onclick={() => stepChange(-1)}
          title="Previous change (Alt+PageUp)"
          aria-label="Previous change"
        >
          <ArrowUpWideNarrow size={13} />
        </button>
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          onclick={() => stepChange(1)}
          title="Next change (Alt+PageDown)"
          aria-label="Next change"
        >
          <ArrowDownWideNarrow size={13} />
        </button>
      </div>
    {/if}

    <div class="ml-auto flex flex-wrap items-center justify-end gap-x-2 gap-y-1">
      {#if isTextSvgDiff}
        <div class="gp-segmented" role="group" aria-label="SVG diff view">
          <button
            type="button"
            onclick={() => (svgDiffView = "visual")}
            aria-pressed={svgDiffView === "visual"}
            data-active={svgDiffView === "visual" ? "true" : "false"}
            data-testid="diff-svg-visual"
            class="gp-seg-btn flex items-center gap-1"
            title="Compare rendered SVG artwork"
          >
            <Eye size={12} />
            <span>Visual</span>
          </button>
          <button
            type="button"
            onclick={() => (svgDiffView = "code")}
            aria-pressed={svgDiffView === "code"}
            data-active={svgDiffView === "code" ? "true" : "false"}
            data-testid="diff-svg-code"
            class="gp-seg-btn flex items-center gap-1"
            title="Compare SVG XML diff and stage hunks"
          >
            <Code size={12} />
            <span>Code</span>
          </button>
        </div>
      {/if}

      {#if !showingImage || isTextSvgDiff}
        <button
          type="button"
          class="gp-btn text-textMuted"
          data-size="sm"
          onclick={copyPatch}
          disabled={!$repoStore.selectedDiff}
          title={cutByBackend
            ? `Copy the first part of this patch — this diff ${backendCutReason}`
            : "Copy the whole patch as unified diff text"}
        >
          {#if copiedPatch}
            <Check size={13} class="text-ok" />
          {:else}
            <Copy size={13} />
          {/if}
          <span class="hidden md:inline">{copiedPatch ? "Copied" : cutByBackend ? "Copy partial patch" : "Copy patch"}</span>
        </button>
      {/if}

      {#if !showingImage}
        <button
          type="button"
          onclick={() => void openActiveInPreferredEditor()}
          disabled={!$currentRepoPath || !(activeViewedPath ?? currentSection?.path ?? currentFilePath)}
          title="Open in preferred editor (O)"
          class="gp-btn text-textMuted"
          data-size="sm"
          data-testid="diff-open-in-editor"
          aria-label="Open in preferred editor"
        >
          <ExternalLink size={13} />
          <span class="hidden md:inline">Editor</span>
        </button>

        <button
          type="button"
          onclick={() => void runDiffPreReview()}
          disabled={!$currentRepoPath || preReviewLoading || showEmpty}
          title="Run an on-demand AI pre-review pass on this diff"
          class="gp-btn border-ok/35 bg-ok/10 text-ok"
          data-size="sm"
          data-testid="diff-run-pre-review"
          aria-label="Run pre-review"
        >
          <ShieldCheck size={13} />
          <span>{preReviewLoading ? "Running pre-review…" : "Run pre-review"}</span>
        </button>

        {#if preReviewResult && !preReviewRailOpen}
          <button
            type="button"
            onclick={() => (preReviewRailOpen = true)}
            class="gp-btn"
            data-size="sm"
            data-testid="diff-open-pre-review-rail"
            title="Show pre-review findings rail"
          >
            <span>Findings ({visiblePreReviewFindings.length})</span>
          </button>
        {/if}

        {#if reviewComments.length > 0}
          <button
            type="button"
            onclick={() => (commentsDrawerOpen = !commentsDrawerOpen)}
            aria-pressed={commentsDrawerOpen}
            class="gp-btn {commentsDrawerOpen ? `${PRESSED} font-semibold` : 'border-accent/35 bg-accent/10 text-accent'}"
            data-size="sm"
            data-testid="diff-review-comments-count"
            title="Show or hide anchored review comments"
          >
            <MessageSquare size={13} />
            <span>{reviewComments.length} comment{reviewComments.length === 1 ? "" : "s"}</span>
          </button>
          <button
            type="button"
            onclick={() => void sendReviewComments("terminal")}
            disabled={sendingReviewComments}
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            data-testid="diff-send-review-comments"
            title="Format anchored review comments and send to the active agent"
          >
            <Send size={13} />
            <span>
              {#if reviewCommentBatches.length > 1}
                Send batch {activeReviewBatchIndex + 1} of {reviewCommentBatches.length} to agent
              {:else}
                Send {reviewComments.length} review comment{reviewComments.length === 1 ? "" : "s"} to agent
              {/if}
            </span>
          </button>
        {/if}

        <button
          type="button"
          onclick={() => (syntaxOn = !syntaxOn)}
          aria-pressed={syntaxActive}
          disabled={!syntaxAvailable}
          title={syntaxAvailable
            ? "Color the code by language"
            : `Syntax coloring is off above ${SYNTAX_MAX_LINES.toLocaleString()} lines — this diff has ${lines.length.toLocaleString()}.`}
          class="gp-btn {syntaxActive ? `${PRESSED} font-semibold` : 'text-textMuted'}"
          data-size="sm"
          aria-label="Toggle syntax coloring"
        >
          <Palette size={13} />
          <span class="hidden md:inline">Syntax</span>
        </button>

        <button
          type="button"
          onclick={() => {
            if (!wrapAvailable) {
              forceWrapOverride = !forceWrapOverride;
              if (forceWrapOverride) wordWrap = true;
            } else {
              wordWrap = !wordWrap;
            }
          }}
          aria-pressed={wrapping}
          title={wrapAvailable
            ? "Wrap long lines"
            : forceWrapOverride
              ? `Word wrap enabled above ${WRAP_MAX_LINES.toLocaleString()} lines (${renderedRowCount.toLocaleString()} rows) — click to pause`
              : `Word wrap paused above ${WRAP_MAX_LINES.toLocaleString()} lines (${renderedRowCount.toLocaleString()} rows) — click to enable anyway`}
          class="gp-btn {wrapping ? `${PRESSED} font-semibold` : 'text-textMuted'}"
          data-size="sm"
          aria-label="Toggle word wrap"
        >
          <TextWrap size={13} />
          <span class="hidden md:inline">Wrap</span>
        </button>

        <label class="flex cursor-pointer items-center gap-1.5 text-meta text-textMuted hover:text-textPrimary">
          <Checkbox
            checked={$repoStore.selectedIgnoreWhitespace}
            onchange={(next) => repoStore.setIgnoreWhitespace(next)}
            ariaLabel="Ignore whitespace-only changes"
          />
          <span class="hidden lg:inline">Ignore whitespace</span>
        </label>

        {#if activeViewedPath && lines.length > 0}
          <label
            class="flex cursor-pointer items-center gap-1.5 text-meta text-textMuted hover:text-textPrimary"
            data-testid="diff-viewed-toggle"
          >
            <Checkbox
              checked={viewedFiles.has(activeViewedPath)}
              onchange={(next) => setFileViewed(activeViewedPath, next)}
              ariaLabel={`Mark ${activeViewedPath} as viewed`}
            />
            <span class="hidden lg:inline">Viewed</span>
          </label>
        {/if}

        <div class="gp-segmented" role="group" aria-label="Diff layout">
          <button
            onclick={() => setViewMode("unified")}
            aria-pressed={viewMode === "unified"}
            data-active={viewMode === "unified" ? "true" : "false"}
            class="gp-seg-btn"
          >
            Unified
          </button>
          <button
            onclick={() => setViewMode("split")}
            aria-pressed={viewMode === "split"}
            data-active={viewMode === "split" ? "true" : "false"}
            class="gp-seg-btn"
          >
            Split
          </button>
        </div>
        <button
          type="button"
          class="gp-icon-btn text-textMuted"
          data-size="sm"
          data-testid="diff-popout-btn"
          title="Pop out DiffViewer into a separate window"
          aria-label="Pop out DiffViewer"
          onclick={() => void openPopoutWindow("diff", $currentRepoPath)}
        >
          <PictureInPicture2 size={13} />
        </button>
      {/if}
    </div>
  </div>

  {#if devmapJumpNotice}
    <div
      class="gp-notice flex shrink-0 items-center justify-between gap-2 font-sans"
      data-tone="warn"
      data-testid="diff-devmap-notice"
      role="status"
    >
      <div class="flex min-w-0 items-center gap-2">
        <TriangleAlert size={13} class="shrink-0" style="color: var(--gp-notice-ink)" />
        <span class="truncate">
          {#if devmapJumpNotice.kind === "unavailable"}
            DevMap unavailable for <code class="font-mono">{devmapJumpNotice.symbolName}</code>: {devmapJumpNotice.reason}
          {:else}
            No definition for <code class="font-mono">{devmapJumpNotice.symbolName}</code> ({devmapJumpNotice.reason})
          {/if}
        </span>
      </div>
      <div class="flex shrink-0 items-center gap-1.5">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-variant="primary"
          data-testid="diff-devmap-action-btn"
          disabled={devmapJumpNotice.busy}
          onclick={() => void runDevmapIndexAction(devmapJumpNotice?.kind === "unavailable" ? "build" : "refresh")}
        >
          {#if devmapJumpNotice.busy}
            {devmapJumpNotice.kind === "unavailable" ? "Building…" : "Refreshing…"}
          {:else}
            {devmapJumpNotice.kind === "unavailable" ? "Build DevMap" : "Refresh DevMap"}
          {/if}
        </button>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-variant="ghost"
          aria-label="Dismiss DevMap notice"
          onclick={() => (devmapJumpNotice = null)}
        >
          Dismiss
        </button>
      </div>
    </div>
  {/if}

  {#if !wrapAvailable && !showingImage && !showEmpty && !pending && !diffError}
    <div
      class="gp-notice flex shrink-0 items-center justify-between gap-2 font-sans"
      data-tone="unknown"
      data-testid="diff-wrap-limit-notice"
      role="status"
    >
      <span>
        {#if wrapping}
          Word wrap is forced on for {renderedRowCount.toLocaleString()} rows (above the {WRAP_MAX_LINES.toLocaleString()}-line windowing cap); scrolling renders all rows.
        {:else}
          Word wrap is paused above {WRAP_MAX_LINES.toLocaleString()} lines ({renderedRowCount.toLocaleString()} rows) to keep virtual scrolling fast.
        {/if}
      </span>
      <button
        type="button"
        class="gp-btn shrink-0"
        data-size="sm"
        data-testid="diff-wrap-override-btn"
        onclick={() => {
          forceWrapOverride = !forceWrapOverride;
          if (forceWrapOverride) wordWrap = true;
        }}
      >
        {wrapping ? "Pause wrap" : "Enable wrap anyway"}
      </button>
    </div>
  {/if}

  {#if secretFindingsTotal > 0 && !showingImage && !showEmpty && !pending && !diffError}
    <div
      class="gp-notice flex shrink-0 items-center gap-2 font-sans"
      data-tone="danger"
      data-testid="diff-secret-warning-banner"
      role="alert"
    >
      <TriangleAlert size={13} class="shrink-0" style="color: var(--gp-notice-ink)" />
      <span>
        Secret scan flagged {secretFindingsTotal} {secretFindingsTotal === 1 ? "line" : "lines"}{secretRulesSummary ? ` (${secretRulesSummary})` : ""}. Remove credentials before committing or sending to AI.{secretFindingsTotal > secretFindings.length ? ` Showing first ${secretFindings.length} line badges.` : ""}
      </span>
    </div>
  {/if}

  {#if truncatedSource}
    <div class="gp-notice flex shrink-0 items-center gap-2 font-sans" data-tone="warn" role="status">
      <TriangleAlert size={13} class="shrink-0" style="color: var(--gp-notice-ink)" />
      <span>
        {#if cutByBackend}
          <!-- The backend says WHY. This asserted "larger than we read in one
               go" for every backend cut, including a diff the engine failed to
               read to the end — which sends the reader after the wrong remedy. -->
          This diff {backendCutReason} — showing the first
          {contentLineCount.toLocaleString()} lines. Open individual files from the
          rail to see the rest. Staging is disabled here because a partial diff
          would stage less than these rows show.
        {:else}
          Diff exceeds {MAX_RENDER_LINES.toLocaleString()} lines — showing the first {MAX_RENDER_LINES.toLocaleString()}. Use the filter bar or open specific files instead of one massive commit.
        {/if}
      </span>
    </div>
  {/if}

  <!-- The frame is constant: the rail and the toolbars survive an empty diff,
       an image, and a pending fetch. Before this, each of those replaced the
       whole pane, so a clean merge or a `.png` left the reader with no way to
       reach the next file except by leaving for the Graph. -->
  {#if filesError}
    <div class="gp-notice flex shrink-0 items-center gap-2 font-sans" data-tone="unknown" role="status">
      <TriangleAlert size={13} class="shrink-0" style="color: var(--gp-notice-ink)" />
      <span class="min-w-0 truncate">
        {filesFailure?.headline}
        {filesFailure?.detail ?? ""}
      </span>
      <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={retryCommitFiles}>Try again</button>
    </div>
  {/if}
  <div class="relative flex min-h-0 flex-1 overflow-hidden">
    {#if railOpen && hasRail}
      <DiffFileRail
        {rail}
        currentPath={$repoStore.selectedFilePath}
        currentIsStaged={$repoStore.selectedIsStaged}
        {changeLabel}
        comparing={comparingLabel}
        onExitCompare={exitCompare}
        previewMarkers={$previewMarkers}
        viewedPaths={viewedFiles}
        bind:collapseViewed
        commentCounts={reviewCommentsByFile}
        onOpen={openRailEntry}
        onDiscard={(entry) => void confirmAndDiscardFile(entry.path)}
        onCollapse={() => (railOpen = false)}
        width={railWidth}
        onResize={(next) => (railWidth = next)}
        bind:tab={railTab}
      >
        {#snippet history()}
          <CommitGraphRail
            consumer="diff-history"
            idPrefix="diff-history"
            width={railWidth}
            selectedCommitId={$repoStore.selectedCommitId}
            {compareBase}
            onOpenCommit={pickHistoryCommit}
            onCompare={compareCommits}
            onExitCompare={exitCompare}
            onPickWorkingTree={pickWorkingTree}
          />
        {/snippet}
        {#snippet turns()}
          <LazyMount
            load={loadTurnCheckpointsPanel}
            name="Agent turn checkpoints"
            props={{
              repoPath: $repoStore.currentPath,
              onOpenTimeline: openTimelineDrawer,
              onRestored: handleTurnCheckpointRestored,
              onCompare: compareCommits,
            }}
          />
        {/snippet}
      </DiffFileRail>
    {/if}

    <div class="flex min-w-0 flex-1 flex-col">
      {#if rewindBanner && rewindBanner.repoPath === $repoStore.currentPath}
        <div
          class="flex shrink-0 items-center justify-between gap-2 bg-surface/85 px-3 py-1.5 font-sans text-micro"
          role="status"
          data-testid="turn-rewind-undo-banner"
        >
          <div class="flex items-center gap-2 min-w-0">
            <CheckCircle2 size={14} class="text-ok shrink-0" />
            <span class="min-w-0 truncate text-text">
              Rewound to
              <span class="font-mono text-accent">#{shortHash(rewindBanner.commit)}</span>
              {#if rewindBanner.label}
                <span class="text-textMuted"> ({rewindBanner.label})</span>
              {/if}
            </span>
            <span class="shrink-0 font-mono text-textMuted">
              · {rewindBanner.restoredFiles} {rewindBanner.restoredFiles === 1 ? "file" : "files"} restored
            </span>
          </div>
          <div class="flex items-center gap-1.5 shrink-0">
            {#if rewindUndoError}
              <span class="text-danger truncate max-w-[220px]" role="alert" title={rewindUndoError}>
                {rewindUndoError}
              </span>
            {/if}
            <button
              type="button"
              class="gp-btn text-micro!"
              data-size="sm"
              disabled={rewindUndoing}
              title="Revert to {rewindBanner.opSnapshotRef}"
              onclick={() => void handleUndoRewind()}
              data-testid="turn-rewind-undo-btn"
            >
              {rewindUndoing ? "Undoing…" : "Undo rewind"}
            </button>
            <button
              type="button"
              class="gp-icon-btn"
              aria-label="Dismiss rewind banner"
              title="Dismiss"
              disabled={rewindUndoing}
              onclick={() => {
                rewindBanner = null;
                rewindUndoError = null;
              }}
              data-testid="turn-rewind-dismiss-btn"
            >
              <X size={12} />
            </button>
          </div>
        </div>
      {/if}
      {#if rail.entries.length > 0}
        <div class="mx-3 mt-2 shrink-0">
          <!-- Named by its scope, because the header chip answers the same
               question for the open file alone. The count is the whole changed
               set; seeds the fan-out cap skipped come back as unavailable seeds,
               so the summary reports them rather than quietly shrinking. -->
          <BlastRadiusPanel
            blast={changeSetBlast}
            loading={changeSetBlastLoading}
            title={rail.entries.length === 1
              ? "Blast radius · 1 changed file"
              : `Blast radius · all ${rail.entries.length} changed files`}
            bind:open={blastOpen}
          />
        </div>
      {/if}
      <!-- Where you are, when the file's own header has scrolled away. -->
      {#if currentSection && !showingImage && !showEmpty && !pending && !diffError && (outline.files.length > 1 || currentHunk)}
        <div
          class="flex shrink-0 select-none items-center gap-2 px-3 py-0.5 font-sans text-micro text-textMuted"
        >
          {#if currentSection.path}
            <span class="min-w-0 truncate font-medium text-textPrimary/80">{currentSection.path}</span>
          {/if}
          {#if currentHunk}
            <span class="shrink-0 font-mono text-faint">{currentHunk.header}</span>
            {#if currentHunkSymbol}
              <span class="min-w-0 truncate font-mono text-accent">{currentHunkSymbol}</span>
              {#if currentHunkCounts}
                <span class="gp-chip shrink-0 px-1.5! py-0! text-micro!" data-tone="neutral" data-testid="diff-symbol-pills" title="DevMap callers / callees for {currentHunkSymbol}">
                  ↓{currentHunkCounts.callers} ↑{currentHunkCounts.callees}{currentHunkCounts.incomplete ? "+" : ""}
                </span>
              {/if}
              <!-- The symbol this hunk changes, as a symptom: which commit
                   since the last known good could have broken it. -->
              <button
                type="button"
                class="gp-btn shrink-0"
                data-variant="ghost"
                data-size="inline"
                onclick={() => openSuspectsFor(currentHunkSymbol)}
                title="Find suspects for {currentHunkSymbol}: which commit since the last known good could have broken it"
                aria-label="Find suspects for {currentHunkSymbol}"
              >suspects</button>
            {:else if currentHunk.heading}
              <span class="min-w-0 truncate font-mono text-faint">{currentHunk.heading}</span>
            {/if}
          {/if}
          <span class="ml-auto shrink-0 font-mono tabular-nums text-faint">
            {churnSummary(currentSection.additions, currentSection.deletions)}
          </span>
        </div>
      {/if}

      <!-- `aria-busy` on the region, not on the message: a reader that has
           landed inside the diff needs to be told the content under it is
           being replaced, and a spinner is a picture of nothing to a screen
           reader. -->
      <div bind:this={bodyEl} class="relative flex min-h-0 flex-1" aria-busy={pending}>
        {#if pending}
          <div
            class="flex flex-1 flex-col items-center justify-center gap-3 px-6 text-meta text-textMuted font-sans"
            role="status"
          >
            <span>Reading the diff…</span>
            <div class="w-full max-w-md" aria-hidden="true">
              <Skeleton variant="code-lines" count={8} />
            </div>
          </div>
        {:else if diffError}
          <div class="flex flex-1 items-center justify-center px-4 font-sans">
            <div class="gp-notice flex items-center gap-2" data-tone="unknown" role="alert">
              <TriangleAlert size={13} class="shrink-0" style="color: var(--gp-notice-ink)" />
              <span class="min-w-0">
                {diffFailure?.headline}
                {diffFailure?.detail ?? ""}
              </span>
              <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={retryDiff}>Try again</button>
            </div>
          </div>
        {:else if showingImage}
          <!-- Deferred: only an image diff reaches this pane, so it does not
               belong in the chunk every launch parses. Mounted inside the
               frame rather than in place of it, so the rail and the file
               stepper survive a `.png` the way they survive an empty diff. -->
          <LazyMount
            load={loadImageDiffViewer}
            name="The image comparison view"
            props={{
              filePath: singleSection?.path ?? $repoStore.selectedFilePath ?? "image",
              oldSrc,
              newSrc,
              status: imageStatus,
              error: imageError,
              oldError,
              newError,
              canvas: effectiveImageCanvas,
              onCanvasChange: (next: ImageDiffCanvas) => {
                imageCanvasOverride = next;
              },
              onRetry: retryImage,
            }}
          />
        {:else if showEmpty}
          <div class="flex flex-1 items-center justify-center">
            <EmptyState icon={FileCode} title={emptyCopy.title} hint={emptyCopy.hint} action={emptyAction} />
          </div>
        {:else if viewMode === "unified"}
          <VirtualList
            items={lines}
            rowHeight={ROW_HEIGHT}
            virtualize={true}
            variableHeight={wrapping}
            overscan={OVERSCAN}
            contentWidth={!wrapping}
            bind:scrollTop={unifiedScroll}
            class="flex-1 min-h-0 font-mono"
          >
            {#snippet row(_, index)}
              {@const line = unifiedRow(index)}
              {#if line}
                {@render unifiedLine(line, index)}
              {/if}
            {/snippet}
          </VirtualList>
        {:else}
          <VirtualList
            items={splitRows}
            rowHeight={ROW_HEIGHT}
            virtualize={true}
            variableHeight={wrapping}
            overscan={OVERSCAN}
            contentWidth={!wrapping}
            bind:scrollTop={splitScroll}
            class="flex-1 min-h-0 font-mono"
          >
            {#snippet row(_, index)}
              {@const item = splitRow(index)}
              {#if item}
                {@render splitLine(item)}
              {/if}
            {/snippet}
          </VirtualList>
        {/if}

        <!-- Minimap: ticks, file boundaries and the viewport band, all
             projected from the list actually on screen. -->
        {#if ticks.length > 0 && !showingImage && !showEmpty && !pending && !diffError}
          <!-- svelte-ignore a11y_no_static_element_interactions -->
          <!-- Justified: pointer-only by design, and marked presentation so
               assistive tech skips it. Everything it does has a keyboard
               route — Alt+PageUp/PageDown step changes, the list itself
               scrolls, and the file list jumps between files. -->
          <div
            class="group/rail relative h-full w-3 shrink-0 cursor-pointer select-none overflow-hidden bg-surface hover:w-4"
            title="Diff map — click or drag to navigate"
            role="presentation"
            onpointerdown={(e) => {
              (e.currentTarget as HTMLElement).setPointerCapture?.(e.pointerId);
              onMinimapPointer(e);
            }}
            onpointermove={(e) => {
              if (e.buttons === 1) onMinimapPointer(e);
            }}
          >
            {#if band}
              <div
                class="pointer-events-none absolute inset-x-0 rounded-sm bg-accent/15 ring-1 ring-inset ring-accent/40"
                style="top: {band.topPct}%; height: {band.heightPct}%;"
              ></div>
            {/if}
            {#each ticks as tick (tick.key)}
              <div
                class="pointer-events-none absolute left-0.5 right-0.5 rounded-sm {toneClass(tick.tone)}"
                style="top: {tick.topPct}%; height: {tick.heightPct}%;"
              ></div>
            {/each}
            {#each marks as mark, i (i)}
              <div
                class="pointer-events-none absolute inset-x-0 h-px bg-textPrimary/40"
                style="top: {mark}%;"
              ></div>
            {/each}
          </div>
        {/if}

        {#if preReviewRailOpen}
          <div class="w-80 shrink-0 min-h-0 overflow-hidden">
            <PreReviewRail
              result={preReviewResult}
              loading={preReviewLoading}
              error={preReviewError}
              selectedFindingId={selectedPreReviewFindingId}
              dismissedIds={dismissedPreReviewIds}
              promotedIds={promotedPreReviewIds}
              onSelectFinding={jumpToPreReviewFinding}
              onPromoteFinding={promoteDiffPreReviewFinding}
              onDismissFinding={dismissDiffPreReviewFinding}
              onCollapse={() => (preReviewRailOpen = false)}
              onRetry={() => void runDiffPreReview()}
            />
          </div>
        {/if}
      </div>
    </div>
  </div>

  <!-- Selected pre-review finding inline detail card -->
  {#if selectedPreReviewFinding}
    <div class="shrink-0 bg-surface/60 px-3 py-2" data-testid="diff-inline-pre-review-card">
      <div class="max-w-2xl">
        <PreReviewFindingCard
          finding={selectedPreReviewFinding}
          promoted={promotedPreReviewIds.has(selectedPreReviewFinding.id)}
          onPromote={promoteDiffPreReviewFinding}
          onDismiss={dismissDiffPreReviewFinding}
        />
      </div>
    </div>
  {/if}

  <!-- Anchored comment composer -->
  {#if commentComposer}
    <ReviewCommentComposer
      target={commentComposer}
      bind:note={commentDraftNote}
      onSubmit={submitReviewComment}
      onCancel={() => (commentComposer = null)}
    />
  {/if}

  <CheckpointTimelineDrawer
    open={timelineDrawerOpen}
    repoPath={$repoStore.currentPath}
    branchName={$repoStore.currentBranch}
    initialTurnId={timelineInitialTurnId}
    onClose={() => (timelineDrawerOpen = false)}
  />

  <!-- Review comments drawer across files -->
  {#if commentsDrawerOpen && reviewComments.length > 0}
    <ReviewCommentsDrawer
      comments={reviewComments}
      label={changeLabel}
      sending={sendingReviewComments}
      activeBatchIndex={activeReviewBatchIndex}
      onSelectBatch={(idx) => (activeReviewBatchIndex = idx)}
      onSend={(target, batchIndex) => void sendReviewComments(target, batchIndex)}
      onUpdate={(id, note) => reviewCommentsStore.update(reviewScopeKey, id, note)}
      onRemove={(id) => reviewCommentsStore.remove(reviewScopeKey, id)}
      onClear={() => {
        reviewCommentsStore.clearScope(reviewScopeKey);
        commentsDrawerOpen = false;
      }}
      onJump={jumpToReviewComment}
      drawerTestId="diff-review-comments-drawer"
      sendTestId="diff-drawer-send-review-comments"
      maviTestId="diff-send-review-comments-mavi"
      maviLabel={targetMaviThread ? "Send to active thread" : "Send to Mavi"}
      maviTitle={targetMaviThread
        ? `Send review comments to "${targetMaviThread.title}"`
        : "Open Mavi composer with review comments"}
    />
  {/if}

  <!-- Selection bar: only the action that applies to this side of the index. -->
  {#if selectedLines.size > 0 && (isWorkingTreeFile || !showingImage)}
    <div
      class="flex shrink-0 items-center justify-between bg-surface p-2.5 font-sans text-xs shadow-pop"
    >
      <span class="font-mono text-meta text-textMuted">
        {selectedLines.size} line{selectedLines.size === 1 ? "" : "s"} selected
      </span>
      <div class="flex items-center gap-2">
        <button onclick={() => (selectedLines = new Set())} class="gp-btn" data-size="sm">
          Clear
        </button>
        <button
          type="button"
          onclick={openCommentForSelection}
          class="gp-btn"
          data-size="sm"
          data-testid="diff-selection-comment-btn"
          title="Add an anchored review comment for the selected lines"
        >
          <MessageSquarePlus size={12} />
          <span>Comment</span>
        </button>
        <button onclick={copySelectedLines} class="gp-btn" data-size="sm" title="Copy the selected lines without their diff markers">
          <Copy size={12} />
          <span>Copy</span>
        </button>
        {#if isWorkingTreeFile}
          {#if isStaged}
            <button
              onclick={() => stageSelected(false)}
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              disabled={stagingBlocked || isPatchStaging}
              aria-busy={isPatchStaging}
              title={isPatchStaging ? "Unstaging…" : stagingBlockedReason}
            >
              <Check size={12} />
              <span>{isPatchStaging ? "Unstaging…" : `Unstage selected (${selectedLines.size})`}</span>
            </button>
          {:else}
            <button
              type="button"
              onclick={() => void discardSelected()}
              class="gp-btn"
              data-variant="danger"
              data-size="sm"
              disabled={stagingBlocked}
              title={stagingBlockedReason ?? "Discard selected lines from working tree"}
              data-testid="diff-discard-selected-btn"
            >
              <Trash size={12} />
              <span>Discard selected ({selectedLines.size})</span>
            </button>
            <button
              onclick={() => stageSelected(true)}
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              disabled={stagingBlocked || isPatchStaging}
              aria-busy={isPatchStaging}
              title={isPatchStaging ? "Staging…" : stagingBlockedReason}
            >
              <Check size={12} />
              <span>{isPatchStaging ? "Staging…" : `Stage selected (${selectedLines.size})`}</span>
            </button>
          {/if}
        {/if}
      </div>
    </div>
  {/if}

  <SymbolPeekPopover
    open={peekOpen}
    repoPath={$currentRepoPath ?? ""}
    symbolName={peekSymbolName}
    anchor={peekAnchor}
    loading={peekLoading}
    result={peekResult}
    onClose={closeSymbolPeek}
    onOpenInCode={openPeekInCode}
    onRetry={retryDiffSymbolPeek}
  />
</div>

<!-- ---------------------------------------------------------------------- -->
<!-- Row snippets                                                            -->
<!-- ---------------------------------------------------------------------- -->

{#snippet code(line: AnnotatedDiffLine, index: number)}
  <!-- `gp-diff-text` is what makes the code selectable and what
       `onLinePointerDown` looks for to tell a text drag from a line-range
       drag. Both layouts render through this one snippet, so the marker
       cannot be present on some rows and missing on others. -->
  <span class="gp-diff-text min-w-0 {wrapping ? 'whitespace-pre-wrap wrap-break-word' : 'whitespace-pre'}"
    >{#each rowSpans(line, index) as span}<!-- Justified: Cmd/Ctrl+click navigates to symbol definition without adding thousands of tab stops. --><!-- svelte-ignore a11y_no_static_element_interactions --><!-- svelte-ignore a11y_click_events_have_key_events --><span
        class="{span.match
          ? ''
          : span.changed
            ? 'text-textPrimary'
            : syntaxActive
              ? tokenClass(span.token)
              : ''} {span.changed
          ? line.type === 'del'
            ? 'gp-diff-word-del rounded-sm bg-danger/25 ring-1 ring-danger/40 font-semibold'
            : 'gp-diff-word-add rounded-sm bg-ok/25 ring-1 ring-ok/40 font-semibold'
          : ''} {span.match
          ? activeMatch?.lineIndex === index
            ? 'rounded-sm bg-warn text-onWarn'
            : 'rounded-sm bg-warn/30 text-textPrimary'
          : ''} {span.token === 'variable' || span.token === 'property' || span.token === 'type' || span.token === 'function' ? 'hover:underline decoration-accent/50' : ''}"
        onclick={(e) => handleDiffTokenClick(e, line, span.text)}>{span.text}</span
      >{/each}</span
  >
{/snippet}

{#snippet stageBox(index: number)}
  <button
    onclick={(e) => {
      e.stopPropagation();
      toggleLine(index);
    }}
    onpointerdown={(e) => e.stopPropagation()}
    class="flex h-3.5 w-3.5 shrink-0 select-none items-center justify-center rounded border {selectedLines.has(
      index,
    )
      ? 'border-accent bg-accent text-onAccent'
      : 'border-edge hover:border-accent'}"
    disabled={whitespaceView}
    title={whitespaceView
      ? stagingBlockedReason
      : selectedLines.has(index)
        ? "Deselect line"
        : "Select line for patch staging"}
    aria-label={selectedLines.has(index) ? "Deselect line" : "Select line for patch staging"}
  ></button>
{/snippet}

{#snippet unifiedLine(line: AnnotatedDiffLine, index: number)}
  {@const selected = selectedLines.has(index)}
  {@const secretRule = secretRuleByLine.get(line)}
  {@const tint =
    line.type === "add"
      ? "bg-ok/15"
      : line.type === "del"
        ? "bg-danger/15"
        : line.type === "hdr" || line.type === "meta"
          ? "bg-surfaceHover/70"
          : line.type === "binary"
            ? "bg-warn/10"
            : ""}
  <div
    class="group/diffrow flex w-full {wrapping ? 'items-start' : 'items-center'} {tint} {selected
      ? 'ring-1 ring-inset ring-accent/60'
      : secretRule
        ? 'ring-1 ring-inset ring-danger/60'
        : ''} {line.type === 'add' ? 'hover:bg-ok/25' : line.type === 'del' ? 'hover:bg-danger/25' : 'hover:bg-surfaceHover/40'}"
    style={wrapping ? `min-height: ${ROW_HEIGHT}px` : `height: ${ROW_HEIGHT}px`}
    role="presentation"
    onpointerdown={(e) => onLinePointerDown(index, e)}
    onpointerenter={() => onLinePointerEnter(index)}
    onpointerup={onLinePointerUp}
  >
    <!-- The gutter is pinned, so scrolling a long line sideways does not take
         the line numbers with it. The outer span is opaque and the tint rides
         on top of it: a sticky layer with a 12%-alpha background lets the code
         scroll visibly underneath the numbers. -->
    <span class="sticky left-0 flex shrink-0 self-stretch bg-background" style="z-index: {LAYERS.STICKY}">
      <span class="flex select-none items-center gap-1 self-stretch px-2 {tint}">
        {#if isWorkingTreeFile}
          {#if line.type === "add" || line.type === "del"}
            {@render stageBox(index)}
          {:else}
            <span class="w-3.5 shrink-0"></span>
          {/if}
        {/if}
        {#if line.type === "add" || line.type === "del" || line.type === "ctx"}
          {@const rowComments = lineCommentCount(index)}
          {@const rowFindings = linePreReviewFindings(index)}
          {#if rowFindings.length > 0}
            {@const topFinding = rowFindings[0]}
            <button
              type="button"
              onclick={(e) => {
                e.stopPropagation();
                jumpToPreReviewFinding(topFinding);
                preReviewRailOpen = true;
              }}
              onpointerdown={(e) => e.stopPropagation()}
              class="flex h-3.5 shrink-0 items-center justify-center rounded px-1 font-sans text-micro font-semibold {topFinding.severity === 'critical' || topFinding.severity === 'high'
                ? 'bg-danger/20 text-danger'
                : topFinding.severity === 'medium'
                  ? 'bg-accent/20 text-accent'
                  : 'bg-surfaceHover text-textMuted'}"
              data-testid="diff-line-pre-review-marker"
              aria-label={`${severityLabel(topFinding.severity)} pre-review finding: ${topFinding.title}`}
              title={`${severityLabel(topFinding.severity)}: ${topFinding.title}`}
            >
              {severityLabel(topFinding.severity).slice(0, 1)}{rowFindings.length > 1 ? rowFindings.length : ""}
            </button>
          {/if}
          <button
            type="button"
            onclick={(e) => {
              e.stopPropagation();
              openCommentForLine(index);
            }}
            onpointerdown={(e) => e.stopPropagation()}
            class="flex h-3.5 min-w-3.5 shrink-0 items-center justify-center rounded px-0.5 text-micro {rowComments > 0
              ? 'bg-accent/20 text-accent opacity-100'
              : 'opacity-0 group-hover/diffrow:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15'}"
            data-testid="diff-line-comment-btn"
            aria-label="Add review comment on line"
            title={rowComments > 0 ? `${rowComments} anchored comment(s) — click to add another` : "Add review comment on this line"}
          >
            {#if rowComments > 0}
              <span class="font-mono text-micro leading-none">{rowComments}</span>
            {:else}
              <MessageSquarePlus size={10} />
            {/if}
          </button>
        {/if}
        <span
          class="shrink-0 text-right text-micro tabular-nums text-textMuted"
          style="width: {gutterDigits}ch">{line.oldNo ?? ""}</span
        >
        <span
          class="shrink-0 text-right text-micro tabular-nums text-textMuted"
          style="width: {gutterDigits}ch">{line.newNo ?? ""}</span
        >
        {#if showDiffCoverageColumn}
          {@const covPath = languagePathForLine(outline, index, currentFilePath)}
          {@const covHits = line.type === "add" ? diffLineHits(covPath, line.newNo) : undefined}
          <span
            class={hitBadgeClass(covHits)}
            data-testid={covHits !== undefined ? "diff-line-coverage-badge" : undefined}
            title={covHits === undefined
              ? undefined
              : covHits > 0
                ? `Covered changed line (${covHits} hits)`
                : "Uncovered changed line (0 hits)"}
          >
            {covHits === undefined ? "" : covHits > 0 ? `${covHits}×` : "0"}
          </span>
        {/if}
        <span
          class="w-2 shrink-0 text-center font-semibold {line.type === 'add'
            ? 'text-ok'
            : line.type === 'del'
              ? 'text-danger'
              : 'text-transparent'}"
          >{line.type === "add" ? "+" : line.type === "del" ? "-" : " "}</span
        >
        {#if secretRule}
          <span
            class="inline-flex shrink-0 items-center gap-0.5 rounded bg-danger/20 px-1 font-sans text-micro font-semibold text-danger"
            data-testid="diff-secret-badge"
            title={`Secret detected: ${secretRule}`}
          >
            <TriangleAlert size={10} class="shrink-0" />
            <span>{secretRule}</span>
          </span>
        {/if}
      </span>
    </span>

    {#if line.type === "hdr" && line.content.startsWith("@@")}
      {@const hunkMeta = expandedDiff.hunkMetaByHeaderLine.get(line)}
      <span class="flex min-w-0 flex-1 items-center gap-2 pr-3 text-meta text-textMuted">
        <span class="truncate font-mono">{line.content}</span>
        {#if canExpandContext && hunkMeta}
          {#if hunkMeta.canExpandAbove > 0}
            <button
              type="button"
              onclick={() => void expandHunkContext(hunkMeta, "above")}
              disabled={expandingHunkKey === hunkMeta.key}
              data-testid="diff-expand-above"
              aria-label={formatLabelInName(`+${Math.min(CONTEXT_EXPAND_STEP, hunkMeta.canExpandAbove)}`, "expand context above hunk")}
              title={`Expand ${Math.min(CONTEXT_EXPAND_STEP, hunkMeta.canExpandAbove)} context lines above`}
              class="gp-btn shrink-0 px-1.5! font-sans text-micro"
              data-size="sm"
              data-variant="ghost"
            >
              ↑ +{Math.min(CONTEXT_EXPAND_STEP, hunkMeta.canExpandAbove)}
            </button>
          {/if}
          {#if hunkMeta.canExpandBelow}
            <button
              type="button"
              onclick={() => void expandHunkContext(hunkMeta, "below")}
              disabled={expandingHunkKey === hunkMeta.key}
              data-testid="diff-expand-below"
              aria-label={formatLabelInName(`+${hunkMeta.canExpandBelowCount !== null ? Math.min(CONTEXT_EXPAND_STEP, hunkMeta.canExpandBelowCount) : CONTEXT_EXPAND_STEP}`, "expand context below hunk")}
              title="Expand context lines below"
              class="gp-btn shrink-0 px-1.5! font-sans text-micro"
              data-size="sm"
              data-variant="ghost"
            >
              ↓ +{hunkMeta.canExpandBelowCount !== null ? Math.min(CONTEXT_EXPAND_STEP, hunkMeta.canExpandBelowCount) : CONTEXT_EXPAND_STEP}
            </button>
          {/if}
        {/if}
        {#if isWorkingTreeFile}
          <span class="ml-auto flex shrink-0 items-center gap-1">
            {#if !isStaged}
              <button
                type="button"
                onclick={() => void discardHunk(index)}
                disabled={stagingBlocked}
                title={stagingBlockedReason ?? "Discard this hunk from working tree"}
                data-testid="diff-discard-hunk-btn"
                class="gp-btn shrink-0 px-2! font-sans text-micro text-danger hover:bg-danger/10"
                data-size="sm"
                data-variant="ghost"
              >
                Discard hunk
              </button>
            {/if}
            <button
              onclick={() => stageHunk(index)}
              disabled={stagingBlocked || isPatchStaging}
              aria-busy={isPatchStaging}
              title={isPatchStaging ? (isStaged ? "Unstaging…" : "Staging…") : stagingBlockedReason}
              class="gp-btn shrink-0 px-2! font-sans text-micro" data-size="sm"
              data-variant="ghost"
            >
              {isPatchStaging ? (isStaged ? "Unstaging…" : "Staging…") : isStaged ? "Unstage hunk" : "Stage hunk"}
            </button>
          </span>
        {/if}
      </span>
    {:else if line.type === "meta" && line.content.startsWith("diff --git ")}
      {@const section = sectionAt(outline, index)}
      <span class="flex min-w-0 flex-1 items-center gap-2 pr-3 font-sans text-meta">
        {#if section?.path}
          {@const sectionDiffCov = diffFileForPath(section.path)}
          <LanguageLogo filePath={section.path} size={12} class="shrink-0" />
          <span class="truncate font-semibold text-textPrimary">{section.path}</span>
          {#if section.oldPath}
            <span class="shrink-0 text-micro text-textMuted">← {section.oldPath}</span>
          {/if}
          <span class="ml-auto flex shrink-0 items-center gap-2">
            <label class="flex cursor-pointer items-center gap-1 font-sans text-micro text-textMuted hover:text-textPrimary" data-testid="diff-file-viewed-toggle">
              <Checkbox
                checked={viewedFiles.has(section.path)}
                onchange={(next) => setFileViewed(section.path, next)}
                ariaLabel={`Mark ${section.path} as viewed`}
              />
              <span>Viewed</span>
            </label>
            <span class="font-mono text-micro tabular-nums text-textMuted">
              {churnSummary(section.additions, section.deletions)}
            </span>
            {#if sectionDiffCov}
              <span
                class="gp-chip shrink-0 font-mono tabular-nums"
                data-kind="label"
                data-tone={diffCoverageTone(sectionDiffCov)}
                data-testid="diff-section-coverage-badge"
                title={diffCoverageBadgeTitle(sectionDiffCov)}
              >
                {diffCoverageBadgeText(sectionDiffCov)}
              </span>
            {/if}
          </span>
        {:else}
          <span class="truncate font-mono text-textMuted">{line.content}</span>
        {/if}
      </span>
    {:else if line.type === "meta"}
      <span class="min-w-0 pr-3 text-micro italic text-faint whitespace-pre">{line.content}</span>
    {:else if line.type === "binary"}
      <span class="flex min-w-0 items-center gap-2 pr-3 text-meta text-warn">
        <span class="shrink-0 rounded-sm bg-warn/20 px-1 font-sans">Binary</span>
        <span class="whitespace-pre">{line.content}</span>
      </span>
    {:else if line.type === "hdr"}
      <span class="min-w-0 pr-3 text-meta text-textMuted whitespace-pre">{line.content}</span>
    {:else}
      <span
        class="min-w-0 pr-3 {line.type === 'add'
          ? 'text-textPrimary'
          : line.type === 'del'
            ? 'text-textPrimary'
            : 'text-textPrimary/80'}"
      >
        {@render code(line, index)}
      </span>
    {/if}
  </div>
{/snippet}

{#snippet splitSide(
  line: AnnotatedDiffLine | null,
  index: number,
  side: "old" | "new",
)}
  {@const selected = index >= 0 && selectedLines.has(index)}
  {@const secretRule = line ? secretRuleByLine.get(line) : undefined}
  <!-- No sticky gutter here, deliberately: both columns share one horizontal
       scrollbar (which is what keeps the two sides aligned), and two gutters
       pinned to the same scrollport edge would stack on top of each other.
       Unified is the view for reading long lines, and it pins its gutter. -->
  {@const tint =
    !line
      ? "bg-surfaceHover/25"
      : line.type === "add"
        ? "bg-ok/15"
        : line.type === "del"
          ? "bg-danger/15"
          : ""}
  <div
    class="group/diffrow flex min-w-0 flex-1 {wrapping ? 'items-start' : 'items-center'} {tint} {selected
      ? 'ring-1 ring-inset ring-accent/60'
      : secretRule
        ? 'ring-1 ring-inset ring-danger/60'
        : ''}"
    role="presentation"
    onpointerdown={(e) => index >= 0 && onLinePointerDown(index, e)}
    onpointerenter={() => index >= 0 && onLinePointerEnter(index)}
    onpointerup={onLinePointerUp}
  >
    <span class="flex shrink-0 select-none items-center gap-1 self-stretch bg-surfaceHover/30 px-2">
      {#if isWorkingTreeFile}
        {#if line && (line.type === "add" || line.type === "del") && index >= 0}
          {@render stageBox(index)}
        {:else}
          <span class="w-3.5 shrink-0"></span>
        {/if}
      {/if}
      {#if line && (line.type === "add" || line.type === "del" || line.type === "ctx") && index >= 0}
        {@const rowComments = lineCommentCount(index)}
        <button
          type="button"
          onclick={(e) => {
            e.stopPropagation();
            openCommentForLine(index);
          }}
          onpointerdown={(e) => e.stopPropagation()}
          class="flex h-3.5 min-w-3.5 shrink-0 items-center justify-center rounded px-0.5 text-micro {rowComments > 0
            ? 'bg-accent/20 text-accent opacity-100'
            : 'opacity-0 group-hover/diffrow:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15'}"
          aria-label="Add review comment on line"
          title={rowComments > 0 ? `${rowComments} anchored comment(s) — click to add another` : "Add review comment on this line"}
        >
          {#if rowComments > 0}
            <span class="font-mono text-micro leading-none">{rowComments}</span>
          {:else}
            <MessageSquarePlus size={10} />
          {/if}
        </button>
      {/if}
      <span
        class="shrink-0 text-right text-micro tabular-nums text-textMuted"
        style="width: {gutterDigits}ch"
        >{(side === "old" ? line?.oldNo : line?.newNo) ?? ""}</span
      >
      {#if side === "new" && showDiffCoverageColumn}
        {@const covPath = index >= 0 ? languagePathForLine(outline, index, currentFilePath) : currentFilePath}
        {@const covHits = line?.type === "add" ? diffLineHits(covPath, line.newNo) : undefined}
        <span
          class={hitBadgeClass(covHits)}
          data-testid={covHits !== undefined ? "diff-line-coverage-badge" : undefined}
          title={covHits === undefined
            ? undefined
            : covHits > 0
              ? `Covered changed line (${covHits} hits)`
              : "Uncovered changed line (0 hits)"}
        >
          {covHits === undefined ? "" : covHits > 0 ? `${covHits}×` : "0"}
        </span>
      {/if}
      <span
        class="w-2 shrink-0 text-center font-semibold {line?.type === 'add'
          ? 'text-ok'
          : line?.type === 'del'
            ? 'text-danger'
            : 'text-transparent'}"
        >{line?.type === "add" ? "+" : line?.type === "del" ? "-" : " "}</span
      >
      {#if secretRule}
        <span
          class="inline-flex shrink-0 items-center gap-0.5 rounded bg-danger/20 px-1 font-sans text-micro font-semibold text-danger"
          data-testid="diff-secret-badge"
          title={`Secret detected: ${secretRule}`}
        >
          <TriangleAlert size={10} class="shrink-0" />
          <span>{secretRule}</span>
        </span>
      {/if}
    </span>
    {#if line}
      <span
        class="min-w-0 flex-1 pr-2 {line.type === 'add'
          ? 'text-textPrimary'
          : line.type === 'del'
            ? 'text-textPrimary'
            : 'text-textPrimary/80'}"
      >
        {@render code(line, index)}
      </span>
    {/if}
  </div>
{/snippet}

{#snippet splitLine(row: SplitRow)}
  {#if row.kind === "span"}
    <!-- Chrome spans both columns. It used to fill the left and leave the
         right blank, which put a column-height hole beside every file header
         and made the two sides look misaligned when they were not. -->
    <div
      class="flex w-full items-center gap-2 bg-surfaceHover/70 px-3 {wrapping ? 'items-start' : ''}"
      style={wrapping ? `min-height: ${ROW_HEIGHT}px` : `height: ${ROW_HEIGHT}px`}
    >
      {#if row.line.type === "meta" && row.line.content.startsWith("diff --git ")}
        {@const section = sectionAt(outline, row.index)}
        {#if section?.path}
          {@const sectionDiffCov = diffFileForPath(section.path)}
          <LanguageLogo filePath={section.path} size={12} class="shrink-0" />
          <span class="truncate font-sans text-meta font-semibold text-textPrimary">{section.path}</span>
          <span class="ml-auto flex shrink-0 items-center gap-2">
            <label class="flex cursor-pointer items-center gap-1 font-sans text-micro text-textMuted hover:text-textPrimary" data-testid="diff-file-viewed-toggle">
              <Checkbox
                checked={viewedFiles.has(section.path)}
                onchange={(next) => setFileViewed(section.path, next)}
                ariaLabel={`Mark ${section.path} as viewed`}
              />
              <span>Viewed</span>
            </label>
            <span class="font-mono text-micro tabular-nums text-textMuted">
              {churnSummary(section.additions, section.deletions)}
            </span>
            {#if sectionDiffCov}
              <span
                class="gp-chip shrink-0 font-mono tabular-nums"
                data-kind="label"
                data-tone={diffCoverageTone(sectionDiffCov)}
                data-testid="diff-section-coverage-badge"
                title={diffCoverageBadgeTitle(sectionDiffCov)}
              >
                {diffCoverageBadgeText(sectionDiffCov)}
              </span>
            {/if}
          </span>
        {:else}
          <span class="truncate text-meta text-textMuted">{row.line.content}</span>
        {/if}
      {:else if row.line.type === "hdr" && row.line.content.startsWith("@@")}
        {@const hunkMeta = expandedDiff.hunkMetaByHeaderLine.get(row.line)}
        <span class="truncate text-meta text-textMuted">{row.line.content}</span>
        {#if canExpandContext && hunkMeta}
          {#if hunkMeta.canExpandAbove > 0}
            <button
              type="button"
              onclick={() => void expandHunkContext(hunkMeta, "above")}
              disabled={expandingHunkKey === hunkMeta.key}
              data-testid="diff-expand-above"
              aria-label={formatLabelInName(`+${Math.min(CONTEXT_EXPAND_STEP, hunkMeta.canExpandAbove)}`, "expand context above hunk")}
              title={`Expand ${Math.min(CONTEXT_EXPAND_STEP, hunkMeta.canExpandAbove)} context lines above`}
              class="gp-btn shrink-0 px-1.5! font-sans text-micro"
              data-size="sm"
              data-variant="ghost"
            >
              ↑ +{Math.min(CONTEXT_EXPAND_STEP, hunkMeta.canExpandAbove)}
            </button>
          {/if}
          {#if hunkMeta.canExpandBelow}
            <button
              type="button"
              onclick={() => void expandHunkContext(hunkMeta, "below")}
              disabled={expandingHunkKey === hunkMeta.key}
              data-testid="diff-expand-below"
              aria-label={formatLabelInName(`+${hunkMeta.canExpandBelowCount !== null ? Math.min(CONTEXT_EXPAND_STEP, hunkMeta.canExpandBelowCount) : CONTEXT_EXPAND_STEP}`, "expand context below hunk")}
              title="Expand context lines below"
              class="gp-btn shrink-0 px-1.5! font-sans text-micro"
              data-size="sm"
              data-variant="ghost"
            >
              ↓ +{hunkMeta.canExpandBelowCount !== null ? Math.min(CONTEXT_EXPAND_STEP, hunkMeta.canExpandBelowCount) : CONTEXT_EXPAND_STEP}
            </button>
          {/if}
        {/if}
        {#if isWorkingTreeFile}
          <span class="ml-auto flex shrink-0 items-center gap-1">
            {#if !isStaged}
              <button
                type="button"
                onclick={() => void discardHunk(row.index)}
                disabled={stagingBlocked}
                title={stagingBlockedReason ?? "Discard this hunk from working tree"}
                data-testid="diff-discard-hunk-btn"
                class="gp-btn shrink-0 px-2! font-sans text-micro text-danger hover:bg-danger/10"
                data-size="sm"
                data-variant="ghost"
              >
                Discard hunk
              </button>
            {/if}
            <button
              onclick={() => stageHunk(row.index)}
              disabled={stagingBlocked || isPatchStaging}
              aria-busy={isPatchStaging}
              title={isPatchStaging ? (isStaged ? "Unstaging…" : "Staging…") : stagingBlockedReason}
              class="gp-btn shrink-0 px-2! font-sans text-micro" data-size="sm"
              data-variant="ghost"
            >
              {isPatchStaging ? (isStaged ? "Unstaging…" : "Staging…") : isStaged ? "Unstage hunk" : "Stage hunk"}
            </button>
          </span>
        {/if}
      {:else if row.line.type === "binary"}
        <span class="shrink-0 rounded-sm bg-warn/20 px-1 font-sans text-micro">Binary</span>
        <span class="truncate text-meta text-warn">{row.line.content}</span>
      {:else}
        <span class="truncate text-micro italic text-faint">{row.line.content}</span>
      {/if}
    </div>
  {:else}
    <div
      class="flex w-full"
      style={wrapping ? `min-height: ${ROW_HEIGHT}px` : `height: ${ROW_HEIGHT}px`}
    >
      {@render splitSide(row.left, row.leftIndex, "old")}
      {@render splitSide(row.right, row.rightIndex, "new")}
    </div>
  {/if}
{/snippet}
