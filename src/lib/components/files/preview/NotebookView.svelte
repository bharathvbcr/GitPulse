<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * A Jupyter notebook, read only. Its outputs are repository content: text is
   * drawn as text, pictures only as raster data URLs, Markdown through the
   * app's sanitized renderer, and HTML or SVG outputs are named, never drawn.
   */
  import { notebookLanguage, highlightCell, plainOutput, outputImageSrc, CELL_PAGE } from "../../../files/preview/notebookModel";
  import type { FilePreview, NotebookPreview } from "../../../files/preview/types";
  import { tokenClass } from "../../../files/syntaxHighlight";
  import MarkdownBody from "../../MarkdownBody.svelte";
  import StructuredPreview from "./StructuredPreview.svelte";

  let {
    filePath,
    repoPath,
    folderMode = false,
    version,
    onOpenSource,
  }: {
    filePath: string;
    repoPath: string | null;
    folderMode?: boolean;
    version: string;
    onOpenSource: () => void;
  } = $props();

  let shown = $state(CELL_PAGE);
  // By value: every parent update invalidates the props themselves.
  const fileKey = $derived(`${repoPath ?? ""}\0${filePath}`);
  $effect.pre(() => {
    void fileKey;
    shown = CELL_PAGE;
  });
</script>

<StructuredPreview {repoPath} {filePath} {folderMode} {version} kind="notebook" {onOpenSource}>
  {#snippet children(preview: FilePreview)}
    {@const notebook = preview as NotebookPreview}
    {@const language = notebookLanguage(notebook.language)}
    <div class="flex-1 min-h-0 overflow-auto gp-scroll px-4 pb-6 flex flex-col gap-3 text-xs" data-testid="notebook-view">
      <p class="text-meta text-textMuted" role="status">
        {notebook.total_cells.toLocaleString()}
        {notebook.total_cells === 1 ? "cell" : "cells"}{notebook.language ? `, ${notebook.language}` : ""}
      </p>
      {#if notebook.truncated}
        <div class="gp-notice text-meta" data-tone="warn" role="status" data-testid="notebook-truncated">
          {#if notebook.cells.length < notebook.total_cells}
            Showing the first {notebook.cells.length.toLocaleString()} of {notebook.total_cells.toLocaleString()} cells. Some
            content may be shortened.
          {:else}
            This notebook is large, so some content is shortened.
          {/if}
          The source has all of it.
        </div>
      {/if}
      {#each notebook.cells.slice(0, shown) as cell, i (i)}
        <section class="notebook-cell min-w-0" aria-label="Cell {i + 1}" data-cell-type={cell.cell_type}>
          {#if cell.cell_type === "markdown"}
            <MarkdownBody source={cell.source} class="text-xs text-textPrimary select-text" />
          {:else}
            <div class="flex gap-2 min-w-0">
              <span class="w-12 shrink-0 pt-2 text-right font-mono text-micro text-faint select-none">
                {cell.cell_type === "code" ? `[${cell.execution_count ?? " "}]` : "Raw"}
              </span>
              <!-- Justified: a long line scrolls sideways, which a keyboard has to reach. -->
              <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
              <pre
                class="flex-1 min-w-0 overflow-x-auto gp-scroll rounded-lg border border-edge bg-surface/60 p-2 font-mono text-meta leading-5 select-text"
                tabindex="0">{#each highlightCell(cell.source, cell.cell_type === "code" ? language : "plaintext") as line, n (n)}{n ? "\n" : ""}{#each line as token, t (t)}<span class={tokenClass(token.type)}>{token.text}</span>{/each}{/each}</pre>
            </div>
          {/if}
          {#each cell.outputs as output, o (o)}
            {@const image = outputImageSrc(output)}
            <div class="mt-1 ml-14 min-w-0" data-output-type={output.output_type}>
              {#if image}
                <img src={image} alt="Output of cell {i + 1}" class="max-w-full rounded-lg bg-white" />
              {:else if output.output_type === "text" || output.output_type === "error"}
                <!-- Justified: long output scrolls in its own box, which a keyboard has to reach. -->
                <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
                <pre
                  class="max-h-96 overflow-auto gp-scroll rounded-lg px-2 py-1.5 font-mono text-meta leading-5 select-text {output.output_type ===
                  'error'
                    ? 'bg-danger/10 text-danger'
                    : 'text-textPrimary'}"
                  tabindex="0">{plainOutput(output.data)}</pre>
              {:else}
                <p class="text-meta text-textMuted">
                  {output.data || "This output is not shown."}{output.mime ? ` (${output.mime})` : ""}
                </p>
              {/if}
            </div>
          {/each}
        </section>
      {/each}
      {#if notebook.cells.length > shown}
        <div class="flex items-center gap-2">
          <button type="button" class="gp-btn text-meta" data-size="sm" onclick={() => (shown += CELL_PAGE)}>Show more cells</button>
          <span class="text-meta text-textMuted">{shown.toLocaleString()} of {notebook.cells.length.toLocaleString()} shown</span>
        </div>
      {/if}
    </div>
  {/snippet}
</StructuredPreview>

<style>
  /* Cells differ in height, so they are not virtualized; off-screen ones skip layout and paint. */
  .notebook-cell {
    content-visibility: auto;
    contain-intrinsic-size: auto 120px;
  }
</style>
