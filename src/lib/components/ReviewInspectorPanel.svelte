<script lang="ts">
  import { ChevronDown, ChevronRight, MessageSquare, Send, Trash2, X } from "@lucide/svelte";
  import { estimateReviewBundle, type ReviewComment } from "../diff/reviewComments";

  interface Props {
    comments: readonly ReviewComment[];
    label?: string;
    prNumber?: number;
    activeCommentId?: string | null;
    sending?: boolean;
    onJump?: (comment: ReviewComment) => void;
    onUpdate?: (id: string, note: string) => void;
    onRemove?: (id: string) => void;
    onClear?: () => void;
    onSend?: (target: "terminal" | "mavi") => void;
    onClose?: () => void;
  }

  let {
    comments,
    label,
    prNumber,
    activeCommentId = null,
    sending = false,
    onJump,
    onUpdate,
    onRemove,
    onClear,
    onSend,
    onClose,
  }: Props = $props();

  let collapsedFiles = $state<Record<string, boolean>>({});
  let editingId = $state<string | null>(null);
  let editDraft = $state("");

  const groupedByFile = $derived.by(() => {
    const groups = new Map<string, ReviewComment[]>();
    for (const comment of comments) {
      const list = groups.get(comment.filePath);
      if (list) list.push(comment);
      else groups.set(comment.filePath, [comment]);
    }
    return [...groups.entries()].map(([filePath, items]) => ({ filePath, items }));
  });

  const bundleEstimate = $derived(estimateReviewBundle(comments, { label, prNumber }));

  function toggleFile(filePath: string): void {
    collapsedFiles = { ...collapsedFiles, [filePath]: !collapsedFiles[filePath] };
  }

  function startEdit(comment: ReviewComment): void {
    editingId = comment.id;
    editDraft = comment.note;
  }

  function cancelEdit(): void {
    editingId = null;
    editDraft = "";
  }

  function saveEdit(id: string): void {
    const trimmed = editDraft.trim();
    if (!trimmed) return;
    onUpdate?.(id, trimmed);
    editingId = null;
    editDraft = "";
  }

  function formatRange(comment: ReviewComment): string {
    return comment.endLine > comment.startLine
      ? `L${comment.startLine}-${comment.endLine}`
      : `L${comment.startLine}`;
  }
</script>

<aside
  class="flex h-full w-[340px] shrink-0 flex-col bg-surface font-sans text-xs border border-edge"
  aria-label="Review Inspector"
  data-testid="review-inspector-panel"
>
  <header class="shrink-0 px-3 py-2.5 bg-surface">
    <div class="flex items-center justify-between gap-2">
      <div class="flex items-center gap-2 min-w-0">
        <MessageSquare size={14} class="shrink-0 text-accent" />
        <h2 class="text-sm font-semibold text-textPrimary truncate">Review Inspector</h2>
        <span class="gp-chip tabular-nums" data-tone="neutral" data-testid="review-inspector-count">
          {comments.length}
        </span>
      </div>
      {#if onClose}
        <button
          type="button"
          class="gp-icon-btn text-textMuted hover:text-textPrimary"
          data-size="sm"
          aria-label="Close Review Inspector"
          onclick={onClose}
        >
          <X size={13} />
        </button>
      {/if}
    </div>
    <p class="mt-0.5 text-micro text-textMuted">
      Saved to local session · {comments.length} {comments.length === 1 ? "note" : "notes"}
    </p>
  </header>

  <div class="gp-separator" role="separator"></div>

  <div class="flex-1 min-h-0 overflow-y-auto p-2 space-y-2">
    {#if groupedByFile.length === 0}
      <div class="rounded-lg border border-edge bg-background px-3 py-4 text-center text-meta text-textMuted">
        No review comments anchored yet. Click a line gutter or Shift-click a range to add feedback.
      </div>
    {:else}
      {#each groupedByFile as group (group.filePath)}
        {@const collapsed = Boolean(collapsedFiles[group.filePath])}
        <section class="rounded-lg border border-edge bg-background overflow-hidden" data-testid="review-inspector-file-group">
          <button
            type="button"
            class="flex w-full items-center justify-between gap-2 bg-surface px-2.5 py-2 text-left hover:bg-surface/80"
            aria-expanded={!collapsed}
            onclick={() => toggleFile(group.filePath)}
          >
            <span class="flex items-center gap-1.5 min-w-0">
              {#if collapsed}
                <ChevronRight size={13} class="shrink-0 text-textMuted" />
              {:else}
                <ChevronDown size={13} class="shrink-0 text-textMuted" />
              {/if}
              <span class="font-mono text-micro text-textPrimary truncate">
                {group.filePath} ({group.items.length})
              </span>
            </span>
          </button>

          {#if !collapsed}
            <div class="p-2 space-y-2">
              {#each group.items as comment (comment.id)}
                {@const isEditing = editingId === comment.id}
                {@const isActive = activeCommentId === comment.id}
                <div
                  class="rounded-lg border bg-surface p-2.5 space-y-1.5 {isActive ? 'border-accent/65' : 'border-edge'}"
                  data-testid="review-inspector-comment"
                >
                  <div class="flex items-center justify-between gap-2">
                    <button
                      type="button"
                      class="font-mono text-micro text-accent hover:underline tabular-nums text-left"
                      title={`Jump to ${comment.filePath}:${comment.startLine}`}
                      data-testid="review-inspector-jump"
                      onclick={() => onJump?.(comment)}
                    >
                      {formatRange(comment)}
                    </button>

                    {#if isEditing}
                      <span class="text-micro font-medium text-accent">Editing</span>
                    {:else}
                      <div class="flex items-center gap-1">
                        {#if onUpdate}
                          <button
                            type="button"
                            class="gp-btn"
                            data-variant="ghost"
                            data-size="sm"
                            data-testid="review-inspector-edit"
                            onclick={() => startEdit(comment)}
                          >
                            Edit
                          </button>
                        {/if}
                        {#if onRemove}
                          <button
                            type="button"
                            class="gp-icon-btn text-textMuted hover:text-danger"
                            data-size="sm"
                            title="Delete comment"
                            aria-label={`Remove comment on ${comment.filePath}:${comment.startLine}`}
                            data-testid="review-inspector-delete"
                            onclick={() => onRemove?.(comment.id)}
                          >
                            <Trash2 size={12} />
                          </button>
                        {/if}
                      </div>
                    {/if}
                  </div>

                  {#if isEditing}
                    <textarea
                      class="gp-field-multi w-full min-h-16 text-xs"
                      aria-label={`Edit review comment for ${comment.filePath}:${comment.startLine}`}
                      data-testid="review-inspector-edit-textarea"
                      bind:value={editDraft}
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
                        Cancel
                      </button>
                      <button
                        type="button"
                        class="gp-btn"
                        data-variant="primary"
                        data-size="sm"
                        disabled={!editDraft.trim()}
                        data-testid="review-inspector-save"
                        onclick={() => saveEdit(comment.id)}
                      >
                        Save
                      </button>
                    </div>
                  {:else}
                    <p class="text-meta text-textPrimary whitespace-pre-wrap break-words">
                      {comment.note}
                    </p>
                  {/if}
                </div>
              {/each}
            </div>
          {/if}
        </section>
      {/each}
    {/if}
  </div>

  {#if comments.length > 0}
    <div class="gp-separator" role="separator"></div>
    <footer class="shrink-0 bg-surface p-3 space-y-2">
      <div class="text-micro text-textMuted tabular-nums" data-testid="review-inspector-handoff-meta">
        {#if bundleEstimate.requiresFileBundle}
          Full bundle: {bundleEstimate.formattedSize} · Single-turn file handoff
        {:else}
          Inline prompt: {bundleEstimate.formattedSize} · Single-turn handoff
        {/if}
      </div>
      {#if onSend}
        <button
          type="button"
          class="gp-btn w-full justify-center"
          data-variant="primary"
          data-size="sm"
          disabled={sending}
          data-testid="review-inspector-send-agent"
          onclick={() => onSend?.("terminal")}
        >
          <Send size={12} />
          <span>
            {comments.length === 1
              ? "Send 1 comment to agent"
              : `Send all ${comments.length} comments to agent`}
          </span>
        </button>
      {/if}
      <div class="flex items-center gap-2">
        {#if onSend}
          <button
            type="button"
            class="gp-btn flex-1 justify-center"
            data-size="sm"
            disabled={sending}
            data-testid="review-inspector-send-mavi"
            onclick={() => onSend?.("mavi")}
          >
            Send to Mavi
          </button>
        {/if}
        {#if onClear}
          <button
            type="button"
            class="gp-btn"
            data-variant="ghost"
            data-size="sm"
            data-testid="review-inspector-clear"
            onclick={() => onClear?.()}
          >
            Clear
          </button>
        {/if}
      </div>
    </footer>
  {/if}
</aside>
