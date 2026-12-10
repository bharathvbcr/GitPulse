<script lang="ts">
  import { portal } from "../dom/portal";
  import { LAYERS } from "../ui/layers";
  import { popover, popoverExit, type PopoverOptions } from "../ui/popover";
  import {
    defaultSplitPresets,
    isPresetActive,
    type SplitOrientation,
    type SplitPreset,
  } from "../ui/splitHandle";

  let {
    popoverId,
    triggerEl,
    orientation,
    heading,
    value,
    min,
    max,
    defaultValue,
    step,
    decreaseLabel,
    increaseLabel,
    resetLabel,
    presets,
    onStep,
    onSelectPreset,
    onReset,
    onDismiss,
  }: {
    popoverId: string;
    triggerEl: HTMLButtonElement | undefined;
    orientation: SplitOrientation;
    heading: string;
    value: number;
    min: number;
    max: number;
    defaultValue: number;
    step: number;
    decreaseLabel?: string;
    increaseLabel?: string;
    resetLabel: string;
    presets?: readonly SplitPreset[];
    onStep: (delta: number) => void;
    onSelectPreset: (next: number) => void;
    onReset: () => void;
    onDismiss: (restoreFocus: boolean) => void;
  } = $props();

  let popoverEl: HTMLDivElement | undefined = $state();

  const resolvedDecreaseLabel = $derived(
    decreaseLabel ?? (orientation === "vertical" ? "Narrower" : "Shorter"),
  );
  const resolvedIncreaseLabel = $derived(
    increaseLabel ?? (orientation === "vertical" ? "Wider" : "Taller"),
  );
  const resolvedPresets = $derived(
    presets && presets.length > 0
      ? presets
      : defaultSplitPresets(orientation, min, max, defaultValue),
  );
  const atMin = $derived(Math.round(value) <= Math.round(min));
  const atMax = $derived(Math.round(value) >= Math.round(max));

  const popoverOptions = $derived<PopoverOptions>({
    anchor: {
      kind: "element",
      element: triggerEl,
      gap: 6,
      place: orientation === "horizontal" ? "above" : "below",
    },
    estimate: { width: 224, height: 156 },
    inset: 8,
    revision: `${orientation}:${Math.round(value)}`,
    dismiss: {
      inside: `[data-split-popover="${popoverId}"], [data-split-trigger="${popoverId}"]`,
      pointer: "pointerdown",
      contextmenu: true,
      scroll: true,
      resize: true,
      escape: "capture",
    },
    onDismiss: (reason) => {
      onDismiss(reason === "escape");
    },
  });

  $effect(() => {
    if (!popoverEl) return;
    const timer = window.setTimeout(() => {
      const firstFocusable = popoverEl?.querySelector<HTMLButtonElement>("button:not([disabled])");
      firstFocusable?.focus();
    }, 0);
    return () => window.clearTimeout(timer);
  });
</script>

<div
  bind:this={popoverEl}
  use:portal={"body"}
  use:popover={popoverOptions}
  out:popoverExit
  data-split-popover={popoverId}
  data-testid="split-handle-popover"
  role="dialog"
  aria-label={heading}
  class="fixed w-56 max-w-[calc(100vw-16px)] gp-menu gp-pop rounded-2xl p-3 text-xs text-textPrimary"
  style="z-index: {LAYERS.STICKY}"
>
  <div class="text-xs font-semibold text-textPrimary mb-2.5">{heading}</div>

  <div class="grid grid-cols-2 gap-1.5 mb-2.5">
    <button
      type="button"
      data-split-action="decrease"
      class="min-h-7 min-w-6 px-2 rounded-lg border border-border/65 bg-surface text-textPrimary font-medium text-meta flex items-center justify-center gap-1 hover:bg-surfaceHover transition-colors disabled:opacity-40 disabled:pointer-events-none"
      disabled={atMin}
      aria-disabled={atMin}
      aria-label={`${resolvedDecreaseLabel} (${heading})`}
      onclick={() => onStep(-step)}
    >
      <svg class="w-3 h-3 text-textMuted shrink-0" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
        {#if orientation === "vertical"}
          <path d="M15 18l-6-6 6-6" />
        {:else}
          <path d="M6 9l6 6 6-6" />
        {/if}
      </svg>
      <span>{resolvedDecreaseLabel}</span>
    </button>

    <button
      type="button"
      data-split-action="increase"
      class="min-h-7 min-w-6 px-2 rounded-lg border border-border/65 bg-surface text-textPrimary font-medium text-meta flex items-center justify-center gap-1 hover:bg-surfaceHover transition-colors disabled:opacity-40 disabled:pointer-events-none"
      disabled={atMax}
      aria-disabled={atMax}
      aria-label={`${resolvedIncreaseLabel} (${heading})`}
      onclick={() => onStep(step)}
    >
      <span>{resolvedIncreaseLabel}</span>
      <svg class="w-3 h-3 text-textMuted shrink-0" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
        {#if orientation === "vertical"}
          <path d="M9 18l6-6-6-6" />
        {:else}
          <path d="M18 15l-6-6-6 6" />
        {/if}
      </svg>
    </button>
  </div>

  <div class="grid grid-cols-3 gap-1 mb-2.5">
    {#each resolvedPresets as preset (preset.label)}
      {@const active = isPresetActive(value, preset.value)}
      <button
        type="button"
        data-split-preset={preset.label.toLowerCase()}
        aria-pressed={active}
        class="min-h-6 min-w-6 px-1.5 rounded-full border text-meta transition-colors {active
          ? 'border-accent/65 bg-accent/15 text-accent font-semibold'
          : 'border-border/65 bg-surface text-textMuted font-medium hover:bg-surfaceHover hover:text-textPrimary'}"
        onclick={() => onSelectPreset(preset.value)}
      >
        {preset.label}
      </button>
    {/each}
  </div>

  <button
    type="button"
    data-split-action="reset"
    class="w-full min-h-6 min-w-6 rounded-lg text-textMuted hover:text-textPrimary hover:bg-surfaceHover text-meta font-medium transition-colors"
    onclick={onReset}
  >
    {resetLabel}
  </button>
</div>
