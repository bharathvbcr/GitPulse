<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script module lang="ts">
  let fontFamilies = 0;
</script>

<script lang="ts">
  /**
   * A binary file that is not a plain picture: what it is, the facts in its
   * header, the files inside it, and a player or preview where the WebView has
   * one. The hex dump is always a click away, and is what shows when nothing
   * about the file is known.
   *
   * The content never reaches the page as markup: it goes to a media element,
   * a canvas or a font face, under a MIME type the backend chose.
   */
  import { untrack } from "svelte";
  import Binary from "@lucide/svelte/icons/binary";
  import Box from "@lucide/svelte/icons/box";
  import ExternalLink from "@lucide/svelte/icons/external-link";
  import FileArchive from "@lucide/svelte/icons/file-archive";
  import FileText from "@lucide/svelte/icons/file-text";
  import Film from "@lucide/svelte/icons/film";
  import Gamepad2 from "@lucide/svelte/icons/gamepad-2";
  import ImageIcon from "@lucide/svelte/icons/image";
  import Music from "@lucide/svelte/icons/music";
  import Play from "@lucide/svelte/icons/play";
  import Type from "@lucide/svelte/icons/type";
  import { createAsyncGuard } from "../../async/guard";
  import { openInDefaultApp } from "../../desktop/openInShell";
  import {
    inspectAsset,
    listingSummary,
    previewPlan,
    readAssetBytes,
    readAssetModel,
    readAssetTexture,
    type AssetInspection,
    type AssetKind,
    type AssetPlace,
    type DecodedModel,
    type DecodedTexture,
  } from "../../files/assets";
  import { bytesFromBase64 } from "../../files/hexDump";
  import { isExplorerBrowseFolder } from "../../files/explorerFolder";
  import type { FileBlob } from "../../files/types";
  import { humanBytes } from "../../storage/format";
  import { repoStore } from "../../stores/repoStore";
  import { describeError } from "../../ui/copy/describeFailure";
  import ScrollCue from "../ScrollCue.svelte";
  import { fontSample, type FontSample } from "../../files/fontSample";
  import HexView from "./preview/HexView.svelte";
  import ModelCanvas from "./ModelCanvas.svelte";

  let {
    filePath,
    blob,
    repoPath,
    folderMode = false,
    readOnly = false,
  }: {
    filePath: string;
    blob: Pick<FileBlob, "base64" | "mime" | "disk_base" | "prefix_stamp">;
    repoPath: string | null;
    folderMode?: boolean;
    readOnly?: boolean;
  } = $props();

  const KIND_ICONS: Record<AssetKind, typeof Binary> = {
    audio: Music,
    video: Film,
    image: ImageIcon,
    texture: ImageIcon,
    model: Box,
    game: Gamepad2,
    font: Type,
    archive: FileArchive,
    document: FileText,
    program: Binary,
    data: Binary,
    unknown: Binary,
  };

  /** The dotted card a picture sits on, so transparency shows. */
  const STAGE =
    "w-fit max-w-full rounded-xl border border-edgeStrong shadow-card p-2 bg-[radial-gradient(rgb(var(--c-border)/0.6)_1px,transparent_1px)] bg-size-[16px_16px]";

  /** Content ready to show. `url` and `family` are released by `release`. */
  type Preview =
    | { kind: "audio" | "video" | "image"; url: string }
    | { kind: "texture"; texture: DecodedTexture }
    | { kind: "model"; model: DecodedModel }
    | { kind: "font"; family: string; face: FontFace; sample: FontSample };

  let bar: HTMLDivElement | undefined = $state();
  let stage: HTMLDivElement | undefined = $state();
  let asset = $state.raw<AssetInspection | null>(null);
  let inspectError = $state<string | null>(null);
  let preview = $state.raw<Preview | null>(null);
  let previewError = $state<string | null>(null);
  let loadingPreview = $state(false);
  let showHex = $state(false);
  let guard = createAsyncGuard();
  /** Aborted when the viewer moves on, so a preview not yet started never is. */
  let wanted = new AbortController();

  const plan = $derived(asset ? previewPlan(asset) : "none");
  const Icon = $derived(KIND_ICONS[asset?.kind ?? "unknown"]);
  const hexOnly = $derived(
    inspectError !== null || (asset !== null && asset.kind === "unknown"),
  );
  // By value, so a new blob of the same bytes keeps the reader's place in them.
  const base64 = $derived(blob.base64);
  const hexShown = $derived((hexOnly || showHex) && Boolean(base64));
  const hexBytes = $derived(hexShown && base64 ? bytesFromBase64(base64) : null);
  // What the content is, compared by value, so an unrelated refresh of the same
  // bytes does not stop what is playing.
  const version = $derived(blob.disk_base ?? blob.prefix_stamp ?? blob.base64);
  // Deriveds, because the props come through one spread object: read directly,
  // any new blob would re-run the effect below.
  const root = $derived(repoPath);
  const path = $derived(filePath);

  function release(shown: Preview | null) {
    if (!shown) return;
    if (shown.kind === "font") document.fonts.delete(shown.face);
    else if ("url" in shown) URL.revokeObjectURL(shown.url);
  }

  async function buildPreview(place: AssetPlace, found: AssetInspection): Promise<Preview | null> {
    const { signal } = wanted;
    switch (found.preview) {
      case "none":
        return null;
      case "texture":
        return { kind: "texture", texture: await readAssetTexture(place, signal) };
      case "model":
        return { kind: "model", model: await readAssetModel(place, signal) };
      case "font": {
        const family = `gp-asset-font-${++fontFamilies}`;
        const face = new FontFace(family, await readAssetBytes(place, signal));
        await face.load();
        return { kind: "font", family, face, sample: { title: null, lines: [] } };
      }
      default: {
        const bytes = await readAssetBytes(place, signal);
        const url = URL.createObjectURL(new Blob([bytes], { type: found.mime }));
        return { kind: found.preview, url };
      }
    }
  }

  async function loadPreview(place: AssetPlace, found: AssetInspection) {
    const mine = guard;
    loadingPreview = true;
    previewError = null;
    try {
      const built = await buildPreview(place, found);
      if (!mine.isLive()) {
        release(built);
        return;
      }
      if (built?.kind === "font") {
        document.fonts.add(built.face);
        built.sample = fontSample(built.family);
      }
      preview = built;
    } catch (err) {
      if (mine.isLive()) {
        previewError =
          found.preview === "font"
            ? "Couldn't load this font for a preview."
            : describeError(err, "repo");
      }
    } finally {
      if (mine.isLive()) loadingPreview = false;
    }
  }

  function placeOf(at: string, file: string): AssetPlace {
    return { root: at, path: file, folder: folderMode || isExplorerBrowseFolder(at) };
  }

  $effect(() => {
    const openRoot = root;
    const openPath = path;
    void version;
    return untrack(() => {
      const mine = createAsyncGuard();
      guard = mine;
      const abort = new AbortController();
      wanted = abort;
      asset = null;
      inspectError = null;
      previewError = null;
      loadingPreview = false;
      showHex = false;
      if (!openRoot) {
        inspectError = "No repository is open.";
        return;
      }
      const place = placeOf(openRoot, openPath);
      void inspectAsset(place).then(
        (found) => {
          if (!mine.isLive()) return;
          asset = found;
          if (previewPlan(found) === "auto") void loadPreview(place, found);
        },
        (err) => {
          if (mine.isLive()) inspectError = describeError(err, "repo");
        },
      );
      return () => {
        mine.cancel();
        abort.abort();
        release(preview);
        preview = null;
      };
    });
  });

  /**
   * `url` names the element that failed. A picture's error can arrive after
   * the viewer has moved to another file, whose preview must survive it.
   */
  function mediaFailed(url: string) {
    if (!preview || !("url" in preview) || preview.url !== url) return;
    const what = asset?.format ?? "file";
    previewError = `This system cannot play or show this ${what}.`;
    release(preview);
    preview = null;
  }

  function modelFailed(shown: Preview) {
    if (preview !== shown) return;
    previewError = "This system cannot draw 3D models.";
    preview = null;
  }

  /**
   * Pauses a player nobody can see: the hex dump, another view or the expanded
   * dock hides it without removing it, and it would play on with no control to
   * stop it. `timeupdate` runs a few times a second, and only while playing.
   */
  function pauseUnseen(event: Event) {
    const player = event.currentTarget as HTMLMediaElement;
    // Missing before Safari 17.4, where a hidden player plays on.
    if (player.checkVisibility?.({ visibilityProperty: true }) === false) player.pause();
  }

  function loadOnRequest(found: AssetInspection) {
    if (!repoPath) return;
    // The button is about to go, and focus would go with it.
    stage?.focus();
    void loadPreview(placeOf(repoPath, filePath), found);
  }

  function draw(canvas: HTMLCanvasElement, texture: DecodedTexture) {
    canvas
      .getContext("2d")
      ?.putImageData(new ImageData(texture.rgba, texture.width, texture.height), 0, 0);
  }

  function openExternally() {
    if (!repoPath) return;
    void openInDefaultApp(repoPath, filePath).catch((err) =>
      repoStore.setError(describeError(err, "repo")),
    );
  }
</script>

<div
  class="flex flex-col h-full bg-background font-sans text-xs min-h-0"
  data-testid="asset-viewer"
  data-asset-kind={asset?.kind ?? null}
>
  <div class="relative shrink-0 select-none" data-tip-place="above">
    <div bind:this={bar} class="gp-header-scroll">
      <div class="flex items-center justify-between gap-2 px-3 py-2 min-w-max w-full">
        <div class="flex items-center gap-2 shrink-0">
          <Icon size={13} class={hexOnly ? "text-warn" : "text-info"} />
          <span class="font-semibold text-textPrimary">{asset?.format ?? "Binary file"}</span>
          {#if asset}
            <span class="text-faint">•</span>
            <span class="font-mono text-textMuted">{humanBytes(asset.size_bytes)}</span>
          {/if}
          <span class="text-faint">•</span>
          <span class="font-mono text-textMuted">{asset?.mime ?? blob.mime}</span>
        </div>
        <div class="flex items-center gap-2 shrink-0">
          {#if !hexOnly && blob.base64}
            <button
              type="button"
              onclick={() => (showHex = !showHex)}
              aria-pressed={showHex}
              class="gp-btn text-meta {showHex ? 'border-accent/65 bg-accent/15 text-accent' : ''}"
              data-size="sm"
            >
              <Binary size={12} />
              <span>Hex</span>
            </button>
          {/if}
          {#if !readOnly}
            <button type="button" onclick={openExternally} class="gp-btn text-meta" data-size="sm">
              <ExternalLink size={12} />
              <span>Open in external app</span>
            </button>
          {/if}
        </div>
      </div>
    </div>
    <ScrollCue target={bar} axis="x" />
  </div>

  <div
    class="{hexShown ? 'shrink-0 max-h-1/2' : 'flex-1'} min-h-0 p-4 overflow-auto gp-scroll space-y-4"
    hidden={hexShown && !inspectError && preview?.kind !== "audio"}
  >
    {#if inspectError}
      <p role="alert" class="text-danger">{inspectError}</p>
    {/if}

    <!-- Hidden behind the hex dump, not removed, so playback keeps its place.
         A sound stays in view with its controls. -->
    <div
      bind:this={stage}
      tabindex="-1"
      hidden={!asset || (showHex && preview?.kind !== "audio")}
      class="outline-none"
      data-testid="asset-stage"
    >
      {#if preview?.kind === "audio"}
        <audio
          controls
          preload="metadata"
          ontimeupdate={pauseUnseen}
          src={preview.url}
          onerror={(event) => mediaFailed((event.currentTarget as HTMLMediaElement).src)}
          aria-label={filePath}
          class="w-full max-w-2xl"
          data-testid="asset-audio"
        ></audio>
      {:else if preview?.kind === "video"}
        <!-- Justified: this plays a file from the repository, which brings no caption track. -->
        <!-- svelte-ignore a11y_media_has_caption -->
        <video
          controls
          playsinline
          preload="metadata"
          ontimeupdate={pauseUnseen}
          src={preview.url}
          onerror={(event) => mediaFailed((event.currentTarget as HTMLMediaElement).src)}
          aria-label={filePath}
          class="max-w-full max-h-[60vh] rounded-lg"
          data-testid="asset-video"
        ></video>
      {:else if preview?.kind === "image"}
        <div class={STAGE}>
          <img
            src={preview.url}
            alt={filePath}
            onerror={(event) => mediaFailed((event.currentTarget as HTMLImageElement).src)}
            class="block max-w-full max-h-[60vh] object-contain rounded-lg"
            data-testid="asset-image"
          />
        </div>
      {:else if preview?.kind === "texture"}
        {@const texture = preview.texture}
        <div class={STAGE}>
          {#key texture}
            <canvas
              width={texture.width}
              height={texture.height}
              aria-label={filePath}
              class="block max-w-full max-h-[60vh] object-contain"
              data-testid="asset-texture"
              {@attach (canvas) => draw(canvas, texture)}
            ></canvas>
          {/key}
        </div>
      {:else if preview?.kind === "model"}
        {@const shown = preview}
        {#key shown}
          <ModelCanvas model={shown.model} label={filePath} onfail={() => modelFailed(shown)} />
        {/key}
      {:else if preview?.kind === "font" && preview.sample.lines.length === 0}
        <p class="text-textMuted" data-testid="asset-font-no-latin">
          This font has no Latin letters or digits, so there is no sample to show.
        </p>
      {:else if preview?.kind === "font"}
        <div
          class="space-y-2 text-textPrimary break-words"
          style:font-family={preview.family}
          data-testid="asset-font"
        >
          {#if preview.sample.title}
            <p class="text-lg font-semibold">{preview.sample.title}</p>
          {/if}
          {#each preview.sample.lines as line (line)}
            <p class="text-lg">{line}</p>
          {/each}
        </div>
      {:else if loadingPreview}
        <p class="text-textMuted" role="status">Loading preview…</p>
      {:else if previewError}
        <p class="text-warn" role="status" data-testid="asset-preview-error">{previewError}</p>
      {:else if asset && plan === "ask" && repoPath}
        <button
          type="button"
          class="gp-btn text-meta"
          data-size="sm"
          onclick={() => asset && loadOnRequest(asset)}
        >
          <Play size={12} />
          <span>Load preview ({humanBytes(asset.size_bytes)})</span>
        </button>
      {:else if plan === "too_large"}
        <p class="text-textMuted">Too large to preview here.</p>
      {/if}
    </div>

    {#if asset && !showHex}
      {#if asset.facts.length > 0}
        <dl
          class="grid grid-cols-[max-content_1fr] gap-x-4 gap-y-1 text-meta select-text"
          data-testid="asset-facts"
        >
          {#each asset.facts as fact, i (i)}
            <dt class="text-textMuted">{fact.label}</dt>
            <dd class="text-textPrimary break-words min-w-0">{fact.value}</dd>
          {/each}
        </dl>
      {/if}

      {#if asset.listing}
        <section aria-label="Contents" class="space-y-1" data-testid="asset-listing">
          <p class="text-textMuted">{listingSummary(asset.listing)}</p>
          <ul class="font-mono text-meta leading-5 select-text">
            {#each asset.listing.entries as entry, i (i)}
              <li class="flex items-baseline gap-4 hover:bg-surface/60">
                <span class="flex-1 min-w-0 break-all text-textPrimary">{entry.name}</span>
                {#if entry.size_bytes !== null}
                  <span class="shrink-0 text-textMuted">{humanBytes(entry.size_bytes)}</span>
                {/if}
              </li>
            {/each}
          </ul>
        </section>
      {/if}
    {/if}
  </div>

  {#if hexBytes}
    {#if blob.prefix_stamp}
      <p class="shrink-0 px-3 pb-1.5 text-meta text-textMuted">
        This file is large. Only its first {humanBytes(hexBytes.length)} are shown.
      </p>
    {/if}
    <HexView bytes={hexBytes} name={filePath} />
  {/if}
</div>
