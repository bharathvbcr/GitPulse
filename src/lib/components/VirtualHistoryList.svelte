<script lang="ts" generics="T">
  import type { Snippet } from "svelte";
  import { computeVirtualWindow, isNearBottom } from "../history/virtualWindow";
  import { LAYERS } from "../ui/layers";

  interface Props {
    items: readonly T[];
    itemHeight: number;
    getKey: (item: T, index: number) => string | number;
    mode?: "table" | "list";
    overscan?: number;
    colSpan?: number;
    tableAriaLabel?: string;
    listClass?: string;
    hasMore?: boolean;
    loadingMore?: boolean;
    loadMoreLabel?: string;
    statusText?: string;
    onLoadMore?: () => void;
    header?: Snippet;
    row: Snippet<[T, number]>;
  }

  let {
    items,
    itemHeight,
    getKey,
    mode = "list",
    overscan = 6,
    colSpan = 1,
    tableAriaLabel,
    listClass = "p-1.5 space-y-1",
    hasMore = false,
    loadingMore = false,
    loadMoreLabel = "Load more",
    statusText,
    onLoadMore,
    header,
    row,
  }: Props = $props();

  let containerEl = $state<HTMLDivElement | null>(null);
  let scrollTop = $state(0);
  let viewportHeight = $state(0);

  let windowState = $derived(
    computeVirtualWindow({
      totalCount: items.length,
      itemHeight,
      viewportHeight,
      scrollTop,
      overscan,
    }),
  );

  let visibleItems = $derived(items.slice(windowState.startIndex, windowState.endIndex));

  function handleScroll(event: Event) {
    const target = event.currentTarget as HTMLDivElement;
    scrollTop = target.scrollTop;
    if (
      hasMore &&
      !loadingMore &&
      onLoadMore &&
      isNearBottom(target.scrollTop, target.clientHeight, target.scrollHeight)
    ) {
      onLoadMore();
    }
  }

  $effect(() => {
    const el = containerEl;
    if (!el) return;
    const syncHeight = () => {
      viewportHeight = el.clientHeight;
    };
    syncHeight();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(syncHeight);
    observer.observe(el);
    return () => observer.disconnect();
  });

  // Clamp scrollTop when a new query shrinks the list so the viewport does not
  // stay scrolled past the end of the shorter result set.
  $effect(() => {
    const maxScroll = Math.max(0, windowState.totalHeight - viewportHeight);
    if (scrollTop > maxScroll && containerEl) {
      containerEl.scrollTop = 0;
      scrollTop = 0;
    }
  });
</script>

<div
  bind:this={containerEl}
  onscroll={handleScroll}
  class="flex-1 min-h-0 overflow-auto"
  data-virtual-viewport={mode}
  data-virtual-total={items.length}
  data-virtual-mounted={visibleItems.length}
>
  {#if mode === "table"}
    <table class="w-full text-left" aria-label={tableAriaLabel}>
      {#if header}
        <thead class="sticky top-0 bg-surface text-textMuted" style="z-index: {LAYERS.STICKY}">
          {@render header()}
        </thead>
      {/if}
      <tbody>
        {#if windowState.topSpacerHeight > 0}
          <tr aria-hidden="true" data-virtual-spacer="top">
            <td
              colspan={colSpan}
              style="height: {windowState.topSpacerHeight}px; padding: 0; border: 0;"
            ></td>
          </tr>
        {/if}
        {#each visibleItems as item, offset (getKey(item, windowState.startIndex + offset))}
          {@render row(item, windowState.startIndex + offset)}
        {/each}
        {#if windowState.bottomSpacerHeight > 0}
          <tr aria-hidden="true" data-virtual-spacer="bottom">
            <td
              colspan={colSpan}
              style="height: {windowState.bottomSpacerHeight}px; padding: 0; border: 0;"
            ></td>
          </tr>
        {/if}
      </tbody>
    </table>
  {:else}
    <div class={listClass}>
      {#if windowState.topSpacerHeight > 0}
        <div
          aria-hidden="true"
          data-virtual-spacer="top"
          style="height: {windowState.topSpacerHeight}px;"
        ></div>
      {/if}
      {#each visibleItems as item, offset (getKey(item, windowState.startIndex + offset))}
        {@render row(item, windowState.startIndex + offset)}
      {/each}
      {#if windowState.bottomSpacerHeight > 0}
        <div
          aria-hidden="true"
          data-virtual-spacer="bottom"
          style="height: {windowState.bottomSpacerHeight}px;"
        ></div>
      {/if}
    </div>
  {/if}

  {#if hasMore || loadingMore || statusText}
    <div class="flex items-center justify-between gap-2 px-3 py-2 text-micro text-textMuted">
      {#if statusText}
        <span class="min-w-0 truncate">{statusText}</span>
      {:else}
        <span></span>
      {/if}
      {#if hasMore || loadingMore}
        <button
          type="button"
          class="gp-btn shrink-0 focus-visible:ring-1 focus-visible:ring-accent"
          data-size="sm"
          disabled={loadingMore}
          onclick={() => onLoadMore?.()}
        >
          {loadingMore ? "Loading…" : loadMoreLabel}
        </button>
      {/if}
    </div>
  {/if}
</div>
