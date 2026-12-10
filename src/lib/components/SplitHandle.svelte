<script module lang="ts">
  let nextPopoverId = 0;
  let cachedPopover: typeof import("./SplitHandlePopover.svelte").default | null = null;
  let popoverLoad: Promise<typeof import("./SplitHandlePopover.svelte").default> | null = null;

  function loadSplitHandlePopover() {
    if (cachedPopover) return Promise.resolve(cachedPopover);
    if (!popoverLoad) {
      popoverLoad = import("./SplitHandlePopover.svelte").then((mod) => {
        cachedPopover = mod.default;
        return mod.default;
      });
    }
    return popoverLoad;
  }
</script>

<script lang="ts">
  import type { Snippet } from "svelte";
  import { restoreFocusTo } from "../ui/popover";
  import {
    clampSplitValue,
    formatSplitAnnouncement,
    type SplitOrientation,
    type SplitPreset,
  } from "../ui/splitHandle";

  let {
    orientation,
    label,
    value,
    min,
    max,
    defaultValue,
    step = 24,
    unit = "px",
    presets,
    decreaseLabel,
    increaseLabel,
    resetLabel = "Reset",
    handleAlign = "center",
    dragging = false,
    title,
    class: className = "",
    style = "",
    zIndex,
    dataTestId,
    dataSplitSash,
    onValueChange,
    onReset,
    onpointerdown,
    onpointermove,
    onpointerup,
    onpointercancel,
    onkeydown,
    ondblclick,
    children,
  }: {
    orientation: SplitOrientation;
    label: string;
    value: number;
    min: number;
    max: number;
    defaultValue: number;
    step?: number;
    unit?: string;
    presets?: readonly SplitPreset[];
    decreaseLabel?: string;
    increaseLabel?: string;
    resetLabel?: string;
    handleAlign?: "center" | "start" | "end";
    dragging?: boolean;
    title?: string;
    class?: string;
    style?: string;
    zIndex?: number;
    dataTestId?: string;
    dataSplitSash?: string;
    onValueChange: (next: number) => void;
    onReset?: () => void;
    onpointerdown?: (event: PointerEvent) => void;
    onpointermove?: (event: PointerEvent) => void;
    onpointerup?: (event: PointerEvent) => void;
    onpointercancel?: (event: PointerEvent) => void;
    onkeydown?: (event: KeyboardEvent) => void;
    ondblclick?: (event: MouseEvent) => void;
    children?: Snippet;
  } = $props();

  const popoverId = `split-handle-${++nextPopoverId}`;

  let open = $state(false);
  let PopoverComponent = $state<typeof import("./SplitHandlePopover.svelte").default | null>(cachedPopover);
  let announcement = $state("");
  let triggerEl: HTMLButtonElement | undefined = $state();

  const cleanHeading = $derived(label.replace(/\s*\([^)]*\)\s*$/, "").trim() || "Resize pane");

  function closePopover(restoreFocus = false) {
    if (!open) return;
    open = false;
    if (restoreFocus) restoreFocusTo(triggerEl);
  }

  function togglePopover(event: MouseEvent) {
    event.stopPropagation();
    if (open) {
      closePopover(false);
      return;
    }
    open = true;
    if (!PopoverComponent) {
      void loadSplitHandlePopover().then((comp) => {
        PopoverComponent = comp;
      });
    }
  }

  function applyValue(next: number) {
    const clamped = clampSplitValue(next, min, max);
    onValueChange(clamped);
    announcement = formatSplitAnnouncement(label, clamped, unit);
  }

  function handleReset() {
    if (onReset) onReset();
    else onValueChange(clampSplitValue(defaultValue, min, max));
    announcement = formatSplitAnnouncement(label, clampSplitValue(defaultValue, min, max), unit);
  }
</script>

<!-- Justified: WAI-ARIA 1.2 Window Splitter pattern requires a focusable separator with arrow-key resizing; Svelte's static check classifies role="separator" as non-interactive. -->
<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<div
  role="separator"
  tabindex="0"
  aria-orientation={orientation}
  aria-label={label}
  aria-valuemin={min}
  aria-valuemax={max}
  aria-valuenow={Math.round(value)}
  {title}
  data-testid={dataTestId}
  data-split-sash={dataSplitSash}
  data-split-handle
  data-split-orientation={orientation}
  data-dragging={dragging ? "true" : undefined}
  class="split-handle {className}"
  style={zIndex !== undefined ? `${style};z-index:${zIndex}` : style || undefined}
  {onpointerdown}
  {onpointermove}
  {onpointerup}
  {onpointercancel}
  {onkeydown}
  {ondblclick}
>
  {#if children}{@render children()}{/if}

  <button
    bind:this={triggerEl}
    type="button"
    data-split-trigger={popoverId}
    data-testid={dataTestId ? `${dataTestId}-trigger` : "split-handle-trigger"}
    data-orientation={orientation}
    data-align={handleAlign}
    aria-label={cleanHeading}
    aria-haspopup="dialog"
    aria-expanded={open}
    title={cleanHeading}
    class="split-trigger"
    onpointerdown={(event) => event.stopPropagation()}
    ondblclick={(event) => event.stopPropagation()}
    onclick={togglePopover}
  >
    {#if orientation === "vertical"}
      <svg class="w-3.5 h-3.5" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
        <path d="M8 9l-3 3 3 3M16 9l3 3-3 3M5 12h14" />
      </svg>
    {:else}
      <span aria-hidden="true" class="split-grip"><span class="split-grip-bar"></span></span>
    {/if}
  </button>

  <span class="sr-only" role="status" aria-live="polite">{announcement}</span>
</div>

{#if open && PopoverComponent}
  <PopoverComponent
    {popoverId}
    {triggerEl}
    {orientation}
    heading={cleanHeading}
    {value}
    {min}
    {max}
    {defaultValue}
    {step}
    {decreaseLabel}
    {increaseLabel}
    {resetLabel}
    {presets}
    onStep={(delta) => applyValue(value + delta)}
    onSelectPreset={applyValue}
    onReset={handleReset}
    onDismiss={closePopover}
  />
{/if}

<style>
  .split-handle:not(.absolute):not(.fixed):not(.sticky) {
    position: relative;
  }
  .split-trigger {
    position: absolute;
    display: flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    border-radius: var(--gp-r-full);
    opacity: 0.72;
    transition-property: color, background-color, border-color, opacity;
    transition-duration: var(--gp-dur-fast);
    transition-timing-function: var(--gp-ease-effect);
  }
  .split-trigger:focus-visible {
    outline: 2px solid rgb(var(--c-accent));
    outline-offset: 1px;
  }
  .split-trigger[data-orientation="vertical"] {
    width: 24px;
    height: 36px;
    border: 1px solid rgb(var(--c-border) / 0.65);
    background: rgb(var(--c-surface));
    color: rgb(var(--c-text-muted));
  }
  .split-trigger[data-orientation="vertical"]:hover {
    background: rgb(var(--c-surface-hover));
    color: rgb(var(--c-text));
    border-color: rgb(var(--c-accent) / 0.65);
  }
  .split-trigger[data-orientation="vertical"][aria-expanded="true"] {
    background: color-mix(in srgb, rgb(var(--c-accent)) 14%, rgb(var(--c-surface)));
    border-color: rgb(var(--c-accent) / 0.9);
    color: rgb(var(--c-accent));
  }
  .split-trigger[data-orientation="vertical"][data-align="center"] {
    top: 50%;
    left: 50%;
    transform: translate(-50%, -50%);
  }
  .split-trigger[data-orientation="vertical"][data-align="start"] {
    top: 50%;
    left: 0;
    transform: translateY(-50%);
  }
  .split-trigger[data-orientation="vertical"][data-align="end"] {
    top: 50%;
    right: 0;
    transform: translateY(-50%);
  }
  .split-trigger[data-orientation="horizontal"] {
    width: 40px;
    height: 24px;
  }
  .split-trigger[data-orientation="horizontal"][data-align="center"] {
    top: 50%;
    left: 50%;
    transform: translate(-50%, -50%);
  }
  .split-trigger[data-orientation="horizontal"][data-align="start"] {
    top: 0;
    left: 50%;
    transform: translateX(-50%);
  }
  .split-trigger[data-orientation="horizontal"][data-align="end"] {
    bottom: 0;
    left: 50%;
    transform: translateX(-50%);
  }
  .split-grip {
    height: 14px;
    width: 40px;
    border-radius: var(--gp-r-full);
    border: 1px solid rgb(var(--c-border) / 0.65);
    background: rgb(var(--c-surface));
    color: rgb(var(--c-text-muted));
    display: flex;
    align-items: center;
    justify-content: center;
  }
  .split-trigger:hover .split-grip {
    background: rgb(var(--c-surface-hover));
    border-color: rgb(var(--c-accent) / 0.65);
  }
  .split-trigger[aria-expanded="true"] .split-grip {
    background: rgb(var(--c-accent) / 0.15);
    border-color: rgb(var(--c-accent) / 0.9);
    color: rgb(var(--c-accent));
  }
  .split-grip-bar {
    width: 16px;
    height: 2px;
    border-radius: var(--gp-r-full);
    background: currentColor;
  }
  .split-handle:hover .split-trigger,
  .split-handle:focus-within .split-trigger,
  .split-trigger[aria-expanded="true"],
  .split-trigger:hover,
  .split-trigger:focus-visible {
    opacity: 1;
  }
  @media (pointer: coarse) {
    .split-trigger {
      opacity: 1;
    }
  }
</style>
