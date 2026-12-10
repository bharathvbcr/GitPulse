<script lang="ts" generics="T">
  import type { Snippet } from "svelte";
  import {
    clampScrollTop,
    computeScrollMetrics,
    computeWindow,
    domScrollTopToLogical,
    ensureNonEmptyWindow,
    logicalScrollTopToDom,
    rowTranslateY,
    type VirtualWindow,
  } from "../dom/virtualWindow";
  import { observeResize } from "../dom/observeResize";
  import ScrollCue from "./ScrollCue.svelte";

  interface Props {
    /** Rows to window over. Omit and pass `itemCount` to render blanks. */
    items?: readonly T[];
    itemCount?: number;
    /**
     * Global row index corresponding to `items[0]`. Defaults to `0` (full list).
     * When a Web Worker supplies only the active viewport window, pass the
     * window's starting row index here together with `itemCount`.
     */
    windowOffset?: number;
    /** Fixed row height in px; rows must not wrap while virtualizing. */
    rowHeight: number;
    /**
     * Set false to lay every row out in normal flow instead of windowing.
     *
     * Windowing positions row `n` at `n * rowHeight`, so it is only correct
     * while every row really is that tall. A row that wraps is not: it draws
     * over its neighbours and its own overflow is clipped away. Callers that
     * allow wrapping turn this off and accept rendering the whole list, which
     * is why they also have to bound how much they will render.
     */
    virtualize?: boolean;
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
     * Two-way bound logical scroll position (`rowIndex * rowHeight`). Binding
     * several lists to one variable keeps split panes scrolling in lockstep,
     * even when the physical DOM spacer is height-scaled.
     */
    scrollTop?: number;
    /**
     * Notifies callers whenever the active `[start, end)` row window changes.
     */
    onwindowchange?: (win: VirtualWindow) => void;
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
    windowOffset = 0,
    rowHeight,
    virtualize = true,
    overscan = 8,
    contentWidth = false,
    scrollTop = $bindable(0),
    onwindowchange,
    key,
    row,
    class: className = "",
    scrollCue = false,
  }: Props = $props();

  let scroller: HTMLDivElement | undefined = $state();
  let viewportHeight = $state(0);

  let total = $derived(itemCount ?? items?.length ?? 0);
  let metrics = $derived(computeScrollMetrics(total, rowHeight, viewportHeight));
  // Render from the clamped logical anchor: when the list shrinks under a deep
  // scroll (whitespace collapse, file switch), the raw bindable sits past
  // the content for a frame until the browser's async clamp round-trips.
  // Window AND translate both derive from the clamped value so the tail
  // paints immediately, and ensureNonEmptyWindow absorbs the residual float
  // edge where the clamped cap rounds past the last row.
  let effectiveScrollTop = $derived(clampScrollTop(scrollTop, total, rowHeight, viewportHeight));
  let effectiveDomScrollTop = $derived(
    logicalScrollTopToDom(effectiveScrollTop, total, rowHeight, viewportHeight),
  );
  let win = $derived(
    ensureNonEmptyWindow(
      computeWindow(effectiveScrollTop, viewportHeight, total, rowHeight, overscan),
      total,
      rowHeight,
      viewportHeight
    )
  );
  let translateY = $derived(
    rowTranslateY(win.start, effectiveScrollTop, effectiveDomScrollTop, rowHeight, metrics.scaled),
  );

  function itemAt(globalIndex: number): T | undefined {
    if (!items) return undefined;
    const localIndex = globalIndex - windowOffset;
    return localIndex >= 0 && localIndex < items.length ? items[localIndex] : undefined;
  }

  let keyedRows = $derived.by(() => {
    if (!key || !items) return null;
    const out: Array<{ item: T; index: number }> = [];
    for (let idx = win.start; idx < win.end; idx += 1) {
      const item = itemAt(idx);
      if (item !== undefined) out.push({ item, index: idx });
    }
    return out;
  });

  function handleScroll(event: Event) {
    const rawDomTop = (event.target as HTMLDivElement).scrollTop;
    scrollTop = domScrollTopToLogical(rawDomTop, total, rowHeight, viewportHeight);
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

  $effect(() => {
    onwindowchange?.(win);
  });

  // Honor an externally written logical scroll position (split-pane sync,
  // go-to-line, reveal). The guard breaks the feedback loop with our own
  // scroll events.
  $effect(() => {
    const el = scroller;
    const targetDomTop = logicalScrollTopToDom(scrollTop, total, rowHeight, viewportHeight);
    if (el && Math.abs(el.scrollTop - targetDomTop) > 0.5) {
      el.scrollTop = targetDomTop;
    }
  });
</script>

{#snippet body()}
  {#if virtualize}
    <div style="height: {metrics.spacerHeight}px; position: relative;">
      <div
        class="absolute top-0 {contentWidth ? 'left-0 w-max min-w-full' : 'inset-x-0'}"
        style="transform: translate3d(0, {translateY}px, 0);"
      >
        {#if key && keyedRows}
          {#each keyedRows as r (key(r.item, r.index))}
            {@render row(r.item, r.index)}
          {/each}
        {:else}
          {#each { length: win.end - win.start } as _, i}
            {@render row(itemAt(win.start + i), win.start + i)}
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
        {@render row(itemAt(i), i)}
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
