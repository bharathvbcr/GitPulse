<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /** What is inside a zip or tar, without unpacking it. */
  import TriangleAlert from "@lucide/svelte/icons/triangle-alert";
  import { archiveTotals, archiveView, visiblePath, type ArchiveSort } from "../../../files/preview/archiveModel";
  import type { ArchivePreview, FilePreview } from "../../../files/preview/types";
  import { formatBytes } from "../../../mavi/attachments";
  import { densityStore } from "../../../stores/densityStore";
  import { rowHeight } from "../../../ui/density";
  import ScrollCue from "../../ScrollCue.svelte";
  import VirtualList from "../../VirtualList.svelte";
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

  let filter = $state("");
  let sort = $state<ArchiveSort>("archive");
  let bar: HTMLDivElement | undefined = $state();
  const ROW = $derived(rowHeight("fileTree", $densityStore));
  const sorts: readonly [ArchiveSort, string][] = [
    ["archive", "Archive order"],
    ["path", "Path"],
    ["size", "Size"],
  ];
</script>

<StructuredPreview {repoPath} {filePath} {folderMode} {version} kind="archive" {onOpenSource} sourceLabel="Show bytes">
  {#snippet children(preview: FilePreview)}
    {@const archive = preview as ArchivePreview}
    {@const view = archiveView(archive.entries, filter, sort)}
    {@const totals = archiveTotals(archive.entries)}
    <div class="flex-1 min-h-0 flex flex-col text-xs" data-testid="archive-view">
      <div class="relative shrink-0" data-tip-place="above">
        <div bind:this={bar} class="gp-header-scroll">
          <div class="flex items-center gap-2 px-3 pb-1.5 min-w-max w-full">
            <input
              class="gp-field w-48"
              data-size="sm"
              type="search"
              placeholder="Filter entries"
              aria-label="Filter entries"
              data-preview-filter
              bind:value={filter}
            />
            <div class="gp-segmented" role="group" aria-label="Sort entries by">
              {#each sorts as [value, label] (value)}
                <button type="button" class="gp-seg-btn" aria-pressed={sort === value} data-active={sort === value} onclick={() => (sort = value)}>{label}</button>
              {/each}
            </div>
            <span class="text-meta text-textMuted tabular-nums" role="status">
              {archive.format}{filter.trim() ? `, ${view.length.toLocaleString()} matching` : ""}, {totals.files.toLocaleString()}
              {totals.files === 1 ? "file" : "files"}, {formatBytes(totals.bytes)} unpacked
            </span>
          </div>
        </div>
        <ScrollCue target={bar} axis="x" />
      </div>
      {#if archive.truncated}
        <div class="shrink-0 mx-3! mb-1.5! gp-notice text-meta" data-tone="warn" role="status" data-testid="archive-truncated">
          Showing the first {archive.entries.length.toLocaleString()} of at least {archive.total_entries.toLocaleString()} entries.
          Sizes and counts cover only the entries shown.
        </div>
      {/if}
      {#if totals.unsafe > 0}
        <div class="shrink-0 mx-3! mb-1.5! gp-notice text-meta" data-tone="danger" role="status" data-testid="archive-unsafe">
          {totals.unsafe.toLocaleString()}
          {totals.unsafe === 1 ? "entry names a path" : "entries name paths"} outside the folder this would unpack into. Check them
          before you unpack this file.
        </div>
      {/if}
      {#if view.length}
        <VirtualList items={view} rowHeight={ROW} contentWidth class="flex-1 min-h-0 font-mono text-meta">
          {#snippet row(index: number | undefined)}
            {#if index !== undefined && archive.entries[index]}
              {@const entry = archive.entries[index]}
              <div class="flex items-center gap-3 px-3 whitespace-pre hover:bg-surfaceHover/50" style="height: {ROW}px;">
                <span class="w-20 shrink-0 text-right text-textMuted tabular-nums">{entry.is_dir ? "Folder" : formatBytes(entry.size)}</span>
                {#if entry.unsafe_path}
                  <span class="gp-chip font-sans" data-tone="danger" data-size="inline"><TriangleAlert size={10} />Unsafe path</span>
                {/if}
                <span class="{entry.unsafe_path ? 'text-danger' : 'text-textPrimary'} select-text">{visiblePath(entry.path)}</span>
              </div>
            {/if}
          {/snippet}
        </VirtualList>
      {:else}
        <p class="p-6 text-textMuted" role="status">{filter.trim() ? "No entries match this filter." : "This archive is empty."}</p>
      {/if}
    </div>
  {/snippet}
</StructuredPreview>
