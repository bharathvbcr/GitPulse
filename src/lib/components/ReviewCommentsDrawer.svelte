<script lang="ts">
  import { ExternalLink, Loader, MessageSquare, Pencil, Send, Trash } from "@lucide/svelte";
  import {
    partitionReviewCommentsForAgent,
    type ReviewComment,
  } from "../diff/reviewComments";
  import { AGENT_MESSAGE_MAX_BYTES } from "../workbench/sendToAgent";
  import MarkdownBody from "./MarkdownBody.svelte";

  interface Props {
    comments: readonly ReviewComment[];
    label?: string;
    prNumber?: number;
    sending?: boolean;
    /** Which send is in flight, so that button shows a spinner and an active label. */
    sendingTarget?: "terminal" | "mavi" | null;
    activeBatchIndex?: number;
    onSelectBatch?: (batchIndex: number) => void;
    onSend: (target: "terminal" | "mavi", batchIndex: number) => void;
    onUpdate: (id: string, note: string) => void;
    onRemove: (id: string) => void;
    onClear: () => void;
    onJump?: (comment: ReviewComment) => void;
    drawerTestId?: string;
    sendTestId?: string;
    maviTestId?: string;
    /** Mavi button text, e.g. "Send to active thread" when a thread is targeted. */
    maviLabel?: string;
    /** Mavi button tooltip naming the thread the comments go to. */
    maviTitle?: string;
    /** Hide the terminal send button when the host only delivers to one Mavi thread. */
    showTerminalSend?: boolean;
  }

  let {
    comments,
    label,
    prNumber,
    sending = false,
    sendingTarget = null,
    activeBatchIndex = 0,
    onSelectBatch,
    onSend,
    onUpdate,
    onRemove,
    onClear,
    onJump,
    drawerTestId = "diff-review-comments-drawer",
    sendTestId = "review-drawer-send-agent",
    maviTestId = "review-drawer-send-mavi",
    maviLabel = "Send to Mavi",
    maviTitle,
    showTerminalSend = true,
  }: Props = $props();

  const batches = $derived(partitionReviewCommentsForAgent(comments, { label, prNumber }));
  const batchCount = $derived(batches.length);
  const safeBatchIndex = $derived(
    batchCount > 0 ? Math.min(Math.max(0, activeBatchIndex), batchCount - 1) : 0,
  );
  const activeBatch = $derived(batches[safeBatchIndex] ?? null);
  const totalBytes = $derived(batches.reduce((sum, b) => sum + b.bytes, 0));
  const activeBatchRatio = $derived(
    activeBatch ? Math.min(100, Math.round((activeBatch.bytes / AGENT_MESSAGE_MAX_BYTES) * 100)) : 0,
  );
  const batchIndexByCommentId = $derived.by(() => {
    const map = new Map<string, number>();
    for (const batch of batches) {
      for (const comment of batch.comments) {
        map.set(comment.id, batch.batchIndex);
      }
    }
    return map;
  });

  let editingId = $state<string | null>(null);
  let editDraft = $state("");

  function formatKb(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    return `${(bytes / 1024).toFixed(1)} KB`;
  }

  function formatAnchor(comment: ReviewComment): string {
    return comment.endLine > comment.startLine
      ? `${comment.filePath}:${comment.startLine}-${comment.endLine}`
      : `${comment.filePath}:${comment.startLine}`;
  }

  function startEdit(comment: ReviewComment) {
    editingId = comment.id;
    editDraft = comment.note;
  }

  function cancelEdit() {
    editingId = null;
    editDraft = "";
  }

  function saveEdit() {
    if (!editingId) return;
    const trimmed = editDraft.trim();
    if (!trimmed) return;
    onUpdate(editingId, trimmed);
    editingId = null;
    editDraft = "";
  }

  const sendButtonLabel = $derived(
    batchCount > 1
      ? `Send batch ${safeBatchIndex + 1} of ${batchCount} to agent`
      : `Send ${comments.length} review comment${comments.length === 1 ? "" : "s"} to agent`,
  );
</script>

{#if comments.length > 0}
  <section
    class="shrink-0 flex flex-col max-h-72 rounded-lg border border-edge bg-surface/85 font-sans text-xs overflow-hidden"
    data-testid={drawerTestId}
    aria-label="Anchored review comments"
  >
    <!-- Header bar with count, live byte/batch meter, and dispatch actions -->
    <div class="shrink-0 flex flex-wrap items-center justify-between gap-2 bg-surface px-3 py-2">
      <div class="flex flex-wrap items-center gap-2.5 min-w-0">
        <span class="inline-flex items-center gap-1.5 font-semibold text-textPrimary">
          <MessageSquare size={13} class="shrink-0 text-accent" />
          <span>Anchored review comments ({comments.length})</span>
        </span>

        <div class="inline-flex items-center gap-2" data-testid="review-drawer-byte-meter">
          <div
            class="w-24 h-1.5 rounded-full bg-background overflow-hidden border border-edge"
            role="progressbar"
            aria-label="Active batch payload size"
            aria-valuemin={0}
            aria-valuemax={AGENT_MESSAGE_MAX_BYTES}
            aria-valuenow={activeBatch?.bytes ?? 0}
          >
            <div
              class="h-full {batchCount > 1 || activeBatchRatio >= 90 ? 'bg-warn' : 'bg-accent'}"
              style:width="{activeBatchRatio}%"
            ></div>
          </div>
          <span class="text-micro text-textMuted tabular-nums">
            {#if batchCount > 1}
              {formatKb(totalBytes)} total · {batchCount} batches (8 KB cap)
            {:else}
              {formatKb(totalBytes)} / 8 KB
            {/if}
          </span>
        </div>

        {#if batchCount > 1}
          <div class="inline-flex items-center gap-1" role="group" aria-label="Select dispatch batch">
            {#each batches as batch (batch.batchIndex)}
              <button
                type="button"
                class="gp-btn {batch.batchIndex === safeBatchIndex ? 'border-accent bg-accent/10 text-accent font-semibold' : 'text-textMuted'}"
                data-size="sm"
                aria-pressed={batch.batchIndex === safeBatchIndex}
                data-testid={`review-drawer-batch-tab-${batch.batchIndex + 1}`}
                onclick={() => onSelectBatch?.(batch.batchIndex)}
              >
                Batch {batch.batchIndex + 1} ({batch.includedCount})
              </button>
            {/each}
          </div>
        {/if}
      </div>

      <div class="flex flex-wrap items-center gap-1.5 shrink-0">
        {#if showTerminalSend}
          <button
            type="button"
            class="gp-btn"
            data-variant="primary"
            data-size="sm"
            disabled={sending}
            aria-busy={sendingTarget === "terminal"}
            data-testid={sendTestId}
            onclick={() => onSend("terminal", safeBatchIndex)}
          >
            {#if sendingTarget === "terminal"}
              <Loader size={12} class="animate-spin" />
              <span>Sending…</span>
            {:else}
              <Send size={12} />
              <span>{sendButtonLabel}</span>
            {/if}
          </button>
        {/if}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={sending}
          aria-busy={sendingTarget === "mavi"}
          data-testid={maviTestId}
          title={maviTitle}
          onclick={() => onSend("mavi", safeBatchIndex)}
        >
          {#if sendingTarget === "mavi"}
            <Loader size={12} class="animate-spin" />
            <span>Opening Mavi…</span>
          {:else}
            {maviLabel}
          {/if}
        </button>
        <button
          type="button"
          class="gp-btn"
          data-variant="ghost"
          data-size="sm"
          data-testid="review-drawer-clear"
          onclick={onClear}
        >
          Clear all
        </button>
      </div>
    </div>

    <!-- Scrollable list of anchored comment cards -->
    <div class="flex-1 min-h-0 overflow-y-auto p-2 space-y-1.5">
      {#each comments as comment (comment.id)}
        {@const isEditing = editingId === comment.id}
        {@const cardBatchIdx = batchIndexByCommentId.get(comment.id) ?? 0}
        <article
          class="rounded-lg border {isEditing ? 'border-accent/65' : 'border-edge'} bg-background px-3 py-2 space-y-1.5"
          data-testid="review-drawer-card"
        >
          <div class="flex items-center justify-between gap-2">
            <div class="flex flex-wrap items-center gap-2 min-w-0">
              {#if onJump}
                <button
                  type="button"
                  class="inline-flex items-center gap-1 font-mono text-micro text-accent hover:underline text-left min-w-0 truncate"
                  data-testid="review-drawer-jump"
                  title={`Jump to ${formatAnchor(comment)}`}
                  onclick={() => onJump(comment)}
                >
                  <span class="truncate">{formatAnchor(comment)}</span>
                  <ExternalLink size={11} class="shrink-0" />
                </button>
              {:else}
                <span class="font-mono text-micro text-accent truncate">
                  {formatAnchor(comment)}
                </span>
              {/if}
              <span
                class="gp-chip"
                data-tone={batchCount > 1 && cardBatchIdx === safeBatchIndex ? "accent" : "neutral"}
                data-testid="review-drawer-batch-badge"
              >
                Batch {cardBatchIdx + 1}
              </span>
            </div>

            <div class="flex items-center gap-1 shrink-0">
              <button
                type="button"
                class="gp-btn {isEditing ? 'border-accent/65 bg-accent/10 text-accent' : 'text-textMuted'}"
                data-size="sm"
                data-variant={isEditing ? undefined : "ghost"}
                aria-label={`Edit comment on ${formatAnchor(comment)}`}
                data-testid="review-drawer-edit"
                onclick={() => (isEditing ? cancelEdit() : startEdit(comment))}
              >
                <Pencil size={11} />
                <span>Edit</span>
              </button>
              <button
                type="button"
                class="gp-icon-btn text-textMuted hover:text-danger shrink-0"
                data-size="sm"
                aria-label={`Remove comment on ${formatAnchor(comment)}`}
                data-testid="review-drawer-remove"
                onclick={() => {
                  if (editingId === comment.id) cancelEdit();
                  onRemove(comment.id);
                }}
              >
                <Trash size={11} />
              </button>
            </div>
          </div>

          {#if isEditing}
            <div class="space-y-1.5" data-testid="review-drawer-editor">
              <textarea
                class="gp-field-multi w-full min-h-14 text-xs"
                aria-label={`Edit review note for ${formatAnchor(comment)}`}
                bind:value={editDraft}
                onkeydown={(e) => {
                  if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                    e.preventDefault();
                    saveEdit();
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
                  data-size="sm"
                  data-variant="ghost"
                  data-testid="review-drawer-cancel-edit"
                  onclick={cancelEdit}
                >
                  Cancel
                </button>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  data-variant="primary"
                  disabled={!editDraft.trim()}
                  data-testid="review-drawer-save-edit"
                  onclick={saveEdit}
                >
                  Save
                </button>
              </div>
            </div>
          {:else}
            <MarkdownBody source={comment.note} density="dense" class="text-meta text-textPrimary select-text" />
          {/if}
        </article>
      {/each}
    </div>
  </section>
{/if}
