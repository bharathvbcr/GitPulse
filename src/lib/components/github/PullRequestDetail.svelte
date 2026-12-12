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
    PrMergeMethod,
    PrReviewVerdict,
    PullRequestDetail,
    PullRequestDiff,
    PullRequestDiscussion,
  } from "../../github/types";
  import {
    buildDiscussionTimeline,
    discussionTruncationSummary,
    formatDiscussionTimestamp,
    formatReviewState,
  } from "../../github/prDiscussion";
  import { shortHash } from "../../format";
  import MarkdownBody from "../MarkdownBody.svelte";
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
      loadedDiscussionKey = "";
      onChanged(`${result.output || done}${result.policy ? ` — ${verdictLabel(result.policy)}` : ""}`);
      // The list reload may drop this pull request and unmount the row; the
      // effect's teardown then cancels this read, so it is not wasted work.
      await load();
      if (activeTab === "conversation" || activeTab === "files") {
        void loadDiscussion(true);
      }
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
  let activeTab = $state<"overview" | "conversation" | "files">("overview");
  let diff = $state<PullRequestDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);
  let diffGuard: AsyncGuard | null = null;
  let loadedDiffKey = "";
  let discussion = $state<PullRequestDiscussion | null>(null);
  let discussionLoading = $state(false);
  let discussionError = $state<string | null>(null);
  let discussionGuard: AsyncGuard | null = null;
  let loadedDiscussionKey = "";
  let focusFilePath = $state<string | null>(null);
  let focusRequestId = $state(0);
  let sendingComments = $state(false);

  const timeline = $derived(discussion ? buildDiscussionTimeline(discussion) : []);
  const discussionTruncationNotice = $derived(discussion ? discussionTruncationSummary(discussion) : null);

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

  async function loadDiscussion(force = false) {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (!force && loadedDiscussionKey === key && discussion !== null) return;
    discussionGuard?.cancel();
    const guard = createAsyncGuard();
    discussionGuard = guard;
    discussionLoading = true;
    discussionError = null;
    try {
      const next = await invoke<PullRequestDiscussion>("cmd_github_pr_discussion", { repoPath, number });
      if (guard.isLive()) {
        discussion = next;
        loadedDiscussionKey = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
      }
    } catch (error) {
      if (guard.isLive()) discussionError = failure("load", `#${number} conversation`, error);
    } finally {
      if (guard.isLive()) discussionLoading = false;
    }
  }

  function selectTab(tab: "overview" | "conversation" | "files") {
    activeTab = tab;
    if (tab === "conversation") void loadDiscussion();
    if (tab === "files") {
      void loadDiff();
      void loadDiscussion();
    }
  }

  function jumpToFile(filePath: string) {
    focusFilePath = filePath;
    focusRequestId += 1;
    selectTab("files");
  }

  $effect(() => {
    void `${repoPath}:${number}`;
    diffGuard?.cancel();
    discussionGuard?.cancel();
    activeTab = "overview";
    diff = null;
    diffLoading = false;
    diffError = null;
    loadedDiffKey = "";
    discussion = null;
    discussionLoading = false;
    discussionError = null;
    loadedDiscussionKey = "";
    focusFilePath = null;
    focusRequestId = 0;
    return () => {
      diffGuard?.cancel();
      discussionGuard?.cancel();
    };
  });

  $effect(() => {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (activeTab === "files" && detail && loadedDiffKey !== "" && loadedDiffKey !== key && !diffLoading && !diffError) {
      void loadDiff();
    }
    if (
      (activeTab === "conversation" || activeTab === "files") &&
      detail &&
      loadedDiscussionKey !== "" &&
      loadedDiscussionKey !== key &&
      !discussionLoading &&
      !discussionError
    ) {
      void loadDiscussion();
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
        aria-selected={activeTab === "conversation"}
        data-active={activeTab === "conversation" ? "true" : "false"}
        data-testid="pr-tab-conversation"
        onclick={() => selectTab("conversation")}
      >
        {#if macos && activeTab === "conversation"}
          <span
            class="gp-liquid-selection gp-gpu"
            aria-hidden="true"
            in:receiveSelection={{ key: "pr-detail-view" }}
            out:sendSelection={{ key: "pr-detail-view" }}
          ></span>
        {/if}
        <span>Conversation{discussion ? ` (${timeline.length})` : ""}</span>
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
    {#if activeTab === "conversation"}
      {#if discussionLoading && !discussion}
        <Skeleton variant="text" count={4} />
      {:else if discussionError && !discussion}
        <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert" data-testid="pr-discussion-error">
          <span class="min-w-0 flex-1">{discussionError}</span>
          <button
            type="button"
            class="gp-btn shrink-0"
            data-size="sm"
            data-testid="pr-discussion-retry"
            onclick={() => void loadDiscussion(true)}
          >Try again</button>
        </div>
      {:else if discussion}
        {#if discussionError}
          <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert" data-testid="pr-discussion-error">
            <span class="min-w-0 flex-1">{discussionError}</span>
            <button
              type="button"
              class="gp-btn shrink-0"
              data-size="sm"
              data-testid="pr-discussion-retry"
              onclick={() => void loadDiscussion(true)}
            >Try again</button>
          </div>
        {/if}
        {#if discussionTruncationNotice}
          <div class="gp-notice" data-tone="warn" role="status" data-testid="pr-discussion-truncated">
            <span>{discussionTruncationNotice}</span>
          </div>
        {/if}
        {#if timeline.length === 0}
          <div class="text-textMuted italic py-2" data-testid="pr-discussion-empty">No conversation yet.</div>
        {:else}
          <div class="space-y-2.5 max-h-96 overflow-auto pr-1" data-testid="pr-discussion-timeline">
            {#each timeline as item (item.id)}
              {#if item.kind === "comment"}
                <div class="rounded-lg border border-edge bg-surface/60 p-2.5 space-y-1.5" data-testid="pr-discussion-comment">
                  <div class="flex flex-wrap items-center gap-1.5 text-micro font-mono text-textMuted">
                    <span class="text-textPrimary font-semibold">{item.comment.author || "ghost"}</span>
                    <span>commented</span>
                    {#if item.comment.created_at}
                      <span>· {formatDiscussionTimestamp(item.comment.created_at)}</span>
                    {/if}
                  </div>
                  <MarkdownBody source={item.comment.body} class="text-xs text-textPrimary/90 font-sans leading-relaxed select-text" />
                  {#if item.comment.body_truncated}
                    <div class="text-micro text-warn">Comment truncated; open on GitHub for the rest.</div>
                  {/if}
                </div>
              {:else if item.kind === "review"}
                {@const badge = formatReviewState(item.review.state)}
                <div class="rounded-lg border border-edge bg-surface/60 p-2.5 space-y-1.5" data-testid="pr-discussion-review">
                  <div class="flex flex-wrap items-center gap-1.5 text-micro font-mono text-textMuted">
                    <span class="text-textPrimary font-semibold">{item.review.author || "ghost"}</span>
                    <span class="gp-chip" data-tone={badge.tone}>{badge.label}</span>
                    {#if item.review.submitted_at}
                      <span>· {formatDiscussionTimestamp(item.review.submitted_at)}</span>
                    {/if}
                  </div>
                  {#if item.review.body.trim()}
                    <MarkdownBody source={item.review.body} class="text-xs text-textPrimary/90 font-sans leading-relaxed select-text" />
                    {#if item.review.body_truncated}
                      <div class="text-micro text-warn">Review body truncated; open on GitHub for the rest.</div>
                    {/if}
                  {/if}
                </div>
              {:else}
                {@const lineLabel = item.thread.line ?? item.thread.original_line}
                <div class="rounded-lg border border-edge bg-surface/60 p-2.5 space-y-2" data-testid="pr-discussion-thread">
                  <div class="flex flex-wrap items-center justify-between gap-2 text-micro">
                    <button
                      type="button"
                      class="font-mono text-accent hover:underline text-left truncate"
                      data-testid="pr-thread-jump"
                      onclick={() => jumpToFile(item.thread.path)}
                    >
                      {item.thread.path}{lineLabel ? `:${lineLabel}` : ""}
                    </button>
                    <span class="flex flex-wrap items-center gap-1.5 shrink-0">
                      {#if item.thread.is_resolved}
                        <span class="gp-chip" data-tone="ok">Resolved</span>
                      {/if}
                      {#if item.thread.is_outdated}
                        <span class="gp-chip" data-tone="warn">Outdated</span>
                      {/if}
                    </span>
                  </div>
                  {#each item.thread.comments as tc (tc.id)}
                    <div class="space-y-1 pt-1.5 first:pt-0">
                      <div class="flex flex-wrap items-center gap-1.5 text-micro font-mono text-textMuted">
                        <span class="text-textPrimary font-semibold">{tc.author || "ghost"}</span>
                        {#if tc.created_at}
                          <span>· {formatDiscussionTimestamp(tc.created_at)}</span>
                        {/if}
                      </div>
                      <MarkdownBody source={tc.body} class="text-xs text-textPrimary/90 font-sans leading-relaxed select-text" />
                      {#if tc.body_truncated}
                        <div class="text-micro text-warn">Comment truncated; open on GitHub for the rest.</div>
                      {/if}
                    </div>
                  {/each}
                  {#if item.thread.comments_truncated}
                    <div class="text-micro text-warn">More replies exist on GitHub for this thread.</div>
                  {/if}
                </div>
              {/if}
            {/each}
          </div>
        {/if}
      {/if}
    {:else if activeTab === "files"}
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
        {#if discussionError}
          <div class="gp-notice flex items-center justify-between gap-2" data-tone="warn" role="status">
            <span class="min-w-0 flex-1">Inline GitHub threads unavailable: {discussionError}</span>
            <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadDiscussion(true)}>Try again</button>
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
          remoteThreads={discussion?.review_threads ?? []}
          {focusFilePath}
          {focusRequestId}
        />
      {/if}
    {:else}
      {#if detail.body.trim()}
      <div class="max-h-48 overflow-auto" data-testid="pr-detail-body">
        <MarkdownBody source={detail.body} class="text-xs text-textPrimary/90 font-sans leading-relaxed select-text" />
      </div>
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
