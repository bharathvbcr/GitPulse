<script lang="ts">
  import { Check, Moon, Sun, X } from "@lucide/svelte";
  import { interfaceStore } from "../stores/interfaceStore";
  import { themeStore } from "../stores/themeStore";
  import { effectiveBackdrop } from "../ui/appearance/apply";
  import { BUILTIN_BACKDROPS, builtinBackdropUrl, isBuiltinBackdrop } from "../ui/appearance/backdrops";
  import {
    PRESET_CATEGORIES,
    THEME_PRESETS,
    sameTheme,
    type PresetCategory,
    type ThemePreset,
  } from "../ui/appearance/presets";
  import { customWallpaper } from "../ui/appearance/wallpaperStore";
  import ThemeTile from "./ThemeTile.svelte";
  import Toggle from "./Toggle.svelte";

  /**
   * What is in force now, the Day/Night Schedule bar, and the categorized
   * built-in presets, with Default first under "All".
   *
   * A preset applies its theme, wallpaper and material in one step and switches
   * the window to the preset's appearance — unless Day/Night Schedule is on, in
   * which case picking a light or dark preset assigns that appearance's slot in
   * place so Day and Night themes can be paired without leaving schedule mode.
   */
  const prefs = $derived($interfaceStore);
  const theme = $derived($themeStore);
  const preferenceState = themeStore.preferenceState;
  const scheduleState = themeStore.scheduleState;
  const themePref = $derived($preferenceState);
  const schedule = $derived($scheduleState);
  const scheduleEnabled = $derived(themePref === "schedule");

  const dayTheme = $derived(prefs.customThemeByAppearance?.light ?? null);
  const nightTheme = $derived(prefs.customThemeByAppearance?.dark ?? null);
  const active = $derived(prefs.customThemeByAppearance?.[theme] ?? prefs.customTheme);
  const activeBackdrop = $derived(effectiveBackdrop(prefs, theme));
  const custom = $derived($customWallpaper);

  let selectedCategory = $state<"all" | PresetCategory>("all");
  let status = $state("");

  const filteredPresets = $derived(
    selectedCategory === "all"
      ? THEME_PRESETS
      : THEME_PRESETS.filter((preset) => preset.category === selectedCategory),
  );

  const wallpaperName = $derived.by(() => {
    if (activeBackdrop === "none") return null;
    if (activeBackdrop === "custom") return custom.status === "ready" ? custom.name : "your image";
    return BUILTIN_BACKDROPS.find((entry) => entry.id === activeBackdrop)?.label ?? null;
  });

  function toggleSchedule(enabled: boolean) {
    if (enabled) {
      themeStore.setPreference("schedule");
      status = `Day / Night Schedule enabled (${schedule.dayStart} – ${schedule.nightStart}).`;
    } else {
      themeStore.setPreference(theme);
      status = "Day / Night Schedule turned off.";
    }
  }

  function onDayStartChange(event: Event & { currentTarget: HTMLInputElement }) {
    const value = event.currentTarget.value;
    if (!value) return;
    themeStore.setSchedule({ dayStart: value });
    if (!scheduleEnabled) themeStore.setPreference("schedule");
    status = `Day schedule starts at ${value}.`;
  }

  function onNightStartChange(event: Event & { currentTarget: HTMLInputElement }) {
    const value = event.currentTarget.value;
    if (!value) return;
    themeStore.setSchedule({ nightStart: value });
    if (!scheduleEnabled) themeStore.setPreference("schedule");
    status = `Night schedule starts at ${value}.`;
  }

  function isPresetPicked(preset: ThemePreset): boolean {
    if (scheduleEnabled) {
      const slot = preset.theme.appearance === "light" ? dayTheme : nightTheme;
      return sameTheme(slot, preset.theme);
    }
    return sameTheme(active, preset.theme);
  }

  function apply(preset: ThemePreset) {
    interfaceStore.applyPreset(preset);
    if (scheduleEnabled) {
      const slotLabel = preset.theme.appearance === "light" ? "Day (light)" : "Night (dark)";
      status = `Assigned “${preset.label}” to the ${slotLabel} slot.`;
    } else {
      status = `Applied “${preset.label}”.`;
    }
  }

  function clear() {
    if (active === null) return;
    const name = active.name;
    interfaceStore.clearTheme();
    status = `Removed “${name}”. Back to the default palette.`;
  }
</script>

<div class="flex flex-col gap-3" data-theme-gallery>
  <!-- Compact Day / Night Schedule control bar -->
  <div
    class="flex flex-col gap-2.5 rounded-lg border border-edge px-3 py-2.5"
    data-schedule-bar
    data-schedule-enabled={scheduleEnabled ? "true" : "false"}
  >
    <div class="flex flex-wrap items-center justify-between gap-2.5">
      <div class="flex items-center gap-2.5">
        <Toggle
          ariaLabel="Day / Night Schedule"
          checked={scheduleEnabled}
          onchange={toggleSchedule}
        />
        <div class="min-w-0">
          <div class="text-meta font-medium text-textPrimary">Day / Night Schedule</div>
          <div class="text-micro text-textMuted">Auto-switch theme by local time</div>
        </div>
      </div>

      <div class="flex flex-wrap items-center gap-2">
        <label
          class="flex h-7 items-center gap-1.5 rounded-md border border-edge bg-surfaceHover/40 px-2 text-micro text-textMuted"
        >
          <Sun size={12} class="shrink-0 text-warn" />
          <span>Day starts</span>
          <input
            type="time"
            class="border-0 bg-transparent p-0 text-micro font-medium text-textPrimary focus:outline-none"
            value={schedule.dayStart}
            aria-label="Day starts"
            data-schedule-day-start
            onchange={onDayStartChange}
          />
        </label>
        <label
          class="flex h-7 items-center gap-1.5 rounded-md border border-edge bg-surfaceHover/40 px-2 text-micro text-textMuted"
        >
          <Moon size={12} class="shrink-0 text-accent" />
          <span>Night starts</span>
          <input
            type="time"
            class="border-0 bg-transparent p-0 text-micro font-medium text-textPrimary focus:outline-none"
            value={schedule.nightStart}
            aria-label="Night starts"
            data-schedule-night-start
            onchange={onNightStartChange}
          />
        </label>
      </div>
    </div>

    <div class="flex flex-wrap items-center gap-2">
      <div
        class="flex h-6 items-center gap-1.5 rounded-md border px-2 text-micro {theme === 'light'
          ? 'border-accent/65 bg-accent/10 text-accent'
          : 'border-edge bg-surfaceHover/30 text-textMuted'}"
        data-schedule-slot="light"
      >
        <span class="size-1.5 rounded-full bg-warn" aria-hidden="true"></span>
        <span>Day: {dayTheme?.name ?? "Default"} (Light)</span>
      </div>
      <div
        class="flex h-6 items-center gap-1.5 rounded-md border px-2 text-micro {theme === 'dark'
          ? 'border-accent/65 bg-accent/10 text-accent'
          : 'border-edge bg-surfaceHover/30 text-textMuted'}"
        data-schedule-slot="dark"
      >
        <span class="size-1.5 rounded-full bg-accent" aria-hidden="true"></span>
        <span>Night: {nightTheme?.name ?? "Default"} (Dark)</span>
      </div>
    </div>
  </div>

  <!-- What draws now, and the one way back from it. -->
  <div
    class="flex items-center justify-between gap-2 rounded-lg border border-edge px-2.5 py-2 text-meta"
    data-current-look
    data-theme-active={active ? active.name : undefined}
  >
    <span class="min-w-0 text-textPrimary">
      {#if active}
        Using “{active.name}”{#if wallpaperName}<span class="text-textMuted"> with the {wallpaperName} wallpaper</span>{/if}
        {#if active.appearance !== theme}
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

  <div class="flex flex-col gap-2">
    <div class="flex flex-wrap items-center justify-between gap-2">
      <div class="text-meta font-medium text-textPrimary">Presets</div>
      <div class="flex flex-wrap items-center gap-1" role="group" aria-label="Preset categories" data-preset-categories>
        {#each PRESET_CATEGORIES as category (category.id)}
          {@const current = selectedCategory === category.id}
          <button
            type="button"
            class="h-6 rounded-full border px-2.5 text-micro font-medium transition-colors {current
              ? 'border-accent bg-accent/15 text-accent'
              : 'border-edge text-textMuted hover:bg-surfaceHover hover:text-textPrimary'}"
            aria-pressed={current}
            data-category-pill={category.id}
            onclick={() => (selectedCategory = category.id)}
          >
            {category.label}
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
      {#each filteredPresets as preset (preset.id)}
        {@const picked = isPresetPicked(preset)}
        <button
          type="button"
          class="flex flex-col gap-1.5 rounded-lg border p-1.5 text-left transition-colors {picked
            ? 'border-accent bg-accent/10'
            : 'border-edge hover:bg-surfaceHover'}"
          aria-pressed={picked}
          title={preset.description}
          data-preset={preset.id}
          data-preset-category={preset.category}
          onclick={() => apply(preset)}
        >
          <ThemeTile theme={preset.theme} backdrop={isBuiltinBackdrop(preset.backdrop) ? builtinBackdropUrl(preset.backdrop) : null} />
          <span class="flex items-center justify-between gap-1 px-0.5">
            <span class="truncate text-meta font-medium text-textPrimary">{preset.label}</span>
            <span class="flex shrink-0 items-center gap-1">
              <span class="text-micro text-textMuted">{preset.theme.appearance === "light" ? "Light" : "Dark"}</span>
              {#if picked}<Check size={12} class="shrink-0 text-accent" />{/if}
            </span>
          </span>
        </button>
      {/each}
    </div>
  </div>

  {#if status}
    <p class="text-meta text-textMuted" role="status" data-theme-gallery-status>{status}</p>
  {/if}
  <p class="text-micro text-textMuted">
    {#if scheduleEnabled}
      While Day / Night Schedule is on, picking a light or dark preset pairs it with that time slot and its backdrop.
    {:else}
      A preset sets the colors, the wallpaper and the material together and switches to its own light or dark mode.
    {/if}
    Every preset passes the same contrast check as a custom accent.
  </p>
</div>
