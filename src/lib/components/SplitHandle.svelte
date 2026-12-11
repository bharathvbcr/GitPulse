<script lang="ts">
  import { LAYERS } from "../ui/layers";

  /**
   * Accessible WAI-ARIA window splitter with always-visible single-click
   * inline stepper buttons (WCAG 2.2 SC 2.5.7 / Technique G219 & SC 2.5.8).
   */
  let {
    orientation,
    label,
    valuenow,
    valuemin,
    valuemax,
    title = undefined,
    dragging = false,
    class: className = "",
    style: styleAttr = "",
    zIndex = LAYERS.STICKY,
    testId = undefined,
    splitSashId = undefined,
    showLine = false,
    stepStartLabel,
    stepEndLabel,
    canStepStart = true,
    canStepEnd = true,
    onStepStart,
    onStepEnd,
    onpointerdown = undefined,
    onpointermove = undefined,
    onpointerup = undefined,
    onpointercancel = undefined,
    onkeydown = undefined,
    ondblclick = undefined,
  }: {
    orientation: "vertical" | "horizontal";
    label: string;
    valuenow: number;
    valuemin: number;
    valuemax: number;
    title?: string;
    dragging?: boolean;
    class?: string;
    style?: string;
    zIndex?: number;
    testId?: string;
    splitSashId?: string;
    showLine?: boolean;
    stepStartLabel: string;
    stepEndLabel: string;
    canStepStart?: boolean;
    canStepEnd?: boolean;
    onStepStart: () => void;
    onStepEnd: () => void;
    onpointerdown?: (event: PointerEvent) => void;
    onpointermove?: (event: PointerEvent) => void;
    onpointerup?: (event: PointerEvent) => void;
    onpointercancel?: (event: PointerEvent) => void;
    onkeydown?: (event: KeyboardEvent) => void;
    ondblclick?: (event: MouseEvent) => void;
  } = $props();

  const stop = (e: Event) => e.stopPropagation();
  const step = (e: MouseEvent, enabled: boolean, fn: () => void) => {
    e.stopPropagation();
    if (enabled) fn();
  };
  const vertical = $derived(orientation === "vertical");
</script>

<!-- Justified: WAI-ARIA 1.2 Window Splitter pattern requires a focusable separator. -->
<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
<div
  role="separator"
  tabindex="0"
  aria-orientation={orientation}
  aria-label={label}
  aria-valuenow={valuenow}
  aria-valuemin={valuemin}
  aria-valuemax={valuemax}
  {title}
  data-testid={testId}
  data-split-sash={splitSashId}
  data-split-handle={orientation}
  class="gp-split-handle select-none group {/\b(absolute|fixed)\b/.test(className) ? '' : 'relative'} {vertical ? 'cursor-col-resize' : 'cursor-row-resize'} {dragging ? 'bg-accent/50' : ''} {className}"
  style="z-index: {zIndex}; {styleAttr}"
  {onpointerdown}
  {onpointermove}
  {onpointerup}
  {onpointercancel}
  {onkeydown}
  {ondblclick}
>
  {#if showLine}
    <span
      aria-hidden="true"
      class="pointer-events-none transition-colors bg-border group-hover:bg-accent/70 group-focus-visible:bg-accent {vertical ? 'w-px h-full group-hover:w-0.5' : 'h-px w-full group-hover:h-0.5'}"
    ></span>
  {/if}
  <div
    class="gp-split-steppers"
    data-orientation={orientation}
    role="group"
    aria-label="{label} controls"
    onpointerdown={stop}
    ondblclick={stop}
  >
    {#each [0, 1] as idx}
      {@const start = idx === 0}
      {@const enabled = start ? canStepStart : canStepEnd}
      {@const btnLabel = start ? stepStartLabel : stepEndLabel}
      <button
        type="button"
        tabindex="-1"
        class="gp-icon-btn shrink-0 disabled:opacity-35 disabled:cursor-not-allowed"
        data-size="sm"
        data-split-step={start ? "start" : "end"}
        aria-label={btnLabel}
        title={btnLabel}
        disabled={!enabled}
        onpointerdown={stop}
        onclick={(e) => step(e, enabled, start ? onStepStart : onStepEnd)}
      >
        <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d={vertical ? (start ? "m15 18-6-6 6-6" : "m9 18 6-6-6-6") : (start ? "m18 15-6-6-6 6" : "m6 9 6 6 6-6")} /></svg>
      </button>
    {/each}
  </div>
</div>

<style>
  .gp-split-handle { overflow: visible; }
  .gp-split-steppers {
    position: absolute;
    left: 50%;
    top: 50%;
    transform: translate(-50%, -50%);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    gap: 2px;
    padding: 1px;
    border-radius: var(--gp-r-full);
    border: 1px solid rgb(var(--c-border) / 0.65);
    background: rgb(var(--c-surface) / 0.94);
    box-shadow: var(--shadow-bubble);
    cursor: default;
  }
  .gp-split-steppers[data-orientation="vertical"] { flex-direction: column; }
  .gp-split-steppers[data-orientation="horizontal"] { flex-direction: row; }
</style>
