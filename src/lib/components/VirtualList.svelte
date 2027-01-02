<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts" generics="T">
  import type { Snippet } from "svelte";
  import {
    clampScrollTop,
    computeWindow,
    ensureNonEmptyWindow,
    nextRowSlots,
    NO_ROW_SLOTS,
  } from "../dom/virtualWindow";
  import { observeResize } from "../dom/observeResize";
  import ScrollCue from "./ScrollCue.svelte";
  import ScrollThumb from "./ScrollThumb.svelte";

  interface Props {
    /** Rows to window over. Omit and pass `itemCount` to render blanks. */
    items?: readonly T[];
    itemCount?: number;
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
     * Two-way bound scroll position. Binding several lists to one variable
     * keeps split panes scrolling in lockstep.
     */
    scrollTop?: number;
    /**
     * Stable identity for a row. Without it a row's DOM node belongs to its
     * index: it stays with that index while scrolling, is reused for another
     * one once it leaves the window (the scroller then takes any focus it
     * held), and shows whatever item the list puts at that index. Each row must
     * then be one element. That is right for passive rows but wrong for rows holding
     * focus or state tied to their item (a stage button whose file just left
     * the list would be handed the next file, and a second Space would act on
     * it).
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
    /** Optional ARIA role (e.g. "list" or "grid") applied to the row container or grid wrapper. */
    listRole?: string;
    /** Optional accessible label paired with `listRole`. */
    listLabel?: string;
    /** Optional total row count for `listRole="grid"` (including any header row). */
    ariaRowCount?: number;
    /** Optional column count for `listRole="grid"`. */
    ariaColCount?: number;
    /** Optional header snippet (e.g. visually hidden column headers) rendered inside a grid before the rowgroup. */
    header?: Snippet;
    /** Optional roving active row index so focus restoration tracks keyboard navigation across recycled slots. */
    activeRowIndex?: number | null;
  }

  let {
    items,
    itemCount,
    rowHeight,
    virtualize = true,
    overscan = 8,
    contentWidth = false,
    scrollTop = $bindable(0),
    key,
    row,
    class: className = "",
    scrollCue = false,
    listRole,
    listLabel,
    ariaRowCount,
    ariaColCount,
    header,
    activeRowIndex = null,
  }: Props = $props();

  let scroller: HTMLDivElement | undefined = $state();
  let band: HTMLDivElement | undefined = $state();
  let viewportHeight = $state(0);
  /** How wide the drawn rows make a content-wide list. */
  let bandWidth = $state(0);

  let total = $derived(itemCount ?? items?.length ?? 0);
  // Render from the clamped anchor: when the list shrinks under a deep
  // scroll (whitespace collapse, file switch), the raw bindable sits past
  // the content for a frame until the browser's async clamp round-trips.
  // Window AND translate both derive from the clamped value so the tail
  // paints immediately, and ensureNonEmptyWindow absorbs the residual float
  // edge where the clamped cap rounds past the last row. The spacer below
  // stays at total * rowHeight, so the scrollbar keeps telling the truth and
  // the 0.5px sync guard lets the bindable converge on its own.
  let effectiveScrollTop = $derived(clampScrollTop(scrollTop, total, rowHeight, viewportHeight));
  let win = $derived(
    ensureNonEmptyWindow(
      computeWindow(effectiveScrollTop, viewportHeight, total, rowHeight, overscan),
      total,
      rowHeight,
      viewportHeight
    )
  );

  let keyedRows = $derived(
    key && items
      ? items.slice(win.start, win.end).map((item, i) => ({ item, index: win.start + i }))
      : null
  );

  // Un-keyed rows are keyed by the slot they are drawn in, so scrolling rewrites
  // only the rows that enter, in the nodes of the rows that left.
  let heldSlots = NO_ROW_SLOTS;
  let rowSlots = $derived((heldSlots = nextRowSlots(heldSlots, win)));
  let rowIndexes = $derived(rowSlots.slots.map((_, i) => rowSlots.start + i));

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

  // The scroller and the spacer in it keep their size while the rows get wider or
  // narrower (others are drawn, or one changes its text), so nothing but this says
  // that the sideways bar has to be measured again.
  $effect(() => {
    const el = band;
    if (!el || !contentWidth) return;
    return observeResize(el, (entries) => {
      bandWidth = entries[0]?.contentRect.width ?? 0;
    });
  });

  // Focus inside an un-keyed row, followed across a move of the window. A row
  // that leaves gives its focus to the scroller: left in place it would sit on
  // another row, and dropped to the body it would take the keys away from the
  // tree or viewer around the list. A row that stays may still have been moved
  // in the DOM by a long jump, which drops its focus, so it is given back.
  let drawn = NO_ROW_SLOTS;
  let focused: { element: HTMLElement; row: number } | null = null;
  $effect.pre(() => {
    if (keyedRows || rowSlots === drawn) return;
    const start = drawn.start;
    drawn = rowSlots;
    const element = document.activeElement;
    if (!band || !(element instanceof HTMLElement) || !band.contains(element)) return;
    const position = Array.from(band.children).findIndex((child) => child.contains(element));
    if (position !== -1) focused = { element, row: start + position };
  });
  $effect(() => {
    const { start, slots } = rowSlots;
    const el = scroller;
    const targetRow = activeRowIndex;
    if (!focused || !el) return;
    const { element, row } = focused;
    focused = null;
    if (targetRow != null && band) {
      const targetInWindow = targetRow >= start && targetRow < start + slots.length;
      if (targetInWindow) {
        const rowNode = band.children[targetRow - start];
        if (rowNode instanceof HTMLElement) {
          const focusTarget =
            (rowNode.getAttribute("tabindex") === "0"
              ? rowNode
              : rowNode.querySelector<HTMLElement>('[tabindex="0"]')) ?? rowNode;
          const active = document.activeElement;
          const movedRow = targetRow !== row;
          if (active === document.body || movedRow || active === element) {
            if (active !== focusTarget) {
              focusTarget.focus({ preventScroll: true });
            }
          }
          return;
        }
      }
      const active = document.activeElement;
      if (active === document.body || active === element) {
        el.tabIndex = -1;
        el.focus({ preventScroll: true });
      }
      return;
    }
    const stays = row >= start && row < start + slots.length;
    const active = document.activeElement;
    if (active !== document.body && (stays || active !== element)) return;
    if (!stays) el.tabIndex = -1;
    (stays ? element : el).focus({ preventScroll: true });
  });

  // Honor an externally written scroll position (split-pane sync). The guard
  // breaks the feedback loop with our own scroll events.
  $effect(() => {
    const el = scroller;
    if (el && Math.abs(el.scrollTop - scrollTop) > 0.5) {
      el.scrollTop = scrollTop;
    }
  });

  let isGrid = $derived(listRole === "grid");
</script>

{#snippet body()}
  {#if virtualize}
    <div
      role={isGrid ? "grid" : undefined}
      aria-label={isGrid ? listLabel : undefined}
      aria-rowcount={isGrid ? ariaRowCount : undefined}
      aria-colcount={isGrid ? ariaColCount : undefined}
      style="height: {total * rowHeight}px; position: relative;"
    >
      {#if header}
        {@render header()}
      {/if}
      <!-- A recycled node changes place among the rows, and the browser's scroll
           anchoring would follow it and move the list. -->
      <div
        bind:this={band}
        role={isGrid ? "rowgroup" : listRole}
        aria-label={isGrid ? undefined : listLabel}
        class="absolute top-0 {contentWidth ? 'left-0 w-max min-w-full' : 'inset-x-0'}"
        style="transform: translate3d(0, {win.start * rowHeight}px, 0);"
        style:overflow-anchor={keyedRows ? undefined : "none"}
      >
        {#if key && keyedRows}
          {#each keyedRows as r (key(r.item, r.index))}
            {@render row(r.item, r.index)}
          {/each}
        {:else}
          {#each rowIndexes as index (rowSlots.slots[index - rowSlots.start])}
            {@render row(items?.[index], index)}
          {/each}
        {/if}
      </div>
    </div>
  {:else}
    <!-- Normal flow: each row takes the height its content needs, and the
         browser does the layout. Scroll binding still works, so split panes
         stay in lockstep. The wrapper has a box, so that a row growing taller
         is noticed by the bars. -->
    <div
      role={listRole}
      aria-label={listLabel}
      aria-rowcount={isGrid ? ariaRowCount : undefined}
      aria-colcount={isGrid ? ariaColCount : undefined}
      class={contentWidth ? "w-max min-w-full" : "w-full"}
    >
      {#if header}
        {@render header()}
      {/if}
      {#if isGrid}
        <div role="rowgroup" class="w-full">
          {#each { length: total } as _, i}
            {@render row(items?.[i], i)}
          {/each}
        </div>
      {:else}
        {#each { length: total } as _, i}
          {@render row(items?.[i], i)}
        {/each}
      {/if}
    </div>
  {/if}
{/snippet}

<div class="relative min-h-0 min-w-0 {className}">
  <div bind:this={scroller} onscroll={handleScroll} class="overflow-auto gp-scroll relative h-full">
    {@render body()}
  </div>
  <ScrollThumb target={scroller} revision={total * rowHeight} />
  <ScrollThumb target={scroller} axis="x" revision={bandWidth} />
  {#if scrollCue}<ScrollCue target={scroller} axis="y" />{/if}
</div>
