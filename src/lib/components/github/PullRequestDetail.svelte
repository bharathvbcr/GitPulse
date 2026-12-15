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
  import { harnessStore, verdictLabel, type Guarded } from "../../stores/harnessStore";
  import {
    checkoutPullRequestInPlace,
    confirmAndRunPrAction,
    describePrWorktree,
    openPullRequestWorktree,
    withVerdict,
  } from "../../github/prActions";
  import type {
    FileViewedState,
    PrMergeMethod,
    PrReviewVerdict,
    PullRequestDetail,
    PullRequestDiff,
    PullRequestFileViewed,
    PullRequestViewedState,
  } from "../../github/types";
  import { createDebouncedViewedSync, type ViewedSyncStatus } from "../../github/prViewedSync";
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
  let activeTab = $state<"overview" | "commits" | "files">("overview");
  let diff = $state<PullRequestDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);
  let diffGuard: AsyncGuard | null = null;
  let loadedDiffKey = "";
  let sendingComments = $state(false);

  // Commit-range diff scoping ("all" = full PR diff, "commit" = single commit, "range" = base...head).
  let diffScopeMode = $state<"all" | "commit" | "range">("all");
  let selectedCommitOid = $state("");
  let rangeBaseOid = $state("");
  let rangeHeadOid = $state("");

  // GitHub GraphQL viewed-state sync (fetched only when Files tab opens or user refreshes).
  let viewedStates = $state<Record<string, FileViewedState>>({});
  let viewedPendingPaths = $state<Set<string>>(new Set());
  let viewedSyncStatus = $state<ViewedSyncStatus>("idle");
  let viewedSyncError = $state<string | null>(null);
  let resolvedPrId = $state("");
  let viewedGuard: AsyncGuard | null = null;
  let loadedViewedKey = "";

  const viewedSync = createDebouncedViewedSync({
    debounceMs: 250,
    mutate: async ({ path, viewed }) => {
      const prId = detail?.id || resolvedPrId;
      if (!prId) {
        throw new Error("Pull request node ID unavailable; refresh viewed state to sync with GitHub.");
      }
      const res = await invoke<Guarded<PullRequestFileViewed>>("cmd_github_pr_set_file_viewed", {
        repoPath,
        prId,
        path,
        viewed,
      });
      harnessStore.recordVerdict(res.policy, repoPath);
      return res.output;
    },
    onChange: (snap) => {
      viewedStates = snap.states;
      viewedPendingPaths = snap.pendingPaths;
      viewedSyncStatus = snap.status;
      viewedSyncError = snap.error;
    },
  });

  const reviewScopeKey = $derived(`pr:${repoPath}:${number}:${detail?.head_oid ?? ""}`);
  const prComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);

  const currentScopeValue = $derived(
    diffScopeMode === "commit" && selectedCommitOid
      ? `commit:${selectedCommitOid}`
      : diffScopeMode === "range"
        ? "range"
        : "all",
  );

  function diffKeyForCurrentScope(): string {
    return `${repoPath}:${number}:${detail?.head_oid ?? ""}:${diffScopeMode}:${selectedCommitOid}:${rangeBaseOid}:${rangeHeadOid}`;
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

  async function loadDiff(force = false) {
    const key = diffKeyForCurrentScope();
    if (!force && loadedDiffKey === key && diff !== null) return;
    diffGuard?.cancel();
    const guard = createAsyncGuard();
    diffGuard = guard;
    diffLoading = true;
    diffError = null;
    try {
      let next: PullRequestDiff;
      if (diffScopeMode === "commit" && selectedCommitOid) {
        next = await invoke<PullRequestDiff>("cmd_github_pr_compare_diff", {
          repoPath,
          number,
          base: null,
          head: selectedCommitOid,
        });
      } else if (diffScopeMode === "range" && rangeBaseOid && rangeHeadOid) {
        if (rangeBaseOid === rangeHeadOid) {
          next = { number, patch: "", truncated: false, total_bytes: 0 };
        } else {
          next = await invoke<PullRequestDiff>("cmd_github_pr_compare_diff", {
            repoPath,
            number,
            base: rangeBaseOid,
            head: rangeHeadOid,
          });
        }
      } else {
        next = await invoke<PullRequestDiff>("cmd_github_pr_diff", { repoPath, number });
      }
      if (guard.isLive()) {
        diff = next;
        loadedDiffKey = key;
      }
    } catch (error) {
      if (guard.isLive()) diffError = failure("load", `#${number} files`, error);
    } finally {
      if (guard.isLive()) diffLoading = false;
    }
  }

  async function loadViewedState(force = false) {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (!force && loadedViewedKey === key && viewedSyncStatus === "synced") return;
    viewedGuard?.cancel();
    const guard = createAsyncGuard();
    viewedGuard = guard;
    viewedSync.setLoading();
    try {
      const next = await invoke<PullRequestViewedState>("cmd_github_pr_viewed_state", {
        repoPath,
        number,
      });
      if (guard.isLive()) {
        if (next.pr_id) resolvedPrId = next.pr_id;
        viewedSync.hydrate(next.files);
        loadedViewedKey = key;
      }
    } catch (error) {
      if (guard.isLive()) {
        viewedSync.setLoadError(error);
      }
    }
  }

  function selectTab(tab: "overview" | "commits" | "files") {
    activeTab = tab;
    if (tab === "files") {
      void loadDiff();
      void loadViewedState();
    }
  }

  function inspectCommit(oid: string) {
    diffScopeMode = "commit";
    selectedCommitOid = oid;
    activeTab = "files";
    void loadDiff(true);
    void loadViewedState();
  }

  function handleScopeSelect(value: string) {
    if (value === "all") {
      diffScopeMode = "all";
      selectedCommitOid = "";
      void loadDiff(true);
    } else if (value === "range") {
      diffScopeMode = "range";
      const commits = detail?.commits ?? [];
      if (!rangeBaseOid) {
        rangeBaseOid = detail?.base_oid || commits[0]?.oid || "";
      }
      if (!rangeHeadOid) {
        rangeHeadOid = commits[commits.length - 1]?.oid || detail?.head_oid || "";
      }
      void loadDiff(true);
    } else if (value.startsWith("commit:")) {
      diffScopeMode = "commit";
      selectedCommitOid = value.slice("commit:".length);
      void loadDiff(true);
    }
  }

  function handleRangeChange(base: string, head: string) {
    diffScopeMode = "range";
    rangeBaseOid = base;
    rangeHeadOid = head;
    void loadDiff(true);
  }

  function resetToAllChanges() {
    diffScopeMode = "all";
    selectedCommitOid = "";
    void loadDiff(true);
  }

  $effect(() => {
    void `${repoPath}:${number}`;
    diffGuard?.cancel();
    viewedGuard?.cancel();
    viewedSync.reset();
    activeTab = "overview";
    diff = null;
    diffLoading = false;
    diffError = null;
    loadedDiffKey = "";
    loadedViewedKey = "";
    resolvedPrId = "";
    diffScopeMode = "all";
    selectedCommitOid = "";
    rangeBaseOid = "";
    rangeHeadOid = "";
    return () => {
      diffGuard?.cancel();
      viewedGuard?.cancel();
      viewedSync.dispose();
    };
  });

  $effect(() => {
    const key = diffKeyForCurrentScope();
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
        aria-selected={activeTab === "commits"}
        data-active={activeTab === "commits" ? "true" : "false"}
        data-testid="pr-tab-commits"
        onclick={() => selectTab("commits")}
      >
        {#if macos && activeTab === "commits"}
          <span
            class="gp-liquid-selection gp-gpu"
            aria-hidden="true"
            in:receiveSelection={{ key: "pr-detail-view" }}
            out:sendSelection={{ key: "pr-detail-view" }}
          ></span>
        {/if}
        <span>Commits ({detail.commits.length})</span>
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
    {#if activeTab === "commits"}
      {#if detail.commits.length === 0}
        <div class="text-textMuted italic">No commits reported for this pull request.</div>
      {:else}
        <div class="space-y-1" data-testid="pr-commits-list">
          {#each detail.commits as commit (commit.oid)}
            <div class="flex items-center justify-between gap-2 rounded-lg border border-border bg-background/80 px-2.5 py-1.5">
              <div class="min-w-0 flex-1">
                <div class="flex items-center gap-2">
                  <span class="font-mono text-micro text-accent shrink-0">{shortHash(commit.oid)}</span>
                  <span class="truncate text-text">{commit.message_headline || "(no subject)"}</span>
                </div>
                <div class="flex flex-wrap gap-x-2 text-micro text-textMuted font-mono">
                  {#if commit.author}<span>{commit.author}</span>{/if}
                  {#if commit.committed_date}<span>{commit.committed_date.slice(0, 10)}</span>{/if}
                </div>
              </div>
              <button
                type="button"
                class="gp-btn shrink-0"
                data-size="sm"
                data-testid="pr-commit-inspect-btn"
                onclick={() => inspectCommit(commit.oid)}
              >
                View diff
              </button>
            </div>
          {/each}
        </div>
      {/if}
    {:else if activeTab === "files"}
      {#if detail.commits.length > 0}
        <div class="flex flex-wrap items-center gap-2 rounded-lg border border-border bg-background/80 px-2.5 py-1.5 text-micro" data-testid="pr-commit-range-bar">
          <label class="flex items-center gap-1.5 text-textMuted">
            <span>Scope</span>
            <select
              class="gp-select text-micro"
              aria-label="Diff scope for #{number}"
              data-testid="pr-diff-scope-select"
              value={currentScopeValue}
              onchange={(e) => handleScopeSelect(e.currentTarget.value)}
            >
              <option value="all">All changes ({detail.commits.length} {detail.commits.length === 1 ? "commit" : "commits"})</option>
              <option value="range">Commit range (base..head)</option>
              {#each detail.commits as commit (commit.oid)}
                <option value={`commit:${commit.oid}`}>
                  {shortHash(commit.oid)} — {commit.message_headline || "(no subject)"}
                </option>
              {/each}
            </select>
          </label>
          {#if diffScopeMode === "range"}
            <label class="flex items-center gap-1 text-textMuted">
              <span>Base</span>
              <select
                class="gp-select text-micro font-mono"
                aria-label="Base commit for range diff"
                data-testid="pr-range-base-select"
                value={rangeBaseOid}
                onchange={(e) => handleRangeChange(e.currentTarget.value, rangeHeadOid)}
              >
                {#if detail.base_oid}
                  <option value={detail.base_oid}>base ({shortHash(detail.base_oid)})</option>
                {/if}
                {#each detail.commits as commit (commit.oid)}
                  <option value={commit.oid}>{shortHash(commit.oid)}</option>
                {/each}
              </select>
            </label>
            <span class="text-textMuted font-mono">..</span>
            <label class="flex items-center gap-1 text-textMuted">
              <span>Head</span>
              <select
                class="gp-select text-micro font-mono"
                aria-label="Head commit for range diff"
                data-testid="pr-range-head-select"
                value={rangeHeadOid}
                onchange={(e) => handleRangeChange(rangeBaseOid, e.currentTarget.value)}
              >
                {#each detail.commits as commit (commit.oid)}
                  <option value={commit.oid}>{shortHash(commit.oid)}</option>
                {/each}
              </select>
            </label>
          {/if}
          {#if diffScopeMode !== "all"}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-testid="pr-diff-reset-scope"
              onclick={resetToAllChanges}
            >
              All changes
            </button>
          {/if}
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
          emptyMessage={diffScopeMode === "all"
            ? "No textual file changes in this pull request."
            : "No textual file changes in the selected commit scope."}
          comments={prComments}
          onAddComment={addPrComment}
          onRemoveComment={removePrComment}
          {viewedStates}
          {viewedSyncStatus}
          {viewedSyncError}
          {viewedPendingPaths}
          onToggleViewed={(path, viewed) => viewedSync.toggle(path, viewed)}
          onRefreshViewed={() => void loadViewedState(true)}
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
