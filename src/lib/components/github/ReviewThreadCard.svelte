<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  /**
   * One GitHub review thread: its comments, a reply box, and resolve/unresolve.
   *
   * Replying and resolving publish on GitHub, so both go through the callbacks,
   * whose owner confirms first. A callback resolves `true` once it was sent.
   *
   * Away from its line (`showLocation`) it shows the end of the diff it was
   * written on: the lines an outdated thread is about are nowhere else here.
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
  import { authorName } from "../../github/prPresentation";
  import { hunkTail } from "../../github/reviewThread";
  import {
    extractOriginalLinesFromHunk,
    linesAboveInHunk,
    parseSuggestionBlocks,
    type ApplyLocalSuggestionOutcome,
    type ApplySuggestionRequest,
  } from "../../github/suggestions";
  import { visiblePath } from "../../files/preview/archiveModel";
  import { openWebAddress, webAddress } from "../../github/webAddress";
  import PullRequestBody from "./PullRequestBody.svelte";
  import PullRequestByline from "./PullRequestByline.svelte";
  import SuggestionBlock from "./SuggestionBlock.svelte";

  interface Props {
    thread: PullRequestReviewThread;
    /** Name the file and line, for a thread shown away from its line. */
    showLocation?: boolean;
    busy?: boolean;
    /** Where an unsent reply is kept while the row is closed. */
    draftKey?: string;
    onReply?: (threadId: string, body: string) => Promise<boolean>;
    onResolve?: (threadId: string, resolved: boolean) => Promise<boolean>;
    /** Applies a fenced suggestion block to the local checkout file. */
    onApplySuggestion?: (request: ApplySuggestionRequest) => Promise<ApplyLocalSuggestionOutcome>;
    /** Places the thread in an agent's prompt; it sends nothing by itself. */
    onSend?: (thread: PullRequestReviewThread) => void;
    sending?: boolean;
    /** The checkout its `#12` references belong to. */
    repoPath?: string;
  }

  let { thread, showLocation = false, busy = false, draftKey, onReply, onResolve, onApplySuggestion, onSend, sending = false, repoPath = "" }: Props = $props();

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
  const hunk = $derived(showLocation ? hunkTail(thread.diff_hunk) : []);
  const firstComment = $derived(thread.comments[0] ?? null);
  const preview = $derived(firstComment?.body.trim().slice(0, 200).replace(/\s+/g, " ") ?? "");
  const commentCount = $derived(
    `${thread.comments.length}${thread.comments_truncated ? "+" : ""} comment${thread.comments.length === 1 && !thread.comments_truncated ? "" : "s"}`,
  );
  const location = $derived.by(() => {
    const line = thread.line ?? thread.original_line;
    // Shown only; the path's value is what GitHub is asked about.
    const path = visiblePath(thread.path);
    if (line === null) return path;
    return thread.line !== null && thread.start_line !== null && thread.start_line < line
      ? `${path}:${thread.start_line}-${line}`
      : `${path}:${line}`;
  });
  const suggestionEndLine = $derived(thread.line);
  const suggestionStartLine = $derived(
    suggestionEndLine !== null && thread.start_line !== null && thread.start_line <= suggestionEndLine
      ? thread.start_line
      : suggestionEndLine,
  );
  // The hunk keeps the numbers of the commit the comment was written on, while `line`
  // follows later pushes. A thread without that number was never moved.
  const hunkEndLine = $derived(thread.original_line ?? suggestionEndLine);
  const hunkStartLine = $derived(
    hunkEndLine !== null && suggestionEndLine !== null && suggestionStartLine !== null
      ? hunkEndLine - (suggestionEndLine - suggestionStartLine)
      : null,
  );
  const suggestionOriginalLines = $derived(
    extractOriginalLinesFromHunk(thread.diff_hunk, hunkStartLine, hunkEndLine, thread.diff_side),
  );
  const suggestionLinesAbove = $derived(linesAboveInHunk(thread.diff_hunk, hunkStartLine, thread.diff_side));
  const suggestionLineLabel = $derived(
    suggestionStartLine !== null && suggestionEndLine !== null
      ? suggestionStartLine < suggestionEndLine
        ? `lines ${suggestionStartLine}–${suggestionEndLine}`
        : `line ${suggestionEndLine}`
      : "",
  );
  const canApplySuggestion = $derived(
    Boolean(
      onApplySuggestion &&
        !thread.is_outdated &&
        thread.diff_side === "RIGHT" &&
        suggestionStartLine !== null &&
        suggestionEndLine !== null &&
        suggestionOriginalLines !== null,
    ),
  );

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
        {thread.is_resolved ? `Resolved${thread.resolved_by ? ` by ${authorName(thread.resolved_by)}` : ""}` : "Unresolved"}
      </span>
      {#if thread.is_outdated}
        <span class="gp-chip shrink-0" data-tone="neutral">Outdated</span>
      {/if}
      {#if showLocation}
        <span class="truncate font-mono text-textPrimary">{location}</span>
      {/if}
      {#if !expanded && firstComment}
        <span class="min-w-0 flex-1 truncate">{authorName(firstComment.author) || "ghost"}: {preview}</span>
      {/if}
      <span class="shrink-0 font-mono">{commentCount}</span>
    </button>
    {#if onSend}
      <button
        type="button"
        class="gp-btn shrink-0"
        data-size="sm"
        data-variant="ghost"
        disabled={sending || thread.comments.length === 0}
        data-testid="review-thread-send"
        onclick={() => onSend?.(thread)}
      >Send to agent</button>
    {/if}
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
      {#if hunk.length > 0}
        <pre class="overflow-x-auto rounded bg-background/60 py-1 font-mono text-micro text-textPrimary" aria-label="Diff the thread is on">{#each hunk as line, index (index)}<span
              class="block px-2 {line.kind === 'add' ? 'bg-ok/10' : line.kind === 'del' ? 'bg-danger/10' : ''}"
              >{line.text || " "}</span
            >{/each}</pre>
      {/if}
      {#each thread.comments as comment (comment.id)}
        {@const segments = parseSuggestionBlocks(comment.body)}
        {@const hasSuggestion = segments.some((s) => s.kind === "suggestion")}
        <div class="space-y-1 rounded-md bg-background/60 p-2">
          <PullRequestByline author={authorName(comment.author) || "ghost"} at={comment.created_at} url={comment.url} what="comment" />
          {#if hasSuggestion}
            <div class="space-y-2">
              {#each segments as segment, segIdx (segIdx)}
                {#if segment.kind === "markdown"}
                  <PullRequestBody source={segment.text} truncated={false} {repoPath} what="comment" />
                {:else}
                  <SuggestionBlock
                    originalLines={suggestionOriginalLines}
                    replacementLines={segment.lines}
                    lineLabel={suggestionLineLabel}
                    canApply={canApplySuggestion}
                    disabled={busy}
                    onApply={onApplySuggestion && suggestionStartLine !== null && suggestionEndLine !== null
                      ? () =>
                          onApplySuggestion({
                            filePath: thread.path,
                            startLine: suggestionStartLine,
                            endLine: suggestionEndLine,
                            expectedOriginalLines: suggestionOriginalLines,
                            expectedLinesAbove: suggestionLinesAbove,
                            replacementLines: segment.lines,
                          })
                      : undefined}
                  />
                {/if}
              {/each}
              {#if comment.body_truncated}
                <div class="text-meta text-warn">The comment is longer than shown here; open it on GitHub for the rest.</div>
              {/if}
            </div>
          {:else}
            <PullRequestBody source={comment.body} truncated={comment.body_truncated} {repoPath} what="comment" />
          {/if}
        </div>
      {/each}
      {#if thread.comments_truncated}
        <div class="flex flex-wrap items-center gap-1.5 text-warn" data-testid="review-thread-truncated">
          <span>Only the first {thread.comments.length} comments are shown.</span>
          {#if firstComment && webAddress(firstComment.url)}
            <button type="button" class="gp-btn" data-size="sm" data-variant="ghost" onclick={() => void openWebAddress(firstComment.url)}>Read the rest on GitHub</button>
          {/if}
        </div>
      {:else if thread.comments.length === 0}
        <div class="text-warn">The comments in this thread couldn't be read.</div>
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
