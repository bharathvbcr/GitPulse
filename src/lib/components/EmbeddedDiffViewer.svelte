<script lang="ts" module>
  import {
    createParseCache,
    type AnnotatedDiffLine,
  } from "../diff/wordDiff";
  import {
    composeLineSpans,
    highlightDocument,
    shiftMatches,
    usesBackendHighlight,
    type DiffSpan,
    type Range,
  } from "../diff/highlight";
  import type { SupportedLanguage, SyntaxToken } from "../files/syntaxHighlight";
  import { get } from "svelte/store";
  import { interfaceStore } from "../stores/interfaceStore";
  import { resolveRowHeight } from "../ui/density";
  import { effectiveCssScale } from "../ui/uiScale";
  import {
    CONTEXT_EXPAND_STEP,
    expandDiffLinesWithContext,
    type HunkExpansionMeta,
  } from "../diff/contextExpand";

  const parseCache = createParseCache();
  const spanCache = new WeakMap<
    AnnotatedDiffLine,
    { sig: string; spans: DiffSpan[] }
  >();

  function spansFor(
    line: AnnotatedDiffLine,
    text: string,
    language: SupportedLanguage,
    syntax: boolean,
    matches: Range[],
    documentTokens?: readonly SyntaxToken[],
    docGen = 0,
  ): DiffSpan[] {
    const sig = `${language}|${syntax ? 1 : 0}|${docGen}|${line.segments ? 1 : 0}|${matches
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
</script>

<script lang="ts">
  import { tick, untrack } from "svelte";
  import { Check, Copy, Palette, Search, TextWrap } from "@lucide/svelte";
  import VirtualList from "./VirtualList.svelte";
  import FindField from "./FindField.svelte";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import {
    annotateAround as annotateWordDiffAround,
    replacementBlock,
    type ReplacementBlock,
  } from "../diff/wordDiff";
  import {
    buildSplitRows,
    splitRowForLine,
    type SplitRow,
  } from "../diff/rowModel";
  import {
    buildOutline,
    languagePathForLine,
  } from "../diff/outline";
  import {
    findMatches,
    matchLabel,
    stepMatch,
    type LineMatch,
  } from "../text/lineSearch";
  import { detectLanguageFromPath, tokenClass } from "../files/syntaxHighlight";
  import { copyText } from "../desktop/clipboard";
  import { LAYERS } from "../ui/layers";
  import { scrollForRow } from "../diff/minimap";

  let {
    diffText,
    filePath = null,
    loadFileContent = null,
    readOnly = true,
    numbered = true,
    truncated = false,
    maxHeight = "min(520px, 60vh)",
  }: {
    diffText: string;
    filePath?: string | null;
    loadFileContent?: ((filePath: string) => Promise<string | null>) | null;
    readOnly?: boolean;
    numbered?: boolean;
    truncated?: boolean;
    maxHeight?: string;
  } = $props();

  const WRAP_MAX_LINES = 4_000;
  const OVERSCAN = 20;
  const MAX_RENDER_LINES = 300_000;
  const SYNTAX_MAX_LINES = 60_000;

  // Same sizing as DiffViewer: three-step density, scaled only under the
  // css-fallback UI scale so native webview zoom is not applied twice.
  let ROW_HEIGHT = $derived(
    resolveRowHeight("diff", $interfaceStore.density, $effectiveCssScale),
  );

  const diffDefaults = get(interfaceStore);
  let viewMode = $state<"unified" | "split">("unified");
  let wordWrap = $state(diffDefaults.diffWordWrap);
  let syntaxOn = $state(diffDefaults.diffSyntaxHighlight);
  let copiedPatch = $state(false);

  let searchOpen = $state(false);
  let searchQuery = $state("");
  let searchCase = $state(false);
  let searchRegex = $state(false);
  let searchIndex = $state(0);
  let searchInput = $state<HTMLInputElement>();

  let allLines = $derived(parseCache.parse(diffText));
  let cutByRenderer = $derived(allLines.length > MAX_RENDER_LINES);
  let baseLines = $derived(
    cutByRenderer ? allLines.slice(0, MAX_RENDER_LINES) : allLines,
  );

  let fileContextCache = $state<Map<string, readonly string[]>>(new Map());
  let expandedAbove = $state<Map<string, number>>(new Map());
  let expandedBelow = $state<Map<string, number>>(new Map());
  let expandingHunkKey = $state<string | null>(null);
  let expandError = $state<string | null>(null);

  $effect(() => {
    void allLines;
    untrack(() => {
      if (fileContextCache.size > 0) fileContextCache = new Map();
      if (expandedAbove.size > 0) expandedAbove = new Map();
      if (expandedBelow.size > 0) expandedBelow = new Map();
      expandingHunkKey = null;
      expandError = null;
    });
  });

  let expandedDiff = $derived(
    expandDiffLinesWithContext(
      baseLines,
      filePath,
      fileContextCache,
      expandedAbove,
      expandedBelow,
    ),
  );
  let lines = $derived(expandedDiff.lines);

  const outline = $derived(buildOutline(lines));
  const splitModel = $derived(buildSplitRows(lines));
  const splitRows = $derived(splitModel.rows);
  const renderedRowCount = $derived(
    viewMode === "split" ? splitRows.length : lines.length,
  );

  const gutterDigits = $derived.by(() => {
    if (!numbered) return 0;
    let max = 0;
    for (const line of lines) {
      if (line.oldNo && line.oldNo > max) max = line.oldNo;
      if (line.newNo && line.newNo > max) max = line.newNo;
    }
    return Math.max(3, String(max).length);
  });

  const syntaxAvailable = $derived(lines.length <= SYNTAX_MAX_LINES);
  const syntaxActive = $derived(syntaxOn && syntaxAvailable);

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

  /** The text a row actually shows, stripping the leading `+`/`-`/` ` marker. */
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

  // --- Rust backend syntax highlighting (Tree-sitter / syntect via highlightDocument) ---
  let backendTokensByLine = $state<Map<number, SyntaxToken[]>>(new Map());
  let backendTokenGen = $state(0);
  let highlightGuard: AsyncGuard | null = null;

  $effect(() => {
    const active = syntaxActive;
    const currentLines = lines;
    const resolvedPath = filePath ?? outline.files[0]?.path ?? "";
    const lang = detectLanguageFromPath(resolvedPath);

    highlightGuard?.cancel();
    highlightGuard = null;

    if (!active || !usesBackendHighlight(lang) || currentLines.length === 0) {
      untrack(() => {
        if (backendTokensByLine.size > 0) {
          backendTokensByLine = new Map();
          backendTokenGen += 1;
        }
      });
      return;
    }

    // Collect new-side (add + ctx) and old-side (del + ctx) lines for accurate
    // document-level Tree-sitter/syntect highlighting.
    const newIndices: number[] = [];
    const newTexts: string[] = [];
    const delIndices: number[] = [];
    const delTexts: string[] = [];
    for (let i = 0; i < currentLines.length; i += 1) {
      const l = currentLines[i]!;
      if (l.type === "add" || l.type === "ctx") {
        newIndices.push(i);
        newTexts.push(renderedText(l));
      } else if (l.type === "del") {
        delIndices.push(i);
        delTexts.push(renderedText(l));
      }
    }

    const guard = createAsyncGuard();
    highlightGuard = guard;

    void (async () => {
      const [newDoc, delDoc] = await Promise.all([
        newTexts.length > 0 ? highlightDocument(lang, newTexts.join("\n")) : Promise.resolve(null),
        delTexts.length > 0 ? highlightDocument(lang, delTexts.join("\n")) : Promise.resolve(null),
      ]);
      if (!guard.isLive()) return;
      const next = new Map<number, SyntaxToken[]>();
      if (newDoc) {
        for (let k = 0; k < newIndices.length && k < newDoc.length; k += 1) {
          next.set(newIndices[k]!, newDoc[k]!);
        }
      }
      if (delDoc) {
        for (let k = 0; k < delIndices.length && k < delDoc.length; k += 1) {
          next.set(delIndices[k]!, delDoc[k]!);
        }
      }
      backendTokensByLine = next;
      untrack(() => (backendTokenGen += 1));
    })();

    return () => {
      guard.cancel();
    };
  });

  // --- lazy intra-line word diff -------------------------------------------
  let lastBoundsBlock: ({ source: readonly AnnotatedDiffLine[] } & ReplacementBlock) | null = null;
  function annotateAround(index: number): void {
    const cached =
      lastBoundsBlock &&
      lastBoundsBlock.source === lines &&
      index >= lastBoundsBlock.start &&
      index < lastBoundsBlock.end;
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

  function rowSpans(line: AnnotatedDiffLine | undefined, index: number): DiffSpan[] {
    if (!line) return [];
    const text = renderedText(line);
    const hits = matchesByLine.get(index);
    const ranges = hits ? shiftMatches(hits, markerOffset(line), text.length) : [];
    const docTokens = backendTokensByLine.get(index);
    return spansFor(
      line,
      text,
      languageForLine(index),
      syntaxActive,
      ranges,
      docTokens,
      backendTokenGen,
    );
  }

  // --- search --------------------------------------------------------------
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

  let unifiedScroll = $state(0);
  let splitScroll = $state(0);
  const viewportEstimate = 320;

  function setScroll(next: number): void {
    if (viewMode === "split") splitScroll = next;
    else unifiedScroll = next;
  }

  function scrollToLine(lineIndex: number): void {
    const row =
      viewMode === "split" ? splitRowForLine(splitModel, lineIndex) : lineIndex;
    setScroll(scrollForRow(row, renderedRowCount, ROW_HEIGHT, viewportEstimate));
  }

  function stepSearch(delta: 1 | -1): void {
    if (search.matches.length === 0) return;
    const next = stepMatch(searchIndex, search.matches.length, delta);
    searchIndex = next;
    const match = search.matches[next];
    if (match) scrollToLine(match.lineIndex);
  }

  function openSearch(): void {
    searchOpen = true;
    void tick().then(() => {
      searchInput?.focus();
      searchInput?.select();
    });
  }

  function closeSearch(): void {
    searchOpen = false;
    searchQuery = "";
    searchIndex = 0;
  }

  // --- context expansion ---------------------------------------------------
  let canExpandContext = $derived(
    Boolean(loadFileContent && numbered && !truncated && !cutByRenderer),
  );

  async function expandHunkContext(
    meta: HunkExpansionMeta,
    direction: "above" | "below",
  ): Promise<void> {
    if (!canExpandContext || !loadFileContent || !meta.filePath || expandingHunkKey === meta.key) return;
    expandingHunkKey = meta.key;
    expandError = null;
    try {
      if (!fileContextCache.has(meta.filePath)) {
        const raw = await loadFileContent(meta.filePath);
        if (raw === null) {
          expandError = `Context unavailable for ${meta.filePath}`;
          return;
        }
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
    } catch (err) {
      expandError = err instanceof Error ? err.message : String(err);
    } finally {
      if (expandingHunkKey === meta.key) expandingHunkKey = null;
    }
  }

  const wrapAvailable = $derived(renderedRowCount <= WRAP_MAX_LINES);
  const wrapping = $derived(wordWrap && wrapAvailable);

  const PRESSED = "border-accent bg-accent/10 text-accent";

  async function handleCopy(): Promise<void> {
    if (!diffText) return;
    try {
      await copyText(diffText);
      copiedPatch = true;
      setTimeout(() => (copiedPatch = false), 1500);
    } catch {
      /* clipboard unavailable */
    }
  }

  /** Fixed scroll viewport height when virtualizing, capped by `maxHeight`. */
  let listHeightStyle = $derived.by(() => {
    const natural = Math.max(ROW_HEIGHT * 3, renderedRowCount * ROW_HEIGHT + 4);
    return `height: min(${natural}px, ${maxHeight})`;
  });
</script>

<div
  class="embedded-diff flex flex-col overflow-hidden rounded border border-edge bg-background text-meta"
  data-testid="embedded-diff-viewer"
  data-readonly={readOnly ? "true" : "false"}
>
  <div class="flex flex-wrap items-center gap-1.5 bg-surface px-2 py-1 font-sans">
    <div class="gp-segmented" role="group" aria-label="Diff layout">
      <button
        type="button"
        class="gp-seg-btn"
        data-active={viewMode === "unified"}
        data-testid="embedded-diff-unified"
        onclick={() => (viewMode = "unified")}
      >
        Unified
      </button>
      <button
        type="button"
        class="gp-seg-btn"
        data-active={viewMode === "split"}
        data-testid="embedded-diff-split"
        onclick={() => (viewMode = "split")}
      >
        Split
      </button>
    </div>

    <button
      type="button"
      class="gp-btn px-1.5! text-micro {wordWrap && wrapAvailable ? PRESSED : ''}"
      data-size="sm"
      data-variant="ghost"
      disabled={!wrapAvailable}
      title={wrapAvailable ? "Toggle word wrap" : "Word wrap disabled for very large diffs"}
      aria-label="Toggle word wrap"
      aria-pressed={wrapping}
      onclick={() => (wordWrap = !wordWrap)}
    >
      <TextWrap size={11} aria-hidden="true" />
    </button>

    <button
      type="button"
      class="gp-btn px-1.5! text-micro {syntaxActive ? PRESSED : ''}"
      data-size="sm"
      data-variant="ghost"
      disabled={!syntaxAvailable}
      title="Toggle syntax highlighting"
      aria-label="Toggle syntax highlighting"
      aria-pressed={syntaxActive}
      onclick={() => (syntaxOn = !syntaxOn)}
    >
      <Palette size={11} aria-hidden="true" />
    </button>

    <button
      type="button"
      class="gp-btn px-1.5! text-micro {searchOpen ? PRESSED : ''}"
      data-size="sm"
      data-variant="ghost"
      title="Find in diff"
      aria-label="Find in diff"
      aria-pressed={searchOpen}
      data-testid="embedded-diff-search-toggle"
      onclick={() => (searchOpen ? closeSearch() : openSearch())}
    >
      <Search size={11} aria-hidden="true" />
    </button>

    <button
      type="button"
      class="gp-btn ml-auto px-1.5! text-micro"
      data-size="sm"
      data-variant="ghost"
      title="Copy patch"
      aria-label={copiedPatch ? "Copied patch" : "Copy patch"}
      onclick={() => void handleCopy()}
    >
      {#if copiedPatch}
        <Check size={11} class="text-ok" aria-hidden="true" />
      {:else}
        <Copy size={11} aria-hidden="true" />
      {/if}
    </button>
  </div>

  {#if searchOpen}
    <div class="bg-surface/80 px-2 py-1">
      <!-- Mounted only while open: the toolbar's Search button opens it, so
           the closed pill and its shortcut label are never shown here. -->
      <FindField
        bind:open={searchOpen}
        bind:query={searchQuery}
        bind:caseSensitive={searchCase}
        bind:regex={searchRegex}
        bind:input={searchInput}
        label="Find in this diff"
        placeholder="Find in diff…"
        shortcut=""
        status={matchLabel(search, searchIndex)}
        invalid={search.invalid}
        hasMatches={search.matches.length > 0}
        onstep={stepSearch}
        onclose={closeSearch}
      />
    </div>
  {/if}

  {#if expandError}
    <div class="bg-warn/10 px-2.5 py-1 font-sans text-micro text-warn" role="status">
      {expandError}
    </div>
  {/if}

  {#if lines.length === 0}
    <p class="px-3 py-2 text-meta text-textMuted">No textual changes.</p>
  {:else}
    <div class="relative flex min-h-0 flex-col" style={listHeightStyle}>
      {#if viewMode === "unified"}
        <VirtualList
          items={lines}
          rowHeight={ROW_HEIGHT}
          virtualize={!wrapping}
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
          virtualize={!wrapping}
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
    </div>
  {/if}
</div>

{#snippet code(line: AnnotatedDiffLine, index: number)}
  <span class="gp-diff-text min-w-0 select-text {wrapping ? 'whitespace-pre-wrap wrap-break-word' : 'whitespace-pre'}"
    >{#each rowSpans(line, index) as span}<span
        class="{syntaxActive ? tokenClass(span.token) : ''} {span.changed
          ? line.type === 'del'
            ? 'rounded-sm bg-danger/35 font-semibold'
            : 'rounded-sm bg-ok/35 font-semibold'
          : ''} {span.match
          ? activeMatch?.lineIndex === index
            ? 'rounded-sm bg-warn text-onWarn'
            : 'rounded-sm bg-warn/30'
          : ''}"
        >{span.text}</span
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
    class="flex w-full {wrapping ? 'items-start' : 'items-center'} {tint}"
    style={wrapping ? `min-height: ${ROW_HEIGHT}px` : `height: ${ROW_HEIGHT}px`}
  >
    <span class="sticky left-0 flex shrink-0 self-stretch bg-background" style="z-index: {LAYERS.STICKY}">
      <span class="flex select-none items-center gap-1 self-stretch px-2 {tint}">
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
        {#if canExpandContext && hunkMeta}
          {#if hunkMeta.canExpandAbove > 0}
            <button
              type="button"
              onclick={() => void expandHunkContext(hunkMeta, "above")}
              disabled={expandingHunkKey === hunkMeta.key}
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
              onclick={() => void expandHunkContext(hunkMeta, "below")}
              disabled={expandingHunkKey === hunkMeta.key}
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
        class="min-w-0 pr-3 {line.type === 'add' || line.type === 'del'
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
  {@const tint =
    !line
      ? "bg-surfaceHover/25"
      : line.type === "add"
        ? "bg-ok/15"
        : line.type === "del"
          ? "bg-danger/15"
          : ""}
  <div class="flex min-w-0 flex-1 {wrapping ? 'items-start' : 'items-center'} {tint}">
    <span class="flex shrink-0 select-none items-center gap-1 self-stretch bg-surfaceHover/30 px-2">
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
        class="min-w-0 flex-1 pr-2 {line.type === 'add' || line.type === 'del'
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
      {#if row.line.type === "hdr" && row.line.content.startsWith("@@")}
        {@const hunkMeta = expandedDiff.hunkMetaByHeaderLine.get(row.line)}
        <span class="truncate text-meta text-textMuted">{row.line.content}</span>
        {#if canExpandContext && hunkMeta}
          {#if hunkMeta.canExpandAbove > 0}
            <button
              type="button"
              onclick={() => void expandHunkContext(hunkMeta, "above")}
              disabled={expandingHunkKey === hunkMeta.key}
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
              onclick={() => void expandHunkContext(hunkMeta, "below")}
              disabled={expandingHunkKey === hunkMeta.key}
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
