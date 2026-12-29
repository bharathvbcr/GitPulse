<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script module lang="ts">
  // Each viewer stays deferred in a chunk of its own until opened. Module
  // scope: the loader identity is LazyMount's cache key.
  const loadMarkDevViewer = () => import("./MarkDevViewer.svelte");
  const loadHtmlPreviewViewer = () => import("./HtmlPreviewViewer.svelte");
  const loadSvgPreviewViewer = () => import("./SvgPreviewViewer.svelte");
  export const loadTextFormatViewer = () => import("./preview/TextFormatViewer.svelte");
  export const loadBinaryFormatViewer = () => import("./preview/BinaryFormatViewer.svelte");
  export const loadAssetViewer = () => import("./AssetViewer.svelte");
</script>

<script lang="ts">
  import { untrack } from "svelte";
  import ImageIcon from "@lucide/svelte/icons/image";
  import Maximize2 from "@lucide/svelte/icons/maximize-2";
  import { repoStore } from "../../stores/repoStore";
  import type { LineEnding } from "../../files/types";
  import type { NoteFileHost } from "../../files/pendingAnchor";
  import { isHtmlFile } from "../../files/htmlPreview";
  import { binaryPreviewFormat, textPreviewFormat } from "../../files/preview/formats";
  import { isSvgFile } from "../../files/svgPreview";
  import CodeViewer from "./CodeViewer.svelte";
  import LazyMount from "../LazyMount.svelte";
  import ScrollCue from "../ScrollCue.svelte";

  let {
    filePath,
    blob: given,
    repoPath = null,
    readOnly = false,
    folderMode = false,
    draftContent = null,
    dirty = false,
    onSave,
    onDraftChange,
    onRequestDiscard,
    revealTarget = null,
    revealScope = null,
    onSendSelectionToAgent,
    agentSend,
    onOpenLinkedFile,
    revision = null,
    previousRevision = null,
    previousPath = null,
    onOpenRevision,
  }: {
    filePath: string;
    blob: {
      path: string;
      is_binary: boolean;
      is_image: boolean;
      mime: string;
      text?: string | null;
      base64?: string | null;
      invalid_utf8_bytes?: number;
      disk_base?: string | null;
      prefix_stamp?: string | null;
      eol?: LineEnding | null;
    };
    repoPath?: string | null;
    readOnly?: boolean;
    folderMode?: boolean;
    draftContent?: string | null;
    dirty?: boolean;
    onSave?: (newContent: string) => Promise<void>;
    onDraftChange?: (newContent: string, sourceContent: string) => void;
    onRequestDiscard?: () => Promise<boolean>;
    revealTarget?: { line: number | null; column?: number | null; seq: number } | null;
    /** Which viewer this is to `revealRequests`; null on the Code page. */
    revealScope?: string | null;
    onSendSelectionToAgent?: (reference: string, checkout?: string) => unknown;
    agentSend?: { repoPath: string; checkout: string };
    /** How the pane holding this viewer opens a file a Markdown note links to. */
    onOpenLinkedFile?: NoteFileHost;
    /** The commit `blob` is the file as of; null for the file on disk. */
    revision?: string | null;
    /** The version `revision` was made from; null when it added the file. */
    previousRevision?: string | null;
    previousPath?: string | null;
    /** Shows the file as it was before a commit changed it. */
    onOpenRevision?: (commitId: string, path: string, focusList?: boolean) => void;
  } = $props();

  const effectiveRepoPath = $derived(repoPath ?? $repoStore.currentPath);

  // Image viewer state
  let imageZoom = $state(100);
  let imageFit = $state(true);
  let naturalWidth = $state<number | null>(null);
  let naturalHeight = $state<number | null>(null);
  let imageBar: HTMLDivElement | undefined = $state();

  /**
   * An old version is shown from its own bytes alone. The rendered previews also
   * read from the working tree (a page's images, a table's or an archive's
   * contents), which would mix today's files into it, so its text is source, its
   * drawing a picture and its archive the bytes.
   */
  let isOldVersion = $derived(revision !== null);
  let isSvgBlob = $derived(
    isSvgFile(filePath) && (!given.is_binary || (given.is_image && Boolean(given.base64))),
  );
  let isSvg = $derived(isSvgBlob && !isOldVersion);
  let isOldSvg = $derived(isSvgBlob && isOldVersion);
  let blob = $derived(isOldSvg ? { ...given, is_image: true, mime: "image/svg+xml" } : given);
  let isMarkdown = $derived(
    !isOldVersion && (
    filePath.toLowerCase().endsWith(".md") ||
    filePath.toLowerCase().endsWith(".markdown") ||
    filePath.toLowerCase().endsWith(".mdx"))
  );
  let isHtml = $derived(!isOldVersion && !blob.is_binary && isHtmlFile(filePath));
  let textFormat = $derived(blob.is_binary || isOldVersion ? null : textPreviewFormat(filePath));
  // A PDF with no NUL byte is classified as text; it is still no text to edit.
  let binaryFormat = $derived.by(() => {
    const format = binaryPreviewFormat(filePath);
    return isOldVersion && format === "archive" ? null : format;
  });
  let isBinaryView = $derived(
    blob.is_binary || (binaryFormat === "pdf" && Boolean(blob.text?.startsWith("%PDF-"))),
  );
  /**
   * The asset viewer reads the working tree, so an old version never opens in
   * it. Archives and PDFs have the richer viewer beside it, which needs the whole
   * file: one past the text limit arrives as its first bytes alone.
   */
  let isAssetView = $derived(
    blob.is_binary &&
      !isOldVersion &&
      (Boolean(blob.prefix_stamp) || (binaryFormat !== "archive" && binaryFormat !== "pdf")),
  );

  let lastRasterPath = untrack(() => filePath);
  $effect(() => {
    const next = filePath;
    if (next === lastRasterPath) return;
    lastRasterPath = next;
    untrack(() => {
      naturalWidth = null;
      naturalHeight = null;
      imageFit = true;
      imageZoom = 100;
    });
  });

  let imageSrc = $derived.by(() => {
    if (blob.base64) {
      return `data:${blob.mime};base64,${blob.base64}`;
    }
    // An old SVG, as an image: scripts and outside files stay out of it.
    if (isOldSvg && blob.text) return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(blob.text)}`;
    return null;
  });

  function onImageLoad(e: Event) {
    const img = e.target as HTMLImageElement;
    naturalWidth = img.naturalWidth;
    naturalHeight = img.naturalHeight;
  }
</script>

{#if isSvg}
  <!-- Interactive SVG Previewer & Split Source Editor -->
  <LazyMount
    load={loadSvgPreviewViewer}
    name="The SVG previewer"
    props={{
      filePath,
      blob,
      repoPathOverride: effectiveRepoPath,
      readOnly,
      folderMode,
      draftContent,
      dirty,
      onSave,
      onDraftChange,
      onRequestDiscard,
      revealTarget,
      revealScope,
      onSendSelectionToAgent,
    }}
  />
{:else if blob.is_image}
  <!-- Image Viewer Surface -->
  <div class="flex flex-col h-full bg-background font-sans text-xs min-h-0 select-none">
    <!-- Image Top Bar Controls -->
    <div class="relative shrink-0 select-none" data-tip-place="above">
      <div bind:this={imageBar} class="gp-header-scroll">
        <div class="flex items-center justify-between gap-2 px-3 py-2 min-w-max w-full">
      <div class="flex items-center gap-2 shrink-0">
        <ImageIcon size={13} class="text-info" />
        <span class="font-medium text-textPrimary">{blob.mime}</span>
        {#if naturalWidth && naturalHeight}
          <span class="text-faint">•</span>
          <span class="font-mono text-textMuted">{naturalWidth} × {naturalHeight} px</span>
        {/if}
      </div>

      <div class="flex items-center gap-2 shrink-0">
        <button
          type="button"
          onclick={() => { imageFit = true; imageZoom = 100; }}
          aria-pressed={imageFit}
          class="gp-btn text-meta {imageFit ? 'border-accent/65 bg-accent/15 text-accent' : ''}"
          data-size="sm"
        >
          <Maximize2 size={11} />
          <span>Fit screen</span>
        </button>

        <button
          type="button"
          onclick={() => { imageFit = false; imageZoom = 100; }}
          aria-pressed={!imageFit && imageZoom === 100}
          class="gp-btn text-meta {!imageFit && imageZoom === 100 ? 'border-accent/65 bg-accent/15 text-accent' : ''}"
          data-size="sm"
        >
          <span>1:1 actual</span>
        </button>

        <div class="flex items-center rounded-full border border-edge bg-surface px-1 gap-1">
          <button
            type="button"
            onclick={() => { imageFit = false; imageZoom = Math.max(25, imageZoom - 25); }}
            aria-label="Zoom out"
            class="gp-icon-btn text-xs"
            data-size="sm"
          >−</button>
          <span class="text-micro font-mono text-textMuted min-w-10 text-center">{imageZoom}%</span>
          <button
            type="button"
            onclick={() => { imageFit = false; imageZoom = Math.min(500, imageZoom + 25); }}
            aria-label="Zoom in"
            class="gp-icon-btn text-xs"
            data-size="sm"
          >+</button>
        </div>
      </div>
        </div>
      </div>
      <ScrollCue target={imageBar} axis="x" />
    </div>

    <!-- Image Canvas Area with Transparency Grid (`m-auto` keeps top-left reachable when zoomed) -->
    <div class="flex-1 min-h-0 flex p-8 overflow-auto gp-scroll bg-background/80 relative" data-raster-stage>
      <div
        class="m-auto shrink-0 rounded-xl border border-edgeStrong shadow-card p-2 bg-[radial-gradient(rgb(var(--c-border)/0.6)_1px,transparent_1px)] bg-size-[16px_16px] flex items-center justify-center {imageFit
          ? 'max-w-full max-h-full overflow-hidden'
          : ''}"
      >
        {#if imageSrc}
          <img
            src={imageSrc}
            alt={filePath}
            onload={onImageLoad}
            class="block rounded-lg {imageFit
              ? 'max-w-full max-h-[70vh] object-contain'
              : 'max-w-none'}"
            style={!imageFit ? `width: ${((naturalWidth || 400) * imageZoom) / 100}px;` : ""}
          />
        {/if}
      </div>
    </div>
  </div>
{:else if isMarkdown && !blob.is_binary}
  <!-- MarkDev Integrated Markdown Viewer -->
  <LazyMount
    load={loadMarkDevViewer}
    name="The Markdown reader"
    props={{
      filePath,
      blob,
      repoPathOverride: effectiveRepoPath,
      readOnly,
      folderMode,
      draftContent,
      dirty,
      onSave,
      onDraftChange,
      onRequestDiscard,
      revealTarget,
      revealScope,
      onSendSelectionToAgent,
      agentSend,
      onOpenLinkedFile,
    }}
  />
{:else if isHtml}
  <!-- Sandboxed Live HTML Viewer & Split Editor -->
  <LazyMount
    load={loadHtmlPreviewViewer}
    name="The HTML previewer"
    props={{
      filePath,
      blob,
      repoPathOverride: effectiveRepoPath,
      readOnly,
      folderMode,
      draftContent,
      dirty,
      onSave,
      onDraftChange,
      onRequestDiscard,
      revealTarget,
      revealScope,
      onSendSelectionToAgent,
    }}
  />
{:else if isAssetView}
  <!-- Audio, video, game files, archives and every other binary -->
  <LazyMount
    load={loadAssetViewer}
    name="The asset viewer"
    props={{
      filePath,
      blob,
      repoPath: effectiveRepoPath,
      folderMode,
      // Its one action opens the file by its repository path.
      readOnly: readOnly || folderMode,
    }}
  />
{:else if isBinaryView}
  <!-- Archives, PDF, and any binary as an old version had it -->
  <LazyMount
    load={loadBinaryFormatViewer}
    name="The binary file viewer"
    props={{
      format: binaryFormat,
      filePath,
      blob,
      repoPath: effectiveRepoPath,
      readOnly: readOnly || folderMode,
      folderMode,
    }}
  />
{:else if textFormat}
  <!-- Tables, JSON and notebooks, with the source editor one click away -->
  <LazyMount
    load={loadTextFormatViewer}
    name="The preview"
    props={{
      format: textFormat,
      filePath,
      blob,
      repoPath: effectiveRepoPath,
      readOnly,
      folderMode,
      draftContent,
      dirty,
      onSave,
      onDraftChange,
      onRequestDiscard,
      revealTarget,
      revealScope,
      onSendSelectionToAgent,
      agentSend,
    }}
  />
{:else}
  <!-- Default Code Viewer -->
  <CodeViewer
    repoPath={folderMode || (readOnly && !isOldVersion) ? null : effectiveRepoPath}
    {filePath}
    content={blob.text || ""}
    eol={blob.eol ?? null}
    invalidUtf8Bytes={blob.invalid_utf8_bytes ?? 0}
    diskBase={blob.disk_base ?? null}
    {readOnly}
    {draftContent}
    {dirty}
    {onSave}
    {onDraftChange}
    {onRequestDiscard}
    {revealTarget}
    {revealScope}
    {onSendSelectionToAgent}
    {agentSend}
    {revision}
    {previousRevision}
    {previousPath}
    {onOpenRevision}
  />
{/if}
