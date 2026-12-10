<script lang="ts" generics="T">
  import type { Snippet } from "svelte";
  import {
    clampScrollTop,
    computeVariableWindow,
    computeWindow,
    ensureNonEmptyWindow,
    VariableHeightIndex,
  } from "../dom/virtualWindow";
  import { observeResize } from "../dom/observeResize";
  import ScrollCue from "./ScrollCue.svelte";

  interface Props {
    /** Rows to window over. Omit and pass `itemCount` to render blanks. */
    items?: readonly T[];
    itemCount?: number;
    /** Fixed row height in px (or estimated row height when `variableHeight` is true). */
    rowHeight: number;
    /**
     * Set false to lay every row out in normal flow instead of windowing.
     * Prefer `variableHeight={true}` for wrapped rows so virtualization stays active.
     */
    virtualize?: boolean;
    /**
     * Enable measured variable-height virtualization (e.g. for word-wrapped diffs
     * or rows with inline review comments). Keeps DOM node count bounded to the
     * visible viewport + overscan instead of mounting the entire list.
     */
    variableHeight?: boolean;
    overscan?: number;
    /**
     * Size the row container to its widest row instead of to the viewport.
     *
     * Off by default: for a list of truncating rows it would turn every long
     * label into horizontal scroll. The diff turns it on because its rows are
     * code — one shared horizontal scrollbar for the surface, and every row's
     * background running the full width of it, rather than a scrollbar per
     * row and tints that stop where the viewport used to end.
     */
    contentWidth?: boolean;
    /**
     * Two-way bound scroll position. Binding several lists to one variable
     * keeps split panes scrolling in lockstep.
     */
    scrollTop?: number;
    /**
     * Stable identity for a row. Without it rows are reused by index: scroll
     * and a row's DOM node simply shows whatever item now sits at that slot,
     * which is right for passive rows but wrong for rows holding focus or
     * state tied to their item (a stage button whose file just left the list
     * would be handed the next file, and a second Space would act on it).
     * With it a row's node follows its key, a removed item's node (and focus)
     * goes with it, and its neighbours keep theirs. Keys must be unique among
     * items and are ignored when `items` is not given.
     */
    key?: (item: T, index: number) => string | number;
    /** Receives the row item (undefined past a shorter column) and its index. */
    row: Snippet<[item: T | undefined, index: number]>;
    class?: string;
    /**
     * Overlay a chevron on overflowing edges. Off by default: code panes and
     * diffs already have a real scrollbar, and an arrow there covers source.
     * File lists (explorer, the diff rail) opt in because their overflow is
     * otherwise silent.
     */
    scrollCue?: boolean;
  }

  let {
    items,
    itemCount,
    rowHeight,
    virtualize = true,
    variableHeight = false,
    overscan = 8,
    contentWidth = false,
    scrollTop = $bindable(0),
    key,
    row,
    class: className = "",
    scrollCue = false,
  }: Props = $props();

  let scroller: HTMLDivElement | undefined = $state();
  let viewportHeight = $state(0);
  let heightVersion = $state(0);

  let total = $derived(itemCount ?? items?.length ?? 0);

  let heightIndex = $derived(
    virtualize && variableHeight ? new VariableHeightIndex(total, rowHeight) : null
  );

  let variableWindow = $derived.by(() => {
    if (!heightIndex) return null;
    // Subscribe to measured height updates.
    void heightVersion;
    return computeVariableWindow(heightIndex, scrollTop, viewportHeight, overscan);
  });

  // Render from the clamped anchor: when the list shrinks under a deep
  // scroll (whitespace collapse, file switch), the raw bindable sits past
  // the content for a frame until the browser's async clamp round-trips.
  // Window AND translate both derive from the clamped value so the tail
  // paints immediately, and ensureNonEmptyWindow absorbs the residual float
  // edge where the clamped cap rounds past the last row. The spacer below
  // stays at total * rowHeight, so the scrollbar keeps telling the truth and
  // the 0.5px sync guard lets the bindable converge on its own.
  let effectiveScrollTop = $derived(clampScrollTop(scrollTop, total, rowHeight, viewportHeight));
  let fixedWin = $derived(
    ensureNonEmptyWindow(
      computeWindow(effectiveScrollTop, viewportHeight, total, rowHeight, overscan),
      total,
      rowHeight,
      viewportHeight
    )
  );

  let win = $derived(
    variableWindow ? { start: variableWindow.start, end: variableWindow.end } : fixedWin
  );
  let spacerHeight = $derived(variableWindow ? variableWindow.totalHeight : total * rowHeight);
  let translateY = $derived(variableWindow ? variableWindow.offsetTop : win.start * rowHeight);

  let keyedRows = $derived(
    key && items
      ? items.slice(win.start, win.end).map((item, i) => ({ item, index: win.start + i }))
      : null
  );

  function recordMeasuredHeight(index: number, measured: number) {
    const idx = heightIndex;
    if (!idx || !Number.isFinite(measured) || measured <= 0) return;
    const rowTop = idx.offsetOf(index);
    const delta = idx.setHeight(index, measured);
    if (delta === 0) return;
    // Keep scroll position stable when a row above the current viewport changes height.
    if (scroller && scrollTop > 0 && rowTop < scrollTop) {
      const nextTop = Math.max(0, scrollTop + delta);
      scroller.scrollTop = nextTop;
      scrollTop = nextTop;
    }
    heightVersion += 1;
  }

  const observedNodes = new Map<Element, number>();
  let rowObserver: ResizeObserver | null = null;

  function ensureRowObserver(): ResizeObserver | null {
    if (typeof ResizeObserver === "undefined") return null;
    if (!rowObserver) {
      rowObserver = new ResizeObserver((entries) => {
        for (const entry of entries) {
          const index = observedNodes.get(entry.target);
          if (index === undefined) continue;
          const borderBox = entry.borderBoxSize?.[0]?.blockSize;
          const height =
            Number.isFinite(borderBox) && borderBox > 0
              ? borderBox
              : entry.contentRect.height;
          recordMeasuredHeight(index, height);
        }
      });
    }
    return rowObserver;
  }

  $effect(() => {
    return () => {
      rowObserver?.disconnect();
      rowObserver = null;
      observedNodes.clear();
    };
  });

  function measureRow(node: HTMLDivElement, index: number) {
    let currentIndex = index;
    const obs = ensureRowObserver();
    const sync = () => {
      const rect = node.getBoundingClientRect();
      if (rect.height > 0) recordMeasuredHeight(currentIndex, rect.height);
    };
    observedNodes.set(node, currentIndex);
    obs?.observe(node);
    sync();
    return {
      update(nextIndex: number) {
        currentIndex = nextIndex;
        observedNodes.set(node, currentIndex);
        sync();
      },
      destroy() {
        obs?.unobserve(node);
        observedNodes.delete(node);
      },
    };
  }

  function handleScroll(event: Event) {
    scrollTop = (event.target as HTMLDivElement).scrollTop;
  }

  $effect(() => {
    const el = scroller;
    if (!el) return;
    return observeResize(el, (entries) => {
      // A bogus measurement (NaN / ±Infinity / negative) collapses to 0,
      // exactly how computeWindow treats degenerate viewports — it must not
      // poison the window math.
      const measured = entries[0]?.contentRect.height;
      viewportHeight = Number.isFinite(measured) && measured > 0 ? measured : 0;
    });
  });

  // Honor an externally written scroll position (split-pane sync). The guard
  // breaks the feedback loop with our own scroll events.
  $effect(() => {
    const el = scroller;
    if (el && Math.abs(el.scrollTop - scrollTop) > 0.5) {
      el.scrollTop = scrollTop;
    }
  });
</script>

{#snippet body()}
  {#if virtualize}
    <div style="height: {spacerHeight}px; position: relative;">
      <div
        class="absolute top-0 {contentWidth ? 'left-0 w-max min-w-full' : 'inset-x-0'}"
        style="transform: translate3d(0, {translateY}px, 0);"
      >
        {#if variableHeight}
          {#if key && keyedRows}
            {#each keyedRows as r (key(r.item, r.index))}
              <div use:measureRow={r.index}>
                {@render row(r.item, r.index)}
              </div>
            {/each}
          {:else}
            {#each { length: win.end - win.start } as _, i}
              {@const rowIndex = win.start + i}
              <div use:measureRow={rowIndex}>
                {@render row(items?.[rowIndex], rowIndex)}
              </div>
            {/each}
          {/if}
        {:else if key && keyedRows}
          {#each keyedRows as r (key(r.item, r.index))}
            {@render row(r.item, r.index)}
          {/each}
        {:else}
          {#each { length: win.end - win.start } as _, i}
            {@render row(items?.[win.start + i], win.start + i)}
          {/each}
        {/if}
      </div>
    </div>
  {:else}
    <!-- Normal flow: each row takes the height its content needs, and the
         browser does the layout. Scroll binding still works, so split panes
         stay in lockstep. -->
    <div class={contentWidth ? "w-max min-w-full" : "contents"}>
      {#each { length: total } as _, i}
        {@render row(items?.[i], i)}
      {/each}
    </div>
  {/if}
{/snippet}

{#if scrollCue}
  <div class="relative min-h-0 min-w-0 {className}">
    <div bind:this={scroller} onscroll={handleScroll} class="overflow-auto gp-scroll h-full">
      {@render body()}
    </div>
    <ScrollCue target={scroller} axis="y" />
  </div>
{:else}
  <div bind:this={scroller} onscroll={handleScroll} class="overflow-auto gp-scroll relative {className}">
    {@render body()}
  </div>
{/if}
