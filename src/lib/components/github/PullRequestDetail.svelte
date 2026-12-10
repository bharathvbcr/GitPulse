<script lang="ts">
  import Checkbox from "../Checkbox.svelte";
  /**
   * One pull request, read with `gh pr view`, and the things a reader does
   * to it from here: open it in a new worktree, check it out in place,
   * approve, comment / request changes, merge.
   *
   * Published actions go through `confirmAndRunPrAction`, which names what
   * will be published before sending it. A merge is pinned to the head commit
   * this view loaded (`--match-head-commit`), so a push made after the reader
   * looked makes gh refuse instead of merging what was never shown.
   */
  import { invoke } from "../../ipc/invoke";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import Skeleton from "../Skeleton.svelte";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { verdictLabel } from "../../stores/harnessStore";
  import {
    checkoutPullRequestInPlace,
    confirmAndRunPrAction,
    describePrWorktree,
    openPullRequestWorktree,
    withVerdict,
  } from "../../github/prActions";
  import type {
    PrInlineComment,
    PrMergeMethod,
    PrReviewThread,
    PrReviewVerdict,
    PullRequestComments,
    PullRequestDetail,
    PullRequestDiff,
  } from "../../github/types";
  import { openExternal } from "../../desktop/openExternal";
  import { shortHash } from "../../format";
  import UnifiedPatchView from "../UnifiedPatchView.svelte";
  import {
    dispatchReviewCommentsToAgent,
    reviewCommentsStore,
    type AddReviewCommentInput,
  } from "../../diff/reviewComments";
  import { sendToAgentFromPage } from "../../terminal/sendFromPage";
  import { composeMaviThread } from "../../mavi/navigate";
  import { toastStore } from "../../stores/toastStore";
  import { crossfade } from "svelte/transition";
  import { isMacOS } from "../../platform";
  import { liquidSelection } from "../../ui/transitions";

  const macos = isMacOS();
  const [sendSelection, receiveSelection] = crossfade(liquidSelection());

  let {
    repoPath,
    number,
    slug,
    locked = false,
    onChanged,
    onCheckedOut,
    onWorktreeOpened,
    onBusyChange,
  }: {
    repoPath: string;
    number: number;
    slug: string;
    /** A list-row checkout or worktree open is already in flight. */
    locked?: boolean;
    /**
     * Called after an action succeeded, so the list can reload, with what the
     * action reported. The confirmation is the caller's to show: a merged pull
     * request leaves the list and takes this row with it, so a notice kept here
     * would vanish with the very thing it confirms.
     */
    onChanged: (message: string) => void;
    /** In-place checkout succeeded. The parent refreshes the open checkout. */
    onCheckedOut: (message: string) => void;
    /** A worktree was opened. The parent refreshes what lists worktrees; `onChanged` is used when absent. */
    onWorktreeOpened?: (message: string) => void;
    /** Tells the parent whether this row is mid-action, so the list rows lock too. */
    onBusyChange?: (busy: boolean) => void;
  } = $props();

  let detail = $state<PullRequestDetail | null>(null);
  let loadError = $state<string | null>(null);
  let comments = $state<PullRequestComments | null>(null);
  let commentsLoading = $state(false);
  let commentsError = $state<string | null>(null);
  let commentsExpanded = $state(true);
  let commentsGuard: AsyncGuard | null = null;
  let replyingToId = $state<number | null>(null);
  let replyBody = $state("");
  let includeInlineComments = $state(true);
  let actionError = $state<string | null>(null);
  let busy = $state(false);
  let reviewBody = $state("");
  let mergeMethod = $state<PrMergeMethod>("squash");
  let deleteBranch = $state(false);
  let inflight: AsyncGuard | null = null;

  /** "Couldn't <verb> <object>. <Reason>" for an error line. */
  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  $effect(() => {
    onBusyChange?.(busy);
    return () => onBusyChange?.(false);
  });

  async function load() {
    inflight?.cancel();
    const guard = createAsyncGuard();
    inflight = guard;
    loadError = null;
    try {
      const next = await invoke<PullRequestDetail>("cmd_github_pr_view", { repoPath, number });
      if (guard.isLive()) detail = next;
    } catch (error) {
      if (guard.isLive()) loadError = failure("load", `#${number}`, error);
    }
  }

  async function loadComments() {
    commentsGuard?.cancel();
    const guard = createAsyncGuard();
    commentsGuard = guard;
    commentsLoading = true;
    commentsError = null;
    try {
      const next = await invoke<PullRequestComments>("cmd_github_pr_comments", { repoPath, number });
      if (guard.isLive()) comments = next;
    } catch (error) {
      if (guard.isLive()) commentsError = failure("load", `#${number} review comments`, error);
    } finally {
      if (guard.isLive()) commentsLoading = false;
    }
  }

  $effect(() => {
    void `${repoPath}:${number}`;
    comments = null;
    commentsError = null;
    replyingToId = null;
    replyBody = "";
    void load();
    void loadComments();
    return () => {
      inflight?.cancel();
      commentsGuard?.cancel();
    };
  });

  const open = $derived(detail?.state === "OPEN");

  function formatThreadAnchor(thread: PrReviewThread): string {
    const path = thread.path || "General";
    if (thread.line === null) return path;
    if (thread.start_line !== null && thread.start_line < thread.line) {
      return `${path}:${thread.start_line}-${thread.line}`;
    }
    return `${path}:${thread.line}`;
  }

  async function run(action: Parameters<typeof confirmAndRunPrAction>[1], done: string) {
    if (busy) return;
    busy = true;
    actionError = null;
    try {
      const result = await confirmAndRunPrAction(repoPath, action, slug, { pr: detail });
      if (!result) return;
      if (action.kind === "review") {
        reviewBody = "";
        if (action.comments && action.comments.length > 0) {
          reviewCommentsStore.clearScope(reviewScopeKey);
        }
      } else if (action.kind === "reply_to_review_comment") {
        replyingToId = null;
        replyBody = "";
      }
      onChanged(`${result.output || done}${result.policy ? ` — ${verdictLabel(result.policy)}` : ""}`);
      // The list reload may drop this pull request and unmount the row; the
      // effect's teardown then cancels this read, so it is not wasted work.
      await Promise.all([load(), loadComments()]);
    } catch (error) {
      actionError =
        action.kind === "merge"
          ? failure("merge", `#${number}`, error)
          : action.kind === "reply_to_review_comment"
            ? failure("post", "the reply", error)
            : failure("submit", "the review", error);
    } finally {
      busy = false;
    }
  }

  async function checkoutInPlace() {
    if (busy || locked) return;
    busy = true;
    actionError = null;
    try {
      const result = await checkoutPullRequestInPlace(repoPath, number);
      onCheckedOut(withVerdict(result.output || `Checked out pull request #${number} in place.`, result.policy));
    } catch (error) {
      actionError = failure("check out", `#${number}`, error);
    } finally {
      busy = false;
    }
  }

  async function openInWorktree() {
    if (busy || locked) return;
    busy = true;
    actionError = null;
    try {
      const result = await openPullRequestWorktree(repoPath, number);
      (onWorktreeOpened ?? onChanged)(withVerdict(describePrWorktree(result.output), result.policy));
    } catch (error) {
      actionError = failure("open", `#${number} in a worktree`, error);
    } finally {
      busy = false;
    }
  }

  function review(verdict: PrReviewVerdict) {
    const inlineComments: PrInlineComment[] =
      includeInlineComments && prComments.length > 0
        ? prComments.map((comment) => ({
            path: comment.filePath,
            line: comment.endLine,
            ...(comment.endLine > comment.startLine ? { start_line: comment.startLine } : {}),
            side: comment.side === "old" ? "LEFT" : "RIGHT",
            body: comment.note,
          }))
        : [];
    const action =
      inlineComments.length > 0
        ? {
            kind: "review" as const,
            number,
            verdict,
            body: reviewBody,
            head_oid: detail?.head_oid ?? null,
            comments: inlineComments,
          }
        : { kind: "review" as const, number, verdict, body: reviewBody };
    void run(action, "Review submitted.");
  }

  function postReply(commentId: number) {
    if (!replyBody.trim()) return;
    void run(
      { kind: "reply_to_review_comment", number, comment_id: commentId, body: replyBody },
      "Reply posted.",
    );
  }

  function merge() {
    if (!detail) return;
    void run(
      { kind: "merge", number, method: mergeMethod, delete_branch: deleteBranch, head_oid: detail.head_oid },
      `Merged #${number}.`,
    );
  }
  let activeTab = $state<"overview" | "files">("overview");
  let diff = $state<PullRequestDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);
  let diffGuard: AsyncGuard | null = null;
  let loadedDiffKey = "";
  let sendingComments = $state(false);

  const reviewScopeKey = $derived(`pr:${repoPath}:${number}:${detail?.head_oid ?? ""}`);
  const prComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);
  const canSubmitReviewWithBodyOrInline = $derived(
    reviewBody.trim().length > 0 || (includeInlineComments && prComments.length > 0),
  );

  function addPrComment(input: Omit<AddReviewCommentInput, "scopeKey">) {
    reviewCommentsStore.add({ ...input, scopeKey: reviewScopeKey });
  }

  function removePrComment(id: string) {
    reviewCommentsStore.remove(reviewScopeKey, id);
  }

  async function sendPrCommentsToAgent(target: "terminal" | "mavi") {
    if (prComments.length === 0 || sendingComments) return;
    sendingComments = true;
    try {
      const res = await dispatchReviewCommentsToAgent(
        prComments,
        { target, checkout: repoPath, prNumber: number },
        {
          sendToTerminal: (text, checkout) => sendToAgentFromPage(text, checkout),
          sendToMavi: (text) => composeMaviThread(text),
        },
      );
      if (res.sent) {
        toastStore.success(
          target === "mavi"
            ? `Opened Mavi composer with ${prComments.length} review comment${prComments.length === 1 ? "" : "s"}.`
            : `Sent ${prComments.length} review comment${prComments.length === 1 ? "" : "s"} to agent.`,
        );
      }
    } finally {
      sendingComments = false;
    }
  }

  async function loadDiff(force = false) {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (!force && loadedDiffKey === key && diff !== null) return;
    diffGuard?.cancel();
    const guard = createAsyncGuard();
    diffGuard = guard;
    diffLoading = true;
    diffError = null;
    try {
      const next = await invoke<PullRequestDiff>("cmd_github_pr_diff", { repoPath, number });
      if (guard.isLive()) {
        diff = next;
        loadedDiffKey = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
      }
    } catch (error) {
      if (guard.isLive()) diffError = failure("load", `#${number} files`, error);
    } finally {
      if (guard.isLive()) diffLoading = false;
    }
  }

  function selectTab(tab: "overview" | "files") {
    activeTab = tab;
    if (tab === "files") void loadDiff();
  }

  $effect(() => {
    void `${repoPath}:${number}`;
    diffGuard?.cancel();
    activeTab = "overview";
    diff = null;
    diffLoading = false;
    diffError = null;
    loadedDiffKey = "";
    return () => {
      diffGuard?.cancel();
    };
  });

  $effect(() => {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (activeTab === "files" && detail && loadedDiffKey !== "" && loadedDiffKey !== key && !diffLoading && !diffError) {
      void loadDiff();
    }
  });
</script>

<div data-pr-detail={number} class="mt-2 p-3 rounded-xl border border-edge bg-background/60 text-xs space-y-3">
  {#if loadError}
    <div class="gp-notice" data-tone="danger" role="alert">
      <span class="min-w-0 flex-1">{loadError}</span>
      <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void load()}>Try again</button>
    </div>
  {:else if !detail}
    <Skeleton variant="text" count={2} />
  {:else}
    <div class="flex flex-wrap gap-x-3 gap-y-1 text-meta text-textMuted font-mono">
      <span>by {detail.author || "unknown"}</span>
      <span>{detail.head_ref} → {detail.base_ref} @ {shortHash(detail.head_oid)}</span>
      <span><span class="text-ok">+{detail.additions}</span> <span class="text-danger">−{detail.deletions}</span> in {detail.changed_files} files</span>
      <span>CI {detail.ci_status}</span>
      <span>{detail.mergeable.toLowerCase()} · {detail.merge_state.toLowerCase()}</span>
      {#if detail.review_decision}<span>{detail.review_decision.toLowerCase().replace("_", " ")}</span>{/if}
      {#if !open}<span class="gp-chip" data-tone="neutral">{detail.state.toLowerCase()}</span>{/if}
    </div>
    <div class="gp-segmented my-2 inline-flex p-0.5!" class:gp-liquid-tabs={macos} role="tablist" aria-label="Pull request view">
      <button
        type="button"
        role="tab"
        class="gp-seg-btn px-2! text-micro"
        aria-selected={activeTab === "overview"}
        data-active={activeTab === "overview" ? "true" : "false"}
        onclick={() => selectTab("overview")}
      >
        {#if macos && activeTab === "overview"}
          <span
            class="gp-liquid-selection gp-gpu"
            aria-hidden="true"
            in:receiveSelection={{ key: "pr-detail-view" }}
            out:sendSelection={{ key: "pr-detail-view" }}
          ></span>
        {/if}
        <span>Overview</span>
      </button>
      <button
        type="button"
        role="tab"
        class="gp-seg-btn px-2! text-micro"
        aria-selected={activeTab === "files"}
        data-active={activeTab === "files" ? "true" : "false"}
        onclick={() => selectTab("files")}
      >
        {#if macos && activeTab === "files"}
          <span
            class="gp-liquid-selection gp-gpu"
            aria-hidden="true"
            in:receiveSelection={{ key: "pr-detail-view" }}
            out:sendSelection={{ key: "pr-detail-view" }}
          ></span>
        {/if}
        <span>Files ({detail.changed_files})</span>
      </button>
    </div>
    {#if activeTab === "files"}
      {#if diffLoading && !diff}
        <Skeleton variant="text" count={4} />
      {:else if diffError}
        <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
          <span>{diffError}</span>
          <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadDiff(true)}>Try again</button>
        </div>
      {:else if diff}
        {#if prComments.length > 0}
          <div class="flex flex-wrap items-center gap-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-1.5 text-micro" data-testid="pr-review-comments-bar">
            <span class="gp-chip" data-tone="accent" data-testid="pr-review-comments-count">
              {prComments.length} comment{prComments.length === 1 ? "" : "s"} anchored
            </span>
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              disabled={sendingComments}
              data-testid="pr-send-review-comments"
              onclick={() => void sendPrCommentsToAgent("terminal")}
            >
              Send {prComments.length} review comment{prComments.length === 1 ? "" : "s"} to agent
            </button>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={sendingComments}
              data-testid="pr-send-review-comments-mavi"
              onclick={() => void sendPrCommentsToAgent("mavi")}
            >
              Send to Mavi
            </button>
            <button
              type="button"
              class="gp-btn ml-auto"
              data-variant="ghost"
              data-size="sm"
              onclick={() => reviewCommentsStore.clearScope(reviewScopeKey)}
            >
              Clear
            </button>
          </div>
        {/if}
        <UnifiedPatchView
          patch={diff.patch}
          truncated={diff.truncated}
          totalBytes={diff.total_bytes}
          emptyMessage="No textual file changes in this pull request."
          comments={prComments}
          onAddComment={addPrComment}
          onRemoveComment={removePrComment}
        />
      {/if}
    {:else}
      {#if detail.body.trim()}
      <div class="max-h-48 overflow-auto whitespace-pre-wrap text-textPrimary/90 font-sans leading-relaxed">{detail.body}</div>
      {#if detail.body_truncated}
        <div class="text-meta text-warn">The description is longer than shown here; open it on GitHub for the rest.</div>
      {/if}
    {:else}
      <div class="text-textMuted italic">No description.</div>
    {/if}

    <div class="rounded-lg border border-edge bg-background/40 p-2.5 space-y-2" data-testid="pr-review-threads-card">
      <div class="flex items-center justify-between gap-2">
        <button
          type="button"
          class="flex items-center gap-1.5 text-left font-medium text-textPrimary"
          aria-expanded={commentsExpanded}
          data-testid="pr-review-threads-toggle"
          onclick={() => (commentsExpanded = !commentsExpanded)}
        >
          <span class="text-micro text-textMuted font-mono">{commentsExpanded ? "▾" : "▸"}</span>
          <span>Review comments</span>
          {#if comments}
            <span class="gp-chip" data-tone="neutral">{comments.threads.length}</span>
          {/if}
        </button>
        <button
          type="button"
          class="gp-btn"
          data-variant="ghost"
          data-size="sm"
          disabled={commentsLoading}
          onclick={() => void loadComments()}
        >Refresh</button>
      </div>
      {#if commentsExpanded}
        {#if commentsError}
          <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert" data-testid="pr-review-threads-error">
            <span class="min-w-0 flex-1">{commentsError}</span>
            <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadComments()}>Try again</button>
          </div>
        {:else if commentsLoading && !comments}
          <Skeleton variant="text" count={2} />
        {:else if comments && comments.threads.length === 0}
          <div class="text-meta text-textMuted italic">No review comments yet.</div>
        {:else if comments}
          <div class="space-y-2.5">
            {#each comments.threads as thread (thread.id)}
              <div class="rounded-lg border border-edge/80 bg-background/60 p-2.5 space-y-2" data-testid="pr-review-thread">
                <div class="flex flex-wrap items-center gap-2 text-meta">
                  <span class="gp-chip font-mono" data-tone="neutral" data-testid="pr-review-thread-anchor">
                    {formatThreadAnchor(thread)}
                  </span>
                  <span class="font-mono text-textMuted">@{thread.root.author || "unknown"}</span>
                  <button
                    type="button"
                    class="gp-btn ml-auto"
                    data-variant="ghost"
                    data-size="sm"
                    title="Open on GitHub to resolve or view this thread"
                    onclick={() => void openExternal(thread.html_url || detail.url)}
                  >Open on GitHub</button>
                </div>
                <div class="whitespace-pre-wrap text-textPrimary/90 font-sans leading-relaxed">{thread.root.body}</div>
                {#if thread.replies.length > 0}
                  <div class="pl-3 border-l border-edge space-y-2">
                    {#each thread.replies as reply (reply.id)}
                      <div class="space-y-0.5" data-testid="pr-review-thread-reply">
                        <div class="text-meta font-mono text-textMuted">@{reply.author || "unknown"}</div>
                        <div class="whitespace-pre-wrap text-textPrimary/90 font-sans leading-relaxed">{reply.body}</div>
                      </div>
                    {/each}
                  </div>
                {/if}
                {#if open}
                  {#if replyingToId === thread.id}
                    <div class="space-y-1.5 pt-1" data-testid="pr-review-reply-form">
                      <textarea
                        class="gp-field-multi w-full min-h-14 font-sans"
                        placeholder="Write a reply…"
                        aria-label="Reply to review comment on {formatThreadAnchor(thread)}"
                        bind:value={replyBody}
                        disabled={busy || locked}
                      ></textarea>
                      <div class="flex flex-wrap gap-1.5">
                        <button
                          type="button"
                          class="gp-btn"
                          data-variant="primary"
                          data-size="sm"
                          disabled={busy || locked || !replyBody.trim()}
                          onclick={() => postReply(thread.id)}
                        >Post reply…</button>
                        <button
                          type="button"
                          class="gp-btn"
                          data-variant="ghost"
                          data-size="sm"
                          disabled={busy || locked}
                          onclick={() => {
                            replyingToId = null;
                            replyBody = "";
                          }}
                        >Cancel</button>
                      </div>
                    </div>
                  {:else}
                    <div>
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        disabled={busy || locked}
                        data-testid="pr-review-reply-btn"
                        onclick={() => {
                          replyingToId = thread.id;
                          replyBody = "";
                        }}
                      >Reply</button>
                    </div>
                  {/if}
                {/if}
              </div>
            {/each}
            {#if comments.truncated}
              <div class="text-meta text-warn">Showing the first 100 review comments; open on GitHub for the rest.</div>
            {/if}
          </div>
        {/if}
      {/if}
    </div>

    <div class="flex flex-wrap gap-1.5">
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={busy || locked}
        onclick={() => void openInWorktree()}
      >Open in new worktree</button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        disabled={busy || locked}
        onclick={() => void checkoutInPlace()}
      >Checkout in place</button>
    </div>

    {#if open}
      <div class="space-y-1.5">
        <textarea
          class="gp-field-multi w-full min-h-16 font-sans"
          placeholder="Review comment (required to comment or request changes unless inline comments are included)"
          aria-label="Review comment for #{number}"
          bind:value={reviewBody}
          disabled={busy || locked}
        ></textarea>
        {#if prComments.length > 0}
          <label class="flex items-center gap-1.5 text-meta text-textMuted" data-testid="pr-include-inline-comments">
            <Checkbox
              ariaLabel="Include {prComments.length} inline comment{prComments.length === 1 ? '' : 's'}"
              checked={includeInlineComments}
              disabled={busy || locked}
              onchange={(next) => (includeInlineComments = next)}
            />
            <span>Include {prComments.length} inline comment{prComments.length === 1 ? "" : "s"}</span>
          </label>
        {/if}
        <div class="flex flex-wrap gap-1.5">
          <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked} onclick={() => review("approve")}>Approve…</button>
          <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked || !canSubmitReviewWithBodyOrInline} onclick={() => review("comment")}>Comment…</button>
          <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked || !canSubmitReviewWithBodyOrInline} onclick={() => review("request_changes")}>Request changes…</button>
        </div>
      </div>
      <div class="flex flex-wrap items-center gap-2 pt-3">
        <label class="flex items-center gap-1.5 text-meta text-textMuted">
          Merge as
          <select class="gp-select" bind:value={mergeMethod} disabled={busy || locked} aria-label="Merge method for #{number}">
            <option value="squash">squash</option>
            <option value="merge">merge commit</option>
            <option value="rebase">rebase</option>
          </select>
        </label>
        <label class="flex items-center gap-1.5 text-meta text-textMuted">
          <Checkbox ariaLabel="Delete branch" checked={deleteBranch} disabled={busy || locked} onchange={(next) => (deleteBranch = next)} />
          delete branch
        </label>
        <button
          type="button"
          class="gp-btn"
          data-variant="danger"
          data-size="sm"
          disabled={busy || locked || detail.is_draft}
          title={detail.is_draft ? "A draft cannot be merged" : `Merge, pinned to ${shortHash(detail.head_oid)}`}
          onclick={merge}
        >Merge…</button>
      </div>
    {/if}
    {/if}
  {/if}
  {#if actionError}<div class="gp-notice" data-tone="danger" role="alert">{actionError}</div>{/if}
</div>
