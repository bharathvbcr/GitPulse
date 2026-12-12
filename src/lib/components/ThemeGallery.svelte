<script lang="ts">
  import {
    Calendar,
    Check,
    CheckCircle2,
    ChevronDown,
    Download,
    HardDrive,
    Moon,
    ShieldCheck,
    Sun,
    Sunrise,
    Sunset,
    X,
  } from "@lucide/svelte";
  import { interfaceStore } from "../stores/interfaceStore";
  import {
    CITY_LATITUDE_PRESETS,
    formatPhaseHour,
    resolveDiurnalHours,
    themeStore,
    type DiurnalPhase,
  } from "../stores/themeStore";
  import {
    ATMOSPHERE_PACKS,
    downloadAtmospherePack,
    isWithinFestiveWindow,
    packFallbackBackdropUrl,
    type AtmospherePack,
  } from "../ui/appearance/atmospherePacks";
  import { BUILTIN_BACKDROPS, builtinBackdropUrl, isBuiltinBackdrop } from "../ui/appearance/backdrops";
  import { derivedPalette, measureFloor, worstContrast } from "../ui/appearance/materialModel";
  import { THEME_PRESETS, sameTheme, type ThemePreset } from "../ui/appearance/presets";
  import {
    DIURNAL_PHASES,
    resolveThemePhase,
    type ThemePhaseDefinition,
  } from "../ui/appearance/themeSchema";
  import {
    cachedPackSummaries,
    clearAllPackAssets,
    customWallpaper,
    formatPackBytes,
    packBackdropUrls,
  } from "../ui/appearance/wallpaperStore";
  import { deriveTokens, SHIPPED_CONTRAST } from "../ui/color/derive";
  import { parseHex } from "../ui/color/oklch";
  import ThemeTile from "./ThemeTile.svelte";

  type GalleryTab = "featured" | "seasonal" | "diurnal" | "festive" | "installed" | "presets";

  const GALLERY_TABS: readonly { readonly id: GalleryTab; readonly label: string }[] = [
    { id: "featured", label: "Featured" },
    { id: "seasonal", label: "Seasonal" },
    { id: "diurnal", label: "Diurnal" },
    { id: "festive", label: "Festive" },
    { id: "installed", label: "Installed" },
    { id: "presets", label: "Presets" },
  ];

  const PHASE_META: Readonly<Record<DiurnalPhase, { readonly label: string }>> = {
    dawn: { label: "Dawn" },
    day: { label: "Day" },
    dusk: { label: "Dusk" },
    night: { label: "Night" },
  };

  const { diurnalSchedule, effectiveDiurnalPhase, previewPhase } = themeStore;
  const prefs = $derived($interfaceStore);
  const theme = $derived($themeStore);
  const active = $derived(prefs.customTheme);
  const custom = $derived($customWallpaper);
  const packUrls = $derived($packBackdropUrls);
  const cachedPacks = $derived($cachedPackSummaries);
  const schedule = $derived($diurnalSchedule);
  const effectivePhase = $derived($effectiveDiurnalPhase);
  const previewPhaseOverride = $derived($previewPhase);

  let activeTab = $state<GalleryTab>("featured");
  let scheduleOpen = $state(false);
  let downloadingPackId = $state<string | null>(null);
  let customLatitudeDraft = $state("47.61");
  let status = $state("");

  const cachedPackIds = $derived(new Set(cachedPacks.map((entry) => entry.packId)));
  const totalCachedBytes = $derived(cachedPacks.reduce((sum, entry) => sum + entry.totalBytes, 0));

  const activePack = $derived.by((): AtmospherePack => {
    if (active?.phases) {
      const match = ATMOSPHERE_PACKS.find((pack) => sameTheme(active, pack.theme));
      if (match) return match;
    }
    return ATMOSPHERE_PACKS[0];
  });

  const isPackApplied = $derived(
    active !== null && ATMOSPHERE_PACKS.some((pack) => sameTheme(active, pack.theme)),
  );

  const activePhaseHours = $derived(resolveDiurnalHours(new Date(), schedule));

  const scheduleSummaryLabel = $derived.by(() => {
    if (schedule.mode === "solar") {
      const city = CITY_LATITUDE_PRESETS.find((c) => c.id === schedule.cityId);
      if (city) return `Solar schedule: ${city.label} (Auto sunrise/sunset)`;
      if (schedule.latitude !== null) {
        const hemi = schedule.latitude >= 0 ? "N" : "S";
        return `Solar schedule: ${Math.abs(schedule.latitude).toFixed(1)}°${hemi}`;
      }
    }
    return `Manual schedule: ${formatPhaseHour(schedule.hours.dawn)}–${formatPhaseHour(schedule.hours.night)}`;
  });

  const activePhaseDef = $derived.by((): ThemePhaseDefinition => {
    const resolved = resolveThemePhase(activePack.theme, effectivePhase);
    return {
      appearance: resolved.appearance,
      colors: resolved.colors,
      field: resolved.field,
      backdropRef: resolved.backdropRef,
      provenance: resolved.provenance,
    };
  });

  const activePreviewBackdrop = $derived.by(() => {
    const ref = activePhaseDef.backdropRef;
    if (ref && packUrls[ref]) return packUrls[ref];
    return packFallbackBackdropUrl(activePack.id, effectivePhase);
  });

  /** Live contrast verification for the currently scrubbed phase via `deriveTokens` + `materialModel.ts`. */
  const activePhaseVerification = $derived.by(() => {
    const derivedRes = deriveTokens(
      {
        base: activePhaseDef.colors.base,
        accent: activePhaseDef.colors.accent,
        contrast: activePhaseDef.colors.contrast ?? SHIPPED_CONTRAST,
      },
      activePhaseDef.appearance,
    );
    if (!derivedRes.ok) {
      return {
        passes: false,
        ratio: 0,
        bg: activePhaseDef.colors.base,
        surface: activePhaseDef.colors.base,
        text: "#ffffff",
        accent: activePhaseDef.colors.accent,
      };
    }
    const blobs = (activePhaseDef.field?.hues ?? ["#1e3a8a", "#0369a1", "#0f172a", "#0c4a6e"]).map(
      (hex) => parseHex(hex) ?? ([15, 23, 42] as [number, number, number]),
    );
    const palette = derivedPalette(activePhaseDef.appearance, derivedRes.tokens, {
      blobs,
      gain: (activePhaseDef.appearance === "dark" ? 1 : 0.5) * (activePhaseDef.field?.gain ?? 0.5),
    });
    const floor = measureFloor(activePhaseDef.appearance, palette).floor;
    const textWorst = worstContrast(activePhaseDef.appearance, floor, palette.text, palette).ratio;
    const mutedWorst = worstContrast(activePhaseDef.appearance, floor, palette.textMuted, palette).ratio;
    const minRatio = Math.min(textWorst, mutedWorst);
    return {
      passes: minRatio >= 4.5,
      ratio: minRatio,
      bg: `rgb(${derivedRes.tokens["--c-bg"]})`,
      surface: `rgb(${derivedRes.tokens["--c-surface"]})`,
      text: `rgb(${derivedRes.tokens["--c-text"]})`,
      accent: `rgb(${derivedRes.tokens["--c-accent"]})`,
    };
  });

  const visiblePacks = $derived.by(() => {
    const today = new Date();
    switch (activeTab) {
      case "featured":
        return ATMOSPHERE_PACKS.filter((p) => p.featured);
      case "seasonal":
        return ATMOSPHERE_PACKS.filter((p) => p.category === "seasonal");
      case "diurnal":
        return ATMOSPHERE_PACKS.filter((p) => p.category === "diurnal" || p.theme.phases !== undefined);
      case "festive":
        return ATMOSPHERE_PACKS.filter((p) => p.category === "festive" || p.festiveWindow !== undefined);
      case "installed":
        return ATMOSPHERE_PACKS.filter((p) => cachedPackIds.has(p.id));
      default:
        return ATMOSPHERE_PACKS.filter((p) =>
          prefs.festiveCalendarEnabled && p.festiveWindow ? isWithinFestiveWindow(p.festiveWindow, today) : true,
        );
    }
  });

  const wallpaperName = $derived.by(() => {
    if (prefs.backdrop === "none") return null;
    if (prefs.backdrop === "custom") return custom.status === "ready" ? custom.name : "your image";
    return BUILTIN_BACKDROPS.find((entry) => entry.id === prefs.backdrop)?.label ?? null;
  });

  function packThumbUrl(pack: AtmospherePack, phase: DiurnalPhase): string {
    const ref = `pack:${pack.id}/${phase}`;
    return packUrls[ref] ?? packFallbackBackdropUrl(pack.id, phase);
  }

  function packCachedBytes(packId: string): number | null {
    const found = cachedPacks.find((entry) => entry.packId === packId);
    return found ? found.totalBytes : null;
  }

  function apply(preset: ThemePreset) {
    themeStore.setPreviewPhase(null);
    interfaceStore.applyPreset(preset);
    status = `Applied “${preset.label}”.`;
  }

  function applyPack(pack: AtmospherePack) {
    interfaceStore.applyAtmospherePack(pack);
    const phase = resolveThemePhase(pack.theme, effectivePhase);
    themeStore.setTheme(phase.appearance);
    status = cachedPackIds.has(pack.id)
      ? `Applied “${pack.label}” (${PHASE_META[effectivePhase].label} phase).`
      : `Applied “${pack.label}” with offline procedural fallback.`;
  }

  async function downloadPack(pack: AtmospherePack) {
    if (downloadingPackId !== null) return;
    downloadingPackId = pack.id;
    status = `Verifying and downloading “${pack.label}”…`;
    try {
      const result = await downloadAtmospherePack(pack.id);
      if (result.ok) {
        status = `Cached “${pack.label}” (${formatPackBytes(result.totalBytes)}, SHA-256 & ${pack.provenance.license} verified).`;
      } else {
        status = `Couldn't download “${pack.label}”: ${result.reason}`;
      }
    } finally {
      downloadingPackId = null;
    }
  }

  function scrubPhase(phase: DiurnalPhase) {
    themeStore.setPreviewPhase(phase);
    if (isPackApplied) {
      const resolved = resolveThemePhase(activePack.theme, phase);
      themeStore.setTheme(resolved.appearance);
    }
  }

  function resetToLivePhase() {
    themeStore.setPreviewPhase(null);
    status = "Returned to live diurnal schedule.";
  }

  function applyCustomLatitude() {
    const parsed = Number.parseFloat(customLatitudeDraft);
    if (!Number.isFinite(parsed) || parsed < -66 || parsed > 66) {
      status = "Enter a manual latitude between -66 and 66 degrees.";
      return;
    }
    themeStore.setCustomLatitude(parsed);
    scheduleOpen = false;
    status = `Solar schedule updated for latitude ${parsed.toFixed(2)}°.`;
  }

  function clear() {
    if (active === null) return;
    const name = active.name;
    themeStore.setPreviewPhase(null);
    interfaceStore.clearTheme();
    status = `Removed “${name}”. Back to the default palette.`;
  }

  async function clearPackCache() {
    const result = await clearAllPackAssets();
    if (result.ok) {
      status = "Cleared all cached atmosphere packs.";
    } else {
      status = result.reason;
    }
  }

  function focusAttribution() {
    if (typeof document === "undefined") return;
    const el = document.getElementById("cached-pack-attribution");
    el?.scrollIntoView({ behavior: "smooth", block: "nearest" });
  }
</script>

<div class="flex flex-col gap-4" data-theme-gallery>
  <!-- What draws now, and the one way back from it. -->
  <div
    class="flex items-center justify-between gap-2 rounded-lg border border-edge px-2.5 py-2 text-meta"
    data-current-look
    data-theme-active={active ? active.name : undefined}
  >
    <span class="min-w-0 text-textPrimary">
      {#if active}
        Using “{active.name}”{#if wallpaperName}<span class="text-textMuted"> with the {wallpaperName} wallpaper</span>{/if}
        {#if !active.phases && active.appearance !== theme}
          <span class="block text-micro text-textMuted">
            It draws in {active.appearance} mode, so this {theme} window uses the default palette.
          </span>
        {/if}
      {:else}
        Default palette{#if wallpaperName}<span class="text-textMuted"> with the {wallpaperName} wallpaper</span>{/if}
      {/if}
    </span>
    {#if active}
      <button
        type="button"
        class="gp-btn shrink-0"
        data-variant="secondary"
        data-size="sm"
        data-clear-theme
        onclick={clear}
      >
        <X size={12} />
        Remove theme
      </button>
    {/if}
  </div>

  <!-- Atmosphere Studio: Active Diurnal Pack Preview Card -->
  <section
    class="flex flex-col gap-3 rounded-xl border border-edge bg-surface/60 p-3"
    data-atmosphere-studio-preview
  >
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="flex items-center gap-2">
        <span class="h-2 w-2 rounded-full bg-accent" aria-hidden="true"></span>
        <span class="text-meta font-semibold text-textPrimary">
          {isPackApplied ? "Active Diurnal Pack" : "Diurnal Pack Preview"}: {activePack.label}
        </span>
      </div>
      <button
        type="button"
        class="inline-flex h-7 items-center gap-1.5 rounded-full border border-edge bg-surface px-2.5 text-micro font-medium text-textPrimary transition-colors hover:border-accent"
        aria-expanded={scheduleOpen}
        data-solar-schedule-trigger
        onclick={() => (scheduleOpen = !scheduleOpen)}
      >
        <Sunrise size={13} class="text-accent" />
        <span>{scheduleSummaryLabel}</span>
        <ChevronDown size={13} class="text-textMuted" />
      </button>
    </div>

    {#if scheduleOpen}
      <div
        class="flex flex-col gap-2.5 rounded-lg border border-edge bg-surface p-2.5 text-micro"
        data-solar-schedule-panel
      >
        <div class="flex flex-wrap items-center justify-between gap-2">
          <span class="font-medium text-textPrimary">Manual Solar City Presets (no GPS or IP lookup)</span>
          <div class="flex items-center gap-1">
            <button
              type="button"
              class="rounded-md border px-2 py-0.5 {schedule.mode === 'solar'
                ? 'border-accent bg-accent/10 text-accent'
                : 'border-edge text-textMuted hover:text-textPrimary'}"
              onclick={() => themeStore.setCityPreset(schedule.cityId ?? "seattle")}
            >
              Solar
            </button>
            <button
              type="button"
              class="rounded-md border px-2 py-0.5 {schedule.mode === 'manual-hours'
                ? 'border-accent bg-accent/10 text-accent'
                : 'border-edge text-textMuted hover:text-textPrimary'}"
              onclick={() => themeStore.setManualHours(schedule.hours)}
            >
              Manual hours
            </button>
          </div>
        </div>

        {#if schedule.mode === "solar"}
          <div class="flex flex-wrap gap-1.5">
            {#each CITY_LATITUDE_PRESETS as city (city.id)}
              <button
                type="button"
                class="rounded-md border px-2 py-1 transition-colors {schedule.cityId === city.id
                  ? 'border-accent bg-accent/15 font-medium text-accent'
                  : 'border-edge text-textMuted hover:bg-surfaceHover hover:text-textPrimary'}"
                data-city-preset={city.id}
                onclick={() => {
                  themeStore.setCityPreset(city.id);
                  customLatitudeDraft = String(city.latitude);
                }}
              >
                {city.label} ({city.latitude >= 0 ? `${city.latitude.toFixed(0)}°N` : `${Math.abs(city.latitude).toFixed(0)}°S`})
              </button>
            {/each}
          </div>
          <div class="flex flex-wrap items-center gap-2 pt-1">
            <label class="flex items-center gap-1.5 text-textMuted">
              <span>Custom latitude:</span>
              <input
                type="number"
                min="-66"
                max="66"
                step="0.1"
                bind:value={customLatitudeDraft}
                class="gp-field w-20 px-1.5 py-0.5 text-micro"
                aria-label="Custom latitude degrees"
              />
            </label>
            <button
              type="button"
              class="gp-btn"
              data-variant="secondary"
              data-size="sm"
              onclick={applyCustomLatitude}
            >
              Apply latitude
            </button>
          </div>
        {:else}
          <div class="grid grid-cols-2 gap-2 sm:grid-cols-4">
            {#each DIURNAL_PHASES as phase (phase)}
              <label class="flex flex-col gap-1 text-textMuted">
                <span>{PHASE_META[phase].label} start (hr)</span>
                <input
                  type="number"
                  min="0"
                  max="23.5"
                  step="0.5"
                  value={schedule.hours[phase]}
                  class="gp-field px-1.5 py-0.5 text-micro"
                  onchange={(event) => {
                    const val = Number.parseFloat(event.currentTarget.value);
                    if (Number.isFinite(val)) themeStore.setManualHours({ [phase]: val });
                  }}
                />
              </label>
            {/each}
          </div>
        {/if}
      </div>
    {/if}

    <!-- Wide 16:9 Workspace Preview -->
    <div
      class="relative aspect-video w-full overflow-hidden rounded-lg border border-edge bg-surface"
      data-preview-stage
      data-preview-phase={effectivePhase}
    >
      <img
        src={activePreviewBackdrop}
        alt={`${activePack.label} ${PHASE_META[effectivePhase].label} atmosphere preview`}
        class="h-full w-full object-cover"
      />
      <!-- Floating workspace preview card tinted by the phase's derived tokens -->
      <div
        class="pointer-events-none absolute inset-4 flex flex-col justify-between rounded-lg border p-3 shadow-pop sm:inset-6"
        style="background: color-mix(in srgb, {activePhaseVerification.surface} 82%, transparent); border-color: color-mix(in srgb, {activePhaseVerification.text} 18%, transparent); color: {activePhaseVerification.text};"
      >
        <div class="flex items-center justify-between gap-2">
          <div class="flex items-center gap-1.5">
            <span class="h-2.5 w-2.5 rounded-full bg-danger/80"></span>
            <span class="h-2.5 w-2.5 rounded-full bg-warn/80"></span>
            <span class="h-2.5 w-2.5 rounded-full bg-ok/80"></span>
            <span class="ml-2 text-micro font-semibold opacity-90">{activePack.label} · {PHASE_META[effectivePhase].label}</span>
          </div>
          <span
            class="rounded-full px-2 py-0.5 text-micro font-medium"
            style="background: color-mix(in srgb, {activePhaseVerification.accent} 22%, transparent); color: {activePhaseVerification.accent};"
            data-phase-contrast-badge
          >
            {activePhaseVerification.passes ? "AA" : "Check"} · {activePhaseVerification.ratio.toFixed(1)}:1
          </span>
        </div>
        <div class="flex flex-col gap-1.5 opacity-85">
          <div class="h-2 w-2/5 rounded-full" style="background: {activePhaseVerification.accent}; opacity: 0.75;"></div>
          <div class="h-1.5 w-3/4 rounded-full" style="background: {activePhaseVerification.text}; opacity: 0.35;"></div>
          <div class="h-1.5 w-1/2 rounded-full" style="background: {activePhaseVerification.text}; opacity: 0.25;"></div>
        </div>
      </div>

      <!-- Subtle Top-Right Phase Indicator Overlay -->
      <div
        class="absolute right-2.5 top-2.5 flex items-center gap-1.5 rounded-full border border-edge bg-surface/90 px-2.5 py-1 text-micro font-medium text-textPrimary shadow-pop"
        data-preview-phase-badge
      >
        {#if effectivePhase === "dawn"}
          <Sunrise size={13} class="text-accent" />
        {:else if effectivePhase === "day"}
          <Sun size={13} class="text-accent" />
        {:else if effectivePhase === "dusk"}
          <Sunset size={13} class="text-accent" />
        {:else}
          <Moon size={13} class="text-accent" />
        {/if}
        <span>{PHASE_META[effectivePhase].label} · {formatPhaseHour(activePhaseHours[effectivePhase])}</span>
      </div>
    </div>

    <!-- 4-Stop Horizontal Phase Scrubber -->
    <div class="flex items-center gap-2">
      <div
        class="grid flex-1 grid-cols-4 gap-1 rounded-lg border border-edge bg-surface p-1"
        role="tablist"
        aria-label="Diurnal phase scrubber"
        data-phase-scrubber
      >
        {#each DIURNAL_PHASES as phase (phase)}
          {@const selected = effectivePhase === phase}
          <button
            type="button"
            role="tab"
            aria-selected={selected}
            data-phase-btn={phase}
            class="flex h-8 items-center justify-center gap-1.5 rounded-md text-meta transition-colors {selected
              ? 'border border-accent bg-accent/15 font-semibold text-accent'
              : 'text-textMuted hover:bg-surfaceHover hover:text-textPrimary'}"
            onclick={() => scrubPhase(phase)}
          >
            {#if phase === "dawn"}
              <Sunrise size={14} />
            {:else if phase === "day"}
              <Sun size={14} />
            {:else if phase === "dusk"}
              <Sunset size={14} />
            {:else}
              <Moon size={14} />
            {/if}
            <span>{PHASE_META[phase].label}</span>
          </button>
        {/each}
      </div>
      {#if previewPhaseOverride !== null}
        <button
          type="button"
          class="gp-btn shrink-0"
          data-variant="ghost"
          data-size="sm"
          data-reset-live-phase
          onclick={resetToLivePhase}
        >
          Live
        </button>
      {/if}
    </div>
  </section>

  <!-- Theme Packs Section -->
  <section class="flex flex-col gap-3" data-theme-packs-section>
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="flex items-center gap-2">
        <span class="text-meta font-semibold text-textPrimary">Theme Packs</span>
        <button
          type="button"
          role="switch"
          aria-checked={prefs.festiveCalendarEnabled === true}
          data-festive-calendar-toggle
          class="inline-flex h-6 items-center gap-1 rounded-full border px-2 text-micro transition-colors {prefs.festiveCalendarEnabled
            ? 'border-accent bg-accent/15 text-accent'
            : 'border-edge text-textMuted hover:text-textPrimary'}"
          title="Opt-in highlight for packs matching the current festive calendar window"
          onclick={() => interfaceStore.setFestiveCalendarEnabled(!(prefs.festiveCalendarEnabled === true))}
        >
          <Calendar size={11} />
          <span>Festive calendar</span>
        </button>
      </div>

      <!-- Category Tabs -->
      <div
        class="flex flex-wrap items-center gap-0.5 rounded-lg border border-edge bg-surface p-0.5"
        role="tablist"
        aria-label="Theme pack categories"
        data-pack-category-tabs
      >
        {#each GALLERY_TABS as tab (tab.id)}
          {@const selected = activeTab === tab.id}
          <button
            type="button"
            role="tab"
            aria-selected={selected}
            data-category-tab={tab.id}
            class="h-7 rounded-md px-2.5 text-micro font-medium transition-colors {selected
              ? 'bg-accent/15 font-semibold text-accent'
              : 'text-textMuted hover:bg-surfaceHover hover:text-textPrimary'}"
            onclick={() => (activeTab = tab.id)}
          >
            {tab.label}
          </button>
        {/each}
      </div>
    </div>

    {#if activeTab !== "presets"}
      {#if visiblePacks.length === 0}
        <div class="rounded-lg border border-dashed border-edge p-4 text-center text-meta text-textMuted">
          No atmosphere packs in this category yet. Download a pack from Featured to cache it offline.
        </div>
      {:else}
        <div class="grid grid-cols-1 gap-3 md:grid-cols-2" data-pack-grid>
          {#each visiblePacks as pack (pack.id)}
            {@const isCached = cachedPackIds.has(pack.id)}
            {@const isApplied = sameTheme(active, pack.theme)}
            {@const isDownloading = downloadingPackId === pack.id}
            {@const cachedSize = packCachedBytes(pack.id)}
            {@const festiveActive =
              prefs.festiveCalendarEnabled === true &&
              pack.festiveWindow !== undefined &&
              isWithinFestiveWindow(pack.festiveWindow)}
            <article
              class="flex flex-col gap-2.5 rounded-xl border bg-surface/60 p-3 transition-colors {isApplied
                ? 'border-accent ring-1 ring-accent/30'
                : 'border-edge hover:bg-surfaceHover/40'}"
              data-pack-card={pack.id}
            >
              <!-- 4-Quadrant Phase Thumbnail Strip -->
              <div class="grid h-20 grid-cols-4 gap-1 overflow-hidden rounded-lg">
                {#each DIURNAL_PHASES as phase (phase)}
                  <img
                    src={packThumbUrl(pack, phase)}
                    alt={`${pack.label} ${PHASE_META[phase].label}`}
                    class="h-full w-full object-cover"
                    loading="lazy"
                    decoding="async"
                  />
                {/each}
              </div>

              <div class="flex items-center justify-between gap-2">
                <div class="flex min-w-0 items-center gap-2">
                  <span class="truncate text-meta font-semibold text-textPrimary">{pack.label}</span>
                  <span class="shrink-0 text-micro text-textMuted">
                    {cachedSize !== null ? formatPackBytes(cachedSize) : pack.estimatedSizeLabel}
                  </span>
                  {#if festiveActive}
                    <span class="rounded-full bg-accent/15 px-1.5 py-0.5 text-micro font-medium text-accent">
                      In season
                    </span>
                  {/if}
                </div>

                {#if isCached}
                  <span
                    class="inline-flex shrink-0 items-center gap-1 rounded-full bg-accent/15 px-2 py-0.5 text-micro font-medium text-accent"
                    data-pack-badge="cached"
                  >
                    <CheckCircle2 size={12} />
                    <span>Cached offline</span>
                  </span>
                {:else}
                  <button
                    type="button"
                    class="gp-btn shrink-0"
                    data-variant="primary"
                    data-size="sm"
                    disabled={isDownloading}
                    data-download-pack={pack.id}
                    onclick={() => downloadPack(pack)}
                  >
                    <Download size={12} />
                    <span>{isDownloading ? "Downloading…" : "Download pack"}</span>
                  </button>
                {/if}
              </div>

              <div class="flex items-center justify-between rounded-md bg-bg/50 px-2 py-1.5 text-micro">
                <span class="inline-flex items-center gap-1 text-textMuted">
                  <ShieldCheck size={13} class="text-accent" />
                  <span>{pack.provenance.license} · Verified</span>
                </span>
                {#if isApplied}
                  <span class="font-semibold text-accent" data-pack-active={pack.id}>Active</span>
                {:else}
                  <button
                    type="button"
                    class="font-medium text-textPrimary transition-colors hover:text-accent"
                    data-apply-pack={pack.id}
                    onclick={() => applyPack(pack)}
                  >
                    {isCached ? "Apply" : "Apply offline"}
                  </button>
                {/if}
              </div>
            </article>
          {/each}
        </div>
      {/if}
    {:else}
      <div class="grid grid-cols-2 gap-2 sm:grid-cols-3" role="group" aria-label="Theme presets">
        <button
          type="button"
          class="flex flex-col gap-1.5 rounded-lg border p-1.5 text-left transition-colors {active === null
            ? 'border-accent bg-accent/10'
            : 'border-edge hover:bg-surfaceHover'}"
          aria-pressed={active === null}
          title="The built-in palette, without a theme"
          data-preset="default"
          onclick={clear}
        >
          <span
            class="flex aspect-[16/10] w-full items-center justify-center rounded-md border border-dashed border-edge text-micro text-textMuted"
            aria-hidden="true"
          >
            No theme
          </span>
          <span class="flex items-center justify-between gap-1 px-0.5">
            <span class="truncate text-meta font-medium text-textPrimary">Default</span>
            {#if active === null}<Check size={12} class="shrink-0 text-accent" />{/if}
          </span>
        </button>
        {#each THEME_PRESETS as preset (preset.id)}
          {@const picked = sameTheme(active, preset.theme)}
          <button
            type="button"
            class="flex flex-col gap-1.5 rounded-lg border p-1.5 text-left transition-colors {picked
              ? 'border-accent bg-accent/10'
              : 'border-edge hover:bg-surfaceHover'}"
            aria-pressed={picked}
            title={preset.description}
            data-preset={preset.id}
            onclick={() => apply(preset)}
          >
            <ThemeTile
              theme={preset.theme}
              backdrop={isBuiltinBackdrop(preset.backdrop) ? builtinBackdropUrl(preset.backdrop) : null}
            />
            <span class="flex items-center justify-between gap-1 px-0.5">
              <span class="truncate text-meta font-medium text-textPrimary">{preset.label}</span>
              {#if picked}<Check size={12} class="shrink-0 text-accent" />{/if}
            </span>
          </button>
        {/each}
      </div>
    {/if}
  </section>

  <!-- Cached Pack Storage Footer Bar -->
  <footer
    class="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-edge bg-surface/50 px-3 py-2.5 text-micro"
    data-cached-pack-footer
  >
    <div class="flex items-center gap-2">
      <HardDrive size={14} class="text-accent" />
      <span class="font-medium text-textPrimary">Cached Pack Storage</span>
      <span class="text-textMuted">·</span>
      <span class="text-textMuted">
        {cachedPacks.length} {cachedPacks.length === 1 ? "pack" : "packs"} cached ({formatPackBytes(totalCachedBytes)})
      </span>
    </div>
    <div class="flex items-center gap-1.5">
      <button
        type="button"
        class="gp-btn"
        data-variant="secondary"
        data-size="sm"
        onclick={focusAttribution}
      >
        Manage attribution &amp; licenses
      </button>
      <button
        type="button"
        class="gp-btn"
        data-variant="ghost"
        data-size="sm"
        disabled={cachedPacks.length === 0}
        data-clear-pack-cache
        onclick={clearPackCache}
      >
        Clear cache
      </button>
    </div>
  </footer>

  {#if status}
    <p class="text-meta text-textMuted" role="status" data-theme-gallery-status>{status}</p>
  {/if}
  <p class="text-micro text-textMuted">
    Diurnal packs transition on local boundary timers with zero background shaders or geolocation. Every phase is verified
    for 4.5:1 contrast before applying.
  </p>
</div>
