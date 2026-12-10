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
    toInlineReviewComments,
    withVerdict,
  } from "../../github/prActions";
  import type {
    PrMergeMethod,
    PrReviewVerdict,
    PullRequestDetail,
    PullRequestDiff,
    PullRequestFileDiff,
    PullRequestThreads,
  } from "../../github/types";
  import { openExternal } from "../../desktop/openExternal";
  import { ExternalLink } from "@lucide/svelte";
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
  let activeTab = $state<"overview" | "discussion" | "checks" | "files">("overview");
  let diff = $state<PullRequestDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);
  let diffGuard: AsyncGuard | null = null;
  let loadedDiffKey = "";
  let sendingComments = $state(false);

  let threads = $state<PullRequestThreads | null>(null);
  let threadsLoading = $state(false);
  let threadsError = $state<string | null>(null);
  let threadsGuard: AsyncGuard | null = null;
  let loadedThreadsKey = "";

  let loadedOmittedPatches = $state<Record<string, PullRequestFileDiff>>({});
  let loadingOmittedFiles = $state<Record<string, boolean>>({});
  let omittedFileErrors = $state<Record<string, string>>({});

  let publishOpen = $state(false);
  let inlineVerdict = $state<PrReviewVerdict>("comment");
  let inlineSummary = $state("");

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

  async function publishInlineReview() {
    if (!detail || busy || locked || prComments.length === 0) return;
    busy = true;
    actionError = null;
    try {
      const result = await confirmAndRunPrAction(
        repoPath,
        {
          kind: "submit_review",
          input: {
            number,
            verdict: inlineVerdict,
            body: inlineSummary,
            head_oid: detail.head_oid,
            comments: toInlineReviewComments(prComments),
          },
        },
        slug,
        { pr: detail },
      );
      if (!result) return;
      reviewCommentsStore.clearScope(reviewScopeKey);
      inlineSummary = "";
      publishOpen = false;
      onChanged(
        `${result.output || "Review published."}${result.policy ? ` — ${verdictLabel(result.policy)}` : ""}`,
      );
      await load();
      void loadThreads(true);
    } catch (error) {
      actionError = failure("publish", "the inline review", error);
    } finally {
      busy = false;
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

  async function loadThreads(force = false) {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (!force && loadedThreadsKey === key && threads !== null) return;
    threadsGuard?.cancel();
    const guard = createAsyncGuard();
    threadsGuard = guard;
    threadsLoading = true;
    threadsError = null;
    try {
      const next = await invoke<PullRequestThreads>("cmd_github_pr_threads", { repoPath, number });
      if (guard.isLive()) {
        threads = next;
        loadedThreadsKey = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
      }
    } catch (error) {
      if (guard.isLive()) threadsError = failure("load", `#${number} discussion`, error);
    } finally {
      if (guard.isLive()) threadsLoading = false;
    }
  }

  async function loadOmittedFile(filePath: string) {
    if (loadingOmittedFiles[filePath]) return;
    const scopeAtStart = `${repoPath}:${number}`;
    loadingOmittedFiles = { ...loadingOmittedFiles, [filePath]: true };
    const { [filePath]: _, ...restErrors } = omittedFileErrors;
    omittedFileErrors = restErrors;
    try {
      const fileDiff = await invoke<PullRequestFileDiff>("cmd_github_pr_file_diff", {
        repoPath,
        number,
        filePath,
      });
      if (`${repoPath}:${number}` !== scopeAtStart) return;
      loadedOmittedPatches = { ...loadedOmittedPatches, [filePath]: fileDiff };
    } catch (error) {
      if (`${repoPath}:${number}` !== scopeAtStart) return;
      omittedFileErrors = {
        ...omittedFileErrors,
        [filePath]: failure("load", filePath, error),
      };
    } finally {
      if (`${repoPath}:${number}` === scopeAtStart) {
        const { [filePath]: __, ...restLoading } = loadingOmittedFiles;
        loadingOmittedFiles = restLoading;
      }
    }
  }

  function selectTab(tab: "overview" | "discussion" | "checks" | "files") {
    activeTab = tab;
    if (tab === "files") {
      void loadDiff();
      void loadThreads();
    } else if (tab === "discussion") {
      void loadThreads();
    }
  }

  function checkTone(status: string): string {
    switch (status) {
      case "success":
        return "ok";
      case "failure":
        return "danger";
      case "pending":
        return "warn";
      default:
        return "neutral";
    }
  }

  function reviewStateTone(state: string): string {
    switch (state.toUpperCase()) {
      case "APPROVED":
        return "ok";
      case "CHANGES_REQUESTED":
        return "danger";
      case "COMMENTED":
        return "accent";
      default:
        return "neutral";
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
    threads = null;
    threadsLoading = false;
    threadsError = null;
    loadedThreadsKey = "";
    loadedOmittedPatches = {};
    loadingOmittedFiles = {};
    omittedFileErrors = {};
    publishOpen = false;
    inlineSummary = "";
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
    if ((activeTab === "discussion" || activeTab === "files") && detail && loadedThreadsKey !== "" && loadedThreadsKey !== key && !threadsLoading && !threadsError) {
      void loadThreads();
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
        data-testid="pr-tab-overview"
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
        aria-selected={activeTab === "discussion"}
        data-active={activeTab === "discussion" ? "true" : "false"}
        data-testid="pr-tab-discussion"
        onclick={() => selectTab("discussion")}
      >
        {#if macos && activeTab === "discussion"}
          <span
            class="gp-liquid-selection gp-gpu"
            aria-hidden="true"
            in:receiveSelection={{ key: "pr-detail-view" }}
            out:sendSelection={{ key: "pr-detail-view" }}
          ></span>
        {/if}
        <span>Discussion</span>
      </button>
      <button
        type="button"
        role="tab"
        class="gp-seg-btn px-2! text-micro"
        aria-selected={activeTab === "checks"}
        data-active={activeTab === "checks" ? "true" : "false"}
        data-testid="pr-tab-checks"
        onclick={() => selectTab("checks")}
      >
        {#if macos && activeTab === "checks"}
          <span
            class="gp-liquid-selection gp-gpu"
            aria-hidden="true"
            in:receiveSelection={{ key: "pr-detail-view" }}
            out:sendSelection={{ key: "pr-detail-view" }}
          ></span>
        {/if}
        <span>Checks ({(detail.checks ?? []).length})</span>
      </button>
      <button
        type="button"
        role="tab"
        class="gp-seg-btn px-2! text-micro"
        aria-selected={activeTab === "files"}
        data-active={activeTab === "files" ? "true" : "false"}
        data-testid="pr-tab-files"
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
    {#if activeTab === "discussion"}
      <div class="space-y-2.5" data-testid="pr-discussion-panel">
        {#if threadsLoading && !threads}
          <Skeleton variant="text" count={3} />
        {:else if threadsError}
          <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
            <span>{threadsError}</span>
            <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadThreads(true)}>Try again</button>
          </div>
        {:else if threads}
          {#if threads.truncated}
            <div class="gp-notice text-micro" data-tone="unknown">
              Showing the first page of discussion items; open on GitHub for the full history.
            </div>
          {/if}
          {#if threads.comments.length === 0 && threads.reviews.length === 0 && threads.review_threads.length === 0}
            <div class="text-textMuted italic">No comments or review threads yet.</div>
          {:else}
            {#if threads.comments.length > 0}
              <div class="space-y-1.5">
                <div class="text-micro font-medium text-textMuted uppercase tracking-wide">Comments ({threads.comments.length})</div>
                {#each threads.comments as comment (comment.id)}
                  <div class="rounded border border-border bg-background p-2 space-y-1">
                    <div class="flex items-center justify-between gap-2 text-micro text-textMuted">
                      <span class="font-medium text-textPrimary">{comment.author}</span>
                      <span class="flex items-center gap-1.5 font-mono">
                        {#if comment.created_at}<span>{comment.created_at.slice(0, 10)}</span>{/if}
                        {#if comment.url}
                          <button type="button" class="gp-icon-btn" data-size="sm" aria-label="Open comment on GitHub" onclick={() => void openExternal(comment.url)}>
                            <ExternalLink size={11} />
                          </button>
                        {/if}
                      </span>
                    </div>
                    <div class="whitespace-pre-wrap break-words text-textPrimary/90 font-sans">{comment.body}</div>
                  </div>
                {/each}
              </div>
            {/if}
            {#if threads.reviews.length > 0}
              <div class="space-y-1.5">
                <div class="text-micro font-medium text-textMuted uppercase tracking-wide">Reviews ({threads.reviews.length})</div>
                {#each threads.reviews as rev (rev.id)}
                  <div class="rounded border border-border bg-background p-2 space-y-1">
                    <div class="flex flex-wrap items-center justify-between gap-2 text-micro text-textMuted">
                      <span class="flex items-center gap-1.5">
                        <span class="font-medium text-textPrimary">{rev.author}</span>
                        <span class="gp-chip" data-tone={reviewStateTone(rev.state)}>{rev.state.toLowerCase().replace(/_/g, " ")}</span>
                      </span>
                      <span class="flex items-center gap-1.5 font-mono">
                        {#if rev.submitted_at}<span>{rev.submitted_at.slice(0, 10)}</span>{/if}
                        {#if rev.url}
                          <button type="button" class="gp-icon-btn" data-size="sm" aria-label="Open review on GitHub" onclick={() => void openExternal(rev.url)}>
                            <ExternalLink size={11} />
                          </button>
                        {/if}
                      </span>
                    </div>
                    {#if rev.body.trim()}
                      <div class="whitespace-pre-wrap break-words text-textPrimary/90 font-sans">{rev.body}</div>
                    {/if}
                  </div>
                {/each}
              </div>
            {/if}
            {#if threads.review_threads.length > 0}
              <div class="space-y-1.5">
                <div class="text-micro font-medium text-textMuted uppercase tracking-wide">Inline Review Threads ({threads.review_threads.length})</div>
                {#each threads.review_threads as thread (thread.id)}
                  <div class="rounded border border-border bg-background p-2 space-y-1.5">
                    <div class="flex flex-wrap items-center gap-1.5 text-micro font-mono text-textMuted">
                      <span class="text-textPrimary">{thread.path}:{thread.line ?? thread.original_line ?? "?"}</span>
                      <span class="gp-chip" data-tone="neutral">{thread.side}</span>
                      {#if thread.is_resolved}<span class="gp-chip" data-tone="ok">resolved</span>{/if}
                      {#if thread.is_outdated}<span class="gp-chip" data-tone="neutral">outdated</span>{/if}
                    </div>
                    {#each thread.comments as tc (tc.id)}
                      <div class="pl-2 border-l-2 border-border space-y-0.5">
                        <div class="flex items-center justify-between gap-2 text-micro text-textMuted">
                          <span class="font-medium text-textPrimary">{tc.author}</span>
                          {#if tc.url}
                            <button type="button" class="gp-icon-btn" data-size="sm" aria-label="Open inline comment on GitHub" onclick={() => void openExternal(tc.url)}>
                              <ExternalLink size={11} />
                            </button>
                          {/if}
                        </div>
                        <div class="whitespace-pre-wrap break-words text-textPrimary/90 font-sans">{tc.body}</div>
                      </div>
                    {/each}
                  </div>
                {/each}
              </div>
            {/if}
          {/if}
        {/if}
      </div>
    {:else if activeTab === "checks"}
      <div class="space-y-1.5" data-testid="pr-checks-panel">
        {#if (detail.checks ?? []).length === 0}
          <div class="text-textMuted italic">No CI checks reported for this pull request.</div>
        {:else}
          {#each detail.checks ?? [] as check, idx (`${idx}:${check.name}:${check.workflow}`)}
            <div class="flex flex-wrap items-center justify-between gap-2 rounded border border-border bg-background px-2.5 py-1.5 text-micro">
              <div class="flex items-center gap-2 min-w-0 flex-1">
                <span class="gp-chip shrink-0" data-tone={checkTone(check.status)}>{check.status}</span>
                <span class="font-medium text-textPrimary truncate">{check.name}</span>
                {#if check.workflow}
                  <span class="text-textMuted font-mono truncate">{check.workflow}</span>
                {/if}
              </div>
              <div class="flex items-center gap-2 shrink-0 font-mono text-textMuted">
                {#if check.conclusion}<span>{check.conclusion.toLowerCase().replace(/_/g, " ")}</span>{/if}
                {#if check.url}
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    onclick={() => void openExternal(check.url)}
                  >
                    <ExternalLink size={11} />
                    <span>Details</span>
                  </button>
                {/if}
              </div>
            </div>
          {/each}
        {/if}
      </div>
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
          <div class="space-y-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-1.5 text-micro" data-testid="pr-review-comments-bar">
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
                  disabled={busy || locked}
                  data-testid="pr-publish-review-toggle"
                  onclick={() => (publishOpen = !publishOpen)}
                >
                  Publish review to GitHub
                </button>
              {/if}
              <button
                type="button"
                class="gp-btn"
                data-variant={open ? undefined : "primary"}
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
            {#if open && publishOpen}
              <div class="space-y-1.5 pt-1 border-t border-accent/25" data-testid="pr-publish-review-form">
                <div class="flex flex-wrap items-center gap-2">
                  <label class="flex items-center gap-1.5 text-textMuted">
                    Verdict
                    <select
                      class="gp-select"
                      bind:value={inlineVerdict}
                      disabled={busy || locked}
                      aria-label="Inline review verdict for #{number}"
                    >
                      <option value="comment">Comment</option>
                      <option value="approve">Approve</option>
                      <option value="request_changes">Request changes</option>
                    </select>
                  </label>
                  <span class="font-mono text-textMuted">pinned to {shortHash(detail.head_oid)}</span>
                </div>
                <textarea
                  class="gp-field-multi w-full min-h-12 font-sans"
                  placeholder="Optional overall review summary…"
                  aria-label="Inline review summary for #{number}"
                  bind:value={inlineSummary}
                  disabled={busy || locked}
                ></textarea>
                <div class="flex items-center justify-end gap-1.5">
                  <button type="button" class="gp-btn" data-variant="ghost" data-size="sm" disabled={busy} onclick={() => (publishOpen = false)}>Cancel</button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    disabled={busy || locked}
                    data-testid="pr-publish-review-github"
                    onclick={() => void publishInlineReview()}
                  >
                    Publish {prComments.length} inline comment{prComments.length === 1 ? "" : "s"}…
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
          manifestFiles={detail.files ?? []}
          {loadedOmittedPatches}
          {loadingOmittedFiles}
          {omittedFileErrors}
          onLoadOmittedFile={loadOmittedFile}
          reviewThreads={threads?.review_threads ?? []}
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
