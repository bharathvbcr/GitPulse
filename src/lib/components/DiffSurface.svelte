<script lang="ts" module>
  import { createParseCache, annotateRange, type AnnotatedDiffLine } from "../diff/wordDiff";
  import { composeLineSpans, shiftMatches, type DiffSpan, type Range } from "../diff/highlight";
  import type { SupportedLanguage } from "../files/syntaxHighlight";

  const parseCache = createParseCache();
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

  export const SURFACE_WRAP_MAX_LINES = 4_000;
  export const SURFACE_WRAP_OVERRIDE_MAX_LINES = 12_000;
  export const SURFACE_MAX_RENDER_LINES = 300_000;
  export const SURFACE_SYNTAX_MAX_LINES = 60_000;
</script>

<script lang="ts">
  import {
    AlertTriangle,
    ChevronDown,
    ChevronUp,
    Download,
    FileDiff,
    Filter,
    MessageSquarePlus,
    Search,
    Trash2,
    WrapText,
    X,
  } from "@lucide/svelte";
  import VirtualList from "./VirtualList.svelte";
  import LanguageLogo from "./LanguageLogo.svelte";
  import {
    buildSplitRows,
    lineForSplitRow,
    lineTones,
    splitRowForLine,
    splitTones,
    TONE_ADD,
    TONE_DEL,
    TONE_FILE,
    TONE_MOD,
    type SplitModel,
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
  import { detectLanguageFromPath, tokenClass } from "../files/syntaxHighlight";
  import { observeResize } from "../dom/observeResize";
  import { buildReviewCommentIndex } from "../diff/commentIndex";
  import { buildUnifiedDiffFromFiles, type DiffSurfaceFile } from "../diff/prFiles";
  import type {
    AddReviewCommentInput,
    ReviewComment,
    ReviewCommentSide,
  } from "../diff/reviewComments";
  import { LAYERS } from "../ui/layers";

  interface Props {
    /** Normalized multi-file diff entries (e.g. paginated GitHub PR files). */
    files?: readonly DiffSurfaceFile[];
    /** Raw unified diff text (e.g. turn checkpoint diffs). Ignored when `files` is provided. */
    patch?: string;
    initialViewMode?: "unified" | "split";
    truncated?: boolean;
    redacted?: boolean;
    totalBytes?: number;
    emptyMessage?: string;
    /** Pagination metadata when backed by paginated remote PR files. */
    hasMoreFiles?: boolean;
    loadingMoreFiles?: boolean;
    apiLimitReached?: boolean;
    totalFilesHint?: number;
    onLoadMoreFiles?: () => void;
    /** On-demand patch loader for files whose patch was omitted by GitHub. */
    onLoadFilePatch?: (filePath: string) => void;
    loadingPatchPaths?: ReadonlySet<string>;
    patchErrors?: ReadonlyMap<string, string>;
    /** Inline review comments & callbacks. */
    comments?: readonly ReviewComment[];
    onAddComment?: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
    onRemoveComment?: (id: string) => void;
    /** Height utility class for the virtualized diff viewport. */
    heightClass?: string;
  }

  let {
    files,
    patch = "",
    initialViewMode = "unified",
    truncated = false,
    redacted = false,
    totalBytes,
    emptyMessage = "No textual changes in this diff.",
    hasMoreFiles = false,
    loadingMoreFiles = false,
    apiLimitReached = false,
    totalFilesHint,
    onLoadMoreFiles,
    onLoadFilePatch,
    loadingPatchPaths,
    patchErrors,
    comments = [],
    onAddComment,
    onRemoveComment,
    heightClass = "h-[460px]",
  }: Props = $props();

  const ROW_HEIGHT = 20;
  const OVERSCAN = 20;
  const EMPTY_SPLIT_MODEL: SplitModel = { rows: [], lineToRow: new Int32Array(0) };

  let viewMode = $state<"unified" | "split">("unified");
  let viewModeInitialized = false;
  $effect(() => {
    if (!viewModeInitialized) {
      viewMode = initialViewMode;
      viewModeInitialized = true;
    }
  });

  let wordWrap = $state(false);
  let forceWrapOverride = $state(false);
  let syntaxOn = $state(true);

  let searchOpen = $state(false);
  let searchQuery = $state("");
  let searchCase = $state(false);
  let searchRegex = $state(false);
  let searchIndex = $state(0);

  let fileFilter = $state("");
  let fileListOpen = $state(true);

  let unifiedScroll = $state(0);
  let splitScroll = $state(0);
  let viewportHeight = $state(420);
  let bodyEl = $state<HTMLElement>();

  let draftAnchor = $state<{
    filePath: string;
    lineNumber: number;
    side: ReviewCommentSide;
    snippet: string;
  } | null>(null);
  let draftNote = $state("");

  const effectivePatch = $derived(files ? buildUnifiedDiffFromFiles(files) : patch);
  const allLines = $derived(parseCache.parse(effectivePatch));
  const cutByRenderer = $derived(allLines.length > SURFACE_MAX_RENDER_LINES);
  const lines = $derived(cutByRenderer ? allLines.slice(0, SURFACE_MAX_RENDER_LINES) : allLines);
  const outline = $derived(buildOutline(lines));

  const filesByPath = $derived.by(() => {
    const map = new Map<string, DiffSurfaceFile>();
    if (files) {
      for (const f of files) map.set(f.path, f);
    }
    return map;
  });

  const fileEntries = $derived.by(() => {
    if (files) {
      const outlineIndexByPath = new Map<string, number>();
      for (const sec of outline.files) {
        if (sec.path && !outlineIndexByPath.has(sec.path)) {
          outlineIndexByPath.set(sec.path, sec.index);
        }
      }
      return files.map((f) => ({
        path: f.path,
        oldPath: f.oldPath,
        status: f.status,
        additions: f.additions,
        deletions: f.deletions,
        patchOmitted: f.patchOmitted,
        unavailableReason: f.unavailableReason ?? null,
        lineIndex: outlineIndexByPath.get(f.path) ?? 0,
      }));
    }
    return outline.files.map((sec) => ({
      path: sec.path,
      oldPath: sec.oldPath ?? null,
      status: "modified",
      additions: sec.additions,
      deletions: sec.deletions,
      patchOmitted: false,
      unavailableReason: null,
      lineIndex: sec.index,
    }));
  });

  const filteredFileEntries = $derived.by(() => {
    const q = fileFilter.trim().toLowerCase();
    if (!q) return fileEntries;
    return fileEntries.filter(
      (f) =>
        f.path.toLowerCase().includes(q) ||
        (f.oldPath?.toLowerCase().includes(q) ?? false),
    );
  });

  const totals = $derived.by(() => {
    let additions = 0;
    let deletions = 0;
    for (const f of fileEntries) {
      additions += f.additions;
      deletions += f.deletions;
    }
    return { additions, deletions };
  });

  // Lazy split model: never runs buildSplitRows or splitTones in unified mode.
  const splitModel = $derived(viewMode === "split" ? buildSplitRows(lines) : EMPTY_SPLIT_MODEL);
  const splitRows = $derived(splitModel.rows);
  const tones = $derived(viewMode === "split" ? splitTones(splitModel) : lineTones(lines));
  const renderedRowCount = $derived(viewMode === "split" ? splitRows.length : lines.length);

  const gutterDigits = $derived.by(() => {
    let max = 0;
    for (const line of lines) {
      if (line.oldNo && line.oldNo > max) max = line.oldNo;
      if (line.newNo && line.newNo > max) max = line.newNo;
    }
    return Math.max(3, String(max).length);
  });

  const syntaxAvailable = $derived(lines.length <= SURFACE_SYNTAX_MAX_LINES);
  const syntaxActive = $derived(syntaxOn && syntaxAvailable);

  const wrapAvailable = $derived(renderedRowCount <= SURFACE_WRAP_MAX_LINES);
  const wrapOverrideAllowed = $derived(renderedRowCount <= SURFACE_WRAP_OVERRIDE_MAX_LINES);
  const wrapping = $derived(wordWrap && (wrapAvailable || (forceWrapOverride && wrapOverrideAllowed)));

  // O(1) indexed review comments
  const commentIndex = $derived(buildReviewCommentIndex(comments));

  const languageByPath = new Map<string, SupportedLanguage>();
  function languageForLine(index: number): SupportedLanguage {
    const path = languagePathForLine(outline, index, null) ?? "";
    let language = languageByPath.get(path);
    if (language === undefined) {
      language = detectLanguageFromPath(path);
      languageByPath.set(path, language);
    }
    return language;
  }

  function renderedText(line: AnnotatedDiffLine | undefined): string {
    if (!line) return "";
    if (line.type === "add" || line.type === "del") return line.content.slice(1);
    if (line.type === "ctx") return line.content.startsWith(" ") ? line.content.slice(1) : line.content;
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
  const activeScroll = $derived(viewMode === "split" ? splitScroll : unifiedScroll);
  const topLineIndex = $derived.by(() => {
    const row = Math.floor(activeScroll / ROW_HEIGHT);
    return viewMode === "split"
      ? lineForSplitRow(splitModel, row)
      : Math.min(row, Math.max(0, lines.length - 1));
  });

  let lastMatchSig = "";
  $effect(() => {
    const sig = `${searchQuery}|${searchCase}|${searchRegex}|${search.matches.length}`;
    if (sig === lastMatchSig) return;
    lastMatchSig = sig;
    if (search.matches.length === 0) {
      searchIndex = 0;
      return;
    }
    const anchor = firstMatchFrom(search.matches, topLineIndex);
    searchIndex = anchor < 0 ? 0 : anchor;
  });

  function setScroll(next: number): void {
    if (viewMode === "split") splitScroll = next;
    else unifiedScroll = next;
  }

  function scrollToLine(lineIndex: number): void {
    const row = viewMode === "split" ? splitRowForLine(splitModel, lineIndex) : lineIndex;
    setScroll(scrollForRow(row, renderedRowCount, ROW_HEIGHT, viewportHeight));
  }

  function stepSearch(delta: 1 | -1): void {
    if (search.matches.length === 0) return;
    const next = stepMatch(searchIndex, search.matches.length, delta);
    searchIndex = next;
    const match = search.matches[next];
    if (match) scrollToLine(match.lineIndex);
  }

  function setViewMode(next: "unified" | "split"): void {
    if (next === viewMode) return;
    const anchor = topLineIndex;
    viewMode = next;
    const row = next === "split" ? splitRowForLine(splitModel, anchor) : anchor;
    const count = next === "split" ? splitRows.length : lines.length;
    const offset = Math.max(0, row * ROW_HEIGHT);
    const clamped = Math.min(offset, Math.max(0, count * ROW_HEIGHT - viewportHeight));
    if (next === "split") splitScroll = clamped;
    else unifiedScroll = clamped;
  }

  const ticks = $derived(buildTicks(tones));
  const marks = $derived(
    fileMarks(
      outline.files.map((file) => file.index),
      renderedRowCount,
      viewMode === "split" ? (line) => splitRowForLine(splitModel, line) : undefined,
    ),
  );
  const band = $derived(viewportBand(activeScroll, viewportHeight, renderedRowCount, ROW_HEIGHT));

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

  $effect(() => {
    const el = bodyEl;
    if (!el || typeof ResizeObserver === "undefined") return;
    return observeResize(el, (entries) => {
      const measured = entries[0]?.contentRect.height;
      viewportHeight = Number.isFinite(measured) && measured > 0 ? measured : 0;
    });
  });

  function unifiedRow(index: number): AnnotatedDiffLine | undefined {
    const line = lines[index];
    if (line && (line.type === "add" || line.type === "del") && !line.segments) {
      annotateRange(lines, Math.max(0, index - 4), Math.min(lines.length, index + 8));
    }
    return line;
  }

  function splitRow(index: number): SplitRow | undefined {
    const item = splitRows[index];
    if (item && item.kind === "code") {
      if (item.leftIndex >= 0 && item.left && !item.left.segments && item.left.type === "del") {
        annotateRange(lines, Math.max(0, item.leftIndex - 4), Math.min(lines.length, item.leftIndex + 8));
      }
      if (item.rightIndex >= 0 && item.right && !item.right.segments && item.right.type === "add") {
        annotateRange(lines, Math.max(0, item.rightIndex - 4), Math.min(lines.length, item.rightIndex + 8));
      }
    }
    return item;
  }

  function rowSpans(line: AnnotatedDiffLine, index: number): DiffSpan[] {
    const text = renderedText(line);
    const hits = matchesByLine.get(index);
    const matches = hits ? shiftMatches(hits, markerOffset(line), text.length) : [];
    return spansFor(line, text, languageForLine(index), syntaxActive, matches);
  }

  function lineAnchor(index: number): {
    filePath: string;
    lineNumber: number;
    side: ReviewCommentSide;
    snippet: string;
  } | null {
    const line = lines[index];
    if (!line || line.type === "hdr" || line.type === "meta" || line.type === "binary") return null;
    const filePath = languagePathForLine(outline, index, null) ?? "";
    if (!filePath) return null;
    const side: ReviewCommentSide = line.type === "del" ? "old" : line.type === "add" ? "new" : "ctx";
    const lineNumber = side === "old" ? (line.oldNo ?? line.newNo ?? 0) : (line.newNo ?? line.oldNo ?? 0);
    if (lineNumber <= 0) return null;
    return { filePath, lineNumber, side, snippet: line.content };
  }

  function countCommentsAt(index: number): number {
    if (commentIndex.total === 0) return 0;
    const info = lineAnchor(index);
    if (!info) return 0;
    return commentIndex.countForLine(info.filePath, info.side, info.lineNumber);
  }

  function openCommentComposer(index: number): void {
    const info = lineAnchor(index);
    if (!info) return;
    draftAnchor = info;
    draftNote = "";
  }

  function submitDraftComment(): void {
    if (!draftAnchor || !onAddComment || !draftNote.trim()) return;
    onAddComment({
      filePath: draftAnchor.filePath,
      startLine: draftAnchor.lineNumber,
      endLine: draftAnchor.lineNumber,
      side: draftAnchor.side,
      snippet: draftAnchor.snippet,
      note: draftNote.trim(),
    });
    draftAnchor = null;
    draftNote = "";
  }

  function formatByteCount(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  function statusTone(status: string): string {
    if (status === "added") return "ok";
    if (status === "removed" || status === "deleted") return "danger";
    if (status === "renamed") return "accent";
    return "neutral";
  }
</script>

<div class="space-y-2 text-meta" data-testid="diff-surface">
  {#if redacted || truncated || cutByRenderer || apiLimitReached}
    <div class="gp-notice flex flex-wrap items-center gap-2 text-micro" data-tone="warn" role="status">
      <AlertTriangle size={13} class="shrink-0" />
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
      {#if cutByRenderer}
        <span>
          Diff exceeds {SURFACE_MAX_RENDER_LINES.toLocaleString()} lines — showing the first {SURFACE_MAX_RENDER_LINES.toLocaleString()}.
        </span>
      {/if}
      {#if apiLimitReached}
        <span data-testid="pr-api-limit-notice">
          GitHub's API returns at most 3,000 files per pull request. Open the PR on GitHub or check it out locally to inspect remaining files.
        </span>
      {/if}
    </div>
  {/if}

  {#if lines.length === 0 && fileEntries.length === 0}
    <div class="flex items-center gap-2 rounded-lg border border-edge px-3 py-3 text-textMuted">
      <FileDiff size={14} />
      <span>{emptyMessage}</span>
    </div>
  {:else}
    <!-- Toolbar -->
    <div class="flex flex-wrap items-center justify-between gap-2 text-micro font-mono text-textMuted">
      <div class="flex flex-wrap items-center gap-2">
        <span>
          {fileEntries.length}{totalFilesHint && totalFilesHint > fileEntries.length ? ` of ${totalFilesHint}` : ""} {fileEntries.length === 1 ? "file" : "files"} ·
          <span class="text-ok">+{totals.additions}</span>
          <span class="mx-0.5">/</span>
          <span class="text-danger">−{totals.deletions}</span>
        </span>
        {#if fileEntries.length > 1}
          <button
            type="button"
            class="gp-btn font-sans"
            data-size="sm"
            data-variant="ghost"
            onclick={() => (fileListOpen = !fileListOpen)}
          >
            {fileListOpen ? "Hide files" : "Show files"}
          </button>
        {/if}
      </div>

      <div class="flex flex-wrap items-center gap-1.5 font-sans">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-variant={searchOpen ? "primary" : "ghost"}
          aria-pressed={searchOpen}
          data-testid="diff-surface-search-toggle"
          onclick={() => (searchOpen = !searchOpen)}
        >
          <Search size={11} />
          <span>Find</span>
        </button>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-variant={wordWrap ? "primary" : "ghost"}
          aria-pressed={wordWrap}
          title="Toggle word wrap"
          onclick={() => (wordWrap = !wordWrap)}
        >
          <WrapText size={11} />
          <span>Wrap</span>
        </button>
        <div class="gp-segmented" role="group" aria-label="Diff layout">
          <button
            type="button"
            onclick={() => setViewMode("unified")}
            aria-pressed={viewMode === "unified"}
            data-active={viewMode === "unified" ? "true" : "false"}
            data-testid="diff-surface-mode-unified"
            class="gp-seg-btn"
          >
            Unified
          </button>
          <button
            type="button"
            onclick={() => setViewMode("split")}
            aria-pressed={viewMode === "split"}
            data-active={viewMode === "split" ? "true" : "false"}
            data-testid="diff-surface-mode-split"
            class="gp-seg-btn"
          >
            Split
          </button>
        </div>
      </div>
    </div>

    {#if searchOpen}
      <div class="flex flex-wrap items-center gap-1.5 rounded-lg border border-edge bg-surface px-2 py-1 text-micro" data-testid="diff-surface-search-bar">
        <Search size={11} class="shrink-0 text-textMuted" />
        <input
          type="text"
          bind:value={searchQuery}
          placeholder="Find in diff…"
          aria-label="Find in diff"
          class="min-w-0 flex-1 bg-transparent text-textPrimary outline-none placeholder:text-textMuted"
          onkeydown={(e) => {
            if (e.key === "Enter") {
              e.preventDefault();
              stepSearch(e.shiftKey ? -1 : 1);
            } else if (e.key === "Escape") {
              e.preventDefault();
              searchOpen = false;
              searchQuery = "";
            }
          }}
        />
        <span class="font-mono text-textMuted tabular-nums">
          {searchQuery.trim() ? matchLabel(search, searchIndex) : ""}
        </span>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-variant={searchCase ? "primary" : "ghost"}
          aria-pressed={searchCase}
          onclick={() => (searchCase = !searchCase)}
        >
          Aa
        </button>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-variant={searchRegex ? "primary" : "ghost"}
          aria-pressed={searchRegex}
          onclick={() => (searchRegex = !searchRegex)}
        >
          .*
        </button>
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          aria-label="Previous match"
          disabled={search.matches.length === 0}
          onclick={() => stepSearch(-1)}
        >
          <ChevronUp size={12} />
        </button>
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          aria-label="Next match"
          disabled={search.matches.length === 0}
          onclick={() => stepSearch(1)}
        >
          <ChevronDown size={12} />
        </button>
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          aria-label="Close find"
          onclick={() => {
            searchOpen = false;
            searchQuery = "";
          }}
        >
          <X size={12} />
        </button>
      </div>
    {/if}

    {#if !wrapAvailable && wordWrap}
      <div class="gp-notice flex items-center justify-between gap-2 text-micro" data-tone="unknown" data-testid="diff-surface-wrap-notice" role="status">
        <span>
          {#if !wrapOverrideAllowed}
            Word wrap is disabled above {SURFACE_WRAP_OVERRIDE_MAX_LINES.toLocaleString()} rows ({renderedRowCount.toLocaleString()} rows) to keep virtual scrolling fast.
          {:else if wrapping}
            Word wrap is forced on for {renderedRowCount.toLocaleString()} rows (above the {SURFACE_WRAP_MAX_LINES.toLocaleString()}-line windowing cap).
          {:else}
            Word wrap is paused above {SURFACE_WRAP_MAX_LINES.toLocaleString()} lines ({renderedRowCount.toLocaleString()} rows) to keep virtual scrolling fast.
          {/if}
        </span>
        {#if wrapOverrideAllowed}
          <button
            type="button"
            class="gp-btn shrink-0"
            data-size="sm"
            onclick={() => (forceWrapOverride = !forceWrapOverride)}
          >
            {wrapping ? "Pause wrap" : "Enable wrap anyway"}
          </button>
        {/if}
      </div>
    {/if}

    <!-- File list / navigator -->
    {#if fileListOpen && fileEntries.length > 1}
      <div class="space-y-1 rounded-lg border border-edge bg-surface/50 p-1.5" data-testid="diff-surface-file-list">
        {#if fileEntries.length > 4}
          <div class="flex items-center gap-1.5 rounded border border-edge bg-background px-2 py-1">
            <Filter size={11} class="shrink-0 text-textMuted" />
            <input
              bind:value={fileFilter}
              type="text"
              placeholder="Filter files…"
              aria-label="Filter changed files"
              class="min-w-0 flex-1 bg-transparent text-micro text-textPrimary outline-none placeholder:text-textMuted"
            />
          </div>
        {/if}
        <div class="max-h-36 space-y-0.5 overflow-y-auto">
          {#each filteredFileEntries as entry (entry.path)}
            {@const fComments = commentIndex.countForFile(entry.path)}
            {@const isLoadingPatch = loadingPatchPaths?.has(entry.path) ?? false}
            {@const patchErr = patchErrors?.get(entry.path) ?? null}
            <div class="flex items-center justify-between gap-2 rounded px-1.5 py-0.5 hover:bg-surfaceHover/60">
              <button
                type="button"
                class="flex min-w-0 flex-1 items-center gap-1.5 text-left font-mono text-micro text-textPrimary"
                onclick={() => scrollToLine(entry.lineIndex)}
              >
                <LanguageLogo filePath={entry.path} size={11} class="shrink-0" />
                <span class="truncate">
                  {#if entry.oldPath && entry.status === "renamed"}
                    {entry.oldPath} → {entry.path}
                  {:else}
                    {entry.path}
                  {/if}
                </span>
              </button>
              <div class="flex shrink-0 items-center gap-1.5 font-mono text-micro">
                {#if fComments > 0}
                  <span class="gp-chip" data-tone="accent" data-testid="unified-file-comment-count">
                    {fComments} note{fComments === 1 ? "" : "s"}
                  </span>
                {/if}
                {#if entry.status !== "modified"}
                  <span class="gp-chip" data-tone={statusTone(entry.status)}>{entry.status}</span>
                {/if}
                {#if entry.patchOmitted && onLoadFilePatch}
                  <button
                    type="button"
                    class="gp-btn font-sans"
                    data-size="sm"
                    disabled={isLoadingPatch}
                    data-testid="pr-load-file-patch-btn"
                    onclick={() => onLoadFilePatch?.(entry.path)}
                  >
                    <Download size={10} />
                    <span>{isLoadingPatch ? "Loading…" : "Load patch"}</span>
                  </button>
                {/if}
                <span class="text-ok">+{entry.additions}</span>
                <span class="text-danger">−{entry.deletions}</span>
              </div>
            </div>
            {#if patchErr}
              <div class="px-2 text-micro text-danger">{patchErr}</div>
            {/if}
          {/each}
        </div>
        {#if hasMoreFiles && onLoadMoreFiles}
          <div class="flex items-center justify-between gap-2 pt-1 text-micro text-textMuted">
            <span>Loaded {fileEntries.length}{totalFilesHint ? ` of ${totalFilesHint}` : ""} files</span>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={loadingMoreFiles}
              data-testid="pr-load-more-files-btn"
              onclick={() => onLoadMoreFiles?.()}
            >
              {loadingMoreFiles ? "Loading more…" : "Load more files"}
            </button>
          </div>
        {/if}
      </div>
    {:else if hasMoreFiles && onLoadMoreFiles}
      <div class="flex items-center justify-between gap-2 rounded-lg border border-edge bg-surface/50 px-2.5 py-1.5 text-micro text-textMuted">
        <span>Loaded {fileEntries.length}{totalFilesHint ? ` of ${totalFilesHint}` : ""} files</span>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={loadingMoreFiles}
          data-testid="pr-load-more-files-btn"
          onclick={() => onLoadMoreFiles?.()}
        >
          {loadingMoreFiles ? "Loading more…" : "Load more files"}
        </button>
      </div>
    {/if}

    <!-- Virtualized diff viewport + minimap -->
    <div
      bind:this={bodyEl}
      class="relative flex {heightClass} min-h-48 overflow-hidden rounded-lg border border-edge bg-background"
    >
      {#if viewMode === "unified"}
        <VirtualList
          items={lines}
          rowHeight={ROW_HEIGHT}
          virtualize={!wrapping}
          overscan={OVERSCAN}
          contentWidth={!wrapping}
          bind:scrollTop={unifiedScroll}
          class="flex-1 min-h-0 font-mono text-micro"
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
          virtualize={!wrapping}
          overscan={OVERSCAN}
          contentWidth={!wrapping}
          bind:scrollTop={splitScroll}
          class="flex-1 min-h-0 font-mono text-micro"
        >
          {#snippet row(_, index)}
            {@const item = splitRow(index)}
            {#if item}
              {@render splitLine(item)}
            {/if}
          {/snippet}
        </VirtualList>
      {/if}

      {#if ticks.length > 0}
        <!-- svelte-ignore a11y_no_static_element_interactions -->
        <div
          class="relative h-full w-3 shrink-0 cursor-pointer select-none overflow-hidden bg-surface hover:w-4"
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

    <!-- Anchored review comment composer -->
    {#if draftAnchor && onAddComment}
      <div class="rounded-lg border border-accent/35 bg-surface p-2 font-sans space-y-1.5" data-testid="unified-comment-composer">
        <div class="text-micro font-mono text-textMuted">
          Comment on {draftAnchor.filePath}:{draftAnchor.lineNumber}
        </div>
        <textarea
          class="gp-field-multi w-full min-h-12 text-xs"
          placeholder="Write review note for the agent…"
          aria-label={`Review note for ${draftAnchor.filePath}:${draftAnchor.lineNumber}`}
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
          <button type="button" class="gp-btn" data-size="sm" data-variant="ghost" onclick={() => (draftAnchor = null)}>
            Cancel
          </button>
          <button type="button" class="gp-btn" data-size="sm" data-variant="primary" disabled={!draftNote.trim()} onclick={submitDraftComment}>
            Add comment
          </button>
        </div>
      </div>
    {/if}

    <!-- Anchored review comments list (rendered outside fixed-height VirtualList rows) -->
    {#if comments.length > 0}
      <div class="space-y-1" data-testid="diff-surface-comments-list">
        {#each comments as c (c.id)}
          <div
            class="flex items-start justify-between gap-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-1.5 font-sans text-micro text-textPrimary"
            data-testid="unified-inline-comment"
          >
            <div class="min-w-0 flex-1">
              <span class="font-mono text-accent">
                {c.filePath}:{c.startLine}{c.endLine > c.startLine ? `-${c.endLine}` : ""}
              </span>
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
      </div>
    {/if}
  {/if}
</div>

{#snippet code(line: AnnotatedDiffLine, index: number)}
  <span class="min-w-0 {wrapping ? 'whitespace-pre-wrap wrap-break-word' : 'whitespace-pre'}"
    >{#each rowSpans(line, index) as span}<span
        class="{syntaxActive ? tokenClass(span.token) : ''} {span.changed
          ? line.type === 'del'
            ? 'rounded-sm bg-danger/35 font-semibold'
            : 'rounded-sm bg-ok/35 font-semibold'
          : ''} {span.match
          ? activeMatch?.lineIndex === index
            ? 'rounded-sm bg-warn text-onWarn'
            : 'rounded-sm bg-warn/30'
          : ''}">{span.text}</span
      >{/each}</span
  >
{/snippet}

{#snippet unifiedLine(line: AnnotatedDiffLine, index: number)}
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
    class="group/diffrow flex w-full {wrapping ? 'items-start' : 'items-center'} {tint}"
    style={wrapping ? `min-height: ${ROW_HEIGHT}px` : `height: ${ROW_HEIGHT}px`}
  >
    <span class="sticky left-0 flex shrink-0 self-stretch bg-background" style="z-index: {LAYERS.STICKY}">
      <span class="flex select-none items-center gap-1 self-stretch px-2 {tint}">
        {#if onAddComment && (line.type === "add" || line.type === "del" || line.type === "ctx")}
          {@const rowComments = countCommentsAt(index)}
          <button
            type="button"
            onclick={() => openCommentComposer(index)}
            class="flex h-3.5 min-w-3.5 shrink-0 items-center justify-center rounded px-0.5 text-micro {rowComments > 0
              ? 'bg-accent/20 text-accent opacity-100'
              : 'opacity-0 group-hover/diffrow:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15'}"
            data-testid="unified-line-comment-btn"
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
        <span class="shrink-0 text-right text-micro tabular-nums text-faint" style="width: {gutterDigits}ch">{line.oldNo ?? ""}</span>
        <span class="shrink-0 text-right text-micro tabular-nums text-faint" style="width: {gutterDigits}ch">{line.newNo ?? ""}</span>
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

    {#if line.type === "meta" && line.content.startsWith("diff --git ")}
      {@const section = sectionAt(outline, index)}
      {@const surfaceFile = section?.path ? filesByPath.get(section.path) : undefined}
      <span class="flex min-w-0 flex-1 items-center gap-2 pr-3 font-sans text-meta">
        {#if section?.path}
          <LanguageLogo filePath={section.path} size={12} class="shrink-0" />
          <span class="truncate font-semibold text-textPrimary">{section.path}</span>
          {#if section.oldPath}
            <span class="shrink-0 text-micro text-textMuted">← {section.oldPath}</span>
          {/if}
          {#if surfaceFile?.patchOmitted && onLoadFilePatch}
            <button
              type="button"
              class="gp-btn ml-auto shrink-0"
              data-size="sm"
              disabled={loadingPatchPaths?.has(section.path) ?? false}
              onclick={() => onLoadFilePatch?.(section.path)}
            >
              {loadingPatchPaths?.has(section.path) ? "Loading…" : "Load patch"}
            </button>
          {:else}
            <span class="ml-auto shrink-0 font-mono text-micro tabular-nums text-textMuted">
              {churnSummary(section.additions, section.deletions)}
            </span>
          {/if}
        {:else}
          <span class="truncate font-mono text-textMuted">{line.content}</span>
        {/if}
      </span>
    {:else if line.type === "hdr"}
      <span class="min-w-0 pr-3 text-micro text-textMuted whitespace-pre">{line.content}</span>
    {:else if line.type === "meta"}
      <span class="min-w-0 pr-3 text-micro italic text-faint whitespace-pre">{line.content}</span>
    {:else if line.type === "binary"}
      <span class="flex min-w-0 items-center gap-2 pr-3 text-micro text-warn">
        <span class="shrink-0 rounded-sm bg-warn/20 px-1 font-sans">Binary</span>
        <span class="whitespace-pre">{line.content}</span>
      </span>
    {:else}
      <span class="min-w-0 pr-3 {line.type === 'ctx' ? 'text-textPrimary/80' : 'text-textPrimary'}">
        {@render code(line, index)}
      </span>
    {/if}
  </div>
{/snippet}

{#snippet splitSide(line: AnnotatedDiffLine | null, index: number, side: "old" | "new")}
  {@const tint =
    !line
      ? "bg-surfaceHover/25"
      : line.type === "add"
        ? "bg-ok/15"
        : line.type === "del"
          ? "bg-danger/15"
          : ""}
  <div class="group/diffrow flex min-w-0 flex-1 {wrapping ? 'items-start' : 'items-center'} {tint}">
    <span class="flex shrink-0 select-none items-center gap-1 self-stretch bg-surfaceHover/30 px-2">
      {#if onAddComment && line && (line.type === "add" || line.type === "del" || line.type === "ctx") && index >= 0}
        {@const rowComments = countCommentsAt(index)}
        <button
          type="button"
          onclick={() => openCommentComposer(index)}
          class="flex h-3.5 min-w-3.5 shrink-0 items-center justify-center rounded px-0.5 text-micro {rowComments > 0
            ? 'bg-accent/20 text-accent opacity-100'
            : 'opacity-0 group-hover/diffrow:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15'}"
          data-testid="unified-line-comment-btn"
          aria-label="Add review comment on line"
        >
          {#if rowComments > 0}
            <span class="font-mono text-micro leading-none">{rowComments}</span>
          {:else}
            <MessageSquarePlus size={10} />
          {/if}
        </button>
      {/if}
      <span class="shrink-0 text-right text-micro tabular-nums text-faint" style="width: {gutterDigits}ch">
        {(side === "old" ? line?.oldNo : line?.newNo) ?? ""}
      </span>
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
      <span class="min-w-0 flex-1 pr-2 {line.type === 'ctx' ? 'text-textPrimary/80' : 'text-textPrimary'}">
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
          <span class="ml-auto shrink-0 font-mono text-micro tabular-nums text-textMuted">
            {churnSummary(section.additions, section.deletions)}
          </span>
        {:else}
          <span class="truncate text-micro text-textMuted">{row.line.content}</span>
        {/if}
      {:else}
        <span class="truncate text-micro text-textMuted">{row.line.content}</span>
      {/if}
    </div>
  {:else}
    <div class="flex w-full" style={wrapping ? `min-height: ${ROW_HEIGHT}px` : `height: ${ROW_HEIGHT}px`}>
      {@render splitSide(row.left, row.leftIndex, "old")}
      {@render splitSide(row.right, row.rightIndex, "new")}
    </div>
  {/if}
{/snippet}
