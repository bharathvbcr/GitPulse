<script module lang="ts">
  let menuInstanceCounter = 0;
  const loadPaneResizePopover = () => import("./PaneResizePopover.svelte");
</script>

<script lang="ts">
  /**
   * Single-pointer resize menu trigger for pane headers (WCAG 2.2 SC 2.5.7 / 2.5.8).
   *
   * Pairs with each pane's existing `role="separator"` splitter without altering
   * drag or arrow-key handlers: one click lazy-mounts `PaneResizePopover` with
   * Smaller, Larger, Compact, Default, and Wide actions (all >= 24x24 CSS px).
   */
  import { ChevronsUpDown } from "@lucide/svelte";
  import { restoreFocusTo } from "../ui/popover";
  import LazyMount from "./LazyMount.svelte";

  let {
    label,
    value,
    min,
    max,
    defaultValue,
    step = 24,
    orientation = "horizontal",
    unit = "px",
    align = "end",
    place = "below",
    compactValue,
    wideValue,
    testid,
    onChange,
    onReset,
  }: {
    /** Accessible name for the trigger button and menu (e.g. "Resize sidebar"). */
    label: string;
    /** Current pane size in `unit` (px or %). */
    value: number;
    min: number;
    max: number;
    defaultValue: number;
    step?: number;
    orientation?: "horizontal" | "vertical";
    unit?: "px" | "%";
    align?: "start" | "end";
    place?: "below" | "above";
    compactValue?: number;
    wideValue?: number;
    testid?: string;
    onChange: (next: number) => void;
    /** Optional override for the Default preset (e.g. equalizing a split branch). */
    onReset?: () => void;
  } = $props();

  const instanceId = `pane-resize-${++menuInstanceCounter}`;

  let open = $state(false);
  let triggerEl: HTMLButtonElement | undefined = $state();

  function closeMenu(restoreFocus = false) {
    open = false;
    if (restoreFocus) restoreFocusTo(triggerEl);
  }
</script>

<button
  bind:this={triggerEl}
  type="button"
  class="gp-icon-btn shrink-0 {open ? 'bg-surfaceHover text-textPrimary' : ''}"
  data-size="sm"
  data-pane-resize-trigger
  data-pane-resize-id={instanceId}
  data-testid={testid}
  aria-label={label}
  aria-haspopup="menu"
  aria-expanded={open}
  title={label}
  onpointerdown={(event) => event.stopPropagation()}
  onclick={(event) => {
    event.stopPropagation();
    open = !open;
  }}
>
  <ChevronsUpDown size={12} class={orientation === "horizontal" ? "rotate-90" : ""} aria-hidden="true" />
</button>

{#if open}
  <LazyMount
    load={loadPaneResizePopover}
    name="Resize menu"
    props={{
      instanceId,
      label,
      triggerEl,
      value,
      min,
      max,
      defaultValue,
      step,
      unit,
      align,
      place,
      compactValue,
      wideValue,
      testid,
      onChange,
      onReset,
      onClose: closeMenu,
    }}
  />
{/if}
