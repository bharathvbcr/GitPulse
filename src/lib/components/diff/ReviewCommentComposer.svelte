<script lang="ts">
  /**
   * Reusable anchored review comment composer shared by DiffViewer and
   * MaviReviewWorkspace.
   */
  import { formatAnchorRange, type CommentComposerTarget } from "../../diff/reviewCommentAnchor";

  let {
    target,
    note = $bindable(""),
    onSubmit,
    onCancel,
    testId = "diff-comment-composer",
    submitTestId = "diff-comment-submit",
    placeholder = "Write review feedback for the agent…",
  }: {
    target: CommentComposerTarget;
    note?: string;
    onSubmit: () => void;
    onCancel: () => void;
    testId?: string;
    submitTestId?: string;
    placeholder?: string;
  } = $props();

  let anchorLabel = $derived(formatAnchorRange(target));
</script>

<div
  class="shrink-0 bg-surface px-3 py-2.5 font-sans text-xs space-y-2"
  data-testid={testId}
>
  <div class="flex items-center justify-between gap-2">
    <span class="font-mono text-meta text-accent">
      Review comment · {anchorLabel}
    </span>
    <button
      type="button"
      class="gp-btn"
      data-variant="ghost"
      data-size="sm"
      onclick={onCancel}
    >
      Cancel
    </button>
  </div>
  {#if target.snippet}
    <pre class="max-h-20 overflow-auto rounded border border-edge bg-background px-2 py-1 font-mono text-micro text-textMuted">{target.snippet}</pre>
  {/if}
  <textarea
    class="gp-field-multi w-full min-h-14 font-sans text-xs"
    {placeholder}
    aria-label={`Review comment for ${target.filePath}:${target.startLine}`}
    bind:value={note}
    onkeydown={(e) => {
      if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
        e.preventDefault();
        onSubmit();
      } else if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        onCancel();
      }
    }}
  ></textarea>
  <div class="flex items-center justify-end gap-2">
    <button
      type="button"
      class="gp-btn"
      data-variant="primary"
      data-size="sm"
      disabled={!note.trim()}
      data-testid={submitTestId}
      onclick={onSubmit}
    >
      Add comment
    </button>
  </div>
</div>
