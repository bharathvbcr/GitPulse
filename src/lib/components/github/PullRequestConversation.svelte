<script lang="ts">
  import { CheckCircle2, Code2, MessageSquare, RotateCcw } from "@lucide/svelte";
  import type { PrConversation, PrReviewThread } from "../../github/types";
  import { formatSuggestionBlock, parseSuggestionBlocks } from "../../github/reviewSuggestions";

  interface Props {
    conversation: PrConversation;
    busy?: boolean;
    threadBusyId?: string | null;
    onReplyThread?: (threadId: string, body: string) => Promise<boolean> | boolean;
    onToggleResolveThread?: (threadId: string, resolved: boolean) => Promise<boolean> | boolean;
  }

  let {
    conversation,
    busy = false,
    threadBusyId = null,
    onReplyThread,
    onToggleResolveThread,
  }: Props = $props();

  let replyingThreadId = $state<string | null>(null);
  let replyDraft = $state("");

  function openReply(threadId: string) {
    replyingThreadId = threadId;
    replyDraft = "";
  }

  function insertSuggestion() {
    const block = formatSuggestionBlock("");
    replyDraft = replyDraft.trim() ? `${replyDraft.trimEnd()}\n\n${block}` : block;
  }

  async function submitReply(threadId: string) {
    const body = replyDraft.trim();
    if (!body || !onReplyThread) return;
    const ok = await onReplyThread(threadId, body);
    if (ok) {
      replyingThreadId = null;
      replyDraft = "";
    }
  }

  function formatAnchor(thread: PrReviewThread): string {
    if (!thread.line) return thread.path;
    if (thread.start_line && thread.start_line < thread.line) {
      return `${thread.path}:${thread.start_line}-${thread.line}`;
    }
    return `${thread.path}:${thread.line}`;
  }

  function formatShortTime(iso: string): string {
    if (!iso) return "";
    const parsed = Date.parse(iso);
    if (Number.isNaN(parsed)) return iso;
    const diffMs = Date.now() - parsed;
    const mins = Math.floor(diffMs / 60_000);
    if (mins < 1) return "just now";
    if (mins < 60) return `${mins}m ago`;
    const hours = Math.floor(mins / 60);
    if (hours < 24) return `${hours}h ago`;
    const days = Math.floor(hours / 24);
    return `${days}d ago`;
  }

  function reviewTone(state: string): string {
    switch (state.toUpperCase()) {
      case "APPROVED":
        return "ok";
      case "CHANGES_REQUESTED":
        return "danger";
      default:
        return "neutral";
    }
  }

  const hasContent = $derived(
    conversation.comments.length > 0 ||
      conversation.reviews.length > 0 ||
      conversation.threads.length > 0,
  );
</script>

<div class="space-y-3 text-meta" data-testid="pr-conversation">
  {#if !hasContent}
    <div class="flex items-center gap-2 rounded-lg border border-border px-3 py-3 text-textMuted">
      <MessageSquare size={14} />
      <span>No conversation comments, reviews, or inline threads yet.</span>
    </div>
  {:else}
    {#if conversation.threads.length > 0}
      <div class="space-y-2">
        <div class="flex items-center justify-between text-micro font-mono text-textMuted">
          <span>Review threads ({conversation.threads.length})</span>
          <span>
            {conversation.threads.filter((t) => !t.is_resolved).length} unresolved
          </span>
        </div>
        {#each conversation.threads as thread (thread.id)}
          {@const isBusy = busy || threadBusyId === thread.id}
          <div
            class="rounded-lg border border-border bg-surface/80 p-2.5 space-y-2"
            data-testid="pr-conversation-thread"
            data-thread-id={thread.id}
          >
            <div class="flex flex-wrap items-center justify-between gap-2">
              <div class="flex flex-wrap items-center gap-1.5 min-w-0">
                <span class="font-mono text-micro text-textPrimary truncate">{formatAnchor(thread)}</span>
                <span class="gp-chip" data-tone={thread.is_resolved ? "ok" : "neutral"}>
                  {thread.is_resolved ? "Resolved" : "Unresolved"}
                </span>
                {#if thread.is_outdated}
                  <span class="gp-chip" data-tone="warn">Outdated</span>
                {/if}
              </div>
              <div class="flex items-center gap-1.5 shrink-0">
                {#if onReplyThread}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={isBusy}
                    data-testid="pr-thread-reply-btn"
                    onclick={() => openReply(thread.id)}
                  >
                    Reply
                  </button>
                {/if}
                {#if onToggleResolveThread && !thread.is_resolved && thread.viewer_can_resolve}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={isBusy}
                    data-testid="pr-thread-resolve-btn"
                    onclick={() => void onToggleResolveThread?.(thread.id, true)}
                  >
                    <CheckCircle2 size={12} />
                    <span>Resolve</span>
                  </button>
                {:else if onToggleResolveThread && thread.is_resolved && thread.viewer_can_unresolve}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={isBusy}
                    data-testid="pr-thread-unresolve-btn"
                    onclick={() => void onToggleResolveThread?.(thread.id, false)}
                  >
                    <RotateCcw size={12} />
                    <span>Unresolve</span>
                  </button>
                {/if}
              </div>
            </div>

            <div class="space-y-2">
              {#each thread.comments as comment (comment.id)}
                <div class="rounded border border-border/65 bg-background/70 px-2.5 py-1.5 space-y-1">
                  <div class="flex items-center gap-1.5 text-micro text-textMuted">
                    <span class="font-medium text-textPrimary">@{comment.author}</span>
                    {#if comment.created_at}
                      <span>· {formatShortTime(comment.created_at)}</span>
                    {/if}
                  </div>
                  <div class="space-y-1.5 text-meta text-textPrimary/90 font-sans">
                    {#each parseSuggestionBlocks(comment.body) as part, partIdx (partIdx)}
                      {#if part.kind === "suggestion"}
                        <div class="rounded border border-ok/35 bg-ok/10 overflow-hidden" data-testid="review-suggestion-block">
                          <div class="bg-ok/15 px-2 py-0.5 text-micro font-mono text-ok">Suggested change</div>
                          <pre class="overflow-x-auto px-2 py-1 font-mono text-micro text-textPrimary">{part.code}</pre>
                        </div>
                      {:else}
                        <p class="whitespace-pre-wrap break-words">{part.text}</p>
                      {/if}
                    {/each}
                  </div>
                </div>
              {/each}
            </div>

            {#if replyingThreadId === thread.id}
              <div class="rounded border border-accent/35 bg-background p-2 space-y-1.5" data-testid="pr-thread-reply-composer">
                <textarea
                  class="gp-field-multi w-full min-h-12 text-xs font-sans"
                  placeholder="Write a reply…"
                  aria-label={`Reply to thread on ${thread.path}`}
                  bind:value={replyDraft}
                  disabled={isBusy}
                  onkeydown={(e) => {
                    if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                      e.preventDefault();
                      void submitReply(thread.id);
                    } else if (e.key === "Escape") {
                      e.preventDefault();
                      replyingThreadId = null;
                    }
                  }}
                ></textarea>
                <div class="flex items-center justify-between gap-2">
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    data-variant="ghost"
                    disabled={isBusy}
                    onclick={insertSuggestion}
                  >
                    <Code2 size={12} />
                    <span>Suggest change</span>
                  </button>
                  <div class="flex items-center gap-1.5">
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-variant="ghost"
                      disabled={isBusy}
                      onclick={() => (replyingThreadId = null)}
                    >
                      Cancel
                    </button>
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-variant="primary"
                      disabled={isBusy || !replyDraft.trim()}
                      data-testid="pr-thread-reply-submit"
                      onclick={() => void submitReply(thread.id)}
                    >
                      Post reply
                    </button>
                  </div>
                </div>
              </div>
            {/if}
          </div>
        {/each}
      </div>
    {/if}

    {#if conversation.reviews.length > 0}
      <div class="space-y-1.5">
        <div class="text-micro font-mono text-textMuted">Reviews ({conversation.reviews.length})</div>
        {#each conversation.reviews as review (review.id)}
          <div class="rounded-lg border border-border bg-surface/60 px-2.5 py-2 space-y-1">
            <div class="flex flex-wrap items-center gap-1.5 text-micro text-textMuted">
              <span class="font-medium text-textPrimary">@{review.author}</span>
              <span class="gp-chip" data-tone={reviewTone(review.state)}>
                {review.state.toLowerCase().replaceAll("_", " ")}
              </span>
              {#if review.submitted_at}
                <span>· {formatShortTime(review.submitted_at)}</span>
              {/if}
            </div>
            {#if review.body.trim()}
              <p class="whitespace-pre-wrap break-words text-textPrimary/90 font-sans">{review.body}</p>
            {/if}
          </div>
        {/each}
      </div>
    {/if}

    {#if conversation.comments.length > 0}
      <div class="space-y-1.5">
        <div class="text-micro font-mono text-textMuted">Comments ({conversation.comments.length})</div>
        {#each conversation.comments as comment (comment.id)}
          <div class="rounded-lg border border-border bg-surface/60 px-2.5 py-2 space-y-1">
            <div class="flex items-center gap-1.5 text-micro text-textMuted">
              <span class="font-medium text-textPrimary">@{comment.author}</span>
              {#if comment.created_at}
                <span>· {formatShortTime(comment.created_at)}</span>
              {/if}
            </div>
            <p class="whitespace-pre-wrap break-words text-textPrimary/90 font-sans">{comment.body}</p>
          </div>
        {/each}
      </div>
    {/if}
  {/if}
</div>
