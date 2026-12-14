<script lang="ts" module>
  import { createParseCache, type AnnotatedDiffLine } from "../diff/wordDiff";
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
</script>

<script lang="ts">
  import {
    AlertTriangle,
    FileDiff,
    Filter,
    MessageSquarePlus,
    Palette,
    Search,
    Trash2,
    WrapText,
  } from "@lucide/svelte";
  import { untrack } from "svelte";
  import { get } from "svelte/store";
  import { densityStore } from "../stores/densityStore";
  import { interfaceStore } from "../stores/interfaceStore";
  import { rowHeight, scaledRowHeight } from "../ui/density";
  import { LAYERS } from "../ui/layers";
  import VirtualList from "./VirtualList.svelte";
  import LanguageLogo from "./LanguageLogo.svelte";
  import FindField from "./FindField.svelte";
  import Skeleton from "./Skeleton.svelte";
  import {
    annotateAround as annotateWordDiffAround,
    replacementBlock,
    type ReplacementBlock,
  } from "../diff/wordDiff";
  import {
    buildSplitRows,
    lineTones,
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
    outlineTitle,
    sectionAt,
  } from "../diff/outline";
  import {
    buildTicks,
    fileMarks,
    ratioFromPointer,
    scrollForRatio,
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
  import {
    commentLineKey,
    countReviewCommentsByFile,
    countReviewCommentsByLine,
    indexReviewCommentsByLine,
    type DiffSource,
    type DiffSourceFile,
  } from "../diff/diffSource";
  import type { ReviewComment, ReviewCommentSide } from "../diff/reviewComments";

  interface Props {
    source: DiffSource;
    /** Optional fixed height class for embedded contexts (PR detail, turn panel). */
    heightClass?: string;
    /** Initial layout override (defaults to user Settings > Diff layout). */
    initialViewMode?: "unified" | "split";
    /** Show the side file rail when `source.files` is provided. */
    showFileRail?: boolean;
  }

  let {
    source,
    heightClass = "h-[520px]",
    initialViewMode,
    showFileRail = true,
  }: Props = $props();

  const OVERSCAN = 16;
  const MAX_RENDER_LINES = 300_000;
  const SYNTAX_MAX_LINES = 60_000;
  const PRESSED = "bg-accent/15 text-accent";
  const EMPTY_SPLIT_MODEL: SplitModel = { rows: [], lineToRow: [] };

  let ROW_HEIGHT = $derived(
    scaledRowHeight(
      rowHeight("diff", $densityStore),
      Math.round(($interfaceStore.uiFontScale || 1) * 100),
    ),
  );

  const diffDefaults = get(interfaceStore);
  let viewMode = $state<"unified" | "split">(untrack(() => initialViewMode) ?? diffDefaults.diffLayout);
  let wordWrap = $state(diffDefaults.diffWrap);
  let syntaxOn = $state(diffDefaults.diffSyntax);

  let unifiedScroll = $state(0);
  let splitScroll = $state(0);
  let bodyHeight = $state(420);

  let searchOpen = $state(false);
  let searchQuery = $state("");
  let searchIndex = $state(0);

  let fileFilter = $state("");

  // --- Parsed lines & gated split derivations ------------------------------
  const allLines = $derived(parseCache.parse(source.patch ?? ""));
  const cutByRenderer = $derived(allLines.length > MAX_RENDER_LINES);
  const lines = $derived(cutByRenderer ? allLines.slice(0, MAX_RENDER_LINES) : allLines);
  const outline = $derived(buildOutline(lines));

  // Gate buildSplitRows and splitTones strictly on split mode so unified mode
  // pays zero split-alignment cost.
  const splitModel = $derived(
    viewMode === "split" ? buildSplitRows(lines) : EMPTY_SPLIT_MODEL,
  );
  const splitRows = $derived(splitModel.rows);

  const unifiedTones = $derived(lineTones(lines));
  const splitToneList = $derived(viewMode === "split" ? splitTones(splitModel) : []);
  const tones = $derived(viewMode === "split" ? splitToneList : unifiedTones);
  const renderedRowCount = $derived(viewMode === "split" ? splitRows.length : lines.length);

  const syntaxAvailable = $derived(lines.length <= SYNTAX_MAX_LINES);
  const syntaxActive = $derived(syntaxOn && syntaxAvailable);

  const gutterDigits = $derived.by(() => {
    let max = 0;
    for (const line of lines) {
      if (line.oldNo && line.oldNo > max) max = line.oldNo;
      if (line.newNo && line.newNo > max) max = line.newNo;
    }
    return Math.max(3, String(max).length);
  });

  const activeFilePath = $derived(
    source.selectedFilePath ??
      (outline.files.length === 1 ? outline.files[0].path : null),
  );
  const headingTitle = $derived(
    outlineTitle(outline, source.title ?? source.selectedFilePath ?? "Diff"),
  );
  const churn = $derived(churnSummary(outline.additions, outline.deletions));

  const languageByPath = new Map<string, SupportedLanguage>();
  function languageForLine(index: number): SupportedLanguage {
    const path = languagePathForLine(outline, index, activeFilePath) ?? "";
    let lang = languageByPath.get(path);
    if (lang === undefined) {
      lang = detectLanguageFromPath(path);
      languageByPath.set(path, lang);
    }
    return lang;
  }

  // --- Word-diff halo annotation -------------------------------------------
  let lastBoundsBlock: ({ source: readonly AnnotatedDiffLine[] } & ReplacementBlock) | null =
    null;

  function annotateAround(index: number): void {
    const line = lines[index];
    if (!line || (line.type !== "del" && line.type !== "add")) return;
    if (line.segments !== undefined) return;
    const cached =
      lastBoundsBlock !== null &&
      lastBoundsBlock.source === lines &&
      index >= lastBoundsBlock.delStart &&
      index < lastBoundsBlock.addEnd;
    const block = cached ? lastBoundsBlock : replacementBlock(lines, index);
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

  // --- Search --------------------------------------------------------------
  const matches = $derived(
    searchOpen && searchQuery.trim().length > 0
      ? findMatches(lines, searchQuery, (l) => l.content)
      : ([] as LineMatch[]),
  );
  const matchesByLine = $derived.by(() => {
    const map = new Map<number, Range[]>();
    for (const m of matches) {
      const list = map.get(m.lineIndex);
      if (list) list.push({ start: m.start, end: m.end });
      else map.set(m.lineIndex, [{ start: m.start, end: m.end }]);
    }
    return map;
  });
  const activeMatch = $derived(matches[searchIndex] ?? null);

  function jumpToRow(rowIndex: number) {
    const target = Math.max(0, rowIndex * ROW_HEIGHT - bodyHeight / 3);
    if (viewMode === "split") splitScroll = target;
    else unifiedScroll = target;
  }

  function stepSearch(delta: 1 | -1) {
    if (matches.length === 0) return;
    searchIndex = stepMatch(searchIndex, matches.length, delta);
    const m = matches[searchIndex];
    if (m) {
      const row = viewMode === "split" ? (splitModel.lineToRow[m.lineIndex] ?? 0) : m.lineIndex;
      jumpToRow(row);
    }
  }

  $effect(() => {
    if (matches.length === 0) {
      searchIndex = 0;
      return;
    }
    const currentScroll = viewMode === "split" ? splitScroll : unifiedScroll;
    const approxLine = Math.floor(currentScroll / Math.max(1, ROW_HEIGHT));
    searchIndex = firstMatchFrom(matches, approxLine);
  });

  function rowSpans(line: AnnotatedDiffLine | undefined, index: number): DiffSpan[] {
    if (!line) return [];
    const text = renderedText(line);
    const hits = matchesByLine.get(index);
    const ranges = hits ? shiftMatches(hits, markerOffset(line), text.length) : [];
    return spansFor(line, text, languageForLine(index), syntaxActive, ranges);
  }

  // --- Minimap -------------------------------------------------------------
  const ticks = $derived(buildTicks(tones));
  const marks = $derived(
    fileMarks(
      outline.files.map((f) =>
        viewMode === "split" ? (splitModel.lineToRow[f.line] ?? f.line) : f.line,
      ),
      renderedRowCount,
    ),
  );
  const activeScroll = $derived(viewMode === "split" ? splitScroll : unifiedScroll);
  const band = $derived(viewportBand(activeScroll, bodyHeight, renderedRowCount, ROW_HEIGHT));

  function toneClass(tone: number): string {
    if (tone === TONE_ADD) return "bg-ok/80";
    if (tone === TONE_DEL) return "bg-danger/80";
    if (tone === TONE_MOD) return "bg-accent/80";
    if (tone === TONE_FILE) return "bg-textPrimary/50";
    return "";
  }

  function onMinimapPointer(event: PointerEvent) {
    const el = event.currentTarget as HTMLElement;
    const rect = el.getBoundingClientRect();
    const ratio = ratioFromPointer(event.clientY, rect.top, rect.height);
    const next = scrollForRatio(ratio, renderedRowCount, ROW_HEIGHT, bodyHeight);
    if (viewMode === "split") splitScroll = next;
    else unifiedScroll = next;
  }

  // --- O(1) pre-indexed review comments ------------------------------------
  const comments = $derived(source.comments ?? []);
  const commentCountsByLine = $derived(countReviewCommentsByLine(comments));
  const commentsByLine = $derived(indexReviewCommentsByLine(comments));
  const commentCountsByFile = $derived(countReviewCommentsByFile(comments));

  let draftAnchor = $state<{
    filePath: string;
    lineNumber: number;
    side: ReviewCommentSide;
    snippet: string;
    lineIndex: number;
  } | null>(null);
  let draftNote = $state("");

  function lineAnchorInfo(index: number): {
    filePath: string;
    lineNumber: number;
    side: ReviewCommentSide;
    snippet: string;
  } | null {
    const line = lines[index];
    if (!line || line.type === "hdr" || line.type === "meta" || line.type === "binary") return null;
    const filePath = languagePathForLine(outline, index, activeFilePath) ?? activeFilePath ?? "";
    if (!filePath) return null;
    const side: ReviewCommentSide = line.type === "del" ? "old" : line.type === "add" ? "new" : "ctx";
    const lineNumber = side === "old" ? (line.oldNo ?? line.newNo ?? 0) : (line.newNo ?? line.oldNo ?? 0);
    if (lineNumber <= 0) return null;
    return { filePath, lineNumber, side, snippet: line.content };
  }

  function lineCommentCount(index: number): number {
    if (comments.length === 0) return 0;
    const info = lineAnchorInfo(index);
    if (!info) return 0;
    return commentCountsByLine.get(commentLineKey(info.filePath, info.side, info.lineNumber)) ?? 0;
  }

  function lineCommentsFor(index: number): ReviewComment[] {
    if (comments.length === 0) return [];
    const info = lineAnchorInfo(index);
    if (!info) return [];
    return commentsByLine.get(commentLineKey(info.filePath, info.side, info.lineNumber)) ?? [];
  }

  function openCommentForLine(index: number) {
    if (!source.onAddComment) return;
    const info = lineAnchorInfo(index);
    if (!info) return;
    draftAnchor = { ...info, lineIndex: index };
    draftNote = "";
  }

  function submitDraftComment() {
    if (!draftAnchor || !source.onAddComment || !draftNote.trim()) return;
    source.onAddComment({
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

  // --- File rail filtering -------------------------------------------------
  const hasExternalRail = $derived(showFileRail && (source.files?.length ?? 0) > 0);
  const filteredFiles = $derived.by(() => {
    const list = source.files ?? [];
    const q = fileFilter.trim().toLowerCase();
    if (!q) return list;
    return list.filter(
      (f) =>
        f.path.toLowerCase().includes(q) ||
        (f.oldPath?.toLowerCase().includes(q) ?? false),
    );
  });

  function formatByteCount(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  function statusTone(status: DiffSourceFile["status"]): string {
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

  // Reset scroll when switching selected file.
  $effect(() => {
    void source.selectedFilePath;
    unifiedScroll = 0;
    splitScroll = 0;
    draftAnchor = null;
  });
</script>

<div class="flex flex-col rounded-lg border border-border bg-background overflow-hidden {heightClass}" data-testid="diff-surface">
  <!-- Banners: redaction & truncation -->
  {#if source.redacted || source.truncated || cutByRenderer}
    <div
      class="flex shrink-0 flex-wrap items-center gap-2 border-b border-warn/35 bg-warn/10 px-2.5 py-1.5 text-micro text-text"
      data-testid="diff-surface-banner"
      role="status"
    >
      <AlertTriangle size={12} class="shrink-0 text-warn" />
      {#if source.redacted}
        <span>Potential secrets/env values were redacted before rendering this diff.</span>
      {/if}
      {#if source.truncated}
        <span>
          {#if source.truncationReason}
            This diff {source.truncationReason}.
          {:else if source.totalBytes && source.totalBytes > 0}
            Diff preview truncated (total size {formatByteCount(source.totalBytes)}).
          {:else}
            Diff output exceeded the inline preview cap and was truncated.
          {/if}
        </span>
      {:else if cutByRenderer}
        <span>
          Diff exceeds {MAX_RENDER_LINES.toLocaleString()} lines — showing the first {MAX_RENDER_LINES.toLocaleString()}.
        </span>
      {/if}
    </div>
  {/if}

  <!-- Toolbar -->
  <div class="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-border bg-surface/60 px-2.5 py-1.5 text-micro">
    <div class="flex min-w-0 items-center gap-1.5">
      {#if activeFilePath}
        <LanguageLogo filePath={activeFilePath} size={13} class="shrink-0" />
      {:else}
        <FileDiff size={13} class="shrink-0 text-textMuted" />
      {/if}
      <span class="truncate font-mono text-textPrimary" title={headingTitle}>{headingTitle}</span>
      {#if churn}
        <span class="shrink-0 font-mono text-textMuted tabular-nums">{churn}</span>
      {/if}
    </div>

    <div class="flex items-center gap-1.5">
      {#if searchOpen}
        <div class="flex items-center gap-1">
          <FindField
            bind:value={searchQuery}
            placeholder="Find in diff…"
            status={matchLabel(searchIndex, matches.length, searchQuery.trim().length > 0)}
            onNext={() => stepSearch(1)}
            onPrev={() => stepSearch(-1)}
            onClose={() => {
              searchOpen = false;
              searchQuery = "";
            }}
          />
        </div>
      {:else}
        <button
          type="button"
          class="gp-btn text-textMuted"
          data-size="sm"
          aria-label="Find in diff"
          title="Find in diff"
          onclick={() => (searchOpen = true)}
        >
          <Search size={12} />
        </button>
      {/if}

      <button
        type="button"
        onclick={() => (syntaxOn = !syntaxOn)}
        aria-pressed={syntaxActive}
        disabled={!syntaxAvailable}
        title={syntaxAvailable ? "Toggle syntax coloring" : `Syntax coloring is off above ${SYNTAX_MAX_LINES.toLocaleString()} lines`}
        class="gp-btn {syntaxActive ? `${PRESSED} font-semibold` : 'text-textMuted'}"
        data-size="sm"
        aria-label="Toggle syntax coloring"
      >
        <Palette size={12} />
        <span class="hidden sm:inline">Syntax</span>
      </button>

      <button
        type="button"
        onclick={() => (wordWrap = !wordWrap)}
        aria-pressed={wordWrap}
        title="Wrap long lines (virtualized)"
        class="gp-btn {wordWrap ? `${PRESSED} font-semibold` : 'text-textMuted'}"
        data-size="sm"
        aria-label="Toggle word wrap"
        data-testid="diff-surface-wrap-btn"
      >
        <WrapText size={12} />
        <span class="hidden sm:inline">Wrap</span>
      </button>

      <div class="gp-segmented" role="group" aria-label="Diff layout">
        <button
          type="button"
          onclick={() => (viewMode = "unified")}
          aria-pressed={viewMode === "unified"}
          data-active={viewMode === "unified" ? "true" : "false"}
          class="gp-seg-btn"
          data-testid="diff-surface-unified-btn"
        >
          Unified
        </button>
        <button
          type="button"
          onclick={() => (viewMode = "split")}
          aria-pressed={viewMode === "split"}
          data-active={viewMode === "split" ? "true" : "false"}
          class="gp-seg-btn"
          data-testid="diff-surface-split-btn"
        >
          Split
        </button>
      </div>
    </div>
  </div>

  <!-- Body: optional file rail + virtualized diff pane + minimap -->
  <div class="flex min-h-0 flex-1 overflow-hidden">
    {#if hasExternalRail}
      <aside class="flex w-56 shrink-0 flex-col border-r border-border bg-surface/40 min-h-0" data-testid="diff-surface-file-rail">
        <div class="flex items-center gap-1.5 border-b border-border/60 px-2 py-1.5">
          <Filter size={11} class="shrink-0 text-textMuted" />
          <input
            bind:value={fileFilter}
            type="text"
            placeholder="Filter files…"
            aria-label="Filter changed files"
            class="min-w-0 flex-1 bg-transparent text-micro text-text outline-none placeholder:text-textMuted"
          />
        </div>
        <div class="flex-1 min-h-0 overflow-y-auto p-1 space-y-0.5">
          {#each filteredFiles as file (file.path)}
            {@const isActive = source.selectedFilePath === file.path}
            {@const fileNotes = commentCountsByFile.get(file.path) ?? 0}
            <button
              type="button"
              class="w-full flex items-center justify-between gap-1.5 rounded px-2 py-1 text-left font-mono text-micro transition-colors {isActive
                ? 'bg-accent/15 text-accent font-medium'
                : 'text-text hover:bg-surfaceHover/60'}"
              data-testid="diff-surface-file-item"
              data-active={isActive ? "true" : "false"}
              onclick={() => source.onSelectFile?.(file)}
              title={file.oldPath && file.status === "renamed" ? `${file.oldPath} → ${file.path}` : file.path}
            >
              <span class="min-w-0 flex-1 truncate">{file.path}</span>
              <span class="flex shrink-0 items-center gap-1">
                {#if fileNotes > 0}
                  <span class="gp-chip" data-tone="accent" data-testid="diff-file-comment-count">{fileNotes}</span>
                {/if}
                {#if file.status !== "modified"}
                  <span class="gp-chip" data-tone={statusTone(file.status)}>{file.status[0]?.toUpperCase()}</span>
                {/if}
                {#if file.additions !== undefined || file.deletions !== undefined}
                  <span class="text-ok">+{file.additions ?? 0}</span>
                  <span class="text-danger">−{file.deletions ?? 0}</span>
                {/if}
              </span>
            </button>
          {/each}
          {#if source.hasMoreFiles && source.onLoadMoreFiles}
            <button
              type="button"
              class="gp-btn w-full justify-center mt-1"
              data-size="sm"
              disabled={source.loadingMoreFiles}
              data-testid="diff-surface-load-more-files"
              onclick={() => source.onLoadMoreFiles?.()}
            >
              {source.loadingMoreFiles ? "Loading more files…" : "Load more files"}
            </button>
          {/if}
        </div>
      </aside>
    {/if}

    <div class="relative flex min-h-0 min-w-0 flex-1 overflow-hidden" bind:clientHeight={bodyHeight}>
      {#if source.loading}
        <div class="flex-1 p-3">
          <Skeleton variant="text" count={6} />
        </div>
      {:else if source.error}
        <div class="flex-1 p-3">
          <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
            <span>{source.error}</span>
            {#if source.onRetry}
              <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => source.onRetry?.()}>
                Try again
              </button>
            {/if}
          </div>
        </div>
      {:else if lines.length === 0}
        <div class="flex flex-1 items-center justify-center gap-2 p-4 text-meta text-textMuted">
          <FileDiff size={14} />
          <span>{source.emptyMessage ?? "No textual changes in this diff."}</span>
        </div>
      {:else if viewMode === "unified"}
        <VirtualList
          items={lines}
          rowHeight={ROW_HEIGHT}
          virtualize={true}
          variableHeight={wordWrap || comments.length > 0}
          overscan={OVERSCAN}
          contentWidth={!wordWrap}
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
          virtualize={true}
          variableHeight={wordWrap}
          overscan={OVERSCAN}
          contentWidth={!wordWrap}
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

      <!-- Minimap -->
      {#if ticks.length > 0 && !source.loading && !source.error && lines.length > 0}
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
  </div>

  <!-- Inline comment composer drawer -->
  {#if draftAnchor}
    <div
      class="shrink-0 border-t border-accent/35 bg-surface p-2.5 font-sans space-y-1.5"
      data-testid="diff-comment-composer"
    >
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
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-variant="primary"
          disabled={!draftNote.trim()}
          onclick={submitDraftComment}
        >
          Add comment
        </button>
      </div>
    </div>
  {/if}
</div>

{#snippet code(line: AnnotatedDiffLine, index: number)}
  <span class="min-w-0 {wordWrap ? 'whitespace-pre-wrap wrap-break-word' : 'whitespace-pre'}"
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
  {@const rowComments =
    line.type === "add" || line.type === "del" || line.type === "ctx"
      ? lineCommentsFor(index)
      : []}
  {@const rowCommentCount = lineCommentCount(index)}
  <div class="w-full">
    <div
      class="group/diffrow flex w-full {wordWrap ? 'items-start' : 'items-center'} {tint}"
      style={wordWrap ? `min-height: ${ROW_HEIGHT}px` : `height: ${ROW_HEIGHT}px`}
    >
      <span class="sticky left-0 flex shrink-0 self-stretch bg-background" style="z-index: {LAYERS.STICKY}">
        <span class="flex select-none items-center gap-1 self-stretch px-2 {tint}">
          {#if source.onAddComment && (line.type === "add" || line.type === "del" || line.type === "ctx")}
            <button
              type="button"
              onclick={(e) => {
                e.stopPropagation();
                openCommentForLine(index);
              }}
              class="flex h-3.5 min-w-3.5 shrink-0 items-center justify-center rounded px-0.5 text-micro {rowCommentCount > 0
                ? 'bg-accent/20 text-accent opacity-100'
                : 'opacity-0 group-hover/diffrow:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15'}"
              data-testid="diff-line-comment-btn"
              aria-label="Add review comment on line"
              title={rowCommentCount > 0 ? `${rowCommentCount} anchored comment(s)` : "Add review comment"}
            >
              {#if rowCommentCount > 0}
                <span class="font-mono text-micro leading-none">{rowCommentCount}</span>
              {:else}
                <MessageSquarePlus size={10} />
              {/if}
            </button>
          {/if}
          <span class="shrink-0 text-right text-micro tabular-nums text-faint" style="width: {gutterDigits}ch">
            {line.oldNo ?? ""}
          </span>
          <span class="shrink-0 text-right text-micro tabular-nums text-faint" style="width: {gutterDigits}ch">
            {line.newNo ?? ""}
          </span>
          <span
            class="w-2 shrink-0 text-center font-semibold {line.type === 'add'
              ? 'text-ok'
              : line.type === 'del'
                ? 'text-danger'
                : 'text-transparent'}"
          >
            {line.type === "add" ? "+" : line.type === "del" ? "-" : " "}
          </span>
        </span>
      </span>

      {#if line.type === "meta" && line.content.startsWith("diff --git ")}
        {@const section = sectionAt(outline, index)}
        <span class="flex min-w-0 flex-1 items-center gap-2 pr-3 font-sans text-meta">
          {#if section?.path}
            <LanguageLogo filePath={section.path} size={12} class="shrink-0" />
            <span class="truncate font-semibold text-textPrimary">{section.path}</span>
            {#if section.oldPath}
              <span class="shrink-0 text-micro text-textMuted">← {section.oldPath}</span>
            {/if}
            <span class="ml-auto font-mono text-micro tabular-nums text-textMuted">
              {churnSummary(section.additions, section.deletions)}
            </span>
          {:else}
            <span class="truncate font-mono text-textMuted">{line.content}</span>
          {/if}
        </span>
      {:else if line.type === "hdr"}
        <span class="min-w-0 pr-3 text-meta text-textMuted whitespace-pre">{line.content}</span>
      {:else if line.type === "meta"}
        <span class="min-w-0 pr-3 text-micro italic text-faint whitespace-pre">{line.content}</span>
      {:else if line.type === "binary"}
        <span class="flex min-w-0 items-center gap-2 pr-3 text-meta text-warn">
          <span class="shrink-0 rounded-sm bg-warn/20 px-1 font-sans">Binary</span>
          <span class="whitespace-pre">{line.content}</span>
        </span>
      {:else}
        <span class="min-w-0 pr-3 {line.type === 'ctx' ? 'text-textPrimary/80' : 'text-textPrimary'}">
          {@render code(line, index)}
        </span>
      {/if}
    </div>

    {#each rowComments as c (c.id)}
      <div
        class="mx-4 my-1 flex items-start justify-between gap-2 rounded border border-accent/35 bg-accent/10 px-2.5 py-1.5 font-sans text-micro text-textPrimary"
        data-testid="diff-inline-comment"
      >
        <div class="min-w-0 flex-1">
          <span class="font-mono text-accent">
            {c.filePath}:{c.startLine}{c.endLine > c.startLine ? `-${c.endLine}` : ""}
          </span>
          <p class="mt-0.5 whitespace-pre-wrap break-words">{c.note}</p>
        </div>
        {#if source.onRemoveComment}
          <button
            type="button"
            class="gp-icon-btn text-textMuted hover:text-danger shrink-0"
            data-size="sm"
            aria-label="Remove review comment"
            onclick={() => source.onRemoveComment?.(c.id)}
          >
            <Trash2 size={11} />
          </button>
        {/if}
      </div>
    {/each}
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
  {@const rowCommentCount = index >= 0 ? lineCommentCount(index) : 0}
  <div class="group/diffrow flex min-w-0 flex-1 {wordWrap ? 'items-start' : 'items-center'} {tint}">
    <span class="flex shrink-0 select-none items-center gap-1 self-stretch bg-surfaceHover/30 px-2">
      {#if source.onAddComment && line && (line.type === "add" || line.type === "del" || line.type === "ctx") && index >= 0}
        <button
          type="button"
          onclick={(e) => {
            e.stopPropagation();
            openCommentForLine(index);
          }}
          class="flex h-3.5 min-w-3.5 shrink-0 items-center justify-center rounded px-0.5 text-micro {rowCommentCount > 0
            ? 'bg-accent/20 text-accent opacity-100'
            : 'opacity-0 group-hover/diffrow:opacity-100 focus:opacity-100 text-accent hover:bg-accent/15'}"
          data-testid="diff-line-comment-btn"
          aria-label="Add review comment on line"
        >
          {#if rowCommentCount > 0}
            <span class="font-mono text-micro leading-none">{rowCommentCount}</span>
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
      >
        {line?.type === "add" ? "+" : line?.type === "del" ? "-" : " "}
      </span>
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
      class="flex w-full items-center gap-2 bg-surfaceHover/70 px-3 {wordWrap ? 'items-start' : ''}"
      style={wordWrap ? `min-height: ${ROW_HEIGHT}px` : `height: ${ROW_HEIGHT}px`}
    >
      {#if row.line.type === "meta" && row.line.content.startsWith("diff --git ")}
        {@const section = sectionAt(outline, row.index)}
        {#if section?.path}
          <LanguageLogo filePath={section.path} size={12} class="shrink-0" />
          <span class="truncate font-sans text-meta font-semibold text-textPrimary">{section.path}</span>
          <span class="ml-auto font-mono text-micro tabular-nums text-textMuted">
            {churnSummary(section.additions, section.deletions)}
          </span>
        {:else}
          <span class="truncate text-meta text-textMuted">{row.line.content}</span>
        {/if}
      {:else if row.line.type === "binary"}
        <span class="shrink-0 rounded-sm bg-warn/20 px-1 font-sans text-micro">Binary</span>
        <span class="truncate text-meta text-warn">{row.line.content}</span>
      {:else}
        <span class="truncate text-meta text-textMuted">{row.line.content}</span>
      {/if}
    </div>
  {:else}
    <div class="flex w-full" style={wordWrap ? `min-height: ${ROW_HEIGHT}px` : `height: ${ROW_HEIGHT}px`}>
      {@render splitSide(row.left, row.leftIndex, "old")}
      {@render splitSide(row.right, row.rightIndex, "new")}
    </div>
  {/if}
{/snippet}
