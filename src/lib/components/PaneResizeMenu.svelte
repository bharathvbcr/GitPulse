<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script module lang="ts">
  let menuCount = 0;
  const loadPopover = () => import("./PaneResizePopover.svelte");
</script>

<script lang="ts">
  /**
   * A pane header's button for resizing with single clicks, beside the pane's
   * drag handle (WCAG 2.2, 2.5.7: nothing needs a drag). The menu itself loads
   * on first use.
   */
  import ChevronsUpDown from "@lucide/svelte/icons/chevrons-up-down";
  import { restoreFocusTo } from "../ui/popover";
  import LazyMount from "./LazyMount.svelte";

  let {
    label,
    value,
    min,
    max,
    defaultValue,
    step,
    orientation,
    unit = "px",
    compactValue,
    wideValue,
    testid,
    onChange,
    onReset,
  }: {
    /** Names the button and the menu, e.g. "Resize sidebar". */
    label: string;
    value: number;
    min: number;
    max: number;
    defaultValue: number;
    step: number;
    /** "horizontal" resizes a width, "vertical" a height. */
    orientation: "horizontal" | "vertical";
    unit?: "px" | "%";
    compactValue?: number;
    wideValue?: number;
    testid: string;
    onChange: (next: number) => void;
    /** Replaces the Default size with a reset whose result is not one number. */
    onReset?: () => void;
  } = $props();

  const menuId = `pane-resize-${++menuCount}`;
  let open = $state(false);
  let trigger: HTMLButtonElement | undefined = $state();

  function close(restoreFocus = false) {
    open = false;
    if (restoreFocus) restoreFocusTo(trigger);
  }
</script>

<button
  bind:this={trigger}
  type="button"
  class="gp-icon-btn shrink-0 {open ? 'bg-surfaceHover text-textPrimary' : ''}"
  data-size="sm"
  data-pane-resize-id={menuId}
  data-testid={testid}
  aria-label={label}
  aria-haspopup="menu"
  aria-expanded={open}
  title={label}
  onpointerdown={(event) => event.stopPropagation()}
  ondblclick={(event) => event.stopPropagation()}
  onclick={(event) => {
    event.stopPropagation();
    open = !open;
  }}
>
  <ChevronsUpDown size={12} class={orientation === "horizontal" ? "rotate-90" : ""} aria-hidden="true" />
</button>

{#if open}
  <LazyMount
    load={loadPopover}
    name="Resize menu"
    props={{
      menuId,
      label,
      trigger,
      value,
      min,
      max,
      defaultValue,
      step,
      unit,
      compactValue,
      wideValue,
      testid,
      onChange,
      onReset,
      onClose: close,
    }}
  />
{/if}
