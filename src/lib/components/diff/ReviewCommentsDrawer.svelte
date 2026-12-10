<script lang="ts">
  /**
   * Reusable cross-file anchored review comments drawer shared by DiffViewer
   * and MaviReviewWorkspace.
   */
  import type { Snippet } from "svelte";
  import { Trash2 } from "@lucide/svelte";
  import type { ReviewComment } from "../../diff/reviewComments";
  import { formatAnchorRange } from "../../diff/reviewCommentAnchor";

  let {
    comments,
    onRemove,
    onClearAll,
    onSelectComment,
    actions,
    testId = "diff-review-comments-drawer",
  }: {
    comments: readonly ReviewComment[];
    onRemove: (id: string) => void;
    onClearAll: () => void;
    onSelectComment?: (comment: ReviewComment) => void;
    actions?: Snippet;
    testId?: string;
  } = $props();
</script>

{#if comments.length > 0}
  <div
    class="shrink-0 max-h-52 overflow-y-auto bg-surface/85 px-3 py-2 font-sans text-xs space-y-1.5"
    data-testid={testId}
  >
    <div class="flex flex-wrap items-center justify-between gap-2">
      <span class="font-semibold text-textPrimary">
        Anchored review comments ({comments.length})
      </span>
      <div class="flex items-center gap-1.5">
        {#if actions}
          {@render actions()}
        {/if}
        <button
          type="button"
          class="gp-btn"
          data-variant="ghost"
          data-size="sm"
          onclick={onClearAll}
        >
          Clear all
        </button>
      </div>
    </div>
    {#each comments as comment (comment.id)}
      <div class="flex items-start justify-between gap-2 rounded-lg border border-edge bg-background px-2.5 py-1.5">
        <div class="min-w-0 flex-1">
          {#if onSelectComment}
            <button
              type="button"
              class="font-mono text-micro text-accent hover:underline text-left"
              onclick={() => onSelectComment(comment)}
            >
              {formatAnchorRange(comment)}
            </button>
          {:else}
            <div class="font-mono text-micro text-accent">
              {formatAnchorRange(comment)}
            </div>
          {/if}
          <p class="mt-0.5 text-meta text-textPrimary whitespace-pre-wrap break-words">{comment.note}</p>
        </div>
        <button
          type="button"
          class="gp-icon-btn text-textMuted hover:text-danger shrink-0"
          data-size="sm"
          aria-label={`Remove comment on ${comment.filePath}:${comment.startLine}`}
          onclick={() => onRemove(comment.id)}
        >
          <Trash2 size={11} />
        </button>
      </div>
    {/each}
  </div>
{/if}
