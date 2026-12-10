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
  import { MessageSquare } from "@lucide/svelte";
  import {
    checkoutPullRequestInPlace,
    confirmAndRunPrAction,
    confirmAndRunPrInlineComment,
    describePrWorktree,
    fetchPullRequestReviewComments,
    openPullRequestWorktree,
    withVerdict,
  } from "../../github/prActions";
  import type {
    PrMergeMethod,
    PrReviewVerdict,
    PullRequestCommentThread,
    PullRequestDetail,
    PullRequestDiff,
  } from "../../github/types";
  import { shortHash } from "../../format";
  import UnifiedPatchView, {
    type FocusLineRequest,
    type RemoteLineAnchor,
  } from "../UnifiedPatchView.svelte";
  import PullRequestThreadsDrawer from "./PullRequestThreadsDrawer.svelte";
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

  $effect(() => {
    void number;
    void load();
    return () => inflight?.cancel();
  });

  const open = $derived(detail?.state === "OPEN");

  async function run(action: Parameters<typeof confirmAndRunPrAction>[1], done: string) {
    if (busy) return;
    busy = true;
    actionError = null;
    try {
      const result = await confirmAndRunPrAction(repoPath, action, slug, { pr: detail });
      if (!result) return;
      reviewBody = "";
      onChanged(`${result.output || done}${result.policy ? ` — ${verdictLabel(result.policy)}` : ""}`);
      // The list reload may drop this pull request and unmount the row; the
      // effect's teardown then cancels this read, so it is not wasted work.
      await load();
    } catch (error) {
      actionError = action.kind === "merge"
        ? failure("merge", `#${number}`, error)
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
    void run({ kind: "review", number, verdict, body: reviewBody }, "Review submitted.");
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

  let reviewThreads = $state<PullRequestCommentThread[]>([]);
  let threadsLoading = $state(false);
  let threadsError = $state<string | null>(null);
  let threadsGuard: AsyncGuard | null = null;
  let loadedThreadsKey = "";
  let threadsDrawerOpen = $state(false);
  let selectedThreadId = $state<number | null>(null);
  let postingInlineComment = $state(false);
  let focusLine = $state<FocusLineRequest | null>(null);
  let focusNonce = 0;

  const remoteCommentCounts = $derived.by(() => {
    const counts: Record<string, number> = {};
    for (const thread of reviewThreads) {
      if (thread.line == null) continue;
      const side = thread.side === "LEFT" ? "LEFT" : "RIGHT";
      const key = `${thread.path}:${side}:${thread.line}`;
      counts[key] = (counts[key] ?? 0) + thread.comments.length;
    }
    return counts;
  });

  const highlightedLineKey = $derived.by(() => {
    if (!threadsDrawerOpen || selectedThreadId == null) return null;
    const thread = reviewThreads.find((t) => t.root_id === selectedThreadId);
    if (!thread || thread.line == null) return null;
    const side = thread.side === "LEFT" ? "LEFT" : "RIGHT";
    return `${thread.path}:${side}:${thread.line}`;
  });

  const reviewScopeKey = $derived(`pr:${repoPath}:${number}:${detail?.head_oid ?? ""}`);
  const prComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);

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

  async function loadReviewComments(force = false) {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (!force && loadedThreadsKey === key) return;
    threadsGuard?.cancel();
    const guard = createAsyncGuard();
    threadsGuard = guard;
    threadsLoading = true;
    threadsError = null;
    try {
      const next = await fetchPullRequestReviewComments(repoPath, number);
      if (guard.isLive()) {
        reviewThreads = next;
        loadedThreadsKey = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
        if (selectedThreadId != null && !next.some((t) => t.root_id === selectedThreadId)) {
          selectedThreadId = next[0]?.root_id ?? null;
        }
      }
    } catch (error) {
      if (guard.isLive()) threadsError = failure("load", `#${number} review threads`, error);
    } finally {
      if (guard.isLive()) threadsLoading = false;
    }
  }

  function selectRemoteLine(anchor: RemoteLineAnchor) {
    const match = reviewThreads.find(
      (t) =>
        t.path === anchor.filePath &&
        t.line === anchor.lineNumber &&
        (t.side === "LEFT" ? "LEFT" : "RIGHT") === anchor.side,
    );
    if (match) {
      selectedThreadId = match.root_id;
    }
    threadsDrawerOpen = true;
  }

  function jumpToThreadLine(thread: PullRequestCommentThread) {
    selectedThreadId = thread.root_id;
    if (thread.line == null) return;
    focusNonce += 1;
    focusLine = {
      filePath: thread.path,
      lineNumber: thread.line,
      side: thread.side === "LEFT" ? "LEFT" : "RIGHT",
      nonce: focusNonce,
    };
  }

  async function postInlineComment(input: RemoteLineAnchor & { body: string }): Promise<boolean> {
    if (!detail || postingInlineComment || busy || locked) return false;
    postingInlineComment = true;
    actionError = null;
    try {
      const result = await confirmAndRunPrInlineComment(
        repoPath,
        {
          kind: "create_comment",
          number,
          body: input.body,
          commit_id: detail.head_oid,
          path: input.filePath,
          line: input.lineNumber,
          side: input.side,
        },
        slug,
        { pr: detail },
      );
      if (!result) return false;
      toastStore.success(withVerdict(`Posted inline comment on ${input.filePath}:${input.lineNumber}.`, result.policy));
      threadsDrawerOpen = true;
      await loadReviewComments(true);
      const posted = reviewThreads.find(
        (t) =>
          t.path === input.filePath &&
          t.line === input.lineNumber &&
          (t.side === "LEFT" ? "LEFT" : "RIGHT") === input.side,
      );
      if (posted) selectedThreadId = posted.root_id;
      return true;
    } catch (error) {
      actionError = failure("post", `inline comment on ${input.filePath}:${input.lineNumber}`, error);
      return false;
    } finally {
      postingInlineComment = false;
    }
  }

  async function replyToThread(rootId: number, body: string): Promise<boolean> {
    if (postingInlineComment || busy || locked) return false;
    postingInlineComment = true;
    actionError = null;
    try {
      const result = await confirmAndRunPrInlineComment(
        repoPath,
        {
          kind: "reply_comment",
          number,
          comment_id: rootId,
          body,
        },
        slug,
        { pr: detail },
      );
      if (!result) return false;
      toastStore.success(withVerdict(`Posted reply to thread #${rootId}.`, result.policy));
      await loadReviewComments(true);
      selectedThreadId = rootId;
      return true;
    } catch (error) {
      actionError = failure("post", `reply to thread #${rootId}`, error);
      return false;
    } finally {
      postingInlineComment = false;
    }
  }

  function selectTab(tab: "overview" | "files") {
    activeTab = tab;
    if (tab === "files") {
      void loadDiff();
      void loadReviewComments();
    }
  }

  $effect(() => {
    void `${repoPath}:${number}`;
    diffGuard?.cancel();
    threadsGuard?.cancel();
    activeTab = "overview";
    diff = null;
    diffLoading = false;
    diffError = null;
    loadedDiffKey = "";
    reviewThreads = [];
    threadsLoading = false;
    threadsError = null;
    loadedThreadsKey = "";
    threadsDrawerOpen = false;
    selectedThreadId = null;
    focusLine = null;
    return () => {
      diffGuard?.cancel();
      threadsGuard?.cancel();
    };
  });

  $effect(() => {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (activeTab === "files" && detail && loadedDiffKey !== "" && loadedDiffKey !== key && !diffLoading && !diffError) {
      void loadDiff();
      void loadReviewComments(true);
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
    <div class="flex flex-wrap items-center justify-between gap-2 my-2">
      <div class="gp-segmented inline-flex p-0.5!" class:gp-liquid-tabs={macos} role="tablist" aria-label="Pull request view">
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
        <button
          type="button"
          class="gp-btn inline-flex items-center gap-1.5"
          data-size="sm"
          data-variant={threadsDrawerOpen ? "primary" : undefined}
          data-testid="pr-threads-toggle"
          aria-expanded={threadsDrawerOpen}
          onclick={() => {
            threadsDrawerOpen = !threadsDrawerOpen;
            if (threadsDrawerOpen && selectedThreadId == null && reviewThreads.length > 0) {
              selectedThreadId = reviewThreads[0].root_id;
            }
          }}
        >
          <MessageSquare size={12} />
          <span>Threads ({reviewThreads.length})</span>
        </button>
      {/if}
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
        <div class="flex flex-col lg:flex-row items-start gap-3">
          <div class="min-w-0 flex-1 w-full">
            <UnifiedPatchView
              patch={diff.patch}
              truncated={diff.truncated}
              totalBytes={diff.total_bytes}
              emptyMessage="No textual file changes in this pull request."
              comments={prComments}
              onAddComment={addPrComment}
              onRemoveComment={removePrComment}
              {remoteCommentCounts}
              {highlightedLineKey}
              {focusLine}
              onSelectRemoteLine={selectRemoteLine}
              onPostRemoteComment={detail.head_oid ? postInlineComment : undefined}
              postingRemoteComment={postingInlineComment}
            />
          </div>
          {#if threadsDrawerOpen}
            <PullRequestThreadsDrawer
              threads={reviewThreads}
              loading={threadsLoading}
              error={threadsError}
              {selectedThreadId}
              posting={postingInlineComment}
              onSelectThread={(rootId) => (selectedThreadId = rootId)}
              onJumpToLine={jumpToThreadLine}
              onReply={replyToThread}
              onRetry={() => void loadReviewComments(true)}
            />
          {/if}
        </div>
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
          placeholder="Review comment (required to comment or request changes)"
          aria-label="Review comment for #{number}"
          bind:value={reviewBody}
          disabled={busy || locked}
        ></textarea>
        <div class="flex flex-wrap gap-1.5">
          <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked} onclick={() => review("approve")}>Approve…</button>
          <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked || !reviewBody.trim()} onclick={() => review("comment")}>Comment…</button>
          <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked || !reviewBody.trim()} onclick={() => review("request_changes")}>Request changes…</button>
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
