<script lang="ts">
  import { ExternalLink } from "@lucide/svelte";
  import Skeleton from "../Skeleton.svelte";
  import MarkdownBody from "../MarkdownBody.svelte";
  import { openExternal } from "../../desktop/openExternal";
  import type { PullRequestThreads } from "../../github/types";

  let {
    threads,
    threadsLoading,
    threadsError,
    onRetry,
  }: {
    threads: PullRequestThreads | null;
    threadsLoading: boolean;
    threadsError: string | null;
    onRetry: () => void;
  } = $props();

  function reviewStateTone(state: string): "ok" | "danger" | "accent" | "neutral" {
    const upper = state.toUpperCase();
    if (upper === "APPROVED") return "ok";
    if (upper === "CHANGES_REQUESTED") return "danger";
    if (upper === "COMMENTED") return "accent";
    return "neutral";
  }
</script>

<div class="space-y-2.5" data-testid="pr-discussion-panel">
  {#if threadsLoading && !threads}
    <Skeleton variant="text" count={3} />
  {:else if threadsError}
    <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
      <span>{threadsError}</span>
      <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={onRetry}>Try again</button>
    </div>
  {:else if threads}
    {#if threads.truncated}
      <div class="gp-notice text-micro" data-tone="unknown">
        Showing the first page of discussion items; open on GitHub for the full history.
      </div>
    {/if}
    {#if threads.comments.length === 0 && threads.reviews.length === 0 && threads.review_threads.length === 0}
      <div class="text-textMuted italic">No comments or review threads yet.</div>
    {:else}
      {#if threads.comments.length > 0}
        <div class="space-y-1.5">
          <div class="text-micro font-medium text-textMuted uppercase tracking-wide">Comments ({threads.comments.length})</div>
          {#each threads.comments as comment (comment.id)}
            <div class="rounded border border-border bg-background p-2 space-y-1">
              <div class="flex items-center justify-between gap-2 text-micro text-textMuted">
                <span class="font-medium text-textPrimary">{comment.author}</span>
                <span class="flex items-center gap-1.5 font-mono">
                  {#if comment.created_at}<span>{comment.created_at.slice(0, 10)}</span>{/if}
                  {#if comment.url}
                    <button type="button" class="gp-icon-btn" data-size="sm" aria-label="Open comment on GitHub" onclick={() => void openExternal(comment.url)}>
                      <ExternalLink size={11} />
                    </button>
                  {/if}
                </span>
              </div>
              <MarkdownBody source={comment.body} class="text-textPrimary/90 font-sans break-words select-text" />
            </div>
          {/each}
        </div>
      {/if}
      {#if threads.reviews.length > 0}
        <div class="space-y-1.5">
          <div class="text-micro font-medium text-textMuted uppercase tracking-wide">Reviews ({threads.reviews.length})</div>
          {#each threads.reviews as rev (rev.id)}
            <div class="rounded border border-border bg-background p-2 space-y-1">
              <div class="flex flex-wrap items-center justify-between gap-2 text-micro text-textMuted">
                <span class="flex items-center gap-1.5">
                  <span class="font-medium text-textPrimary">{rev.author}</span>
                  <span class="gp-chip" data-tone={reviewStateTone(rev.state)}>{rev.state.toLowerCase().replace(/_/g, " ")}</span>
                </span>
                <span class="flex items-center gap-1.5 font-mono">
                  {#if rev.submitted_at}<span>{rev.submitted_at.slice(0, 10)}</span>{/if}
                  {#if rev.url}
                    <button type="button" class="gp-icon-btn" data-size="sm" aria-label="Open review on GitHub" onclick={() => void openExternal(rev.url)}>
                      <ExternalLink size={11} />
                    </button>
                  {/if}
                </span>
              </div>
              {#if rev.body.trim()}
                <MarkdownBody source={rev.body} class="text-textPrimary/90 font-sans break-words select-text" />
              {/if}
            </div>
          {/each}
        </div>
      {/if}
      {#if threads.review_threads.length > 0}
        <div class="space-y-1.5">
          <div class="text-micro font-medium text-textMuted uppercase tracking-wide">Inline Review Threads ({threads.review_threads.length})</div>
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
        </div>
      {/if}
    {/if}
  {/if}
</div>
