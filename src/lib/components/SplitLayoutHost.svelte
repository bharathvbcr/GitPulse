<script lang="ts">
  import { Columns2, X } from "@lucide/svelte";
  import { layoutEngineStore } from "../layouts/layoutEngineStore";
  import type { LayoutDocument, LayoutRef, PaneKind } from "../layouts/types";
  import { interfaceStore } from "../stores/interfaceStore";
  import { repoStore } from "../stores/repoStore";
  import SplitLayoutNode from "./SplitLayoutNode.svelte";

  let {
    layout,
    layoutRef = null,
    onClose,
  }: {
    layout: LayoutDocument;
    layoutRef?: LayoutRef | null;
    onClose?: () => void;
  } = $props();

  function handleOpenPane(kind: PaneKind) {
    if (kind === "agents") {
      interfaceStore.setGlobalSurface("agents");
    } else if (kind === "tasks" || kind === "kanban") {
      interfaceStore.setGlobalSurface("tasks");
    } else if (kind === "code") {
      interfaceStore.setGlobalSurface("repository");
      repoStore.setActiveTab("code");
    } else if (kind === "diff") {
      interfaceStore.setGlobalSurface("repository");
      repoStore.setActiveTab("work");
    } else if (kind === "terminal") {
      interfaceStore.setGlobalSurface("repository");
      repoStore.setTerminalOpen(true);
    } else if (kind === "browser") {
      interfaceStore.setGlobalSurface("repository");
      repoStore.setActiveTab("work");
    }
    handleClose();
  }

  function handleClose() {
    if (onClose) {
      onClose();
    } else {
      layoutEngineStore.clearActiveLayout();
    }
  }
</script>

<div class="flex-1 flex flex-col min-w-0 min-h-0 bg-background" data-split-layout-host="true">
  <header class="flex items-center justify-between gap-2 px-3 py-1.5 bg-surface/80 shrink-0">
    <div class="flex items-center gap-2 min-w-0">
      <Columns2 size={14} class="text-accent shrink-0" />
      <span class="text-xs font-semibold text-textPrimary truncate">{layout.name}</span>
      {#if layoutRef}
        <span class="text-micro text-textMuted px-2 py-0.5 rounded-full border border-edge bg-background/60">
          {layoutRef.source === "repo" ? ".gitpulse/layouts.json" : "User layout"}
        </span>
      {/if}
      {#if layout.description}
        <span class="text-micro text-textMuted truncate hidden sm:inline">{layout.description}</span>
      {/if}
    </div>
    <button
      type="button"
      class="gp-btn text-micro"
      data-size="xs"
      onclick={handleClose}
      aria-label="Exit split layout"
    >
      <X size={12} />
      <span>Exit Split Layout</span>
    </button>
  </header>
  <div class="flex-1 flex min-w-0 min-h-0 p-1">
    <SplitLayoutNode node={layout.root} onOpenPane={handleOpenPane} />
  </div>
</div>
