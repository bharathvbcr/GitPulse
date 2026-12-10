<script lang="ts">
  import { SlidersHorizontal } from "@lucide/svelte";
  import { interfaceStore } from "../stores/interfaceStore";
  import type { GraphWidthMode } from "../graph/graphLayout";
  import type { RefScope } from "../graph/refScope";
  import { LAYERS } from "../ui/layers";
  import { portal } from "../dom/portal";
  import { popover, popoverExit, restoreFocusTo } from "../ui/popover";
  import SettingSegment from "./SettingSegment.svelte";
  import SettingToggle from "./SettingToggle.svelte";

  let { open = $bindable(false) }: { open?: boolean } = $props();

  let triggerEl = $state<HTMLButtonElement | null>(null);

  const GRAPH_WIDTH_OPTIONS: readonly {
    value: GraphWidthMode;
    label: string;
    title: string;
  }[] = [
    { value: "balanced", label: "Balanced", title: "Balanced width keeps commit messages prominent" },
    { value: "wide", label: "Wide", title: "Wide graph viewport with more visible branch lanes" },
    { value: "full", label: "Full", title: "Use all safe graph space while preserving commit details" },
  ];

  const REF_SCOPE_OPTIONS: readonly {
    value: RefScope;
    label: string;
    title: string;
  }[] = [
    { value: "named", label: "Named refs", title: "Branches, remotes, tags and HEAD" },
    { value: "all", label: "All refs", title: "Also include custom namespaces and checkpoints" },
  ];

  const popoverOptions = $derived({
    anchor: { kind: "element" as const, element: triggerEl, gap: 6, align: "end" as const },
    dismiss: {
      inside: "[data-graph-display-popover], [data-graph-display-trigger]",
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
  class="gp-btn shrink-0 {open ? 'border-accent text-accent' : 'text-textMuted'}"
  data-size="sm"
  data-graph-display-trigger
  data-testid="graph-display-trigger"
  aria-haspopup="dialog"
  aria-expanded={open}
  aria-label="Graph display options"
  title="Graph display options"
  onclick={() => (open = !open)}
>
  <SlidersHorizontal size={12} aria-hidden="true" />
  <span class="hidden sm:inline">Display</span>
</button>

{#if open}
  <div
    use:portal={"body"}
    use:popover={popoverOptions}
    out:popoverExit
    data-graph-display-popover
    data-testid="graph-display-popover"
    role="dialog"
    aria-label="Graph display options"
    class="fixed gp-menu gp-pop w-72 shadow-float text-xs p-3 flex flex-col gap-3 select-none"
    style="z-index: {LAYERS.MENU}"
  >
    <div class="flex flex-col gap-1.5" data-popover-setting="graph-width">
      <span class="gp-label">Graph width</span>
      <SettingSegment
        ariaLabel="Graph width"
        options={GRAPH_WIDTH_OPTIONS}
        value={$interfaceStore.graphWidthMode}
        onselect={(mode) => interfaceStore.setGraphWidthMode(mode)}
      />
    </div>

    <div class="flex flex-col gap-1.5" data-popover-setting="ref-scope">
      <span class="gp-label">Refs drawn</span>
      <SettingSegment
        ariaLabel="Refs drawn"
        options={REF_SCOPE_OPTIONS}
        value={$interfaceStore.graphRefScope}
        onselect={(scope) => interfaceStore.setGraphRefScope(scope)}
      />
    </div>

    <div data-popover-setting="graph-avatars">
      <SettingToggle
        label="Author avatars"
        description="Initial badges beside commits in the graph."
        ariaLabel="Show author avatars in the commit graph"
        checked={$interfaceStore.showGraphAvatars}
        onchange={(next) => interfaceStore.setShowGraphAvatars(next)}
      />
    </div>
  </div>
{/if}
