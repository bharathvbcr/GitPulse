<script lang="ts">
  import {
    CheckCircle2,
    ChevronDown,
    ChevronRight,
    Clock,
    ExternalLink,
    FileCode2,
    GitCommitHorizontal,
    MessageSquare,
    Send,
    XCircle,
  } from "@lucide/svelte";
  import {
    diffHunkPreview,
    filterTimelineEvents,
    type TimelineFilter,
  } from "../../github/prTimeline";
  import type { PrReviewThread, PullRequestTimeline } from "../../github/types";

  interface Props {
    timeline: PullRequestTimeline;
    open: boolean;
    busy?: boolean;
    busyThreadIds?: ReadonlySet<string>;
    onJumpToFile: (thread: PrReviewThread) => void;
    onReplyThread: (threadId: string, body: string) => void | Promise<void>;
    onToggleResolveThread: (threadId: string, resolved: boolean) => void | Promise<void>;
    onPostComment: (body: string) => void | Promise<void>;
    onSendThreadToAgent: (thread: PrReviewThread) => void | Promise<void>;
  }

  let {
    timeline,
    open,
    busy = false,
    busyThreadIds = new Set<string>(),
    onJumpToFile,
    onReplyThread,
    onToggleResolveThread,
    onPostComment,
    onSendThreadToAgent,
  }: Props = $props();

  let filter = $state<TimelineFilter>("all");
  let expandedOverrides = $state<Record<string, boolean>>({});
  let replyDrafts = $state<Record<string, string>>({});
  let openReplyComposer = $state<Record<string, boolean>>({});
  let commentDraft = $state("");

  const threadById = $derived(new Map(timeline.review_threads.map((t) => [t.id, t])));
  const filteredEvents = $derived(filterTimelineEvents(timeline, filter));

  function isThreadExpanded(thread: PrReviewThread): boolean {
    if (thread.id in expandedOverrides) return expandedOverrides[thread.id];
    // Resolved threads start collapsed; unresolved threads start expanded.
    return !thread.is_resolved;
  }

  function toggleThreadExpanded(thread: PrReviewThread) {
    expandedOverrides = {
      ...expandedOverrides,
      [thread.id]: !isThreadExpanded(thread),
    };
  }

  function formatTimestamp(iso: string): string {
    if (!iso) return "";
    const parsed = Date.parse(iso);
    if (Number.isNaN(parsed)) return iso;
    return new Date(parsed).toLocaleString(undefined, {
      month: "short",
      day: "numeric",
      hour: "2-digit",
      minute: "2-digit",
    });
  }

  function checkTone(outcome: string | null): string {
    switch (outcome) {
      case "passed":
        return "ok";
      case "failed":
        return "danger";
      case "in_flight":
        return "warn";
      default:
        return "neutral";
    }
  }

  function reviewTone(state: string | null): string {
    switch (state?.toUpperCase()) {
      case "APPROVED":
        return "ok";
      case "CHANGES_REQUESTED":
        return "danger";
      default:
        return "neutral";
    }
  }

  async function submitReply(threadId: string) {
    const body = (replyDrafts[threadId] ?? "").trim();
    if (!body) return;
    await onReplyThread(threadId, body);
    replyDrafts = { ...replyDrafts, [threadId]: "" };
    openReplyComposer = { ...openReplyComposer, [threadId]: false };
  }

  async function submitTopLevelComment() {
    const body = commentDraft.trim();
    if (!body) return;
    await onPostComment(body);
    commentDraft = "";
  }
</script>

<div class="space-y-2.5" data-testid="pr-conversation-timeline">
  <div class="flex flex-wrap items-center justify-between gap-2">
    <div class="gp-segmented inline-flex p-0.5!" role="group" aria-label="Filter timeline activity">
      <button
        type="button"
        class="gp-seg-btn px-2! text-micro"
        data-active={filter === "all" ? "true" : "false"}
        data-testid="pr-timeline-filter-all"
        onclick={() => (filter = "all")}
      >
        All ({timeline.events.length})
      </button>
      <button
        type="button"
        class="gp-seg-btn px-2! text-micro"
        data-active={filter === "unresolved" ? "true" : "false"}
        data-testid="pr-timeline-filter-unresolved"
        onclick={() => (filter = "unresolved")}
      >
        Unresolved ({timeline.unresolved_thread_count})
      </button>
      <button
        type="button"
        class="gp-seg-btn px-2! text-micro"
        data-active={filter === "resolved" ? "true" : "false"}
        data-testid="pr-timeline-filter-resolved"
        onclick={() => (filter = "resolved")}
      >
        Resolved ({timeline.resolved_thread_count})
      </button>
      <button
        type="button"
        class="gp-seg-btn px-2! text-micro"
        data-active={filter === "checks" ? "true" : "false"}
        data-testid="pr-timeline-filter-checks"
        onclick={() => (filter = "checks")}
      >
        Checks ({timeline.checks.length})
      </button>
    </div>
  </div>

  {#if timeline.truncated && timeline.truncation_notice}
    <div class="gp-notice text-micro" data-tone="warn" role="status" data-testid="pr-timeline-truncation-notice">
      <span>{timeline.truncation_notice}</span>
    </div>
  {/if}

  {#if filteredEvents.length === 0}
    <div class="rounded-lg border border-border px-3 py-3 text-meta text-textMuted" data-testid="pr-timeline-empty">
      {#if filter === "unresolved"}
        No unresolved review threads.
      {:else if filter === "resolved"}
        No resolved review threads.
      {:else if filter === "checks"}
        No CI check verdicts recorded on the head commit.
      {:else}
        No conversation activity yet.
      {/if}
    </div>
  {:else}
    <div class="space-y-2">
      {#each filteredEvents as event (event.id)}
        {#if event.kind === "commit"}
          <div class="flex items-center justify-between gap-2 rounded-lg border border-border/65 bg-surface/50 px-2.5 py-1.5 text-micro" data-testid="pr-timeline-commit">
            <span class="flex items-center gap-1.5 min-w-0">
              <GitCommitHorizontal size={13} class="shrink-0 text-textMuted" />
              {#if event.oid}
                <span class="font-mono text-accent shrink-0">{event.oid}</span>
              {/if}
              <span class="truncate text-textPrimary">{event.title}</span>
            </span>
            <span class="shrink-0 font-mono text-textMuted">
              {event.author}{#if event.created_at} · {formatTimestamp(event.created_at)}{/if}
            </span>
          </div>
        {:else if event.kind === "check"}
          <div class="flex items-center justify-between gap-2 rounded-lg border border-border/65 bg-surface/50 px-2.5 py-1.5 text-micro" data-testid="pr-timeline-check">
            <span class="flex items-center gap-1.5 min-w-0">
              {#if event.state === "passed"}
                <CheckCircle2 size={13} class="shrink-0 text-ok" />
              {:else if event.state === "failed"}
                <XCircle size={13} class="shrink-0 text-danger" />
              {:else}
                <Clock size={13} class="shrink-0 text-warn" />
              {/if}
              <span class="truncate text-textPrimary font-mono">{event.title}</span>
            </span>
            <span class="flex items-center gap-1.5 shrink-0">
              <span class="gp-chip" data-tone={checkTone(event.state)}>{event.state ?? "neutral"}</span>
              {#if event.url}
                <a
                  href={event.url}
                  target="_blank"
                  rel="noreferrer"
                  class="gp-icon-btn text-textMuted hover:text-textPrimary"
                  aria-label={`Open ${event.title} details`}
                >
                  <ExternalLink size={11} />
                </a>
              {/if}
            </span>
          </div>
        {:else if event.kind === "comment" || event.kind === "review"}
          <div class="rounded-lg border border-border bg-surface/60 p-2.5 space-y-1.5" data-testid={`pr-timeline-${event.kind}`}>
            <div class="flex flex-wrap items-center justify-between gap-2 text-micro">
              <span class="flex items-center gap-1.5 font-mono text-textPrimary">
                <MessageSquare size={12} class="shrink-0 text-textMuted" />
                <span>{event.author || "unknown"}</span>
                {#if event.kind === "review"}
                  <span class="gp-chip" data-tone={reviewTone(event.state)}>{event.title}</span>
                {:else}
                  <span class="text-textMuted">commented</span>
                {/if}
              </span>
              {#if event.created_at}
                <span class="font-mono text-textMuted">{formatTimestamp(event.created_at)}</span>
              {/if}
            </div>
            {#if event.body.trim()}
              <div class="whitespace-pre-wrap break-words text-meta text-textPrimary/90 font-sans leading-relaxed">
                {event.body}
              </div>
            {/if}
          </div>
        {:else if event.kind === "review_thread" && event.thread_id}
          {@const thread = threadById.get(event.thread_id)}
          {#if thread}
            {@const expanded = isThreadExpanded(thread)}
            {@const threadBusy = busy || busyThreadIds.has(thread.id)}
            {@const previewLines = diffHunkPreview(thread.diff_hunk, 3)}
            {@const anchorLine = thread.line ?? thread.original_line}
            <div
              class="rounded-lg border {thread.is_resolved ? 'border-border/65 bg-surface/40' : 'border-warn/35 bg-surface/80'} overflow-hidden"
              data-testid="pr-timeline-thread"
              data-thread-id={thread.id}
              data-resolved={thread.is_resolved ? "true" : "false"}
            >
              <button
                type="button"
                class="w-full flex items-center justify-between gap-2 px-2.5 py-1.5 text-left hover:bg-background/60 transition-colors"
                aria-expanded={expanded}
                onclick={() => toggleThreadExpanded(thread)}
              >
                <span class="flex items-center gap-1.5 min-w-0 font-mono text-micro text-textPrimary">
                  {#if expanded}
                    <ChevronDown size={13} class="shrink-0 text-textMuted" />
                  {:else}
                    <ChevronRight size={13} class="shrink-0 text-textMuted" />
                  {/if}
                  <FileCode2 size={12} class="shrink-0 text-accent" />
                  <span class="truncate">{thread.path}{anchorLine ? `:${anchorLine}` : ""}</span>
                </span>
                <span class="flex items-center gap-1.5 shrink-0 text-micro">
                  <span class="font-mono text-textMuted">
                    {thread.comments.length} {thread.comments.length === 1 ? "reply" : "replies"}
                  </span>
                  {#if thread.is_outdated}
                    <span class="gp-chip" data-tone="neutral">Outdated</span>
                  {/if}
                  <span class="gp-chip" data-tone={thread.is_resolved ? "ok" : "warn"}>
                    {thread.is_resolved ? "Resolved" : "Unresolved"}
                  </span>
                </span>
              </button>

              {#if expanded}
                <div class="px-2.5 pb-2.5 space-y-2">
                  {#if previewLines.length > 0}
                    <pre class="overflow-x-auto rounded border border-border/65 bg-background/80 px-2 py-1.5 font-mono text-micro leading-relaxed text-textMuted">{previewLines.join("\n")}</pre>
                  {/if}

                  <div class="space-y-1.5">
                    {#each thread.comments as comment (comment.id)}
                      <div class="rounded border border-border/65 bg-background/60 px-2.5 py-1.5 space-y-1">
                        <div class="flex items-center justify-between gap-2 text-micro font-mono text-textMuted">
                          <span class="text-textPrimary">{comment.author || "unknown"}</span>
                          {#if comment.created_at}
                            <span>{formatTimestamp(comment.created_at)}</span>
                          {/if}
                        </div>
                        <div class="whitespace-pre-wrap break-words text-meta text-textPrimary/90 font-sans leading-relaxed">
                          {comment.body}
                        </div>
                      </div>
                    {/each}
                    {#if thread.comments_truncated}
                      <div class="text-micro text-warn">
                        Additional replies in this thread were omitted; open on GitHub to view all.
                      </div>
                    {/if}
                  </div>

                  <div class="flex flex-wrap items-center gap-1.5 pt-0.5">
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-testid="pr-thread-view-in-files"
                      onclick={() => onJumpToFile(thread)}
                    >
                      View in Files
                    </button>
                    {#if open}
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        disabled={threadBusy}
                        data-testid="pr-thread-resolve-btn"
                        onclick={() => void onToggleResolveThread(thread.id, !thread.is_resolved)}
                      >
                        {thread.is_resolved ? "Unresolve…" : "Resolve…"}
                      </button>
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        disabled={threadBusy}
                        onclick={() =>
                          (openReplyComposer = {
                            ...openReplyComposer,
                            [thread.id]: !openReplyComposer[thread.id],
                          })}
                      >
                        Reply
                      </button>
                    {/if}
                    <button
                      type="button"
                      class="gp-btn ml-auto"
                      data-size="sm"
                      data-testid="pr-send-thread-to-agent"
                      onclick={() => void onSendThreadToAgent(thread)}
                    >
                      <Send size={11} />
                      <span>Send thread to agent</span>
                    </button>
                  </div>

                  {#if open && openReplyComposer[thread.id]}
                    <div class="space-y-1.5 pt-1" data-testid="pr-thread-reply-composer">
                      <textarea
                        class="gp-field-multi w-full min-h-12 font-sans text-xs"
                        placeholder="Write a reply to this thread…"
                        aria-label={`Reply to thread on ${thread.path}`}
                        value={replyDrafts[thread.id] ?? ""}
                        disabled={threadBusy}
                        oninput={(e) =>
                          (replyDrafts = {
                            ...replyDrafts,
                            [thread.id]: e.currentTarget.value,
                          })}
                      ></textarea>
                      <div class="flex items-center justify-end gap-1.5">
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          data-variant="ghost"
                          onclick={() =>
                            (openReplyComposer = {
                              ...openReplyComposer,
                              [thread.id]: false,
                            })}
                        >
                          Cancel
                        </button>
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          data-variant="primary"
                          disabled={threadBusy || !(replyDrafts[thread.id] ?? "").trim()}
                          onclick={() => void submitReply(thread.id)}
                        >
                          Post reply…
                        </button>
                      </div>
                    </div>
                  {/if}
                </div>
              {/if}
            </div>
          {/if}
        {/if}
      {/each}
    </div>
  {/if}

  {#if open}
    <div class="space-y-1.5 pt-1" data-testid="pr-timeline-comment-composer">
      <textarea
        class="gp-field-multi w-full min-h-14 font-sans text-xs"
        placeholder="Add a conversation comment…"
        aria-label={`Conversation comment for #${timeline.number}`}
        bind:value={commentDraft}
        disabled={busy}
      ></textarea>
      <div class="flex justify-end">
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-variant="primary"
          disabled={busy || !commentDraft.trim()}
          data-testid="pr-timeline-post-comment"
          onclick={() => void submitTopLevelComment()}
        >
          Comment…
        </button>
      </div>
    </div>
  {/if}
</div>
