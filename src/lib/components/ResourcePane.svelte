<script lang="ts">
  import type { Snippet } from "svelte";
  import { FolderOpen, RefreshCw, Search } from "@lucide/svelte";
  import Skeleton from "./Skeleton.svelte";
  import EmptyState from "./EmptyState.svelte";
  import {
    formatResourceCount,
    remainingCount,
    type ResourceStatus,
  } from "../resources/formatCount";

  let {
    title = "",
    icon = undefined,
    status = "ready",
    loadedCount = 0,
    visibleCount = null,
    totalCount = null,
    truncated = false,
    capReached = false,
    hasMore = false,
    loadingMore = false,
    error = null,
    warning = null,
    filtered = false,
    emptyTitle = "Nothing here yet",
    emptyHint = "",
    filteredEmptyTitle = "No matches for this filter",
    filteredEmptyHint = "Clear or widen the filter to see all loaded items.",
    truncationHint = "",
    compact = false,
    showHeader = true,
    framed = true,
    skeletonVariant = "card",
    skeletonCount = 3,
    loadMoreLabel = "Load more",
    testId = undefined,
    onRetry = undefined,
    onLoadMore = undefined,
    onClearFilter = undefined,
    headerActions = undefined,
    children,
  }: {
    title?: string;
    icon?: any;
    status?: ResourceStatus;
    loadedCount?: number;
    visibleCount?: number | null;
    totalCount?: number | null;
    truncated?: boolean;
    capReached?: boolean;
    hasMore?: boolean;
    loadingMore?: boolean;
    error?: string | null;
    warning?: string | null;
    filtered?: boolean;
    emptyTitle?: string;
    emptyHint?: string;
    filteredEmptyTitle?: string;
    filteredEmptyHint?: string;
    truncationHint?: string;
    compact?: boolean;
    showHeader?: boolean;
    framed?: boolean;
    skeletonVariant?:
      | "text"
      | "rect"
      | "card"
      | "tree-row"
      | "code-lines"
      | "graph-rows"
      | "pane-shell";
    skeletonCount?: number;
    loadMoreLabel?: string;
    testId?: string;
    onRetry?: () => void;
    onLoadMore?: () => void;
    onClearFilter?: () => void;
    headerActions?: Snippet;
    children?: Snippet;
  } = $props();

  const Icon = $derived(icon);
  const effectiveVisibleCount = $derived(visibleCount ?? loadedCount);
  const countText = $derived(
    formatResourceCount({
      loadedCount,
      visibleCount: effectiveVisibleCount,
      totalCount,
      truncated,
      filtered,
    }),
  );
  const remaining = $derived(remainingCount(loadedCount, totalCount));
  const showTruncationNotice = $derived(
    (truncated || capReached) && loadedCount > 0 && status !== "loading" && status !== "error",
  );
  const effectiveTruncationHint = $derived.by(() => {
    if (truncationHint) return truncationHint;
    if (capReached) {
      return `Showing the first ${loadedCount} items (client page limit reached). Refine your query or open the forge to view more.`;
    }
    if (remaining !== null) {
      return `Showing ${loadedCount} of ${totalCount} items (${remaining} more available).`;
    }
    return `Showing the first ${loadedCount} items; more exist on the remote.`;
  });
  const showLoadMore = $derived(
    Boolean(onLoadMore) && hasMore && !capReached && status !== "loading" && status !== "error",
  );
  const loadMoreButtonText = $derived(
    loadingMore
      ? "Loading…"
      : remaining !== null
        ? `${loadMoreLabel} (${remaining} remaining)`
        : loadMoreLabel,
  );
</script>

<section
  class={framed
    ? "gp-card flex flex-col overflow-hidden bg-surface"
    : "flex flex-col min-w-0"}
  data-testid={testId}
  data-resource-status={status}
>
  {#if showHeader && title}
    <header
      class="flex items-center justify-between gap-2 {framed
        ? 'px-3.5 py-2.5 bg-background/40'
        : 'pb-2'}"
    >
      <div class="flex items-center gap-2 min-w-0">
        {#if Icon}
          <Icon size={14} class="text-accent shrink-0" aria-hidden="true" />
        {/if}
        <h3 class="text-xs font-semibold text-textPrimary truncate">{title}</h3>
      </div>
      <div class="flex items-center gap-2 shrink-0">
        {#if status !== "idle" && status !== "loading" && status !== "error"}
          <span
            class="text-micro text-textMuted tabular-nums"
            data-testid={testId ? `${testId}-count` : undefined}
          >
            {countText}
          </span>
        {/if}
        {#if headerActions}
          {@render headerActions()}
        {/if}
      </div>
    </header>
  {/if}

  <div class="flex flex-col gap-2 {framed ? 'p-3' : ''}">
    {#if status === "loading" && loadedCount === 0}
      <div data-testid={testId ? `${testId}-loading` : undefined}>
        <Skeleton variant={skeletonVariant} count={skeletonCount} />
      </div>
    {:else if status === "error" && loadedCount === 0}
      <div
        class="gp-notice text-meta flex items-center justify-between gap-2 flex-wrap"
        data-tone="danger"
        role="alert"
        data-testid={testId ? `${testId}-error` : undefined}
      >
        <span class="min-w-0 flex-1">{error ?? "Couldn't load this resource."}</span>
        {#if onRetry}
          <button
            type="button"
            class="gp-btn shrink-0"
            data-size="sm"
            onclick={onRetry}
            data-testid={testId ? `${testId}-retry` : undefined}
          >
            <RefreshCw size={11} aria-hidden="true" />
            <span>Retry</span>
          </button>
        {/if}
      </div>
    {:else}
      {#if warning}
        <div
          class="gp-notice text-meta flex items-center justify-between gap-2 flex-wrap"
          data-tone="warn"
          role="status"
          data-testid={testId ? `${testId}-warning` : undefined}
        >
          <span class="min-w-0 flex-1">{warning}</span>
          {#if onRetry}
            <button
              type="button"
              class="gp-btn shrink-0"
              data-size="sm"
              onclick={onRetry}
              data-testid={testId ? `${testId}-retry` : undefined}
            >
              <RefreshCw size={11} aria-hidden="true" />
              <span>Retry</span>
            </button>
          {/if}
        </div>
      {/if}

      {#if showTruncationNotice}
        <div
          class="gp-notice text-meta"
          data-tone="warn"
          role="status"
          data-testid={testId ? `${testId}-truncated` : undefined}
        >
          {effectiveTruncationHint}
        </div>
      {/if}

      {#if loadedCount === 0 && status !== "idle"}
        <EmptyState
          icon={Icon ?? FolderOpen}
          title={emptyTitle}
          hint={emptyHint}
          {compact}
        />
      {:else if filtered && effectiveVisibleCount === 0}
        <EmptyState
          icon={Search}
          title={filteredEmptyTitle}
          hint={filteredEmptyHint}
          {compact}
          action={onClearFilter
            ? {
                label: "Clear filter",
                onClick: onClearFilter,
                variant: "secondary",
              }
            : undefined}
        />
      {:else if children}
        {@render children()}
      {/if}

      {#if showLoadMore}
        <div class="pt-1 flex justify-center">
          <button
            type="button"
            class="gp-btn w-full justify-center"
            data-size="sm"
            disabled={loadingMore}
            aria-busy={loadingMore ? "true" : undefined}
            onclick={onLoadMore}
            data-testid={testId ? `${testId}-load-more` : undefined}
          >
            {#if loadingMore}
              <RefreshCw size={12} class="animate-spin" aria-hidden="true" />
            {/if}
            <span>{loadMoreButtonText}</span>
          </button>
        </div>
      {/if}
    {/if}
  </div>
</section>
