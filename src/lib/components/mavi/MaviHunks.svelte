<script lang="ts">
  /**
   * Renders a list of Mavi hunks using Waylode's shared diff helpers:
   * - Language detection & syntax tokenization (`detectLanguageFromPath`, `tokenClass`)
   * - Adjacent del/add word-diff pairing (`computeWordDiff`) composed via `composeLineSpans`
   * - Unified and side-by-side split views (`buildSplitRows`)
   * - Interactive expansion of hidden lines beyond `maxLines`
   * - Per-hunk context expansion (`expandDiffLinesWithContext`) when a file loader is supplied
   *
   * Signs are always printed so the diff never relies on colour alone.
   */
  import { untrack } from "svelte";
  import { ArrowUpFromLine, ArrowDownFromLine, LoaderCircle } from "@lucide/svelte";
  import type { MaviHunk } from "../../mavi/types";
  import { detectLanguageFromPath, tokenClass } from "../../files/syntaxHighlight";
  import { buildSplitRows, type SplitRow } from "../../diff/rowModel";
  import type { AnnotatedDiffLine } from "../../diff/wordDiff";
  import {
    CONTEXT_EXPAND_STEP,
    expandDiffLinesWithContext,
    type HunkExpansionMeta,
  } from "../DiffViewer.svelte";
  import {
    annotateMaviLines,
    composeMaviLineSpans,
    hunksToAnnotatedLines,
    lineBodyText,
    windowSplitRows,
    windowUnifiedLines,
  } from "../../mavi/hunksModel";

  const EXPAND_BATCH = 400;

  let {
    hunks,
    numbered = true,
    maxLines = 600,
    filePath = null,
    loadFileLines = undefined,
  }: {
    hunks: readonly MaviHunk[];
    numbered?: boolean;
    maxLines?: number;
    filePath?: string | null;
    loadFileLines?: ((path: string) => Promise<readonly string[] | null>) | undefined;
  } = $props();

  let viewMode = $state<"unified" | "split">("unified");
  let extraLines = $state(0);
  let showAll = $state(false);
  let fileLinesByPath = $state<Map<string, readonly string[]>>(new Map());
  let expandedAbove = $state<Map<string, number>>(new Map());
  let expandedBelow = $state<Map<string, number>>(new Map());
  let expandingHunkKey = $state<string | null>(null);
  let contextError = $state<string | null>(null);

  $effect(() => {
    void hunks;
    void filePath;
    untrack(() => {
      extraLines = 0;
      showAll = false;
      if (fileLinesByPath.size > 0) fileLinesByPath = new Map();
      if (expandedAbove.size > 0) expandedAbove = new Map();
      if (expandedBelow.size > 0) expandedBelow = new Map();
      expandingHunkKey = null;
      contextError = null;
    });
  });

  let language = $derived(detectLanguageFromPath(filePath ?? ""));
  let baseLines = $derived(hunksToAnnotatedLines(hunks, numbered));
  let canExpandContext = $derived(Boolean(numbered && filePath && loadFileLines));

  let expanded = $derived.by(() => {
    if (!canExpandContext || !filePath) {
      return {
        lines: baseLines,
        hunkMetaByHeaderLine: new Map<AnnotatedDiffLine, HunkExpansionMeta>(),
      };
    }
    return expandDiffLinesWithContext(
      baseLines,
      filePath,
      fileLinesByPath,
      expandedAbove,
      expandedBelow,
    );
  });

  let annotatedLines = $derived(annotateMaviLines(expanded.lines));
  let activeLimit = $derived(showAll ? Number.MAX_SAFE_INTEGER : maxLines + extraLines);
  let unifiedWindow = $derived(windowUnifiedLines(annotatedLines, activeLimit));
  let splitModel = $derived(viewMode === "split" ? buildSplitRows(annotatedLines) : null);
  let splitWindow = $derived(
    splitModel ? windowSplitRows(splitModel.rows, activeLimit) : { visible: [] as SplitRow[], hidden: 0 },
  );
  let hiddenCount = $derived(viewMode === "split" ? splitWindow.hidden : unifiedWindow.hidden);

  async function expandHunkContext(meta: HunkExpansionMeta, direction: "above" | "below") {
    if (!loadFileLines || !meta.filePath || expandingHunkKey === meta.key) return;
    expandingHunkKey = meta.key;
    contextError = null;
    try {
      if (!fileLinesByPath.has(meta.filePath)) {
        const loaded = await loadFileLines(meta.filePath);
        if (!loaded) {
          contextError = "Couldn't load surrounding file context.";
          return;
        }
        const nextCache = new Map(fileLinesByPath);
        nextCache.set(meta.filePath, loaded);
        fileLinesByPath = nextCache;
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
      // Make sure newly spliced lines aren't hidden behind the display cap.
      if (!showAll) extraLines += CONTEXT_EXPAND_STEP;
    } catch (err) {
      contextError = err instanceof Error ? err.message : String(err);
    } finally {
      if (expandingHunkKey === meta.key) expandingHunkKey = null;
    }
  }

  function signOf(line: AnnotatedDiffLine): "+" | "-" | " " {
    return line.type === "add" ? "+" : line.type === "del" ? "-" : " ";
  }
</script>

{#snippet renderSpans(line: AnnotatedDiffLine)}
  {@const body = lineBodyText(line)}
  {#if body.length === 0}
    {" "}
  {:else}
    {#each composeMaviLineSpans(line, language) as span}<span
        class="{tokenClass(span.token)} {span.changed
          ? line.type === 'del'
            ? 'mavi-word-del'
            : 'mavi-word-add'
          : ''}">{span.text}</span
      >{/each}
  {/if}
{/snippet}

{#snippet hunkHeader(line: AnnotatedDiffLine)}
  {@const meta = expanded.hunkMetaByHeaderLine.get(line)}
  <div class="mavi-hunk-head px-2.5 py-1 text-micro text-textMuted flex items-center gap-2" role="row">
    <span class="truncate min-w-0 flex-1">{line.content}</span>
    {#if canExpandContext && meta}
      {@const busy = expandingHunkKey === meta.key}
      <span class="flex items-center gap-1 shrink-0">
        {#if meta.canExpandAbove > 0}
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            disabled={busy}
            data-testid="mavi-expand-above"
            aria-label="Expand {Math.min(CONTEXT_EXPAND_STEP, meta.canExpandAbove)} lines above"
            title="Expand {Math.min(CONTEXT_EXPAND_STEP, meta.canExpandAbove)} lines above"
            onclick={() => void expandHunkContext(meta, "above")}
          >
            {#if busy}
              <LoaderCircle size={10} class="animate-spin" aria-hidden="true" />
            {:else}
              <ArrowUpFromLine size={10} aria-hidden="true" />
            {/if}
            +{Math.min(CONTEXT_EXPAND_STEP, meta.canExpandAbove)}
          </button>
        {/if}
        {#if meta.canExpandBelow}
          {@const belowStep =
            meta.canExpandBelowCount !== null
              ? Math.min(CONTEXT_EXPAND_STEP, meta.canExpandBelowCount)
              : CONTEXT_EXPAND_STEP}
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            disabled={busy}
            data-testid="mavi-expand-below"
            aria-label="Expand {belowStep} lines below"
            title="Expand {belowStep} lines below"
            onclick={() => void expandHunkContext(meta, "below")}
          >
            {#if busy}
              <LoaderCircle size={10} class="animate-spin" aria-hidden="true" />
            {:else}
              <ArrowDownFromLine size={10} aria-hidden="true" />
            {/if}
            +{belowStep}
          </button>
        {/if}
      </span>
    {/if}
  </div>
{/snippet}

<div class="mavi-hunks font-mono text-meta select-text" role="table" aria-label="Changes">
  <div class="mavi-hunks-bar flex items-center justify-between gap-2 px-2.5 py-1 text-micro text-textMuted">
    <span class="truncate">{language !== "plaintext" ? language : "diff"}</span>
    <div class="gp-segmented" role="group" aria-label="Diff layout">
      <button
        type="button"
        class="gp-seg-btn"
        data-active={viewMode === "unified"}
        data-testid="mavi-hunks-mode-unified"
        onclick={() => (viewMode = "unified")}
      >Unified</button>
      <button
        type="button"
        class="gp-seg-btn"
        data-active={viewMode === "split"}
        data-testid="mavi-hunks-mode-split"
        onclick={() => (viewMode = "split")}
      >Split</button>
    </div>
  </div>

  {#if contextError}
    <div class="px-2.5 py-1 text-micro text-danger" role="alert">{contextError}</div>
  {/if}

  {#if viewMode === "unified"}
    {#each unifiedWindow.visible as line, i (i)}
      {#if line.type === "hdr" || line.type === "meta" || line.type === "binary"}
        {@render hunkHeader(line)}
      {:else}
        {@const sign = signOf(line)}
        <div
          class="mavi-line flex"
          class:bg-ok-tint={line.type === "add"}
          class:bg-danger-tint={line.type === "del"}
          role="row"
        >
          {#if numbered}
            <span class="mavi-num text-faint tabular-nums" aria-hidden="true">{line.oldNo ?? ""}</span>
            <span class="mavi-num text-faint tabular-nums" aria-hidden="true">{line.newNo ?? ""}</span>
          {/if}
          <span
            class="mavi-sign"
            class:text-ok={line.type === "add"}
            class:text-danger={line.type === "del"}
            aria-label={line.type === "add" ? "added" : line.type === "del" ? "removed" : "context"}
          >{sign}</span>
          <span class="whitespace-pre-wrap break-all min-w-0 flex-1 text-textPrimary">{@render renderSpans(line)}</span>
        </div>
      {/if}
    {/each}
  {:else}
    <div class="mavi-split-wrap overflow-x-auto">
      {#each splitWindow.visible as row, i (i)}
        {#if row.kind === "span"}
          {@render hunkHeader(row.line)}
        {:else}
          <div class="mavi-split-row grid grid-cols-2" role="row">
            <div
              class="mavi-split-cell mavi-split-left flex min-w-0"
              class:bg-danger-tint={row.left?.type === "del"}
              class:mavi-split-empty={!row.left}
            >
              {#if row.left}
                {#if numbered}
                  <span class="mavi-num text-faint tabular-nums" aria-hidden="true">{row.left.oldNo ?? ""}</span>
                {/if}
                <span
                  class="mavi-sign"
                  class:text-danger={row.left.type === "del"}
                  aria-label={row.left.type === "del" ? "removed" : "context"}
                >{signOf(row.left)}</span>
                <span class="whitespace-pre-wrap break-all min-w-0 flex-1 text-textPrimary">{@render renderSpans(row.left)}</span>
              {/if}
            </div>
            <div
              class="mavi-split-cell flex min-w-0"
              class:bg-ok-tint={row.right?.type === "add"}
              class:mavi-split-empty={!row.right}
            >
              {#if row.right}
                {#if numbered}
                  <span class="mavi-num text-faint tabular-nums" aria-hidden="true">{row.right.newNo ?? ""}</span>
                {/if}
                <span
                  class="mavi-sign"
                  class:text-ok={row.right.type === "add"}
                  aria-label={row.right.type === "add" ? "added" : "context"}
                >{signOf(row.right)}</span>
                <span class="whitespace-pre-wrap break-all min-w-0 flex-1 text-textPrimary">{@render renderSpans(row.right)}</span>
              {/if}
            </div>
          </div>
        {/if}
      {/each}
    </div>
  {/if}

  {#if hiddenCount > 0}
    <div class="mavi-expand-bar flex flex-wrap items-center gap-2 px-2.5 py-1.5 text-micro text-textMuted">
      <span>{hiddenCount} more {hiddenCount === 1 ? "line" : "lines"} hidden</span>
      {#if hiddenCount > EXPAND_BATCH}
        <button
          type="button"
          class="gp-btn"
          data-variant="ghost"
          data-size="sm"
          data-testid="mavi-hunks-expand-batch"
          onclick={() => (extraLines += EXPAND_BATCH)}
        >Show {EXPAND_BATCH} more</button>
      {/if}
      <button
        type="button"
        class="gp-btn"
        data-variant="ghost"
        data-size="sm"
        data-testid="mavi-hunks-expand-all"
        onclick={() => (showAll = true)}
      >Show all {hiddenCount} remaining</button>
    </div>
  {/if}
</div>

<style>
  .mavi-hunks {
    border-radius: var(--gp-r-sm);
    overflow: hidden;
    border: 1px solid var(--gp-edge);
  }
  .mavi-hunks-bar {
    background: rgb(var(--c-surface) / 0.85);
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-hunk-head {
    background: rgb(var(--c-surface-hover) / 0.65);
    border-bottom: 1px solid var(--gp-edge-soft);
  }
  .mavi-line {
    line-height: 1.55;
    padding-right: 8px;
  }
  .mavi-split-row {
    min-width: 32rem;
  }
  .mavi-split-cell {
    line-height: 1.55;
    padding-right: 8px;
  }
  .mavi-split-left {
    border-right: 1px solid var(--gp-edge-soft);
  }
  .mavi-split-empty {
    background: rgb(var(--c-surface-hover) / 0.25);
  }
  .mavi-num {
    flex: 0 0 auto;
    width: 3.25em;
    padding-right: 0.5em;
    text-align: right;
    user-select: none;
  }
  .mavi-sign {
    flex: 0 0 auto;
    width: 1.35em;
    text-align: center;
    user-select: none;
  }
  .bg-ok-tint {
    background-color: rgb(var(--c-ok) / 0.1);
  }
  .bg-danger-tint {
    background-color: rgb(var(--c-danger) / 0.1);
  }
  :global(.mavi-word-add) {
    border-radius: var(--gp-r-sm);
    background-color: rgb(var(--c-ok) / 0.32);
    font-weight: 600;
  }
  :global(.mavi-word-del) {
    border-radius: var(--gp-r-sm);
    background-color: rgb(var(--c-danger) / 0.32);
    font-weight: 600;
  }
  .mavi-expand-bar {
    background: rgb(var(--c-surface) / 0.75);
    border-top: 1px solid var(--gp-edge-soft);
  }
</style>
