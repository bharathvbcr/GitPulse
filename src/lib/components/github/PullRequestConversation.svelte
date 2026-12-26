<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * What people said on a pull request: inline threads under their file, then
   * comments and reviews in the order they were written.
   *
   * Mounted when its tab is first opened, so a detail nobody reads the talk of
   * costs no extra `gh` call. A read that failed, was cut or came back in part
   * says so; "no comments" is claimed only for a complete answer. A failed
   * re-read keeps the conversation already on screen.
   */
  import { untrack } from "svelte";
  import { SvelteSet } from "svelte/reactivity";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import {
    associationLabel,
    BODIES_AT_ONCE,
    buildTimeline,
    conversationNotices,
    groupThreads,
    hiddenLabel,
    isConversationEmpty,
    latestEntries,
    reviewStateFact,
    threadsWithin,
    unresolvedFact,
  } from "../../github/pullRequestTimeline";
  import { reviewThreadPrompt } from "../../github/prAgentPrompt";
  import type { PrFact } from "../../github/prPresentation";
  import type { PrReviewThread, PullRequestConversation, PullRequestDetail } from "../../github/types";
  import { invoke } from "../../ipc/invoke";
  import { toastStore } from "../../stores/toastStore";
  import { sendUntrustedToAgentFromPage } from "../../terminal/sendFromPage";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import Skeleton from "../Skeleton.svelte";
  import PullRequestBody from "./PullRequestBody.svelte";
  import PullRequestByline from "./PullRequestByline.svelte";
  import PullRequestThread from "./PullRequestThread.svelte";

  let {
    repoPath,
    number,
    slug,
    pr,
    revision = 0,
    onUnresolved,
  }: {
    repoPath: string;
    number: number;
    slug: string;
    pr: PullRequestDetail;
    /** Raised to ask for a new read: a review was submitted, or the detail refreshed. */
    revision?: number;
    /** What the tab says about open threads; null when there is nothing to say. */
    onUnresolved?: (fact: PrFact | null) => void;
  } = $props();

  let conversation = $state.raw<PullRequestConversation | null>(null);
  let loading = $state(false);
  let error = $state<string | null>(null);
  let sending = $state(false);
  let entryBodies = $state(BODIES_AT_ONCE);
  let threadBodies = $state(BODIES_AT_ONCE);
  /** Hidden comments and bare review lines the reader opened, by entry key. */
  const opened = new SvelteSet<string>();
  let guard: AsyncGuard | null = null;

  async function load() {
    guard?.cancel();
    const mine = createAsyncGuard();
    guard = mine;
    loading = true;
    error = null;
    const failure = (cause: unknown) => {
      const copy = describeFailure({ verb: "load", object: `the conversation on #${number}` }, cause);
      return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
    };
    try {
      const next = await invoke<PullRequestConversation>("cmd_github_pr_conversation", { repoPath, number });
      if (!mine.isLive()) return;
      if (!next.available) {
        error = failure(next.error || "GitHub returned nothing for it.");
        return;
      }
      conversation = next;
      onUnresolved?.(unresolvedFact(next));
    } catch (cause) {
      if (mine.isLive()) error = failure(cause);
    } finally {
      if (mine.isLive()) loading = false;
    }
  }

  /** Derived, so a new object for the same pull request is not a new read. */
  const subject = $derived(`${repoPath}:${number}`);
  const wanted = $derived(`${subject}:${revision}`);

  $effect(() => {
    void subject;
    untrack(() => {
      conversation = null;
      entryBodies = BODIES_AT_ONCE;
      threadBodies = BODIES_AT_ONCE;
      opened.clear();
    });
  });

  $effect(() => {
    void wanted;
    untrack(() => void load());
    return () => guard?.cancel();
  });

  const timeline = $derived(conversation ? buildTimeline(conversation) : []);
  const recent = $derived(latestEntries(timeline, entryBodies));
  const files = $derived(conversation ? threadsWithin(groupThreads(conversation.threads), threadBodies) : null);
  const notices = $derived(conversation ? conversationNotices(conversation) : []);
  const unresolved = $derived(conversation ? unresolvedFact(conversation) : null);

  async function sendThread(thread: PrReviewThread) {
    if (sending) return;
    sending = true;
    try {
      // It reports its own refusal: with no live agent the text goes nowhere.
      if (await sendUntrustedToAgentFromPage(reviewThreadPrompt(pr, slug, thread), repoPath)) {
        toastStore.success("Placed the thread in the agent's prompt. Read it there, then send it.");
      }
    } finally {
      sending = false;
    }
  }
</script>

<div class="space-y-3" data-testid="pr-conversation" aria-busy={loading}>
  {#if error}
    <div class="gp-notice" data-tone="danger" role="alert">
      <span class="min-w-0 flex-1">{error}{conversation ? " What is shown is from the last read." : ""}</span>
      <button type="button" class="gp-btn shrink-0" data-size="sm" disabled={loading} onclick={() => void load()}>Try again</button>
    </div>
  {/if}
  {#if !conversation}
    {#if !error}<Skeleton variant="text" count={4} />{/if}
  {:else}
    {#each notices as notice, index (index)}
      <!-- Wrapped: a toned notice clears its own margin, and with it the list's spacing. -->
      <div><div class="gp-notice" data-tone="warn" data-testid="pr-conversation-notice">{notice}</div></div>
    {/each}
    {#if isConversationEmpty(conversation)}
      <div class="text-textMuted" data-testid="pr-conversation-empty">No comments or reviews yet.</div>
    {/if}

    {#if files && files.shown.length > 0}
      <section class="space-y-2" aria-label="Inline threads">
        <div class="flex flex-wrap items-center gap-2">
          <span class="gp-label">Inline threads</span>
          {#if unresolved}<span class="gp-chip" data-tone={unresolved.tone}>{unresolved.label}</span>{/if}
        </div>
        {#each files.shown as file (file.path)}
          <div class="space-y-1.5" data-pr-thread-file={file.path}>
            <div class="font-mono text-meta text-textMuted [overflow-wrap:anywhere]">{file.path}</div>
            {#each file.threads as item (item.key)}
              <PullRequestThread thread={item.thread} {repoPath} {sending} onSend={(thread) => void sendThread(thread)} />
            {/each}
          </div>
        {/each}
        {#if files.hidden > 0}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            onclick={() => (threadBodies += BODIES_AT_ONCE)}
          >Show more threads ({files.hidden} not shown)</button>
        {/if}
      </section>
    {/if}

    {#if timeline.length > 0}
      <section class="space-y-3" aria-label="Comments and reviews">
        <span class="gp-label">Comments and reviews</span>
        {#if recent.hidden > 0}
          <div>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              onclick={() => (entryBodies += BODIES_AT_ONCE)}
            >Show more ({recent.hidden} earlier)</button>
          </div>
        {/if}
        {#each recent.shown as entry (entry.key)}
          {#if entry.kind === "envelopes"}
            {@const people = [...new Set(entry.reviews.map((review) => review.author || "Unknown author"))]}
            <div class="space-y-1 text-meta text-textMuted" data-pr-entry="envelopes">
              <button
                type="button"
                class="gp-btn"
                data-variant="ghost"
                data-size="sm"
                aria-expanded={opened.has(entry.key)}
                onclick={() => (opened.has(entry.key) ? opened.delete(entry.key) : opened.add(entry.key))}
              >{entry.reviews.length === 1 ? "A review" : `${entry.reviews.length} reviews`} without a summary, by {people.slice(0, 3).join(", ")}{people.length > 3 ? ` and ${people.length - 3} more` : ""}</button>
              {#if opened.has(entry.key)}
                {#each entry.reviews as review, index (`${index}:${review.id}`)}
                  <PullRequestByline author={review.author} at={review.submitted_at} url={review.url} what="review">
                    <span>left inline comments</span>
                  </PullRequestByline>
                {/each}
              {/if}
            </div>
          {:else if entry.kind === "review"}
            {@const fact = reviewStateFact(entry.review.state)}
            <div class="space-y-1 rounded-lg border border-edge bg-surface/40 p-2.5" data-pr-entry="review">
              <PullRequestByline author={entry.review.author} at={entry.review.submitted_at} url={entry.review.url} what="review">
                <span class="gp-chip" data-size="inline" data-tone={fact.tone}>{fact.label}</span>
              </PullRequestByline>
              {#if entry.review.body.trim() || entry.review.body_truncated}
                <PullRequestBody source={entry.review.body} truncated={entry.review.body_truncated} {repoPath} what="review" />
              {/if}
            </div>
          {:else}
            {@const comment = entry.comment}
            {@const association = associationLabel(comment.author_association)}
            <div class="space-y-1 rounded-lg border border-edge bg-surface/40 p-2.5" data-pr-entry="comment">
              <PullRequestByline author={comment.author} at={comment.created_at} url={comment.url} what="comment">
                {#if association}<span class="gp-chip" data-size="inline" data-tone="neutral">{association}</span>{/if}
                {#if comment.edited}<span>edited</span>{/if}
              </PullRequestByline>
              {#if comment.minimized_reason}
                <div class="flex flex-wrap items-center gap-2 text-meta text-textMuted">
                  <span>{hiddenLabel(comment.minimized_reason)}</span>
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="ghost"
                    data-size="sm"
                    aria-expanded={opened.has(entry.key)}
                    onclick={() => (opened.has(entry.key) ? opened.delete(entry.key) : opened.add(entry.key))}
                  >{opened.has(entry.key) ? "Hide comment" : "Show comment"}</button>
                </div>
              {/if}
              {#if !comment.minimized_reason || opened.has(entry.key)}
                <PullRequestBody source={comment.body} truncated={comment.body_truncated} {repoPath} what="comment" />
              {/if}
            </div>
          {/if}
        {/each}
      </section>
    {/if}
  {/if}
</div>
