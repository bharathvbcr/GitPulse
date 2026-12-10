<script lang="ts">
  /**
   * Compact horizontal strip of attached files, directories, and images.
   * Used both in editable composer mode (with remove buttons) and in
   * read-only timeline user messages (clicking a non-directory path opens it).
   */
  import { ChevronRight, Crosshair, FileText, Folder, Image, TriangleAlert, X } from "@lucide/svelte";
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

  let regularAttachments = $derived(
    readonly ? attachments.filter((item) => item.kind !== "element_context") : attachments,
  );
  let elementContextCards = $derived(
    readonly ? attachments.filter((item) => item.kind === "element_context") : [],
  );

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
    if (item.kind === "element_context") {
      const count = item.elementContext?.picks.length ?? 0;
      const url = item.elementContext?.url;
      const base = url ? `${item.name} (${url})` : item.name;
      const summary = count > 1 ? `${base} — ${count} inspected elements` : base;
      return item.warning ? `${summary} — ${item.warning}` : summary;
    }
    const base = item.path ?? item.name;
    return item.warning ? `${base} — ${item.warning}` : base;
  }

  function elementContextSubtitle(item: AttachmentEntry): string {
    const count = item.elementContext?.picks.length ?? 0;
    const host = (() => {
      const rawUrl = item.elementContext?.url;
      if (!rawUrl) return "";
      try {
        return new URL(rawUrl).host;
      } catch {
        return "";
      }
    })();
    const label = count > 1 ? `${count} elements` : "Element";
    return host ? `${label} · ${host}` : label;
  }

  function canOpen(item: AttachmentEntry, rel: string | null): boolean {
    return Boolean(readonly && onOpenFile && rel && item.kind !== "directory" && item.kind !== "element_context");
  }
</script>

{#if regularAttachments.length > 0}
  <ul class="mavi-att-bar flex flex-wrap gap-1.5" aria-label="Attached files">
    {#each regularAttachments as item, i (itemKey(item, i))}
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
              {:else if item.kind === "element_context"}
                <Crosshair size={18} class="text-accent shrink-0" aria-hidden="true" />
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
              {#if (rel && rel !== item.name) || sizeLabel || item.kind === "directory" || item.kind === "element_context" || (item.kind === "image" && !item.previewDataUrl)}
                <span class="flex items-center gap-1.5 text-micro text-textMuted min-w-0">
                  {#if rel && rel !== item.name}
                    <span class="truncate font-mono">{rel}</span>
                  {/if}
                  {#if item.kind === "element_context"}
                    <span class="truncate">{elementContextSubtitle(item)}</span>
                  {:else if sizeLabel}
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
              {:else if item.kind === "element_context"}
                <Crosshair size={18} class="text-accent shrink-0" aria-hidden="true" />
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
              {#if (rel && rel !== item.name) || sizeLabel || item.kind === "directory" || item.kind === "element_context" || (item.kind === "image" && !item.previewDataUrl)}
                <span class="flex items-center gap-1.5 text-micro text-textMuted min-w-0">
                  {#if rel && rel !== item.name}
                    <span class="truncate font-mono">{rel}</span>
                  {/if}
                  {#if item.kind === "element_context"}
                    <span class="truncate">{elementContextSubtitle(item)}</span>
                  {:else if sizeLabel}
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

{#if elementContextCards.length > 0}
  <div class="mavi-el-cards flex flex-col gap-1.5" aria-label="Inspected element context">
    {#each elementContextCards as card, i (itemKey(card, i))}
      {@const ctx = card.elementContext}
      <details class="mavi-el-card gp-card text-meta">
        <summary class="mavi-el-card-summary flex items-center gap-1.5 cursor-pointer select-none">
          <ChevronRight size={12} class="mavi-el-chevron shrink-0 text-textMuted" aria-hidden="true" />
          <Crosshair size={12} class="shrink-0 text-accent" aria-hidden="true" />
          <span class="font-medium text-textPrimary truncate">{card.name}</span>
          <span class="text-micro text-textMuted truncate">{elementContextSubtitle(card)}</span>
        </summary>
        {#if ctx && ctx.picks.length > 0}
          <div class="mavi-el-card-body flex flex-col gap-2 text-micro text-textMuted select-text">
            {#if ctx.url}
              <div class="flex items-baseline gap-1.5 min-w-0">
                <span class="shrink-0 font-medium text-textPrimary">URL</span>
                <span class="font-mono truncate">{ctx.url}</span>
              </div>
            {/if}
            {#each ctx.picks as pick, idx (idx)}
              <div class="mavi-el-pick flex flex-col gap-1">
                <div class="flex items-center gap-1.5 flex-wrap">
                  {#if ctx.picks.length > 1}
                    <span class="gp-chip text-micro">#{idx + 1}</span>
                  {/if}
                  <code class="font-mono text-textPrimary break-all">{pick.selector}</code>
                  {#if pick.width != null && pick.height != null}
                    <span class="tabular-nums text-textMuted">{pick.width}×{pick.height}</span>
                  {/if}
                  {#if pick.testId}
                    <span class="gp-chip text-micro">testid={pick.testId}</span>
                  {/if}
                  {#if pick.role}
                    <span class="gp-chip text-micro">role={pick.role}</span>
                  {/if}
                </div>
                {#if pick.text}
                  <div class="text-textPrimary/90 break-words">“{pick.text}”</div>
                {/if}
                {#if pick.inShadowDom}
                  <div class="font-mono truncate">Shadow host: {pick.shadowHost || "(unknown)"}</div>
                {/if}
                {#if pick.inIframe}
                  <div class="font-mono truncate">Frame: {pick.frameUrl || "(unknown)"}</div>
                {/if}
                {#if pick.ancestors?.length}
                  <div class="font-mono truncate">Path: {pick.ancestors.join(" > ")}</div>
                {/if}
                {#if pick.styles?.length}
                  <div class="font-mono break-all">Styles: {pick.styles.join("; ")}</div>
                {/if}
              </div>
            {/each}
          </div>
        {/if}
      </details>
    {/each}
  </div>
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
  .mavi-el-card {
    padding: 6px 10px;
    background: rgb(var(--c-surface) / 0.72);
  }
  .mavi-el-card-summary {
    list-style: none;
  }
  .mavi-el-card-summary::-webkit-details-marker {
    display: none;
  }
  .mavi-el-card[open] :global(.mavi-el-chevron) {
    transform: rotate(90deg);
  }
  .mavi-el-card-body {
    margin-top: 6px;
    padding-top: 6px;
    border-top: 1px solid rgb(var(--c-border) / 0.6);
  }
  .mavi-el-pick + .mavi-el-pick {
    padding-top: 6px;
    border-top: 1px dashed rgb(var(--c-border) / 0.5);
  }
</style>
