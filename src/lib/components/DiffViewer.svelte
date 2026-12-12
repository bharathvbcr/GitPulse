<script lang="ts" module>
  // One cache per app: re-parses only when selectedDiff's string identity
  // changes, so unrelated store publications cost O(1) and the exact parsed
  // row objects survive (keeping memoized word-diff segments attached).
  import { createParseCache, type AnnotatedDiffLine } from "../diff/wordDiff";
  import { parseHunkHeaderNumbers } from "../diff/patchBuilder";
  import { hostPlatform } from "../stores/platformStore";
  import { shortcutTextLabel } from "../ui/platformCopy";
  import { get } from "svelte/store";
  import { densityStore } from "../stores/densityStore";
  import { interfaceStore } from "../stores/interfaceStore";
  import { rowHeight, scaledRowHeight } from "../ui/density";
  import { isSurfaceShortcutEligible, isSurfaceShortcutVisible } from "../ui/shortcutGuards";
  import {
    CONTEXT_EXPAND_STEP,
    expandDiffLinesWithContext,
    MAX_RENDER_LINES,
    SYNTAX_MAX_LINES,
    WRAP_MAX_LINES,
    type HunkExpansionMeta,
  } from "./CoreDiffView.svelte";

  export { CONTEXT_EXPAND_STEP, expandDiffLinesWithContext, type HunkExpansionMeta };

  const parseCache = createParseCache();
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
  import type { CompareFiles } from "../diff/compareTypes";
  import CommitGraphRail from "./CommitGraphRail.svelte";
  import { formatError } from "../ui/formatError";
  import { invoke } from "../ipc/invoke";
  import {
    ArrowDownWideNarrow,
    ArrowUpWideNarrow,
    Check,
    ChevronDown,
    ChevronUp,
    Code,
    Copy,
    ExternalLink,
    Eye,
    FileCode,
    GitBranch,
    History,
    MessageSquare,
    AlertTriangle,
    Palette,
    PanelLeftOpen,
    PictureInPicture2,
    Send,
    Trash2,
    WrapText,
  } from "@lucide/svelte";
  import { openPopoutWindow } from "../windowing/popout";
  import LazyMount from "./LazyMount.svelte";
  import FindField from "./FindField.svelte";
  import CoreDiffView, { type CoreCommentDraft } from "./CoreDiffView.svelte";
  import { pageSearchScope, registerPageSearch } from "../search/pageSearch.svelte";
  // Only an image diff reaches this pane; it does not belong in the chunk
  // every launch parses.
  const loadImageDiffViewer = () => import("./ImageDiffViewer.svelte");
  import type { ImageDiffCanvas } from "./ImageDiffViewer.svelte";
  const loadTurnCheckpointsPanel = () => import("./TurnCheckpointsPanel.svelte");
  import EmptyState from "./EmptyState.svelte";
  import Checkbox from "./Checkbox.svelte";
  import Skeleton from "./Skeleton.svelte";
  import { describeFailure } from "../ui/copy/describeFailure";
  import LanguageLogo from "./LanguageLogo.svelte";
  import {
    emptyDiffCopy,
    isImagePath,
  } from "../diff/wordDiff";
  import {
    isSvgFile,
    svgBlobToPreviewResult,
    type SvgCanvasSurface,
  } from "../files/svgPreview";
  import {
    buildFilePatchForHunk,
    buildFilePatchFromLines,
    type FilePatch,
  } from "../diff/patchBuilder";
  import {
    buildSplitRows,
    lineForSplitRow,
    splitRowForLine,
  } from "../diff/rowModel";
  import {
    buildOutline,
    churnSummary,
    hunkAt,
    outlineLanguagePath,
    outlineTitle,
    sectionAt,
    sectionStatus,
  } from "../diff/outline";
  import {
    findMatches,
    firstMatchFrom,
    matchLabel,
    stepMatch,
    type LineMatch,
  } from "../text/lineSearch";
  import {
    getImpactAtRung,
    getImpactLayeredMany,
    getNeighbors,
    cancelCodeintelQuery,
    newCodeintelCancelToken,
    symbolsForFile,
  } from "../codeintel/client";
  import {
    extractIdentifierAt,
    pickIdentifierOnLine,
    resolveSymbolDefinition,
  } from "../codeintel/inlineNavigation";
  import { requestReveal } from "../files/revealRequests";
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
  import type { CodeintelRung, CodeintelRungHistogram } from "../codeintel/types";
  import BlastRadiusPanel from "./BlastRadiusPanel.svelte";
  import RungFilterControl from "./RungFilterControl.svelte";
  import AgentCommitMenu from "./AgentCommitMenu.svelte";
  import { copyText } from "../desktop/clipboard";
  import { openInPreferredEditor, reportEditorFailure } from "../desktop/openInEditor";
  import { sendToAgentFromPage } from "../terminal/sendFromPage";
  import { composeMaviThread } from "../mavi/navigate";
  import { stepUnviewedFile, viewedFilesStore } from "../diff/viewedFiles";
  import {
    dispatchReviewCommentsToAgent,
    reviewCommentsStore,
  } from "../diff/reviewComments";
  import { toastStore } from "../stores/toastStore";
  import { KEYMAP_ACTION_EVENT, keymapStore } from "../stores/keymapStore";
  import { isMacOS } from "../platform";
  import { reportFailure } from "../stores/mutationOutcome";

  // Fixed row geometry keeps the virtualized window math trivial and lets a
  // half-million-line agent diff render exactly like a twenty-line one.
  // Row height follows both Density and UI font scale so zoomed code never clips.
  let ROW_HEIGHT = $derived(
    scaledRowHeight(rowHeight("diff", $densityStore), Math.round(($interfaceStore.uiFontScale || 1) * 100)),
  );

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
  let copiedPatch = $state(false);
  let coreDiff = $state<ReturnType<typeof CoreDiffView>>();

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
  let impactAvailable = $state(true);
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
  /** The comparison's base while one is on screen; a primitive, so effects re-run only when it moves. */
  const compareBase = $derived(
    $repoStore.selectionKind === "compare" ? $repoStore.selectedCompareBase : null,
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
      impactAvailable = true;
      impactReason = null;
      impactWalkIncomplete = null;
      impactRungs = null;
      return;
    }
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
        impactReason = summarizeWalkIncomplete([res.reason]) ?? res.reason ?? null;
        impactEdges = res.available ? res.total : 0;
        impactWalkIncomplete = summarizeWalkIncomplete([res.walk_incomplete]);
        impactRungs = res.rungs ?? null;
      })
      .catch(() => {
        if (!guard.isLive()) return;
        impactEdges = 0;
        impactAvailable = false;
        impactReason = "impact request failed";
        impactWalkIncomplete = null;
        impactRungs = null;
      });
  });

  $effect(() => () => impactGuard?.cancel());

  let allLines = $derived(parseCache.parse($repoStore.selectedDiff));
  // Two independent cuts, one meaning. The backend caps what it reads at its
  // payload budget; this view caps what it renders. Either one makes the rows
  // on screen a prefix, and every consequence — the notice, the staging
  // lockout — follows from that fact rather than from which cut caused it.
  let cutByBackend = $derived($repoStore.selectedDiffTruncated);
  /** Falls back to the cause-neutral phrasing rather than inventing one. */
  let backendCutReason = $derived(
    $repoStore.selectedDiffTruncationReason ?? "is incomplete",
  );
  let cutByRenderer = $derived(allLines.length > MAX_RENDER_LINES);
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
  let stagingBlockedReason = $derived(
    whitespaceView
      ? "Turn off Ignore whitespace to stage — this view hides whitespace-only changes"
      : truncatedSource
        ? "Partial data — the diff is truncated, so staging would silently stage less than this hunk shows"
        : undefined,
  );
  let baseLines = $derived(cutByRenderer ? allLines.slice(0, MAX_RENDER_LINES) : allLines);
  let fileContextCache = $state<Map<string, readonly string[]>>(new Map());
  let expandedAbove = $state<Map<string, number>>(new Map());
  let expandedBelow = $state<Map<string, number>>(new Map());
  let expandingHunkKey = $state<string | null>(null);

  $effect(() => {
    void allLines;
    untrack(() => {
      if (fileContextCache.size > 0) fileContextCache = new Map();
      if (expandedAbove.size > 0) expandedAbove = new Map();
      if (expandedBelow.size > 0) expandedBelow = new Map();
      expandingHunkKey = null;
    });
  });

  let expandedDiff = $derived(
    expandDiffLinesWithContext(baseLines, currentFilePath, fileContextCache, expandedAbove, expandedBelow),
  );
  let lines = $derived(expandedDiff.lines);
  // Only add/del/ctx rows are diff lines: hdr/meta/binary are chrome, so the
  // "N lines" stat means what a diff reader expects it to mean (and an empty
  // parse — no rows at all — reaches the EmptyState branch).
  let contentLineCount = $derived(
    lines.reduce(
      (count, line) =>
        line.type === "add" || line.type === "del" || line.type === "ctx" ? count + 1 : count,
      0
    )
  );

  /**
   * What this diff is about, read from the diff itself.
   *
   * The header used to print `selectedFilePath` whatever the body held, so a
   * commit-wide or worktree-wide diff was labelled with the last file the
   * reader had clicked — its name, its language icon, its line count — above
   * a body showing something else entirely.
   */
  const outline = $derived(buildOutline(lines));
  const languagePath = $derived(outlineLanguagePath(outline, $repoStore.selectedFilePath));
  const title = $derived(
    outlineTitle(
      outline,
      $repoStore.selectedFilePath ||
        (compareBase && $repoStore.selectedCommitId
          ? `compare ${compareLabel(compareBase, $repoStore.selectedCommitId)}`
          : $repoStore.selectedCommitId
            ? `commit ${$repoStore.selectedCommitId.slice(0, 8)}`
            : "Diff"),
    ),
  );
  const churn = $derived(churnSummary(outline.additions, outline.deletions));
  const singleSection = $derived(outline.files.length === 1 && !outline.headerless ? outline.files[0] : null);
  const activeViewedPath = $derived(singleSection?.path ?? currentFilePath);

  const splitModel = $derived(buildSplitRows(lines));
  const splitRows = $derived(splitModel.rows);
  const renderedRowCount = $derived(viewMode === "split" ? splitRows.length : lines.length);

  const syntaxAvailable = $derived(lines.length <= SYNTAX_MAX_LINES);
  const syntaxActive = $derived(syntaxOn && syntaxAvailable);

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

  const search = $derived(
    searchOpen && searchQuery.trim()
      ? findMatches(
          { length: lines.length, at: (i: number) => renderedText(lines[i]) },
          searchQuery,
          { caseSensitive: searchCase, regex: searchRegex },
        )
      : { matches: [] as LineMatch[], truncated: false, invalid: false },
  );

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

  /** A toolbar toggle that is on: the accent edge, fill and ink. */
  const PRESSED = "border-accent bg-accent/10 text-accent";
  /** The chip tone for a file's status letter: a letter always rides with it. */
  function statusTone(code: string): "ok" | "danger" | "info" | "warn" {
    return code === "A" ? "ok" : code === "D" ? "danger" : code === "R" ? "info" : "warn";
  }

  // --- scrolling -----------------------------------------------------------

  let unifiedScroll = $state(0);
  let splitScroll = $state(0);
  let bodyEl = $state<HTMLElement>();
  /** The whole pane: what the window-level Escape and Enter rules are scoped to. */
  let rootEl = $state<HTMLElement>();

  const activeScroll = $derived(viewMode === "split" ? splitScroll : unifiedScroll);

  /** Topmost rendered row, as an index into the source line list. */
  const topLineIndex = $derived.by(() => {
    const row = Math.floor(activeScroll / ROW_HEIGHT);
    return viewMode === "split" ? lineForSplitRow(splitModel, row) : Math.min(row, Math.max(0, lines.length - 1));
  });

  /** Scrolls so a source line is centred, in whichever view is on screen. */
  function scrollToLine(lineIndex: number): void {
    coreDiff?.scrollToLine(lineIndex);
  }

  function stepChange(delta: 1 | -1): void {
    coreDiff?.stepChange(delta);
  }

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
        ? [repo, section.path, commitId ?? "", compareBase ?? "", head, String(index), ...section.hunks.map((h) => h.header)].join("\u0000")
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

  const viewedScopeKey = $derived(
    `${$currentRepoPath ?? ""}\u0000${currentCommitId ?? ""}\u0000${compareBase ?? ""}\u0000${isStaged ? "1" : "0"}`,
  );
  const viewedFiles = $derived(new Set($viewedFilesStore[viewedScopeKey] ?? []));
  let collapseViewed = $state(false);

  function setFileViewed(path: string, viewed: boolean): void {
    viewedFilesStore.setViewed(viewedScopeKey, path, viewed);
  }

  const reviewScopeKey = $derived(
    `diff:${$currentRepoPath ?? ""}\u0000${currentCommitId ?? ""}\u0000${compareBase ?? ""}`,
  );
  const reviewComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);
  const reviewCommentsByFile = $derived.by(() => {
    const counts = new Map<string, number>();
    for (const c of reviewComments) {
      counts.set(c.filePath, (counts.get(c.filePath) ?? 0) + 1);
    }
    return counts;
  });
  let commentsDrawerOpen = $state(false);
  let sendingReviewComments = $state(false);

  function handleAddReviewComment(draft: CoreCommentDraft): void {
    reviewCommentsStore.add({
      scopeKey: reviewScopeKey,
      ...draft,
    });
  }

  async function sendReviewComments(target: "terminal" | "mavi"): Promise<void> {
    if (reviewComments.length === 0 || sendingReviewComments) return;
    sendingReviewComments = true;
    try {
      const res = await dispatchReviewCommentsToAgent(
        reviewComments,
        {
          target,
          checkout: $currentRepoPath ?? undefined,
          label: changeLabel,
        },
        {
          sendToTerminal: (text, checkout) => sendToAgentFromPage(text, checkout),
          sendToMavi: (text) => composeMaviThread(text),
        },
      );
      if (res.sent) {
        toastStore.success(
          target === "mavi"
            ? `Opened Mavi composer with ${reviewComments.length} review comment${reviewComments.length === 1 ? "" : "s"}.`
            : `Sent ${reviewComments.length} review comment${reviewComments.length === 1 ? "" : "s"} to agent.`,
        );
      }
    } finally {
      sendingReviewComments = false;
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
    Boolean($currentRepoPath && !truncatedSource && !(isWorkingTreeFile && isStaged)),
  );

  async function expandHunkContext(meta: HunkExpansionMeta, direction: "above" | "below"): Promise<void> {
    if (!canExpandContext || !meta.filePath || expandingHunkKey === meta.key) return;
    const repoPath = $currentRepoPath;
    if (!repoPath) return;
    expandingHunkKey = meta.key;
    try {
      if (!fileContextCache.has(meta.filePath)) {
        const raw = await invoke<string>("cmd_get_file_content", {
          repoPath,
          filePath: meta.filePath,
          commitId: currentCommitId || null,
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
    compareBase !== null && currentCommitId ? `${compareBase}..${currentCommitId}` : null,
  );

  $effect(() => {
    const repo = $currentRepoPath;
    const key = compareKey;
    const base = compareBase;
    const target = currentCommitId;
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

  /** What the rail's change line says is on screen. */
  const changeLabel = $derived.by(() => {
    const commitId = currentCommitId;
    if (!commitId) {
      return $repoStore.selectionKind === "range" && $repoStore.selectedFilePath
        ? `Range ${$repoStore.selectedFilePath}`
        : "Uncommitted changes";
    }
    const row = historyRows.find((r) => r.id === commitId || r.id.startsWith(commitId));
    if (row) return commitLabel(row.summary);
    if (details?.id === commitId) return commitLabel(details.summary);
    return shortHash(commitId);
  });
  const comparingLabel = $derived(
    compareBase !== null && currentCommitId ? compareLabel(compareBase, currentCommitId) : null,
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

  async function jumpToDiffSymbol(symbolName: string): Promise<void> {
    const repo = $currentRepoPath;
    if (!repo || !symbolName) return;
    const currentPath = activeViewedPath ?? currentSection?.path ?? currentFilePath ?? "";
    const resolved = await resolveSymbolDefinition(repo, symbolName, currentPath);
    if (!resolved) {
      toastStore.info(`No DevMap definition found for "${symbolName}".`);
      return;
    }
    requestReveal(resolved.filePath, resolved.line, 1);
    repoStore.selectFilePath(resolved.filePath);
    repoStore.setActiveTab("code");
  }

  function handleDiffTokenClick(event: MouseEvent, line: AnnotatedDiffLine, spanText: string): void {
    if (!(event.metaKey || event.ctrlKey) || event.altKey) return;
    const body =
      line.content.length > 0 && (line.content[0] === "+" || line.content[0] === "-" || line.content[0] === " ")
        ? line.content.slice(1)
        : line.content;
    const ident =
      pickIdentifierOnLine(spanText, 1) ??
      extractIdentifierAt(body, 1)?.name ??
      pickIdentifierOnLine(body, 1);
    if (!ident) return;
    event.preventDefault();
    event.stopPropagation();
    void jumpToDiffSymbol(ident);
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

  $effect(() => () => {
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
        if (!isWorkingTreeFile || isStaged || stagingBlocked) return false;
        if (selectedLines.size > 0) void stageSelected(true);
        else if (currentHunk) void stageHunk(currentHunk.index);
        return true;
      case "diff.unstage_line":
        if (!isWorkingTreeFile || !isStaged || stagingBlocked) return false;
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
      if (lower === "s" && isWorkingTreeFile && !isStaged && !stagingBlocked) {
        event.preventDefault();
        if (selectedLines.size > 0) void stageSelected(true);
        else if (currentHunk) void stageHunk(currentHunk.index);
        return;
      }
      if (lower === "u" && isWorkingTreeFile && isStaged && !stagingBlocked) {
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
    void repoStore.selectCompareDiff(base, target);
  }

  /** Leaves a comparison for its newer commit on its own. */
  function exitCompare(): void {
    const target = currentCommitId;
    if (target) void pickCommitId(target);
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
      void repoStore.selectCompareFileDiff(compareBase, commitId, entry.path);
      return;
    }
    if (rail.source === "commit" && commitId) {
      void repoStore.selectCommitFileDiff(commitId, entry.path);
      return;
    }
    void repoStore.selectFileDiff(entry.path, entry.isStaged);
  }

  async function toggleSelectedFileStaged() {
    const path = $repoStore.selectedFilePath;
    if (!path) return;
    const outcome = await (isStaged ? repoStore.unstageFile(path) : repoStore.stageFile(path));
    reportFailure(outcome, isStaged ? "Couldn't unstage the file" : "Couldn't stage the file");
  }

  async function stageSelectivePatch(patch: FilePatch, isStaging: boolean): Promise<boolean> {
    if (stagingBlocked || !$repoStore.selectedFilePath) return false;
    const outcome = await repoStore.stageSelectivePatch(patch, isStaging);
    return outcome.ok;
  }

  async function stageHunk(hunkIndex: number) {
    if (stagingBlocked || !$repoStore.selectedFilePath) return;
    const patch = buildFilePatchForHunk(lines, $repoStore.selectedFilePath, hunkIndex);
    if (!patch) return;
    const outcome = await repoStore.stageSelectivePatch(patch, !isStaged);
    if (!outcome.ok) return;
    selectedLines = new Set();
  }

  async function stageSelected(isStaging: boolean) {
    if (stagingBlocked || !$repoStore.selectedFilePath || selectedLines.size === 0) return;
    const patch = buildFilePatchFromLines(lines, $repoStore.selectedFilePath, selectedLines);
    if (!patch) return;
    const outcome = await repoStore.stageSelectivePatch(patch, isStaging);
    if (!outcome.ok) return;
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

  const viewSelectionKey = $derived(
    [
      $repoStore.selectedFilePath,
      $repoStore.selectedCommitId,
      compareBase ?? "",
      $repoStore.selectedIsStaged,
      $repoStore.selectedIgnoreWhitespace,
    ].join("\u0000"),
  );

  /** Toggling layout keeps the reader's place instead of jumping to the top. */
  function setViewMode(next: "unified" | "split"): void {
    if (coreDiff) {
      coreDiff.setViewMode(next);
      return;
    }
    if (next === viewMode) return;
    const anchor = topLineIndex;
    viewMode = next;
    const row = next === "split" ? splitRowForLine(splitModel, anchor) : anchor;
    const offset = Math.max(0, row * ROW_HEIGHT);
    if (next === "split") splitScroll = offset;
    else unifiedScroll = offset;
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
        ? `${repo}\u0000${path}\u0000${commitId ?? ""}\u0000${baseId ?? ""}`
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
      selectedFilePath: path,
      selectedIsStaged: staged,
      selectionKind,
    } = $repoStore;
    if (selectionKind === "range" && path) {
      const [from, to] = path.split("...");
      if (from && to) void repoStore.selectRangeDiff(from, to);
    } else if (selectionKind === "compare" && base && commitId) {
      if (path) void repoStore.selectCompareFileDiff(base, commitId, path);
      else void repoStore.selectCompareDiff(base, commitId);
    } else if (commitId && path) void repoStore.selectCommitFileDiff(commitId, path);
    else if (commitId) void repoStore.selectCommitDiff(commitId);
    else if (path) void repoStore.selectFileDiff(path, staged);
  }
</script>

<!-- Root-level: `svelte:window` may not sit inside a block, and the
     shortcuts must work in every body branch. -->
<svelte:window onkeydown={onWindowKeydown} />

<div bind:this={rootEl} class="flex h-full flex-1 flex-col overflow-hidden bg-background text-xs">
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
    {#if !impactAvailable}
      <span class="gp-chip shrink-0" data-kind="label" data-tone="unknown" title={impactUnavailableTitle}>
        Impact unavailable
      </span>
    {:else if impactEdges > 0}
      <!-- Scope is stated on the chip because the panel below answers the same
           question for the whole change set. Two unlabelled impact numbers on
           one screen read as a contradiction rather than as two scopes.
           The walk qualification rides in the wording ("at least N") instead
           of a separate warning word beside it: same disclosure, one chip. -->
      <span class="gp-chip shrink-0" data-kind="label" data-tone="accent" title={impactEdgesTitle}>
        {hedgedCount(impactEdges, Boolean(impactWalkIncomplete), "caller")}
        <span class="opacity-70">· this file</span>
      </span>
    {/if}
    {#if impactAvailable}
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
        aria-label="Turn checkpoints"
        title="{turnsShowing ? 'Back to the file list' : 'Agent turn checkpoints'} ({shortcutTextLabel('⌥T', $hostPlatform.os)})"
        data-diff-turns-toggle
      >
        <History size={13} />
        <span class="hidden sm:inline">Turns</span>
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
            <span>Send {reviewComments.length} review comment{reviewComments.length === 1 ? "" : "s"} to agent</span>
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
          <WrapText size={13} />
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

  {#if truncatedSource}
    <div class="gp-notice flex shrink-0 items-center gap-2 font-sans" data-tone="warn" role="status">
      <AlertTriangle size={13} class="shrink-0" style="color: var(--gp-notice-ink)" />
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

  <!-- The frame is constant: the rail and the toolbars survive an empty diff,
       an image, and a pending fetch. Before this, each of those replaced the
       whole pane, so a clean merge or a `.png` left the reader with no way to
       reach the next file except by leaving for the Graph. -->
  {#if filesError}
    <div class="gp-notice flex shrink-0 items-center gap-2 font-sans" data-tone="unknown" role="status">
      <AlertTriangle size={13} class="shrink-0" style="color: var(--gp-notice-ink)" />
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
            props={{ repoPath: $repoStore.currentPath }}
          />
        {/snippet}
      </DiffFileRail>
    {/if}

    <div class="flex min-w-0 flex-1 flex-col">
      <!-- Where you are, when the file's own header has scrolled away. -->
      {#if currentSection && !showingImage && !showEmpty && !pending && !diffError && (outline.files.length > 1 || currentHunk)}
        <div
          class="flex shrink-0 select-none items-center gap-2 px-3 py-0.5 font-sans text-micro text-textMuted"
        >
          {#if currentSection.path}
            <span class="min-w-0 truncate font-medium text-textPrimary/80">{currentSection.path}</span>
          {/if}
          {#if currentHunk}
            <span class="shrink-0 font-mono opacity-70">{currentHunk.header}</span>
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
              <span class="min-w-0 truncate font-mono opacity-60">{currentHunk.heading}</span>
            {/if}
          {/if}
          <span class="ml-auto shrink-0 font-mono tabular-nums opacity-70">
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
              <AlertTriangle size={13} class="shrink-0" style="color: var(--gp-notice-ink)" />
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
        {:else}
          <CoreDiffView
            bind:this={coreDiff}
            diff={$repoStore.selectedDiff}
            filePath={activeViewedPath}
            selectionResetKey={viewSelectionKey}
            externalLines={lines}
            externalHunkMeta={expandedDiff.hunkMetaByHeaderLine}
            bind:viewMode
            bind:wordWrap
            bind:forceWrapOverride
            bind:syntaxOn
            bind:selectedLines
            bind:unifiedScroll
            bind:splitScroll
            bind:searchOpen
            bind:searchQuery
            bind:searchCase
            bind:searchRegex
            bind:searchIndex
            showToolbar={false}
            showNotices={false}
            showMinimap={true}
            truncated={cutByBackend}
            truncationReason={backendCutReason}
            ignoreWhitespace={whitespaceView}
            canStage={isWorkingTreeFile}
            {isStaged}
            {canExpandContext}
            {expandingHunkKey}
            onExpandContext={expandHunkContext}
            onStageHunk={stageSelectivePatch}
            onStageLines={stageSelectivePatch}
            commentsEnabled={true}
            comments={reviewComments}
            onAddComment={handleAddReviewComment}
            {viewedFiles}
            onSetFileViewed={setFileViewed}
            onTokenClick={handleDiffTokenClick}
          />
        {/if}
      </div>
    </div>
  </div>

  <!-- Review comments drawer across files -->
  {#if commentsDrawerOpen && reviewComments.length > 0}
    <div
      class="shrink-0 max-h-52 overflow-y-auto bg-surface/85 px-3 py-2 font-sans text-xs space-y-1.5"
      data-testid="diff-review-comments-drawer"
    >
      <div class="flex flex-wrap items-center justify-between gap-2">
        <span class="font-semibold text-textPrimary">
          Anchored review comments ({reviewComments.length})
        </span>
        <div class="flex items-center gap-1.5">
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={sendingReviewComments}
            onclick={() => void sendReviewComments("terminal")}
          >
            <Send size={12} />
            <span>Send {reviewComments.length} review comment{reviewComments.length === 1 ? "" : "s"} to agent</span>
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={sendingReviewComments}
            data-testid="diff-send-review-comments-mavi"
            onclick={() => void sendReviewComments("mavi")}
          >
            Send to Mavi
          </button>
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            onclick={() => {
              reviewCommentsStore.clearScope(reviewScopeKey);
              commentsDrawerOpen = false;
            }}
          >
            Clear all
          </button>
        </div>
      </div>
      {#each reviewComments as comment (comment.id)}
        <div class="flex items-start justify-between gap-2 rounded-lg border border-edge bg-background px-2.5 py-1.5">
          <div class="min-w-0 flex-1">
            <div class="font-mono text-micro text-accent">
              {comment.filePath}:{comment.startLine}{comment.endLine > comment.startLine ? `-${comment.endLine}` : ""}
            </div>
            <p class="mt-0.5 text-meta text-textPrimary whitespace-pre-wrap break-words">{comment.note}</p>
          </div>
          <button
            type="button"
            class="gp-icon-btn text-textMuted hover:text-danger shrink-0"
            data-size="sm"
            aria-label={`Remove comment on ${comment.filePath}:${comment.startLine}`}
            onclick={() => reviewCommentsStore.remove(reviewScopeKey, comment.id)}
          >
            <Trash2 size={11} />
          </button>
        </div>
      {/each}
    </div>
  {/if}
</div>
