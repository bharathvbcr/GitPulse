<script lang="ts">
  import { ExternalLink, RefreshCw } from "@lucide/svelte";
  import Skeleton from "../Skeleton.svelte";
  import MarkdownBody from "../MarkdownBody.svelte";
  import { openExternal } from "../../desktop/openExternal";
  import { shortHash } from "../../format";
  import { relativeAge } from "../../github/remoteFilter";
  import {
    filterTimelineItems,
    reviewVerdictLabel,
    reviewVerdictTone,
    timelineFilterCounts,
    type TimelineFilter,
  } from "../../github/runInspector";
  import type { PullRequestThreads, PullRequestTimelinePage } from "../../github/types";

  let {
    timeline,
    timelineLoading,
    timelineLoadingMore,
    timelineError,
    timelineFilter = $bindable<TimelineFilter>("all"),
    threads,
    threadsLoading,
    threadsError,
    onRefresh,
    onLoadMoreTimeline,
    onRetryThreads,
  }: {
    timeline: PullRequestTimelinePage | null;
    timelineLoading: boolean;
    timelineLoadingMore: boolean;
    timelineError: string | null;
    timelineFilter?: TimelineFilter;
    threads: PullRequestThreads | null;
    threadsLoading: boolean;
    threadsError: string | null;
    onRefresh: () => void;
    onLoadMoreTimeline: () => void;
    onRetryThreads: () => void;
  } = $props();

  const counts = $derived(timelineFilterCounts(timeline?.items ?? []));
  const visibleItems = $derived(filterTimelineItems(timeline?.items ?? [], timelineFilter));
</script>

<div class="space-y-3" data-testid="pr-discussion-panel">
  <!-- Paginated timeline (comments, reviews, requested reviewers) -->
  <div class="space-y-2" data-testid="pr-timeline-section">
    {#if timelineLoading && !timeline}
      <Skeleton variant="text" count={3} />
    {:else if timelineError}
      <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
        <span>{timelineError}</span>
        <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={onRefresh}>Try again</button>
      </div>
    {:else if timeline}
      {#if timeline.requested_reviewers.length > 0}
        <div class="flex flex-wrap items-center gap-1.5 text-micro text-textMuted" data-testid="pr-requested-reviewers">
          <span>Requested reviewers:</span>
          {#each timeline.requested_reviewers as reviewer (`${reviewer.kind}:${reviewer.name}`)}
            <span class="gp-chip" data-tone="neutral">
              {reviewer.kind === "team" ? `team:${reviewer.name}` : `@${reviewer.name}`}
            </span>
          {/each}
        </div>
      {/if}

      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex flex-wrap items-center gap-1" role="group" aria-label="Filter timeline">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-variant={timelineFilter === "all" ? "primary" : undefined}
            onclick={() => (timelineFilter = "all")}
          >
            All ({counts.all})
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-variant={timelineFilter === "reviews" ? "primary" : undefined}
            onclick={() => (timelineFilter = "reviews")}
          >
            Reviews ({counts.reviews})
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-variant={timelineFilter === "comments" ? "primary" : undefined}
            onclick={() => (timelineFilter = "comments")}
          >
            Comments ({counts.comments})
          </button>
        </div>
        <button
          type="button"
          class="gp-icon-btn"
          data-size="sm"
          title="Refresh timeline"
          aria-label="Refresh timeline"
          disabled={timelineLoading}
          onclick={onRefresh}
        >
          <RefreshCw size={12} class={timelineLoading ? "animate-spin" : ""} />
        </button>
      </div>

      {#if visibleItems.length === 0}
        <div class="text-textMuted italic">No timeline activity matching this filter.</div>
      {:else}
        <div class="space-y-1.5">
          {#each visibleItems as item (item.id)}
            <div class="rounded border border-border bg-background p-2 space-y-1">
              <div class="flex flex-wrap items-center justify-between gap-2 text-micro text-textMuted">
                <span class="flex flex-wrap items-center gap-1.5">
                  <span class="font-medium text-textPrimary">{item.author || "ghost"}</span>
                  {#if item.kind === "review" && item.state}
                    <span class="gp-chip" data-tone={reviewVerdictTone(item.state)}>
                      {reviewVerdictLabel(item.state)}
                    </span>
                  {/if}
                  {#if item.commit_oid}
                    <span class="font-mono text-textMuted">@ {shortHash(item.commit_oid)}</span>
                  {/if}
                  {#if item.is_minimized}
                    <span class="gp-chip" data-tone="neutral">minimized</span>
                  {/if}
                </span>
                <span class="flex items-center gap-1.5 font-mono">
                  {#if item.created_at}
                    <span title={item.created_at}>{relativeAge(item.created_at) || item.created_at.slice(0, 10)}</span>
                  {/if}
                  {#if item.url}
                    <button
                      type="button"
                      class="gp-icon-btn"
                      data-size="sm"
                      aria-label="Open on GitHub"
                      onclick={() => void openExternal(item.url)}
                    >
                      <ExternalLink size={11} />
                    </button>
                  {/if}
                </span>
              </div>
              {#if item.body.trim()}
                <MarkdownBody source={item.body} class="text-textPrimary/90 font-sans break-words select-text" />
                {#if item.body_truncated}
                  <div class="text-meta text-warn">Truncated for display; open on GitHub for the full comment.</div>
                {/if}
              {/if}
            </div>
          {/each}
        </div>
      {/if}

      {#if timeline.has_next_page}
        <div class="flex items-center justify-between gap-2 text-micro text-textMuted pt-1">
          <span>Showing {timeline.items.length} of {timeline.total_count} items</span>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={timelineLoadingMore}
            data-testid="pr-timeline-load-more"
            onclick={onLoadMoreTimeline}
          >
            {timelineLoadingMore ? "Loading…" : "Load more"}
          </button>
        </div>
      {/if}
    {/if}
  </div>

  <!-- Inline review threads anchored to files/lines -->
  <div class="space-y-1.5 border-t border-border/60 pt-2.5" data-testid="pr-review-threads-section">
    {#if threadsLoading && !threads}
      <Skeleton variant="text" count={2} />
    {:else if threadsError}
      <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
        <span>{threadsError}</span>
        <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={onRetryThreads}>Try again</button>
      </div>
    {:else if threads && threads.review_threads.length > 0}
      <div class="text-micro font-medium text-textMuted uppercase tracking-wide">
        Inline Review Threads ({threads.review_threads.length})
      </div>
      {#if threads.truncated}
        <div class="gp-notice text-micro" data-tone="unknown">
          Showing the first page of inline review threads; open on GitHub for the rest.
        </div>
      {/if}
      {#each threads.review_threads as thread (thread.id)}
        <div class="rounded border border-border bg-background p-2 space-y-1.5">
          <div class="flex flex-wrap items-center gap-1.5 text-micro font-mono text-textMuted">
            <span class="text-textPrimary">{thread.path}:{thread.line ?? thread.original_line ?? "?"}</span>
            <span class="gp-chip" data-tone="neutral">{thread.side}</span>
            {#if thread.is_resolved}<span class="gp-chip" data-tone="ok">resolved</span>{/if}
            {#if thread.is_outdated}<span class="gp-chip" data-tone="neutral">outdated</span>{/if}
          </div>
          {#each thread.comments as tc (tc.id)}
            <div class="pl-2 border-l-2 border-border space-y-0.5">
              <div class="flex items-center justify-between gap-2 text-micro text-textMuted">
                <span class="font-medium text-textPrimary">{tc.author}</span>
                {#if tc.url}
                  <button type="button" class="gp-icon-btn" data-size="sm" aria-label="Open inline comment on GitHub" onclick={() => void openExternal(tc.url)}>
                    <ExternalLink size={11} />
                  </button>
                {/if}
              </div>
              <MarkdownBody source={tc.body} class="text-textPrimary/90 font-sans break-words select-text" />
            </div>
          {/each}
        </div>
      {/each}
    {:else if threads}
      <div class="text-textMuted italic text-micro">No inline review threads yet.</div>
    {/if}
  </div>
</div>
