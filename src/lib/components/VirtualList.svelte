<script lang="ts" generics="T">
  import { onDestroy, type Snippet } from "svelte";
  import {
    buildOffsets,
    clampVariableScrollTop,
    computeAnchorDelta,
    computeScaledScroll,
    computeVariableWindow,
    computeWindow,
    ensureNonEmptyVariableWindow,
    ensureNonEmptyWindow,
    rowIndexToScrollTop,
    windowTranslateY,
    type RowHeightChange,
    type VirtualWindow,
  } from "../dom/virtualWindow";
  import { createResizeObservation, observeResize } from "../dom/observeResize";
  import ScrollCue from "./ScrollCue.svelte";

  interface Props {
    /** Rows to window over. Omit and pass `itemCount` to render blanks. */
    items?: readonly T[];
    itemCount?: number;
    /**
     * Fixed row height in px; rows must not wrap while virtualizing. Optional
     * when `estimateRowHeight` is provided; with `variableHeight` it is the
     * initial estimate for rows not yet measured.
     */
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
     * Enables variable-height virtualization. Returns an estimated height in px
     * for rows not yet measured; mounted rows are measured via ResizeObserver
     * and cached by key (or index when `key` is omitted).
     */
    estimateRowHeight?: (item: T | undefined, index: number) => number;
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
    /**
     * Enable dynamic variable-height virtualization using `rowHeight` as the
     * initial estimated height and `ResizeObserver` to measure mounted rows.
     * Shorthand for `estimateRowHeight={() => rowHeight}`.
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
    /** Two-way bound reference to the underlying scroll container element. */
    scroller?: HTMLDivElement | undefined;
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
    /** Optional content rendered after the virtualized list inside the same scroller. */
    footer?: Snippet;
    class?: string;
    /** Optional class applied to the inner container wrapping the virtual spacer and footer. */
    contentClass?: string;
    /** Optional inline style string applied to the scroll container element. */
    scrollerStyle?: string;
    /** Optional ARIA role, live region, and label for the scroll container. */
    role?: string;
    ariaLive?: "off" | "polite" | "assertive";
    ariaLabel?: string;
    /**
     * When true in variable-height mode, adjust `scrollTop` by the height delta
     * of mounted rows above the viewport that resize so visible content stays anchored.
     */
    anchorScroll?: boolean;
    /** Called after variable-height row or footer measurements change. */
    onContentResize?: () => void;
    onscroll?: (event: Event) => void;
    onscrollend?: (event: Event) => void;
    onwheel?: (event: WheelEvent) => void;
    onkeydown?: (event: KeyboardEvent) => void;
    onpointerdown?: (event: PointerEvent) => void;
    ontouchstart?: (event: TouchEvent) => void;
    /**
     * Overlay a chevron on overflowing edges. Off by default: code panes and
     * diffs already have a real scrollbar, and an arrow there covers source.
     * File lists (explorer, the diff rail) opt in because their overflow is
     * otherwise silent.
     */
    scrollCue?: boolean;
    /** Notifies viewport-backed consumers whenever the visible row window moves. */
    onWindowChange?: (win: VirtualWindow, viewportHeight: number) => void;
    /** Bindable reference to the inner scrollable viewport element (alias of `scroller`). */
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
    /**
     * Make the scroll container keyboard-focusable (`tabindex="0"`,
     * `role="region"`). Off by default so interactive lists (`FileTreePanel`,
     * `DiffFileRail`, `Sidebar`) do not gain extra Tab stops; read-only panes
     * with non-interactive rows opt in so keyboard users can scroll them.
     */
    focusable?: boolean;
  }

  let {
    items,
    itemCount,
    rowHeight = 24,
    customWindow,
    estimateRowHeight,
    virtualize = true,
    variableHeight = false,
    overscan = 8,
    contentWidth = false,
    scrollTop = $bindable(0),
    scroller = $bindable<HTMLDivElement | undefined>(undefined),
    key,
    row,
    footer,
    class: className = "",
    contentClass = "",
    scrollerStyle,
    role,
    ariaLive,
    ariaLabel,
    anchorScroll = true,
    onContentResize,
    onscroll: onScrollProp,
    onscrollend: onScrollEndProp,
    onwheel: onWheelProp,
    onkeydown: onKeyDownProp,
    onpointerdown: onPointerDownProp,
    ontouchstart: onTouchStartProp,
    scrollCue = false,
    onWindowChange,
    scrollerEl = $bindable<HTMLDivElement | undefined>(undefined),
    scrollerClass = "",
    scrollerRole: scrollerRoleProp,
    scrollerAriaLabel,
    scrollerAriaActivedescendant,
    scrollerTabindex,
    onScrollerKeydown,
    onScrollerFocus,
    focusable = false,
  }: Props = $props();

  // `scrollerRole` and `role` both name the scroller's ARIA role.
  let scrollerRole = $derived(scrollerRoleProp ?? role);

  // `scrollerEl` and `scroller` name the same element for callers of either API.
  $effect(() => {
    scrollerEl = scroller;
  });

  let viewportHeight = $state(0);
  let footerEl: HTMLDivElement | undefined = $state();
  let isVariable = $derived(
    typeof estimateRowHeight === "function" || (variableHeight && virtualize)
  );

  const measuredHeights = new Map<string | number, number>();
  const rowMeta = new Map<Element, { key: string | number; index: number }>();
  let measureVersion = $state(0);

  let total = $derived(itemCount ?? items?.length ?? 0);

  let variableLayout = $derived.by(() => {
    if (!isVariable) return null;
    void measureVersion;
    const estimate = estimateRowHeight ?? (() => rowHeight);
    const heights = new Float64Array(total);
    for (let i = 0; i < total; i++) {
      const item = items?.[i];
      const k = key && item !== undefined ? key(item, i) : i;
      const measured = measuredHeights.get(k);
      if (measured !== undefined && Number.isFinite(measured) && measured > 0) {
        heights[i] = measured;
      } else {
        const est = estimate(item, i);
        heights[i] = Number.isFinite(est) && est > 0 ? est : 40;
      }
    }
    const offsets = buildOffsets(heights);
    const totalHeight = offsets[total] ?? 0;
    return { heights, offsets, totalHeight };
  });

  // Prune stale measured heights when items shrink significantly (e.g., capped logs).
  $effect(() => {
    if (!isVariable || !key || !items) return;
    if (measuredHeights.size <= total + 500) return;
    const liveKeys = new Set<string | number>();
    for (let i = 0; i < items.length; i++) {
      liveKeys.add(key(items[i]!, i));
    }
    for (const cachedKey of measuredHeights.keys()) {
      if (!liveKeys.has(cachedKey)) measuredHeights.delete(cachedKey);
    }
  });

  // Fixed-height mode renders from the clamped (and when >10M px, scaled)
  // anchor so million-row trees and 250k+ line files never overflow browser
  // CSS height limits. Variable-height mode renders from the clamped anchor:
  // when the list shrinks under a deep scroll, the raw bindable sits past the
  // content for a frame until the browser's async clamp round-trips. Window
  // AND translate both derive from the clamped value so the tail paints
  // immediately, and ensureNonEmpty*Window absorbs the residual float edge.
  let scrollGeom = $derived(computeScaledScroll(scrollTop, viewportHeight, total, rowHeight));
  let effectiveScrollTop = $derived(
    variableLayout
      ? clampVariableScrollTop(scrollTop, variableLayout.totalHeight, viewportHeight)
      : scrollGeom.logicalScrollTop
  );
  let custom = $derived(customWindow?.(scrollTop, viewportHeight, overscan) ?? null);

  let win = $derived(
    custom
      ? custom
      : variableLayout
      ? ensureNonEmptyVariableWindow(
          computeVariableWindow(variableLayout.offsets, effectiveScrollTop, viewportHeight, overscan),
          total,
          variableLayout.totalHeight,
          viewportHeight
        )
      : ensureNonEmptyWindow(
          computeWindow(effectiveScrollTop, viewportHeight, total, rowHeight, overscan),
          total,
          rowHeight,
          viewportHeight
        )
  );

  let spacerHeight = $derived(
    custom ? custom.spacerHeight : variableLayout ? variableLayout.totalHeight : scrollGeom.spacerHeight
  );
  let translateY = $derived(
    custom
      ? custom.translateY
      : variableLayout
      ? (variableLayout.offsets[win.start] ?? 0)
      : windowTranslateY(win.start, rowHeight, scrollTop, scrollGeom)
  );

  $effect(() => {
    onWindowChange?.(win, viewportHeight);
  });

  let keyedRows = $derived(
    key && items
      ? items.slice(win.start, win.end).map((item, i) => ({ item, index: win.start + i }))
      : null
  );

  const rowObserver = createResizeObservation((entries) => {
    const layout = variableLayout;
    if (!layout) return;
    const changes: RowHeightChange[] = [];
    let anyChanged = false;
    for (const entry of entries) {
      const meta = rowMeta.get(entry.target);
      if (!meta) continue;
      const borderBlock = entry.borderBoxSize?.[0]?.blockSize;
      const rawHeight =
        typeof borderBlock === "number" && Number.isFinite(borderBlock) && borderBlock > 0
          ? borderBlock
          : entry.contentRect.height;
      const nextHeight = Number.isFinite(rawHeight) && rawHeight > 0 ? rawHeight : 0;
      if (nextHeight <= 0) continue;
      const prevHeight = measuredHeights.get(meta.key) ?? layout.heights[meta.index] ?? nextHeight;
      if (Math.abs(nextHeight - prevHeight) > 0.5) {
        measuredHeights.set(meta.key, nextHeight);
        changes.push({ index: meta.index, oldHeight: prevHeight, newHeight: nextHeight });
        anyChanged = true;
      }
    }
    if (!anyChanged) return;
    if (anchorScroll && scroller && changes.length > 0) {
      const delta = computeAnchorDelta(layout.offsets, changes, scroller.scrollTop);
      if (Math.abs(delta) > 0.5) {
        const nextTop = Math.max(0, scroller.scrollTop + delta);
        scroller.scrollTop = nextTop;
        scrollTop = nextTop;
      }
    }
    measureVersion += 1;
    onContentResize?.();
  });

  onDestroy(() => {
    rowObserver.disconnect();
    rowMeta.clear();
  });

  function measureRow(node: HTMLElement, params: { key: string | number; index: number }) {
    rowMeta.set(node, params);
    rowObserver.observe(node);
    return {
      update(next: { key: string | number; index: number }) {
        rowMeta.set(node, next);
      },
      destroy() {
        rowObserver.unobserve(node);
        rowMeta.delete(node);
      },
    };
  }

  /** Returns the top offset in px of row `index` within the virtual spacer. */
  export function getRowOffset(index: number): number {
    const clamped = Math.max(0, Math.min(index, total));
    if (variableLayout) return variableLayout.offsets[clamped] ?? 0;
    return clamped * rowHeight;
  }

  /**
   * Scrolls to row `index` and synchronously updates `scrollTop` when `behavior`
   * is not `"smooth"` so the row mounts on the next Svelte `tick()`.
   */
  export function scrollToIndex(
    index: number,
    options: { align?: "start" | "center" | "end"; behavior?: ScrollBehavior } = {}
  ): void {
    const el = scroller;
    if (!el || index < 0 || index >= total) return;
    const align = options.align ?? "start";
    const behavior = options.behavior ?? "auto";
    const rowTop = getRowOffset(index);
    const rowH = variableLayout ? (variableLayout.heights[index] ?? 0) : rowHeight;
    let target = rowTop;
    if (align === "center") {
      target = Math.max(0, rowTop - Math.max(0, (el.clientHeight - rowH) / 2));
    } else if (align === "end") {
      target = Math.max(0, rowTop + rowH - el.clientHeight);
    }
    if (!variableLayout && scrollGeom.scaled) {
      // Fixed-height lists past MAX_VIRTUAL_SCROLL_HEIGHT scroll a scaled
      // spacer, so the logical row offset must be mapped into DOM space.
      target = rowIndexToScrollTop(index, total, rowHeight, el.clientHeight, rowTop - target);
    }
    const maxScroll = Math.max(0, el.scrollHeight - el.clientHeight);
    const clamped = Math.max(0, Math.min(target, maxScroll > 0 ? maxScroll : target));
    if (behavior === "smooth") {
      el.scrollTo({ top: clamped, behavior: "smooth" });
    } else {
      el.scrollTop = clamped;
      scrollTop = clamped;
    }
  }

  function handleKeydown(event: KeyboardEvent) {
    onScrollerKeydown?.(event);
    onKeyDownProp?.(event);
  }

  function handleScroll(event: Event) {
    scrollTop = (event.target as HTMLDivElement).scrollTop;
    onScrollProp?.(event);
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
    const el = footerEl;
    if (!el || !onContentResize) return;
    return observeResize(el, () => {
      onContentResize?.();
    });
  });

  // Honor an externally written scroll position (split-pane sync) and re-apply
  // when a hidden tab pane becomes visible again (`viewportHeight` 0 -> >0),
  // since `display: none` resets DOM `scrollTop` to 0 in browsers. The guard
  // breaks the feedback loop with our own scroll events.
  $effect(() => {
    const el = scroller;
    void viewportHeight;
    if (el && Math.abs(el.scrollTop - scrollTop) > 0.5) {
      el.scrollTop = scrollTop;
    }
  });
</script>

{#snippet listContent()}
  {#if virtualize}
    <div style="height: {spacerHeight}px; position: relative;">
      <div
        class="absolute top-0 {contentWidth ? 'left-0 w-max min-w-full' : 'inset-x-0'}"
        style="transform: translate3d(0, {translateY}px, 0);"
      >
        {#if key && keyedRows}
          {#each keyedRows as r (key(r.item, r.index))}
            {#if isVariable}
              <div use:measureRow={{ key: key(r.item, r.index), index: r.index }} style="display: flow-root;">
                {@render row(r.item, r.index)}
              </div>
            {:else}
              {@render row(r.item, r.index)}
            {/if}
          {/each}
        {:else}
          {#each { length: win.end - win.start } as _, i}
            {@const idx = win.start + i}
            {#if isVariable}
              <div use:measureRow={{ key: idx, index: idx }} style="display: flow-root;">
                {@render row(items?.[idx], idx)}
              </div>
            {:else}
              {@render row(items?.[idx], idx)}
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
  {#if footer}
    <div bind:this={footerEl} style="display: flow-root;">
      {@render footer()}
    </div>
  {/if}
{/snippet}

{#snippet body()}
  {#if contentClass}
    <div class={contentClass}>
      {@render listContent()}
    </div>
  {:else}
    {@render listContent()}
  {/if}
{/snippet}

{#if scrollCue}
  <div class="relative min-h-0 min-w-0 {className}">
    <!-- Justified: composite scroller roles (e.g. tree) and opt-in `focusable` read-only regions
       (WCAG 2.2 SC 2.1.1) make the scroller focusable; ScrollCue stays outside it. -->
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions a11y_no_noninteractive_tabindex a11y_no_static_element_interactions -->
    <div
      bind:this={scroller}
      onscroll={handleScroll}
      onscrollend={onScrollEndProp}
      onwheel={onWheelProp}
      onkeydown={handleKeydown}
      onfocus={onScrollerFocus}
      onpointerdown={onPointerDownProp}
      ontouchstart={onTouchStartProp}
      style={scrollerStyle}
      role={scrollerRole ?? (focusable ? "region" : undefined)}
      aria-live={ariaLive}
      aria-label={scrollerAriaLabel ?? ariaLabel}
      aria-activedescendant={scrollerAriaActivedescendant}
      tabindex={scrollerTabindex ?? (focusable ? 0 : undefined)}
      class="overflow-auto gp-scroll h-full {scrollerClass}"
    >
      {@render body()}
    </div>
    <ScrollCue target={scrollerEl} axis="y" />
  </div>
{:else}
  <!-- Justified: composite scroller roles (e.g. tree) and opt-in `focusable` read-only regions
       (WCAG 2.2 SC 2.1.1) make the scroller focusable; ScrollCue stays outside it. -->
  <!-- svelte-ignore a11y_no_noninteractive_element_interactions a11y_no_noninteractive_tabindex a11y_no_static_element_interactions -->
  <div
    bind:this={scroller}
    onscroll={handleScroll}
    onscrollend={onScrollEndProp}
    onwheel={onWheelProp}
    onkeydown={handleKeydown}
    onfocus={onScrollerFocus}
    onpointerdown={onPointerDownProp}
    ontouchstart={onTouchStartProp}
    style={scrollerStyle}
    role={scrollerRole ?? (focusable ? "region" : undefined)}
    aria-live={ariaLive}
    aria-label={scrollerAriaLabel ?? ariaLabel}
    aria-activedescendant={scrollerAriaActivedescendant}
    tabindex={scrollerTabindex ?? (focusable ? 0 : undefined)}
    class="overflow-auto gp-scroll relative {className} {scrollerClass}"
  >
    {@render body()}
  </div>
{/if}
