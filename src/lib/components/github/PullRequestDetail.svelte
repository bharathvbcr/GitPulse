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
    PullRequestTimelinePage,
  } from "../../github/types";
  import { shortHash } from "../../format";
  import UnifiedPatchView from "../UnifiedPatchView.svelte";
  import RunInspectorDrawer from "./RunInspectorDrawer.svelte";
  import { openExternal } from "../../desktop/openExternal";
  import { relativeAge } from "../../github/remoteFilter";
  import {
    filterTimelineItems,
    formatDuration,
    mergeTimelinePages,
    outcomeStatusLabel,
    outcomeTone,
    prTimelineCache,
    prTimelineCacheKey,
    reviewVerdictLabel,
    reviewVerdictTone,
    timelineFilterCounts,
    type TimelineFilter,
  } from "../../github/runInspector";
  import { ExternalLink, RefreshCw, Search } from "@lucide/svelte";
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
  let activeTab = $state<"overview" | "files" | "checks" | "timeline">("overview");
  let diff = $state<PullRequestDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);
  let diffGuard: AsyncGuard | null = null;
  let loadedDiffKey = "";
  let sendingComments = $state(false);

  let timeline = $state<PullRequestTimelinePage | null>(null);
  let timelineLoading = $state(false);
  let timelineLoadingMore = $state(false);
  let timelineError = $state<string | null>(null);
  let timelineFilter = $state<TimelineFilter>("all");
  let timelineGuard: AsyncGuard | null = null;
  let loadedTimelineKey = "";

  let inspectedCheck = $state<PullRequestCheck | null>(null);

  const failedChecksCount = $derived(
    (detail?.checks ?? []).filter((c) => c.outcome === "failed").length,
  );
  const inFlightChecksCount = $derived(
    (detail?.checks ?? []).filter((c) => c.outcome === "in_flight").length,
  );
  const passedChecksCount = $derived(
    (detail?.checks ?? []).filter((c) => c.outcome === "passed").length,
  );
  const firstFailedActionsCheck = $derived(
    (detail?.checks ?? []).find((c) => c.outcome === "failed" && c.run_id !== null) ?? null,
  );

  const timelineCounts = $derived(timelineFilterCounts(timeline?.items ?? []));
  const visibleTimelineItems = $derived(
    filterTimelineItems(timeline?.items ?? [], timelineFilter),
  );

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

  async function loadTimeline(options: { force?: boolean; append?: boolean } = {}) {
    const { force = false, append = false } = options;
    const headOid = detail?.head_oid ?? "";
    const key = prTimelineCacheKey(repoPath, number, headOid);
    if (!append) {
      if (!force) {
        const cached = prTimelineCache.get(key);
        if (cached) {
          timeline = cached;
          loadedTimelineKey = key;
          timelineError = null;
          return;
        }
      } else {
        prTimelineCache.delete(key);
      }
    }
    const cursor = append ? timeline?.end_cursor ?? null : null;
    if (append && !cursor) return;

    timelineGuard?.cancel();
    const guard = createAsyncGuard();
    timelineGuard = guard;
    if (append) {
      timelineLoadingMore = true;
    } else {
      timelineLoading = true;
    }
    timelineError = null;
    try {
      const next = await invoke<PullRequestTimelinePage>("cmd_github_pr_timeline", {
        repoPath,
        number,
        cursor,
        perPage: 30,
      });
      if (!guard.isLive()) return;
      const updated = append ? mergeTimelinePages(timeline, next) : next;
      timeline = updated;
      loadedTimelineKey = key;
      prTimelineCache.set(key, updated);
    } catch (error) {
      if (guard.isLive()) {
        timelineError = failure("load", `#${number} timeline`, error);
      }
    } finally {
      if (guard.isLive()) {
        timelineLoading = false;
        timelineLoadingMore = false;
      }
    }
  }

  function selectTab(tab: "overview" | "files" | "checks" | "timeline") {
    activeTab = tab;
    if (tab === "files") void loadDiff();
    if (tab === "timeline") void loadTimeline();
  }

  $effect(() => {
    void `${repoPath}:${number}`;
    diffGuard?.cancel();
    timelineGuard?.cancel();
    activeTab = "overview";
    diff = null;
    diffLoading = false;
    diffError = null;
    loadedDiffKey = "";
    timeline = null;
    timelineLoading = false;
    timelineLoadingMore = false;
    timelineError = null;
    timelineFilter = "all";
    loadedTimelineKey = "";
    inspectedCheck = null;
    return () => {
      diffGuard?.cancel();
      timelineGuard?.cancel();
    };
  });

  $effect(() => {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (activeTab === "files" && detail && loadedDiffKey !== "" && loadedDiffKey !== key && !diffLoading && !diffError) {
      void loadDiff();
    }
    const tlKey = prTimelineCacheKey(repoPath, number, detail?.head_oid ?? "");
    if (activeTab === "timeline" && detail && loadedTimelineKey !== "" && loadedTimelineKey !== tlKey && !timelineLoading && !timelineError) {
      void loadTimeline();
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
        <span>Checks ({detail.checks.length})</span>
      </button>
      <button
        type="button"
        role="tab"
        class="gp-seg-btn px-2! text-micro"
        aria-selected={activeTab === "timeline"}
        data-active={activeTab === "timeline" ? "true" : "false"}
        data-testid="pr-tab-timeline"
        onclick={() => selectTab("timeline")}
      >
        {#if macos && activeTab === "timeline"}
          <span
            class="gp-liquid-selection gp-gpu"
            aria-hidden="true"
            in:receiveSelection={{ key: "pr-detail-view" }}
            out:sendSelection={{ key: "pr-detail-view" }}
          ></span>
        {/if}
        <span>Timeline{timeline ? ` (${timeline.total_count})` : ""}</span>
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
    {:else if activeTab === "checks"}
      <div class="space-y-2" data-testid="pr-checks-panel">
        <div class="flex flex-wrap items-center justify-between gap-2">
          <div class="flex flex-wrap items-center gap-1.5">
            {#if failedChecksCount > 0}
              <span class="gp-chip" data-tone="danger">{failedChecksCount} failed</span>
            {/if}
            {#if inFlightChecksCount > 0}
              <span class="gp-chip" data-tone="accent">{inFlightChecksCount} running</span>
            {/if}
            {#if passedChecksCount > 0}
              <span class="gp-chip" data-tone="ok">{passedChecksCount} passed</span>
            {/if}
            {#if detail.checks.length === 0}
              <span class="text-meta text-textMuted">No status checks reported.</span>
            {/if}
          </div>
          <div class="flex items-center gap-1.5">
            {#if firstFailedActionsCheck}
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                data-testid="pr-inspect-failing-check"
                onclick={() => (inspectedCheck = firstFailedActionsCheck)}
              >
                <Search size={12} />
                <span>Inspect failing run</span>
              </button>
            {/if}
            <button
              type="button"
              class="gp-icon-btn"
              title="Refresh checks"
              aria-label="Refresh checks"
              onclick={() => void load()}
            >
              <RefreshCw size={13} />
            </button>
          </div>
        </div>

        {#if detail.checks.length > 0}
          <div class="space-y-1.5">
            {#each detail.checks as check, idx (`${check.name}:${check.job_id ?? idx}`)}
              {@const duration = formatDuration(check.started_at, check.completed_at)}
              <div class="flex items-center justify-between gap-2 rounded-lg border border-edge bg-surface/80 px-2.5 py-2">
                <div class="min-w-0 flex-1">
                  <div class="flex flex-wrap items-center gap-1.5">
                    <span class="gp-chip" data-tone={outcomeTone(check.outcome)}>
                      {outcomeStatusLabel(check.outcome, check.status, check.conclusion)}
                    </span>
                    <span class="truncate font-medium text-textPrimary">{check.name}</span>
                    {#if check.workflow_name && check.workflow_name !== check.name}
                      <span class="text-micro text-textMuted font-mono">· {check.workflow_name}</span>
                    {/if}
                    {#if duration}
                      <span class="text-micro text-textMuted font-mono">· {duration}</span>
                    {/if}
                  </div>
                </div>
                <div class="flex items-center gap-1 shrink-0">
                  {#if check.run_id !== null}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      data-testid="pr-check-inspect-btn"
                      onclick={() => (inspectedCheck = check)}
                    >
                      Inspect jobs
                    </button>
                  {/if}
                  {#if check.url}
                    <button
                      type="button"
                      class="gp-icon-btn"
                      title="Open check on GitHub"
                      aria-label={`Open check ${check.name} on GitHub`}
                      onclick={() => void openExternal(check.url)}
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
    {:else if activeTab === "timeline"}
      <div class="space-y-2.5" data-testid="pr-timeline-panel">
        {#if timelineLoading && !timeline}
          <Skeleton variant="text" count={4} />
        {:else if timelineError && !timeline}
          <div class="gp-notice" data-tone="danger" role="alert">
            <span class="min-w-0 flex-1">{timelineError}</span>
            <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadTimeline({ force: true })}>Try again</button>
          </div>
        {:else if timeline}
          {#if timeline.requested_reviewers.length > 0}
            <div class="flex flex-wrap items-center gap-1.5 rounded-lg border border-edge bg-surface/60 px-2.5 py-1.5" data-testid="pr-pending-reviewers">
              <span class="text-micro font-medium text-textMuted">Requested reviewers:</span>
              {#each timeline.requested_reviewers as reviewer (`${reviewer.kind}:${reviewer.name}`)}
                <span class="gp-chip font-mono" data-tone="warn">
                  {reviewer.kind === "team" ? `team/${reviewer.name}` : `@${reviewer.name}`}
                </span>
              {/each}
            </div>
          {/if}

          <div class="flex flex-wrap items-center justify-between gap-2">
            <div class="flex flex-wrap items-center gap-1.5" role="group" aria-label="Filter timeline events">
              {#each (["all", "reviews", "comments"] as const) as chip}
                <button
                  type="button"
                  class="gp-chip cursor-pointer"
                  data-tone={timelineFilter === chip ? "accent" : "neutral"}
                  aria-pressed={timelineFilter === chip}
                  data-testid={`pr-timeline-filter-${chip}`}
                  onclick={() => (timelineFilter = chip)}
                >
                  {chip === "all" ? "All" : chip === "reviews" ? "Reviews" : "Comments"} ({timelineCounts[chip]})
                </button>
              {/each}
            </div>
            <button
              type="button"
              class="gp-icon-btn"
              title="Refresh timeline"
              aria-label="Refresh timeline"
              disabled={timelineLoading}
              onclick={() => void loadTimeline({ force: true })}
            >
              <RefreshCw size={13} class={timelineLoading ? "animate-spin" : ""} />
            </button>
          </div>

          {#if timelineError}
            <div class="gp-notice" data-tone="danger" role="alert">
              <span class="min-w-0 flex-1">{timelineError}</span>
              <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadTimeline({ force: true })}>Try again</button>
            </div>
          {/if}

          {#if visibleTimelineItems.length === 0}
            <div class="rounded-lg border border-edge bg-surface/50 p-3 text-meta text-textMuted">
              {timeline.items.length === 0
                ? "No conversation comments or reviews yet."
                : `No ${timelineFilter} in the loaded timeline events.`}
            </div>
          {:else}
            <div class="space-y-2 max-h-96 overflow-y-auto pr-1" data-testid="pr-timeline-items">
              {#each visibleTimelineItems as item (item.id)}
                <article class="rounded-lg border border-edge bg-surface/80 p-2.5 space-y-1.5">
                  <div class="flex flex-wrap items-center justify-between gap-2">
                    <div class="flex flex-wrap items-center gap-1.5 text-micro">
                      <span class="font-medium text-textPrimary font-mono">@{item.author || "ghost"}</span>
                      {#if item.kind === "review"}
                        <span class="gp-chip" data-tone={reviewVerdictTone(item.state)}>
                          {reviewVerdictLabel(item.state)}
                        </span>
                      {:else}
                        <span class="gp-chip" data-tone="neutral">Comment</span>
                      {/if}
                      {#if item.commit_oid}
                        <span class="font-mono text-textMuted">@ {shortHash(item.commit_oid)}</span>
                      {/if}
                      {#if item.created_at}
                        <span class="text-textMuted">{relativeAge(item.created_at) || item.created_at}</span>
                      {/if}
                      {#if item.is_minimized}
                        <span class="gp-chip" data-tone="neutral">minimized</span>
                      {/if}
                    </div>
                    {#if item.url}
                      <button
                        type="button"
                        class="gp-icon-btn"
                        title="Open on GitHub"
                        aria-label="Open timeline entry on GitHub"
                        onclick={() => void openExternal(item.url)}
                      >
                        <ExternalLink size={12} />
                      </button>
                    {/if}
                  </div>
                  {#if item.body.trim()}
                    <div class="whitespace-pre-wrap break-words text-textPrimary/90 font-sans leading-relaxed">{item.body}</div>
                    {#if item.body_truncated}
                      <div class="text-micro text-warn">Truncated for display; open on GitHub to read the full entry.</div>
                    {/if}
                  {:else if item.kind === "review"}
                    <div class="text-micro text-textMuted italic">Submitted without a summary comment.</div>
                  {/if}
                </article>
              {/each}
            </div>
          {/if}

          <div class="flex flex-wrap items-center justify-between gap-2 pt-1 text-micro text-textMuted">
            <span class="font-mono">
              Showing {timeline.items.length} of {Math.max(timeline.total_count, timeline.items.length)} event{timeline.total_count === 1 ? "" : "s"}
            </span>
            {#if timeline.has_next_page && timeline.end_cursor}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                disabled={timelineLoadingMore}
                data-testid="pr-timeline-load-more"
                onclick={() => void loadTimeline({ append: true })}
              >
                {timelineLoadingMore ? "Loading older events…" : "Load more"}
              </button>
            {/if}
          </div>
        {/if}
      </div>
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

<RunInspectorDrawer
  open={inspectedCheck !== null && inspectedCheck.run_id !== null}
  {repoPath}
  runId={inspectedCheck?.run_id ?? null}
  initialJobId={inspectedCheck?.job_id ?? null}
  title={inspectedCheck?.workflow_name || inspectedCheck?.name || ""}
  subtitle={detail ? `PR #${number} · ${detail.head_ref} @ ${shortHash(detail.head_oid)}` : `PR #${number}`}
  runUrl={inspectedCheck?.url ?? ""}
  cacheKey={detail?.head_oid ?? ""}
  prNumber={number}
  onClose={() => (inspectedCheck = null)}
/>
