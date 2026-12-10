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
    ReviewThreadFilter,
  } from "../../github/types";
  import {
    countReviewItems,
    filterReviewNavigatorItems,
    reviewScopeKey as syncScopeKey,
    reviewSyncStore,
    type ReviewNavigatorItem,
  } from "../../github/reviewSyncStore";
  import { splitUnifiedPatch } from "../../diff/unifiedPatch";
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
  let activeTab = $state<"overview" | "files" | "review">("overview");
  let diff = $state<PullRequestDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);
  let diffGuard: AsyncGuard | null = null;
  let loadedDiffKey = "";
  let sendingComments = $state(false);
  let reviewFilter = $state<ReviewThreadFilter>("all");
  let focusedAnchorId = $state<string | null>(null);
  let pendingSummary = $state("");
  let pendingVerdict = $state<PrReviewVerdict>("comment");
  let composerMode = $state<"github" | "agent">("github");

  const reviewScopeKey = $derived(`pr:${repoPath}:${number}:${detail?.head_oid ?? ""}`);
  const prComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);
  const syncKey = $derived(syncScopeKey(repoPath, number));
  const reviewEntry = $derived($reviewSyncStore[syncKey] ?? null);
  const reviewState = $derived(reviewEntry?.state ?? null);
  const reviewSyncStatus = $derived(reviewEntry?.status ?? "idle");
  const reviewCounts = $derived(countReviewItems(reviewState));
  const navigatorItems = $derived(filterReviewNavigatorItems(reviewState, reviewFilter));
  const diffFiles = $derived(diff ? splitUnifiedPatch(diff.patch) : []);
  const groupedNavigator = $derived.by(() => {
    const groups = new Map<string, ReviewNavigatorItem[]>();
    for (const item of navigatorItems) {
      const list = groups.get(item.path) ?? [];
      list.push(item);
      groups.set(item.path, list);
    }
    return [...groups.entries()];
  });
  const syncBusy = $derived(reviewSyncStatus === "syncing" || reviewSyncStatus === "loading");
  const hasPendingReview = $derived(Boolean(reviewState?.pending_review?.id));

  function basename(path: string): string {
    const idx = path.lastIndexOf("/");
    return idx >= 0 ? path.slice(idx + 1) : path;
  }

  function addPrComment(input: Omit<AddReviewCommentInput, "scopeKey">) {
    reviewCommentsStore.add({ ...input, scopeKey: reviewScopeKey });
  }

  function removePrComment(id: string) {
    reviewCommentsStore.remove(reviewScopeKey, id);
  }

  async function addGitHubDraft(input: {
    path: string;
    line: number;
    side: "LEFT" | "RIGHT";
    body: string;
  }): Promise<boolean> {
    const res = await reviewSyncStore.addDraftComment(repoPath, number, slug, detail, input);
    if (res.ok) {
      toastStore.success("Pending draft synced with GitHub.");
    } else if (res.conflict) {
      toastStore.warning("Pending review changed on GitHub; refreshed state and kept your draft text.");
    }
    return res.ok;
  }

  async function updateGitHubDraft(commentId: string, body: string): Promise<boolean> {
    const res = await reviewSyncStore.updateDraftComment(repoPath, number, slug, detail, commentId, body);
    if (res.ok) toastStore.success("Pending draft updated on GitHub.");
    return res.ok;
  }

  async function deleteGitHubDraft(commentId: string): Promise<boolean> {
    const res = await reviewSyncStore.deleteDraftComment(repoPath, number, slug, detail, commentId);
    if (res.ok) toastStore.success("Pending draft deleted from GitHub.");
    return res.ok;
  }

  async function replyToGitHubThread(threadId: string, body: string): Promise<boolean> {
    const res = await reviewSyncStore.replyToThread(repoPath, number, slug, detail, threadId, body);
    if (res.ok) toastStore.success("Reply posted to thread.");
    return res.ok;
  }

  async function toggleResolveGitHubThread(threadId: string, resolve: boolean): Promise<boolean> {
    const res = await reviewSyncStore.setThreadResolved(repoPath, number, slug, detail, threadId, resolve);
    if (res.ok) toastStore.success(resolve ? "Thread resolved." : "Thread reopened.");
    return res.ok;
  }

  async function submitPendingReview() {
    if (syncBusy || !hasPendingReview) return;
    const res = await reviewSyncStore.submitPendingReview(
      repoPath,
      number,
      slug,
      detail,
      pendingVerdict,
      pendingSummary,
    );
    if (res.ok) {
      pendingSummary = "";
      onChanged(res.message || "Pending review submitted.");
      await load();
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

  function selectTab(tab: "overview" | "files" | "review") {
    activeTab = tab;
    if (tab === "files" || tab === "review") void loadDiff();
    if (tab === "review") void reviewSyncStore.load(repoPath, number);
  }

  $effect(() => {
    void `${repoPath}:${number}`;
    diffGuard?.cancel();
    activeTab = "overview";
    diff = null;
    diffLoading = false;
    diffError = null;
    loadedDiffKey = "";
    focusedAnchorId = null;
    pendingSummary = "";
    reviewFilter = "all";
    return () => {
      diffGuard?.cancel();
    };
  });

  $effect(() => {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (
      (activeTab === "files" || activeTab === "review") &&
      detail &&
      loadedDiffKey !== "" &&
      loadedDiffKey !== key &&
      !diffLoading &&
      !diffError
    ) {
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
      <button
        type="button"
        role="tab"
        class="gp-seg-btn px-2! text-micro"
        aria-selected={activeTab === "review"}
        data-active={activeTab === "review" ? "true" : "false"}
        data-testid="pr-review-tab"
        onclick={() => selectTab("review")}
      >
        {#if macos && activeTab === "review"}
          <span
            class="gp-liquid-selection gp-gpu"
            aria-hidden="true"
            in:receiveSelection={{ key: "pr-detail-view" }}
            out:sendSelection={{ key: "pr-detail-view" }}
          ></span>
        {/if}
        <span class="inline-flex items-center gap-1">
          <span>Review</span>
          {#if reviewCounts.unresolved + reviewCounts.pending > 0}
            <span class="gp-chip" data-tone="accent" data-testid="pr-review-tab-badge">
              {reviewCounts.unresolved + reviewCounts.pending}
            </span>
          {/if}
        </span>
      </button>
    </div>
    {#if activeTab === "review"}
      <div class="space-y-2.5" data-testid="pr-review-workspace">
        <!-- Sticky Pending Review Sync Bar -->
        <div
          class="sticky top-0 rounded-lg border border-border bg-surface px-3 py-2 flex flex-wrap items-center justify-between gap-2"
          data-testid="pr-pending-review-bar"
        >
          <div class="flex flex-wrap items-center gap-2 text-micro">
            {#if reviewSyncStatus === "syncing" || reviewSyncStatus === "loading"}
              <span class="gp-chip" data-tone="accent" data-testid="pr-review-sync-badge">Syncing…</span>
            {:else if reviewSyncStatus === "error"}
              <span class="gp-chip" data-tone="danger" data-testid="pr-review-sync-badge">Sync error</span>
            {:else if reviewSyncStatus === "conflict"}
              <span class="gp-chip" data-tone="warn" data-testid="pr-review-sync-badge">Reconciled</span>
            {:else if hasPendingReview}
              <span class="gp-chip" data-tone="warn" data-testid="pr-review-sync-badge">Pending</span>
            {:else}
              <span class="gp-chip" data-tone="ok" data-testid="pr-review-sync-badge">Synced</span>
            {/if}
            <span class="text-textPrimary">
              {#if hasPendingReview}
                Pending review synced with GitHub
              {:else}
                Review threads synced with GitHub
              {/if}
              <span class="text-textMuted mx-1">·</span>
              <span class="text-warn font-medium">
                {reviewCounts.pending} {reviewCounts.pending === 1 ? "draft" : "drafts"}
              </span>
              <span class="text-textMuted mx-1">·</span>
              <span class="text-textMuted">
                {reviewCounts.unresolved} unresolved {reviewCounts.unresolved === 1 ? "thread" : "threads"}
              </span>
            </span>
            {#if reviewSyncStatus === "error"}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="pr-review-retry-btn"
                onclick={() => void reviewSyncStore.retryLastAction(repoPath, number)}
              >
                Try again
              </button>
            {:else}
              <button
                type="button"
                class="gp-btn"
                data-variant="ghost"
                data-size="sm"
                disabled={syncBusy}
                onclick={() => void reviewSyncStore.load(repoPath, number, true)}
              >
                Refresh
              </button>
            {/if}
          </div>

          {#if open}
            <div class="flex flex-wrap items-center gap-1.5">
              <input
                type="text"
                class="gp-field w-48 text-micro"
                placeholder="Optional review summary…"
                aria-label="Pending review summary"
                bind:value={pendingSummary}
                disabled={syncBusy || !hasPendingReview}
              />
              <select
                class="gp-select text-micro"
                aria-label="Pending review verdict"
                bind:value={pendingVerdict}
                disabled={syncBusy || !hasPendingReview}
              >
                <option value="comment">Comment</option>
                <option value="approve">Approve</option>
                <option value="request_changes">Request changes</option>
              </select>
              <button
                type="button"
                class="gp-btn"
                data-variant="primary"
                data-size="sm"
                disabled={syncBusy || !hasPendingReview}
                data-testid="pr-submit-pending-review-btn"
                onclick={() => void submitPendingReview()}
              >
                Submit pending review…
              </button>
            </div>
          {/if}
        </div>

        {#if reviewEntry?.error}
          <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
            <span class="min-w-0 flex-1">{reviewEntry.error}</span>
            <button
              type="button"
              class="gp-btn shrink-0"
              data-size="sm"
              onclick={() => void reviewSyncStore.retryLastAction(repoPath, number)}
            >
              Try again
            </button>
          </div>
        {/if}

        {#if reviewEntry?.conflictNotice}
          <div class="gp-notice flex items-center justify-between gap-2" data-tone="warn" role="status">
            <span class="min-w-0 flex-1">{reviewEntry.conflictNotice}</span>
            <button
              type="button"
              class="gp-btn shrink-0"
              data-size="sm"
              onclick={() => void reviewSyncStore.load(repoPath, number, true)}
            >
              Refresh
            </button>
          </div>
        {/if}

        {#if (diffLoading && !diff) || (reviewSyncStatus === "loading" && !reviewState)}
          <Skeleton variant="text" count={4} />
        {:else if diffError}
          <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
            <span>{diffError}</span>
            <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadDiff(true)}>Try again</button>
          </div>
        {:else if diff}
          <!-- Two-Pane Split Review Workspace -->
          <div class="flex flex-col lg:flex-row gap-2.5 items-start">
            <!-- Left Persistent Thread Navigator Sidebar -->
            <aside
              class="w-full lg:w-60 shrink-0 rounded-lg border border-border bg-surface p-2 space-y-2"
              aria-label="Review thread navigator"
              data-testid="pr-review-thread-navigator"
            >
              <div class="flex flex-wrap items-center gap-1" role="group" aria-label="Filter review threads">
                <button
                  type="button"
                  class="gp-btn text-micro"
                  data-size="sm"
                  data-variant={reviewFilter === "all" ? "primary" : "ghost"}
                  onclick={() => (reviewFilter = "all")}
                >
                  All ({reviewCounts.all})
                </button>
                <button
                  type="button"
                  class="gp-btn text-micro"
                  data-size="sm"
                  data-variant={reviewFilter === "unresolved" ? "primary" : "ghost"}
                  onclick={() => (reviewFilter = "unresolved")}
                >
                  Unresolved ({reviewCounts.unresolved})
                </button>
                <button
                  type="button"
                  class="gp-btn text-micro"
                  data-size="sm"
                  data-variant={reviewFilter === "pending" ? "primary" : "ghost"}
                  onclick={() => (reviewFilter = "pending")}
                >
                  Pending ({reviewCounts.pending})
                </button>
                <button
                  type="button"
                  class="gp-btn text-micro"
                  data-size="sm"
                  data-variant={reviewFilter === "outdated" ? "primary" : "ghost"}
                  onclick={() => (reviewFilter = "outdated")}
                >
                  Outdated ({reviewCounts.outdated})
                </button>
              </div>

              <div class="max-h-96 overflow-y-auto space-y-2">
                {#if groupedNavigator.length === 0}
                  <div class="px-2 py-2 text-micro text-textMuted">
                    {#if reviewCounts.all === 0}
                      No review threads or pending drafts yet. Click any diff line to start a draft.
                    {:else}
                      No items match this filter.
                    {/if}
                  </div>
                {:else}
                  {#each groupedNavigator as [path, items] (path)}
                    <div class="space-y-1">
                      <div class="px-1.5 text-micro font-mono text-textMuted truncate" title={path}>
                        {path}
                      </div>
                      {#each items as item (item.anchorId)}
                        <button
                          type="button"
                          class="w-full text-left rounded border {focusedAnchorId === item.anchorId
                            ? 'border-accent/65 bg-accent/10'
                            : 'border-border/65 bg-background/60'} px-2 py-1.5 hover:bg-background transition-colors space-y-0.5"
                          data-testid="pr-review-nav-item"
                          onclick={() => (focusedAnchorId = item.anchorId)}
                        >
                          <div class="flex items-center justify-between gap-1">
                            <span class="font-mono text-micro text-textPrimary truncate">
                              {basename(item.path)}{item.line ? `:${item.line}` : ""}
                            </span>
                            {#if item.kind === "pending"}
                              <span class="gp-chip shrink-0" data-tone="warn">Pending draft</span>
                            {:else if item.isOutdated}
                              <span class="gp-chip shrink-0" data-tone="neutral">Outdated</span>
                            {:else if item.isResolved}
                              <span class="gp-chip shrink-0" data-tone="ok">Resolved</span>
                            {:else}
                              <span class="gp-chip shrink-0" data-tone="danger">Unresolved</span>
                            {/if}
                          </div>
                          <div class="text-micro text-textMuted truncate">{item.preview}</div>
                        </button>
                      {/each}
                    </div>
                  {/each}
                {/if}

                {#if diffFiles.length > 0}
                  <div class="pt-2 space-y-1">
                    <div class="px-1.5 text-micro font-medium text-textMuted">Changed files ({diffFiles.length})</div>
                    {#each diffFiles as file (file.path)}
                      <button
                        type="button"
                        class="w-full flex items-center justify-between gap-1 rounded px-1.5 py-1 text-left font-mono text-micro text-textMuted hover:text-textPrimary hover:bg-background/60 transition-colors"
                        onclick={() => (focusedAnchorId = `review-file-${file.path}`)}
                      >
                        <span class="truncate">{basename(file.path)}</span>
                        <span class="shrink-0">
                          <span class="text-ok">+{file.additions}</span>
                          <span class="text-danger">−{file.deletions}</span>
                        </span>
                      </button>
                    {/each}
                  </div>
                {/if}
              </div>
            </aside>

            <!-- Right Main Unified Diff Pane -->
            <div class="flex-1 min-w-0 w-full space-y-2">
              {#if prComments.length > 0}
                <div class="flex flex-wrap items-center gap-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-1.5 text-micro">
                  <span class="gp-chip" data-tone="accent">
                    {prComments.length} agent note{prComments.length === 1 ? "" : "s"} anchored
                  </span>
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    disabled={sendingComments}
                    onclick={() => void sendPrCommentsToAgent("terminal")}
                  >
                    Send {prComments.length} review comment{prComments.length === 1 ? "" : "s"} to agent
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-size="sm"
                    disabled={sendingComments}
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
                reviewThreads={reviewState?.threads ?? []}
                pendingDrafts={reviewState?.pending_review?.drafts ?? []}
                {focusedAnchorId}
                {composerMode}
                onComposerModeChange={(mode) => (composerMode = mode)}
                onAddGitHubDraft={open ? addGitHubDraft : undefined}
                onUpdateGitHubDraft={open ? updateGitHubDraft : undefined}
                onDeleteGitHubDraft={open ? deleteGitHubDraft : undefined}
                onReplyToThread={open ? replyToGitHubThread : undefined}
                onToggleResolveThread={open ? toggleResolveGitHubThread : undefined}
                {syncBusy}
              />
            </div>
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
