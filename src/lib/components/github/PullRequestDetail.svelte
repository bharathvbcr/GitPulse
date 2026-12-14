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
    CheckRunLog,
    PrMergeMethod,
    PrReviewVerdict,
    PullRequestBodyPage,
    PullRequestCheck,
    PullRequestDetail,
    PullRequestDiff,
  } from "../../github/types";
  import { shortHash } from "../../format";
  import { openExternal as openExternalUrl } from "../../desktop/openExternal";
  import { ExternalLink } from "@lucide/svelte";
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
    bodyGuard?.cancel();
    checkLogGuard?.cancel();
    const guard = createAsyncGuard();
    inflight = guard;
    loadError = null;
    try {
      const next = await invoke<PullRequestDetail>("cmd_github_pr_view", { repoPath, number });
      if (guard.isLive()) {
        detail = next;
        bodyText = next.body;
        bodyNextOffset = utf8ByteLength(next.body);
        bodyTotalBytes = next.body_total_bytes;
        bodyHasMore = next.body_truncated;
        bodyLoading = false;
        bodyError = null;
      }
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
  let activeTab = $state<"overview" | "checks" | "conversation" | "files">("overview");
  let diff = $state<PullRequestDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);
  let diffGuard: AsyncGuard | null = null;
  let loadedDiffKey = "";
  let sendingComments = $state(false);

  // On-demand PR body pagination state.
  let bodyText = $state("");
  let bodyNextOffset = $state(0);
  let bodyTotalBytes = $state(0);
  let bodyHasMore = $state(false);
  let bodyLoading = $state(false);
  let bodyError = $state<string | null>(null);
  let bodyGuard: AsyncGuard | null = null;

  // On-demand failed check-run log viewer state (strictly fetched on click).
  let expandedLogKey = $state<string | null>(null);
  let checkLogsByRunId = $state<Record<number, CheckRunLog>>({});
  let checkLogLoadingRunId = $state<number | null>(null);
  let checkLogErrorByRunId = $state<Record<number, string>>({});
  let checkLogGuard: AsyncGuard | null = null;

  const utf8Encoder = new TextEncoder();
  function utf8ByteLength(value: string): number {
    return utf8Encoder.encode(value).length;
  }

  function formatKiB(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    return `${(bytes / 1024).toFixed(1)} KiB`;
  }

  function checkEffectiveState(check: PullRequestCheck): string {
    return (check.conclusion || check.status || "UNKNOWN").toUpperCase();
  }

  function checkIsFailure(check: PullRequestCheck): boolean {
    const state = checkEffectiveState(check);
    return (
      state === "FAILURE" ||
      state === "ERROR" ||
      state === "CANCELLED" ||
      state === "TIMED_OUT" ||
      state === "ACTION_REQUIRED" ||
      state === "STARTUP_FAILURE" ||
      state === "STALE"
    );
  }

  function checkTone(check: PullRequestCheck): "ok" | "danger" | "warn" | "neutral" {
    const state = checkEffectiveState(check);
    if (state === "SUCCESS") return "ok";
    if (checkIsFailure(check)) return "danger";
    if (
      state === "PENDING" ||
      state === "IN_PROGRESS" ||
      state === "QUEUED" ||
      state === "EXPECTED" ||
      state === "WAITING"
    ) {
      return "warn";
    }
    return "neutral";
  }

  function formatCheckDuration(startedAt: string, completedAt: string): string {
    if (!startedAt || !completedAt) return "";
    const startMs = Date.parse(startedAt);
    const endMs = Date.parse(completedAt);
    if (!Number.isFinite(startMs) || !Number.isFinite(endMs) || endMs < startMs) return "";
    const secs = Math.round((endMs - startMs) / 1000);
    if (secs < 60) return `${secs}s`;
    const mins = Math.floor(secs / 60);
    const rem = secs % 60;
    return rem > 0 ? `${mins}m ${rem}s` : `${mins}m`;
  }

  function reviewTone(state: string): "ok" | "danger" | "warn" | "neutral" {
    const upper = state.toUpperCase();
    if (upper === "APPROVED") return "ok";
    if (upper === "CHANGES_REQUESTED") return "danger";
    if (upper === "COMMENTED") return "neutral";
    return "warn";
  }

  interface ConversationItem {
    kind: "review" | "comment";
    author: string;
    timestamp: string;
    body: string;
    state?: string;
  }

  const conversationItems = $derived.by((): ConversationItem[] => {
    if (!detail) return [];
    const items: ConversationItem[] = [
      ...detail.reviews.map((r) => ({
        kind: "review" as const,
        author: r.author || "unknown",
        timestamp: r.submitted_at,
        body: r.body,
        state: r.state,
      })),
      ...detail.comments.map((c) => ({
        kind: "comment" as const,
        author: c.author || "unknown",
        timestamp: c.created_at,
        body: c.body,
      })),
    ];
    items.sort((a, b) => a.timestamp.localeCompare(b.timestamp));
    return items;
  });

  async function openExternalLink(url: string) {
    if (!url) return;
    try {
      await openExternalUrl(url);
    } catch (error) {
      actionError = failure("open", "the external link", error);
    }
  }

  async function loadMoreBody() {
    if (bodyLoading || !bodyHasMore) return;
    bodyGuard?.cancel();
    const guard = createAsyncGuard();
    bodyGuard = guard;
    bodyLoading = true;
    bodyError = null;
    try {
      const page = await invoke<PullRequestBodyPage>("cmd_github_pr_body_page", {
        repoPath,
        number,
        offset: bodyNextOffset,
        limit: 16 * 1024,
      });
      if (guard.isLive()) {
        bodyText = `${bodyText}${page.chunk}`;
        bodyNextOffset = page.next_offset;
        bodyTotalBytes = page.total_bytes;
        bodyHasMore = page.has_more;
      }
    } catch (error) {
      if (guard.isLive()) bodyError = failure("load", `more of #${number}'s description`, error);
    } finally {
      if (guard.isLive()) bodyLoading = false;
    }
  }

  async function toggleFailureLog(check: PullRequestCheck, key: string) {
    if (expandedLogKey === key) {
      expandedLogKey = null;
      return;
    }
    expandedLogKey = key;
    const runId = check.run_id;
    if (runId === null || checkLogsByRunId[runId]) return;
    checkLogGuard?.cancel();
    const guard = createAsyncGuard();
    checkLogGuard = guard;
    checkLogLoadingRunId = runId;
    const { [runId]: _, ...restErrors } = checkLogErrorByRunId;
    checkLogErrorByRunId = restErrors;
    try {
      const result = await invoke<CheckRunLog>("cmd_github_check_log", { repoPath, runId });
      if (guard.isLive()) {
        checkLogsByRunId = { ...checkLogsByRunId, [runId]: result };
      }
    } catch (error) {
      if (guard.isLive()) {
        checkLogErrorByRunId = {
          ...checkLogErrorByRunId,
          [runId]: failure("load", `failure log for ${check.name}`, error),
        };
      }
    } finally {
      if (guard.isLive() && checkLogLoadingRunId === runId) {
        checkLogLoadingRunId = null;
      }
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

  function selectTab(tab: "overview" | "checks" | "conversation" | "files") {
    activeTab = tab;
    if (tab === "files") void loadDiff();
  }

  $effect(() => {
    void `${repoPath}:${number}`;
    diffGuard?.cancel();
    bodyGuard?.cancel();
    checkLogGuard?.cancel();
    activeTab = "overview";
    diff = null;
    diffLoading = false;
    diffError = null;
    loadedDiffKey = "";
    expandedLogKey = null;
    checkLogsByRunId = {};
    checkLogLoadingRunId = null;
    checkLogErrorByRunId = {};
    return () => {
      diffGuard?.cancel();
      bodyGuard?.cancel();
      checkLogGuard?.cancel();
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
      {#if detail.review_decision}<span>{detail.review_decision.toLowerCase().replaceAll("_", " ")}</span>{/if}
      {#if !open}<span class="gp-chip" data-tone="neutral">{detail.state.toLowerCase()}</span>{/if}
      {#each detail.labels as label (label)}
        <span class="gp-chip" data-tone="neutral">{label}</span>
      {/each}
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
        aria-selected={activeTab === "checks"}
        data-active={activeTab === "checks" ? "true" : "false"}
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
        aria-selected={activeTab === "conversation"}
        data-active={activeTab === "conversation" ? "true" : "false"}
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
        <span>Conversation ({conversationItems.length})</span>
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
    {#if activeTab === "checks"}
      <div class="space-y-2" data-testid="pr-checks-panel">
        {#if detail.check_summary.total > 0}
          <div class="flex flex-wrap items-center gap-2 text-meta font-mono text-textMuted">
            <span class="text-ok">{detail.check_summary.passed} passed</span>
            {#if detail.check_summary.failed > 0}
              <span class="text-danger">{detail.check_summary.failed} failed</span>
            {/if}
            {#if detail.check_summary.pending > 0}
              <span class="text-warn">{detail.check_summary.pending} pending</span>
            {/if}
            {#if detail.check_summary.skipped > 0}
              <span>{detail.check_summary.skipped} skipped</span>
            {/if}
            <span>({detail.check_summary.total} total)</span>
          </div>
        {/if}
        {#if detail.checks.length === 0}
          <div class="text-textMuted italic">No status checks reported for this pull request.</div>
        {:else}
          <div class="space-y-1.5">
            {#each detail.checks as check, idx (`${check.name}:${check.workflow}:${idx}`)}
              {@const logKey = `${check.name}:${check.run_id ?? "ext"}:${idx}`}
              {@const failed = checkIsFailure(check)}
              {@const duration = formatCheckDuration(check.started_at, check.completed_at)}
              <div class="rounded-lg border border-edge bg-background/40 p-2.5 space-y-2" data-testid="pr-check-row">
                <div class="flex items-center justify-between gap-2 flex-wrap">
                  <div class="min-w-0 flex items-center gap-2 flex-wrap">
                    <span class="gp-chip" data-tone={checkTone(check)}>
                      {checkEffectiveState(check).toLowerCase().replaceAll("_", " ")}
                    </span>
                    <span class="font-medium text-textPrimary truncate">{check.name}</span>
                    {#if check.workflow}
                      <span class="text-micro text-textMuted font-mono">{check.workflow}</span>
                    {/if}
                    {#if duration}
                      <span class="text-micro text-textMuted font-mono">{duration}</span>
                    {/if}
                  </div>
                  <div class="flex items-center gap-1.5 shrink-0">
                    {#if failed && check.run_id !== null}
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        data-testid="pr-check-view-log"
                        disabled={checkLogLoadingRunId === check.run_id}
                        onclick={() => void toggleFailureLog(check, logKey)}
                      >
                        {#if checkLogLoadingRunId === check.run_id}
                          Loading log…
                        {:else if expandedLogKey === logKey}
                          Hide failure log
                        {:else}
                          View failure log
                        {/if}
                      </button>
                    {:else if failed}
                      <span class="text-micro text-textMuted">External check</span>
                    {/if}
                    {#if check.details_url}
                      <button
                        type="button"
                        class="gp-icon-btn"
                        title="Open check on GitHub"
                        aria-label={`Open ${check.name} on GitHub`}
                        onclick={() => void openExternalLink(check.details_url)}
                      >
                        <ExternalLink size={12} />
                      </button>
                    {/if}
                  </div>
                </div>
                {#if expandedLogKey === logKey && check.run_id !== null}
                  {@const logEntry = checkLogsByRunId[check.run_id]}
                  {@const logErr = checkLogErrorByRunId[check.run_id]}
                  {#if checkLogLoadingRunId === check.run_id}
                    <Skeleton variant="text" count={3} />
                  {:else if logErr}
                    <div class="gp-notice" data-tone="danger" role="alert">
                      <span class="min-w-0 flex-1">{logErr}</span>
                      {#if check.details_url}
                        <button
                          type="button"
                          class="gp-btn shrink-0"
                          data-size="sm"
                          onclick={() => void openExternalLink(check.details_url)}
                        >Open on GitHub</button>
                      {/if}
                    </div>
                  {:else if logEntry}
                    <div class="space-y-1.5" data-testid="pr-check-log-viewer">
                      <div class="flex items-center justify-between gap-2 text-micro text-textMuted font-mono">
                        <span>
                          Run #{logEntry.run_id}
                          {#if logEntry.truncated}
                            · tail truncated ({formatKiB(logEntry.total_bytes)} total)
                          {/if}
                        </span>
                        {#if check.details_url}
                          <button
                            type="button"
                            class="gp-btn"
                            data-variant="ghost"
                            data-size="sm"
                            onclick={() => void openExternalLink(check.details_url)}
                          >Open full log on GitHub</button>
                        {/if}
                      </div>
                      <pre class="max-h-72 overflow-auto rounded-lg border border-edge bg-background p-2.5 text-micro font-mono text-textPrimary whitespace-pre-wrap break-all">{logEntry.log || "No failed step output returned."}</pre>
                    </div>
                  {/if}
                {/if}
              </div>
            {/each}
          </div>
        {/if}
      </div>
    {:else if activeTab === "conversation"}
      <div class="space-y-2" data-testid="pr-conversation-panel">
        {#if conversationItems.length === 0}
          <div class="text-textMuted italic">No reviews or comments yet.</div>
        {:else}
          {#each conversationItems as item, idx (`${item.kind}:${item.author}:${item.timestamp}:${idx}`)}
            <div class="rounded-lg border border-edge bg-background/40 p-2.5 space-y-1.5" data-testid="pr-conversation-item">
              <div class="flex items-center gap-2 flex-wrap text-meta">
                <span class="font-medium text-textPrimary">{item.author}</span>
                {#if item.kind === "review" && item.state}
                  <span class="gp-chip" data-tone={reviewTone(item.state)}>
                    {item.state.toLowerCase().replaceAll("_", " ")}
                  </span>
                {:else}
                  <span class="gp-chip" data-tone="neutral">comment</span>
                {/if}
                {#if item.timestamp}
                  <span class="text-micro text-textMuted font-mono">{item.timestamp}</span>
                {/if}
              </div>
              {#if item.body.trim()}
                <div class="whitespace-pre-wrap text-textPrimary/90 font-sans leading-relaxed">{item.body}</div>
              {:else if item.kind === "review"}
                <div class="text-micro text-textMuted italic">No review comment body.</div>
              {/if}
            </div>
          {/each}
        {/if}
      </div>
    {:else if activeTab === "files"}
      {#if detail.files.length > 0}
        <div class="rounded-lg border border-edge bg-background/40 p-2.5 space-y-1" data-testid="pr-files-diffstat">
          <div class="text-micro font-mono text-textMuted">
            Changed files ({detail.files.length}{#if detail.changed_files > detail.files.length} of {detail.changed_files}{/if})
          </div>
          <div class="max-h-40 overflow-auto space-y-1 font-mono text-micro">
            {#each detail.files as file (file.path)}
              <div class="flex items-center justify-between gap-2 py-0.5">
                <span class="truncate text-textPrimary">{file.path}</span>
                <span class="shrink-0">
                  <span class="text-ok">+{file.additions}</span>
                  <span class="text-danger ml-1">−{file.deletions}</span>
                </span>
              </div>
            {/each}
          </div>
        </div>
      {/if}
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
      {#if bodyText.trim()}
      <div class="max-h-64 overflow-auto whitespace-pre-wrap text-textPrimary/90 font-sans leading-relaxed" data-testid="pr-body-text">{bodyText}</div>
      {#if bodyHasMore}
        <div class="flex flex-wrap items-center gap-2 text-meta text-textMuted">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="pr-body-load-more"
            disabled={bodyLoading}
            onclick={() => void loadMoreBody()}
          >
            {bodyLoading ? "Loading more…" : "Load more"}
          </button>
          <span class="font-mono text-micro">
            Showing {formatKiB(bodyNextOffset)} of {formatKiB(bodyTotalBytes)}
          </span>
        </div>
      {/if}
      {#if bodyError}
        <div class="gp-notice" data-tone="danger" role="alert">
          <span class="min-w-0 flex-1">{bodyError}</span>
          <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadMoreBody()}>Try again</button>
        </div>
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
