<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * The two places a dragged file can go that are not a pane: the page, which
   * opens it in Code, and the edge the closed dock comes out of.
   *
   * Both are drawn over the workspace rather than inside it, so that neither
   * the page nor the dock has to lay out anything for a drag that is usually
   * not happening.
   */
  import { onMount } from "svelte";
  import { openDroppedPaths } from "../files/openDropped";
  import { dropOnClosedDock } from "../files/openInDock";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { fileDropZone } from "../terminal/fileDropZone";
  import { terminalDropZones, type DropRect } from "../terminal/dropZoneRegistry";
  import { LAYERS } from "../ui/layers";

  let {
    page,
    workspace,
    dockOpen,
  }: {
    /** The node the active page is in. */
    page: HTMLElement | null | undefined;
    /** The node the page and the dock share. */
    workspace: HTMLElement | null | undefined;
    dockOpen: boolean;
  } = $props();

  /** Held over the shelf this long, the dock opens so a pane can be picked. */
  const SPRING_MS = 600;
  const SHELF_HEIGHT = 48;

  const drag = terminalDropZones.drag;
  let pageRect = $state<DropRect | null>(null);
  let shelfHeld = $state(false);
  let spring: ReturnType<typeof setTimeout> | null = null;

  const box = (node: HTMLElement | null | undefined): DropRect | null => {
    const rect = node?.getBoundingClientRect();
    return rect && rect.width > 0 && rect.height > 0 ? rect : null;
  };

  onMount(() => {
    const unregister = terminalDropZones.register({
      id: "code-page",
      // Dropped back on a tree, a drag is one that was thought better of.
      excludes: '[role="tree"]',
      getRect: () => box(page),
      element: () => page ?? null,
      // Files from another app land here through the window's own veil, which says the same thing larger.
      isVisible: () => Boolean(page && $drag && $drag.origin !== "native" && $repoStore.activeTab !== "mavi"),
      canSplitEdges: () => false,
      onHover: (region) => {
        pageRect = region ? box(page) : null;
      },
      onDrop: (paths) => {
        void openDroppedPaths(paths);
        return true;
      },
    });
    return () => {
      unregister();
      holdShelf(false);
    };
  });

  function holdShelf(held: boolean) {
    if (held === shelfHeld) return;
    shelfHeld = held;
    if (spring) clearTimeout(spring);
    spring = held ? setTimeout(() => repoStore.setTerminalOpen(true), SPRING_MS) : null;
  }

  const shelf = $derived($drag && !dockOpen && $currentRepoPath ? box(workspace) : null);
  // Taken away while held (the drag ended, or the dock opened): nothing is left to spring.
  $effect(() => {
    if (!shelf) holdShelf(false);
  });
</script>

{#if pageRect}
  <div
    class="fixed p-2 pointer-events-none"
    style="left: {pageRect.left}px; top: {pageRect.top}px; width: {pageRect.width}px; height: {pageRect.height}px; z-index: {LAYERS.DROP_OVERLAY}"
    data-testid="code-drop-overlay"
  >
    <div class="w-full h-full rounded-xl border-2 border-dashed border-accent/65 bg-accent/10 flex items-center justify-center">
      <span class="px-2.5 py-1 rounded-md bg-surface/95 border border-accent/65 text-meta font-medium text-textPrimary shadow-sm">
        Open in Code
      </span>
    </div>
  </div>
{/if}

{#if shelf}
  <div
    use:fileDropZone={{
      id: "closed-dock",
      isVisible: () => true,
      onHover: (region) => holdShelf(region !== null),
      onDrop: (paths, _region, filesOnly) => {
        void dropOnClosedDock(paths, filesOnly);
        return true;
      },
    }}
    class="fixed p-1.5"
    style="left: {shelf.left}px; top: {shelf.top + shelf.height - SHELF_HEIGHT}px; width: {shelf.width}px; height: {SHELF_HEIGHT}px; z-index: {LAYERS.DROP_OVERLAY}"
    data-testid="dock-drop-shelf"
    data-held={shelfHeld ? "true" : "false"}
  >
    <div
      class="w-full h-full rounded-lg border-2 border-dashed flex items-center justify-center text-meta font-medium text-textPrimary shadow-sm transition-colors {shelfHeld
        ? 'border-accent/65 bg-surfaceHover'
        : 'border-border bg-surface'}"
    >
      Drop to open in the dock
    </div>
  </div>
{/if}
