<script lang="ts">
  import { tick } from "svelte";
  import { Check, Minus, Plus } from "@lucide/svelte";
  import { portal } from "../dom/portal";
  import { LAYERS } from "../ui/layers";
  import { popover, popoverExit } from "../ui/popover";
  import {
    buildPaneResizePresets,
    clampPaneSize,
    stepPaneSize,
    type PaneResizePreset,
  } from "../ui/paneResize";

  let {
    instanceId,
    label,
    triggerEl,
    value,
    min,
    max,
    defaultValue,
    step = 24,
    unit = "px",
    align = "end",
    place = "below",
    compactValue,
    wideValue,
    testid,
    onChange,
    onReset,
    onClose,
  }: {
    instanceId: string;
    label: string;
    triggerEl: HTMLButtonElement | undefined;
    value: number;
    min: number;
    max: number;
    defaultValue: number;
    step?: number;
    unit?: "px" | "%";
    align?: "start" | "end";
    place?: "below" | "above";
    compactValue?: number;
    wideValue?: number;
    testid?: string;
    onChange: (next: number) => void;
    onReset?: () => void;
    onClose: (restoreFocus?: boolean) => void;
  } = $props();

  const effectiveMax = $derived(Math.max(min, max));
  const current = $derived(clampPaneSize(value, min, effectiveMax));
  const canShrink = $derived(current > min);
  const canGrow = $derived(current < effectiveMax);
  const presets = $derived<PaneResizePreset[]>(
    buildPaneResizePresets({
      min,
      max: effectiveMax,
      defaultValue,
      compactValue,
      wideValue,
    }),
  );

  const menuPopover = $derived({
    anchor: {
      kind: "element" as const,
      element: triggerEl,
      gap: 4,
      align,
      place,
    },
    estimate: { width: 176, height: 184 },
    inset: 8,
    dismiss: {
      inside: `[data-pane-resize-id="${instanceId}"]`,
      contextmenu: true,
      scroll: true,
      resize: true,
      escape: "none" as const,
    },
    onDismiss: () => onClose(false),
  });

  function applyStep(delta: -1 | 1) {
    const next = stepPaneSize(current, delta, step, min, effectiveMax);
    onClose(true);
    if (next !== current) onChange(next);
  }

  function applyPreset(preset: PaneResizePreset) {
    onClose(true);
    if (preset.id === "default" && onReset) {
      onReset();
      return;
    }
    onChange(preset.value);
  }

  function focusFirstItem(node: HTMLElement) {
    void tick().then(() => {
      node.querySelector<HTMLButtonElement>('button[role="menuitem"]:not(:disabled)')?.focus({ preventScroll: true });
    });
  }

  function onMenuKey(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      onClose(true);
      return;
    }
    if (event.key === "Tab") {
      onClose(true);
      return;
    }
    if (
      event.key !== "ArrowDown" &&
      event.key !== "ArrowUp" &&
      event.key !== "Home" &&
      event.key !== "End"
    ) {
      return;
    }
    const items = Array.from(
      event.currentTarget instanceof HTMLElement
        ? event.currentTarget.querySelectorAll<HTMLButtonElement>('button[role="menuitem"]:not(:disabled)')
        : [],
    );
    if (items.length === 0) return;
    event.preventDefault();
    event.stopPropagation();
    const at = items.indexOf(document.activeElement as HTMLButtonElement);
    let next = 0;
    if (event.key === "End") next = items.length - 1;
    else if (event.key === "ArrowDown") next = (at + 1) % items.length;
    else if (event.key === "ArrowUp") next = (at - 1 + items.length) % items.length;
    items[next]?.focus();
  }
</script>

<div
  use:focusFirstItem
  use:portal={"body"}
  use:popover={menuPopover}
  out:popoverExit
  data-pane-resize-menu
  data-pane-resize-id={instanceId}
  data-testid={testid ? `${testid}-popover` : undefined}
  class="fixed min-w-44 max-w-[calc(100vw-16px)] gp-menu gp-pop text-xs text-textPrimary"
  style="z-index: {LAYERS.MENU}"
  role="menu"
  aria-label={label}
  tabindex="-1"
  onkeydown={onMenuKey}
>
  <button
    type="button"
    role="menuitem"
    class="gp-menu-item min-h-6 {canShrink ? '' : 'opacity-40 cursor-not-allowed'}"
    disabled={!canShrink}
    aria-disabled={!canShrink}
    data-resize-action="smaller"
    onclick={() => applyStep(-1)}
  >
    <Minus size={12} class="shrink-0 text-textMuted" aria-hidden="true" />
    <span class="flex-1 min-w-0 truncate">Smaller</span>
    <span class="text-micro tabular-nums text-textMuted shrink-0">−{step}{unit}</span>
  </button>
  <button
    type="button"
    role="menuitem"
    class="gp-menu-item min-h-6 {canGrow ? '' : 'opacity-40 cursor-not-allowed'}"
    disabled={!canGrow}
    aria-disabled={!canGrow}
    data-resize-action="larger"
    onclick={() => applyStep(1)}
  >
    <Plus size={12} class="shrink-0 text-textMuted" aria-hidden="true" />
    <span class="flex-1 min-w-0 truncate">Larger</span>
    <span class="text-micro tabular-nums text-textMuted shrink-0">+{step}{unit}</span>
  </button>
  <div class="gp-menu-sep" role="separator"></div>
  {#each presets as preset (preset.id)}
    {@const isCurrent = Math.abs(current - preset.value) <= Math.max(1, Math.floor(step / 4))}
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item min-h-6"
      data-resize-preset={preset.id}
      onclick={() => applyPreset(preset)}
    >
      <span class="w-3 inline-flex items-center justify-center shrink-0" aria-hidden="true">
        {#if isCurrent}
          <Check size={12} class="text-accent" />
        {/if}
      </span>
      <span class="flex-1 min-w-0 truncate">{preset.label}</span>
      <span class="text-micro tabular-nums text-textMuted shrink-0">{preset.value}{unit}</span>
    </button>
  {/each}
</div>
