<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * One inline review thread: where it is, the end of the diff it was written
   * on, and its replies. Resolved and outdated ones start folded.
   */
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import type { PrReviewThread } from "../../github/types";
  import { hunkTail, replyWindow, startsFolded, threadLineLabel } from "../../github/pullRequestTimeline";
  import PullRequestBody from "./PullRequestBody.svelte";
  import PullRequestByline from "./PullRequestByline.svelte";

  let {
    thread,
    repoPath,
    sending = false,
    onSend,
  }: {
    thread: PrReviewThread;
    repoPath: string;
    sending?: boolean;
    onSend: (thread: PrReviewThread) => void;
  } = $props();

  /** Null until the reader chooses; until then the thread's own state decides. */
  let chosen = $state<boolean | null>(null);
  let whole = $state(false);
  const open = $derived(chosen ?? !startsFolded(thread));
  const lines = $derived(hunkTail(thread.diff_hunk));
  const replies = $derived(replyWindow(thread.comments, whole));
  const unread = $derived(Math.max(0, thread.comments_total - thread.comments.length));
  const first = $derived(thread.comments[0]);
</script>

{#snippet comments(list: readonly PrReviewThread["comments"][number][])}
  {#each list as comment, index (`${index}:${comment.id}`)}
    <div class="space-y-1">
      <PullRequestByline author={comment.author} at={comment.created_at} url={comment.url} what="comment" />
      <PullRequestBody source={comment.body} truncated={comment.body_truncated} {repoPath} what="comment" />
    </div>
  {/each}
{/snippet}

<div class="rounded-lg border border-edge bg-background/60 text-xs" data-pr-thread data-resolved={thread.resolved}>
  <div class="flex flex-wrap items-center gap-1.5 px-2 py-1.5">
    <button
      type="button"
      class="flex min-w-0 flex-1 items-center gap-1.5 text-left"
      aria-expanded={open}
      onclick={() => (chosen = !open)}
    >
      {#if open}<ChevronDown size={12} class="shrink-0" aria-hidden="true" />{:else}<ChevronRight
          size={12}
          class="shrink-0"
          aria-hidden="true"
        />{/if}
      <span class="shrink-0 font-mono text-meta text-textPrimary">{threadLineLabel(thread)}</span>
      {#if !open && first}
        <span class="min-w-0 truncate text-meta text-textMuted">{first.author}: {first.body}</span>
      {/if}
    </button>
    {#if thread.resolved}
      <span class="gp-chip" data-size="inline" data-tone="ok">
        Resolved{thread.resolved_by ? ` by ${thread.resolved_by}` : ""}
      </span>
    {/if}
    {#if thread.outdated}<span class="gp-chip" data-size="inline" data-tone="neutral">Outdated</span>{/if}
    <button
      type="button"
      class="gp-btn shrink-0"
      data-size="sm"
      disabled={sending || thread.comments.length === 0}
      onclick={() => onSend(thread)}
    >Send to agent</button>
  </div>
  {#if open}
    <div class="space-y-3 px-2 pb-2">
      {#if lines.length > 0}
        <pre class="overflow-x-auto rounded bg-surface/60 py-1 font-mono text-micro text-textPrimary" aria-label="Diff the thread is on">{#each lines as line, index (index)}<span
              class="block px-2 {line.kind === 'add' ? 'bg-ok/10' : line.kind === 'del' ? 'bg-danger/10' : ''}"
              >{line.text || " "}</span
            >{/each}</pre>
      {/if}
      {@render comments(replies.head)}
      {#if replies.hidden > 0}
        <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" onclick={() => (whole = true)}>
          Show {replies.hidden} more {replies.hidden === 1 ? "reply" : "replies"}
        </button>
        {@render comments(replies.tail)}
      {/if}
      {#if thread.comments.length === 0}
        <div class="text-meta text-warn">The comments in this thread couldn't be read.</div>
      {:else if unread > 0}
        <div class="text-meta text-warn">
          {unread} more {unread === 1 ? "reply is" : "replies are"} on GitHub and not shown here.
        </div>
      {/if}
    </div>
  {/if}
</div>
