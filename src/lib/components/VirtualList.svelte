<script lang="ts" generics="T">
  import type { Snippet } from "svelte";
  import {
    clampScrollTop,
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
    /** Fixed row height in px; rows must not wrap while virtualizing. */
    rowHeight?: number;
    /**
     * Optional custom window calculator for callers with variable row heights
     * (e.g. `AccessibleTree` using `sidebar/rowWindow.ts`). Keeps `VirtualList`
     * decoupled from variable-height offset math while sharing the scroller.
     */
    customWindow?: (
      scrollTop: number,
      viewportHeight: number,
      overscan: number,
    ) => { start: number; end: number; spacerHeight: number; translateY: number };
    /**
     * Set false to lay every row out in normal flow instead of windowing.
     *
     * When `variableHeight` is false (default), windowing positions row `n` at
     * `n * rowHeight`. When `variableHeight` is true, windowing stays active
     * and dynamically measures mounted row heights with `ResizeObserver`.
     */
    virtualize?: boolean;
    /**
     * Enable dynamic variable-height virtualization using `rowHeight` as the
     * initial estimated height and `ResizeObserver` to measure mounted rows.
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
    /** Bindable reference to the inner scrollable viewport element. */
    scrollerEl?: HTMLDivElement | undefined;
    /** Additional classes applied to the inner scroller element. */
    scrollerClass?: string;
    /** Optional ARIA role applied to the inner scroller (kept separate from ScrollCue). */
    scrollerRole?: string;
    /** Optional aria-label applied to the inner scroller. */
    scrollerAriaLabel?: string;
    /** Optional aria-activedescendant applied to the inner scroller. */
    scrollerAriaActivedescendant?: string;
    /** Optional tabindex applied to the inner scroller. */
    scrollerTabindex?: number;
    /** Optional keydown handler on the inner scroller. */
    onScrollerKeydown?: (event: KeyboardEvent) => void;
    /** Optional focus handler on the inner scroller. */
    onScrollerFocus?: (event: FocusEvent) => void;
  }

  let {
    items,
    itemCount,
    rowHeight = 24,
    customWindow,
    virtualize = true,
    variableHeight = false,
    overscan = 8,
    contentWidth = false,
    scrollTop = $bindable(0),
    key,
    row,
    class: className = "",
    scrollCue = false,
    scrollerEl = $bindable<HTMLDivElement | undefined>(undefined),
    scrollerClass = "",
    scrollerRole,
    scrollerAriaLabel,
    scrollerAriaActivedescendant,
    scrollerTabindex,
    onScrollerKeydown,
    onScrollerFocus,
  }: Props = $props();

  let viewportHeight = $state(0);
  let measureVersion = $state(0);

  let total = $derived(itemCount ?? items?.length ?? 0);
  let heightIndex = $derived(
    variableHeight && virtualize ? new VariableHeightIndex(total, rowHeight) : null
  );

  // Render from the clamped anchor: when the list shrinks under a deep
  // scroll (whitespace collapse, file switch), the raw bindable sits past
  // the content for a frame until the browser's async clamp round-trips.
  // Window AND translate both derive from the clamped value so the tail
  // paints immediately, and ensureNonEmptyWindow absorbs the residual float
  // edge where the clamped cap rounds past the last row. With fixed rows the
  // spacer stays at total * rowHeight, so the scrollbar keeps telling the
  // truth and the 0.5px sync guard lets the bindable converge on its own;
  // with `variableHeight` it is the measured total from the height index.
  // A `customWindow` overrides both and supplies its own spacer and offset.
  let totalHeight = $derived.by(() => {
    void measureVersion;
    return heightIndex ? heightIndex.totalHeight() : total * rowHeight;
  });

  let effectiveScrollTop = $derived.by(() => {
    void measureVersion;
    return heightIndex
      ? heightIndex.clampScrollTop(scrollTop, viewportHeight)
      : clampScrollTop(scrollTop, total, rowHeight, viewportHeight);
  });

  let custom = $derived(customWindow?.(scrollTop, viewportHeight, overscan) ?? null);

  let win = $derived.by(() => {
    void measureVersion;
    if (custom) return custom;
    if (heightIndex) {
      return heightIndex.computeWindow(effectiveScrollTop, viewportHeight, overscan);
    }
    return ensureNonEmptyWindow(
      computeWindow(effectiveScrollTop, viewportHeight, total, rowHeight, overscan),
      total,
      rowHeight,
      viewportHeight
    );
  });

  let spacerHeight = $derived(custom ? custom.spacerHeight : totalHeight);
  let translateY = $derived.by(() => {
    void measureVersion;
    if (custom) return custom.translateY;
    return heightIndex ? heightIndex.offsetOf(win.start) : win.start * rowHeight;
  });

  let keyedRows = $derived(
    key && items
      ? items.slice(win.start, win.end).map((item, i) => ({ item, index: win.start + i }))
      : null
  );

  let rowObserver: ResizeObserver | null = null;
  const observedRows = new Map<Element, number>();

  function handleRowResize(entries: ResizeObserverEntry[]) {
    const idx = heightIndex;
    if (!idx) return;
    const el = scrollerEl;
    const anchorTop = el ? el.scrollTop : scrollTop;
    let changed = false;
    let scrollDelta = 0;

    for (const entry of entries) {
      const rowIndex = observedRows.get(entry.target);
      if (rowIndex === undefined) continue;
      const boxHeight = entry.borderBoxSize?.[0]?.blockSize ?? entry.contentRect.height;
      if (!Number.isFinite(boxHeight) || boxHeight <= 0) continue;
      const oldTop = idx.offsetOf(rowIndex);
      const diff = idx.setHeight(rowIndex, boxHeight);
      if (diff !== 0) {
        changed = true;
        // Adjust scrollTop only when a row strictly above the current scroll anchor changed.
        if (anchorTop > 0 && oldTop < anchorTop) {
          scrollDelta += diff;
        }
      }
    }

    if (changed) {
      if (scrollDelta !== 0 && el) {
        const nextScroll = Math.max(0, el.scrollTop + scrollDelta);
        el.scrollTop = nextScroll;
        scrollTop = nextScroll;
      }
      measureVersion += 1;
    }
  }

  function measureRow(node: HTMLElement, index: number) {
    observedRows.set(node, index);
    if (typeof ResizeObserver !== "undefined") {
      if (!rowObserver) {
        rowObserver = new ResizeObserver(handleRowResize);
      }
      rowObserver.observe(node);
    }
    return {
      update(nextIndex: number) {
        observedRows.set(node, nextIndex);
      },
      destroy() {
        observedRows.delete(node);
        rowObserver?.unobserve(node);
      },
    };
  }

  $effect(() => {
    const active = variableHeight && virtualize;
    return () => {
      if (!active || observedRows.size === 0) {
        rowObserver?.disconnect();
        rowObserver = null;
      }
    };
  });

  function handleScroll(event: Event) {
    scrollTop = (event.target as HTMLDivElement).scrollTop;
  }

  $effect(() => {
    const el = scrollerEl;
    if (!el) return;
    return observeResize(el, (entries) => {
      // A bogus measurement (NaN / ±Infinity / negative) collapses to 0,
      // exactly how computeWindow treats degenerate viewports — it must not
      // poison the window math.
      const measured = entries[0]?.contentRect.height;
      viewportHeight = Number.isFinite(measured) && measured > 0 ? measured : 0;
    });
  });

  // Honor an externally written scroll position (split-pane sync) and re-apply
  // when a hidden tab pane becomes visible again (`viewportHeight` 0 -> >0),
  // since `display: none` resets DOM `scrollTop` to 0 in browsers. The guard
  // breaks the feedback loop with our own scroll events.
  $effect(() => {
    const el = scrollerEl;
    void viewportHeight;
    if (el && Math.abs(el.scrollTop - scrollTop) > 0.5) {
      el.scrollTop = scrollTop;
    }
  });
</script>

{#snippet scrollerBox(extraClass: string)}
  <!-- Justified: when scrollerRole is a composite role (e.g. tree), the scroller
       is focusable and handles keyboard navigation while ScrollCue stays outside it. -->
  <!-- svelte-ignore a11y_no_noninteractive_tabindex a11y_no_static_element_interactions -->
  <div
    bind:this={scrollerEl}
    role={scrollerRole}
    aria-label={scrollerAriaLabel}
    aria-activedescendant={scrollerAriaActivedescendant}
    tabindex={scrollerTabindex}
    onkeydown={onScrollerKeydown}
    onfocus={onScrollerFocus}
    onscroll={handleScroll}
    class="overflow-auto gp-scroll {extraClass} {scrollerClass}"
  >
    {#if virtualize}
      <div style="height: {spacerHeight}px; position: relative;">
        <div
          class="absolute top-0 {contentWidth ? 'left-0 w-max min-w-full' : 'inset-x-0'}"
          style="transform: translate3d(0, {translateY}px, 0);"
        >
          {#if key && keyedRows}
            {#each keyedRows as r (key(r.item, r.index))}
              {#if variableHeight}
                <div use:measureRow={r.index}>
                  {@render row(r.item, r.index)}
                </div>
              {:else}
                {@render row(r.item, r.index)}
              {/if}
            {/each}
          {:else}
            {#each { length: win.end - win.start } as _, i}
              {#if variableHeight}
                <div use:measureRow={win.start + i}>
                  {@render row(items?.[win.start + i], win.start + i)}
                </div>
              {:else}
                {@render row(items?.[win.start + i], win.start + i)}
              {/if}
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
  </div>
{/snippet}

{#if scrollCue}
  <div class="relative min-h-0 min-w-0 {className}">
    {@render scrollerBox("h-full")}
    <ScrollCue target={scrollerEl} axis="y" />
  </div>
{:else}
  {@render scrollerBox(`relative ${className}`)}
{/if}
