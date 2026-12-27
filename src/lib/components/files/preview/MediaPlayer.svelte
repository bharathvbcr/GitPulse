<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /** Audio, video and fonts, from the bytes already loaded. */
  import { bytesFromBase64 } from "../../../files/hexDump";
  import { binaryPreviewMime } from "../../../files/preview/formats";

  let {
    format,
    filePath,
    base64,
  }: {
    format: "audio" | "video" | "font";
    filePath: string;
    base64: string;
  } = $props();

  const SAMPLE = "The quick brown fox jumps over the lazy dog";
  const SIZES = [12, 16, 24, 36, 56] as const;
  // By value: a parent update invalidates the props themselves, and restarting
  // here would stop what is playing.
  const kind = $derived(format);
  const data = $derived(base64);
  const mime = $derived(binaryPreviewMime(filePath));

  let source = $state<string | null>(null);
  let failed = $state(false);
  let sample = $state(SAMPLE);
  let family = $state<string | null>(null);

  // The object URL holds the whole file in memory until it is revoked.
  $effect(() => {
    if (kind === "font") return;
    const bytes = bytesFromBase64(data);
    failed = bytes === null;
    if (!bytes) return;
    const url = URL.createObjectURL(new Blob([bytes], { type: mime }));
    source = url;
    return () => {
      source = null;
      URL.revokeObjectURL(url);
    };
  });

  $effect(() => {
    if (kind !== "font") return;
    failed = false;
    let live = true;
    // A name of its own, so a repository font cannot restyle the app.
    const name = `waylode-preview-${crypto.randomUUID()}`;
    const face = new FontFace(name, `url(data:${mime};base64,${data})`);
    face.load().then(
      () => {
        if (!live) return;
        document.fonts.add(face);
        family = name;
      },
      () => {
        if (live) failed = true;
      },
    );
    return () => {
      live = false;
      family = null;
      document.fonts.delete(face);
    };
  });
</script>

{#if failed}
  <p class="p-6 text-center text-xs text-textPrimary" role="status" data-testid="media-failed">
    {format === "font" ? "This font can't be shown here." : "This file can't be played here."} The file may be damaged, or your
    system may not support its format.
  </p>
{:else if format === "font"}
  <div class="flex-1 min-h-0 overflow-auto gp-scroll px-4 pb-6 flex flex-col gap-4" data-testid="font-view">
    <input class="gp-field w-80 max-w-full shrink-0" data-size="sm" type="text" aria-label="Sample text" bind:value={sample} />
    {#if family}
      {#each SIZES as size (size)}
        <div class="min-w-0">
          <div class="text-micro text-faint">{size} px</div>
          <div class="text-textPrimary wrap-anywhere" style="font-family: '{family}'; font-size: {size}px; line-height: 1.3;">{sample || SAMPLE}</div>
        </div>
      {/each}
    {:else}
      <p class="text-textMuted text-xs" role="status">Reading the font…</p>
    {/if}
  </div>
{:else if source}
  <div class="flex-1 min-h-0 flex items-center justify-center p-6" data-testid="media-view">
    {#if format === "audio"}
      <audio controls src={source} class="w-full" onerror={() => (failed = true)}></audio>
    {:else}
      <!-- Justified: a repository file carries no caption track to offer. -->
      <!-- svelte-ignore a11y_media_has_caption -->
      <video controls src={source} class="max-w-full max-h-full rounded-lg" onerror={() => (failed = true)}></video>
    {/if}
  </div>
{/if}
