<script lang="ts">
  import { AlertCircle, LoaderCircle } from "@lucide/svelte";
  import { formatLoadMoreLabel, formatPageProgress } from "../pagination/types";

  /**
   * Subtle cursor-pagination bar rendered below a list (and below
   * `ListPreviewToggle` when local preview expansion is also present).
   *
   * Decouples remote/offset page fetching from local preview expansion:
   * - Shows `Showing X of Y <noun>` (or `Showing X+ <noun>` when total is unknown)
   * - Offers a `Load N more` action when `hasMore` is true
   * - Preserves already-loaded rows and displays an inline retryable error when
   *   a subsequent page fetch fails (fail-closed semantics).
   */
  let {
    loaded,
    totalCount = null,
    totalExact = true,
    hasMore = false,
    loading = false,
    error = null,
    pageSize,
    noun,
    compact = false,
    onLoadMore,
    class: className = "",
  }: {
    loaded: number;
    totalCount?: number | null;
    totalExact?: boolean;
    hasMore?: boolean;
    loading?: boolean;
    error?: string | null;
    pageSize?: number;
    noun: string;
    compact?: boolean;
    onLoadMore: () => void;
    class?: string;
  } = $props();

  const progressText = $derived(
    formatPageProgress({ loaded, total: totalCount, totalExact, hasMore, noun }),
  );
  const buttonLabel = $derived(
    formatLoadMoreLabel({ loaded, total: totalCount, totalExact, pageSize }),
  );
  const showBar = $derived(
    hasMore || Boolean(error) || (typeof totalCount === "number" && totalCount > loaded),
  );
</script>

{#if showBar}
  <div
    class="flex flex-col gap-1.5 {compact ? 'pt-1.5' : 'mt-2 pt-2'} {className}"
    data-load-more-footer
  >
    {#if error}
      <div class="gp-notice text-meta" data-tone="unknown" role="alert">
        <AlertCircle size={12} class="mt-0.5 shrink-0" />
        <span class="min-w-0 flex-1 break-words">{error}</span>
      </div>
    {/if}
    <div class="flex items-center justify-between gap-2 flex-wrap">
      <span class="text-meta text-textMuted tabular-nums">{progressText}</span>
      {#if hasMore}
        <button
          type="button"
          class="gp-btn shrink-0"
          data-variant="primary"
          data-size="sm"
          disabled={loading}
          onclick={onLoadMore}
          data-load-more-btn
        >
          {#if loading}
            <LoaderCircle size={12} class="animate-spin" />
            <span>Loading…</span>
          {:else}
            <span>{error ? "Retry load more" : buttonLabel}</span>
          {/if}
        </button>
      {/if}
    </div>
  </div>
{/if}
