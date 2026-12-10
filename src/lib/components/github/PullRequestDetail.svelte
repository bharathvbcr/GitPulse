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
    PullRequestCheck,
    PullRequestDetail,
    PullRequestDiff,
    PullRequestReviewThread,
    PullRequestReviewThreadsReport,
    RunFailedLogSnippet,
  } from "../../github/types";
  import { shortHash } from "../../format";
  import UnifiedPatchView from "../UnifiedPatchView.svelte";
  import {
    dispatchCiFailureToAgent,
    dispatchGitHubReviewThreadsToAgent,
    dispatchReviewCommentsToAgent,
    formatThreadLocation,
    reviewCommentsStore,
    type AddReviewCommentInput,
  } from "../../diff/reviewComments";
  import { sendToAgentFromPage } from "../../terminal/sendFromPage";
  import { composeMaviThread } from "../../mavi/navigate";
  import { toastStore } from "../../stores/toastStore";
  import { openExternal as openExternalUrl } from "../../desktop/openExternal";
  import { ExternalLink } from "@lucide/svelte";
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

  let threadsReport = $state<PullRequestReviewThreadsReport | null>(null);
  let threadsLoading = $state(false);
  let threadsError = $state<string | null>(null);
  let threadsGuard: AsyncGuard | null = null;
  let loadedThreadsKey = "";
  let unresolvedOnly = $state(true);
  let sendingThreads = $state(false);
  let resolvingThreadId = $state<string | null>(null);
  let fixingCheckKey = $state<string | null>(null);
  let checkLogError = $state<{
    key: string;
    check: PullRequestCheck;
    target: "terminal" | "mavi";
    message: string;
  } | null>(null);

  const checks = $derived(detail?.checks ?? []);
  const failingChecks = $derived(checks.filter((c) => c.state === "failed"));
  const allThreads = $derived(threadsReport?.threads ?? []);
  const unresolvedThreads = $derived(allThreads.filter((t) => !t.is_resolved));
  const visibleThreads = $derived(unresolvedOnly ? unresolvedThreads : allThreads);

  const reviewScopeKey = $derived(`pr:${repoPath}:${number}:${detail?.head_oid ?? ""}`);
  const prComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);

  function checkTone(state: string): "danger" | "ok" | "warn" | "neutral" {
    if (state === "failed") return "danger";
    if (state === "passed") return "ok";
    if (state === "pending") return "warn";
    return "neutral";
  }

  function checkStateLabel(check: PullRequestCheck): string {
    if (check.conclusion) return check.conclusion.toLowerCase().replace(/_/g, " ");
    if (check.raw_status) return check.raw_status.toLowerCase().replace(/_/g, " ");
    return check.state;
  }

  async function openExternal(url: string) {
    if (!url) return;
    try {
      await openExternalUrl(url);
    } catch (error) {
      actionError = failure("open", "the check link", error);
    }
  }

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

  async function loadThreads(force = false) {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (!force && loadedThreadsKey === key && threadsReport !== null) return;
    threadsGuard?.cancel();
    const guard = createAsyncGuard();
    threadsGuard = guard;
    threadsLoading = true;
    threadsError = null;
    try {
      const next = await invoke<PullRequestReviewThreadsReport>("cmd_github_pr_review_threads", {
        repoPath,
        number,
      });
      if (guard.isLive()) {
        threadsReport = next;
        loadedThreadsKey = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
      }
    } catch (error) {
      if (guard.isLive()) threadsError = failure("load", `#${number} review threads`, error);
    } finally {
      if (guard.isLive()) threadsLoading = false;
    }
  }

  async function sendThreadsToAgent(threads: readonly PullRequestReviewThread[], target: "terminal" | "mavi") {
    if (threads.length === 0 || sendingThreads) return;
    sendingThreads = true;
    try {
      const res = await dispatchGitHubReviewThreadsToAgent(
        threads,
        { target, checkout: repoPath, prNumber: number, prTitle: detail?.title },
        {
          sendToTerminal: (text, checkout) => sendToAgentFromPage(text, checkout),
          sendToMavi: (text) => composeMaviThread(text),
        },
      );
      if (res.sent) {
        const count = threads.length;
        toastStore.success(
          target === "mavi"
            ? `Opened Mavi composer with ${count} review thread${count === 1 ? "" : "s"}.`
            : `Sent ${count} review thread${count === 1 ? "" : "s"} to agent.`,
        );
      }
    } finally {
      sendingThreads = false;
    }
  }

  async function resolveThread(thread: PullRequestReviewThread) {
    if (busy || locked || resolvingThreadId !== null) return;
    resolvingThreadId = thread.id;
    actionError = null;
    try {
      const result = await confirmAndRunPrAction(
        repoPath,
        { kind: "resolve_thread", number, thread_id: thread.id },
        slug,
        { pr: detail, threadLabel: formatThreadLocation(thread) },
      );
      if (!result) return;
      onChanged(withVerdict(result.output || `Resolved review thread at ${formatThreadLocation(thread)}.`, result.policy));
      await loadThreads(true);
    } catch (error) {
      actionError = failure("resolve", "the review thread", error);
    } finally {
      resolvingThreadId = null;
    }
  }

  async function handoffFailingCheck(check: PullRequestCheck, target: "terminal" | "mavi") {
    const key = `${check.name}:${check.run_id ?? 0}:${target}`;
    if (fixingCheckKey !== null) return;
    fixingCheckKey = key;
    checkLogError = null;
    try {
      let snippet: RunFailedLogSnippet | null = null;
      if (check.run_id && check.run_id > 0) {
        snippet = await invoke<RunFailedLogSnippet>("cmd_github_run_failed_log", {
          repoPath,
          runId: check.run_id,
        });
      }
      const res = await dispatchCiFailureToAgent(
        {
          runId: check.run_id ?? null,
          workflowName: check.workflow_name,
          checkName: check.name,
          branch: detail?.head_ref,
          prNumber: number,
          url: check.details_url,
          snippet,
        },
        { target, checkout: repoPath },
        {
          sendToTerminal: (text, checkout) => sendToAgentFromPage(text, checkout),
          sendToMavi: (text) => composeMaviThread(text),
        },
      );
      if (res.sent) {
        const suffix = snippet?.truncated ? " (log snippet truncated)" : "";
        toastStore.success(
          target === "mavi"
            ? `Opened Mavi composer for failing check “${check.name}”${suffix}.`
            : `Sent failing check “${check.name}” to agent${suffix}.`,
        );
      }
    } catch (error) {
      checkLogError = {
        key,
        check,
        target,
        message: failure("fetch failed logs for", check.name, error),
      };
    } finally {
      fixingCheckKey = null;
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
    if (tab === "checks") void loadThreads();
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
    threadsError = null;
    loadedThreadsKey = "";
    checkLogError = null;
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
    if (activeTab === "checks" && detail && loadedThreadsKey !== "" && loadedThreadsKey !== key && !threadsLoading && !threadsError) {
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
        class="gp-seg-btn px-2! text-micro inline-flex items-center gap-1"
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
        <span>Checks &amp; Threads</span>
        {#if failingChecks.length > 0}
          <span class="gp-chip" data-kind="count" data-tone="danger" title="{failingChecks.length} failing check{failingChecks.length === 1 ? '' : 's'}">
            {failingChecks.length}
          </span>
        {/if}
        {#if unresolvedThreads.length > 0}
          <span class="gp-chip" data-kind="count" data-tone="warn" title="{unresolvedThreads.length} unresolved thread{unresolvedThreads.length === 1 ? '' : 's'}">
            {unresolvedThreads.length}
          </span>
        {/if}
      </button>
    </div>
    {#if activeTab === "checks"}
      <div class="space-y-3" data-testid="pr-checks-threads-panel">
        <div class="space-y-1.5">
          <div class="flex items-center justify-between gap-2">
            <div class="flex items-center gap-1.5">
              <span class="gp-label">Checks</span>
              <span class="gp-chip" data-kind="count" data-tone="neutral">{checks.length}</span>
              {#if failingChecks.length > 0}
                <span class="gp-chip" data-tone="danger">{failingChecks.length} failing</span>
              {/if}
            </div>
          </div>
          {#if checkLogError}
            <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
              <span class="min-w-0 flex-1">{checkLogError.message}</span>
              <button
                type="button"
                class="gp-btn shrink-0"
                data-size="sm"
                onclick={() => checkLogError && void handoffFailingCheck(checkLogError.check, checkLogError.target)}
              >
                Try again
              </button>
            </div>
          {/if}
          {#if checks.length === 0}
            <div class="text-meta text-textMuted">No status checks reported for this pull request.</div>
          {:else}
            <div class="space-y-1">
              {#each checks as check, idx (`${check.name}:${check.run_id ?? idx}`)}
                <div class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-edge bg-surface px-2.5 py-1.5" data-testid="pr-check-row">
                  <div class="min-w-0 flex-1">
                    <div class="flex items-center gap-2">
                      <span class="gp-chip shrink-0" data-tone={checkTone(check.state)}>{checkStateLabel(check)}</span>
                      <span class="truncate font-medium text-textPrimary">{check.name}</span>
                      {#if check.workflow_name && check.workflow_name !== check.name}
                        <span class="truncate text-meta text-textMuted font-mono">{check.workflow_name}</span>
                      {/if}
                    </div>
                  </div>
                  <div class="flex items-center gap-1 shrink-0">
                    {#if check.state === "failed"}
                      <button
                        type="button"
                        class="gp-btn"
                        data-variant="primary"
                        data-size="sm"
                        disabled={fixingCheckKey !== null}
                        data-testid="pr-check-fix-agent"
                        onclick={() => void handoffFailingCheck(check, "terminal")}
                      >
                        {fixingCheckKey === `${check.name}:${check.run_id ?? 0}:terminal` ? "Fetching…" : "Fix in agent"}
                      </button>
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        disabled={fixingCheckKey !== null}
                        data-testid="pr-check-fix-mavi"
                        onclick={() => void handoffFailingCheck(check, "mavi")}
                      >
                        {fixingCheckKey === `${check.name}:${check.run_id ?? 0}:mavi` ? "Fetching…" : "Send to Mavi"}
                      </button>
                    {/if}
                    {#if check.details_url}
                      <button
                        type="button"
                        class="gp-icon-btn"
                        title="Open check on GitHub"
                        aria-label={`Open check ${check.name} on GitHub`}
                        onclick={() => void openExternal(check.details_url)}
                      >
                        <ExternalLink size={13} />
                      </button>
                    {/if}
                  </div>
                </div>
              {/each}
            </div>
          {/if}
        </div>

        <div class="space-y-1.5">
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="flex items-center gap-1.5">
              <span class="gp-label">Review threads</span>
              {#if threadsReport}
                <span class="gp-chip" data-kind="count" data-tone={unresolvedThreads.length > 0 ? "warn" : "neutral"}>
                  {unresolvedThreads.length} unresolved
                </span>
                {#if allThreads.length !== unresolvedThreads.length}
                  <span class="gp-chip" data-kind="count" data-tone="neutral">{allThreads.length} total</span>
                {/if}
              {/if}
            </div>
            <div class="flex items-center gap-1.5">
              {#if threadsReport && allThreads.length > 0}
                <button
                  type="button"
                  class="gp-chip cursor-pointer"
                  data-tone={unresolvedOnly ? "accent" : "neutral"}
                  aria-pressed={unresolvedOnly}
                  data-testid="pr-threads-unresolved-filter"
                  onclick={() => (unresolvedOnly = !unresolvedOnly)}
                >
                  Unresolved only
                </button>
              {/if}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                disabled={threadsLoading}
                onclick={() => void loadThreads(true)}
              >
                {threadsLoading ? "Loading…" : "Refresh"}
              </button>
            </div>
          </div>

          {#if threadsLoading && !threadsReport}
            <Skeleton variant="text" count={3} />
          {:else if threadsError}
            <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
              <span class="min-w-0 flex-1">{threadsError}</span>
              <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadThreads(true)}>Try again</button>
            </div>
          {:else if threadsReport}
            {#if unresolvedThreads.length > 0}
              <div class="flex flex-wrap items-center gap-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-1.5 text-micro" data-testid="pr-threads-bulk-bar">
                <span class="gp-chip" data-tone="accent">
                  {unresolvedThreads.length} unresolved thread{unresolvedThreads.length === 1 ? "" : "s"}
                </span>
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="primary"
                  data-size="sm"
                  disabled={sendingThreads}
                  data-testid="pr-send-unresolved-threads"
                  onclick={() => void sendThreadsToAgent(unresolvedThreads, "terminal")}
                >
                  Send unresolved threads to agent
                </button>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={sendingThreads}
                  data-testid="pr-send-unresolved-threads-mavi"
                  onclick={() => void sendThreadsToAgent(unresolvedThreads, "mavi")}
                >
                  Send to Mavi
                </button>
              </div>
            {/if}

            {#if visibleThreads.length === 0}
              <div class="flex items-center justify-between gap-2 text-meta text-textMuted">
                <span>{allThreads.length === 0 ? "No review threads on this pull request." : "All review threads are resolved."}</span>
                {#if allThreads.length > 0 && unresolvedOnly}
                  <button type="button" class="gp-btn" data-size="sm" onclick={() => (unresolvedOnly = false)}>Show all</button>
                {/if}
              </div>
            {:else}
              <div class="space-y-2">
                {#each visibleThreads as thread (thread.id)}
                  <div class="rounded-lg border border-edge bg-surface p-2.5 space-y-2" data-testid="pr-review-thread-card">
                    <div class="flex flex-wrap items-center justify-between gap-2">
                      <div class="flex flex-wrap items-center gap-1.5 min-w-0">
                        <span class="font-mono text-meta text-textPrimary truncate">{formatThreadLocation(thread)}</span>
                        {#if thread.is_resolved}
                          <span class="gp-chip" data-tone="ok">resolved</span>
                        {/if}
                        {#if thread.is_outdated}
                          <span class="gp-chip" data-tone="neutral">outdated</span>
                        {/if}
                      </div>
                      <div class="flex flex-wrap items-center gap-1 shrink-0">
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          disabled={sendingThreads}
                          data-testid="pr-thread-send-agent"
                          onclick={() => void sendThreadsToAgent([thread], "terminal")}
                        >
                          Send to agent
                        </button>
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          disabled={sendingThreads}
                          data-testid="pr-thread-send-mavi"
                          onclick={() => void sendThreadsToAgent([thread], "mavi")}
                        >
                          Send to Mavi
                        </button>
                        {#if !thread.is_resolved && open}
                          <button
                            type="button"
                            class="gp-btn"
                            data-size="sm"
                            disabled={busy || locked || resolvingThreadId !== null}
                            data-testid="pr-thread-resolve"
                            onclick={() => void resolveThread(thread)}
                          >
                            {resolvingThreadId === thread.id ? "Resolving…" : "Resolve thread"}
                          </button>
                        {/if}
                      </div>
                    </div>
                    <div class="space-y-1.5">
                      {#each thread.comments as comment, cidx (comment.id || cidx)}
                        <div class="rounded-md bg-background/60 px-2 py-1.5 space-y-0.5">
                          <div class="text-meta font-mono text-textMuted">@{comment.author || "reviewer"}</div>
                          <div class="max-h-40 overflow-auto whitespace-pre-wrap text-textPrimary/90 font-sans leading-relaxed">{comment.body}</div>
                        </div>
                      {/each}
                    </div>
                  </div>
                {/each}
              </div>
            {/if}

            {#if threadsReport.truncated}
              <div class="text-meta text-warn">Showing the first {allThreads.length} review threads; more exist on GitHub.</div>
            {/if}
          {/if}
        </div>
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
