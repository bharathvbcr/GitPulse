<script lang="ts">
  import Checkbox from "../Checkbox.svelte";
  import { CheckCircle2, MessageSquare, RefreshCw, Send } from "@lucide/svelte";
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
  import { harnessStore, verdictLabel } from "../../stores/harnessStore";
  import { askConfirm } from "../../stores/modalStore";
  import { invalidateGitHubContext } from "../../ipc/githubContext";
  import {
    checkoutPullRequestInPlace,
    confirmAndRunPrAction,
    describePrWorktree,
    openPullRequestWorktree,
    withVerdict,
  } from "../../github/prActions";
  import {
    fetchPrReviewComments,
    postPrReviewComment,
    setPrThreadResolved,
    submitPrBatchedReview,
    toBatchedReviewComments,
    type PrReviewThread,
    type PrReviewThreadsReport,
  } from "../../github/inlineReview";
  import type { PrMergeMethod, PrReviewVerdict, PullRequestDetail, PullRequestDiff } from "../../github/types";
  import { shortHash } from "../../format";
  import UnifiedPatchView from "../UnifiedPatchView.svelte";
  import {
    dispatchReviewCommentsToAgent,
    reviewCommentsStore,
    type AddReviewCommentInput,
    type ReviewCommentSide,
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
  let threadsReport = $state<PrReviewThreadsReport | null>(null);
  let threadsLoading = $state(false);
  let threadsGuard: AsyncGuard | null = null;
  let hideResolvedThreads = $state(false);
  let threadActionBusy = $state(false);
  let publishPanelOpen = $state(false);
  let batchVerdict = $state<PrReviewVerdict>("comment");
  let batchSummary = $state("");
  let publishingBatch = $state(false);

  const reviewScopeKey = $derived(`pr:${repoPath}:${number}:${detail?.head_oid ?? ""}`);
  const prComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);

  function addPrComment(input: Omit<AddReviewCommentInput, "scopeKey">) {
    reviewCommentsStore.add({ ...input, scopeKey: reviewScopeKey });
  }

  function removePrComment(id: string) {
    reviewCommentsStore.remove(reviewScopeKey, id);
  }

  async function loadThreads(): Promise<void> {
    threadsGuard?.cancel();
    const guard = createAsyncGuard();
    threadsGuard = guard;
    threadsLoading = true;
    try {
      const next = await fetchPrReviewComments(repoPath, number);
      if (guard.isLive()) threadsReport = next;
    } catch (error) {
      if (guard.isLive()) {
        threadsReport = {
          number,
          available: false,
          threads: [],
          resolved_count: 0,
          unresolved_count: 0,
          error: failure("load", `#${number} inline review threads`, error),
        };
      }
    } finally {
      if (guard.isLive()) threadsLoading = false;
    }
  }

  async function handlePostSingleComment(input: {
    filePath: string;
    lineNumber: number;
    side: ReviewCommentSide;
    note: string;
  }): Promise<boolean> {
    if (threadActionBusy || !detail) return false;
    const body = input.note.trim();
    if (!body) return false;
    const ghSide = input.side === "old" ? "LEFT" : "RIGHT";
    const confirmed = await askConfirm({
      title: "Post inline review comment",
      message: [
        `Post an inline comment on ${input.filePath}:${input.lineNumber} (${ghSide === "LEFT" ? "removed side" : "added/context side"}) of #${number}?`,
        body,
        `This is published on GitHub (${slug}) under your account.`,
      ].join("\n\n"),
      confirmLabel: "Post comment",
      destructive: false,
    });
    if (!confirmed) return false;
    threadActionBusy = true;
    actionError = null;
    try {
      const result = await postPrReviewComment(repoPath, {
        number,
        path: input.filePath,
        line: input.lineNumber,
        side: ghSide,
        body,
        commit_id: detail.head_oid,
      });
      harnessStore.recordVerdict(result.policy, repoPath);
      toastStore.success(withVerdict(`Posted inline comment on ${input.filePath}:${input.lineNumber}.`, result.policy));
      await loadThreads();
      return true;
    } catch (error) {
      actionError = failure("post", "the inline review comment", error);
      return false;
    } finally {
      threadActionBusy = false;
    }
  }

  async function handleReplyThread(thread: PrReviewThread, body: string): Promise<boolean> {
    const rootCommentId = thread.comments[0]?.id;
    if (!rootCommentId || threadActionBusy) return false;
    const trimmed = body.trim();
    if (!trimmed) return false;
    const anchorLine = thread.line ?? thread.original_line ?? 1;
    const confirmed = await askConfirm({
      title: "Reply to review thread",
      message: [
        `Reply on ${thread.path}:${anchorLine} of #${number}?`,
        trimmed,
        `This is published on GitHub (${slug}) under your account.`,
      ].join("\n\n"),
      confirmLabel: "Post reply",
      destructive: false,
    });
    if (!confirmed) return false;
    threadActionBusy = true;
    actionError = null;
    try {
      const result = await postPrReviewComment(repoPath, {
        number,
        path: thread.path,
        line: anchorLine,
        side: thread.side === "LEFT" ? "LEFT" : "RIGHT",
        body: trimmed,
        in_reply_to_id: rootCommentId,
      });
      harnessStore.recordVerdict(result.policy, repoPath);
      toastStore.success(withVerdict(`Replied to thread on ${thread.path}.`, result.policy));
      await loadThreads();
      return true;
    } catch (error) {
      actionError = failure("post", "the thread reply", error);
      return false;
    } finally {
      threadActionBusy = false;
    }
  }

  async function handleToggleThreadResolved(thread: PrReviewThread, resolved: boolean): Promise<void> {
    if (threadActionBusy) return;
    const verb = resolved ? "Resolve" : "Unresolve";
    const anchorLine = thread.line ?? thread.original_line;
    const location = anchorLine ? `${thread.path}:${anchorLine}` : thread.path;
    const confirmed = await askConfirm({
      title: `${verb} review thread`,
      message: [
        `${verb} the review thread on ${location} of #${number}?`,
        `This updates the thread state on GitHub (${slug}) under your account.`,
      ].join("\n\n"),
      confirmLabel: verb,
      destructive: false,
    });
    if (!confirmed) return;
    threadActionBusy = true;
    actionError = null;
    try {
      const result = await setPrThreadResolved(repoPath, thread.id, resolved);
      harnessStore.recordVerdict(result.policy, repoPath);
      toastStore.success(
        withVerdict(
          resolved ? `Resolved review thread on ${location}.` : `Unresolved review thread on ${location}.`,
          result.policy,
        ),
      );
      await loadThreads();
    } catch (error) {
      actionError = failure(resolved ? "resolve" : "unresolve", "the review thread", error);
    } finally {
      threadActionBusy = false;
    }
  }

  async function publishBatchedReview(): Promise<void> {
    if (!detail || publishingBatch || prComments.length === 0) return;
    const batchedComments = toBatchedReviewComments(prComments);
    if (batchedComments.length === 0) return;
    const verdictText =
      batchVerdict === "approve"
        ? "Approve"
        : batchVerdict === "request_changes"
          ? "Request changes"
          : "Comment";
    const summaryText = batchSummary.trim();
    const confirmed = await askConfirm({
      title: "Publish review to GitHub",
      message: [
        `Submit a batched "${verdictText}" review on #${number} with ${batchedComments.length} inline comment${batchedComments.length === 1 ? "" : "s"} at ${shortHash(detail.head_oid)}?`,
        summaryText ? `Summary:\n${summaryText}` : "No summary body.",
        `This is published on GitHub (${slug}) under your account.`,
      ].join("\n\n"),
      confirmLabel: "Publish review",
      destructive: false,
    });
    if (!confirmed) return;
    publishingBatch = true;
    actionError = null;
    try {
      const result = await submitPrBatchedReview(repoPath, {
        number,
        commit_id: detail.head_oid,
        event: batchVerdict,
        body: summaryText,
        comments: batchedComments,
      });
      harnessStore.recordVerdict(result.policy, repoPath);
      harnessStore.recordAction({
        repoPath,
        kind: "pr-review-batch",
        label: `pr review #${number} (${batchedComments.length} comments)`,
        ok: true,
      });
      reviewCommentsStore.clearScope(reviewScopeKey);
      batchSummary = "";
      publishPanelOpen = false;
      invalidateGitHubContext(repoPath);
      const msg = withVerdict(
        `Published review with ${batchedComments.length} inline comment${batchedComments.length === 1 ? "" : "s"}.`,
        result.policy,
      );
      toastStore.success(msg);
      onChanged(msg);
      await Promise.all([loadThreads(), load()]);
    } catch (error) {
      harnessStore.recordAction({
        repoPath,
        kind: "pr-review-batch",
        label: `pr review #${number} (${batchedComments.length} comments)`,
        ok: false,
      });
      actionError = failure("publish", "the batched review", error);
    } finally {
      publishingBatch = false;
    }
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
    void loadThreads();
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
    threadsGuard?.cancel();
    activeTab = "overview";
    diff = null;
    diffLoading = false;
    diffError = null;
    loadedDiffKey = "";
    threadsReport = null;
    threadsLoading = false;
    publishPanelOpen = false;
    batchSummary = "";
    return () => {
      diffGuard?.cancel();
      threadsGuard?.cancel();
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
        {#if threadsReport && !threadsReport.available && threadsReport.error}
          <div
            class="gp-notice flex items-center justify-between gap-2 text-micro"
            data-tone="warn"
            data-testid="pr-threads-error-banner"
            role="status"
          >
            <span class="min-w-0 flex-1">Inline review threads unavailable: {threadsReport.error}</span>
            <button
              type="button"
              class="gp-btn shrink-0"
              data-size="sm"
              disabled={threadsLoading}
              onclick={() => void loadThreads()}
            >
              <RefreshCw size={11} />
              <span>Retry</span>
            </button>
          </div>
        {:else if threadsReport && threadsReport.available}
          <div
            class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-edge/65 bg-surface px-2.5 py-1.5 text-micro text-textMuted"
            data-testid="pr-threads-summary-bar"
          >
            <span class="flex items-center gap-2">
              <MessageSquare size={12} class="text-accent" />
              <span class="font-medium text-textPrimary" data-testid="pr-threads-open-count">
                {threadsReport.unresolved_count} open
              </span>
              <span>·</span>
              <span class="inline-flex items-center gap-1 text-ok" data-testid="pr-threads-resolved-count">
                <CheckCircle2 size={12} />
                {threadsReport.resolved_count} resolved
              </span>
            </span>
            <div class="flex items-center gap-2">
              {#if threadsReport.resolved_count > 0}
                <label class="flex cursor-pointer items-center gap-1.5 text-micro text-textMuted hover:text-textPrimary">
                  <Checkbox
                    checked={hideResolvedThreads}
                    onchange={(next) => (hideResolvedThreads = next)}
                    ariaLabel="Hide resolved threads"
                  />
                  <span>Hide resolved</span>
                </label>
              {/if}
              <button
                type="button"
                class="gp-btn"
                data-variant="ghost"
                data-size="sm"
                disabled={threadsLoading || diffLoading}
                data-testid="pr-threads-refresh-btn"
                onclick={() => void loadDiff(true)}
              >
                <RefreshCw size={11} />
                <span>Refresh</span>
              </button>
            </div>
          </div>
        {:else if threadsLoading}
          <div class="text-micro text-textMuted">Loading inline review threads…</div>
        {/if}

        {#if prComments.length > 0}
          <div class="space-y-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-2 text-micro" data-testid="pr-review-comments-bar">
            <div class="flex flex-wrap items-center gap-2">
              <span class="gp-chip" data-tone="accent" data-testid="pr-review-comments-count">
                {prComments.length} comment{prComments.length === 1 ? "" : "s"} anchored
              </span>
              {#if open}
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="primary"
                  data-size="sm"
                  disabled={publishingBatch || busy || locked}
                  data-testid="pr-publish-review-toggle"
                  onclick={() => (publishPanelOpen = !publishPanelOpen)}
                >
                  <Send size={11} />
                  <span>Publish review to GitHub</span>
                </button>
              {/if}
              <button
                type="button"
                class="gp-btn"
                data-variant={open ? "ghost" : "primary"}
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
                disabled={publishingBatch}
                onclick={() => {
                  reviewCommentsStore.clearScope(reviewScopeKey);
                  publishPanelOpen = false;
                }}
              >
                Clear
              </button>
            </div>

            {#if open && publishPanelOpen}
              <div class="space-y-2 rounded border border-edge bg-surface p-2" data-testid="pr-batch-publish-panel">
                <div class="flex flex-wrap items-center gap-2">
                  <label class="flex items-center gap-1.5 text-micro text-textMuted">
                    <span>Verdict</span>
                    <select
                      class="gp-select"
                      bind:value={batchVerdict}
                      disabled={publishingBatch}
                      aria-label="Batched review verdict"
                      data-testid="pr-batch-verdict-select"
                    >
                      <option value="comment">Comment</option>
                      <option value="approve">Approve</option>
                      <option value="request_changes">Request changes</option>
                    </select>
                  </label>
                  <span class="text-textMuted">
                    {prComments.length} inline comment{prComments.length === 1 ? "" : "s"} will be published atomically.
                  </span>
                </div>
                <textarea
                  class="gp-field-multi w-full min-h-12 font-sans text-xs"
                  placeholder="Optional overall review summary…"
                  aria-label="Batched review summary"
                  bind:value={batchSummary}
                  disabled={publishingBatch}
                ></textarea>
                <div class="flex items-center justify-end gap-1.5">
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="ghost"
                    data-size="sm"
                    disabled={publishingBatch}
                    onclick={() => (publishPanelOpen = false)}
                  >
                    Cancel
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    disabled={publishingBatch || busy || locked}
                    data-testid="pr-batch-publish-submit"
                    onclick={() => void publishBatchedReview()}
                  >
                    <Send size={11} />
                    <span>Publish review…</span>
                  </button>
                </div>
              </div>
            {/if}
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
          reviewThreads={threadsReport?.available ? threadsReport.threads : []}
          {hideResolvedThreads}
          canInteractThreads={open && !busy && !locked}
          threadActionBusy={threadActionBusy || publishingBatch}
          onReplyThread={handleReplyThread}
          onToggleThreadResolved={handleToggleThreadResolved}
          onPostSingleComment={handlePostSingleComment}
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
