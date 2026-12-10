<script lang="ts">
  import { CheckCircle2, ChevronDown, ChevronRight, MessageSquare, RotateCcw, Send } from "@lucide/svelte";
  import type { PullRequestReviewThread } from "../../github/types";

  interface Props {
    thread: PullRequestReviewThread;
    /** Show file path and line number in the header (used in the unmapped/outdated banner). */
    showLocation?: boolean;
    busy?: boolean;
    onReply?: (threadId: string, body: string) => Promise<boolean>;
    onResolve?: (threadId: string, resolved: boolean) => Promise<boolean>;
    onSendToAgent?: (thread: PullRequestReviewThread, target: "terminal" | "mavi") => void;
  }

  let {
    thread,
    showLocation = false,
    busy = false,
    onReply,
    onResolve,
    onSendToAgent,
  }: Props = $props();

  let expandedOverride = $state<boolean | null>(null);
  let replyOpen = $state(false);
  let replyBody = $state("");

  const expanded = $derived(expandedOverride ?? !thread.is_resolved);

  const firstComment = $derived(thread.comments[0] ?? null);
  const previewText = $derived.by(() => {
    const raw = firstComment?.body.trim().replace(/\s+/g, " ") ?? "";
    return raw.length > 90 ? `${raw.slice(0, 90)}…` : raw;
  });

  const locationLabel = $derived.by(() => {
    const effectiveLine = thread.line ?? thread.original_line;
    if (effectiveLine === null) return thread.path;
    if (thread.start_line && thread.start_line < effectiveLine) {
      return `${thread.path}:${thread.start_line}-${effectiveLine}`;
    }
    return `${thread.path}:${effectiveLine}`;
  });

  function formatTimestamp(iso: string): string {
    if (!iso) return "";
    const parsed = Date.parse(iso);
    if (Number.isNaN(parsed)) return iso;
    return new Date(parsed).toLocaleDateString(undefined, { month: "short", day: "numeric" });
  }

  async function submitReply() {
    if (!onReply || !replyBody.trim() || busy) return;
    const ok = await onReply(thread.id, replyBody.trim());
    if (ok) {
      replyBody = "";
      replyOpen = false;
    }
  }
</script>

<div
  class="mx-4 my-1.5 rounded-lg border {thread.is_resolved ? 'border-border/65 bg-surface/60' : 'border-border bg-surface'} font-sans text-micro text-textPrimary"
  data-testid="gh-review-thread"
  data-thread-id={thread.id}
  data-resolved={thread.is_resolved ? "true" : "false"}
>
  {#if !expanded}
    <button
      type="button"
      class="w-full flex items-center gap-2 px-2.5 py-1.5 text-left text-textMuted hover:text-textPrimary transition-colors"
      aria-expanded="false"
      data-testid="gh-review-thread-toggle"
      onclick={() => (expandedOverride = true)}
    >
      <ChevronRight size={12} class="shrink-0" />
      <span class="gp-chip shrink-0" data-tone="ok">Resolved</span>
      {#if showLocation}
        <span class="font-mono text-textMuted shrink-0">{locationLabel}</span>
      {/if}
      {#if thread.is_outdated}
        <span class="gp-chip shrink-0" data-tone="neutral">Outdated</span>
      {/if}
      {#if firstComment}
        <span class="font-mono shrink-0">@{firstComment.author || "unknown"}</span>
        <span class="truncate min-w-0 flex-1">{previewText}</span>
      {:else}
        <span class="truncate min-w-0 flex-1">Resolved conversation</span>
      {/if}
      <span class="shrink-0 font-mono">
        {thread.comments.length} {thread.comments.length === 1 ? "comment" : "comments"}
      </span>
    </button>
  {:else}
    <div class="px-2.5 py-2 space-y-2">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <button
          type="button"
          class="flex items-center gap-1.5 text-left text-textMuted hover:text-textPrimary transition-colors"
          aria-expanded="true"
          data-testid="gh-review-thread-toggle"
          onclick={() => (expandedOverride = false)}
        >
          <ChevronDown size={12} class="shrink-0" />
          <span class="gp-chip" data-tone={thread.is_resolved ? "ok" : "warn"}>
            {thread.is_resolved ? "Resolved" : "Unresolved"}
          </span>
          {#if thread.is_outdated}
            <span class="gp-chip" data-tone="neutral">Outdated</span>
          {/if}
          {#if showLocation}
            <span class="font-mono text-textPrimary">{locationLabel}</span>
          {/if}
          <span class="font-mono text-textMuted">
            GitHub thread · {thread.comments.length} {thread.comments.length === 1 ? "comment" : "comments"}
          </span>
        </button>

        <div class="flex flex-wrap items-center gap-1">
          {#if onSendToAgent}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={busy}
              data-testid="gh-thread-send-agent"
              onclick={() => onSendToAgent?.(thread, "terminal")}
            >
              <Send size={11} />
              <span>Send thread to agent</span>
            </button>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={busy}
              data-testid="gh-thread-send-mavi"
              onclick={() => onSendToAgent?.(thread, "mavi")}
            >
              Send to Mavi
            </button>
          {/if}
          {#if onResolve}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={busy}
              data-testid="gh-thread-resolve-action"
              onclick={() => void onResolve?.(thread.id, !thread.is_resolved)}
            >
              {#if thread.is_resolved}
                <RotateCcw size={11} />
                <span>Unresolve</span>
              {:else}
                <CheckCircle2 size={11} />
                <span>Resolve</span>
              {/if}
            </button>
          {/if}
        </div>
      </div>

      <div class="space-y-1.5">
        {#each thread.comments as comment (comment.id)}
          <div class="rounded bg-background/70 px-2.5 py-1.5 space-y-0.5">
            <div class="flex items-center justify-between gap-2 font-mono text-textMuted">
              <span class="text-textPrimary">@{comment.author || "unknown"}</span>
              {#if comment.created_at}
                <span>{formatTimestamp(comment.created_at)}</span>
              {/if}
            </div>
            <p class="whitespace-pre-wrap break-words text-textPrimary/90 leading-relaxed">{comment.body}</p>
          </div>
        {/each}
        {#if thread.comments_truncated}
          <div class="text-warn">Some replies in this thread were truncated; open on GitHub to view all.</div>
        {/if}
      </div>

      {#if onReply}
        {#if replyOpen}
          <div class="space-y-1.5" data-testid="gh-thread-reply-form">
            <textarea
              class="gp-field-multi w-full min-h-12 text-xs"
              placeholder="Write a reply to this GitHub thread…"
              aria-label={`Reply to review thread on ${locationLabel}`}
              bind:value={replyBody}
              disabled={busy}
              onkeydown={(e) => {
                if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                  e.preventDefault();
                  void submitReply();
                } else if (e.key === "Escape") {
                  e.preventDefault();
                  replyOpen = false;
                }
              }}
            ></textarea>
            <div class="flex items-center justify-end gap-1.5">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-variant="ghost"
                disabled={busy}
                onclick={() => {
                  replyOpen = false;
                  replyBody = "";
                }}
              >
                Cancel
              </button>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-variant="primary"
                disabled={busy || !replyBody.trim()}
                data-testid="gh-thread-reply-submit"
                onclick={() => void submitReply()}
              >
                Post reply…
              </button>
            </div>
          </div>
        {:else}
          <div class="flex items-center">
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-variant="ghost"
              disabled={busy}
              data-testid="gh-thread-reply-open"
              onclick={() => (replyOpen = true)}
            >
              <MessageSquare size={11} />
              <span>Reply</span>
            </button>
          </div>
        {/if}
      {/if}
    </div>
  {/if}
</div>
