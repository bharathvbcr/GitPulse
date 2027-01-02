<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import Check from "@lucide/svelte/icons/check";
  import Minus from "@lucide/svelte/icons/minus";
  import Plus from "@lucide/svelte/icons/plus";
  import { portal } from "../dom/portal";
  import { LAYERS } from "../ui/layers";
  import { popover, popoverExit } from "../ui/popover";
  import { paneSizePresets, stepPaneSize, type PaneSizePreset } from "../ui/paneHeight";

  let {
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
    onClose,
  }: {
    menuId: string;
    label: string;
    trigger: HTMLButtonElement | undefined;
    value: number;
    min: number;
    max: number;
    defaultValue: number;
    step: number;
    unit: "px" | "%";
    compactValue?: number;
    wideValue?: number;
    testid: string;
    onChange: (next: number) => void;
    onReset?: () => void;
    onClose: (restoreFocus?: boolean) => void;
  } = $props();

  const NAMES: Record<PaneSizePreset["id"], string> = { compact: "Compact", default: "Default", wide: "Wide" };
  const ceiling = $derived(Math.max(min, max));
  const smaller = $derived(stepPaneSize(value, -1, step, min, ceiling));
  const larger = $derived(stepPaneSize(value, 1, step, min, ceiling));
  const presets = $derived(paneSizePresets({ min, max: ceiling, defaultValue, compactValue, wideValue }));

  function choose(next: number) {
    onClose(true);
    if (next !== value) onChange(next);
  }

  function choosePreset(preset: PaneSizePreset) {
    if (preset.id === "default" && onReset) {
      onClose(true);
      onReset();
      return;
    }
    choose(preset.value);
  }
</script>

<div
  use:portal={"body"}
  use:popover={{
    anchor: { kind: "element", element: trigger, gap: 4, align: "end" },
    estimate: { width: 176, height: 184 },
    inset: 8,
    menuKeyboard: { restoreFocusTo: () => trigger },
    dismiss: {
      inside: `[data-pane-resize-id="${menuId}"]`,
      contextmenu: true,
      scroll: true,
      resize: true,
      escape: "capture",
    },
    onDismiss: () => onClose(false),
  }}
  out:popoverExit
  data-pane-resize-id={menuId}
  data-testid="{testid}-menu"
  class="fixed min-w-44 gp-menu gp-pop text-xs text-textPrimary"
  style="z-index: {LAYERS.MENU}"
  role="menu"
  aria-label={label}
  tabindex="-1"
  onkeydown={(event) => {
    if (event.key === "Tab") onClose(true);
  }}
>
  <button
    type="button"
    role="menuitem"
    class="gp-menu-item min-h-6 disabled:opacity-40"
    disabled={value <= min}
    onclick={() => choose(smaller)}
  >
    <Minus size={12} class="shrink-0 text-textMuted" aria-hidden="true" />
    <span class="flex-1">Smaller</span>
    <span class="text-micro tabular-nums text-textMuted">−{step}{unit}</span>
  </button>
  <button
    type="button"
    role="menuitem"
    class="gp-menu-item min-h-6 disabled:opacity-40"
    disabled={value >= ceiling}
    onclick={() => choose(larger)}
  >
    <Plus size={12} class="shrink-0 text-textMuted" aria-hidden="true" />
    <span class="flex-1">Larger</span>
    <span class="text-micro tabular-nums text-textMuted">+{step}{unit}</span>
  </button>
  <div class="gp-menu-sep" role="separator"></div>
  {#each presets as preset (preset.id)}
    {@const resets = preset.id === "default" && onReset !== undefined}
    <button type="button" role="menuitem" class="gp-menu-item min-h-6" data-resize-preset={preset.id} onclick={() => choosePreset(preset)}>
      <span class="w-3 inline-flex justify-center shrink-0" aria-hidden="true">
        {#if !resets && value === preset.value}<Check size={12} class="text-accent" />{/if}
      </span>
      <span class="flex-1">{resets ? "Equal shares" : NAMES[preset.id]}</span>
      {#if !resets}<span class="text-micro tabular-nums text-textMuted">{preset.value}{unit}</span>{/if}
    </button>
  {/each}
</div>
