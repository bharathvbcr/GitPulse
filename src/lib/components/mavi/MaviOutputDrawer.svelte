<script lang="ts">
  /**
   * Non-blocking right-hand overlay drawer for paging full redacted tool output
   * stored in the host's bounded per-session spillover map (`cmd_mavi_tool_output`).
   */
  import { onDestroy } from "svelte";
  import { Terminal, Copy, Check, X, LoaderCircle, TriangleAlert } from "@lucide/svelte";
  import { maviClient } from "../../mavi/client";
  import { describeTool } from "../../mavi/rows";
  import { formatBytes } from "../../mavi/telemetry";
  import type { MaviToolOutputPage, ToolItem } from "../../mavi/types";
  import { copyText } from "../../desktop/clipboard";
  import { LAYERS } from "../../ui/layers";

  const PAGE_BYTES = 32 * 1024;

  let {
    sessionId,
    tool,
    root,
    onClose,
  }: {
    sessionId: string;
    tool: ToolItem;
    root: string | null;
    onClose: () => void;
  } = $props();

  let pageIndex = $state(0);
  let offsets = $state<number[]>([0]);
  let lineStarts = $state<number[]>([1]);
  let page = $state<MaviToolOutputPage | null>(null);
  let loading = $state(false);
  let error = $state<string | null>(null);
  let copied = $state(false);
  let copyTimer: ReturnType<typeof setTimeout> | undefined;
  let fetchSerial = 0;

  onDestroy(() => {
    if (copyTimer !== undefined) clearTimeout(copyTimer);
  });

  async function loadPage(index: number, offset: number) {
    const serial = ++fetchSerial;
    loading = true;
    error = null;
    try {
      const next = await maviClient.toolOutput(sessionId, tool.id, offset, PAGE_BYTES);
      if (serial !== fetchSerial) return;
      page = next;
      if (next.has_more && offsets[index + 1] === undefined) {
        const nextOffsets = offsets.slice();
        nextOffsets[index + 1] = next.next_offset;
        offsets = nextOffsets;
      }
      const linesInChunk = next.chunk ? next.chunk.split("\n").length : 0;
      if (lineStarts[index + 1] === undefined) {
        const nextStarts = lineStarts.slice();
        nextStarts[index + 1] = (lineStarts[index] ?? 1) + Math.max(1, linesInChunk);
        lineStarts = nextStarts;
      }
    } catch (e) {
      if (serial !== fetchSerial) return;
      error = e instanceof Error ? e.message : String(e);
    } finally {
      if (serial === fetchSerial) loading = false;
    }
  }

  $effect(() => {
    const _sid = sessionId;
    const _tid = tool.id;
    void _sid;
    void _tid;
    pageIndex = 0;
    offsets = [0];
    lineStarts = [1];
    page = null;
    void loadPage(0, 0);
  });

  function goToPage(nextIndex: number) {
    if (nextIndex < 0 || loading) return;
    const targetOffset = offsets[nextIndex];
    if (targetOffset === undefined) return;
    pageIndex = nextIndex;
    void loadPage(nextIndex, targetOffset);
  }

  async function copyCurrentPage() {
    const text = page?.chunk ?? "";
    if (!text || !(await copyText(text))) return;
    copied = true;
    if (copyTimer !== undefined) clearTimeout(copyTimer);
    copyTimer = setTimeout(() => {
      copied = false;
      copyTimer = undefined;
    }, 1600);
  }

  function handleKeydown(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      onClose();
    }
  }

  let title = $derived(describeTool(tool, root));
  let lines = $derived(page?.chunk ? page.chunk.split("\n") : []);
  let startLine = $derived(lineStarts[pageIndex] ?? 1);
  let totalPages = $derived(
    page && page.total_bytes > 0 ? Math.max(1, Math.ceil(page.total_bytes / PAGE_BYTES)) : 1,
  );
  let canPrev = $derived(pageIndex > 0 && !loading);
  let canNext = $derived(!!page?.has_more && offsets[pageIndex + 1] !== undefined && !loading);
</script>

<svelte:window onkeydown={handleKeydown} />

<aside
  class="mavi-output-drawer absolute top-0 right-0 bottom-0 flex flex-col shadow-float"
  style:z-index={LAYERS.POPOVER}
  aria-label={`Full output for ${title}`}
  data-testid="mavi-output-drawer"
>
  <header class="mavi-drawer-head flex items-center justify-between gap-2 shrink-0">
    <div class="flex items-center gap-1.5 min-w-0">
      <Terminal size={13} class="text-textMuted shrink-0" aria-hidden="true" />
      <h2 class="text-xs font-medium text-textPrimary truncate" title={title}>Full Output: {title}</h2>
    </div>
    <div class="flex items-center gap-1 shrink-0">
      <button
        type="button"
        class="gp-btn"
        data-variant="ghost"
        data-size="sm"
        disabled={!page?.chunk}
        onclick={copyCurrentPage}
      >
        {#if copied}
          <Check size={11} class="text-ok" aria-hidden="true" /> Copied
        {:else}
          <Copy size={11} aria-hidden="true" /> Copy page
        {/if}
      </button>
      <button
        type="button"
        class="gp-icon-btn"
        aria-label="Close full output drawer"
        title="Close"
        onclick={onClose}
      >
        <X size={13} aria-hidden="true" />
      </button>
    </div>
  </header>

  <div class="mavi-drawer-body flex-1 overflow-auto font-mono text-meta">
    {#if loading && !page}
      <div class="flex items-center justify-center gap-2 py-12 text-xs text-textMuted" role="status">
        <LoaderCircle size={14} class="animate-spin text-accent" aria-hidden="true" />
        <span>Loading output…</span>
      </div>
    {:else if error}
      <div class="m-3 gp-notice flex items-start gap-2 text-meta" data-tone="danger" role="alert">
        <TriangleAlert size={13} class="shrink-0 mt-0.5" aria-hidden="true" />
        <span>{error}</span>
      </div>
    {:else if page}
      <div class="flex min-h-full">
        <div class="mavi-drawer-gutter select-none text-right text-micro text-textMuted shrink-0" aria-hidden="true">
          {#each lines as _, idx (startLine + idx)}
            <div>{startLine + idx}</div>
          {/each}
        </div>
        <pre class="mavi-drawer-content flex-1 select-text text-textPrimary">{page.chunk}</pre>
      </div>
    {/if}
  </div>

  <footer class="mavi-drawer-foot flex items-center justify-between gap-2 shrink-0">
    <span class="font-mono text-micro text-textMuted truncate">
      {#if page}
        Page {pageIndex + 1} of {totalPages} · {lines.length} lines · {formatBytes(page.total_bytes)}
      {:else}
        Page {pageIndex + 1}
      {/if}
    </span>
    <div class="flex items-center gap-1.5 shrink-0">
      <button
        type="button"
        class="gp-btn"
        data-variant="secondary"
        data-size="sm"
        disabled={!canPrev}
        onclick={() => goToPage(pageIndex - 1)}
      >
        Prev
      </button>
      <button
        type="button"
        class="gp-btn"
        data-variant="secondary"
        data-size="sm"
        disabled={!canNext}
        onclick={() => goToPage(pageIndex + 1)}
      >
        Next
      </button>
    </div>
  </footer>
</aside>

<style>
  .mavi-output-drawer {
    width: min(420px, 100%);
    background: rgb(var(--c-surface));
    border-left: 1px solid var(--gp-edge);
  }
  .mavi-drawer-head {
    padding: 8px 12px;
    border-bottom: 1px solid var(--gp-edge);
    background: rgb(var(--c-surface-hover) / 0.35);
  }
  .mavi-drawer-body {
    background: rgb(var(--c-bg) / 0.85);
  }
  .mavi-drawer-gutter {
    padding: 10px 8px;
    border-right: 1px solid var(--gp-edge-soft);
    line-height: 1.45;
    min-width: 2.5rem;
  }
  .mavi-drawer-content {
    padding: 10px 12px;
    line-height: 1.45;
    white-space: pre;
    overflow-x: auto;
    margin: 0;
  }
  .mavi-drawer-foot {
    padding: 7px 12px;
    border-top: 1px solid var(--gp-edge);
    background: rgb(var(--c-surface-hover) / 0.35);
  }
</style>
