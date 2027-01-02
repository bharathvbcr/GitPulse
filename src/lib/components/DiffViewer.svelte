<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts" module>
  // One cache per app: re-parses only when selectedDiff's string identity
  // changes, so unrelated store publications cost O(1) and the exact parsed
  // row objects survive (keeping memoized word-diff segments attached).
  import { createParseCache, type AnnotatedDiffLine } from "../diff/wordDiff";
  import { gitHeaderSides, parseHeaderPath, stripSidePrefix } from "../diff/gitPaths";
  import { parseHunkHeaderNumbers } from "../diff/patchBuilder";
  import { hostPlatform } from "../stores/platformStore";
  import { shortcutTextLabel } from "../ui/platformCopy";
  import { composeLineSpans, shiftMatches, type DiffSpan, type Range } from "../diff/highlight";
  import type { SupportedLanguage } from "../files/syntaxHighlight";
  import { get } from "svelte/store";
  import { densityStore } from "../stores/densityStore";
  import { interfaceStore } from "../stores/interfaceStore";
  import { rowHeight, scaledRowHeight } from "../ui/density";
  import { isSurfaceShortcutEligible, isSurfaceShortcutVisible } from "../ui/shortcutGuards";

  const parseCache = createParseCache();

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
  ): DiffSpan[] {
    const sig = `${language}|${syntax ? 1 : 0}|${line.segments ? 1 : 0}|${matches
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
      { syntax },
    );
    spanCache.set(line, { sig, spans });
    return spans;
  }

  export const CONTEXT_EXPAND_STEP = 20;

  export interface HunkExpansionMeta {
    key: string;
    filePath: string;
    canExpandAbove: number;
    canExpandBelow: boolean;
    canExpandBelowCount: number | null;
  }

  /**
   * Splices requested extra context lines from `fileLinesByPath` around `@@`
   * hunks and computes per-hunk expansion bounds without mutating `baseLines`.
   */
  export function expandDiffLinesWithContext(
    baseLines: readonly AnnotatedDiffLine[],
    fallbackFilePath: string | null,
    fileLinesByPath: ReadonlyMap<string, readonly string[]>,
    expandedAbove: ReadonlyMap<string, number>,
    expandedBelow: ReadonlyMap<string, number>,
  ): {
    lines: AnnotatedDiffLine[];
    hunkMetaByHeaderLine: Map<AnnotatedDiffLine, HunkExpansionMeta>;
  } {
    const hunkMetaByHeaderLine = new Map<AnnotatedDiffLine, HunkExpansionMeta>();
    const hasExpansions = expandedAbove.size > 0 || expandedBelow.size > 0;
    const out: AnnotatedDiffLine[] = [];

    let activePath = fallbackFilePath ?? "";
    let isDeletedFile = false;
    let hunkIdxInFile = 0;
    let prevHunkEndNew = 0;

    let i = 0;
    while (i < baseLines.length) {
      const line = baseLines[i];
      if (line.type === "meta" && line.content.startsWith("diff --git ")) {
        isDeletedFile = false;
        hunkIdxInFile = 0;
        prevHunkEndNew = 0;
        const sides = gitHeaderSides(line.content);
        if (sides) activePath = sides[1];
        if (hasExpansions) out.push(line);
        i += 1;
        continue;
      }
      if (line.type === "meta" && line.content.startsWith("+++ ")) {
        const parsed = parseHeaderPath(line.content);
        if (parsed === "/dev/null") {
          isDeletedFile = true;
        } else if (parsed) {
          activePath = stripSidePrefix(parsed, "b");
        }
        if (hasExpansions) out.push(line);
        i += 1;
        continue;
      }
      if (line.type === "hdr" && line.content.startsWith("@@")) {
        let hunkEnd = i + 1;
        let hasNextHunkInFile = false;
        while (hunkEnd < baseLines.length) {
          const next = baseLines[hunkEnd];
          if (next.type === "meta" && next.content.startsWith("diff --git ")) break;
          if (next.type === "hdr" && next.content.startsWith("@@")) {
            hasNextHunkInFile = true;
            break;
          }
          hunkEnd += 1;
        }

        const body = baseLines.slice(i + 1, hunkEnd);
        const nums = parseHunkHeaderNumbers(line.content);
        const firstBody = body.find((b) => b.type !== "meta");
        let lastBody: AnnotatedDiffLine | undefined;
        for (let b = body.length - 1; b >= 0; b -= 1) {
          if (body[b].type !== "meta") {
            lastBody = body[b];
            break;
          }
        }
        const firstNew = firstBody?.newNo ?? nums.new_start;
        const firstOld = firstBody?.oldNo ?? nums.old_start;
        const lastNew = lastBody?.newNo ?? (nums.new_start + Math.max(0, nums.new_lines - 1));
        const lastOld = lastBody?.oldNo ?? (nums.old_start + Math.max(0, nums.old_lines - 1));

        const key = `${activePath}\u0000${hunkIdxInFile}`;
        const minNewAbove = Math.max(1, prevHunkEndNew + 1);
        const gapAbove = firstNew > 0 ? Math.max(0, firstNew - minNewAbove) : 0;
        const fileLines = activePath && !isDeletedFile ? fileLinesByPath.get(activePath) : undefined;

        const gapOld = firstOld > 0 ? firstOld - 1 : 0;
        const reqAbove = expandedAbove.get(key) ?? 0;
        const actualAbove = fileLines ? Math.min(reqAbove, gapAbove, gapOld) : 0;
        const remainingAbove = isDeletedFile || !activePath || firstOld <= 1 ? 0 : Math.max(0, gapAbove - actualAbove);

        const reqBelow = !hasNextHunkInFile ? (expandedBelow.get(key) ?? 0) : 0;
        const maxBelow = fileLines && lastNew > 0 ? Math.max(0, fileLines.length - lastNew) : 0;
        const actualBelow = !hasNextHunkInFile && fileLines ? Math.min(reqBelow, maxBelow) : 0;
        const canExpandBelowCount =
          !hasNextHunkInFile && fileLines ? Math.max(0, maxBelow - actualBelow) : null;
        const canExpandBelow =
          !hasNextHunkInFile &&
          !isDeletedFile &&
          activePath.length > 0 &&
          lastNew > 0 &&
          (canExpandBelowCount === null || canExpandBelowCount > 0);

        const aboveRows: AnnotatedDiffLine[] = [];
        if (hasExpansions && fileLines && actualAbove > 0) {
          for (let offset = actualAbove; offset >= 1; offset -= 1) {
            const newNo = firstNew - offset;
            const oldNo = firstOld - offset;
            if (newNo >= 1 && newNo - 1 < fileLines.length) {
              aboveRows.push({
                type: "ctx",
                content: ` ${fileLines[newNo - 1]}`,
                oldNo: oldNo >= 1 ? oldNo : undefined,
                newNo,
              });
            }
          }
        }
        const belowRows: AnnotatedDiffLine[] = [];
        if (hasExpansions && fileLines && actualBelow > 0) {
          for (let offset = 1; offset <= actualBelow; offset += 1) {
            const newNo = lastNew + offset;
            const oldNo = lastOld + offset;
            if (newNo >= 1 && newNo - 1 < fileLines.length) {
              belowRows.push({
                type: "ctx",
                content: ` ${fileLines[newNo - 1]}`,
                oldNo: oldNo >= 1 ? oldNo : undefined,
                newNo,
              });
            }
          }
        }

        const addedAbove = aboveRows.length;
        const addedBelow = belowRows.length;
        let emittedHeader = line;
        if (hasExpansions && (addedAbove > 0 || addedBelow > 0)) {
          const suffixMatch = /^@@\s+-\d+(?:,\d+)?\s+\+\d+(?:,\d+)?\s+@@(.*)$/.exec(line.content);
          const suffix = suffixMatch ? suffixMatch[1] : "";
          const nextOldStart = Math.max(1, nums.old_start - addedAbove);
          const nextOldLines = nums.old_lines + addedAbove + addedBelow;
          const nextNewStart = Math.max(1, nums.new_start - addedAbove);
          const nextNewLines = nums.new_lines + addedAbove + addedBelow;
          emittedHeader = {
            ...line,
            content: `@@ -${nextOldStart},${nextOldLines} +${nextNewStart},${nextNewLines} @@${suffix}`,
          };
        }

        hunkMetaByHeaderLine.set(emittedHeader, {
          key,
          filePath: activePath,
          canExpandAbove: remainingAbove,
          canExpandBelow,
          canExpandBelowCount,
        });

        if (hasExpansions) {
          out.push(emittedHeader);
          for (const row of aboveRows) out.push(row);
          for (const b of body) out.push(b);
          for (const row of belowRows) out.push(row);
        }

        prevHunkEndNew = Math.max(prevHunkEndNew, lastNew + addedBelow);
        hunkIdxInFile += 1;
        i = hunkEnd;
        continue;
      }

      if (hasExpansions) out.push(line);
      i += 1;
    }

    return {
      lines: hasExpansions ? out : (baseLines as AnnotatedDiffLine[]),
      hunkMetaByHeaderLine,
    };
  }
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
  import type { ProvenanceFreshness } from "../provenance/types";
  import type { CompareFiles } from "../diff/compareTypes";
  import CommitGraphRail from "./CommitGraphRail.svelte";
  import { formatError } from "../ui/formatError";
  import { invoke } from "../ipc/invoke";
  import { listen, type UnlistenFn } from "@tauri-apps/api/event";
  import ArrowDownWideNarrow from "@lucide/svelte/icons/arrow-down-wide-narrow";
  import ArrowUpWideNarrow from "@lucide/svelte/icons/arrow-up-wide-narrow";
  import Check from "@lucide/svelte/icons/check";
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import ChevronUp from "@lucide/svelte/icons/chevron-up";
  import Code from "@lucide/svelte/icons/code";
  import Copy from "@lucide/svelte/icons/copy";
  import Download from "@lucide/svelte/icons/download";
  import ExternalLink from "@lucide/svelte/icons/external-link";
  import Eye from "@lucide/svelte/icons/eye";
  import FileCode from "@lucide/svelte/icons/file-code";
  import GitBranch from "@lucide/svelte/icons/git-branch";
  import HardDrive from "@lucide/svelte/icons/hard-drive";
  import History from "@lucide/svelte/icons/history";
  import MessageSquare from "@lucide/svelte/icons/message-square";
  import MessageSquarePlus from "@lucide/svelte/icons/message-square-plus";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import Palette from "@lucide/svelte/icons/palette";
  import PanelLeftOpen from "@lucide/svelte/icons/panel-left-open";
  import PictureInPicture2 from "@lucide/svelte/icons/picture-in-picture-2";
  import Send from "@lucide/svelte/icons/send";
  import Sparkles from "@lucide/svelte/icons/sparkles";
  import Trash2 from "@lucide/svelte/icons/trash-2";
  import WrapText from "@lucide/svelte/icons/wrap-text";
  import { openPopoutOrReport } from "../windowing/popout";
  import { popoutSelectionFrom } from "../windowing/popoutSelection";
  import LazyMount from "./LazyMount.svelte";
  import FindField from "./FindField.svelte";
  import { pageSearchScope, registerPageSearch } from "../search/pageSearch.svelte";
  // Only an image diff reaches this pane; it does not belong in the chunk
  // every launch parses.
  const loadImageDiffViewer = () => import("./ImageDiffViewer.svelte");
  import type { ImageDiffCanvas } from "./ImageDiffViewer.svelte";
  const loadTurnCheckpointsPanel = () => import("./TurnCheckpointsPanel.svelte");
  import EmptyState from "./EmptyState.svelte";
  import Checkbox from "./Checkbox.svelte";
  import Skeleton from "./Skeleton.svelte";
  import { LAYERS } from "../ui/layers";
  import { describeFailure, failureLine } from "../ui/copy/describeFailure";
  import { clampScrollTop, computeWindow, ensureNonEmptyWindow } from "../dom/virtualWindow";
  import {
    composerDraftStore,
    confirmDiscardDraft,
    diffCommentDraftKey,
    type DiffCommentDraft,
  } from "../stores/composerDraftStore";
  import LanguageLogo from "./LanguageLogo.svelte";
  import VirtualList from "./VirtualList.svelte";
  import {
    annotateAround as annotateWordDiffAround,
    emptyDiffCopy,
    isImagePath,
    replacementBlock,
    type ReplacementBlock,
  } from "../diff/wordDiff";
  import { detectLfsPointerDiff, type LfsPointer } from "../diff/lfsPointer";
  import {
    formatTaskMetrics,
    formatTransferBytes,
    nextOperationId,
    REPO_TASK_PROGRESS_EVENT,
    type LfsObjectPreview,
    type RepoTaskProgressEvent,
  } from "../repos/lfs";
  import { stashTitle } from "../repos/stash";
  import {
    isSvgFile,
    svgBlobToPreviewResult,
    type SvgCanvasSurface,
  } from "../files/svgPreview";
  import {
    buildFilePatchForHunk,
    buildFilePatchFromLines,
    discardableWorktreeId,
    shownIndexId,
    type FilePatch,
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
  import { detectLanguageFromPath, tokenClass } from "../files/syntaxHighlight";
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
  import { isOriginSelection, symbolNavigationStore, type SymbolJumpOrigin } from "../stores/symbolNavigationStore";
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
  import AiReviewPanel from "./AiReviewPanel.svelte";
  import type { AiReviewFinding } from "../diff/aiReview";
  import { aiReadiness, describeAiTarget } from "../stores/harnessStore";
  import { loadAgentCommitMenu } from "./lazyLoaders";
  import { copyText } from "../desktop/clipboard";
  import { openInPreferredEditor, reportEditorFailure } from "../desktop/openInEditor";
  import { sendToAgentFromPage } from "../terminal/sendFromPage";
  import { composeMaviThread, continueMaviThread } from "../mavi/navigate";
  import { maviSummary } from "../mavi/summaryFacade.svelte";
  import { contextLines, contextSourceFor } from "../diff/contextSource";
  import { shownContentIds, stepUnviewedFile, viewedFilesStore } from "../diff/viewedFiles";
  import {
    NO_REVIEW_COMMENT_SEND_PROGRESS,
    partitionReviewCommentsForAgent,
    planReviewCommentSend,
    reviewSendProgressStore,
    sendReviewQueue,
    reviewCommentsStore,
    type AddReviewCommentInput,
    type ReviewCommentSide,
  } from "../diff/reviewComments";
  import { toastStore } from "../stores/toastStore";
  import { KEYMAP_ACTION_EVENT, keymapStore } from "../stores/keymapStore";
  import { askConfirm } from "../stores/modalStore";
  import { isMacOS } from "../platform";
  import { reportFailure } from "../stores/mutationOutcome";
  import { runFileDiscard } from "../files/discardFlow";
  import { observeResize } from "../dom/observeResize";

  /** `detached`: shown in its own window, which may not open another. */
  let { detached = false }: { detached?: boolean } = $props();

  // Fixed row geometry keeps the virtualized window math trivial and lets a
  // half-million-line agent diff render exactly like a twenty-line one.
  // Row height follows both Density and UI font scale so zoomed code never clips.
  let ROW_HEIGHT = $derived(
    scaledRowHeight(rowHeight("diff", $densityStore), Math.round(($interfaceStore.uiFontScale || 1) * 100)),
  );
  /**
   * How many diff lines may be wrapped at once.
   *
   * Wrapping makes rows variable-height, and variable-height rows cannot be
   * windowed against a fixed `rowHeight` — that is what produced overlapping
   * rows whose first and last wrapped segments were clipped away, hiding code
   * rather than reflowing it. So a wrapped diff renders in full, and the cap
   * is what keeps "renders in full" from meaning a hundred thousand rows.
   *
   * Diffs read closely enough to want wrapping are small; a diff larger than
   * this is being skimmed, and skimming works better unwrapped anyway.
   */
  const WRAP_MAX_LINES = 4_000;
  const OVERSCAN = 20;
  /** Beyond this, even the light parse stops being worth its memory. */
  const MAX_RENDER_LINES = 300_000;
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
  /** The ends of the merge-base range on screen, or null. */
  const rangeFrom = $derived($repoStore.selectionKind === "range" ? $repoStore.selectedRangeFrom : null);
  const rangeTo = $derived($repoStore.selectionKind === "range" ? $repoStore.selectedRangeTo : null);
  const rangeLabel = $derived(rangeFrom && rangeTo ? `${rangeFrom}...${rangeTo}` : null);
  /** The stash entry on screen, by object id. */
  const stashOid = $derived($repoStore.selectionKind === "stash" ? $repoStore.selectedStash : null);
  const stashEntries = $derived($repoStore.stashEntries);
  const stashName = $derived.by(() => {
    if (!stashOid) return null;
    const entry = stashEntries.find((candidate) => candidate.oid === stashOid);
    return entry ? stashTitle(entry) : stashOid.slice(0, 8);
  });
  /** What tells one selection without a commit from another: the range, or the stash entry. */
  const pairLabel = $derived(rangeLabel ?? (stashOid ? `stash ${stashOid}` : null));
  /**
   * False for a stash, and for a range that ends somewhere else than the checkout: the code
   * map's lines are not its lines.
   */
  const endsAtHead = $derived(
    stashOid === null && (rangeTo === null || rangeTo === $repoStore.currentBranch || rangeTo === $currentHeadTip),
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
    // Two versions of a file can have the same diff text and other context.
    void allLines;
    void viewSelectionKey;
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
        rangeLabel ||
        (stashName ? `stash ${stashName}` : null) ||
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

  const unifiedTones = $derived(lineTones(lines));
  const splitToneList = $derived(splitTones(splitModel));
  const tones = $derived(viewMode === "split" ? splitToneList : unifiedTones);
  const renderedRowCount = $derived(viewMode === "split" ? splitRows.length : lines.length);

  /**
   * Widest line number in the diff, so the gutter is sized for the file
   * rather than to a guess. A 40px column silently clipped six-digit numbers.
   */
  const gutterDigits = $derived.by(() => {
    let max = 0;
    for (const line of lines) {
      if (line.oldNo && line.oldNo > max) max = line.oldNo;
      if (line.newNo && line.newNo > max) max = line.newNo;
    }
    return Math.max(3, String(max).length);
  });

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

  // --- ARIA grid roving tabindex & live staging announcements --------------

  let activeRowIndex = $state(0);
  let activeControlKey = $state<string | null>(null);
  let stagingAnnouncement = $state("");

  function announceStaging(message: string): void {
    if (stagingAnnouncement === message) {
      stagingAnnouncement = "";
      queueMicrotask(() => {
        stagingAnnouncement = message;
      });
    } else {
      stagingAnnouncement = message;
    }
  }

  const effectiveActiveRow = $derived(
    renderedRowCount > 0 ? Math.min(Math.max(0, activeRowIndex), renderedRowCount - 1) : 0,
  );

  const tabStopRow = $derived.by(() => {
    if (renderedRowCount <= 0) return -1;
    if (wrapping) return effectiveActiveRow;
    const clamped = clampScrollTop(activeScroll, renderedRowCount, ROW_HEIGHT, viewportHeight);
    const w = ensureNonEmptyWindow(
      computeWindow(clamped, viewportHeight, renderedRowCount, ROW_HEIGHT, OVERSCAN),
      renderedRowCount,
      ROW_HEIGHT,
      viewportHeight,
    );
    if (effectiveActiveRow >= w.start && effectiveActiveRow < w.end) return effectiveActiveRow;
    const firstVisible = Math.min(renderedRowCount - 1, Math.max(0, Math.floor(clamped / ROW_HEIGHT)));
    return firstVisible >= w.start && firstVisible < w.end ? firstVisible : w.start;
  });

  const diffGridLabel = $derived(
    currentFilePath ? `Diff for ${currentFilePath}` : "Diff lines",
  );

  function hunkRangeLabel(headerContent: string): string {
    const match = headerContent.match(/@@\s+([^@]+?)\s+@@/);
    return match ? match[1].trim() : headerContent.trim();
  }

  function lineIdentityLabel(line: AnnotatedDiffLine | null | undefined, side?: "old" | "new"): string {
    if (!line) return "line";
    if (line.type === "add") {
      return line.newNo != null ? `added line ${line.newNo}` : "added line";
    }
    if (line.type === "del") {
      return line.oldNo != null ? `removed line ${line.oldNo}` : "removed line";
    }
    const num = (side === "old" ? line.oldNo : line.newNo) ?? line.newNo ?? line.oldNo;
    return num != null ? `context line ${num}` : "context line";
  }

  function hasEnabledHeaderControl(line: AnnotatedDiffLine, lineIndex: number, key: string): boolean {
    if (line.type === "hdr" && line.content.startsWith("@@")) {
      const hunkMeta = expandedDiff.hunkMetaByHeaderLine.get(line);
      if (key === "expand-above") {
        return Boolean(canExpandContext && hunkMeta && hunkMeta.canExpandAbove > 0 && expandingHunkKey !== hunkMeta.key);
      }
      if (key === "expand-below") {
        return Boolean(canExpandContext && hunkMeta && hunkMeta.canExpandBelow && expandingHunkKey !== hunkMeta.key);
      }
      if (key === "discard-hunk") {
        return Boolean(isWorkingTreeFile && discardableId && !stagingBlocked);
      }
      if (key === "stage-hunk") {
        return Boolean(isWorkingTreeFile && !stagingBlocked);
      }
      return false;
    }
    if (line.type === "meta" && line.content.startsWith("diff --git ")) {
      return key === "viewed" && Boolean(sectionAt(outline, lineIndex)?.path);
    }
    return false;
  }

  function hasEnabledControl(rowIndex: number, key: string): boolean {
    if (viewMode === "split") {
      const row = splitRows[rowIndex];
      if (!row) return false;
      if (row.kind === "span") return hasEnabledHeaderControl(row.line, row.index, key);
      if (key === "old-stage") {
        return Boolean(isWorkingTreeFile && !whitespaceView && row.left && (row.left.type === "add" || row.left.type === "del") && row.leftIndex >= 0);
      }
      if (key === "old-comment") {
        return Boolean(row.left && (row.left.type === "add" || row.left.type === "del" || row.left.type === "ctx") && row.leftIndex >= 0);
      }
      if (key === "new-stage") {
        return Boolean(isWorkingTreeFile && !whitespaceView && row.right && (row.right.type === "add" || row.right.type === "del") && row.rightIndex >= 0);
      }
      if (key === "new-comment") {
        return Boolean(row.right && (row.right.type === "add" || row.right.type === "del" || row.right.type === "ctx") && row.rightIndex >= 0);
      }
      return false;
    }
    const line = lines[rowIndex];
    if (!line) return false;
    if (key === "stage") {
      return Boolean(isWorkingTreeFile && !whitespaceView && (line.type === "add" || line.type === "del"));
    }
    if (key === "comment") {
      return line.type === "add" || line.type === "del" || line.type === "ctx";
    }
    return hasEnabledHeaderControl(line, rowIndex, key);
  }

  function effectiveRowControl(rowIndex: number): string | null {
    if (rowIndex !== tabStopRow || !activeControlKey) return null;
    return hasEnabledControl(rowIndex, activeControlKey) ? activeControlKey : null;
  }

  function rowTabIndex(rowIndex: number): 0 | -1 {
    return rowIndex === tabStopRow && effectiveRowControl(rowIndex) === null ? 0 : -1;
  }

  function controlTabIndex(rowIndex: number, key: string): 0 | -1 {
    return rowIndex === tabStopRow && effectiveRowControl(rowIndex) === key ? 0 : -1;
  }

  function ensureRowVisible(rowIndex: number): void {
    if (wrapping || renderedRowCount <= 0) return;
    const rowTop = rowIndex * ROW_HEIGHT;
    const rowBottom = rowTop + ROW_HEIGHT;
    const maxScroll = Math.max(0, renderedRowCount * ROW_HEIGHT - viewportHeight);
    if (rowTop < activeScroll) {
      setScroll(Math.min(rowTop, maxScroll));
    } else if (viewportHeight > 0 && rowBottom > activeScroll + viewportHeight) {
      setScroll(Math.min(Math.max(0, rowBottom - viewportHeight), maxScroll));
    }
  }

  async function focusGridTarget(targetRow: number, controlKey: string | null = null): Promise<void> {
    if (renderedRowCount <= 0) return;
    const clamped = Math.min(Math.max(0, targetRow), renderedRowCount - 1);
    activeRowIndex = clamped;
    activeControlKey = controlKey;
    ensureRowVisible(clamped);
    await tick();
    const rowEl = bodyEl?.querySelector<HTMLElement>(`[data-diff-row-index="${clamped}"]`);
    if (!rowEl) return;
    if (wrapping) {
      rowEl.scrollIntoView({ block: "nearest" });
    }
    if (controlKey) {
      const container = rowEl.querySelector<HTMLElement>(`[data-diff-cell-control="${controlKey}"]`);
      const target =
        container && (container.matches("button, input") ? container : container.querySelector<HTMLElement>("button, input"));
      if (target && !target.hasAttribute("disabled")) {
        target.focus({ preventScroll: true });
        return;
      }
    }
    rowEl.focus({ preventScroll: true });
  }

  function onRowFocusIn(rowIndex: number, event: FocusEvent): void {
    activeRowIndex = rowIndex;
    const target = event.target as HTMLElement | null;
    const controlEl = target?.closest?.<HTMLElement>("[data-diff-cell-control]");
    activeControlKey = controlEl?.dataset.diffCellControl ?? null;
  }

  function enabledRowControlKeys(rowEl: HTMLElement): string[] {
    const keys: string[] = [];
    for (const node of rowEl.querySelectorAll<HTMLElement>("[data-diff-cell-control]")) {
      const key = node.dataset.diffCellControl;
      if (!key) continue;
      const focusable = node.matches("button, input") ? node : node.querySelector<HTMLElement>("button, input");
      if (focusable && !focusable.hasAttribute("disabled")) {
        keys.push(key);
      }
    }
    return keys;
  }

  function onRowKeydown(rowIndex: number, event: KeyboardEvent): void {
    if (event.metaKey || event.altKey) return;
    if (event.ctrlKey && event.key !== "Home" && event.key !== "End") return;
    const rowEl = event.currentTarget as HTMLElement | null;
    if (!rowEl) return;

    if (event.key === "ArrowDown") {
      event.preventDefault();
      void focusGridTarget(rowIndex + 1, null);
      return;
    }
    if (event.key === "ArrowUp") {
      event.preventDefault();
      void focusGridTarget(rowIndex - 1, null);
      return;
    }
    if (event.key === "Home") {
      event.preventDefault();
      if (!event.ctrlKey && effectiveRowControl(rowIndex) !== null) {
        void focusGridTarget(rowIndex, null);
      } else {
        void focusGridTarget(0, null);
      }
      return;
    }
    if (event.key === "End") {
      event.preventDefault();
      if (!event.ctrlKey && effectiveRowControl(rowIndex) !== null) {
        const keys = enabledRowControlKeys(rowEl);
        const lastKey = keys.at(-1) ?? null;
        void focusGridTarget(rowIndex, lastKey);
      } else {
        void focusGridTarget(renderedRowCount - 1, null);
      }
      return;
    }
    if (event.key === "ArrowRight" || event.key === "ArrowLeft") {
      event.preventDefault();
      const stops: (string | null)[] = [null, ...enabledRowControlKeys(rowEl)];
      const currentKey = effectiveRowControl(rowIndex);
      const currentPos = Math.max(0, stops.indexOf(currentKey));
      const nextPos =
        event.key === "ArrowRight"
          ? Math.min(stops.length - 1, currentPos + 1)
          : Math.max(0, currentPos - 1);
      void focusGridTarget(rowIndex, stops[nextPos] ?? null);
      return;
    }
    if (event.key === " " && event.target === rowEl) {
      event.preventDefault();
      if (!isWorkingTreeFile || whitespaceView) return;
      if (viewMode === "split") {
        const splitItem = splitRows[rowIndex];
        if (splitItem?.kind === "code") {
          const leftOk = splitItem.leftIndex >= 0 && lineSelectable(splitItem.leftIndex);
          const rightOk = splitItem.rightIndex >= 0 && lineSelectable(splitItem.rightIndex);
          if (leftOk) toggleLine(splitItem.leftIndex);
          if (rightOk && splitItem.rightIndex !== splitItem.leftIndex) toggleLine(splitItem.rightIndex);
        }
      } else if (lineSelectable(rowIndex)) {
        toggleLine(rowIndex);
      }
    }
  }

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
    const section = endsAtHead ? singleSection : null;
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

  // Strictly-equal reads of the selection fields the rail and the staging
  // checks walk: repoStore publishes a fresh object per keystroke and status
  // poll, and a bare `$repoStore.statuses` walk here — and the rail below,
  // whose path key sorts every entry — re-ran on each one.
  const selectionKind = $derived($repoStore.selectionKind);
  const repoStatuses = $derived($repoStore.statuses);
  let isWorkingTreeFile = $derived(
    selectionKind === "file" &&
      currentCommitId === null &&
      repoStatuses.some((s) => s.path === currentFilePath)
  );
  let isStaged = $derived($repoStore.selectedIsStaged);
  /** Set only where part of this file's unstaged changes can be discarded. */
  let discardableId = $derived(isWorkingTreeFile && !isStaged ? discardableWorktreeId(lines) : null);

  const viewedScopeKey = $derived(
    `${$currentRepoPath ?? ""}\u0000${currentCommitId ?? ""}\u0000${compareBase ?? pairLabel ?? ""}\u0000${isStaged ? "1" : "0"}`,
  );
  const viewedFiles = $derived(new Set($viewedFilesStore[viewedScopeKey] ?? []));
  let collapseViewed = $state(false);

  function setFileViewed(path: string, viewed: boolean): void {
    viewedFilesStore.setViewed(viewedScopeKey, path, viewed, viewedContentIds.get(path));
  }

  // Uncommitted changes move under their marks, and so does a range when a
  // branch it names gains commits; a commit's never do. A
  // diff still being read is the previous selection's, so it is not compared,
  // nor is one that Code left behind when it selected another file.
  const viewedContentIds = $derived.by(() =>
    (selectionKind === "range" && !pending) ||
    selectionKind === "file" && currentCommitId === null && !pending && outline.files.every((f) => f.path === currentFilePath)
      ? shownContentIds(lines, outline)
      : new Map<string, string>(),
  );
  $effect(() => {
    const ids = viewedContentIds;
    const scope = viewedScopeKey;
    untrack(() => viewedFilesStore.reconcile(scope, ids));
  });

  const reviewScopeKey = $derived(
    `diff:${$currentRepoPath ?? ""}\u0000${currentCommitId ?? ""}\u0000${compareBase ?? pairLabel ?? ""}`,
  );
  const reviewComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);
  const reviewCommentsByFile = $derived.by(() => {
    const counts = new Map<string, number>();
    for (const c of reviewComments) {
      counts.set(c.filePath, (counts.get(c.filePath) ?? 0) + 1);
    }
    return counts;
  });
  interface DiffCommentAnchor {
    filePath: string;
    startLine: number;
    endLine: number;
    side: ReviewCommentSide;
    snippet: string;
  }

  let commentComposer = $state<DiffCommentAnchor | null>(null);
  let commentDraftNote = $state("");
  let hydratedCommentKey: string | null = null;
  let commentsDrawerOpen = $state(false);
  let sendingReviewComments = $state(false);

  function commentDraftKeyFor(anchor: DiffCommentAnchor | null): string | null {
    if (!anchor) return null;
    return diffCommentDraftKey(
      reviewScopeKey,
      anchor.filePath,
      anchor.side,
      anchor.startLine,
      anchor.endLine,
    );
  }

  function sameCommentAnchor(a: DiffCommentAnchor, b: DiffCommentAnchor): boolean {
    return (
      a.filePath === b.filePath &&
      a.side === b.side &&
      a.startLine === b.startLine &&
      a.endLine === b.endLine
    );
  }

  const activeCommentDraftKey = $derived(commentDraftKeyFor(commentComposer));

  $effect(() => {
    const key = activeCommentDraftKey;
    if (!key || hydratedCommentKey !== key) return;
    if (commentDraftNote !== "") {
      composerDraftStore.set(key, { kind: "diff-comment", note: commentDraftNote });
    } else if (composerDraftStore.has(key)) {
      composerDraftStore.delete(key);
    }
  });

  function lineAnchorInfo(index: number): {
    filePath: string;
    lineNumber: number;
    side: ReviewCommentSide;
    snippet: string;
  } | null {
    const line = lines[index];
    if (!line || line.type === "hdr" || line.type === "meta" || line.type === "binary") return null;
    const filePath = languagePathForLine(outline, index, activeViewedPath) ?? activeViewedPath ?? "";
    if (!filePath) return null;
    const side: ReviewCommentSide = line.type === "del" ? "old" : line.type === "add" ? "new" : "ctx";
    const lineNumber = side === "old" ? (line.oldNo ?? line.newNo ?? 0) : (line.newNo ?? line.oldNo ?? 0);
    if (lineNumber <= 0) return null;
    return { filePath, lineNumber, side, snippet: line.content };
  }

  /** Counts the clicks on "Review with AI"; 0 while no review is open. */
  let aiReviewRun = $state(0);
  /** The diff on screen is of uncommitted work, so the whole of that can be reviewed. */
  const reviewsWorkingTree = $derived(selectionKind === "file" && currentCommitId === null && repoStatuses.length > 0);
  // Leaving the working tree closes the review: coming back to it is not a click.
  $effect(() => {
    if (!reviewsWorkingTree) aiReviewRun = 0;
  });

  /** Shows a finding: its line when this file is on screen, otherwise its file. */
  function jumpToFinding(finding: AiReviewFinding): void {
    const index = lines.findIndex((_, i) => {
      const at = lineAnchorInfo(i);
      return (
        at !== null &&
        at.filePath === finding.file_path &&
        at.lineNumber === finding.start_line &&
        (at.side === "old") === (finding.side === "old")
      );
    });
    if (index >= 0) scrollToLine(index);
    else if (finding.file_path !== currentFilePath) void repoStore.selectFileDiff(finding.file_path);
  }

  async function openCommentForAnchor(next: DiffCommentAnchor): Promise<void> {
    if (commentComposer && sameCommentAnchor(commentComposer, next)) return;
    if (commentComposer && commentDraftNote.trim().length > 0) {
      const ok = await confirmDiscardDraft({
        dirty: true,
        title: "Switch review comment?",
        message: "Discard your unsaved comment on the current line to comment on another line?",
        confirmLabel: "Discard and switch",
      });
      if (!ok) return;
      const prevKey = commentDraftKeyFor(commentComposer);
      if (prevKey) composerDraftStore.delete(prevKey);
    }
    const nextKey = commentDraftKeyFor(next);
    hydratedCommentKey = nextKey;
    commentComposer = next;
    commentDraftNote = nextKey
      ? (composerDraftStore.get<DiffCommentDraft>(nextKey)?.note ?? "")
      : "";
  }

  async function closeCommentComposer(): Promise<void> {
    const ok = await confirmDiscardDraft({
      dirty: commentDraftNote.trim().length > 0,
      title: "Discard review comment?",
      message: "Your unsaved review comment will be discarded.",
      confirmLabel: "Discard comment",
    });
    if (!ok) return;
    if (activeCommentDraftKey) composerDraftStore.delete(activeCommentDraftKey);
    hydratedCommentKey = null;
    commentComposer = null;
    commentDraftNote = "";
  }

  async function openCommentForLine(index: number): Promise<void> {
    const info = lineAnchorInfo(index);
    if (!info) return;
    await openCommentForAnchor({
      filePath: info.filePath,
      startLine: info.lineNumber,
      endLine: info.lineNumber,
      side: info.side,
      snippet: info.snippet,
    });
  }

  async function openCommentForSelection(): Promise<void> {
    if (selectedLines.size === 0) return;
    const indices = [...selectedLines].sort((a, b) => a - b);
    const infos = indices.map((idx) => lineAnchorInfo(idx)).filter((v): v is NonNullable<typeof v> => v !== null);
    if (infos.length === 0) return;
    const first = infos[0];
    const sameFile = infos.filter((i) => i.filePath === first.filePath);
    const startLine = Math.min(...sameFile.map((i) => i.lineNumber));
    const endLine = Math.max(...sameFile.map((i) => i.lineNumber));
    await openCommentForAnchor({
      filePath: first.filePath,
      startLine,
      endLine,
      side: first.side,
      snippet: sameFile.map((i) => i.snippet).join("\n"),
    });
  }

  function submitReviewComment(): void {
    if (!commentComposer || !commentDraftNote.trim()) return;
    const key = activeCommentDraftKey;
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
    if (key) composerDraftStore.delete(key);
    hydratedCommentKey = null;
    commentComposer = null;
    commentDraftNote = "";
  }

  function lineCommentCount(index: number): number {
    if (reviewComments.length === 0) return 0;
    const info = lineAnchorInfo(index);
    if (!info) return 0;
    return reviewComments.filter(
      (c) =>
        c.filePath === info.filePath &&
        c.side === info.side &&
        info.lineNumber >= c.startLine &&
        info.lineNumber <= c.endLine,
    ).length;
  }

  /** The thread this checkout's uncommitted changes were last opened from, if any. */
  const originThread = $derived(
    selectionKind === "file" && currentCommitId === null ? maviSummary.diffThread($currentRepoPath) : null,
  );

  async function sendReviewComments(target: "terminal" | "mavi", thread: { key: string; title: string } | null = null): Promise<void> {
    if (reviewComments.length === 0 || sendingReviewComments) return;
    sendingReviewComments = true;
    try {
      const outcome = await sendReviewQueue(
        reviewComments,
        { scopeKey: reviewScopeKey, target, checkout: $currentRepoPath ?? undefined, label: changeLabel, thread: thread?.title },
        {
          sendToTerminal: (text, checkout) => sendToAgentFromPage(text, checkout),
          sendToMavi: (text, onSent) => {
            if (!thread || !continueMaviThread(thread.key, text, { onSent })) composeMaviThread(text, { onSent });
          },
        },
      );
      if (outcome) toastStore[outcome.kind](outcome.message);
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
    Boolean($currentRepoPath && !truncatedSource),
  );

  async function expandHunkContext(meta: HunkExpansionMeta, direction: "above" | "below"): Promise<void> {
    if (!canExpandContext || !meta.filePath || expandingHunkKey === meta.key) return;
    const repoPath = $currentRepoPath;
    const source = contextSourceFor(shownDiff());
    if (!repoPath || !source) return;
    const diffAtRequest = allLines;
    const selectionAtRequest = viewSelectionKey;
    expandingHunkKey = meta.key;
    try {
      if (!fileContextCache.has(meta.filePath)) {
        const raw = await invoke<string>("cmd_get_file_content", {
          repoPath,
          filePath: meta.filePath,
          commitId: source.commitId,
          fromIndex: source.fromIndex,
        });
        // Another diff is on screen now: this text is not its context.
        if (allLines !== diffAtRequest || viewSelectionKey !== selectionAtRequest) return;
        const split = contextLines(raw, source, diffAtRequest);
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
  const selectedParentIndex = $derived($repoStore.selectedCommitParentIndex);
  const activeParentIndex = $derived(selectedParentIndex ?? 1);
  const mergeParents = $derived(
    $repoStore.selectionKind === "commit" &&
      compareBase === null &&
      details &&
      details.id === currentCommitId &&
      details.parent_ids.length > 1
      ? details.parent_ids
      : [],
  );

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
    // The strictly-equal derived, never `$repoStore.selectedCommitParentIndex`:
    // a whole-store read re-ran this on every keystroke and status poll.
    const parentIndex: number | null = selectedParentIndex;
    const fetchKey = commitId ? `${commitId}:${parentIndex ?? 1}` : null;
    void filesRetry;
    // Nothing to fetch when there is no commit, when the graph store's
    // details already cover this one, or when a comparison is on screen (its
    // files are the comparison's, read below, not the target commit's own).
    if (!repo || !commitId || !fetchKey || compareBase !== null || details?.id === commitId) return;
    if (fetchedFor === fetchKey) return;
    fetchedFor = fetchKey;
    filesGuard?.cancel();
    const guard = createAsyncGuard();
    filesGuard = guard;
    void (async () => {
      try {
        const files = await invoke<CommitFileChange[]>("cmd_get_commit_files", {
          repoPath: repo,
          commitId,
          ...(parentIndex != null && parentIndex > 1 ? { parentIndex } : {}),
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

  /** The file list of the range or the stash entry on screen. */
  let fetchedRange = $state<
    | { key: string; files: CompareFiles; error: null }
    | { key: string; files: null; error: string }
    | null
  >(null);
  /** The range and whole diff the list was last asked for with. Plain, never $state. */
  let rangeFetchedFor: string | null = null;
  let rangeFetchedText: string | null = null;
  let rangeGuard: AsyncGuard | null = null;
  // Branch names repeat across repositories, unlike a comparison's commit ids.
  const rangeKey = $derived(pairLabel ? `${$currentRepoPath ?? ""}\u0000${pairLabel}` : null);
  /** The whole range's patch while it is what is shown; null under one file of it. */
  const rangeWholeText = $derived(rangeKey !== null && currentFilePath === null ? $repoStore.selectedDiff : null);

  $effect(() => {
    const repo = $currentRepoPath;
    const key = rangeKey;
    const from = rangeFrom;
    const to = rangeTo;
    const stash = stashOid;
    const text = rangeWholeText;
    void filesRetry;
    if (!repo || !key) {
      rangeFetchedFor = null;
      return;
    }
    // A branch name can move: the same range read again with another patch has
    // another file list. Opening one file of it changes neither.
    if (rangeFetchedFor === key && (text === null || text === rangeFetchedText)) return;
    rangeFetchedFor = key;
    rangeFetchedText = text;
    rangeGuard?.cancel();
    const guard = createAsyncGuard();
    rangeGuard = guard;
    void (async () => {
      try {
        const files = stash
          ? await invoke<CompareFiles>("cmd_stash_files", { repoPath: repo, oid: stash })
          : await invoke<CompareFiles>("cmd_get_range_files", { repoPath: repo, from, to });
        if (guard.isLive()) fetchedRange = { key, files, error: null };
      } catch (error) {
        if (guard.isLive()) fetchedRange = { key, files: null, error: formatError(error) };
      }
    })();
  });

  $effect(() => () => rangeGuard?.cancel());

  /** The file list the comparison, range or stash on screen was answered with, once it has landed. */
  const pairRead = $derived(
    rangeKey !== null ? (fetchedRange?.key === rangeKey ? fetchedRange : null) : compareRead,
  );
  /** True while the change on screen is between two revisions, not one commit's or the working tree's. */
  const betweenTwo = $derived(compareKey !== null || rangeKey !== null);

  /** The files of the change on screen, from whichever source has them. */
  const commitFiles = $derived.by<CommitFileChange[] | null>(() => {
    if (betweenTwo) return pairRead?.files?.files ?? null;
    const commitId = $repoStore.selectedCommitId;
    if (!commitId) return null;
    if (details?.id === commitId) return details.changed_files;
    if (fetchedFiles?.commitId === commitId) return fetchedFiles.files;
    return null;
  });

  /** Why the file list of the change on screen is missing, when its read failed. */
  const filesError = $derived(
    betweenTwo
      ? (pairRead?.error ?? null)
      : fetchedFiles?.commitId === $repoStore.selectedCommitId
        ? (fetchedFiles?.error ?? null)
        : null,
  );

  const filesFailure = $derived(
    filesError
      ? describeFailure(
          {
            verb: "list",
            object:
              rangeKey !== null
                ? stashOid
                  ? "the files of this stash"
                  : "the files of this range"
                : compareBase !== null
                  ? "the files of the compared commits"
                  : "the files of this commit",
          },
          filesError,
        )
      : null,
  );

  function retryCommitFiles(): void {
    fetchedFor = null;
    compareFetchedFor = null;
    rangeFetchedFor = null;
    filesRetry += 1;
  }

  const rail = $derived(
    buildFileRail({
      // The store's own record of how the selection was made. Inferring it
      // from which ids are set read a range selection (no commit) as a
      // worktree file, and offered the working tree's files beside a branch
      // comparison.
      selectionKind,
      // Only this change's own file list may be shown: a stale one from the
      // previously selected commit would offer files that are not in the diff
      // on screen.
      commitFiles,
      commitFilesTruncated:
        betweenTwo
          ? pairRead?.files?.truncated === true
          : details?.files_list_truncated === true,
      commitFilesTotal: betweenTwo ? 0 : (details?.files_total_count ?? 0),
      statuses: repoStatuses,
    }),
  );
  const position = $derived(
    railPosition(rail, currentFilePath, isStaged),
  );
  const prevFile = $derived(
    stepFile(rail, currentFilePath, isStaged, -1),
  );
  const nextFile = $derived(
    stepFile(rail, currentFilePath, isStaged, 1),
  );

  // --- History tab ----------------------------------------------------------
  // The rows the Graph view draws; `CommitGraphRail` reads the rest (refs,
  // decorations, older pages, the hover card's reads) from the same stores.
  const historyRows = $derived($graphStore.rows);

  /** What the rail's change line says is on screen. */
  const changeLabel = $derived.by(() => {
    const commitId = currentCommitId;
    if (!commitId) {
      if (stashName) return `Stash: ${stashName}`;
      return rangeLabel ? `Range ${rangeLabel}` : "Uncommitted changes";
    }
    const row = historyRows.find((r) => r.id === commitId || r.id.startsWith(commitId));
    if (row) return commitLabel(row.summary);
    if (details?.id === commitId) return commitLabel(details.summary);
    return shortHash(commitId);
  });
  // A queue too large for one agent message goes one batch per send. Progress is
  // kept per comment, not as a batch index, so removing or editing a comment
  // between sends cannot make another one skip its turn.
  const reviewSendPlan = $derived(planReviewCommentSend(reviewComments, reviewScopeKey, $reviewSendProgressStore[reviewScopeKey] ?? NO_REVIEW_COMMENT_SEND_PROGRESS));
  const reviewBatch = $derived(
    partitionReviewCommentsForAgent(reviewSendPlan.pending, { label: changeLabel, alreadySent: reviewSendPlan.alreadySent })[0],
  );
  const comparingLabel = $derived(
    compareBase !== null && currentCommitId ? compareLabel(compareBase, currentCommitId) : null,
  );

  const hasRail = $derived(rail.entries.length > 0 || historyRows.length > 0 || $currentRepoPath !== null);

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

  function shownDiff() {
    return popoutSelectionFrom($repoStore);
  }

  async function jumpToDiffSymbol(symbolName: string): Promise<void> {
    const repo = $currentRepoPath;
    if (!repo || !symbolName) return;
    const currentPath = activeViewedPath ?? currentSection?.path ?? currentFilePath ?? "";
    // Read before the lookup: the reader may scroll on while it runs.
    const selection = shownDiff();
    const origin: SymbolJumpOrigin | null = selection && {
      repoPath: repo,
      selection,
      filePath: currentSection?.path ?? currentPath,
      symbolName,
      viewMode,
      unifiedScroll,
      splitScroll,
    };
    const resolved = await resolveSymbolDefinition(repo, symbolName, currentPath);
    if (!resolved) {
      toastStore.info(`No DevMap definition found for "${symbolName}".`);
      return;
    }
    if (origin) symbolNavigationStore.leave(origin);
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
    "diff.find",
    "diff.find_next",
    "diff.find_prev",
    "diff.open_in_editor",
    "diff.toggle_history",
    "diff.toggle_turns",
    "diff.next_file",
    "diff.prev_file",
    "diff.next_hunk",
    "diff.prev_hunk",
    "diff.rail_next_file",
    "diff.rail_prev_file",
    "diff.stage_line",
    "diff.unstage_line",
    "git.stage_file",
    "git.unstage_file",
    "git.stage_hunk",
    "git.unstage_hunk",
    "git.discard_changes",
    "code.goto_definition",
  ]);

  async function discardSelectedFile() {
    const path = $repoStore.selectedFilePath;
    if (!path || stagingBlocked) return;
    await runFileDiscard({ store: repoStore, ask: askConfirm, say: toastStore.add, path });
  }

  function runDiffKeyAction(action: string): boolean {
    switch (action) {
      case "diff.find":
        if (searchScope) return false;
        if (showingImage) {
          if (!isTextSvgDiff) return false;
          svgDiffView = "code";
        }
        openSearch();
        return true;
      case "diff.find_next":
        stepSearch(1);
        return true;
      case "diff.find_prev":
        stepSearch(-1);
        return true;
      case "diff.open_in_editor":
        void openActiveInPreferredEditor();
        return true;
      case "diff.toggle_history":
        toggleHistory();
        return true;
      case "diff.toggle_turns":
        if ($repoStore.currentPath === null) return false;
        toggleTurns();
        return true;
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
      case "diff.rail_next_file":
        if (!nextFile) return false;
        openRailEntry(nextFile);
        return true;
      case "diff.rail_prev_file":
        if (!prevFile) return false;
        openRailEntry(prevFile);
        return true;
      case "diff.stage_line": {
        if (!isWorkingTreeFile || isStaged || stagingBlocked) return false;
        if (selectedLines.size > 0) {
          void stageSelected(true);
        } else {
          const activeLineIdx =
            viewMode === "split" ? lineForSplitRow(splitModel, effectiveActiveRow) : effectiveActiveRow;
          const activeInGrid =
            typeof document !== "undefined" &&
            document.activeElement instanceof Node &&
            bodyEl?.contains(document.activeElement) === true;
          const targetHunk =
            (activeInGrid ? hunkAt(sectionAt(outline, activeLineIdx), activeLineIdx) : null) ?? currentHunk;
          if (targetHunk) void stageHunk(targetHunk.index);
        }
        return true;
      }
      case "diff.unstage_line": {
        if (!isWorkingTreeFile || !isStaged || stagingBlocked) return false;
        if (selectedLines.size > 0) {
          void stageSelected(false);
        } else {
          const activeLineIdx =
            viewMode === "split" ? lineForSplitRow(splitModel, effectiveActiveRow) : effectiveActiveRow;
          const activeInGrid =
            typeof document !== "undefined" &&
            document.activeElement instanceof Node &&
            bodyEl?.contains(document.activeElement) === true;
          const targetHunk =
            (activeInGrid ? hunkAt(sectionAt(outline, activeLineIdx), activeLineIdx) : null) ?? currentHunk;
          if (targetHunk) void stageHunk(targetHunk.index);
        }
        return true;
      }
      case "git.stage_file":
        if (!isWorkingTreeFile || !$repoStore.selectedFilePath) return false;
        if (isStaged || stagingBlocked) return true;
        void toggleSelectedFileStaged();
        return true;
      case "git.unstage_file":
        if (!isWorkingTreeFile || !$repoStore.selectedFilePath) return false;
        if (!isStaged || stagingBlocked) return true;
        void toggleSelectedFileStaged();
        return true;
      case "git.stage_hunk":
        if (!isWorkingTreeFile || isStaged || stagingBlocked || !currentHunk) return false;
        void stageHunk(currentHunk.index);
        return true;
      case "git.unstage_hunk":
        if (!isWorkingTreeFile || !isStaged || stagingBlocked || !currentHunk) return false;
        void stageHunk(currentHunk.index);
        return true;
      case "git.discard_changes":
        if (!isWorkingTreeFile || !$repoStore.selectedFilePath) return false;
        if (stagingBlocked) return true;
        void discardSelectedFile();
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
    const onStageBox = target?.closest?.("[data-diff-stage-box]") != null;

    // Allow diff line staging/unstaging shortcuts (s / u) directly from stageBox buttons.
    if (
      onStageBox &&
      !typing &&
      !event.metaKey &&
      !event.ctrlKey &&
      !event.altKey &&
      isSurfaceShortcutEligible(rootEl, target) &&
      inPane
    ) {
      const stageHit = keymapStore.resolve(event, "diff", macos);
      if (
        stageHit?.kind === "action" &&
        (stageHit.action === "diff.stage_line" || stageHit.action === "diff.unstage_line")
      ) {
        if (runDiffKeyAction(stageHit.action)) {
          event.preventDefault();
          return;
        }
      }
    }

    // Diff search and match-stepping actions (allowed while typing when focused in diff).
    const diffInputHit = keymapStore.resolve(event, "diff", macos);
    if (
      diffInputHit?.kind === "action" &&
      (diffInputHit.action === "diff.find" ||
        diffInputHit.action === "diff.find_next" ||
        diffInputHit.action === "diff.find_prev")
    ) {
      if (runDiffKeyAction(diffInputHit.action)) {
        event.preventDefault();
        return;
      }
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
    if (enterInDiff) {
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
    } else if (!event.altKey) {
      bracketPrefix = null;
    }
    // Non-typing diff-scoped chords with modifiers (e.g. Alt+H/T/PgUp/PgDn/Arrows
    // or custom rebinds) when focus is anywhere in the diff pane.
    if (!typing && (event.altKey || event.metaKey || event.ctrlKey)) {
      const modHit = keymapStore.resolve(event, "diff", macos);
      if (modHit?.kind === "unbound") {
        event.preventDefault();
        return;
      }
      if (modHit?.kind === "action" && DIFF_OWNED_ACTIONS.has(modHit.action)) {
        if (runDiffKeyAction(modHit.action)) {
          event.preventDefault();
          return;
        }
      }
    }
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
    if (rail.source === "range" && rangeFrom && rangeTo) {
      void repoStore.selectRangeFileDiff(rangeFrom, rangeTo, entry.path);
      return;
    }
    if (rail.source === "stash" && stashOid) {
      void repoStore.selectStashFileDiff(stashOid, entry.path);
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

  async function stageHunk(hunkIndex: number) {
    if (stagingBlocked || !$repoStore.selectedFilePath) return;
    const patch = buildFilePatchForHunk(lines, $repoStore.selectedFilePath, hunkIndex);
    if (!patch) return;
    const staging = !isStaged;
    const outcome = await repoStore.stageSelectivePatch(patch, staging, shownIndexId(lines, staging));
    const failurePrefix = staging ? "Couldn't stage the hunk" : "Couldn't unstage the hunk";
    if (!reportFailure(outcome, failurePrefix)) {
      announceStaging(failureLine(failurePrefix, outcome.error));
      return;
    }
    selectedLines = new Set();
    announceStaging(staging ? "Staged hunk" : "Unstaged hunk");
  }

  /** How long the Undo of a discard is offered: longer than for work Git still names. */
  const DISCARD_UNDO_MS = 30_000;

  async function discardPatch(patch: FilePatch | null, what: string) {
    if (stagingBlocked || !discardableId || !patch) return;
    const target = repoStore.captureTarget();
    const outcome = await repoStore.discardSelectivePatch(patch, discardableId, target);
    if (!reportFailure(outcome, `Couldn't discard ${what}`)) return;
    selectedLines = new Set();
    const token = outcome.output;
    if (!token) return;
    const name = patch.new_path.split("/").pop() ?? patch.new_path;
    toastStore.info(
      `Discarded ${what} in ${name}`,
      {
        label: "Undo",
        onClick: async () =>
          reportFailure(await repoStore.undoSelectiveDiscard(token, target), "Couldn't undo the discard"),
      },
      DISCARD_UNDO_MS,
    );
  }

  async function discardHunk(hunkIndex: number) {
    const path = $repoStore.selectedFilePath;
    if (path) await discardPatch(buildFilePatchForHunk(lines, path, hunkIndex), "1 hunk");
  }

  async function discardSelected() {
    const path = $repoStore.selectedFilePath;
    if (!path || selectedLines.size === 0) return;
    const count = selectedLines.size;
    await discardPatch(
      buildFilePatchFromLines(lines, path, selectedLines),
      `${count} line${count === 1 ? "" : "s"}`,
    );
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
    if (stagingBlocked || !$repoStore.selectedFilePath || selectedLines.size === 0) return;
    const count = selectedLines.size;
    const patch = buildFilePatchFromLines(lines, $repoStore.selectedFilePath, selectedLines);
    if (!patch) return;
    const outcome = await repoStore.stageSelectivePatch(patch, isStaging, shownIndexId(lines, isStaging));
    const what = `${count} line${count === 1 ? "" : "s"}`;
    const failurePrefix = isStaging ? `Couldn't stage ${what}` : `Couldn't unstage ${what}`;
    if (!reportFailure(outcome, failurePrefix)) {
      announceStaging(failureLine(failurePrefix, outcome.error));
      return;
    }
    selectedLines = new Set();
    announceStaging(isStaging ? `Staged ${what}` : `Unstaged ${what}`);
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

  const graphSelectedCommit = $derived($graphStore.selectedCommit);
  let selectedGraphRow = $derived.by(() => {
    const id = currentCommitId;
    if (!id) return null;
    return (
      historyRows.find((row) => row.id === id) ??
      (graphSelectedCommit?.id === id ? graphSelectedCommit : null)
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
    return spansFor(line, text, languageForLine(index), syntaxActive, ranges);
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
  const lfsPointerDiff = $derived(
    outline.files.length <= 1 ? detectLfsPointerDiff(lines) : null,
  );
  let lfsShowRaw = $state(false);
  let lfsOldPreview = $state<LfsObjectPreview | null>(null);
  let lfsNewPreview = $state<LfsObjectPreview | null>(null);
  let lfsPreviewLoading = $state(false);
  let lfsPreviewError = $state<string | null>(null);
  let lfsPulling = $state(false);
  let lfsPullProgress = $state<RepoTaskProgressEvent | null>(null);
  let lfsPullError = $state<string | null>(null);
  let lfsPreviewNonce = $state(0);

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
    isSingleImageCandidate &&
      (!lfsPointerDiff || !lfsShowRaw) &&
      (!isTextSvgDiff || svgDiffView === "visual"),
  );
  const showingLfsCard = $derived(Boolean(lfsPointerDiff) && !lfsShowRaw && !showingImage);
  const showingLfsImageBanner = $derived(Boolean(lfsPointerDiff) && !lfsShowRaw && showingImage);
  const lfsNeedsPull = $derived.by(() => {
    if (!lfsPointerDiff) return false;
    const oldMissing = Boolean(lfsPointerDiff.oldPointer && lfsOldPreview && !lfsOldPreview.downloaded);
    const newMissing = Boolean(lfsPointerDiff.newPointer && lfsNewPreview && !lfsNewPreview.downloaded);
    return oldMissing || newMissing;
  });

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
      $repoStore.selectedCommitParentIndex ?? 1,
      compareBase ?? pairLabel ?? "",
      $repoStore.selectedIsStaged,
      $repoStore.selectedIgnoreWhitespace,
    ].join("\u0000"),
  );
  const selectedDiffText = $derived($repoStore.selectedDiff);

  $effect(() => {
    void viewSelectionKey;
    untrack(() => {
      selectedLines = new Set();
      isDragging = false;
      dragAnchor = null;
      unifiedScroll = 0;
      splitScroll = 0;
      activeRowIndex = 0;
      activeControlKey = null;
      forceWrapOverride = false;
      commentComposer = null;
      lfsShowRaw = false;
      lfsPullError = null;
      lfsPullProgress = null;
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

  // A diff opened any other way than its Return control ends that way back.
  onMount(() => symbolNavigationStore.forget());

  // The return from a jump-to-definition: once the diff it left has landed, put
  // the reader where they were. Declared after the reset above, which starts
  // that diff at its top in the same flush. A return the reader has replaced
  // with another diff is dropped rather than kept for a later visit.
  const symbolRestore = symbolNavigationStore.restore;
  $effect(() => {
    if (!$symbolRestore || pending) return;
    void viewSelectionKey;
    untrack(() => {
      const place = symbolNavigationStore.consumeRestore();
      if (!place || !isOriginSelection(place, $currentRepoPath, shownDiff())) return;
      viewMode = place.viewMode;
      unifiedScroll = place.unifiedScroll;
      splitScroll = place.splitScroll;
    });
  });

  /** Toggling layout keeps the reader's place instead of jumping to the top. */
  function setViewMode(next: "unified" | "split"): void {
    if (next === viewMode) return;
    const anchor = topLineIndex;
    const prevActiveLine =
      viewMode === "split" ? lineForSplitRow(splitModel, effectiveActiveRow) : effectiveActiveRow;
    viewMode = next;
    activeRowIndex = next === "split" ? splitRowForLine(splitModel, prevActiveLine) : prevActiveLine;
    activeControlKey = null;
    const row = next === "split" ? splitRowForLine(splitModel, anchor) : anchor;
    const count = next === "split" ? splitRows.length : lines.length;
    const offset = Math.max(0, row * ROW_HEIGHT);
    if (next === "split") splitScroll = Math.min(offset, Math.max(0, count * ROW_HEIGHT - viewportHeight));
    else unifiedScroll = Math.min(offset, Math.max(0, count * ROW_HEIGHT - viewportHeight));
  }

  let lfsPreviewKey: string | null = null;

  $effect(() => {
    const repo = $currentRepoPath;
    const pointerDiff = lfsPointerDiff;
    const path = singleSection?.path ?? currentFilePath;
    const nonce = lfsPreviewNonce;
    const key =
      repo && pointerDiff
        ? `${repo}\u0000${path ?? ""}\u0000${pointerDiff.oldPointer?.oid ?? ""}\u0000${pointerDiff.newPointer?.oid ?? ""}\u0000${nonce}`
        : null;
    if (key === lfsPreviewKey) return;
    lfsPreviewKey = key;
    lfsOldPreview = null;
    lfsNewPreview = null;
    lfsPreviewError = null;
    if (!key || !repo || !pointerDiff) {
      lfsPreviewLoading = false;
      return;
    }
    lfsPreviewLoading = true;
    void (async () => {
      try {
        const [oldPrev, newPrev] = await Promise.all([
          pointerDiff.oldPointer
            ? invoke<LfsObjectPreview>("cmd_lfs_read_object_preview", {
                repoPath: repo,
                oid: pointerDiff.oldPointer.oid,
                filePath: path ?? null,
                includeBlob: false,
              })
            : Promise.resolve(null),
          pointerDiff.newPointer
            ? invoke<LfsObjectPreview>("cmd_lfs_read_object_preview", {
                repoPath: repo,
                oid: pointerDiff.newPointer.oid,
                filePath: path ?? null,
                includeBlob: false,
              })
            : Promise.resolve(null),
        ]);
        if (lfsPreviewKey !== key) return;
        lfsOldPreview = oldPrev;
        lfsNewPreview = newPrev;
      } catch (err) {
        if (lfsPreviewKey !== key) return;
        lfsPreviewError = formatError(err);
      } finally {
        if (lfsPreviewKey === key) lfsPreviewLoading = false;
      }
    })();
  });

  async function pullLfsObjects(): Promise<void> {
    const repo = $currentRepoPath;
    if (!repo || lfsPulling) return;
    lfsPulling = true;
    lfsPullError = null;
    lfsPullProgress = null;
    const operationId = nextOperationId("lfs-pull");
    let unlisten: UnlistenFn | null = null;
    try {
      try {
        unlisten = await listen<RepoTaskProgressEvent>(REPO_TASK_PROGRESS_EVENT, (event) => {
          if (event.payload?.operation_id === operationId) {
            lfsPullProgress = event.payload;
          }
        });
      } catch {
        // Non-Tauri browser harness environments do not provide Tauri event listeners.
      }
      await invoke("cmd_lfs_pull", { repoPath: repo, operationId });
      lfsPreviewNonce += 1;
      toastStore.success("Git LFS objects pulled");
    } catch (err) {
      lfsPullError = formatError(err);
      toastStore.error(`Git LFS pull failed: ${lfsPullError}`);
    } finally {
      unlisten?.();
      lfsPulling = false;
    }
  }

  let imageBlobKey: string | null = null;
  /** What the current key reads, kept so Retry asks again for exactly that. */
  let imageRequest: {
    key: string;
    repo: string;
    path: string;
    commitId: string | null;
    /** 1-based merge parent index for commit diffs (default 1). */
    parentIndex: number;
    /** Resolved parent OID when commit details are loaded. */
    parentOid: string | null;
    /** The old side's commit when a comparison is on screen; else the commit's parent. */
    baseId: string | null;
    /** The older end of a range; its old side is where `commitId` left it, not the end itself. */
    rangeFrom: string | null;
    /** A stash entry keeps its untracked files in its third parent, not in itself. */
    stash: boolean;
    oldLfsPointer: LfsPointer | null;
    newLfsPointer: LfsPointer | null;
    isLfsPointerDiff: boolean;
  } | null = null;

  $effect(() => {
    const path = singleSection?.path ?? currentFilePath;
    const repo = $currentRepoPath;
    const commitId = currentCommitId ?? rangeTo ?? stashOid;
    const from = rangeFrom;
    const parentIndex = activeParentIndex;
    const parentOid =
      commitId && details?.id === commitId ? (details.parent_ids[parentIndex - 1] ?? null) : null;
    const baseId = compareBase;
    const pointerDiff = lfsPointerDiff;
    const nonce = lfsPreviewNonce;
    const key =
      showingImage && path && repo
        ? `${repo}\u0000${path}\u0000${commitId ?? ""}\u0000${parentIndex}\u0000${parentOid ?? ""}\u0000${baseId ?? from ?? ""}\u0000${pointerDiff?.oldPointer?.oid ?? ""}\u0000${pointerDiff?.newPointer?.oid ?? ""}\u0000${nonce}`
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
    const request = {
      key,
      repo,
      path,
      commitId: commitId || null,
      parentIndex,
      parentOid,
      baseId,
      rangeFrom: from,
      stash: stashOid !== null,
      oldLfsPointer: pointerDiff?.oldPointer ?? null,
      newLfsPointer: pointerDiff?.newPointer ?? null,
      isLfsPointerDiff: Boolean(pointerDiff),
    };
    imageRequest = request;
    void loadImageBlobs(request);
  });

  /** One side's read, settled either way: a throw is a reason, not a lost picture. */
  async function readImageSide(
    repo: string,
    path: string,
    commitId: string | null,
    lfsSide?: { readonly pointer: LfsPointer | null; readonly isLfsDiff: boolean },
  ): Promise<LoadedImageSide> {
    try {
      if (lfsSide?.isLfsDiff) {
        if (!lfsSide.pointer) {
          return { blob: null, path, readError: null };
        }
        const preview = await invoke<LfsObjectPreview>("cmd_lfs_read_object_preview", {
          repoPath: repo,
          oid: lfsSide.pointer.oid,
          filePath: path,
          includeBlob: true,
        });
        if (!preview.downloaded) {
          return {
            blob: null,
            path,
            readError: "Git LFS object is not downloaded locally. Use Pull LFS objects above to preview.",
          };
        }
        if (preview.oversize) {
          return {
            blob: null,
            path,
            readError: `Git LFS object (${formatTransferBytes(preview.size_bytes ?? lfsSide.pointer.size)}) exceeds the ${formatTransferBytes(preview.max_bytes)} preview limit.`,
          };
        }
        return {
          blob: preview.blob ?? null,
          path,
          readError: preview.blob ? null : "Local Git LFS object could not be decoded as an image.",
        };
      }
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

  /** Where `to` left `from`, the commit a range's old side is read at; null when git could not say. */
  async function rangeStart(repo: string, from: string, to: string): Promise<string | null> {
    try {
      const row = await invoke<ProvenanceFreshness>("cmd_provenance_freshness", {
        repoPath: repo,
        commitSha: to,
        baseBranch: from,
      });
      return row.merge_base;
    } catch {
      return null;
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
    parentIndex: number;
    parentOid: string | null;
    baseId: string | null;
    rangeFrom: string | null;
    /** A stash entry keeps its untracked files in its third parent, not in itself. */
    stash: boolean;
    oldLfsPointer: LfsPointer | null;
    newLfsPointer: LfsPointer | null;
    isLfsPointerDiff: boolean;
  }): Promise<void> {
    imageLoading = true;
    // A comparison's old side is its base; a commit's is its chosen merge
    // parent (resolved OID or `commitId^N`); a range's is its merge base; the
    // working tree's is HEAD.
    const start =
      request.rangeFrom && request.commitId && !request.isLfsPointerDiff
        ? await rangeStart(request.repo, request.rangeFrom, request.commitId)
        : null;
    if (imageBlobKey !== request.key) return;
    const previousRev =
      start ??
      request.baseId ??
      (request.commitId
        ? (request.parentOid ??
          (request.parentIndex > 1
            ? `${request.commitId}^${request.parentIndex}`
            : `${request.commitId}^`))
        : "HEAD");
    const [current, previous] = await Promise.all([
      readImageSide(request.repo, request.path, request.commitId, {
        pointer: request.newLfsPointer,
        isLfsDiff: request.isLfsPointerDiff,
      }),
      request.rangeFrom && !start && !request.isLfsPointerDiff
        ? { blob: null, path: request.path, readError: "Couldn't tell which commit this range starts from." }
        : readImageSide(request.repo, request.path, previousRev, {
            pointer: request.oldLfsPointer,
            isLfsDiff: request.isLfsPointerDiff,
          }),
    ]);
    if (imageBlobKey !== request.key) return;
    if (request.stash && !current.blob && !request.isLfsPointerDiff) {
      const untracked = await readImageSide(request.repo, request.path, `${request.commitId}^3`);
      if (imageBlobKey !== request.key) return;
      newImageSide = untracked.blob ? untracked : current;
    } else {
      newImageSide = current;
    }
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
      selectedRangeFrom: from,
      selectedRangeTo: to,
      selectedStash: stash,
      selectedFilePath: path,
      selectedIsStaged: staged,
      selectionKind,
    } = $repoStore;
    if (selectionKind === "range" && from && to) {
      if (path) void repoStore.selectRangeFileDiff(from, to, path);
      else void repoStore.selectRangeDiff(from, to);
    } else if (selectionKind === "stash" && stash) {
      if (path) void repoStore.selectStashFileDiff(stash, path);
      else void repoStore.selectStashDiff(stash);
    } else if (selectionKind === "compare" && base && commitId) {
      if (path) void repoStore.selectCompareFileDiff(base, commitId, path);
      else void repoStore.selectCompareDiff(base, commitId);
    } else if (commitId && path) void repoStore.selectCommitFileDiff(commitId, path);
    else if (commitId) void repoStore.selectCommitDiff(commitId);
    else if (path) void repoStore.selectFileDiff(path, staged);
  }
</script>

<!-- Root-level: `svelte:window` may not sit inside a block, and the
     shortcuts must work in every body branch. A staging drag ends with its
     pointer capture: when the row it started on is scrolled out of the list,
     no row hears the release, and the browser reports the loss up here. -->
<svelte:window onkeydown={onWindowKeydown} onlostpointercapture={onLinePointerUp} />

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
        {#if !isStaged && !stagingBlocked}
          <button
            type="button"
            onclick={() => void discardSelectedFile()}
            class="gp-btn text-danger"
            data-size="sm"
            title="Discard every unstaged change to this file"
          >
            <Trash2 size={13} />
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
        <LazyMount load={loadAgentCommitMenu} name="Agent commit menu" props={{ align: "right" }} />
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

        {#if reviewsWorkingTree}
          <button
            type="button"
            onclick={() => (aiReviewRun += 1)}
            disabled={!$aiReadiness.ready}
            title={$aiReadiness.ready
              ? `Review all uncommitted changes with ${describeAiTarget($aiReadiness)}`
              : ($aiReadiness.reason || "No model is available to review these changes.")}
            class="gp-btn text-textMuted"
            data-size="sm"
            data-testid="diff-ai-review"
            aria-label="Review uncommitted changes with AI"
          >
            <Sparkles size={13} />
            <span class="hidden md:inline">Review with AI</span>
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
              {#if reviewBatch && reviewBatch.batchCount > 1}
                Send batch {reviewBatch.batchIndex + 1} of {reviewBatch.batchCount} ({reviewBatch.comments.length} of {reviewSendPlan.pending.length} unsent review comments) to agent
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
          <WrapText size={13} />
          <span class="hidden md:inline">Wrap</span>
        </button>

        {#if mergeParents.length > 1}
          <div class="gp-segmented" role="group" aria-label="Merge parent" data-testid="diff-merge-parents">
            {#each mergeParents as parentId, i (parentId)}
              {@const parentNum = i + 1}
              <button
                type="button"
                onclick={() => repoStore.setCommitParentIndex(parentNum)}
                aria-pressed={activeParentIndex === parentNum}
                data-active={activeParentIndex === parentNum ? "true" : "false"}
                title={`Diff against Parent ${parentNum} (${shortHash(parentId, 8)})`}
                class="gp-seg-btn"
              >
                Parent {parentNum}
              </button>
            {/each}
          </div>
        {/if}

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
        {#if !detached}
          <button
            type="button"
            class="gp-icon-btn text-textMuted"
            data-size="sm"
            data-testid="diff-popout-btn"
            title="Pop out DiffViewer into a separate window"
            aria-label="Pop out DiffViewer"
            onclick={() =>
              void openPopoutOrReport("diff", $currentRepoPath, toastStore.error, {
                selection: popoutSelectionFrom($repoStore),
              })}
          >
            <PictureInPicture2 size={13} />
          </button>
        {/if}
      {/if}
    </div>
  </div>

  {#if !wrapAvailable && !showingImage && !showingLfsCard && !showEmpty && !pending && !diffError}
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

  {#if reviewsWorkingTree && aiReviewRun > 0}
    <!-- Keyed by the click: pressing the button again asks again. -->
    {#key aiReviewRun}
      <div class="mx-3 mt-2 max-h-80 shrink-0 overflow-y-auto font-sans" data-testid="diff-ai-review-panel">
        <AiReviewPanel
          repoPath={$currentRepoPath}
          target={{ kind: "working_tree" }}
          subject="your uncommitted changes"
          autostart
          onJump={jumpToFinding}
          onClose={() => (aiReviewRun = 0)}
        />
      </div>
    {/key}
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
        currentPath={currentFilePath}
        currentIsStaged={isStaged}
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
            selectedCommitId={currentCommitId ?? stashOid}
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
              onRestored: () => {
                void repoStore.refresh($repoStore.currentPath ?? undefined);
              },
            }}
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

      {#if lfsPointerDiff && lfsShowRaw && !pending && !diffError}
        <div
          class="flex shrink-0 items-center justify-between gap-2 bg-surface px-3 py-1.5 font-sans text-meta text-textMuted"
          data-testid="diff-lfs-raw-banner"
        >
          <span class="flex items-center gap-1.5">
            <HardDrive size={13} class="text-accent shrink-0" />
            <span>Showing raw Git LFS v1 pointer diff</span>
          </span>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="diff-lfs-raw-toggle"
            onclick={() => (lfsShowRaw = false)}
          >
            Back to LFS preview
          </button>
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
          <div class="flex min-h-0 flex-1 flex-col">
            {#if showingLfsImageBanner && lfsPointerDiff}
              <div
                class="flex flex-wrap items-center justify-between gap-2 bg-surface px-3 py-2 font-sans text-meta"
                data-testid="diff-lfs-pointer-card"
              >
                <div class="flex flex-wrap items-center gap-2 min-w-0">
                  <span class="inline-flex items-center gap-1 rounded bg-accent/15 px-1.5 py-0.5 text-micro font-semibold text-accent">
                    <HardDrive size={11} />
                    Git LFS
                  </span>
                  {#if lfsPointerDiff.oldPointer}
                    <span class="font-mono text-micro text-textMuted">
                      old {lfsPointerDiff.oldPointer.oid.slice(0, 12)} ({formatTransferBytes(lfsPointerDiff.oldPointer.size)})
                    </span>
                  {/if}
                  {#if lfsPointerDiff.oldPointer && lfsPointerDiff.newPointer}
                    <span class="text-faint">→</span>
                  {/if}
                  {#if lfsPointerDiff.newPointer}
                    <span class="font-mono text-micro text-textPrimary">
                      new {lfsPointerDiff.newPointer.oid.slice(0, 12)} ({formatTransferBytes(lfsPointerDiff.newPointer.size)})
                    </span>
                  {/if}
                  {#if lfsPullProgress && lfsPulling}
                    <span class="text-micro text-accent">
                      {lfsPullProgress.message}{formatTaskMetrics(lfsPullProgress) ? ` (${formatTaskMetrics(lfsPullProgress)})` : ""}
                    </span>
                  {:else if lfsPullError}
                    <span role="alert" class="text-micro text-danger">{lfsPullError}</span>
                  {/if}
                </div>
                <div class="flex items-center gap-1.5 shrink-0">
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant={lfsNeedsPull ? "primary" : "ghost"}
                    data-size="sm"
                    data-testid="diff-lfs-pull-btn"
                    disabled={lfsPulling || !$currentRepoPath}
                    onclick={() => void pullLfsObjects()}
                  >
                    <Download size={12} />
                    <span>{lfsPulling ? "Pulling LFS…" : "Pull LFS objects"}</span>
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="ghost"
                    data-size="sm"
                    data-testid="diff-lfs-raw-toggle"
                    onclick={() => (lfsShowRaw = true)}
                  >
                    <Code size={12} />
                    <span>Raw pointer</span>
                  </button>
                </div>
              </div>
            {/if}
            <div class="flex min-h-0 flex-1">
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
            </div>
          </div>
        {:else if showingLfsCard && lfsPointerDiff}
          {@const lfsChangeLabel =
            lfsPointerDiff.oldPointer && lfsPointerDiff.newPointer
              ? "Modified"
              : lfsPointerDiff.newPointer
                ? "Added"
                : "Deleted"}
          <div class="flex flex-1 items-start justify-center overflow-y-auto p-6 font-sans">
            <div
              class="w-full max-w-2xl rounded-lg border border-edge bg-surface p-4 shadow-sm"
              data-testid="diff-lfs-pointer-card"
            >
              <div class="flex flex-wrap items-start justify-between gap-3 pb-3">
                <div class="min-w-0">
                  <div class="flex items-center gap-2">
                    <HardDrive size={15} class="text-accent shrink-0" />
                    <span class="font-semibold text-textPrimary text-sm">Git LFS Pointer</span>
                    <span class="rounded bg-accent/15 px-1.5 py-0.5 text-micro font-medium text-accent">
                      {lfsChangeLabel}
                    </span>
                  </div>
                  <p class="mt-1 truncate font-mono text-meta text-textMuted">
                    {singleSection?.path ?? $repoStore.selectedFilePath ?? "LFS object"}
                  </p>
                </div>
                <div class="flex items-center gap-2 shrink-0">
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant={lfsNeedsPull ? "primary" : "ghost"}
                    data-size="sm"
                    data-testid="diff-lfs-pull-btn"
                    disabled={lfsPulling || !$currentRepoPath}
                    onclick={() => void pullLfsObjects()}
                  >
                    <Download size={12} />
                    <span>{lfsPulling ? "Pulling LFS…" : "Pull LFS objects"}</span>
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="ghost"
                    data-size="sm"
                    data-testid="diff-lfs-raw-toggle"
                    onclick={() => (lfsShowRaw = true)}
                  >
                    <Code size={12} />
                    <span>Raw pointer</span>
                  </button>
                </div>
              </div>

              {#if lfsPullProgress && lfsPulling}
                <div class="mt-3 rounded border border-accent/35 bg-accent/10 px-3 py-2 text-meta text-textPrimary" role="status">
                  <span>{lfsPullProgress.message}</span>
                  {#if formatTaskMetrics(lfsPullProgress)}
                    <span class="ml-2 font-mono text-micro text-textMuted">{formatTaskMetrics(lfsPullProgress)}</span>
                  {/if}
                </div>
              {/if}

              {#if lfsPullError}
                <div class="gp-notice mt-3 flex items-center gap-2" data-tone="unknown" role="alert">
                  <AlertTriangle size={13} class="shrink-0" style="color: var(--gp-notice-ink)" />
                  <span class="min-w-0 text-meta">{lfsPullError}</span>
                </div>
              {/if}

              {#if lfsPreviewError}
                <div class="gp-notice mt-3 flex items-center gap-2" data-tone="unknown" role="alert">
                  <AlertTriangle size={13} class="shrink-0" style="color: var(--gp-notice-ink)" />
                  <span class="min-w-0 text-meta">{lfsPreviewError}</span>
                </div>
              {/if}

              <div class="mt-4 grid grid-cols-1 gap-3 md:grid-cols-2">
                {#each [
                  { label: "Previous object", pointer: lfsPointerDiff.oldPointer, preview: lfsOldPreview },
                  { label: "New object", pointer: lfsPointerDiff.newPointer, preview: lfsNewPreview },
                ] as side (side.label)}
                  <div class="rounded border border-edge bg-background p-3">
                    <div class="flex items-center justify-between gap-2">
                      <span class="gp-label text-textMuted">
                        {side.label}
                      </span>
                      {#if side.pointer}
                        {#if lfsPreviewLoading}
                          <span class="text-micro text-textMuted">Checking local cache…</span>
                        {:else if side.preview?.oversize}
                          <span class="rounded bg-warn/20 px-1.5 py-0.5 text-micro font-medium text-warn">
                            Oversize
                          </span>
                        {:else if side.preview?.downloaded}
                          <span class="rounded bg-ok/15 px-1.5 py-0.5 text-micro font-medium text-ok">
                            Downloaded locally
                          </span>
                        {:else if side.preview}
                          <span class="rounded bg-warn/15 px-1.5 py-0.5 text-micro font-medium text-warn">
                            Not downloaded
                          </span>
                        {/if}
                      {/if}
                    </div>

                    {#if side.pointer}
                      <dl class="mt-2 space-y-1.5 text-meta">
                        <div>
                          <dt class="text-micro text-textMuted">Size</dt>
                          <dd class="font-mono text-textPrimary">
                            {formatTransferBytes(side.pointer.size)}
                            <span class="text-micro text-textMuted">({side.pointer.size.toLocaleString()} bytes)</span>
                          </dd>
                        </div>
                        <div>
                          <dt class="text-micro text-textMuted">SHA-256 OID</dt>
                          <dd class="break-all font-mono text-micro text-textPrimary">
                            {side.pointer.oid}
                          </dd>
                        </div>
                      </dl>
                      {#if side.preview?.oversize}
                        <p class="mt-2 text-micro text-warn">
                          Exceeds the {formatTransferBytes(side.preview.max_bytes)} local preview ceiling.
                        </p>
                      {:else if side.preview && !side.preview.downloaded}
                        <p class="mt-2 text-micro text-textMuted">
                          Object is not in the local LFS cache. Click Pull LFS objects to download.
                        </p>
                      {/if}
                    {:else}
                      <p class="mt-2 text-meta italic text-faint">Absent on this side</p>
                    {/if}
                  </div>
                {/each}
              </div>
            </div>
          </div>
        {:else if showEmpty}
          <div class="flex flex-1 items-center justify-center">
            <EmptyState icon={FileCode} title={emptyCopy.title} hint={emptyCopy.hint} action={emptyAction} />
          </div>
        {:else if viewMode === "unified"}
          <VirtualList
            items={lines}
            rowHeight={ROW_HEIGHT}
            virtualize={!wrapping}
            overscan={OVERSCAN}
            contentWidth={!wrapping}
            bind:scrollTop={unifiedScroll}
            listRole="grid"
            listLabel={diffGridLabel}
            ariaRowCount={lines.length + 1}
            ariaColCount={5}
            activeRowIndex={effectiveActiveRow}
            class="flex-1 min-h-0 font-mono"
          >
            {#snippet header()}
              <div role="rowgroup" class="sr-only select-none">
                <div role="row" aria-rowindex={1}>
                  <span role="columnheader" class="block">Actions</span>
                  <span role="columnheader" class="block">Old line</span>
                  <span role="columnheader" class="block">New line</span>
                  <span role="columnheader" class="block">Change</span>
                  <span role="columnheader" class="block">Code</span>
                </div>
              </div>
            {/snippet}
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
            virtualize={!wrapping}
            overscan={OVERSCAN}
            contentWidth={!wrapping}
            bind:scrollTop={splitScroll}
            listRole="grid"
            listLabel={diffGridLabel}
            ariaRowCount={splitRows.length + 1}
            ariaColCount={8}
            activeRowIndex={effectiveActiveRow}
            class="flex-1 min-h-0 font-mono"
          >
            {#snippet header()}
              <div role="rowgroup" class="sr-only select-none">
                <div role="row" aria-rowindex={1}>
                  <span role="columnheader" class="block">Old actions</span>
                  <span role="columnheader" class="block">Old line</span>
                  <span role="columnheader" class="block">Old change</span>
                  <span role="columnheader" class="block">Old code</span>
                  <span role="columnheader" class="block">New actions</span>
                  <span role="columnheader" class="block">New line</span>
                  <span role="columnheader" class="block">New change</span>
                  <span role="columnheader" class="block">New code</span>
                </div>
              </div>
            {/snippet}
            {#snippet row(_, index)}
              {@const item = splitRow(index)}
              {#if item}
                {@render splitLine(item, index)}
              {/if}
            {/snippet}
          </VirtualList>
        {/if}

        <!-- Minimap: ticks, file boundaries and the viewport band, all
             projected from the list actually on screen. -->
        {#if ticks.length > 0 && !showingImage && !showingLfsCard && !showEmpty && !pending && !diffError}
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
      </div>
    </div>
  </div>

  <!-- Anchored comment composer -->
  {#if commentComposer}
    <div
      class="shrink-0 bg-surface px-3 py-2.5 font-sans text-xs space-y-2"
      data-testid="diff-comment-composer"
    >
      <div class="flex items-center justify-between gap-2">
        <span class="font-mono text-meta text-accent">
          Review comment · {commentComposer.filePath}:{commentComposer.startLine}{commentComposer.endLine > commentComposer.startLine ? `-${commentComposer.endLine}` : ""}
        </span>
        <button
          type="button"
          class="gp-btn"
          data-variant="ghost"
          data-size="sm"
          onclick={() => void closeCommentComposer()}
        >
          Cancel
        </button>
      </div>
      {#if commentComposer.snippet}
        <pre class="max-h-20 overflow-auto rounded border border-edge bg-background px-2 py-1 font-mono text-micro text-textMuted">{commentComposer.snippet}</pre>
      {/if}
      <textarea
        class="gp-field-multi w-full min-h-14 font-sans text-xs"
        placeholder="Write review feedback for the agent…"
        aria-label={`Review comment for ${commentComposer.filePath}:${commentComposer.startLine}`}
        bind:value={commentDraftNote}
        onkeydown={(e) => {
          if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
            e.preventDefault();
            submitReviewComment();
          } else if (e.key === "Escape") {
            e.preventDefault();
            void closeCommentComposer();
          }
        }}
      ></textarea>
      <div class="flex items-center justify-end gap-2">
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={!commentDraftNote.trim()}
          data-testid="diff-comment-submit"
          onclick={submitReviewComment}
        >
          Add comment
        </button>
      </div>
    </div>
  {/if}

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
            <span>
              {#if reviewBatch && reviewBatch.batchCount > 1}
                Send batch {reviewBatch.batchIndex + 1} of {reviewBatch.batchCount} ({reviewBatch.comments.length} of {reviewSendPlan.pending.length} unsent review comments) to agent
              {:else}
                Send {reviewComments.length} review comment{reviewComments.length === 1 ? "" : "s"} to agent
              {/if}
            </span>
          </button>
          {#if originThread}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={sendingReviewComments}
              data-testid="diff-send-review-comments-thread"
              title="Put these comments in the message box of “{originThread.title}”, the thread you last opened a change in this checkout from"
              onclick={() => void sendReviewComments("mavi", originThread)}
            >
              Send to its thread
            </button>
          {/if}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={sendingReviewComments}
            data-testid="diff-send-review-comments-mavi"
            onclick={() => void sendReviewComments("mavi")}
          >
            Send to Manvi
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

  <div
    class="sr-only select-none"
    role="status"
    aria-live="polite"
    aria-atomic="true"
    data-testid="diff-staging-status"
  >
    {stagingAnnouncement}
  </div>

  <!-- Selection bar: only the action that applies to this side of the index. -->
  {#if selectedLines.size > 0 && (isWorkingTreeFile || !showingImage)}
    <div
      role="toolbar"
      aria-label="Selected diff lines"
      class="flex shrink-0 items-center justify-between bg-surface p-2.5 font-sans text-xs shadow-pop"
    >
      <span
        class="font-mono text-meta text-textMuted"
        role="status"
        aria-live="polite"
        aria-atomic="true"
      >
        {selectedLines.size} line{selectedLines.size === 1 ? "" : "s"} selected
      </span>
      <div class="flex items-center gap-2">
        <button onclick={() => (selectedLines = new Set())} class="gp-btn" data-size="sm">
          Clear
        </button>
        <button
          type="button"
          onclick={() => void openCommentForSelection()}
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
            <button onclick={() => stageSelected(false)} class="gp-btn" data-variant="primary" data-size="sm" disabled={stagingBlocked} title={stagingBlockedReason}>
              <Check size={12} />
              <span>Unstage selected ({selectedLines.size})</span>
            </button>
          {:else}
            {#if discardableId}
              <button
                type="button"
                onclick={() => void discardSelected()}
                class="gp-btn text-danger"
                data-size="sm"
                data-testid="diff-discard-selected-btn"
                disabled={stagingBlocked}
                title={stagingBlockedReason ?? "Take the selected changes out of the file; you can undo it"}
              >
                <Trash2 size={12} />
                <span>Discard selected ({selectedLines.size})</span>
              </button>
            {/if}
            <button onclick={() => stageSelected(true)} class="gp-btn" data-variant="primary" data-size="sm" disabled={stagingBlocked} title={stagingBlockedReason}>
              <Check size={12} />
              <span>Stage selected ({selectedLines.size})</span>
            </button>
          {/if}
        {/if}
      </div>
    </div>
  {/if}
</div>

<!-- ---------------------------------------------------------------------- -->
<!-- Row snippets                                                            -->
<!-- ---------------------------------------------------------------------- -->

{#snippet code(line: AnnotatedDiffLine, index: number)}
  <!-- `gp-diff-text` is what makes the code selectable and what
       `onLinePointerDown` looks for to tell a text drag from a line-range
       drag. Both layouts render through this one snippet, so the marker
       cannot be present on some rows and missing on others.
       A changed word is marked by its underline and weight. Its fill is kept
       to 8% because it lies over the row's own tint: more would drop the
       syntax colours below 4.5:1 (themeContrast.test.ts measures it). -->
  <span class="gp-diff-text min-w-0 {wrapping ? 'whitespace-pre-wrap wrap-break-word' : 'whitespace-pre'}"
    >{#each rowSpans(line, index) as span}<!-- Justified: Cmd/Ctrl+click navigates to symbol definition without adding thousands of tab stops. --><!-- svelte-ignore a11y_no_static_element_interactions --><!-- svelte-ignore a11y_click_events_have_key_events --><span
        class="{syntaxActive ? tokenClass(span.token) : ''} {span.changed
          ? line.type === 'del'
            ? 'rounded-sm bg-danger/8 font-semibold underline decoration-danger decoration-2 underline-offset-2'
            : 'rounded-sm bg-ok/8 font-semibold underline decoration-ok decoration-2 underline-offset-2'
          : ''} {span.match
          ? activeMatch?.lineIndex === index
            ? 'rounded-sm bg-warn text-onWarn'
            : 'rounded-sm bg-warn/30'
          : ''} {span.token === 'variable' || span.token === 'property' || span.token === 'type' || span.token === 'function' ? 'hover:underline decoration-accent/50' : ''}"
        onclick={(e) => handleDiffTokenClick(e, line, span.text)}>{span.text}</span
      >{/each}</span
  >
{/snippet}

{#snippet stageBox(index: number, rowIndex: number, controlKey: string)}
  {@const selected = selectedLines.has(index)}
  {@const identity = lineIdentityLabel(lines[index])}
  <button
    type="button"
    onclick={(e) => {
      e.stopPropagation();
      toggleLine(index);
    }}
    onpointerdown={(e) => e.stopPropagation()}
    class="flex h-3.5 w-3.5 shrink-0 select-none items-center justify-center rounded border {selected
      ? 'border-accent bg-accent text-onAccent'
      : 'border-edge hover:border-accent'}"
    disabled={whitespaceView}
    data-diff-stage-box
    data-diff-cell-control={controlKey}
    tabindex={controlTabIndex(rowIndex, controlKey)}
    aria-pressed={selected}
    title={whitespaceView
      ? stagingBlockedReason
      : selected
        ? `Deselect ${identity}`
        : `Select ${identity} for patch staging`}
    aria-label={selected
      ? `Deselect ${identity} for patch staging`
      : `Select ${identity} for patch staging`}
  ></button>
{/snippet}

{#snippet unifiedLine(line: AnnotatedDiffLine, index: number)}
  {@const selected = selectedLines.has(index)}
  {@const signChar = line.type === "add" ? "+" : line.type === "del" ? "-" : " "}
  {@const signLabel = line.type === "add" ? "added" : line.type === "del" ? "removed" : line.type === "ctx" ? "context" : ""}
  {@const identity = lineIdentityLabel(line)}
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
      : ''} {line.type === 'add' ? 'hover:bg-ok/25' : line.type === 'del' ? 'hover:bg-danger/25' : 'hover:bg-surfaceHover/40'}"
    style={wrapping ? `min-height: ${ROW_HEIGHT}px` : `height: ${ROW_HEIGHT}px`}
    role="row"
    aria-rowindex={index + 2}
    data-diff-row-index={index}
    tabindex={rowTabIndex(index)}
    onfocusin={(e) => onRowFocusIn(index, e)}
    onkeydown={(e) => onRowKeydown(index, e)}
    onpointerdown={(e) => onLinePointerDown(index, e)}
    onpointerenter={() => onLinePointerEnter(index)}
    onpointerup={onLinePointerUp}
  >
    <!-- The gutter is pinned, so scrolling a long line sideways does not take
         the line numbers with it. The outer span is opaque and the tint rides
         on top of it: a sticky layer with a 12%-alpha background lets the code
         scroll visibly underneath the numbers. -->
    <span role="none" class="sticky left-0 flex shrink-0 self-stretch bg-background" style="z-index: {LAYERS.STICKY}">
      <span role="none" class="flex select-none items-center gap-1 self-stretch px-2 {tint}">
        <span role="gridcell" class="flex items-center gap-1">
          {#if isWorkingTreeFile}
            {#if line.type === "add" || line.type === "del"}
              {@render stageBox(index, index, "stage")}
            {:else}
              <span class="w-3.5 shrink-0"></span>
            {/if}
          {/if}
          {#if line.type === "add" || line.type === "del" || line.type === "ctx"}
            {@const rowComments = lineCommentCount(index)}
            <button
              type="button"
              onclick={(e) => {
                e.stopPropagation();
                void openCommentForLine(index);
              }}
              onpointerdown={(e) => e.stopPropagation()}
              class="flex h-3.5 min-w-3.5 shrink-0 items-center justify-center rounded px-0.5 text-micro {rowComments > 0
                ? 'bg-accent/20 text-accent opacity-100'
                : 'opacity-0 group-hover/diffrow:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15'}"
              data-testid="diff-line-comment-btn"
              data-diff-cell-control="comment"
              tabindex={controlTabIndex(index, "comment")}
              aria-label={rowComments > 0
                ? `Add review comment on ${identity} (${rowComments} existing)`
                : `Add review comment on ${identity}`}
              title={rowComments > 0 ? `${rowComments} anchored comment(s) — click to add another` : `Add review comment on ${identity}`}
            >
              {#if rowComments > 0}
                <span class="font-mono text-micro leading-none">{rowComments}</span>
              {:else}
                <MessageSquarePlus size={10} />
              {/if}
            </button>
          {/if}
        </span>
        <span
          role="gridcell"
          class="shrink-0 text-right text-micro tabular-nums text-faint"
          style="width: {gutterDigits}ch">{line.oldNo ?? ""}</span
        >
        <span
          role="gridcell"
          class="shrink-0 text-right text-micro tabular-nums text-faint"
          style="width: {gutterDigits}ch">{line.newNo ?? ""}</span
        >
        <span
          role="gridcell"
          class="w-2 shrink-0 text-center font-semibold {line.type === 'add'
            ? 'text-ok'
            : line.type === 'del'
              ? 'text-danger'
              : 'text-transparent'}"
          ><span aria-hidden="true">{signChar}</span>{#if signLabel}<span class="sr-only select-none">{signLabel}</span>{/if}</span
        >
      </span>
    </span>

    {#if line.type === "hdr" && line.content.startsWith("@@")}
      {@const hunkMeta = expandedDiff.hunkMetaByHeaderLine.get(line)}
      {@const hunkRange = hunkRangeLabel(line.content)}
      <span role="gridcell" class="flex min-w-0 flex-1 items-center gap-2 pr-3 text-meta text-textMuted">
        <span class="truncate font-mono">{line.content}</span>
        {#if canExpandContext && hunkMeta}
          {#if hunkMeta.canExpandAbove > 0}
            <button
              type="button"
              onclick={() => void expandHunkContext(hunkMeta, "above")}
              disabled={expandingHunkKey === hunkMeta.key}
              data-testid="diff-expand-above"
              data-diff-cell-control="expand-above"
              tabindex={controlTabIndex(index, "expand-above")}
              aria-label={`Expand context above hunk ${hunkRange}`}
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
              data-diff-cell-control="expand-below"
              tabindex={controlTabIndex(index, "expand-below")}
              aria-label={`Expand context below hunk ${hunkRange}`}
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
          {#if discardableId}
            <button
              type="button"
              onclick={() => void discardHunk(index)}
              disabled={stagingBlocked}
              title={stagingBlockedReason ?? "Take this hunk out of the file; you can undo it"}
              data-testid="diff-discard-hunk-btn"
              data-diff-cell-control="discard-hunk"
              tabindex={controlTabIndex(index, "discard-hunk")}
              aria-label={`Discard hunk ${hunkRange}`}
              class="gp-btn ml-auto shrink-0 px-2! font-sans text-micro text-danger"
              data-size="sm"
              data-variant="ghost"
            >
              Discard hunk
            </button>
          {/if}
          <button
            type="button"
            onclick={() => stageHunk(index)}
            disabled={stagingBlocked}
            title={stagingBlockedReason}
            data-diff-cell-control="stage-hunk"
            tabindex={controlTabIndex(index, "stage-hunk")}
            aria-label={`${isStaged ? "Unstage" : "Stage"} hunk ${hunkRange}`}
            class="gp-btn {discardableId ? '' : 'ml-auto'} shrink-0 px-2! font-sans text-micro" data-size="sm"
            data-variant="ghost"
          >
            {isStaged ? "Unstage hunk" : "Stage hunk"}
          </button>
        {/if}
      </span>
    {:else if line.type === "meta" && line.content.startsWith("diff --git ")}
      {@const section = sectionAt(outline, index)}
      <span role="gridcell" class="flex min-w-0 flex-1 items-center gap-2 pr-3 font-sans text-meta">
        {#if section?.path}
          <LanguageLogo filePath={section.path} size={12} class="shrink-0" />
          <span class="truncate font-semibold text-textPrimary">{section.path}</span>
          {#if section.oldPath}
            <span class="shrink-0 text-micro text-textMuted">← {section.oldPath}</span>
          {/if}
          <span class="ml-auto flex shrink-0 items-center gap-2">
            <label
              class="flex cursor-pointer items-center gap-1 font-sans text-micro text-textMuted hover:text-textPrimary"
              data-testid="diff-file-viewed-toggle"
              data-diff-cell-control="viewed"
            >
              <Checkbox
                checked={viewedFiles.has(section.path)}
                onchange={(next) => setFileViewed(section.path, next)}
                ariaLabel={`Mark ${section.path} as viewed`}
                tabindex={controlTabIndex(index, "viewed")}
              />
              <span>Viewed</span>
            </label>
            <span class="font-mono text-micro tabular-nums text-textMuted">
              {churnSummary(section.additions, section.deletions)}
            </span>
          </span>
        {:else}
          <span class="truncate font-mono text-textMuted">{line.content}</span>
        {/if}
      </span>
    {:else if line.type === "meta"}
      <span role="gridcell" class="min-w-0 pr-3 text-micro italic text-faint whitespace-pre">{line.content}</span>
    {:else if line.type === "binary"}
      <span role="gridcell" class="flex min-w-0 items-center gap-2 pr-3 text-meta text-warn">
        <span class="shrink-0 rounded-sm bg-warn/20 px-1 font-sans">Binary</span>
        <span class="whitespace-pre">{line.content}</span>
      </span>
    {:else if line.type === "hdr"}
      <span role="gridcell" class="min-w-0 pr-3 text-meta text-textMuted whitespace-pre">{line.content}</span>
    {:else}
      <span
        role="gridcell"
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
  rowIndex: number,
)}
  {@const selected = index >= 0 && selectedLines.has(index)}
  {@const signChar = line?.type === "add" ? "+" : line?.type === "del" ? "-" : " "}
  {@const signLabel = line?.type === "add" ? "added" : line?.type === "del" ? "removed" : line?.type === "ctx" ? "context" : ""}
  {@const identity = lineIdentityLabel(line, side)}
  {@const stageKey = side === "old" ? "old-stage" : "new-stage"}
  {@const commentKey = side === "old" ? "old-comment" : "new-comment"}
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
  <!-- svelte-ignore a11y_no_static_element_interactions -->
  <!-- Justified: pointer drag-selection belongs to each side of a split row;
       keyboard interaction is handled on the parent role="row" element. -->
  <div
    class="group/diffrow flex min-w-0 flex-1 {wrapping ? 'items-start' : 'items-center'} {tint} {selected
      ? 'ring-1 ring-inset ring-accent/60'
      : ''}"
    role="none"
    onpointerdown={(e) => index >= 0 && onLinePointerDown(index, e)}
    onpointerenter={() => index >= 0 && onLinePointerEnter(index)}
    onpointerup={onLinePointerUp}
  >
    <span role="none" class="flex shrink-0 select-none items-center gap-1 self-stretch bg-surfaceHover/30 px-2">
      <span role="gridcell" class="flex items-center gap-1">
        {#if isWorkingTreeFile}
          {#if line && (line.type === "add" || line.type === "del") && index >= 0}
            {@render stageBox(index, rowIndex, stageKey)}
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
              void openCommentForLine(index);
            }}
            onpointerdown={(e) => e.stopPropagation()}
            class="flex h-3.5 min-w-3.5 shrink-0 items-center justify-center rounded px-0.5 text-micro {rowComments > 0
              ? 'bg-accent/20 text-accent opacity-100'
              : 'opacity-0 group-hover/diffrow:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15'}"
            data-diff-cell-control={commentKey}
            tabindex={controlTabIndex(rowIndex, commentKey)}
            aria-label={rowComments > 0
              ? `Add review comment on ${identity} (${rowComments} existing)`
              : `Add review comment on ${identity}`}
            title={rowComments > 0 ? `${rowComments} anchored comment(s) — click to add another` : `Add review comment on ${identity}`}
          >
            {#if rowComments > 0}
              <span class="font-mono text-micro leading-none">{rowComments}</span>
            {:else}
              <MessageSquarePlus size={10} />
            {/if}
          </button>
        {/if}
      </span>
      <span
        role="gridcell"
        class="shrink-0 text-right text-micro tabular-nums text-faint"
        style="width: {gutterDigits}ch"
        >{(side === "old" ? line?.oldNo : line?.newNo) ?? ""}</span
      >
      <span
        role="gridcell"
        class="w-2 shrink-0 text-center font-semibold {line?.type === 'add'
          ? 'text-ok'
          : line?.type === 'del'
            ? 'text-danger'
            : 'text-transparent'}"
        ><span aria-hidden="true">{signChar}</span>{#if signLabel}<span class="sr-only select-none">{signLabel}</span>{/if}</span
      >
    </span>
    <span
      role="gridcell"
      class="min-w-0 flex-1 pr-2 {line?.type === 'add'
        ? 'text-textPrimary'
        : line?.type === 'del'
          ? 'text-textPrimary'
          : 'text-textPrimary/80'}"
    >
      {#if line}
        {@render code(line, index)}
      {/if}
    </span>
  </div>
{/snippet}

{#snippet splitLine(row: SplitRow, rowIndex: number)}
  {#if row.kind === "span"}
    <!-- Chrome spans both columns. It used to fill the left and leave the
         right blank, which put a column-height hole beside every file header
         and made the two sides look misaligned when they were not. -->
    <div
      class="flex w-full items-center gap-2 bg-surfaceHover/70 px-3 {wrapping ? 'items-start' : ''}"
      style={wrapping ? `min-height: ${ROW_HEIGHT}px` : `height: ${ROW_HEIGHT}px`}
      role="row"
      aria-rowindex={rowIndex + 2}
      data-diff-row-index={rowIndex}
      tabindex={rowTabIndex(rowIndex)}
      onfocusin={(e) => onRowFocusIn(rowIndex, e)}
      onkeydown={(e) => onRowKeydown(rowIndex, e)}
    >
      <span role="gridcell" aria-colspan={8} class="flex min-w-0 flex-1 items-center gap-2">
        {#if row.line.type === "meta" && row.line.content.startsWith("diff --git ")}
          {@const section = sectionAt(outline, row.index)}
          {#if section?.path}
            <LanguageLogo filePath={section.path} size={12} class="shrink-0" />
            <span class="truncate font-sans text-meta font-semibold text-textPrimary">{section.path}</span>
            <span class="ml-auto flex shrink-0 items-center gap-2">
              <label
                class="flex cursor-pointer items-center gap-1 font-sans text-micro text-textMuted hover:text-textPrimary"
                data-testid="diff-file-viewed-toggle"
                data-diff-cell-control="viewed"
              >
                <Checkbox
                  checked={viewedFiles.has(section.path)}
                  onchange={(next) => setFileViewed(section.path, next)}
                  ariaLabel={`Mark ${section.path} as viewed`}
                  tabindex={controlTabIndex(rowIndex, "viewed")}
                />
                <span>Viewed</span>
              </label>
              <span class="font-mono text-micro tabular-nums text-textMuted">
                {churnSummary(section.additions, section.deletions)}
              </span>
            </span>
          {:else}
            <span class="truncate text-meta text-textMuted">{row.line.content}</span>
          {/if}
        {:else if row.line.type === "hdr" && row.line.content.startsWith("@@")}
          {@const hunkMeta = expandedDiff.hunkMetaByHeaderLine.get(row.line)}
          {@const hunkRange = hunkRangeLabel(row.line.content)}
          <span class="truncate text-meta text-textMuted">{row.line.content}</span>
          {#if canExpandContext && hunkMeta}
            {#if hunkMeta.canExpandAbove > 0}
              <button
                type="button"
                onclick={() => void expandHunkContext(hunkMeta, "above")}
                disabled={expandingHunkKey === hunkMeta.key}
                data-testid="diff-expand-above"
                data-diff-cell-control="expand-above"
                tabindex={controlTabIndex(rowIndex, "expand-above")}
                aria-label={`Expand context above hunk ${hunkRange}`}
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
                data-diff-cell-control="expand-below"
                tabindex={controlTabIndex(rowIndex, "expand-below")}
                aria-label={`Expand context below hunk ${hunkRange}`}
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
            {#if discardableId}
              <button
                type="button"
                onclick={() => void discardHunk(row.index)}
                disabled={stagingBlocked}
                title={stagingBlockedReason ?? "Take this hunk out of the file; you can undo it"}
                data-testid="diff-discard-hunk-btn"
                data-diff-cell-control="discard-hunk"
                tabindex={controlTabIndex(rowIndex, "discard-hunk")}
                aria-label={`Discard hunk ${hunkRange}`}
                class="gp-btn ml-auto shrink-0 px-2! font-sans text-micro text-danger"
                data-size="sm"
                data-variant="ghost"
              >
                Discard hunk
              </button>
            {/if}
            <button
              type="button"
              onclick={() => stageHunk(row.index)}
              disabled={stagingBlocked}
              title={stagingBlockedReason}
              data-diff-cell-control="stage-hunk"
              tabindex={controlTabIndex(rowIndex, "stage-hunk")}
              aria-label={`${isStaged ? "Unstage" : "Stage"} hunk ${hunkRange}`}
              class="gp-btn {discardableId ? '' : 'ml-auto'} shrink-0 px-2! font-sans text-micro" data-size="sm"
              data-variant="ghost"
            >
              {isStaged ? "Unstage hunk" : "Stage hunk"}
            </button>
          {/if}
        {:else if row.line.type === "binary"}
          <span class="shrink-0 rounded-sm bg-warn/20 px-1 font-sans text-micro">Binary</span>
          <span class="truncate text-meta text-warn">{row.line.content}</span>
        {:else}
          <span class="truncate text-micro italic text-faint">{row.line.content}</span>
        {/if}
      </span>
    </div>
  {:else}
    <div
      class="flex w-full"
      style={wrapping ? `min-height: ${ROW_HEIGHT}px` : `height: ${ROW_HEIGHT}px`}
      role="row"
      aria-rowindex={rowIndex + 2}
      data-diff-row-index={rowIndex}
      tabindex={rowTabIndex(rowIndex)}
      onfocusin={(e) => onRowFocusIn(rowIndex, e)}
      onkeydown={(e) => onRowKeydown(rowIndex, e)}
    >
      {@render splitSide(row.left, row.leftIndex, "old", rowIndex)}
      {@render splitSide(row.right, row.rightIndex, "new", rowIndex)}
    </div>
  {/if}
{/snippet}
