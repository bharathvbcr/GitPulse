<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script module lang="ts">
  // Each viewer stays deferred in a chunk of its own until opened. Module
  // scope: the loader identity is LazyMount's cache key.
  export const loadArchive = () => import("./ArchiveView.svelte");
  export const loadMedia = () => import("./MediaPlayer.svelte");
  export const loadHex = () => import("./HexView.svelte");
</script>

<script lang="ts">
  /**
   * Any file that is not text. Formats with a viewer open in it, with the
   * bytes one click away; everything else opens on the bytes.
   */
  import Binary from "@lucide/svelte/icons/binary";
  import ExternalLink from "@lucide/svelte/icons/external-link";
  import { openInDefaultApp } from "../../../desktop/openInShell";
  import { bytesFromBase64 } from "../../../files/hexDump";
  import { binaryPreviewMime, type BinaryPreviewFormat } from "../../../files/preview/formats";
  import { pdfPageCount } from "../../../files/preview/pdfInfo";
  import { formatBytes } from "../../../mavi/attachments";
  import { repoStore } from "../../../stores/repoStore";
  import { describeError } from "../../../ui/copy/describeFailure";
  import LazyMount from "../../LazyMount.svelte";
  import ScrollCue from "../../ScrollCue.svelte";

  let {
    format,
    filePath,
    blob,
    repoPath = null,
    readOnly = false,
    folderMode = false,
  }: {
    format: BinaryPreviewFormat | null;
    filePath: string;
    blob: {
      mime: string;
      text?: string | null;
      base64?: string | null;
      invalid_utf8_bytes?: number;
      disk_base?: string | null;
    };
    repoPath?: string | null;
    readOnly?: boolean;
    folderMode?: boolean;
  } = $props();

  const NAMES: Record<BinaryPreviewFormat, string> = {
    archive: "Contents",
    audio: "Audio",
    video: "Video",
    font: "Font",
    pdf: "Details",
  };

  // A PDF with no NUL byte arrives as text. Its bytes are only known when the
  // text is a faithful copy of them.
  // The two strings are deriveds so a new blob object with the same content is not decoded again.
  const base64 = $derived(blob.base64 ?? null);
  const faithfulText = $derived(blob.invalid_utf8_bytes ? null : (blob.text ?? null));
  const bytes = $derived.by(() => {
    if (base64 !== null) return bytesFromBase64(base64);
    return faithfulText !== null ? new TextEncoder().encode(faithfulText) : null;
  });
  const pages = $derived(format === "pdf" && bytes ? pdfPageCount(bytes) : null);

  let bar: HTMLDivElement | undefined = $state();
  let bytesFor = $state<string | null>(null);
  const fileKey = $derived(`${repoPath ?? ""}\0${filePath}`);
  const showBytes = $derived(format === null || bytesFor === fileKey);

  function openOutside() {
    if (!repoPath) return;
    void openInDefaultApp(repoPath, filePath).catch((err) => repoStore.setError(describeError(err, "repo")));
  }
</script>

{#snippet openButton()}
  {#if !readOnly}
    <button type="button" class="gp-btn text-meta" data-size="sm" onclick={openOutside}>
      <ExternalLink size={12} />
      <span>Open in default app</span>
    </button>
  {/if}
{/snippet}

<div class="flex flex-col h-full w-full min-h-0 min-w-0 bg-background font-sans text-xs" data-testid="binary-format-viewer" data-format={format ?? "binary"}>
  <div class="relative shrink-0 select-none" data-tip-place="above" data-preview-toolbar>
    <div bind:this={bar} class="gp-header-scroll">
      <div class="flex items-center gap-2 px-3 py-2 min-w-max w-full">
        {#if format}
          <div class="gp-segmented" role="group" aria-label="View mode">
            <button type="button" class="gp-seg-btn" aria-pressed={!showBytes} data-active={!showBytes} onclick={() => (bytesFor = null)}>{NAMES[format]}</button>
            <button type="button" class="gp-seg-btn" aria-pressed={showBytes} data-active={showBytes} onclick={() => (bytesFor = fileKey)}>Bytes</button>
          </div>
        {:else}
          <Binary size={13} class="text-warn" />
          <span class="font-semibold text-textPrimary">Binary file</span>
        {/if}
        <span class="font-mono text-textMuted">{format ? binaryPreviewMime(filePath) : blob.mime}</span>
        {#if bytes}
          <span class="text-textMuted tabular-nums" data-testid="binary-size">{formatBytes(bytes.length)} ({bytes.length.toLocaleString()} bytes)</span>
        {/if}
        <div class="ml-auto">{@render openButton()}</div>
      </div>
    </div>
    <ScrollCue target={bar} axis="x" />
  </div>

  {#if showBytes}
    {#if bytes}
      <LazyMount load={loadHex} name="The bytes view" props={{ bytes, name: filePath }} />
    {:else}
      <p class="p-6 text-center text-textPrimary" role="status" data-testid="bytes-unavailable">
        The bytes of this file aren't available here{blob.invalid_utf8_bytes ? ", because it was read as text and some of it is not text" : ""}.
      </p>
    {/if}
  {:else if format === "archive"}
    <LazyMount
      load={loadArchive}
      name="The archive view"
      props={{
        filePath,
        repoPath,
        folderMode,
        version: blob.disk_base ?? blob.base64 ?? "",
        onOpenSource: () => (bytesFor = fileKey),
      }}
    />
  {:else if format === "pdf"}
    <div class="flex-1 min-h-0 flex items-center justify-center p-6" data-testid="pdf-card">
      <div class="gp-card rounded-2xl px-8 py-6 flex flex-col items-center gap-3 text-center">
        <p class="font-semibold text-textPrimary">PDF document</p>
        <p class="text-meta text-textMuted">
          {bytes ? formatBytes(bytes.length) : "Size not known"}{pages !== null ? `, ${pages.toLocaleString()} ${pages === 1 ? "page" : "pages"}` : ""}
        </p>
        <p class="text-meta text-textMuted">PDF pages aren't shown here.</p>
        {@render openButton()}
      </div>
    </div>
  {:else if format && blob.base64}
    <LazyMount load={loadMedia} name="The media viewer" props={{ format, filePath, base64: blob.base64 }} />
  {/if}
</div>
