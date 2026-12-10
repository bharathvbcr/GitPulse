<script lang="ts">
  import { onMount } from "svelte";
  import {
    PAGE_SIZE_OPTIONS,
    canGoNext,
    canGoPrev,
    formatFetchedAgo,
    formatPageLabel,
  } from "../ui/pagination";

  let {
    page = 1,
    perPage = 50,
    totalCount = null,
    totalPages = null,
    truncated = false,
    hasNextPage = undefined,
    loading = false,
    fetchedAt = null,
    label = "items",
    onPageChange,
    onPerPageChange,
    onRefresh,
  }: {
    page: number;
    perPage: number;
    totalCount?: number | null;
    totalPages?: number | null;
    truncated?: boolean;
    hasNextPage?: boolean;
    loading?: boolean;
    fetchedAt?: number | null;
    label?: string;
    onPageChange: (nextPage: number) => void;
    onPerPageChange?: (nextPerPage: number) => void;
    onRefresh?: () => void;
  } = $props();

  let nowMs = $state(Date.now());

  onMount(() => {
    const id = setInterval(() => {
      nowMs = Date.now();
    }, 15_000);
    return () => clearInterval(id);
  });

  const prevEnabled = $derived(!loading && canGoPrev({ page }));
  const nextEnabled = $derived(
    !loading && canGoNext({ page, totalPages, truncated, hasNextPage }),
  );
  const pageText = $derived(formatPageLabel(page, totalPages));
  const fetchedLabel = $derived(formatFetchedAgo(fetchedAt, nowMs));

  function handlePerPageChange(event: Event) {
    const target = event.currentTarget as HTMLSelectElement | null;
    if (!target || !onPerPageChange) return;
    const next = Number(target.value);
    if (Number.isFinite(next) && next > 0) {
      onPerPageChange(next);
    }
  }
</script>

<nav
  class="mt-2 flex flex-wrap items-center justify-between gap-2 px-2 py-1.5 text-meta text-textMuted"
  aria-label="{label} pagination"
>
  <div class="flex items-center gap-1.5">
    <button
      type="button"
      class="gp-btn"
      disabled={!prevEnabled}
      onclick={() => onPageChange(Math.max(1, page - 1))}
    >
      Previous
    </button>
    <span class="px-1 tabular-nums text-text" aria-live="polite">
      {pageText}
      {#if totalCount != null}
        <span class="ml-1 text-textMuted">({totalCount} total)</span>
      {/if}
    </span>
    <button
      type="button"
      class="gp-btn"
      disabled={!nextEnabled}
      onclick={() => onPageChange(page + 1)}
    >
      Next
    </button>
  </div>

  <div class="flex items-center gap-1.5">
    {#if onPerPageChange}
      <label class="inline-flex items-center">
        <span class="sr-only">Items per page</span>
        <select
          class="gp-select"
          value={String(perPage)}
          disabled={loading}
          aria-label="Items per page for {label}"
          onchange={handlePerPageChange}
        >
          {#each PAGE_SIZE_OPTIONS as size (size)}
            <option value={String(size)}>{size} / page</option>
          {/each}
        </select>
      </label>
    {/if}
    {#if fetchedLabel}
      <span class="text-micro text-textMuted/85" title="Last fetched">fetched {fetchedLabel}</span>
    {/if}
    {#if onRefresh}
      <button
        type="button"
        class="gp-btn"
        disabled={loading}
        onclick={onRefresh}
        title="Refresh current page"
      >
        {loading ? "Loading…" : "Refresh"}
      </button>
    {/if}
  </div>
</nav>
