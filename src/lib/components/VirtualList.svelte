<script lang="ts" generics="T">
  import type { Snippet } from "svelte";
  import {
    clampScrollTop,
    computeWindow,
    ensureNonEmptyWindow,
  } from "../dom/virtualWindow";
  import { observeResize } from "../dom/observeResize";
  import ScrollCue from "./ScrollCue.svelte";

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
    /** Optional ARIA role applied to the inner scroller so ScrollCue remains outside composite widgets (e.g. role="tree"). */
    scrollerRole?: string;
    scrollerAriaLabel?: string;
    scrollerAriaActivedescendant?: string;
    scrollerTabindex?: number;
    onscrollerfocus?: (event: FocusEvent) => void;
    onscrollerkeydown?: (event: KeyboardEvent) => void;
    /** Bindable reference to the inner scrollable element. */
    scrollerEl?: HTMLDivElement;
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
    scrollerRole,
    scrollerAriaLabel,
    scrollerAriaActivedescendant,
    scrollerTabindex,
    onscrollerfocus,
    onscrollerkeydown,
    scrollerEl = $bindable(),
  }: Props = $props();

  let scroller: HTMLDivElement | undefined = $state();
  let viewportHeight = $state(0);

  $effect(() => {
    scrollerEl = scroller;
  });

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
    <div role={scrollerRole ? "none" : undefined} style="height: {total * rowHeight}px; position: relative;">
      <div
        role={scrollerRole ? "none" : undefined}
        class="absolute top-0 {contentWidth ? 'left-0 w-max min-w-full' : 'inset-x-0'}"
        style="transform: translate3d(0, {win.start * rowHeight}px, 0);"
      >
        {#if key && keyedRows}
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
    <div role={scrollerRole ? "none" : undefined} class={contentWidth ? "w-max min-w-full" : "contents"}>
      {#each { length: total } as _, i}
        {@render row(items?.[i], i)}
      {/each}
    </div>
  {/if}
{/snippet}

{#if scrollCue}
  <div class="relative min-h-0 min-w-0 {className}">
    <!-- Justified: when scrollerRole is supplied (e.g. role="tree"), the scroller
         hosts composite keyboard navigation while ScrollCue remains a sibling outside it. -->
    <!-- svelte-ignore a11y_no_noninteractive_tabindex a11y_no_static_element_interactions -->
    <div
      bind:this={scroller}
      role={scrollerRole}
      aria-label={scrollerAriaLabel}
      aria-activedescendant={scrollerAriaActivedescendant}
      tabindex={scrollerTabindex}
      onfocus={onscrollerfocus}
      onkeydown={onscrollerkeydown}
      onscroll={handleScroll}
      class="overflow-auto gp-scroll h-full focus:outline-hidden"
    >
      {@render body()}
    </div>
    <ScrollCue target={scroller} axis="y" />
  </div>
{:else}
  <!-- Justified: when scrollerRole is supplied (e.g. role="tree"), the scroller
       hosts composite keyboard navigation via tabindex and keydown handlers. -->
  <!-- svelte-ignore a11y_no_noninteractive_tabindex a11y_no_static_element_interactions -->
  <div
    bind:this={scroller}
    role={scrollerRole}
    aria-label={scrollerAriaLabel}
    aria-activedescendant={scrollerAriaActivedescendant}
    tabindex={scrollerTabindex}
    onfocus={onscrollerfocus}
    onkeydown={onscrollerkeydown}
    onscroll={handleScroll}
    class="overflow-auto gp-scroll relative focus:outline-hidden {className}"
  >
    {@render body()}
  </div>
{/if}
