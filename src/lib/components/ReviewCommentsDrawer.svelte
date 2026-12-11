<script lang="ts">
  import type { Snippet } from "svelte";
  import { ChevronDown, ChevronUp, Pencil, Send, Trash2, Check, X } from "@lucide/svelte";
  import { reviewCommentsStore, type ReviewComment } from "../diff/reviewComments";

  interface Props {
    /** Scope key in `reviewCommentsStore` (e.g. `mavi:<threadKey>` or `diff:<repo>...`). */
    scopeKey: string;
    /** Whether the comment list is expanded. */
    open?: boolean;
    /** When true, renders a docked collapsible header even when `open` is false. */
    collapsible?: boolean;
    /** Drawer heading text (count is appended automatically). */
    title?: string;
    /** Label formatter for the primary dispatch button. */
    dispatchLabel?: (count: number) => string;
    /** True while a dispatch request is in flight. */
    dispatching?: boolean;
    /** Disables the primary dispatch button (e.g. when a thread cannot receive messages). */
    dispatchDisabled?: boolean;
    /** Tooltip shown on the primary dispatch button when disabled or hovered. */
    dispatchTitle?: string;
    /** Caller-supplied callback invoked when the user dispatches queued comments. */
    onDispatch: (comments: readonly ReviewComment[]) => void | Promise<void>;
    /** Optional callback when the user clicks a comment row to jump to its file/line. */
    onSelectComment?: (comment: ReviewComment) => void;
    /** Optional callback invoked after clearing all comments in this scope. */
    onClear?: () => void;
    /** Optional secondary action buttons rendered beside the primary dispatch button. */
    extraActions?: Snippet<[readonly ReviewComment[]]>;
    /** Test ID for the root drawer element. */
    testId?: string;
  }

  let {
    scopeKey,
    open = $bindable(true),
    collapsible = true,
    title = "Review comments",
    dispatchLabel = (count: number) =>
      `Send ${count} comment${count === 1 ? "" : "s"}`,
    dispatching = false,
    dispatchDisabled = false,
    dispatchTitle,
    onDispatch,
    onSelectComment,
    onClear,
    extraActions,
    testId = "review-comments-drawer",
  }: Props = $props();

  const comments = $derived($reviewCommentsStore[scopeKey] ?? []);

  let editingId = $state<string | null>(null);
  let editingNote = $state("");

  function startEdit(comment: ReviewComment): void {
    editingId = comment.id;
    editingNote = comment.note;
  }

  function cancelEdit(): void {
    editingId = null;
    editingNote = "";
  }

  function saveEdit(id: string): void {
    const trimmed = editingNote.trim();
    if (!trimmed) return;
    reviewCommentsStore.update(scopeKey, id, trimmed);
    editingId = null;
    editingNote = "";
  }

  function removeComment(id: string): void {
    if (editingId === id) cancelEdit();
    reviewCommentsStore.remove(scopeKey, id);
  }

  function clearAll(): void {
    cancelEdit();
    reviewCommentsStore.clearScope(scopeKey);
    onClear?.();
  }

  function shortLocation(comment: ReviewComment): string {
    const slash = comment.filePath.lastIndexOf("/");
    const name = slash >= 0 ? comment.filePath.slice(slash + 1) : comment.filePath;
    return comment.endLine > comment.startLine
      ? `${name}:${comment.startLine}-${comment.endLine}`
      : `${name}:${comment.startLine}`;
  }

  function fullLocation(comment: ReviewComment): string {
    return comment.endLine > comment.startLine
      ? `${comment.filePath}:${comment.startLine}-${comment.endLine}`
      : `${comment.filePath}:${comment.startLine}`;
  }
</script>

{#if comments.length > 0 && (collapsible || open)}
  <section
    class="review-drawer shrink-0 border-t border-edge bg-surface font-sans text-xs"
    aria-label={title}
    data-testid={testId}
  >
    <div class="flex items-center justify-between gap-2 border-b border-edge/70 px-3 py-1.5">
      {#if collapsible}
        <button
          type="button"
          class="flex min-w-0 flex-1 items-center justify-between gap-2 text-left font-semibold text-textPrimary hover:text-accent transition-colors"
          aria-expanded={open}
          data-testid="review-comments-toggle"
          onclick={() => (open = !open)}
        >
          <span>{title} ({comments.length})</span>
          {#if open}
            <ChevronUp size={14} class="shrink-0 text-textMuted" aria-hidden="true" />
          {:else}
            <ChevronDown size={14} class="shrink-0 text-textMuted" aria-hidden="true" />
          {/if}
        </button>
      {:else}
        <span class="font-semibold text-textPrimary">
          {title} ({comments.length})
        </span>
      {/if}
    </div>

    {#if open}
      <div class="max-h-44 divide-y divide-edge/50 overflow-y-auto">
        {#each comments as comment (comment.id)}
          <div class="px-3 py-1.5 hover:bg-surfaceHover/40 transition-colors" data-testid="review-comment-row">
            {#if editingId === comment.id}
              <div class="space-y-1.5">
                <div class="font-mono text-micro text-accent" title={fullLocation(comment)}>
                  {fullLocation(comment)}
                </div>
                <textarea
                  class="gp-field-multi w-full min-h-12 font-sans text-xs"
                  aria-label={`Edit review comment for ${fullLocation(comment)}`}
                  data-testid="review-comment-edit-input"
                  bind:value={editingNote}
                  onkeydown={(e) => {
                    if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                      e.preventDefault();
                      saveEdit(comment.id);
                    } else if (e.key === "Escape") {
                      e.preventDefault();
                      cancelEdit();
                    }
                  }}
                ></textarea>
                <div class="flex items-center justify-end gap-1.5">
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="ghost"
                    data-size="sm"
                    onclick={cancelEdit}
                  >
                    <X size={11} aria-hidden="true" /> Cancel
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    disabled={!editingNote.trim()}
                    data-testid="review-comment-edit-save"
                    onclick={() => saveEdit(comment.id)}
                  >
                    <Check size={11} aria-hidden="true" /> Save
                  </button>
                </div>
              </div>
            {:else}
              <div class="flex items-start justify-between gap-2">
                {#if onSelectComment}
                  <button
                    type="button"
                    class="min-w-0 flex-1 text-left text-meta text-textPrimary hover:text-accent transition-colors"
                    title={fullLocation(comment)}
                    data-testid="review-comment-jump"
                    onclick={() => onSelectComment(comment)}
                  >
                    <span class="font-mono text-accent">{shortLocation(comment)}</span>
                    <span class="text-textMuted"> — </span>
                    <span class="whitespace-pre-wrap break-words">{comment.note}</span>
                  </button>
                {:else}
                  <div class="min-w-0 flex-1 text-meta text-textPrimary" title={fullLocation(comment)}>
                    <span class="font-mono text-accent">{shortLocation(comment)}</span>
                    <span class="text-textMuted"> — </span>
                    <span class="whitespace-pre-wrap break-words">{comment.note}</span>
                  </div>
                {/if}
                <div class="flex shrink-0 items-center gap-0.5">
                  <button
                    type="button"
                    class="gp-icon-btn text-textMuted hover:text-textPrimary"
                    data-size="sm"
                    aria-label={`Edit comment on ${fullLocation(comment)}`}
                    title="Edit comment"
                    data-testid="review-comment-edit"
                    onclick={() => startEdit(comment)}
                  >
                    <Pencil size={11} aria-hidden="true" />
                  </button>
                  <button
                    type="button"
                    class="gp-icon-btn text-textMuted hover:text-danger"
                    data-size="sm"
                    aria-label={`Remove comment on ${fullLocation(comment)}`}
                    title="Remove comment"
                    data-testid="review-comment-remove"
                    onclick={() => removeComment(comment.id)}
                  >
                    <Trash2 size={11} aria-hidden="true" />
                  </button>
                </div>
              </div>
            {/if}
          </div>
        {/each}
      </div>

      <div class="flex flex-wrap items-center justify-between gap-2 border-t border-edge/70 bg-background/40 px-3 py-2">
        <button
          type="button"
          class="gp-btn"
          data-variant="ghost"
          data-size="sm"
          data-testid="review-comments-clear"
          onclick={clearAll}
        >
          Clear all
        </button>
        <div class="flex flex-wrap items-center gap-1.5">
          {#if extraActions}
            {@render extraActions(comments)}
          {/if}
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={dispatching || dispatchDisabled}
            title={dispatchTitle}
            data-testid="review-comments-dispatch"
            onclick={() => void onDispatch(comments)}
          >
            <Send size={12} aria-hidden="true" />
            <span>{dispatchLabel(comments.length)}</span>
          </button>
        </div>
      </div>
    {/if}
  </section>
{/if}
