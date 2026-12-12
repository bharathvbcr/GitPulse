<script lang="ts">
  import Skeleton from "../Skeleton.svelte";
  import UnifiedPatchView from "../UnifiedPatchView.svelte";
  import type { PullRequestDiff } from "../../github/types";
  import type { AddReviewCommentInput, ReviewComment } from "../../diff/reviewComments";

  let {
    diff,
    diffLoading,
    diffError,
    prComments,
    sendingComments,
    onRetry,
    onAddComment,
    onRemoveComment,
    onSendCommentsToAgent,
    onClearComments,
  }: {
    diff: PullRequestDiff | null;
    diffLoading: boolean;
    diffError: string | null;
    prComments: ReviewComment[];
    sendingComments: boolean;
    onRetry: () => void;
    onAddComment: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
    onRemoveComment: (id: string) => void;
    onSendCommentsToAgent: (target: "terminal" | "mavi") => void;
    onClearComments: () => void;
  } = $props();
</script>

{#if diffLoading && !diff}
  <Skeleton variant="text" count={4} />
{:else if diffError}
  <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
    <span>{diffError}</span>
    <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={onRetry}>Try again</button>
  </div>
{:else if diff}
  {#if prComments.length > 0}
    <div class="flex flex-wrap items-center gap-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-1.5 text-micro" data-testid="pr-review-comments-bar">
      <span class="gp-chip" data-tone="accent" data-testid="pr-review-comments-count">
        {prComments.length} comment{prComments.length === 1 ? "" : "s"} anchored
      </span>
      <button
        type="button"
        class="gp-btn"
        data-variant="primary"
        data-size="sm"
        disabled={sendingComments}
        data-testid="pr-send-review-comments"
        onclick={() => onSendCommentsToAgent("terminal")}
      >
        Send {prComments.length} review comment{prComments.length === 1 ? "" : "s"} to agent
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={sendingComments}
        data-testid="pr-send-review-comments-mavi"
        onclick={() => onSendCommentsToAgent("mavi")}
      >
        Send to Mavi
      </button>
      <button
        type="button"
        class="gp-btn ml-auto"
        data-variant="ghost"
        data-size="sm"
        onclick={onClearComments}
      >
        Clear
      </button>
    </div>
  {/if}
  <UnifiedPatchView
    patch={diff.patch}
    truncated={diff.truncated}
    totalBytes={diff.total_bytes}
    emptyMessage="No textual file changes in this pull request."
    comments={prComments}
    onAddComment={onAddComment}
    onRemoveComment={onRemoveComment}
  />
{/if}
