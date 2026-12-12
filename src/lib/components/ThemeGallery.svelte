<script lang="ts">
  import { Check, Moon, Sparkles, Sun, Sunrise, Sunset, X } from "@lucide/svelte";
  import { interfaceStore } from "../stores/interfaceStore";
  import {
    themeStore,
    type DiurnalPhase,
    type DiurnalSchedule,
  } from "../stores/themeStore";
  import { resolveBackdrop } from "../ui/appearance/apply";
  import { BUILTIN_BACKDROPS, builtinBackdropUrl, isBuiltinBackdrop } from "../ui/appearance/backdrops";
  import {
    THEME_PRESETS,
    sameTheme,
    type PresetCategory,
    type ThemePreset,
  } from "../ui/appearance/presets";
  import { customWallpaper } from "../ui/appearance/wallpaperStore";
  import ThemeTile from "./ThemeTile.svelte";
  import Toggle from "./Toggle.svelte";

  /**
   * What is in force now, the Diurnal Schedule bar, the Festive opt-in toggle,
   * and the categorized built-in presets.
   *
   * A preset applies its theme, wallpaper and material in one step and switches
   * the window to the preset's appearance (or binds both light and dark slots
   * for paired diurnal presets). Default and "Remove theme" are one action,
   * `interfaceStore.clearTheme`.
   */
  type GalleryTab = "all" | PresetCategory;

  const CATEGORY_TABS: readonly { id: GalleryTab; label: string }[] = [
    { id: "all", label: "All" },
    { id: "seasonal", label: "Seasonal" },
    { id: "diurnal", label: "Diurnal" },
    { id: "festive", label: "Festive" },
    { id: "developer", label: "Developer" },
    { id: "scifi", label: "Sci-Fi" },
    { id: "brand", label: "Brand" },
  ];

  const DIURNAL_SEGMENTS: readonly {
    phase: DiurnalPhase;
    label: string;
    ariaLabel: string;
  }[] = [
    { phase: "dawn", label: "Dawn", ariaLabel: "Dawn time" },
    { phase: "day", label: "Day", ariaLabel: "Day time" },
    { phase: "dusk", label: "Dusk", ariaLabel: "Dusk time" },
    { phase: "night", label: "Night", ariaLabel: "Night time" },
  ];

  const prefs = $derived($interfaceStore);
  const theme = $derived($themeStore);
  const preferenceState = themeStore.preferenceState;
  const diurnalScheduleStore = themeStore.diurnalSchedule;
  const diurnalPhaseStore = themeStore.diurnalPhase;

  const themePreference = $derived($preferenceState);
  const diurnalEnabled = $derived(themePreference === "diurnal");
  const schedule = $derived($diurnalScheduleStore);
  const activePhase = $derived($diurnalPhaseStore);
  const festiveEnabled = $derived(prefs.festiveHighlights === true);

  const active = $derived(prefs.customThemeByAppearance?.[theme] ?? prefs.customTheme);
  const activeBackdrop = $derived(resolveBackdrop(prefs, theme));
  const custom = $derived($customWallpaper);

  let selectedCategory = $state<GalleryTab>("all");
  let status = $state("");

  const visiblePresets = $derived(
    selectedCategory === "all"
      ? THEME_PRESETS
      : THEME_PRESETS.filter((preset) => preset.category === selectedCategory),
  );

  const wallpaperName = $derived.by(() => {
    if (activeBackdrop === "none") return null;
    if (activeBackdrop === "custom") return custom.status === "ready" ? custom.name : "your image";
    return BUILTIN_BACKDROPS.find((entry) => entry.id === activeBackdrop)?.label ?? null;
  });

  function apply(preset: ThemePreset) {
    interfaceStore.applyPreset(preset);
    status = preset.diurnalPairId
      ? `Applied “${preset.label}” and paired its light/dark diurnal counterpart.`
      : `Applied “${preset.label}”.`;
  }

  function clear() {
    if (active === null) return;
    const name = active.name;
    interfaceStore.clearTheme();
    status = `Removed “${name}”. Back to the default palette.`;
  }

  function toggleDiurnal() {
    if (diurnalEnabled) {
      themeStore.setPreference("system");
      status = "Diurnal Schedule off. Following system appearance.";
    } else {
      themeStore.setPreference("diurnal");
      status = `Diurnal Schedule on (${activePhase}).`;
    }
  }

  function updatePhaseTime(phase: keyof DiurnalSchedule, value: string) {
    const updated = themeStore.setDiurnalSchedule({ [phase]: value });
    if (updated[phase] === value) {
      status = `Updated ${phase} boundary to ${value}.`;
    } else {
      status = "Keep Dawn, Day, Dusk, and Night in chronological order.";
    }
  }

  function toggleFestive() {
    const next = !festiveEnabled;
    interfaceStore.setFestiveHighlights(next);
    if (next) {
      selectedCategory = "festive";
      status = "Festive highlights enabled.";
    } else {
      status = "Festive highlights off.";
    }
  }
</script>

<div class="flex flex-col gap-3" data-theme-gallery>
  <!-- What draws now, and the one way back from it. -->
  <div
    class="flex items-center justify-between gap-2 rounded-lg border border-edge bg-surface/60 px-3 py-2 text-meta"
    data-current-look
    data-theme-active={active ? active.name : undefined}
  >
    <span class="flex min-w-0 items-center gap-2 text-textPrimary">
      <span class="size-2 shrink-0 rounded-full bg-accent" aria-hidden="true"></span>
      <span class="min-w-0 truncate">
        {#if active}
          Using <span class="font-medium text-accent">{active.name}</span>{#if wallpaperName}<span class="text-textMuted"> with the <span class="font-medium text-accent">{wallpaperName}</span> wallpaper</span>{/if}
          {#if active.appearance !== theme}
            <span class="block text-micro text-textMuted">
              It draws in {active.appearance} mode, so this {theme} window uses the default palette.
            </span>
          {/if}
        {:else}
          Default palette{#if wallpaperName}<span class="text-textMuted"> with the {wallpaperName} wallpaper</span>{/if}
        {/if}
      </span>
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

  <!-- Compact Diurnal Schedule bar & Festive opt-in toggle -->
  <div class="flex flex-col gap-2.5 rounded-lg border border-edge bg-surface/50 p-3" data-diurnal-schedule>
    <div class="flex items-center justify-between gap-3">
      <div class="min-w-0">
        <div class="text-meta font-medium text-textPrimary">Diurnal Schedule</div>
        <p class="text-micro text-textMuted">
          Automatically transition themes and wallpaper warmth across the day
        </p>
      </div>
      <div class="shrink-0" data-diurnal-toggle>
        <Toggle
          ariaLabel="Enable Diurnal Schedule"
          checked={diurnalEnabled}
          onchange={() => toggleDiurnal()}
        />
      </div>
    </div>

    <div
      class="grid grid-cols-2 gap-1.5 rounded-lg border border-edge bg-background/50 p-1.5 sm:grid-cols-4"
      role="group"
      aria-label="Diurnal phase boundaries"
    >
      {#each DIURNAL_SEGMENTS as segment (segment.phase)}
        {@const current = diurnalEnabled && activePhase === segment.phase}
        <div
          class="flex flex-col gap-1.5 rounded-md border px-2 py-1.5 transition-colors {current
            ? 'border-accent bg-accent/10'
            : 'border-edge bg-surface/70'}"
          data-diurnal-phase={segment.phase}
          data-diurnal-active={current ? "true" : undefined}
        >
          <span class="flex items-center gap-1.5 min-w-0">
            {#if segment.phase === "dawn"}
              <Sunrise size={13} class={current ? "shrink-0 text-accent" : "shrink-0 text-textMuted"} />
            {:else if segment.phase === "day"}
              <Sun size={13} class={current ? "shrink-0 text-accent" : "shrink-0 text-textMuted"} />
            {:else if segment.phase === "dusk"}
              <Sunset size={13} class={current ? "shrink-0 text-accent" : "shrink-0 text-textMuted"} />
            {:else}
              <Moon size={13} class={current ? "shrink-0 text-accent" : "shrink-0 text-textMuted"} />
            {/if}
            <span class="truncate text-micro {current ? 'font-semibold text-accent' : 'font-medium text-textPrimary'}">
              {segment.label}
            </span>
          </span>
          <input
            type="time"
            aria-label={segment.ariaLabel}
            data-diurnal-input={segment.phase}
            value={schedule[segment.phase]}
            class="w-full rounded border border-edge bg-background px-1.5 py-0.5 font-mono text-micro text-textPrimary focus:border-accent focus:outline-none"
            onchange={(event) => updatePhaseTime(segment.phase, event.currentTarget.value)}
          />
        </div>
      {/each}
    </div>

    <div class="flex items-center justify-between gap-2 rounded-md bg-background/40 px-2.5 py-1.5">
      <div class="flex items-center gap-1.5 text-meta text-textMuted">
        <Sparkles size={13} class={festiveEnabled ? "text-accent" : "text-textMuted"} />
        <span>Festive highlights</span>
      </div>
      <div class="shrink-0" data-festive-toggle>
        <Toggle
          ariaLabel="Enable festive highlights"
          checked={festiveEnabled}
          onchange={() => toggleFestive()}
        />
      </div>
    </div>
  </div>

  <!-- Categorized Presets -->
  <div class="flex flex-col gap-2">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="text-meta font-medium text-textPrimary">Presets</div>
      <div
        class="flex flex-wrap items-center gap-0.5 rounded-lg border border-edge bg-surface/60 p-0.5"
        role="tablist"
        aria-label="Preset categories"
        data-preset-tabs
      >
        {#each CATEGORY_TABS as tab (tab.id)}
          {@const selected = selectedCategory === tab.id}
          <button
            type="button"
            role="tab"
            aria-selected={selected}
            data-preset-tab={tab.id}
            class="rounded-md px-2 py-1 text-micro transition-colors {selected
              ? 'bg-accent/15 font-semibold text-accent'
              : 'text-textMuted hover:text-textPrimary'}"
            onclick={() => (selectedCategory = tab.id)}
          >
            {tab.label}
          </button>
        {/each}
      </div>
    </div>

    <div class="grid grid-cols-2 gap-2 sm:grid-cols-3" role="group" aria-label="Theme presets">
      {#if selectedCategory === "all"}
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
      {/if}
      {#each visiblePresets as preset (preset.id)}
        {@const picked = sameTheme(active, preset.theme)}
        <button
          type="button"
          class="flex flex-col gap-1.5 rounded-lg border p-1.5 text-left transition-colors {picked
            ? 'border-accent bg-accent/10'
            : 'border-edge hover:bg-surfaceHover'}"
          aria-pressed={picked}
          aria-label={preset.label}
          title={preset.description}
          data-preset={preset.id}
          data-preset-category={preset.category}
          onclick={() => apply(preset)}
        >
          <span class="relative block w-full">
            <ThemeTile
              theme={preset.theme}
              backdrop={isBuiltinBackdrop(preset.backdrop) ? builtinBackdropUrl(preset.backdrop) : null}
            />
            <span
              aria-hidden="true"
              class="absolute top-1.5 right-1.5 rounded bg-background/90 px-1.5 py-0.5 text-micro font-medium text-textPrimary border border-edge"
              data-preset-polarity={preset.theme.appearance}
            >
              {preset.theme.appearance === "light" ? "Light mode" : "Dark mode"}
            </span>
          </span>
          <span class="flex items-center justify-between gap-1 px-0.5">
            <span class="truncate text-meta font-medium {picked ? 'text-accent' : 'text-textPrimary'}">
              {preset.label}
            </span>
            {#if picked}<Check size={12} class="shrink-0 text-accent" />{/if}
          </span>
        </button>
      {/each}
    </div>
  </div>

  {#if status}
    <p class="text-meta text-textMuted" role="status" data-theme-gallery-status>{status}</p>
  {/if}
  <p class="text-micro text-textMuted">
    A preset sets the colors, the wallpaper and the material together and switches to its own light or dark mode.
    Every preset passes the same contrast check as a custom accent.
  </p>
</div>
