<script lang="ts">
  import { Check, ExternalLink, ImagePlus, ShieldCheck, Trash2 } from "@lucide/svelte";
  import { interfaceStore } from "../stores/interfaceStore";
  import { themeStore } from "../stores/themeStore";
  import { WALLPAPER_INTENSITY_RANGE, appearanceNotes, effectiveBackdrop } from "../ui/appearance/apply";
  import {
    BUILTIN_BACKDROPS,
    builtinBackdropUrl,
    type BackdropId,
    type BackdropTone,
  } from "../ui/appearance/backdrops";
  import {
    MAX_WALLPAPER_VIDEO_BYTES,
    WALLPAPER_ACCEPT,
    clearWallpaper,
    customWallpaper,
    saveWallpaper,
    updateWallpaperProvenance,
  } from "../ui/appearance/wallpaperStore";
  import { BUSY_LOAD, QUIET_LOAD, motionReasonText, wallpaperMotionState } from "../ui/appearance/wallpaperMotion";
  import SettingSegment from "./SettingSegment.svelte";
  import SettingToggle from "./SettingToggle.svelte";
  import Slider from "./Slider.svelte";

  /**
   * Settings -> Appearance -> Theme and wallpaper -> Wallpaper, right under the
   * presets, since a preset sets one too.
   *
   * The picture is drawn under the window material, in place of the desktop, so
   * it is only offered where that material exists (the catalog entry requires
   * `nativeMaterial`). "None" is the way to take any wallpaper away, a preset's
   * included. The reader's own image or video is kept in IndexedDB by
   * wallpaperStore.ts along with optional author/SPDX license provenance.
   */
  type BackdropFilter = "all" | BackdropTone;

  const FILTER_OPTIONS: readonly { value: BackdropFilter; label: string; title: string }[] = [
    { value: "all", label: "All", title: "Show all light and dark wallpapers" },
    { value: "light", label: "Light", title: "Show light-mode wallpapers" },
    { value: "dark", label: "Dark", title: "Show dark-mode wallpapers" },
  ];

  let picker = $state<HTMLInputElement>();
  let busy = $state(false);
  let failure = $state("");
  let backdropFilter = $state<BackdropFilter>("all");

  let editingProvenance = $state(false);
  let provenanceAuthor = $state("");
  let provenanceLicense = $state("");
  let provenanceSourceUrl = $state("");
  let provenanceStatus = $state("");

  const prefs = $derived($interfaceStore);
  const theme = $derived($themeStore);
  const activeBackdrop = $derived(effectiveBackdrop(prefs, theme));
  const custom = $derived($customWallpaper);
  const notes = $derived($appearanceNotes.filter((note) => note.id.startsWith("backdrop-")));
  const motion = $derived($wallpaperMotionState);
  const motionLine = $derived(prefs.wallpaperMotion && activeBackdrop !== "none" ? motionReasonText(motion) : null);
  const isVideo = $derived(custom.status === "ready" && custom.videoUrl !== null);

  const visibleBuiltins = $derived(
    backdropFilter === "all"
      ? BUILTIN_BACKDROPS
      : BUILTIN_BACKDROPS.filter((backdrop) => backdrop.tone === backdropFilter),
  );

  const activeBuiltin = $derived(
    BUILTIN_BACKDROPS.find((entry) => entry.id === activeBackdrop) ?? null,
  );

  function choose(id: BackdropId) {
    failure = "";
    interfaceStore.setBackdrop(id, theme);
  }

  function openProvenanceEditor() {
    provenanceStatus = "";
    if (custom.status === "ready" && custom.provenance) {
      provenanceAuthor = custom.provenance.author;
      provenanceLicense = custom.provenance.license;
      provenanceSourceUrl = custom.provenance.sourceUrl ?? "";
    } else {
      provenanceAuthor = "";
      provenanceLicense = "";
      provenanceSourceUrl = "";
    }
    editingProvenance = true;
  }

  async function saveProvenance(event: SubmitEvent) {
    event.preventDefault();
    failure = "";
    provenanceStatus = "";
    const result = await updateWallpaperProvenance({
      author: provenanceAuthor,
      license: provenanceLicense,
      sourceUrl: provenanceSourceUrl,
    });
    if (!result.ok) {
      failure = result.reason;
      return;
    }
    editingProvenance = false;
    provenanceStatus = "Saved wallpaper attribution.";
  }

  async function onPick(event: Event & { currentTarget: HTMLInputElement }) {
    const input = event.currentTarget;
    const file = input.files?.[0];
    // Let the same file be picked again after a fix.
    input.value = "";
    if (!file) return;
    failure = "";
    provenanceStatus = "";
    busy = true;
    try {
      const result = await saveWallpaper(file);
      if (result.ok) interfaceStore.setBackdrop("custom", theme);
      else failure = result.reason;
    } finally {
      busy = false;
    }
  }

  async function removeImage() {
    failure = "";
    provenanceStatus = "";
    editingProvenance = false;
    const result = await clearWallpaper();
    if (!result.ok) {
      failure = result.reason;
      return;
    }
    if (activeBackdrop === "custom") interfaceStore.setBackdrop("none", theme);
  }
</script>

<div class="flex flex-col gap-2.5" data-wallpaper-settings>
  <div class="flex flex-wrap items-center justify-between gap-2">
    <div class="text-meta font-medium text-textPrimary">Wallpaper</div>
    <div data-wallpaper-filter>
      <SettingSegment
        ariaLabel="Filter wallpapers by tone"
        size="sm"
        options={FILTER_OPTIONS}
        value={backdropFilter}
        onselect={(next) => (backdropFilter = next)}
      />
    </div>
  </div>

  <div class="grid grid-cols-3 gap-2 sm:grid-cols-4" role="group" aria-label="Wallpaper">
    <button
      type="button"
      class="flex flex-col gap-1 rounded-lg border p-1 text-left {activeBackdrop === 'none'
        ? 'border-accent bg-accent/10'
        : 'border-edge hover:bg-surfaceHover'}"
      aria-pressed={activeBackdrop === "none"}
      data-backdrop-option="none"
      onclick={() => choose("none")}
    >
      <span class="flex aspect-[16/10] w-full items-center justify-center rounded-md border border-dashed border-edge text-micro text-textMuted">
        None
      </span>
      <span class="flex items-center justify-between gap-1 px-0.5">
        <span class="truncate text-micro text-textPrimary">Desktop</span>
        {#if activeBackdrop === "none"}<Check size={11} class="shrink-0 text-accent" />{/if}
      </span>
    </button>

    {#each visibleBuiltins as backdrop (backdrop.id)}
      {@const picked = activeBackdrop === backdrop.id}
      <button
        type="button"
        class="flex flex-col gap-1 rounded-lg border p-1 text-left {picked
          ? 'border-accent bg-accent/10'
          : 'border-edge hover:bg-surfaceHover'}"
        aria-pressed={picked}
        title={backdrop.description}
        data-backdrop-option={backdrop.id}
        data-backdrop-tone={backdrop.tone}
        onclick={() => choose(backdrop.id)}
      >
        <img
          src={builtinBackdropUrl(backdrop.id)}
          alt=""
          class="aspect-[16/10] w-full rounded-md object-cover"
          loading="lazy"
          decoding="async"
        />
        <span class="flex items-center justify-between gap-1 px-0.5">
          <span class="truncate text-micro text-textPrimary">{backdrop.label}</span>
          {#if picked}<Check size={11} class="shrink-0 text-accent" />{/if}
        </span>
      </button>
    {/each}

    {#if custom.status === "ready"}
      {@const picked = activeBackdrop === "custom"}
      <button
        type="button"
        class="flex flex-col gap-1 rounded-lg border p-1 text-left {picked
          ? 'border-accent bg-accent/10'
          : 'border-edge hover:bg-surfaceHover'}"
        aria-pressed={picked}
        title={custom.name}
        data-backdrop-option="custom"
        onclick={() => choose("custom")}
      >
        <span class="relative block">
          <img src={custom.url} alt="" class="aspect-[16/10] w-full rounded-md object-cover" decoding="async" />
          <span class="absolute top-1 right-1 rounded-sm bg-black/60 px-1 text-micro text-white">Custom</span>
          {#if isVideo}
            <span class="absolute bottom-1 left-1 rounded-sm bg-black/60 px-1 text-micro text-white" data-custom-video-badge>Video</span>
          {/if}
        </span>
        <span class="flex items-center justify-between gap-1 px-0.5">
          <span class="truncate text-micro text-textPrimary">{custom.name}</span>
          {#if picked}<Check size={11} class="shrink-0 text-accent" />{/if}
        </span>
      </button>
    {/if}
  </div>

  <!-- Wallpaper Provenance Row -->
  <div
    class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-edge bg-surfaceHover/25 px-2.5 py-2 text-micro text-textMuted"
    data-wallpaper-provenance
  >
    <div class="flex min-w-0 flex-wrap items-center gap-1.5">
      <ShieldCheck size={14} class="shrink-0 text-accent" />
      <span class="font-medium text-textPrimary">Wallpaper Provenance:</span>
      {#if activeBuiltin}
        <span data-provenance-summary>
          {activeBuiltin.provenance.author} · {activeBuiltin.provenance.license} · First-party asset
        </span>
      {:else if activeBackdrop === "custom" && custom.status === "ready"}
        {#if custom.provenance}
          <span data-provenance-summary>
            {#if custom.provenance.author}{custom.provenance.author}{/if}
            {#if custom.provenance.author && custom.provenance.license} · {/if}
            {#if custom.provenance.license}
              <span class="rounded border border-edge px-1 py-0.5 text-textPrimary">{custom.provenance.license}</span>
            {/if}
          </span>
          {#if custom.provenance.sourceUrl}
            <a
              href={custom.provenance.sourceUrl}
              target="_blank"
              rel="noopener noreferrer"
              class="inline-flex items-center gap-0.5 text-accent hover:underline"
            >
              Source <ExternalLink size={10} />
            </a>
          {/if}
        {:else}
          <span data-provenance-summary>Custom upload · No attribution recorded</span>
        {/if}
      {:else}
        <span data-provenance-summary>System desktop · No wallpaper asset</span>
      {/if}
    </div>

    <div class="flex flex-wrap items-center gap-2">
      {#if custom.status === "ready"}
        <button
          type="button"
          class="text-micro font-medium text-accent hover:underline"
          data-edit-provenance
          onclick={openProvenanceEditor}
        >
          {custom.provenance ? "Edit attribution…" : "Add attribution…"}
        </button>
      {/if}
      <input
        bind:this={picker}
        type="file"
        accept={WALLPAPER_ACCEPT}
        hidden
        aria-label="Wallpaper image or video"
        data-wallpaper-input
        onchange={onPick}
      />
      <button
        type="button"
        class="gp-btn"
        data-variant="secondary"
        data-size="sm"
        disabled={busy}
        onclick={() => picker?.click()}
      >
        <ImagePlus size={12} />
        {busy ? "Preparing…" : custom.status === "ready" ? "Replace image or video…" : "Choose image or video…"}
      </button>
      {#if custom.status === "ready"}
        <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={removeImage}>
          <Trash2 size={12} />
          {isVideo ? "Remove video" : "Remove image"}
        </button>
      {/if}
    </div>
  </div>

  {#if editingProvenance && custom.status === "ready"}
    <form
      class="flex flex-col gap-2 rounded-lg border border-edge bg-surfaceHover/30 p-2.5"
      data-provenance-form
      onsubmit={saveProvenance}
    >
      <div class="text-micro font-medium text-textPrimary">Custom wallpaper attribution</div>
      <div class="grid grid-cols-1 gap-2 sm:grid-cols-3">
        <label class="flex flex-col gap-1 text-micro text-textMuted">
          <span>Author / Creator</span>
          <input
            type="text"
            class="gp-field h-7 px-2 text-micro"
            placeholder="e.g. Jane Doe"
            bind:value={provenanceAuthor}
            data-provenance-author
          />
        </label>
        <label class="flex flex-col gap-1 text-micro text-textMuted">
          <span>License (SPDX)</span>
          <input
            type="text"
            class="gp-field h-7 px-2 text-micro"
            placeholder="e.g. CC0-1.0, CC-BY-4.0"
            bind:value={provenanceLicense}
            data-provenance-license
          />
        </label>
        <label class="flex flex-col gap-1 text-micro text-textMuted">
          <span>Source URL (optional)</span>
          <input
            type="url"
            class="gp-field h-7 px-2 text-micro"
            placeholder="https://unsplash.com/…"
            bind:value={provenanceSourceUrl}
            data-provenance-url
          />
        </label>
      </div>
      <div class="flex items-center justify-end gap-2">
        <button
          type="button"
          class="gp-btn"
          data-variant="ghost"
          data-size="sm"
          onclick={() => (editingProvenance = false)}
        >
          Cancel
        </button>
        <button type="submit" class="gp-btn" data-variant="primary" data-size="sm" data-save-provenance>
          Save attribution
        </button>
      </div>
    </form>
  {/if}

  {#if provenanceStatus}
    <p class="text-micro text-textMuted" role="status">{provenanceStatus}</p>
  {/if}

  {#if failure}
    <div class="gp-notice" data-tone="danger" role="alert" data-wallpaper-failure>
      <div class="min-w-0 flex-1">{failure}</div>
    </div>
  {/if}
  {#if custom.status === "unavailable"}
    <p class="text-meta text-unknown" role="status">
      Your own image can't be stored here: {custom.reason} The built-in wallpapers still work.
    </p>
  {/if}
  {#each notes as note (note.id)}
    <p class="text-meta {note.tone === 'warn' ? 'text-warn' : 'text-textMuted'}" role="status" data-backdrop-note={note.id}>
      {note.text}
    </p>
  {/each}

  <div class="flex flex-col gap-1.5" data-wallpaper-intensity>
    <Slider
      label="Wallpaper intensity"
      value={prefs.wallpaperIntensity}
      min={WALLPAPER_INTENSITY_RANGE.min}
      max={WALLPAPER_INTENSITY_RANGE.max}
      step={0.05}
      disabled={activeBackdrop === "none"}
      format={(n) => `${Math.round(n * 100)}%`}
      oninput={(next) => interfaceStore.setWallpaperIntensity(next)}
    />
    <p class="text-micro text-textMuted">Lower fades the wallpaper into the theme's background color.</p>
  </div>

  <div class="flex flex-col gap-1.5" data-wallpaper-motion-setting>
    <SettingToggle
      label="Animate"
      description="Built-in wallpapers drift and glint, and a video plays, only while the Mac is plugged in and the system is quiet (load under {QUIET_LOAD} per core; it stops above {BUSY_LOAD}). Reduce Motion always keeps it still."
      ariaLabel="Animate the wallpaper when plugged in and the system is quiet"
      checked={prefs.wallpaperMotion}
      onchange={(next) => interfaceStore.setWallpaperMotion(next)}
    />
    {#if motionLine}
      <p
        class="text-meta {motion.play ? 'text-textPrimary' : 'text-textMuted'}"
        role="status"
        data-wallpaper-motion-status={motion.reason}
      >
        {motionLine}
      </p>
    {/if}
  </div>

  <p class="text-micro text-textMuted">
    Drawn behind the window in place of the desktop, under the same veil, so text stays as readable as over any
    desktop. An image is resized to at most 2560 pixels; a video (MP4, WebM or MOV, up to
    {MAX_WALLPAPER_VIDEO_BYTES / (1024 * 1024)} MB) plays muted and shows its first frame whenever it is still. Both are
    kept on this computer only.
  </p>
</div>
