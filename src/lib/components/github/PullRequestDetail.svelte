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
  import type { PrMergeMethod, PrReviewVerdict, PullRequestDetail, PullRequestDiff } from "../../github/types";
  import { shortHash } from "../../format";
  import UnifiedPatchView from "../UnifiedPatchView.svelte";
  import {
    dispatchReviewCommentsToAgent,
    reviewCommentsStore,
    type AddReviewCommentInput,
  } from "../../diff/reviewComments";
  import {
    checkVerdictLabel,
    dispatchPromptToAgent,
    formatPrFeedbackForAgent,
    isCheckFailing,
    isCheckPassing,
    primaryPrReviews,
    reviewStateLabel,
  } from "../../github/agentHandoff";
  import { openExternal } from "../../desktop/openExternal";
  import { ExternalLink } from "@lucide/svelte";
  import { SvelteSet } from "svelte/reactivity";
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

  const reviewScopeKey = $derived(`pr:${repoPath}:${number}:${detail?.head_oid ?? ""}`);
  const prComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);
  const displayedReviews = $derived(detail ? primaryPrReviews(detail) : []);
  const selectedChecks = new SvelteSet<number>();
  const selectedReviews = new SvelteSet<number>();
  const selectedComments = new SvelteSet<number>();

  let seededSelectionKey = "";

  $effect(() => {
    if (!detail) return;
    const key = `${repoPath}:${detail.number}:${detail.head_oid}:${detail.checks.length}:${displayedReviews.length}:${detail.comments.length}`;
    if (key === seededSelectionKey) return;
    seededSelectionKey = key;
    selectedChecks.clear();
    selectedReviews.clear();
    selectedComments.clear();
    detail.checks.forEach((check, idx) => {
      if (isCheckFailing(check)) selectedChecks.add(idx);
    });
    displayedReviews.forEach((rev, idx) => {
      if (rev.state.toUpperCase() === "CHANGES_REQUESTED" || rev.body.trim().length > 0) {
        selectedReviews.add(idx);
      }
    });
    detail.comments.forEach((comment, idx) => {
      if (comment.body.trim().length > 0) selectedComments.add(idx);
    });
  });

  function toggleSetIndex(set: SvelteSet<number>, idx: number, checked: boolean) {
    if (checked) set.add(idx);
    else set.delete(idx);
  }

  function clearAllSelectedFeedback() {
    selectedChecks.clear();
    selectedReviews.clear();
    selectedComments.clear();
    reviewCommentsStore.clearScope(reviewScopeKey);
  }

  const selectedRemoteCount = $derived(
    selectedChecks.size + selectedReviews.size + selectedComments.size,
  );
  const totalSelectedFeedbackCount = $derived(selectedRemoteCount + prComments.length);
  const hasRemoteFeedbackItems = $derived(
    Boolean(
      detail &&
        (detail.checks.length > 0 || displayedReviews.length > 0 || detail.comments.length > 0),
    ),
  );

  function addPrComment(input: Omit<AddReviewCommentInput, "scopeKey">) {
    reviewCommentsStore.add({ ...input, scopeKey: reviewScopeKey });
  }

  function removePrComment(id: string) {
    reviewCommentsStore.remove(reviewScopeKey, id);
  }

  async function sendPrCommentsToAgent(target: "terminal" | "mavi") {
    if (totalSelectedFeedbackCount === 0 || sendingComments) return;
    sendingComments = true;
    try {
      const deps = {
        sendToTerminal: (text: string, checkout?: string) => sendToAgentFromPage(text, checkout),
        sendToMavi: (text: string) => composeMaviThread(text),
      };
      const res =
        selectedRemoteCount > 0 && detail
          ? await dispatchPromptToAgent(
              formatPrFeedbackForAgent({
                prNumber: number,
                prTitle: detail.title,
                headRef: detail.head_ref,
                baseRef: detail.base_ref,
                checks: detail.checks.filter((_, idx) => selectedChecks.has(idx)),
                reviews: displayedReviews.filter((_, idx) => selectedReviews.has(idx)),
                comments: detail.comments.filter((_, idx) => selectedComments.has(idx)),
                localComments: prComments,
              }),
              { target, checkout: repoPath },
              deps,
            )
          : await dispatchReviewCommentsToAgent(
              prComments,
              { target, checkout: repoPath, prNumber: number },
              deps,
            );
      if (res.sent) {
        const count = totalSelectedFeedbackCount;
        const noun = selectedRemoteCount > 0 ? "feedback item" : "review comment";
        toastStore.success(
          target === "mavi"
            ? `Opened Mavi composer with ${count} ${noun}${count === 1 ? "" : "s"}.`
            : `Sent ${count} ${noun}${count === 1 ? "" : "s"} to agent.`,
        );
      }
    } finally {
      sendingComments = false;
    }
  }

  function checkToneClass(check: PullRequestDetail["checks"][number]): string {
    if (isCheckFailing(check)) return "text-danger";
    if (isCheckPassing(check)) return "text-ok";
    return "text-warn";
  }

  function reviewChipTone(state: string): "ok" | "danger" | "neutral" {
    const upper = state.toUpperCase();
    if (upper === "APPROVED") return "ok";
    if (upper === "CHANGES_REQUESTED") return "danger";
    return "neutral";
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
        {#if totalSelectedFeedbackCount > 0}
          <div class="flex flex-wrap items-center gap-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-1.5 text-micro" data-testid="pr-review-comments-bar">
            <span class="gp-chip" data-tone="accent" data-testid="pr-review-comments-count">
              {#if selectedRemoteCount > 0 && prComments.length > 0}
                {selectedRemoteCount} remote + {prComments.length} local selected
              {:else if selectedRemoteCount > 0}
                {selectedRemoteCount} remote item{selectedRemoteCount === 1 ? "" : "s"} selected
              {:else}
                {prComments.length} comment{prComments.length === 1 ? "" : "s"} anchored
              {/if}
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
              Send {totalSelectedFeedbackCount} {selectedRemoteCount > 0 ? "item" : "review comment"}{totalSelectedFeedbackCount === 1 ? "" : "s"} to agent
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
              onclick={clearAllSelectedFeedback}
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

    {#if hasRemoteFeedbackItems || prComments.length > 0}
      <div class="flex flex-wrap items-center gap-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-1.5 text-micro" data-testid="pr-remote-handoff-bar">
        <span class="gp-chip" data-tone="accent" data-testid="pr-remote-handoff-count">
          {#if totalSelectedFeedbackCount > 0}
            {totalSelectedFeedbackCount} selected for handoff
          {:else}
            Select checks, reviews, or comments to hand off
          {/if}
        </span>
        <button
          type="button"
          class="gp-btn"
          data-variant="primary"
          data-size="sm"
          disabled={sendingComments || totalSelectedFeedbackCount === 0}
          data-testid="pr-overview-send-agent"
          onclick={() => void sendPrCommentsToAgent("terminal")}
        >
          Send to agent
        </button>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={sendingComments || totalSelectedFeedbackCount === 0}
          data-testid="pr-overview-send-mavi"
          onclick={() => void sendPrCommentsToAgent("mavi")}
        >
          Send to Mavi
        </button>
        {#if totalSelectedFeedbackCount > 0}
          <button
            type="button"
            class="gp-btn ml-auto"
            data-variant="ghost"
            data-size="sm"
            onclick={clearAllSelectedFeedback}
          >
            Clear
          </button>
        {/if}
      </div>
    {/if}

    {#if detail.checks.length > 0}
      <div class="space-y-1.5" data-testid="pr-checks-list">
        <div class="gp-label">Checks ({detail.checks.length})</div>
        <div class="space-y-1">
          {#each detail.checks as check, idx (`${check.name}:${check.workflow_name}:${idx}`)}
            <div class="flex items-center justify-between gap-2 rounded-lg border border-edge bg-surface/60 px-2.5 py-1.5">
              <label class="flex items-center gap-2 min-w-0 flex-1 cursor-pointer">
                <Checkbox
                  ariaLabel={`Include check ${check.name}`}
                  checked={selectedChecks.has(idx)}
                  onchange={(next) => toggleSetIndex(selectedChecks, idx, next)}
                />
                <span class="truncate text-textPrimary font-mono text-meta">{check.name}</span>
                {#if check.workflow_name}
                  <span class="text-micro text-textMuted truncate">· {check.workflow_name}</span>
                {/if}
              </label>
              <div class="flex items-center gap-1.5 shrink-0">
                <span class="font-mono text-micro {checkToneClass(check)}">{checkVerdictLabel(check)}</span>
                {#if check.details_url}
                  <button
                    type="button"
                    class="gp-icon-btn"
                    title="Open check details on GitHub"
                    aria-label={`Open ${check.name} on GitHub`}
                    onclick={() => void openExternal(check.details_url)}
                  >
                    <ExternalLink size={12} />
                  </button>
                {/if}
              </div>
            </div>
          {/each}
        </div>
      </div>
    {/if}

    {#if displayedReviews.length > 0}
      <div class="space-y-1.5" data-testid="pr-reviews-list">
        <div class="gp-label">Reviews ({displayedReviews.length})</div>
        <div class="space-y-1.5">
          {#each displayedReviews as rev, idx (`${rev.author}:${rev.submitted_at}:${idx}`)}
            <div class="rounded-lg border border-edge bg-surface/60 px-2.5 py-2 space-y-1">
              <div class="flex items-center justify-between gap-2">
                <label class="flex items-center gap-2 min-w-0 cursor-pointer">
                  <Checkbox
                    ariaLabel={`Include review by ${rev.author || "unknown"}`}
                    checked={selectedReviews.has(idx)}
                    onchange={(next) => toggleSetIndex(selectedReviews, idx, next)}
                  />
                  <span class="font-mono text-meta text-textPrimary truncate">@{rev.author || "unknown"}</span>
                  <span class="gp-chip" data-tone={reviewChipTone(rev.state)}>{reviewStateLabel(rev.state)}</span>
                </label>
                {#if rev.url}
                  <button
                    type="button"
                    class="gp-icon-btn shrink-0"
                    title="Open review on GitHub"
                    aria-label={`Open review by ${rev.author || "unknown"} on GitHub`}
                    onclick={() => void openExternal(rev.url)}
                  >
                    <ExternalLink size={12} />
                  </button>
                {/if}
              </div>
              {#if rev.body.trim()}
                <div class="pl-6 max-h-32 overflow-auto whitespace-pre-wrap text-textPrimary/90 font-sans leading-relaxed">{rev.body}</div>
              {/if}
            </div>
          {/each}
        </div>
      </div>
    {/if}

    {#if detail.comments.length > 0}
      <div class="space-y-1.5" data-testid="pr-comments-list">
        <div class="gp-label">Comments ({detail.comments.length})</div>
        <div class="space-y-1.5">
          {#each detail.comments as comment, idx (`${comment.author}:${comment.created_at}:${idx}`)}
            <div class="rounded-lg border border-edge bg-surface/60 px-2.5 py-2 space-y-1">
              <div class="flex items-center justify-between gap-2">
                <label class="flex items-center gap-2 min-w-0 cursor-pointer">
                  <Checkbox
                    ariaLabel={`Include comment by ${comment.author || "unknown"}`}
                    checked={selectedComments.has(idx)}
                    onchange={(next) => toggleSetIndex(selectedComments, idx, next)}
                  />
                  <span class="font-mono text-meta text-textPrimary truncate">@{comment.author || "unknown"}</span>
                </label>
                {#if comment.url}
                  <button
                    type="button"
                    class="gp-icon-btn shrink-0"
                    title="Open comment on GitHub"
                    aria-label={`Open comment by ${comment.author || "unknown"} on GitHub`}
                    onclick={() => void openExternal(comment.url)}
                  >
                    <ExternalLink size={12} />
                  </button>
                {/if}
              </div>
              {#if comment.body.trim()}
                <div class="pl-6 max-h-32 overflow-auto whitespace-pre-wrap text-textPrimary/90 font-sans leading-relaxed">{comment.body}</div>
              {/if}
            </div>
          {/each}
        </div>
      </div>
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
