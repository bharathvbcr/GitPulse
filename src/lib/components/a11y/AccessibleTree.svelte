<script module lang="ts">
  export interface TreeItemMeta {
    id: string;
    level: number;
    setSize: number;
    posInSet: number;
    selected: boolean;
    expanded?: boolean;
  }
</script>

<script lang="ts" generics="T">
  /**
   * Headless accessible tree primitive integrated with `VirtualList`.
   *
   * Enforces strict WAI-ARIA 1.2 `role="tree"` -> `role="treeitem"` DOM
   * ownership:
   * - Optional `header`, `loading`, `error`, and `empty` snippets render
   *   OUTSIDE `role="tree"`.
   * - `ScrollCue` renders as a sibling OUTSIDE `role="tree"` via `VirtualList`.
   * - Every rendered row is a `role="treeitem"` carrying `id`, `tabindex="-1"`,
   *   `aria-level`, `aria-setsize`, `aria-posinset`, `aria-selected`, and
   *   `aria-expanded` (when expandable).
   * - The `role="tree"` viewport manages `aria-activedescendant`, `tabindex="0"`,
   *   keyboard navigation, and focus.
   */
  import type { Snippet } from "svelte";
  import {
    buildRowOffsets,
    clampScrollTopToOffsets,
    rowTop,
    totalRowHeight,
    windowFromOffsets,
  } from "../../sidebar/rowWindow";
  import VirtualList from "../VirtualList.svelte";
  import type { VirtualWindow } from "../../dom/virtualWindow";

  interface Props {
    /** Flattened tree items to virtualize. Omit when the rows are windowed (`itemCount` + `itemAt`). */
    items?: readonly T[];
    /**
     * Total row count for a windowed tree whose rows are fetched a window at a
     * time. With it, `itemAt` resolves each index and an index not yet fetched
     * renders `placeholder` (still outside any `role="treeitem"`).
     */
    itemCount?: number;
    /** Resolves a row by index for a windowed tree. */
    itemAt?: (index: number) => T | undefined;
    /** Called with the visible window, so a windowed tree can fetch the rows it needs. */
    onWindowChange?: (win: VirtualWindow, viewportHeight: number) => void;
    /** Rendered for a windowed index whose row has not landed yet. */
    placeholder?: Snippet;
    /** Accessible name for the `role="tree"` viewport. */
    ariaLabel: string;
    /** Active descendant `id` for `aria-activedescendant` on `role="tree"`. */
    activeItemId?: string;
    /** Stable key builder for `VirtualList`. */
    key?: (item: T, index: number) => string | number;
    /** Fixed row height (px). Ignored when `rowHeights` is provided. */
    rowHeight?: number;
    /** Optional per-row heights (px) for variable-height trees. */
    rowHeights?: readonly number[];
    /** Virtual window overscan count. */
    overscan?: number;
    /** Size row container to widest row (enables horizontal scroll). */
    contentWidth?: boolean;
    /** Two-way bound scrollTop for the virtual viewport. */
    scrollTop?: number;
    /** Overlay `ScrollCue` outside `role="tree"`. */
    scrollCue?: boolean;
    /** Bindable reference to the inner scrollable `role="tree"` element. */
    scrollerEl?: HTMLDivElement | undefined;
    /** Builds required WAI-ARIA treeitem metadata for each item. */
    itemMeta: (item: T, index: number) => TreeItemMeta;
    /**
     * Renders the `role="treeitem"` row element. Receives the item, its index,
     * and the required ARIA attributes object to spread onto the `role="treeitem"`
     * container so callers preserve exact Tailwind styling, height, and drag/click
     * handlers without extra wrapper nodes that break flex/height layout.
     */
    row: Snippet<[item: T, index: number, treeItemAttrs: {
      id: string;
      role: "treeitem";
      tabindex: -1;
      "aria-level": number;
      "aria-setsize": number;
      "aria-posinset": number;
      "aria-selected": boolean;
      "aria-expanded": boolean | undefined;
    }]>;
    /** Optional header toolbar/filter slot rendered OUTSIDE `role="tree"`. */
    header?: Snippet;
    /** Optional loading state rendered OUTSIDE `role="tree"` when `isLoading` is true. */
    loading?: Snippet;
    /** Optional error state rendered OUTSIDE `role="tree"` when `isError` is true. */
    error?: Snippet;
    /** Optional empty state rendered OUTSIDE `role="tree"` when `items.length === 0`. */
    empty?: Snippet;
    isLoading?: boolean;
    isError?: boolean;
    /** Classes applied to the outer wrapper. */
    class?: string;
    /** Classes applied to the `VirtualList` container. */
    viewportClass?: string;
    /** Classes applied directly to the inner `role="tree"` scroller. */
    scrollerClass?: string;
    /** Keyboard handler attached to `role="tree"`. */
    onkeydown?: (event: KeyboardEvent) => void;
    /** Focus handler attached to `role="tree"`. */
    onfocus?: (event: FocusEvent) => void;
  }

  let {
    items = [],
    itemCount,
    itemAt,
    onWindowChange,
    placeholder,
    ariaLabel,
    activeItemId,
    key,
    rowHeight = 24,
    rowHeights,
    overscan = 8,
    contentWidth = false,
    scrollTop = $bindable(0),
    scrollCue = false,
    scrollerEl = $bindable<HTMLDivElement | undefined>(undefined),
    itemMeta,
    row: renderRow,
    header,
    loading,
    error,
    empty,
    isLoading = false,
    isError = false,
    class: className = "",
    viewportClass = "flex-1 min-h-0",
    scrollerClass = "",
    onkeydown,
    onfocus,
  }: Props = $props();

  let offsets = $derived(rowHeights ? buildRowOffsets(rowHeights) : null);
  let customWindow = $derived(
    offsets
      ? (scrollTop: number, viewportHeight: number, overscan: number) => {
          const clamped = clampScrollTopToOffsets(scrollTop, offsets, viewportHeight);
          const win = windowFromOffsets(clamped, viewportHeight, offsets, overscan);
          return {
            start: win.start,
            end: win.end,
            spacerHeight: totalRowHeight(offsets),
            translateY: rowTop(offsets, win.start),
          };
        }
      : undefined,
  );
  function treeAttrs(item: T, index: number) {
    const meta = itemMeta(item, index);
    return {
      id: meta.id,
      role: "treeitem" as const,
      tabindex: -1 as const,
      "aria-level": meta.level,
      "aria-setsize": meta.setSize,
      "aria-posinset": meta.posInSet,
      "aria-selected": meta.selected,
      "aria-expanded": meta.expanded,
    };
  }

  let stateSlot = $derived(
    isLoading && loading
      ? loading
      : isError && error
        ? error
        : (itemCount ?? items.length) === 0 && empty
          ? empty
          : null,
  );
</script>

<div class="flex flex-col min-h-0 {className}">
  {#if header}
    {@render header()}
  {/if}

  {#if stateSlot}
    <div class="min-h-0 flex-1 {viewportClass}">
      {@render stateSlot()}
    </div>
  {:else}
    <VirtualList
      items={itemCount === undefined ? items : undefined}
      {itemCount}
      {onWindowChange}
      {rowHeight}
      {customWindow}
      {overscan}
      {contentWidth}
      {key}
      bind:scrollTop
      bind:scrollerEl
      {scrollCue}
      class={viewportClass}
      scrollerClass="focus:outline-hidden {scrollerClass}"
      scrollerRole="tree"
      scrollerAriaLabel={ariaLabel}
      scrollerAriaActivedescendant={activeItemId}
      scrollerTabindex={0}
      onScrollerKeydown={onkeydown}
      onScrollerFocus={onfocus}
    >
      {#snippet row(item, index)}
        {@const resolved = item !== undefined ? item : itemAt?.(index)}
        {#if resolved !== undefined}
          {@render renderRow(resolved, index, treeAttrs(resolved, index))}
        {:else if placeholder}
          {@render placeholder()}
        {/if}
      {/snippet}
    </VirtualList>
  {/if}
</div>
