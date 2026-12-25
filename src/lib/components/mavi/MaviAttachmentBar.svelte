<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * Compact horizontal strip of attached files, directories, and images.
   * Used both in editable composer mode (with remove buttons) and in
   * read-only timeline user messages (clicking a non-directory path opens it).
   */
  import FileText from "@lucide/svelte/icons/file-text";
  import Folder from "@lucide/svelte/icons/folder";
  import Image from "@lucide/svelte/icons/image";
  import TriangleAlert from "@lucide/svelte/icons/triangle-alert";
  import X from "@lucide/svelte/icons/x";
  import { formatBytes } from "../../mavi/attachments";
  import { relativeTo } from "../../mavi/rows";
  import type { MaviAttachmentDraft, MaviAttachmentInfo } from "../../mavi/types";

  type AttachmentEntry = MaviAttachmentDraft | MaviAttachmentInfo;

  let {
    attachments,
    readonly = false,
    root = null,
    onRemove,
    onOpenFile,
  }: {
    attachments: readonly AttachmentEntry[];
    readonly?: boolean;
    root?: string | null;
    onRemove?: (id: string) => void;
    onOpenFile?: (path: string) => void;
  } = $props();

  function itemKey(item: AttachmentEntry, index: number): string {
    return "id" in item && item.id ? item.id : `${item.path ?? item.name}:${index}`;
  }

  function isRelativePath(path: string): boolean {
    return !path.startsWith("/") && !path.startsWith("\\") && !/^[A-Za-z]:[\\/]/.test(path);
  }

  function displayRelativePath(item: AttachmentEntry): string | null {
    if ("relativePath" in item && item.relativePath) return item.relativePath;
    if (root && item.path) return relativeTo(item.path, root);
    if (!root && item.path && isRelativePath(item.path)) return item.path;
    return null;
  }

  function itemTitle(item: AttachmentEntry): string {
    const base = item.path ?? item.name;
    return item.warning ? `${base} — ${item.warning}` : base;
  }

  function canOpen(item: AttachmentEntry, rel: string | null): boolean {
    return Boolean(readonly && onOpenFile && rel && item.kind !== "directory");
  }
</script>

{#if attachments.length > 0}
  <ul class="mavi-att-bar flex flex-wrap gap-1.5" aria-label="Attached files">
    {#each attachments as item, i (itemKey(item, i))}
      {@const rel = displayRelativePath(item)}
      {@const sizeLabel = formatBytes(item.sizeBytes)}
      {@const clickable = canOpen(item, rel)}
      <li
        class="mavi-att-item gp-card flex items-center gap-2 min-w-0"
        class:mavi-att-warn={!!item.warning}
        class:mavi-att-clickable={clickable}
      >
        {#if clickable && rel}
          <button
            type="button"
            class="mavi-att-open flex items-center gap-2 min-w-0 flex-1 text-left"
            title={itemTitle(item)}
            aria-label={`Open ${item.name}`}
            onclick={() => onOpenFile?.(rel)}
          >
            <span class="mavi-att-thumb-wrap shrink-0 flex items-center justify-center overflow-hidden">
              {#if item.kind === "image" && item.previewDataUrl}
                <img src={item.previewDataUrl} alt={item.name} class="mavi-att-thumb" />
              {:else if item.kind === "image"}
                <Image size={18} class="text-accent shrink-0" aria-hidden="true" />
              {:else if item.kind === "directory"}
                <Folder size={18} class="text-textMuted shrink-0" aria-hidden="true" />
              {:else}
                <FileText size={18} class="text-textMuted shrink-0" aria-hidden="true" />
              {/if}
            </span>
            <span class="min-w-0 flex-1 flex flex-col">
              <span class="flex items-center gap-1 min-w-0">
                <span class="text-xs font-medium text-textPrimary truncate">{item.name}</span>
                {#if item.warning}
                  <span class="gp-chip shrink-0" data-tone="warn" title={item.warning} aria-label={item.warning}>
                    <TriangleAlert size={10} aria-hidden="true" />
                  </span>
                {/if}
              </span>
              {#if (rel && rel !== item.name) || sizeLabel || item.kind === "directory" || (item.kind === "image" && !item.previewDataUrl)}
                <span class="flex items-center gap-1.5 text-micro text-textMuted min-w-0">
                  {#if rel && rel !== item.name}
                    <span class="truncate font-mono">{rel}</span>
                  {/if}
                  {#if sizeLabel}
                    <span class="shrink-0 tabular-nums">{sizeLabel}</span>
                  {:else if item.kind === "directory"}
                    <span class="shrink-0">Folder</span>
                  {:else if item.kind === "image" && !item.previewDataUrl}
                    <span class="shrink-0">Image</span>
                  {/if}
                </span>
              {/if}
            </span>
          </button>
        {:else}
          <div class="flex items-center gap-2 min-w-0 flex-1" title={itemTitle(item)}>
            <span class="mavi-att-thumb-wrap shrink-0 flex items-center justify-center overflow-hidden">
              {#if item.kind === "image" && item.previewDataUrl}
                <img src={item.previewDataUrl} alt={item.name} class="mavi-att-thumb" />
              {:else if item.kind === "image"}
                <Image size={18} class="text-accent shrink-0" aria-hidden="true" />
              {:else if item.kind === "directory"}
                <Folder size={18} class="text-textMuted shrink-0" aria-hidden="true" />
              {:else}
                <FileText size={18} class="text-textMuted shrink-0" aria-hidden="true" />
              {/if}
            </span>
            <span class="min-w-0 flex-1 flex flex-col">
              <span class="flex items-center gap-1 min-w-0">
                <span class="text-xs font-medium text-textPrimary truncate">{item.name}</span>
                {#if item.warning}
                  <span class="gp-chip shrink-0" data-tone="warn" title={item.warning} aria-label={item.warning}>
                    <TriangleAlert size={10} aria-hidden="true" />
                  </span>
                {/if}
              </span>
              {#if (rel && rel !== item.name) || sizeLabel || item.kind === "directory" || (item.kind === "image" && !item.previewDataUrl)}
                <span class="flex items-center gap-1.5 text-micro text-textMuted min-w-0">
                  {#if rel && rel !== item.name}
                    <span class="truncate font-mono">{rel}</span>
                  {/if}
                  {#if sizeLabel}
                    <span class="shrink-0 tabular-nums">{sizeLabel}</span>
                  {:else if item.kind === "directory"}
                    <span class="shrink-0">Folder</span>
                  {:else if item.kind === "image" && !item.previewDataUrl}
                    <span class="shrink-0">Image</span>
                  {/if}
                </span>
              {/if}
            </span>
          </div>
        {/if}

        {#if !readonly && onRemove && "id" in item}
          <button
            type="button"
            class="mavi-att-remove gp-icon-btn shrink-0"
            data-size="sm"
            aria-label={`Remove ${item.name}`}
            title={`Remove ${item.name}`}
            onclick={() => onRemove(item.id)}
          >
            <X size={11} aria-hidden="true" />
          </button>
        {/if}
      </li>
    {/each}
  </ul>
{/if}

<style>
  .mavi-att-bar {
    list-style: none;
    margin: 0;
    padding: 0;
  }
  .mavi-att-item {
    padding: 4px 8px 4px 4px;
    max-width: 15rem;
    background: rgb(var(--c-surface) / 0.8);
    transition: border-color var(--gp-dur-fast) var(--gp-ease-effect);
  }
  .mavi-att-item.mavi-att-warn {
    border-color: rgb(var(--c-warn) / 0.65);
  }
  .mavi-att-item.mavi-att-clickable:hover {
    border-color: rgb(var(--c-accent) / 0.65);
  }
  .mavi-att-open {
    cursor: pointer;
    background: transparent;
    border: 0;
    padding: 0;
  }
  .mavi-att-thumb-wrap {
    width: 40px;
    height: 40px;
    border-radius: var(--gp-r-sm);
    background: rgb(var(--c-bg) / 0.65);
  }
  .mavi-att-thumb {
    width: 40px;
    height: 40px;
    object-fit: cover;
    display: block;
  }
</style>
