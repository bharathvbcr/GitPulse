<script lang="ts">
  import { ChevronRight, MessageSquare } from "@lucide/svelte";
  import { formatRelativeTime } from "../../format";
  import type { PullRequestCommentThread } from "../../github/types";
  import Skeleton from "../Skeleton.svelte";

  interface Props {
    threads: readonly PullRequestCommentThread[];
    loading?: boolean;
    error?: string | null;
    selectedThreadId?: number | null;
    posting?: boolean;
    onSelectThread: (rootId: number) => void;
    onJumpToLine: (thread: PullRequestCommentThread) => void;
    onReply: (rootId: number, body: string) => Promise<boolean> | boolean;
    onRetry?: () => void;
  }

  let {
    threads,
    loading = false,
    error = null,
    selectedThreadId = null,
    posting = false,
    onSelectThread,
    onJumpToLine,
    onReply,
    onRetry,
  }: Props = $props();

  let replyDrafts = $state<Record<number, string>>({});
  let drawerListEl = $state<HTMLDivElement | null>(null);

  function formatIsoRelative(iso: string): string {
    if (!iso) return "";
    const ms = Date.parse(iso);
    if (!Number.isFinite(ms)) return "";
    return formatRelativeTime(Math.floor(ms / 1000));
  }

  function threadLocation(thread: PullRequestCommentThread): string {
    return thread.line != null ? `${thread.path}:${thread.line}` : thread.path;
  }

  function setReplyDraft(rootId: number, value: string) {
    replyDrafts = { ...replyDrafts, [rootId]: value };
  }

  async function submitReply(rootId: number) {
    const body = (replyDrafts[rootId] ?? "").trim();
    if (!body || posting) return;
    const ok = await onReply(rootId, body);
    if (ok) {
      const next = { ...replyDrafts };
      delete next[rootId];
      replyDrafts = next;
    }
  }

  $effect(() => {
    if (selectedThreadId == null || !drawerListEl) return;
    const card = drawerListEl.querySelector<HTMLElement>(`[data-thread-id="${selectedThreadId}"]`);
    card?.scrollIntoView({ block: "nearest", behavior: "smooth" });
  });
</script>

<aside
  class="w-full lg:w-[340px] xl:w-[380px] shrink-0 rounded-lg border border-edge bg-surface flex flex-col overflow-hidden"
  data-testid="pr-threads-drawer"
  aria-label="Pull request review threads"
>
  <div class="flex items-center justify-between px-3 h-9 bg-background/60 shrink-0">
    <span class="font-semibold text-xs text-textPrimary flex items-center gap-1.5">
      <MessageSquare size={13} class="text-accent" />
      <span>Threads</span>
    </span>
    <span class="text-micro text-textMuted font-mono" data-testid="pr-threads-count">
      {threads.length} {threads.length === 1 ? "thread" : "threads"}
    </span>
  </div>

  <div bind:this={drawerListEl} class="flex-1 overflow-y-auto p-2.5 space-y-2 max-h-[640px]">
    {#if loading && threads.length === 0}
      <Skeleton variant="text" count={3} />
    {:else if error}
      <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
        <span class="min-w-0 flex-1">{error}</span>
        {#if onRetry}
          <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={onRetry}>Try again</button>
        {/if}
      </div>
    {:else if threads.length === 0}
      <div class="py-6 px-3 text-center text-micro text-textMuted" data-testid="pr-threads-empty">
        No inline GitHub comments on this pull request yet.
      </div>
    {:else}
      {#each threads as thread (thread.root_id)}
        {@const isSelected = selectedThreadId === thread.root_id || (selectedThreadId == null && threads[0]?.root_id === thread.root_id)}
        {@const root = thread.comments[0]}
        {@const replies = thread.comments.slice(1)}
        {#if isSelected}
          <div
            data-thread-id={thread.root_id}
            data-testid="pr-thread-card-expanded"
            class="rounded-lg border border-accent/65 bg-background overflow-hidden"
          >
            <div class="flex items-center justify-between gap-2 px-2.5 py-1.5 bg-surface/80">
              <span class="font-mono text-micro text-textPrimary truncate" title={threadLocation(thread)}>
                {threadLocation(thread)}
              </span>
              {#if thread.line != null}
                <button
                  type="button"
                  class="text-micro font-medium text-accent hover:underline shrink-0"
                  data-testid="pr-thread-jump-btn"
                  onclick={() => onJumpToLine(thread)}
                >
                  Jump to line
                </button>
              {/if}
            </div>

            <div class="p-2.5 space-y-2.5">
              {#if root}
                <div class="space-y-1">
                  <div class="flex items-center justify-between gap-2">
                    <span class="font-medium text-xs text-textPrimary truncate">{root.author || "unknown"}</span>
                    <span class="text-micro text-textMuted shrink-0">{formatIsoRelative(root.created_at)}</span>
                  </div>
                  <p class="text-xs text-textPrimary/85 leading-relaxed whitespace-pre-wrap break-words">{root.body}</p>
                </div>
              {/if}

              {#each replies as reply (reply.id)}
                <div class="space-y-1 ml-2 px-2.5 py-1.5 rounded-md bg-surface/70">
                  <div class="flex items-center justify-between gap-2">
                    <span class="font-medium text-xs text-textPrimary truncate">{reply.author || "unknown"}</span>
                    <span class="text-micro text-textMuted shrink-0">{formatIsoRelative(reply.created_at)}</span>
                  </div>
                  <p class="text-xs text-textPrimary/85 leading-relaxed whitespace-pre-wrap break-words">{reply.body}</p>
                </div>
              {/each}

              <div class="space-y-1.5 pt-2">
                <textarea
                  class="gp-field-multi w-full min-h-10 text-xs font-sans"
                  placeholder="Reply to thread…"
                  aria-label={`Reply to thread at ${threadLocation(thread)}`}
                  data-testid="pr-thread-reply-input"
                  value={replyDrafts[thread.root_id] ?? ""}
                  disabled={posting}
                  oninput={(e) => setReplyDraft(thread.root_id, (e.currentTarget as HTMLTextAreaElement).value)}
                  onkeydown={(e) => {
                    if ((e.metaKey || e.ctrlKey) && e.key === "Enter") {
                      e.preventDefault();
                      void submitReply(thread.root_id);
                    }
                  }}
                ></textarea>
                <div class="flex justify-end">
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    data-testid="pr-thread-reply-submit"
                    disabled={posting || !(replyDrafts[thread.root_id] ?? "").trim()}
                    onclick={() => void submitReply(thread.root_id)}
                  >
                    Post reply
                  </button>
                </div>
              </div>
            </div>
          </div>
        {:else}
          <button
            type="button"
            data-thread-id={thread.root_id}
            data-testid="pr-thread-card-collapsed"
            class="w-full text-left rounded-lg border border-edge bg-background hover:bg-surface/80 px-2.5 py-2 flex items-center justify-between gap-2 transition-colors"
            onclick={() => onSelectThread(thread.root_id)}
          >
            <div class="flex flex-col gap-0.5 min-w-0">
              <span class="font-mono text-micro text-textPrimary truncate">{threadLocation(thread)}</span>
              <span class="text-micro text-textMuted truncate">
                {root?.author || "unknown"}{#if root?.created_at} · {formatIsoRelative(root.created_at)}{/if} · {thread.comments.length} {thread.comments.length === 1 ? "comment" : "comments"}
              </span>
            </div>
            <ChevronRight size={14} class="text-textMuted shrink-0" />
          </button>
        {/if}
      {/each}
    {/if}
  </div>
</aside>
