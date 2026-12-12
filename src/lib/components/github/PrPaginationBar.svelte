<script lang="ts">
  let {
    loadedCount,
    truncated,
    hasMore = false,
    loadingMore = false,
    onLoadMore,
  }: {
    loadedCount: number;
    truncated: boolean;
    /** Whether a paginated backend cursor has additional pull requests to fetch. */
    hasMore?: boolean;
    loadingMore?: boolean;
    /** Optional pagination callback wired by cursor-paginated PR list extensions. */
    onLoadMore?: () => void;
  } = $props();
</script>

{#if truncated || (hasMore && onLoadMore)}
  <div class="mt-2 flex flex-wrap items-center justify-between gap-2 text-meta" data-pr-pagination-bar>
    {#if truncated}
      <div class="text-warn">Showing {loadedCount} pull requests; more open PRs exist. This is not complete coverage.</div>
    {/if}
    {#if onLoadMore && (hasMore || truncated)}
      <button
        type="button"
        class="gp-btn shrink-0"
        data-size="sm"
        disabled={loadingMore}
        onclick={onLoadMore}
      >
        {loadingMore ? "Loading more…" : "Load more"}
      </button>
    {/if}
  </div>
{/if}
