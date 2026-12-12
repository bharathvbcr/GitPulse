<script lang="ts" module>
  import { createParseCache, type AnnotatedDiffLine } from "../diff/wordDiff";
  import { gitHeaderSides, parseHeaderPath, stripSidePrefix } from "../diff/gitPaths";
  import { parseHunkHeaderNumbers } from "../diff/patchBuilder";
  import { composeLineSpans, shiftMatches, type DiffSpan, type Range } from "../diff/highlight";
  import type { SupportedLanguage } from "../files/syntaxHighlight";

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

  export function spansFor(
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
  export const WRAP_MAX_LINES = 4_000;
  export const OVERSCAN = 20;
  export const MAX_RENDER_LINES = 300_000;
  export const SYNTAX_MAX_LINES = 60_000;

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
  import { untrack } from "svelte";
  import { get } from "svelte/store";
  import {
    AlertTriangle,
    Check,
    Copy,
    MessageSquare,
    MessageSquarePlus,
    Palette,
    Pencil,
    RotateCcw,
    Trash2,
    WrapText,
  } from "@lucide/svelte";
  import { densityStore } from "../stores/densityStore";
  import { interfaceStore } from "../stores/interfaceStore";
  import { toastStore } from "../stores/toastStore";
  import { rowHeight, scaledRowHeight } from "../ui/density";
  import { LAYERS } from "../ui/layers";
  import { formatError } from "../ui/formatError";
  import { copyText } from "../desktop/clipboard";
  import { observeResize } from "../dom/observeResize";
  import { detectLanguageFromPath, tokenClass } from "../files/syntaxHighlight";
  import {
    annotateAround as annotateWordDiffAround,
    replacementBlock,
    type ReplacementBlock,
  } from "../diff/wordDiff";
  import {
    buildFilePatchForHunk,
    buildFilePatchFromLines,
    type FilePatch,
  } from "../diff/patchBuilder";
  import {
    buildSplitRows,
    lineForSplitRow,
    lineTones,
    nextChangeRow,
    splitRowForLine,
    splitTones,
    TONE_ADD,
    TONE_DEL,
    TONE_FILE,
    TONE_MOD,
    type SplitRow,
  } from "../diff/rowModel";
  import {
    buildOutline,
    churnSummary,
    languagePathForLine,
    sectionAt,
  } from "../diff/outline";
  import {
    buildTicks,
    fileMarks,
    ratioFromPointer,
    scrollForRatio,
    scrollForRow,
    viewportBand,
  } from "../diff/minimap";
  import {
    findMatches,
    firstMatchFrom,
    matchLabel,
    stepMatch,
    type LineMatch,
  } from "../text/lineSearch";
  import type { ReviewComment, ReviewCommentSide } from "../diff/reviewComments";
  import VirtualList from "./VirtualList.svelte";
  import FindField from "./FindField.svelte";
  import Checkbox from "./Checkbox.svelte";
  import LanguageLogo from "./LanguageLogo.svelte";

  export interface CoreCommentDraft {
    filePath: string;
    startLine: number;
    endLine: number;
    side: ReviewCommentSide;
    snippet: string;
    note: string;
  }

  const diffDefaults = get(interfaceStore);
  const parseCache = createParseCache();

  let {
    diff = "",
    filePath = null,
    selectionResetKey = "",
    externalLines = null,
    externalHunkMeta = null,
    viewMode = $bindable<"unified" | "split">(diffDefaults.diffLayout),
    wordWrap = $bindable<boolean>(diffDefaults.diffWordWrap),
    forceWrapOverride = $bindable<boolean>(false),
    syntaxOn = $bindable<boolean>(diffDefaults.diffSyntaxHighlight),
    selectedLines = $bindable<Set<number>>(new Set()),
    unifiedScroll = $bindable<number>(0),
    splitScroll = $bindable<number>(0),
    searchOpen = $bindable<boolean>(false),
    searchQuery = $bindable<string>(""),
    searchCase = $bindable<boolean>(false),
    searchRegex = $bindable<boolean>(false),
    searchIndex = $bindable<number>(0),
    numbered = true,
    compact = false,
    showToolbar = false,
    showMinimap = true,
    showNotices = true,
    showFileComments = false,
    truncated = false,
    truncationReason = "is incomplete",
    ignoreWhitespace = false,
    readOnly = false,
    canStage = false,
    isStaged = false,
    canDiscard = false,
    canExpandContext = false,
    commentsEnabled = true,
    comments = [],
    viewedFiles = null,
    onSetFileViewed,
    onLoadFileContent,
    onExpandContext,
    expandingHunkKey = null,
    onStageFile,
    onUnstageFile,
    onStageHunk,
    onStageLines,
    onDiscardFile,
    onAddComment,
    onUpdateComment,
    onRemoveComment,
    onTokenClick,
  }: {
    diff?: string | null;
    filePath?: string | null;
    selectionResetKey?: string;
    /** Optional pre-parsed + context-expanded lines from a host wrapper (DiffViewer). */
    externalLines?: readonly AnnotatedDiffLine[] | null;
    externalHunkMeta?: ReadonlyMap<AnnotatedDiffLine, HunkExpansionMeta> | null;
    viewMode?: "unified" | "split";
    wordWrap?: boolean;
    forceWrapOverride?: boolean;
    syntaxOn?: boolean;
    selectedLines?: Set<number>;
    unifiedScroll?: number;
    splitScroll?: number;
    searchOpen?: boolean;
    searchQuery?: string;
    searchCase?: boolean;
    searchRegex?: boolean;
    searchIndex?: number;
    numbered?: boolean;
    compact?: boolean;
    showToolbar?: boolean;
    showMinimap?: boolean;
    showNotices?: boolean;
    showFileComments?: boolean;
    truncated?: boolean;
    truncationReason?: string;
    ignoreWhitespace?: boolean;
    readOnly?: boolean;
    canStage?: boolean;
    isStaged?: boolean;
    canDiscard?: boolean;
    canExpandContext?: boolean;
    commentsEnabled?: boolean;
    comments?: readonly ReviewComment[];
    viewedFiles?: ReadonlySet<string> | null;
    onSetFileViewed?: (path: string, viewed: boolean) => void;
    onLoadFileContent?: (path: string) => Promise<readonly string[]>;
    onExpandContext?: (meta: HunkExpansionMeta, direction: "above" | "below") => Promise<void> | void;
    expandingHunkKey?: string | null;
    onStageFile?: () => Promise<void> | void;
    onUnstageFile?: () => Promise<void> | void;
    onStageHunk?: (patch: FilePatch, isStaging: boolean) => Promise<boolean> | boolean;
    onStageLines?: (patch: FilePatch, isStaging: boolean) => Promise<boolean> | boolean;
    onDiscardFile?: () => Promise<void> | void;
    onAddComment?: (draft: CoreCommentDraft) => void;
    onUpdateComment?: (id: string, note: string) => void;
    onRemoveComment?: (id: string) => void;
    onTokenClick?: (event: MouseEvent, line: AnnotatedDiffLine, spanText: string) => void;
  } = $props();

  let ROW_HEIGHT = $derived(
    scaledRowHeight(rowHeight("diff", $densityStore), Math.round(($interfaceStore.uiFontScale || 1) * 100)),
  );

  // --- parsing & context expansion -----------------------------------------

  let allLines = $derived(externalLines ? (externalLines as AnnotatedDiffLine[]) : parseCache.parse(diff ?? ""));
  let cutByBackend = $derived(truncated);
  let cutByRenderer = $derived(!externalLines && allLines.length > MAX_RENDER_LINES);
  let truncatedSource = $derived(cutByBackend || cutByRenderer);
  let whitespaceView = $derived(ignoreWhitespace);
  let effectiveCanStage = $derived(canStage && !readOnly && !compact && numbered);
  let effectiveCanDiscard = $derived(canDiscard && !readOnly && !compact);
  let effectiveCommentsEnabled = $derived(commentsEnabled && !compact && numbered && Boolean(onAddComment));
  let stagingBlocked = $derived(truncatedSource || whitespaceView || readOnly);
  let stagingBlockedReason = $derived(
    readOnly
      ? "Staging is disabled for read-only or unapplied diffs"
      : whitespaceView
        ? "Turn off Ignore whitespace to stage — this view hides whitespace-only changes"
        : truncatedSource
          ? "Partial data — the diff is truncated, so staging would silently stage less than this hunk shows"
          : undefined,
  );

  let baseLines = $derived(cutByRenderer ? allLines.slice(0, MAX_RENDER_LINES) : allLines);
  let fileContextCache = $state<Map<string, readonly string[]>>(new Map());
  let expandedAbove = $state<Map<string, number>>(new Map());
  let expandedBelow = $state<Map<string, number>>(new Map());
  let internalExpandingKey = $state<string | null>(null);

  $effect(() => {
    void allLines;
    if (externalLines) return;
    untrack(() => {
      if (fileContextCache.size > 0) fileContextCache = new Map();
      if (expandedAbove.size > 0) expandedAbove = new Map();
      if (expandedBelow.size > 0) expandedBelow = new Map();
      internalExpandingKey = null;
    });
  });

  let expandedDiff = $derived(
    externalLines
      ? {
          lines: externalLines as AnnotatedDiffLine[],
          hunkMetaByHeaderLine: externalHunkMeta ?? new Map<AnnotatedDiffLine, HunkExpansionMeta>(),
        }
      : expandDiffLinesWithContext(baseLines, filePath, fileContextCache, expandedAbove, expandedBelow),
  );
  let lines = $derived(expandedDiff.lines);
  let activeExpandingKey = $derived(expandingHunkKey ?? internalExpandingKey);

  let effectiveCanExpandContext = $derived(
    canExpandContext &&
      !compact &&
      !truncatedSource &&
      numbered &&
      Boolean(onExpandContext || onLoadFileContent),
  );

  async function handleExpandHunkContext(meta: HunkExpansionMeta, direction: "above" | "below"): Promise<void> {
    if (!effectiveCanExpandContext || !meta.filePath || activeExpandingKey === meta.key) return;
    if (onExpandContext) {
      await onExpandContext(meta, direction);
      return;
    }
    if (!onLoadFileContent) return;
    internalExpandingKey = meta.key;
    try {
      if (!fileContextCache.has(meta.filePath)) {
        const split = await onLoadFileContent(meta.filePath);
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
      if (internalExpandingKey === meta.key) internalExpandingKey = null;
    }
  }

  // --- outline, split model, syntax & wrap ---------------------------------

  const outline = $derived(buildOutline(lines));
  const languageByPath = new Map<string, SupportedLanguage>();
  function languageForLine(index: number): SupportedLanguage {
    const path = languagePathForLine(outline, index, filePath) ?? "";
    let language = languageByPath.get(path);
    if (language === undefined) {
      language = detectLanguageFromPath(path);
      languageByPath.set(path, language);
    }
    return language;
  }

  const splitModel = $derived(buildSplitRows(lines));
  const splitRows = $derived(splitModel.rows);

  const unifiedTones = $derived(lineTones(lines));
  const splitToneList = $derived(splitTones(splitModel));
  const tones = $derived(viewMode === "split" ? splitToneList : unifiedTones);
  const renderedRowCount = $derived(viewMode === "split" ? splitRows.length : lines.length);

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
  const wrapAvailable = $derived(renderedRowCount <= WRAP_MAX_LINES);
  const wrapping = $derived(wordWrap && (wrapAvailable || forceWrapOverride));
  const shouldVirtualize = $derived(compact ? renderedRowCount > 400 : !wrapping);

  // --- search --------------------------------------------------------------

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

  let searchInput = $state<HTMLInputElement>();

  const search = $derived(
    (searchOpen || (showToolbar && searchQuery.trim().length > 0)) && searchQuery.trim()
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

  export function goToMatch(next: number): void {
    if (search.matches.length === 0) return;
    searchIndex = next;
    const match = search.matches[next];
    if (match) scrollToLine(match.lineIndex);
  }

  export function stepSearch(delta: 1 | -1): void {
    goToMatch(stepMatch(searchIndex, search.matches.length, delta));
  }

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

  // --- scrolling & minimap -------------------------------------------------

  let viewportHeight = $state(0);
  let bodyEl = $state<HTMLElement>();

  const activeScroll = $derived(viewMode === "split" ? splitScroll : unifiedScroll);
  const band = $derived(viewportBand(activeScroll, viewportHeight, renderedRowCount, ROW_HEIGHT));
  const ticks = $derived(buildTicks(tones));
  const marks = $derived(
    fileMarks(
      outline.files.map((file) => file.index),
      renderedRowCount,
      viewMode === "split" ? (line) => splitRowForLine(splitModel, line) : undefined,
    ),
  );

  const PRESSED = "border-accent bg-accent/10 text-accent";

  function toneClass(tone: number): string {
    if (tone === TONE_ADD) return "bg-ok";
    if (tone === TONE_DEL) return "bg-danger";
    if (tone === TONE_MOD) return "bg-warn";
    if (tone === TONE_FILE) return "bg-accent/70";
    return "bg-accent/40";
  }

  function setScroll(next: number): void {
    if (viewMode === "split") splitScroll = next;
    else unifiedScroll = next;
  }

  const topLineIndex = $derived.by(() => {
    const row = Math.floor(activeScroll / ROW_HEIGHT);
    return viewMode === "split" ? lineForSplitRow(splitModel, row) : Math.min(row, Math.max(0, lines.length - 1));
  });

  export function scrollToLine(lineIndex: number): void {
    const row = viewMode === "split" ? splitRowForLine(splitModel, lineIndex) : lineIndex;
    setScroll(scrollForRow(row, renderedRowCount, ROW_HEIGHT, viewportHeight));
  }

  export function stepChange(delta: 1 | -1): void {
    const currentRow = viewMode === "split" ? splitRowForLine(splitModel, topLineIndex) : topLineIndex;
    const next = nextChangeRow(tones, currentRow, delta);
    if (next === null) return;
    setScroll(scrollForRow(next, renderedRowCount, ROW_HEIGHT, viewportHeight));
  }

  export function setViewMode(next: "unified" | "split"): void {
    if (next === viewMode) return;
    const anchor = topLineIndex;
    viewMode = next;
    const row = next === "split" ? splitRowForLine(splitModel, anchor) : anchor;
    const count = next === "split" ? splitRows.length : lines.length;
    const offset = Math.max(0, row * ROW_HEIGHT);
    if (next === "split") splitScroll = Math.min(offset, Math.max(0, count * ROW_HEIGHT - viewportHeight));
    else unifiedScroll = Math.min(offset, Math.max(0, count * ROW_HEIGHT - viewportHeight));
  }

  function onMinimapPointer(event: PointerEvent): void {
    const rect = (event.currentTarget as HTMLElement).getBoundingClientRect();
    const ratio = ratioFromPointer(event.clientY, rect.top, rect.height);
    setScroll(scrollForRatio(ratio, renderedRowCount, ROW_HEIGHT, viewportHeight));
  }

  $effect(() => {
    const el = bodyEl;
    if (!el || typeof ResizeObserver === "undefined") return;
    return observeResize(el, (entries) => {
      const measured = entries[0]?.contentRect.height;
      viewportHeight = Number.isFinite(measured) && measured > 0 ? measured : 0;
    });
  });

  // --- selection & pointer gestures ----------------------------------------

  let dragAnchor = $state<number | null>(null);
  let isDragging = $state(false);
  let copiedPatch = $state(false);

  $effect(() => {
    void selectionResetKey;
    untrack(() => {
      selectedLines = new Set();
      isDragging = false;
      dragAnchor = null;
      unifiedScroll = 0;
      splitScroll = 0;
      forceWrapOverride = false;
      commentComposer = null;
    });
  });

  $effect(() => {
    void diff;
    untrack(() => {
      selectedLines = new Set();
      isDragging = false;
      dragAnchor = null;
    });
  });

  function lineSelectable(index: number): boolean {
    const line = lines[index];
    return !!line && (line.type === "add" || line.type === "del");
  }

  function toggleLine(index: number) {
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
    if (whitespaceView || !effectiveCanStage || !lineSelectable(index)) return;
    // A drag that starts on the code itself is a TEXT selection, not a
    // line-range selection. Both gestures live on the same row, so the split
    // is by where the pointer went down: the gutter (checkbox, line number,
    // +/- marker) drags a staging range, the text drags a selection.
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

  export async function copySelectedLines(): Promise<void> {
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

  export async function stageHunk(hunkIndex: number): Promise<void> {
    const targetPath = filePath ?? languagePathForLine(outline, hunkIndex, null);
    if (stagingBlocked || !targetPath || !onStageHunk) return;
    const patch = buildFilePatchForHunk(lines, targetPath, hunkIndex);
    if (!patch) return;
    const ok = await onStageHunk(patch, !isStaged);
    if (!ok) return;
    selectedLines = new Set();
  }

  export async function stageSelected(isStaging: boolean): Promise<void> {
    const targetPath = filePath ?? languagePathForLine(outline, [...selectedLines][0] ?? 0, null);
    if (stagingBlocked || !targetPath || selectedLines.size === 0 || !onStageLines) return;
    const patch = buildFilePatchFromLines(lines, targetPath, selectedLines);
    if (!patch) return;
    const ok = await onStageLines(patch, isStaging);
    if (!ok) return;
    selectedLines = new Set();
  }

  async function copyPatch(): Promise<void> {
    const text = diff ?? "";
    if (!text) return;
    if (!(await copyText(text))) {
      toastStore.error("Couldn't copy the patch to the clipboard");
      return;
    }
    if (cutByBackend) toastStore.warning(`Copied a partial patch — this diff ${truncationReason}.`);
    copiedPatch = true;
    setTimeout(() => (copiedPatch = false), 1600);
  }

  // --- anchored review comments --------------------------------------------

  let commentComposer = $state<{
    filePath: string;
    startLine: number;
    endLine: number;
    side: ReviewCommentSide;
    snippet: string;
  } | null>(null);
  let commentDraftNote = $state("");
  let editingCommentId = $state<string | null>(null);
  let editingCommentText = $state("");

  function lineAnchorInfo(index: number): {
    filePath: string;
    lineNumber: number;
    side: ReviewCommentSide;
    snippet: string;
  } | null {
    const line = lines[index];
    if (!line || line.type === "hdr" || line.type === "meta" || line.type === "binary") return null;
    const path = languagePathForLine(outline, index, filePath) ?? filePath ?? "";
    if (!path) return null;
    const side: ReviewCommentSide = line.type === "del" ? "old" : line.type === "add" ? "new" : "ctx";
    const lineNumber = side === "old" ? (line.oldNo ?? line.newNo ?? 0) : (line.newNo ?? line.oldNo ?? 0);
    if (lineNumber <= 0) return null;
    return { filePath: path, lineNumber, side, snippet: line.content };
  }

  export function openCommentForLine(index: number): void {
    if (!effectiveCommentsEnabled) return;
    const info = lineAnchorInfo(index);
    if (!info) return;
    commentComposer = {
      filePath: info.filePath,
      startLine: info.lineNumber,
      endLine: info.lineNumber,
      side: info.side,
      snippet: info.snippet,
    };
    commentDraftNote = "";
  }

  export function openCommentForSelection(): void {
    if (!effectiveCommentsEnabled || selectedLines.size === 0) return;
    const indices = [...selectedLines].sort((a, b) => a - b);
    const infos = indices.map((idx) => lineAnchorInfo(idx)).filter((v): v is NonNullable<typeof v> => v !== null);
    if (infos.length === 0) return;
    const first = infos[0];
    const sameFile = infos.filter((i) => i.filePath === first.filePath);
    const startLine = Math.min(...sameFile.map((i) => i.lineNumber));
    const endLine = Math.max(...sameFile.map((i) => i.lineNumber));
    commentComposer = {
      filePath: first.filePath,
      startLine,
      endLine,
      side: first.side,
      snippet: sameFile.map((i) => i.snippet).join("\n"),
    };
    commentDraftNote = "";
  }

  function submitReviewComment(): void {
    if (!commentComposer || !commentDraftNote.trim() || !onAddComment) return;
    onAddComment({
      filePath: commentComposer.filePath,
      startLine: commentComposer.startLine,
      endLine: commentComposer.endLine,
      side: commentComposer.side,
      snippet: commentComposer.snippet,
      note: commentDraftNote.trim(),
    });
    commentComposer = null;
    commentDraftNote = "";
  }

  function lineCommentCount(index: number): number {
    if (comments.length === 0) return 0;
    const info = lineAnchorInfo(index);
    if (!info) return 0;
    return comments.filter(
      (c) =>
        c.filePath === info.filePath &&
        c.side === info.side &&
        info.lineNumber >= c.startLine &&
        info.lineNumber <= c.endLine,
    ).length;
  }

  const fileComments = $derived(
    filePath ? comments.filter((c) => c.filePath === filePath) : comments,
  );

  // --- word-diff annotation & spans ----------------------------------------

  let lastBoundsBlock: (ReplacementBlock & { source: AnnotatedDiffLine[] }) | null = null;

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

  function rowSpans(line: AnnotatedDiffLine | undefined, index: number): DiffSpan[] {
    if (!line) return [];
    const text = renderedText(line);
    const hits = matchesByLine.get(index);
    const ranges = hits ? shiftMatches(hits, markerOffset(line), text.length) : [];
    return spansFor(line, text, languageForLine(index), syntaxActive, ranges);
  }

  export function getLines(): readonly AnnotatedDiffLine[] {
    return lines;
  }
</script>

<div class="core-diff flex min-h-0 flex-1 flex-col overflow-hidden bg-background text-xs" class:core-diff-compact={compact}>
  {#if showToolbar && !compact}
    <div
      class="flex shrink-0 select-none flex-wrap items-center gap-x-2 gap-y-1 bg-surface px-2.5 py-1.5 font-sans"
      data-testid="core-diff-toolbar"
    >
      <FindField
        bind:open={searchOpen}
        bind:query={searchQuery}
        bind:caseSensitive={searchCase}
        bind:regex={searchRegex}
        bind:input={searchInput}
        label="Search diff"
        placeholder="Search diff…"
        status={matchLabel(search, searchIndex)}
        invalid={search.invalid}
        hasMatches={search.matches.length > 0}
        onstep={stepSearch}
        onclose={() => {
          searchOpen = false;
          searchQuery = "";
          searchIndex = 0;
        }}
      />

      <div class="gp-segmented" role="group" aria-label="Diff layout">
        <button
          type="button"
          onclick={() => setViewMode("unified")}
          aria-pressed={viewMode === "unified"}
          data-active={viewMode === "unified" ? "true" : "false"}
          class="gp-seg-btn"
        >
          Unified
        </button>
        <button
          type="button"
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
        onclick={() => (syntaxOn = !syntaxOn)}
        aria-pressed={syntaxActive}
        disabled={!syntaxAvailable}
        title="Color the code by language"
        class="gp-icon-btn {syntaxActive ? PRESSED : 'text-textMuted'}"
        data-size="sm"
        aria-label="Toggle syntax coloring"
      >
        <Palette size={12} />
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
        title="Wrap long lines"
        class="gp-icon-btn {wrapping ? PRESSED : 'text-textMuted'}"
        data-size="sm"
        aria-label="Toggle word wrap"
      >
        <WrapText size={12} />
      </button>

      <div class="ml-auto flex flex-wrap items-center gap-1.5">
        {#if effectiveCanStage && (onStageFile || onUnstageFile)}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="core-diff-stage-file"
            onclick={() => void (isStaged ? onUnstageFile?.() : onStageFile?.())}
          >
            <Check size={12} />
            <span>{isStaged ? "Unstage file" : "Stage file"}</span>
          </button>
        {/if}

        {#if effectiveCanDiscard && onDiscardFile}
          <button
            type="button"
            class="gp-btn text-danger"
            data-variant="ghost"
            data-size="sm"
            data-testid="core-diff-discard-file"
            onclick={() => void onDiscardFile?.()}
          >
            <RotateCcw size={12} />
            <span>Discard</span>
          </button>
        {/if}

        <button
          type="button"
          class="gp-btn text-textMuted"
          data-size="sm"
          data-testid="core-diff-copy-patch"
          onclick={copyPatch}
          disabled={!diff}
          title={cutByBackend
            ? `Copy the first part of this patch — this diff ${truncationReason}`
            : "Copy unified patch text"}
        >
          {#if copiedPatch}
            <Check size={12} class="text-ok" />
          {:else}
            <Copy size={12} />
          {/if}
          <span>{copiedPatch ? "Copied" : cutByBackend ? "Copy partial patch" : "Copy patch"}</span>
        </button>
      </div>
    </div>
  {/if}

  {#if showNotices && !compact && !wrapAvailable && lines.length > 0}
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

  {#if showNotices && !compact && truncatedSource}
    <div class="gp-notice flex shrink-0 items-center gap-2 font-sans" data-tone="warn" role="status">
      <AlertTriangle size={13} class="shrink-0" style="color: var(--gp-notice-ink)" />
      <span>
        {#if cutByBackend}
          This diff {truncationReason}. Staging is disabled here because a partial diff would stage less than these rows show.
        {:else}
          Diff exceeds {MAX_RENDER_LINES.toLocaleString()} lines — showing the first {MAX_RENDER_LINES.toLocaleString()}.
        {/if}
      </span>
    </div>
  {/if}

  <div bind:this={bodyEl} class="relative flex min-h-0 flex-1">
    {#if viewMode === "unified"}
      <VirtualList
        items={lines}
        rowHeight={ROW_HEIGHT}
        virtualize={shouldVirtualize}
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
        virtualize={shouldVirtualize}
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

    {#if showMinimap && !compact && ticks.length > 0 && lines.length > 0}
      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <!-- Justified: pointer-only by design, marked presentation so assistive tech skips it. -->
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
          onclick={() => (commentComposer = null)}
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
            commentComposer = null;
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

  <!-- Anchored per-file review comment cards (embedded Mavi review surface) -->
  {#if showFileComments && !compact && fileComments.length > 0}
    <div class="shrink-0 bg-surface/85 px-2.5 py-2 font-sans text-xs space-y-1.5" data-testid="core-diff-file-comments">
      {#each fileComments as comment (comment.id)}
        <div class="rounded-lg border border-accent/35 bg-background px-2.5 py-2 space-y-1">
          <div class="flex items-start justify-between gap-2">
            <div class="min-w-0 flex-1">
              <div class="flex items-center gap-1.5 font-mono text-micro text-accent">
                <MessageSquare size={11} aria-hidden="true" />
                <span>
                  Line {comment.startLine}{comment.endLine > comment.startLine ? `-${comment.endLine}` : ""}
                </span>
              </div>
              {#if editingCommentId === comment.id}
                <textarea
                  class="gp-field-multi mt-1 w-full min-h-12 font-sans text-xs"
                  bind:value={editingCommentText}
                  onkeydown={(e) => {
                    if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                      e.preventDefault();
                      onUpdateComment?.(comment.id, editingCommentText);
                      editingCommentId = null;
                    } else if (e.key === "Escape") {
                      e.preventDefault();
                      editingCommentId = null;
                    }
                  }}
                ></textarea>
                <div class="mt-1 flex items-center justify-end gap-1.5">
                  <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={() => (editingCommentId = null)}>Cancel</button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    onclick={() => {
                      onUpdateComment?.(comment.id, editingCommentText);
                      editingCommentId = null;
                    }}
                  >Save</button>
                </div>
              {:else}
                <p class="mt-0.5 text-meta text-textPrimary whitespace-pre-wrap break-words">{comment.note}</p>
              {/if}
            </div>
            {#if editingCommentId !== comment.id}
              <div class="flex items-center gap-1 shrink-0">
                {#if onUpdateComment}
                  <button
                    type="button"
                    class="gp-icon-btn text-textMuted hover:text-textPrimary"
                    data-size="sm"
                    aria-label={`Edit comment on line ${comment.startLine}`}
                    title="Edit comment"
                    onclick={() => {
                      editingCommentId = comment.id;
                      editingCommentText = comment.note;
                    }}
                  >
                    <Pencil size={11} />
                  </button>
                {/if}
                {#if onRemoveComment}
                  <button
                    type="button"
                    class="gp-icon-btn text-textMuted hover:text-danger"
                    data-size="sm"
                    aria-label={`Remove comment on line ${comment.startLine}`}
                    title="Remove comment"
                    onclick={() => onRemoveComment?.(comment.id)}
                  >
                    <Trash2 size={11} />
                  </button>
                {/if}
              </div>
            {/if}
          </div>
        </div>
      {/each}
    </div>
  {/if}

  <!-- Selection bar -->
  {#if !compact && selectedLines.size > 0}
    <div
      class="flex shrink-0 items-center justify-between bg-surface p-2.5 font-sans text-xs shadow-pop"
    >
      <span class="font-mono text-meta text-textMuted">
        {selectedLines.size} line{selectedLines.size === 1 ? "" : "s"} selected
      </span>
      <div class="flex items-center gap-2">
        <button type="button" onclick={() => (selectedLines = new Set())} class="gp-btn" data-size="sm">
          Clear
        </button>
        {#if effectiveCommentsEnabled}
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
        {/if}
        <button type="button" onclick={copySelectedLines} class="gp-btn" data-size="sm" title="Copy the selected lines without their diff markers">
          <Copy size={12} />
          <span>Copy</span>
        </button>
        {#if effectiveCanStage && onStageLines}
          {#if isStaged}
            <button type="button" onclick={() => stageSelected(false)} class="gp-btn" data-variant="primary" data-size="sm" disabled={stagingBlocked} title={stagingBlockedReason}>
              <Check size={12} />
              <span>Unstage selected ({selectedLines.size})</span>
            </button>
          {:else}
            <button type="button" onclick={() => stageSelected(true)} class="gp-btn" data-variant="primary" data-size="sm" disabled={stagingBlocked} title={stagingBlockedReason}>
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
  <span class="gp-diff-text min-w-0 {wrapping ? 'whitespace-pre-wrap wrap-break-word' : 'whitespace-pre'}"
    >{#each rowSpans(line, index) as span}<!-- Justified: Cmd/Ctrl+click navigates to symbol definition without adding thousands of tab stops. --><!-- svelte-ignore a11y_no_static_element_interactions --><!-- svelte-ignore a11y_click_events_have_key_events --><span
        class="{syntaxActive ? tokenClass(span.token) : ''} {span.changed
          ? line.type === 'del'
            ? 'rounded-sm bg-danger/35 font-semibold'
            : 'rounded-sm bg-ok/35 font-semibold'
          : ''} {span.match
          ? activeMatch?.lineIndex === index
            ? 'rounded-sm bg-warn text-onWarn'
            : 'rounded-sm bg-warn/30'
          : ''} {onTokenClick && (span.token === 'variable' || span.token === 'property' || span.token === 'type' || span.token === 'function') ? 'hover:underline decoration-accent/50' : ''}"
        onclick={(e) => onTokenClick?.(e, line, span.text)}>{span.text}</span
      >{/each}</span
  >
{/snippet}

{#snippet stageBox(index: number)}
  <button
    type="button"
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
    role="presentation"
    onpointerdown={(e) => onLinePointerDown(index, e)}
    onpointerenter={() => onLinePointerEnter(index)}
    onpointerup={onLinePointerUp}
  >
    <span class="sticky left-0 flex shrink-0 self-stretch bg-background" style="z-index: {LAYERS.STICKY}">
      <span class="flex select-none items-center gap-1 self-stretch px-2 {tint}">
        {#if effectiveCanStage}
          {#if line.type === "add" || line.type === "del"}
            {@render stageBox(index)}
          {:else}
            <span class="w-3.5 shrink-0"></span>
          {/if}
        {/if}
        {#if effectiveCommentsEnabled && (line.type === "add" || line.type === "del" || line.type === "ctx")}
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
        {#if numbered}
          <span
            class="shrink-0 text-right text-micro tabular-nums text-faint"
            style="width: {gutterDigits}ch">{line.oldNo ?? ""}</span
          >
          <span
            class="shrink-0 text-right text-micro tabular-nums text-faint"
            style="width: {gutterDigits}ch">{line.newNo ?? ""}</span
          >
        {/if}
        <span
          class="w-2 shrink-0 text-center font-semibold {line.type === 'add'
            ? 'text-ok'
            : line.type === 'del'
              ? 'text-danger'
              : 'text-transparent'}"
          >{line.type === "add" ? "+" : line.type === "del" ? "-" : " "}</span
        >
      </span>
    </span>

    {#if line.type === "hdr" && line.content.startsWith("@@")}
      {@const hunkMeta = expandedDiff.hunkMetaByHeaderLine.get(line)}
      <span class="flex min-w-0 flex-1 items-center gap-2 pr-3 text-meta text-textMuted">
        <span class="truncate font-mono">{line.content}</span>
        {#if effectiveCanExpandContext && hunkMeta}
          {#if hunkMeta.canExpandAbove > 0}
            <button
              type="button"
              onclick={() => void handleExpandHunkContext(hunkMeta, "above")}
              disabled={activeExpandingKey === hunkMeta.key}
              data-testid="diff-expand-above"
              aria-label="Expand context above hunk"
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
              onclick={() => void handleExpandHunkContext(hunkMeta, "below")}
              disabled={activeExpandingKey === hunkMeta.key}
              data-testid="diff-expand-below"
              aria-label="Expand context below hunk"
              title="Expand context lines below"
              class="gp-btn shrink-0 px-1.5! font-sans text-micro"
              data-size="sm"
              data-variant="ghost"
            >
              ↓ +{hunkMeta.canExpandBelowCount !== null ? Math.min(CONTEXT_EXPAND_STEP, hunkMeta.canExpandBelowCount) : CONTEXT_EXPAND_STEP}
            </button>
          {/if}
        {/if}
        {#if effectiveCanStage && onStageHunk}
          <button
            type="button"
            onclick={() => stageHunk(index)}
            disabled={stagingBlocked}
            title={stagingBlockedReason}
            class="gp-btn ml-auto shrink-0 px-2! font-sans text-micro"
            data-size="sm"
            data-variant="ghost"
          >
            {isStaged ? "Unstage hunk" : "Stage hunk"}
          </button>
        {/if}
      </span>
    {:else if line.type === "meta" && line.content.startsWith("diff --git ")}
      {@const section = sectionAt(outline, index)}
      <span class="flex min-w-0 flex-1 items-center gap-2 pr-3 font-sans text-meta">
        {#if section?.path}
          <LanguageLogo filePath={section.path} size={12} class="shrink-0" />
          <span class="truncate font-semibold text-textPrimary">{section.path}</span>
          {#if section.oldPath}
            <span class="shrink-0 text-micro text-textMuted">← {section.oldPath}</span>
          {/if}
          <span class="ml-auto flex shrink-0 items-center gap-2">
            {#if viewedFiles && onSetFileViewed}
              <label class="flex cursor-pointer items-center gap-1 font-sans text-micro text-textMuted hover:text-textPrimary" data-testid="diff-file-viewed-toggle">
                <Checkbox
                  checked={viewedFiles.has(section.path)}
                  onchange={(next) => onSetFileViewed?.(section.path, next)}
                  ariaLabel={`Mark ${section.path} as viewed`}
                />
                <span>Viewed</span>
              </label>
            {/if}
            <span class="font-mono text-micro tabular-nums text-textMuted">
              {churnSummary(section.additions, section.deletions)}
            </span>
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
      : ''}"
    role="presentation"
    onpointerdown={(e) => index >= 0 && onLinePointerDown(index, e)}
    onpointerenter={() => index >= 0 && onLinePointerEnter(index)}
    onpointerup={onLinePointerUp}
  >
    <span class="flex shrink-0 select-none items-center gap-1 self-stretch bg-surfaceHover/30 px-2">
      {#if effectiveCanStage}
        {#if line && (line.type === "add" || line.type === "del") && index >= 0}
          {@render stageBox(index)}
        {:else}
          <span class="w-3.5 shrink-0"></span>
        {/if}
      {/if}
      {#if effectiveCommentsEnabled && line && (line.type === "add" || line.type === "del" || line.type === "ctx") && index >= 0}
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
      {#if numbered}
        <span
          class="shrink-0 text-right text-micro tabular-nums text-faint"
          style="width: {gutterDigits}ch"
          >{(side === "old" ? line?.oldNo : line?.newNo) ?? ""}</span
        >
      {/if}
      <span
        class="w-2 shrink-0 text-center font-semibold {line?.type === 'add'
          ? 'text-ok'
          : line?.type === 'del'
            ? 'text-danger'
            : 'text-transparent'}"
        >{line?.type === "add" ? "+" : line?.type === "del" ? "-" : " "}</span
      >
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
    <div
      class="flex w-full items-center gap-2 bg-surfaceHover/70 px-3 {wrapping ? 'items-start' : ''}"
      style={wrapping ? `min-height: ${ROW_HEIGHT}px` : `height: ${ROW_HEIGHT}px`}
    >
      {#if row.line.type === "meta" && row.line.content.startsWith("diff --git ")}
        {@const section = sectionAt(outline, row.index)}
        {#if section?.path}
          <LanguageLogo filePath={section.path} size={12} class="shrink-0" />
          <span class="truncate font-sans text-meta font-semibold text-textPrimary">{section.path}</span>
          <span class="ml-auto flex shrink-0 items-center gap-2">
            {#if viewedFiles && onSetFileViewed}
              <label class="flex cursor-pointer items-center gap-1 font-sans text-micro text-textMuted hover:text-textPrimary" data-testid="diff-file-viewed-toggle">
                <Checkbox
                  checked={viewedFiles.has(section.path)}
                  onchange={(next) => onSetFileViewed?.(section.path, next)}
                  ariaLabel={`Mark ${section.path} as viewed`}
                />
                <span>Viewed</span>
              </label>
            {/if}
            <span class="font-mono text-micro tabular-nums text-textMuted">
              {churnSummary(section.additions, section.deletions)}
            </span>
          </span>
        {:else}
          <span class="truncate text-meta text-textMuted">{row.line.content}</span>
        {/if}
      {:else if row.line.type === "hdr" && row.line.content.startsWith("@@")}
        {@const hunkMeta = expandedDiff.hunkMetaByHeaderLine.get(row.line)}
        <span class="truncate text-meta text-textMuted">{row.line.content}</span>
        {#if effectiveCanExpandContext && hunkMeta}
          {#if hunkMeta.canExpandAbove > 0}
            <button
              type="button"
              onclick={() => void handleExpandHunkContext(hunkMeta, "above")}
              disabled={activeExpandingKey === hunkMeta.key}
              data-testid="diff-expand-above"
              aria-label="Expand context above hunk"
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
              onclick={() => void handleExpandHunkContext(hunkMeta, "below")}
              disabled={activeExpandingKey === hunkMeta.key}
              data-testid="diff-expand-below"
              aria-label="Expand context below hunk"
              title="Expand context lines below"
              class="gp-btn shrink-0 px-1.5! font-sans text-micro"
              data-size="sm"
              data-variant="ghost"
            >
              ↓ +{hunkMeta.canExpandBelowCount !== null ? Math.min(CONTEXT_EXPAND_STEP, hunkMeta.canExpandBelowCount) : CONTEXT_EXPAND_STEP}
            </button>
          {/if}
        {/if}
        {#if effectiveCanStage && onStageHunk}
          <button
            type="button"
            onclick={() => stageHunk(row.index)}
            disabled={stagingBlocked}
            title={stagingBlockedReason}
            class="gp-btn ml-auto shrink-0 px-2! font-sans text-micro"
            data-size="sm"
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

<style>
  .core-diff-compact {
    border-radius: var(--gp-r-sm);
    border: 1px solid var(--gp-edge);
  }
</style>
