<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * One GitHub review thread: its comments, a reply box, and resolve/unresolve.
   *
   * Replying and resolving publish on GitHub, so both go through the callbacks,
   * whose owner confirms first. A callback resolves `true` once it was sent.
   */
  import CheckCircle2 from "@lucide/svelte/icons/check-circle-2";
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import MessageSquare from "@lucide/svelte/icons/message-square";
  import RotateCcw from "@lucide/svelte/icons/rotate-ccw";
  import { untrack } from "svelte";
  import type { PullRequestReviewThread } from "../../github/types";
  import {
    composerDraftStore,
    confirmDiscardDraft,
    type PullRequestReplyDraft,
  } from "../../stores/composerDraftStore";
  import MarkdownBody from "../MarkdownBody.svelte";

  interface Props {
    thread: PullRequestReviewThread;
    /** Name the file and line, for a thread shown away from its line. */
    showLocation?: boolean;
    busy?: boolean;
    /** Where an unsent reply is kept while the row is closed. */
    draftKey?: string;
    onReply?: (threadId: string, body: string) => Promise<boolean>;
    onResolve?: (threadId: string, resolved: boolean) => Promise<boolean>;
  }

  let { thread, showLocation = false, busy = false, draftKey, onReply, onResolve }: Props = $props();

  // The card is keyed by thread, so its draft is read once.
  let replyBody = $state(
    untrack(() => (draftKey ? (composerDraftStore.get<PullRequestReplyDraft>(draftKey)?.body ?? "") : "")),
  );
  let replyOpen = $state(untrack(() => replyBody !== ""));
  let expandedOverride = $state<boolean | null>(null);

  $effect(() => {
    if (!draftKey) return;
    if (replyBody !== "") composerDraftStore.set(draftKey, { kind: "pr-reply", body: replyBody });
    else if (composerDraftStore.has(draftKey)) composerDraftStore.delete(draftKey);
  });

  const expanded = $derived(expandedOverride ?? !thread.is_resolved);
  const firstComment = $derived(thread.comments[0] ?? null);
  const preview = $derived(firstComment?.body.trim().slice(0, 200).replace(/\s+/g, " ") ?? "");
  const commentCount = $derived(
    `${thread.comments.length}${thread.comments_truncated ? "+" : ""} comment${thread.comments.length === 1 && !thread.comments_truncated ? "" : "s"}`,
  );
  const location = $derived.by(() => {
    const line = thread.line ?? thread.original_line;
    if (line === null) return thread.path;
    return thread.line !== null && thread.start_line !== null && thread.start_line < line
      ? `${thread.path}:${thread.start_line}-${line}`
      : `${thread.path}:${line}`;
  });

  function formatDate(iso: string): string {
    const parsed = new Date(iso);
    if (Number.isNaN(parsed.getTime())) return iso;
    return parsed.toLocaleString(undefined, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
  }

  async function submitReply() {
    const body = replyBody.trim();
    if (!onReply || !body || busy) return;
    const key = draftKey;
    if (!(await onReply(thread.id, body))) return;
    // The row may have closed meanwhile, and then no effect drops the draft.
    if (key) composerDraftStore.delete(key);
    replyBody = "";
    replyOpen = false;
  }

  async function closeReply() {
    const ok = await confirmDiscardDraft({
      dirty: replyBody.trim().length > 0,
      title: "Discard reply?",
      message: "Your unsent reply will be discarded.",
      confirmLabel: "Discard reply",
    });
    if (!ok) return;
    replyBody = "";
    replyOpen = false;
  }
</script>

<div
  class="mx-4 my-1.5 whitespace-normal rounded-lg border border-border bg-surface font-sans text-micro text-textPrimary"
  data-testid="review-thread"
  data-thread-id={thread.id}
>
  <div class="flex flex-wrap items-center gap-2 px-2.5 py-1.5">
    <button
      type="button"
      class="flex min-w-0 flex-1 items-center gap-1.5 text-left text-textMuted transition-colors hover:text-textPrimary"
      aria-expanded={expanded}
      data-testid="review-thread-toggle"
      onclick={() => (expandedOverride = !expanded)}
    >
      {#if expanded}
        <ChevronDown size={12} class="shrink-0" />
      {:else}
        <ChevronRight size={12} class="shrink-0" />
      {/if}
      <span class="gp-chip shrink-0" data-tone={thread.is_resolved ? "ok" : "warn"}>
        {thread.is_resolved ? "Resolved" : "Unresolved"}
      </span>
      {#if thread.is_outdated}
        <span class="gp-chip shrink-0" data-tone="neutral">Outdated</span>
      {/if}
      {#if showLocation}
        <span class="truncate font-mono text-textPrimary">{location}</span>
      {/if}
      {#if !expanded && firstComment}
        <span class="min-w-0 flex-1 truncate">{firstComment.author || "ghost"}: {preview}</span>
      {/if}
      <span class="shrink-0 font-mono">{commentCount}</span>
    </button>
    {#if onResolve}
      <button
        type="button"
        class="gp-btn shrink-0"
        data-size="sm"
        disabled={busy}
        data-testid="review-thread-resolve"
        onclick={() => void onResolve?.(thread.id, !thread.is_resolved)}
      >
        {#if thread.is_resolved}
          <RotateCcw size={11} />
          <span>Unresolve…</span>
        {:else}
          <CheckCircle2 size={11} />
          <span>Resolve…</span>
        {/if}
      </button>
    {/if}
  </div>

  {#if expanded}
    <div class="space-y-1.5 px-2.5 pb-2">
      {#each thread.comments as comment (comment.id)}
        <div class="space-y-1 rounded-md bg-background/60 p-2">
          <div class="flex flex-wrap items-center gap-2 text-textMuted">
            <span class="font-medium text-textPrimary">{comment.author || "ghost"}</span>
            {#if comment.created_at}
              <span class="font-mono">{formatDate(comment.created_at)}</span>
            {/if}
          </div>
          <MarkdownBody source={comment.body} class="text-meta text-textPrimary/90 select-text" />
          {#if comment.body_truncated}
            <div class="text-warn">This comment is longer than shown here; open it on GitHub for the rest.</div>
          {/if}
        </div>
      {/each}
      {#if thread.comments_truncated}
        <div class="text-warn">More replies are on GitHub.</div>
      {/if}

      {#if onReply && replyOpen}
        <div class="space-y-1.5" data-testid="review-thread-reply-form">
          <textarea
            class="gp-field-multi w-full min-h-12 text-xs"
            placeholder="Reply (Markdown supported)"
            aria-label={`Reply to the review thread on ${location}`}
            bind:value={replyBody}
            disabled={busy}
            onkeydown={(e) => {
              if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                e.preventDefault();
                void submitReply();
              } else if (e.key === "Escape") {
                e.preventDefault();
                void closeReply();
              }
            }}
          ></textarea>
          <div class="flex items-center justify-end gap-1.5">
            <button type="button" class="gp-btn" data-size="sm" data-variant="ghost" disabled={busy} onclick={() => void closeReply()}>Cancel</button>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-variant="primary"
              disabled={busy || !replyBody.trim()}
              data-testid="review-thread-reply-submit"
              onclick={() => void submitReply()}
            >Post reply…</button>
          </div>
        </div>
      {:else if onReply}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-variant="ghost"
          disabled={busy}
          data-testid="review-thread-reply-open"
          onclick={() => (replyOpen = true)}
        >
          <MessageSquare size={11} />
          <span>Reply</span>
        </button>
      {/if}
    </div>
  {/if}
</div>
