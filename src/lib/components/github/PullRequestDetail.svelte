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
    PrCheckItem,
    PrMergeMethod,
    PrReviewVerdict,
    PullRequestDetail,
    PullRequestDiff,
    WorkflowRunFailedLog,
  } from "../../github/types";
  import {
    checkBucketLabel,
    checkBucketTone,
    formatByteSize,
    formatCheckCountsLabel,
    formatCheckCountsTooltip,
    sortPrChecks,
  } from "../../github/prChecks";
  import { openExternal } from "../../desktop/openExternal";
  import { copyText } from "../../desktop/clipboard";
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
  let activeTab = $state<"overview" | "files" | "checks">("overview");
  let diff = $state<PullRequestDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);
  let diffGuard: AsyncGuard | null = null;
  let loadedDiffKey = "";
  let sendingComments = $state(false);

  // On-demand failed workflow run logs: fetched strictly on user click,
  // cached per `${repoPath}:${runId}` while this PR card stays open, and
  // cancelled via `logGuard` on PR switch or card collapse.
  let expandedCheckKey = $state<string | null>(null);
  let loadingLogKey = $state<string | null>(null);
  let logCache = $state<Record<string, WorkflowRunFailedLog>>({});
  let logErrors = $state<Record<string, string>>({});
  let logGuard: AsyncGuard | null = null;

  const sortedChecks = $derived(sortPrChecks(detail?.checks ?? []));
  const failedCheckCount = $derived(
    detail?.check_counts?.failed ?? sortedChecks.filter((c) => c.bucket === "failure").length,
  );
  const totalCheckCount = $derived(detail?.check_counts?.total ?? sortedChecks.length);

  function checkRowKey(check: PrCheckItem, index: number): string {
    return `${check.run_id ?? "ext"}:${check.name}:${check.details_url}:${index}`;
  }

  function runLogCacheKey(runId: number): string {
    return `${repoPath}:${runId}`;
  }

  async function loadFailedLogs(runId: number, force = false) {
    const cacheKey = runLogCacheKey(runId);
    if (!force && logCache[cacheKey]) return;
    logGuard?.cancel();
    const guard = createAsyncGuard();
    logGuard = guard;
    loadingLogKey = cacheKey;
    if (logErrors[cacheKey]) {
      const nextErrors = { ...logErrors };
      delete nextErrors[cacheKey];
      logErrors = nextErrors;
    }
    try {
      const payload = await invoke<WorkflowRunFailedLog>("cmd_github_run_failed_logs", {
        repoPath,
        runId,
      });
      if (guard.isLive()) {
        logCache = { ...logCache, [cacheKey]: payload };
      }
    } catch (error) {
      if (guard.isLive()) {
        logErrors = {
          ...logErrors,
          [cacheKey]: failure("load", `failed logs for run #${runId}`, error),
        };
      }
    } finally {
      if (guard.isLive() && loadingLogKey === cacheKey) {
        loadingLogKey = null;
      }
    }
  }

  function toggleFailedLogs(check: PrCheckItem, index: number) {
    if (check.run_id === null) return;
    const rowKey = checkRowKey(check, index);
    if (expandedCheckKey === rowKey) {
      expandedCheckKey = null;
      return;
    }
    expandedCheckKey = rowKey;
    void loadFailedLogs(check.run_id);
  }

  async function copyFailedLog(logText: string) {
    const copied = await copyText(logText);
    if (copied) {
      toastStore.success("Copied failed job logs to clipboard.");
    } else {
      toastStore.error("Couldn't copy failed job logs to clipboard.");
    }
  }

  async function openCheckExternal(url: string) {
    if (!url) return;
    try {
      await openExternal(url);
    } catch (error) {
      actionError = failure("open", "the check on GitHub", error);
    }
  }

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

  function selectTab(tab: "overview" | "files" | "checks") {
    activeTab = tab;
    if (tab === "files") void loadDiff();
  }

  $effect(() => {
    void `${repoPath}:${number}`;
    diffGuard?.cancel();
    logGuard?.cancel();
    activeTab = "overview";
    diff = null;
    diffLoading = false;
    diffError = null;
    loadedDiffKey = "";
    expandedCheckKey = null;
    loadingLogKey = null;
    logCache = {};
    logErrors = {};
    return () => {
      diffGuard?.cancel();
      logGuard?.cancel();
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
      <span title={formatCheckCountsTooltip(detail.check_counts) || `CI ${detail.ci_status}`}>
        {formatCheckCountsLabel(detail.ci_status, detail.check_counts)}
      </span>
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
        <span class="inline-flex items-center gap-1">
          <span>Checks{#if totalCheckCount > 0}&nbsp;({totalCheckCount}){/if}</span>
          {#if failedCheckCount > 0}
            <span class="gp-chip" data-tone="danger" data-testid="pr-checks-fail-badge">{failedCheckCount}</span>
          {/if}
        </span>
      </button>
    </div>
    {#if activeTab === "checks"}
      <div class="space-y-2" data-testid="pr-checks-panel">
        {#if detail.check_counts && detail.check_counts.total > 0}
          <div class="flex flex-wrap items-center gap-2 text-meta text-textMuted font-mono" data-testid="pr-checks-summary">
            <span>{detail.check_counts.total} total</span>
            {#if detail.check_counts.failed > 0}
              <span class="text-danger">{detail.check_counts.failed} failed</span>
            {/if}
            {#if detail.check_counts.pending > 0}
              <span class="text-warn">{detail.check_counts.pending} pending</span>
            {/if}
            {#if detail.check_counts.passed > 0}
              <span class="text-ok">{detail.check_counts.passed} passed</span>
            {/if}
            {#if detail.check_counts.neutral > 0}
              <span>{detail.check_counts.neutral} skipped</span>
            {/if}
          </div>
        {/if}
        {#if sortedChecks.length === 0}
          <div class="text-textMuted italic" data-testid="pr-checks-empty">No checks reported for this pull request.</div>
        {:else}
          <div class="space-y-1.5">
            {#each sortedChecks as check, idx (checkRowKey(check, idx))}
              {@const rowKey = checkRowKey(check, idx)}
              {@const isExpanded = expandedCheckKey === rowKey}
              {@const cacheKey = check.run_id !== null ? runLogCacheKey(check.run_id) : null}
              {@const logPayload = cacheKey ? logCache[cacheKey] : undefined}
              {@const logErr = cacheKey ? logErrors[cacheKey] : undefined}
              {@const logLoading = cacheKey !== null && loadingLogKey === cacheKey}
              <div class="rounded-lg border border-edge bg-surface/60 p-2 space-y-2" data-testid="pr-check-row" data-bucket={check.bucket}>
                <div class="flex items-center justify-between gap-2 flex-wrap">
                  <div class="min-w-0 flex items-center gap-2 flex-wrap">
                    <span class="gp-chip shrink-0" data-tone={checkBucketTone(check.bucket)}>
                      {checkBucketLabel(check)}
                    </span>
                    <span class="font-medium text-textPrimary truncate">{check.name}</span>
                    {#if check.workflow_name}
                      <span class="text-meta text-textMuted font-mono truncate">{check.workflow_name}</span>
                    {/if}
                  </div>
                  <div class="flex items-center gap-1.5 shrink-0">
                    {#if check.bucket === "failure" && check.run_id !== null}
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        data-testid="pr-check-view-logs"
                        aria-expanded={isExpanded}
                        onclick={() => toggleFailedLogs(check, idx)}
                      >
                        {isExpanded ? "Hide failed logs" : "View failed logs"}
                      </button>
                    {/if}
                    {#if check.details_url}
                      <button
                        type="button"
                        class="gp-btn"
                        data-variant="ghost"
                        data-size="sm"
                        data-testid="pr-check-open-github"
                        onclick={() => void openCheckExternal(check.details_url)}
                      >
                        Open on GitHub
                      </button>
                    {/if}
                  </div>
                </div>
                {#if isExpanded && check.run_id !== null}
                  <div class="rounded-lg border border-edge bg-background/80 p-2 space-y-2" data-testid="pr-check-log-panel">
                    {#if logLoading && !logPayload}
                      <Skeleton variant="text" count={3} />
                    {:else if logErr}
                      <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
                        <span class="min-w-0 flex-1">{logErr}</span>
                        <button
                          type="button"
                          class="gp-btn shrink-0"
                          data-size="sm"
                          onclick={() => void loadFailedLogs(check.run_id!, true)}
                        >
                          Try again
                        </button>
                      </div>
                    {:else if logPayload}
                      <div class="flex items-center justify-between gap-2 flex-wrap text-meta text-textMuted font-mono">
                        <span>
                          Run #{logPayload.run_id}
                          {#if logPayload.truncated}
                            <span class="ml-2 text-warn" data-testid="pr-check-log-truncated">
                              Truncated: showing tail of {formatByteSize(logPayload.total_bytes)}
                            </span>
                          {/if}
                        </span>
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          data-testid="pr-check-copy-logs"
                          disabled={!logPayload.log}
                          onclick={() => void copyFailedLog(logPayload.log)}
                        >
                          Copy logs
                        </button>
                      </div>
                      {#if logPayload.log.trim()}
                        <pre class="max-h-72 overflow-auto rounded border border-edge bg-background p-2 font-mono text-micro text-textPrimary whitespace-pre-wrap break-all" data-testid="pr-check-log-output">{logPayload.log}</pre>
                      {:else}
                        <div class="text-textMuted italic">No failed log output returned for this workflow run.</div>
                      {/if}
                    {/if}
                  </div>
                {/if}
              </div>
            {/each}
          </div>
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
