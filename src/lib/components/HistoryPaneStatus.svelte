<script lang="ts">
  /**
   * Shared status presentation for history list panes (`CommitTable`,
   * `DiffHistoryGraph`, and `ReflogViewer`). Renders loading skeletons,
   * retryable error alerts, or empty / filtered-empty cards from a resolved
   * `HistoryPaneState`.
   */
  import { CircleAlert, GitCommitHorizontal } from "@lucide/svelte";
  import EmptyState from "./EmptyState.svelte";
  import Skeleton from "./Skeleton.svelte";
  import type { HistoryPaneState } from "../history/paneState";

  let {
    state,
    compact = false,
    icon = GitCommitHorizontal,
    loadingLabel = "Loading commits",
    skeletonVariant = "tree-row",
    skeletonCount = compact ? 5 : 6,
    errorPrefix = "",
    errorTone = compact ? "danger" : "unknown",
    emptyTitle = "No commits yet",
    emptyHint = "This repository has no commits. Make one and it shows up here.",
    filteredTitle = "No commits match the filters",
    filteredHint = "Clear the search or the branch filter to see the full history.",
    clearLabel = "Clear filters",
    onRetry,
    onClearFilter,
  }: {
    state: HistoryPaneState;
    compact?: boolean;
    icon?: typeof import("@lucide/svelte").FolderOpen;
    loadingLabel?: string;
    skeletonVariant?: "tree-row" | "graph-rows";
    skeletonCount?: number;
    errorPrefix?: string;
    errorTone?: "danger" | "unknown";
    emptyTitle?: string;
    emptyHint?: string;
    filteredTitle?: string;
    filteredHint?: string;
    clearLabel?: string;
    onRetry?: () => void;
    onClearFilter?: () => void;
  } = $props();
</script>

{#if state.kind === "loading"}
  <div
    class="w-full {compact ? 'p-2.5' : 'p-4'}"
    role="status"
    aria-busy="true"
    aria-label={loadingLabel}
  >
    <Skeleton variant={skeletonVariant} count={skeletonCount} />
  </div>
{:else if state.kind === "error"}
  <div class="w-full {compact ? 'p-2.5' : 'p-4'}">
    <div
      class="gp-notice {compact ? 'flex-wrap text-meta' : ''}"
      data-tone={errorTone}
      role="alert"
    >
      <CircleAlert size={14} class="mt-0.5 shrink-0" style="color: var(--gp-notice-ink)" />
      <span class="min-w-0 flex-1 break-words">
        {#if errorPrefix}{errorPrefix} {/if}{state.message}
      </span>
      {#if onRetry}
        <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={onRetry}>
          Try again
        </button>
      {/if}
    </div>
  </div>
{:else if state.kind === "filtered-empty"}
  <EmptyState
    {icon}
    title={filteredTitle}
    hint={filteredHint}
    {compact}
    action={onClearFilter ? { label: clearLabel, onClick: onClearFilter, variant: "secondary" } : undefined}
  />
{:else if state.kind === "empty"}
  <EmptyState
    {icon}
    title={emptyTitle}
    hint={emptyHint}
    {compact}
  />
{/if}
