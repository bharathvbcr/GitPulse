<script lang="ts">
  import { SlidersHorizontal } from "@lucide/svelte";
  import { interfaceStore } from "../stores/interfaceStore";
  import { VIEW_NAV } from "../views/viewNav";
  import { LAYERS } from "../ui/layers";
  import { portal } from "../dom/portal";
  import { popover, popoverExit, restoreFocusTo } from "../ui/popover";
  import type { HeaderLabelMode } from "../ui/headerLabels";
  import type { StatusBarMode } from "../ui/statusBarMode";
  import Checkbox from "./Checkbox.svelte";
  import SettingSegment from "./SettingSegment.svelte";

  let { open = $bindable(false) }: { open?: boolean } = $props();

  let triggerEl = $state<HTMLButtonElement | null>(null);
  const hiddenViews = $derived($interfaceStore.hiddenViews);

  const HEADER_LABEL_OPTIONS: readonly {
    value: HeaderLabelMode;
    label: string;
    title: string;
  }[] = [
    { value: "auto", label: "Automatic", title: "Show words on header buttons when wide enough" },
    { value: "icons", label: "Icons only", title: "Keep header buttons to icons at every width" },
  ];

  const STATUS_BAR_OPTIONS: readonly {
    value: StatusBarMode;
    label: string;
    title: string;
  }[] = [
    { value: "full", label: "Full", title: "Branch, changes, commit cadence and shortcut hints" },
    { value: "minimal", label: "Compact", title: "Branch and anything needing attention only" },
    { value: "hidden", label: "Hidden", title: "No status bar unless something needs attention" },
  ];

  const popoverOptions = $derived({
    anchor: { kind: "element" as const, element: triggerEl, gap: 6, align: "end" as const },
    dismiss: {
      inside: "[data-header-display-popover], [data-header-display-trigger]",
      pointer: "pointerdown" as const,
      contextmenu: true,
      scroll: true,
      resize: true,
      escape: "capture" as const,
    },
    onDismiss: (reason: string) => {
      open = false;
      if (reason === "escape") restoreFocusTo(triggerEl);
    },
  });
</script>

<button
  bind:this={triggerEl}
  type="button"
  class="gp-icon-btn shrink-0 {open ? 'text-accent' : ''}"
  data-header-display-trigger
  data-testid="header-display-trigger"
  aria-haspopup="dialog"
  aria-expanded={open}
  aria-label="Customize header & status bar"
  title="Customize header & status bar"
  onclick={() => (open = !open)}
>
  <SlidersHorizontal size={14} aria-hidden="true" />
</button>

{#if open}
  <div
    use:portal={"body"}
    use:popover={popoverOptions}
    out:popoverExit
    data-header-display-popover
    data-testid="header-display-popover"
    role="dialog"
    aria-label="Header & status bar display"
    class="fixed gp-menu gp-pop w-72 shadow-float text-xs p-3 flex flex-col gap-3 select-none"
    style="z-index: {LAYERS.MENU}"
  >
    <div class="flex flex-col gap-1.5" data-popover-setting="view-visibility">
      <div class="flex items-center justify-between gap-2">
        <span class="gp-label">Views in header</span>
        {#if hiddenViews.length > 0}
          <button
            type="button"
            class="text-micro text-accent hover:underline cursor-pointer"
            onclick={() => interfaceStore.showAllViews()}
          >
            Show all
          </button>
        {/if}
      </div>
      <div class="grid grid-cols-2 gap-x-3 gap-y-1">
        {#each VIEW_NAV as item (item.id)}
          <Checkbox
            label={item.label}
            ariaLabel="Show {item.label} in the header"
            checked={!hiddenViews.includes(item.id)}
            onchange={(picked) => interfaceStore.setViewHidden(item.id, !picked)}
          />
        {/each}
      </div>
    </div>

    <div class="flex flex-col gap-1.5" data-popover-setting="header-labels">
      <span class="gp-label">Header button labels</span>
      <SettingSegment
        ariaLabel="Header button labels"
        options={HEADER_LABEL_OPTIONS}
        value={$interfaceStore.headerLabels}
        onselect={(mode) => interfaceStore.setHeaderLabels(mode)}
      />
    </div>

    <div class="flex flex-col gap-1.5" data-popover-setting="status-bar">
      <span class="gp-label">Status bar</span>
      <SettingSegment
        ariaLabel="Status bar detail"
        options={STATUS_BAR_OPTIONS}
        value={$interfaceStore.statusBarMode}
        onselect={(mode) => interfaceStore.setStatusBarMode(mode)}
      />
    </div>
  </div>
{/if}
