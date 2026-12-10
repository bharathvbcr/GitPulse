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
    PrStatusCheck,
    PullRequestDetail,
    PullRequestDiff,
    PullRequestFeedback,
  } from "../../github/types";
  import { shortHash } from "../../format";
  import UnifiedPatchView from "../UnifiedPatchView.svelte";
  import {
    dispatchReviewCommentsToAgent,
    reviewCommentsStore,
    type AddReviewCommentInput,
  } from "../../diff/reviewComments";
  import {
    createTaskFromPr,
    findTaskForPr,
    remoteThreadsToReviewComments,
  } from "../../workbench/githubTask";
  import type { TaskCard } from "../../workbench/client";
  import { sendToAgentFromPage } from "../../terminal/sendFromPage";
  import { composeMaviThread } from "../../mavi/navigate";
  import { toastStore } from "../../stores/toastStore";
  import { SvelteSet } from "svelte/reactivity";
  import { crossfade } from "svelte/transition";
  import { isMacOS } from "../../platform";
  import { liquidSelection } from "../../ui/transitions";
  import { openExternal as openExternalUrl } from "../../desktop/openExternal";

  const macos = isMacOS();
  const [sendSelection, receiveSelection] = crossfade(liquidSelection());

  let {
    repoPath,
    number,
    slug,
    locked = false,
    repoTasks = null,
    onChanged,
    onCheckedOut,
    onWorktreeOpened,
    onBusyChange,
    onTaskCreated,
    onOpenTasks,
  }: {
    repoPath: string;
    number: number;
    slug: string;
    /** A list-row checkout or worktree open is already in flight. */
    locked?: boolean;
    /** Existing workbench tasks for deduplication; `null` while unread. */
    repoTasks?: readonly TaskCard[] | null;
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
    /** Called when a workbench task is created from this PR. */
    onTaskCreated?: (task: TaskCard) => void;
    /** Navigates to the workbench Tasks board. */
    onOpenTasks?: () => void;
  } = $props();

  let detail = $state<PullRequestDetail | null>(null);
  let feedback = $state<PullRequestFeedback | null>(null);
  let feedbackError = $state<string | null>(null);
  let loadError = $state<string | null>(null);
  let actionError = $state<string | null>(null);
  let busy = $state(false);
  let addingTask = $state(false);
  let reviewBody = $state("");
  let mergeMethod = $state<PrMergeMethod>("squash");
  let deleteBranch = $state(false);
  let inflight: AsyncGuard | null = null;
  let feedbackInflight: AsyncGuard | null = null;

  /** "Couldn't <verb> <object>. <Reason>" for an error line. */
  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  $effect(() => {
    onBusyChange?.(busy);
    return () => onBusyChange?.(false);
  });

  async function loadFeedback() {
    feedbackInflight?.cancel();
    const guard = createAsyncGuard();
    feedbackInflight = guard;
    feedbackError = null;
    try {
      const next = await invoke<PullRequestFeedback>("cmd_github_pr_feedback", { repoPath, number });
      if (guard.isLive()) feedback = next;
    } catch (error) {
      if (guard.isLive()) feedbackError = failure("load", `#${number} review threads and checks`, error);
    }
  }

  async function load() {
    inflight?.cancel();
    const guard = createAsyncGuard();
    inflight = guard;
    loadError = null;
    void loadFeedback();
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
    return () => {
      inflight?.cancel();
      feedbackInflight?.cancel();
    };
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
  const localComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);
  let unresolvedOnly = $state(true);
  const deselectedCommentIds = new SvelteSet<string>();

  const remoteComments = $derived(
    remoteThreadsToReviewComments(feedback?.review_threads ?? [], reviewScopeKey, { unresolvedOnly }),
  );
  const totalRemoteThreads = $derived(feedback?.review_threads.length ?? 0);
  const unresolvedRemoteCount = $derived(
    (feedback?.review_threads ?? []).filter((t) => !t.is_resolved).length,
  );
  const mergedComments = $derived([...remoteComments, ...localComments]);
  const selectedCommentIds = $derived(
    new Set(mergedComments.filter((c) => !deselectedCommentIds.has(c.id)).map((c) => c.id)),
  );
  const selectedComments = $derived(
    mergedComments.filter((c) => selectedCommentIds.has(c.id)),
  );
  const linkedPrTask = $derived(findTaskForPr(repoTasks ?? null, number));

  function toggleSelectComment(id: string) {
    if (deselectedCommentIds.has(id)) deselectedCommentIds.delete(id);
    else deselectedCommentIds.add(id);
  }

  function setAllCommentsSelected(selected: boolean) {
    deselectedCommentIds.clear();
    if (!selected) {
      for (const c of mergedComments) deselectedCommentIds.add(c.id);
    }
  }

  function checkTone(check: PrStatusCheck): "ok" | "danger" | "warn" | "neutral" {
    const state = (check.conclusion || check.status || "").toUpperCase();
    if (["FAILURE", "TIMED_OUT", "ERROR", "STARTUP_FAILURE", "ACTION_REQUIRED"].includes(state)) return "danger";
    if (["SUCCESS", "NEUTRAL", "SKIPPED"].includes(state)) return "ok";
    if (["PENDING", "IN_PROGRESS", "QUEUED", "EXPECTED", "WAITING"].includes(state)) return "warn";
    return "neutral";
  }

  function addPrComment(input: Omit<AddReviewCommentInput, "scopeKey">) {
    reviewCommentsStore.add({ ...input, scopeKey: reviewScopeKey });
  }

  function removePrComment(id: string) {
    reviewCommentsStore.remove(reviewScopeKey, id);
  }

  async function sendPrCommentsToAgent(target: "terminal" | "mavi") {
    if (selectedComments.length === 0 || sendingComments) return;
    sendingComments = true;
    try {
      const res = await dispatchReviewCommentsToAgent(
        selectedComments,
        { target, checkout: repoPath, prNumber: number },
        {
          sendToTerminal: (text, checkout) => sendToAgentFromPage(text, checkout),
          sendToMavi: (text) => composeMaviThread(text),
        },
      );
      if (res.sent) {
        toastStore.success(
          target === "mavi"
            ? `Opened Mavi composer with ${selectedComments.length} review comment${selectedComments.length === 1 ? "" : "s"}.`
            : `Sent ${selectedComments.length} review comment${selectedComments.length === 1 ? "" : "s"} to agent.`,
        );
      }
    } finally {
      sendingComments = false;
    }
  }

  async function addSelectedToTasks() {
    if (!detail || addingTask || repoTasks === null) return;
    addingTask = true;
    actionError = null;
    try {
      const { task, existed } = await createTaskFromPr(detail, repoPath, repoTasks, selectedComments);
      onTaskCreated?.(task);
      toastStore.success(
        existed
          ? `PR #${number} is already tracked on the Tasks board.`
          : `Created task for PR #${number} (${selectedComments.length} review comment${selectedComments.length === 1 ? "" : "s"}).`,
      );
    } catch (error) {
      actionError = failure("create", `task for PR #${number}`, error);
    } finally {
      addingTask = false;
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
      {#if feedback?.partial_data_notice}
        <div class="gp-notice" data-tone="unknown" role="status" data-testid="pr-feedback-partial-notice">
          <span class="min-w-0 flex-1">{feedback.partial_data_notice}</span>
        </div>
      {/if}
      {#if feedbackError}
        <div class="gp-notice flex items-center justify-between gap-2" data-tone="unknown" role="status">
          <span class="min-w-0 flex-1">{feedbackError}</span>
          <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadFeedback()}>Try again</button>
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
        {#if totalRemoteThreads > 0 || localComments.length > 0}
          <div class="flex flex-wrap items-center gap-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-1.5 text-micro" data-testid="pr-review-comments-bar">
            <span class="gp-chip" data-tone="accent" data-testid="pr-review-comments-count">
              {selectedComments.length}/{mergedComments.length} selected
            </span>
            {#if totalRemoteThreads > 0}
              <label class="flex items-center gap-1 text-micro text-textMuted cursor-pointer" data-testid="pr-unresolved-filter">
                <Checkbox
                  ariaLabel="Show unresolved review threads only"
                  checked={unresolvedOnly}
                  onchange={(next) => (unresolvedOnly = next)}
                />
                <span>Unresolved only ({unresolvedRemoteCount}/{totalRemoteThreads})</span>
              </label>
            {/if}
            {#if mergedComments.length > 1}
              <button
                type="button"
                class="gp-btn"
                data-variant="ghost"
                data-size="sm"
                onclick={() => setAllCommentsSelected(selectedComments.length < mergedComments.length)}
              >
                {selectedComments.length < mergedComments.length ? "Select all" : "Deselect all"}
              </button>
            {/if}
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              disabled={sendingComments || selectedComments.length === 0}
              data-testid="pr-send-review-comments"
              onclick={() => void sendPrCommentsToAgent("terminal")}
            >
              Send {selectedComments.length} review comment{selectedComments.length === 1 ? "" : "s"} to agent
            </button>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={sendingComments || selectedComments.length === 0}
              data-testid="pr-send-review-comments-mavi"
              onclick={() => void sendPrCommentsToAgent("mavi")}
            >
              Send to Mavi
            </button>
            {#if linkedPrTask}
              <button
                type="button"
                class="gp-chip cursor-pointer"
                data-tone="accent"
                data-testid="pr-in-tasks-chip"
                onclick={() => onOpenTasks?.()}
                title={`PR #${number} is already in tasks`}
              >
                In tasks
              </button>
            {:else if repoTasks !== null}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                disabled={addingTask}
                data-testid="pr-add-threads-to-tasks"
                onclick={() => void addSelectedToTasks()}
              >
                {addingTask ? "Adding…" : "Add to tasks"}
              </button>
            {/if}
            {#if localComments.length > 0}
              <button
                type="button"
                class="gp-btn ml-auto"
                data-variant="ghost"
                data-size="sm"
                onclick={() => reviewCommentsStore.clearScope(reviewScopeKey)}
              >
                Clear local
              </button>
            {/if}
          </div>
        {/if}
        <UnifiedPatchView
          patch={diff.patch}
          truncated={diff.truncated}
          totalBytes={diff.total_bytes}
          emptyMessage="No textual file changes in this pull request."
          comments={mergedComments}
          {selectedCommentIds}
          onToggleSelectComment={toggleSelectComment}
          onAddComment={addPrComment}
          onRemoveComment={removePrComment}
        />
      {/if}
    {:else}
      {#if feedback?.partial_data_notice}
        <div class="gp-notice" data-tone="unknown" role="status" data-testid="pr-feedback-partial-notice">
          <span class="min-w-0 flex-1">{feedback.partial_data_notice}</span>
        </div>
      {/if}
      {#if feedbackError}
        <div class="gp-notice flex items-center justify-between gap-2" data-tone="unknown" role="status">
          <span class="min-w-0 flex-1">{feedbackError}</span>
          <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadFeedback()}>Try again</button>
        </div>
      {/if}
      {#if feedback && feedback.checks.length > 0}
        <div class="rounded-lg border border-border bg-surface/60 p-2 space-y-1" data-testid="pr-checks-list">
          <div class="text-micro font-mono text-textMuted">
            Checks ({feedback.checks.length}{feedback.checks_truncated ? "+" : ""})
          </div>
          <div class="flex flex-wrap gap-1.5">
            {#each feedback.checks as chk (chk.name + ":" + chk.details_url)}
              {#if chk.details_url}
                <button
                  type="button"
                  class="gp-chip cursor-pointer"
                  data-tone={checkTone(chk)}
                  onclick={() => void openExternalUrl(chk.details_url)}
                  title={`${chk.name}${chk.app_name ? ` (${chk.app_name})` : ""}: ${(chk.conclusion || chk.status || "unknown").toLowerCase()}`}
                >
                  <span>{chk.name}</span>
                  <span class="opacity-75">· {(chk.conclusion || chk.status || "unknown").toLowerCase()}</span>
                </button>
              {:else}
                <span class="gp-chip" data-tone={checkTone(chk)}>
                  <span>{chk.name}</span>
                  <span class="opacity-75">· {(chk.conclusion || chk.status || "unknown").toLowerCase()}</span>
                </span>
              {/if}
            {/each}
          </div>
        </div>
      {/if}
      {#if totalRemoteThreads > 0}
        <div class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-border bg-surface/60 px-2.5 py-1.5 text-micro">
          <span class="text-textMuted">
            Review threads: <strong class="text-textPrimary">{unresolvedRemoteCount} unresolved</strong> of {totalRemoteThreads}{feedback?.threads_truncated ? "+" : ""}
          </span>
          <button type="button" class="gp-btn" data-size="sm" onclick={() => selectTab("files")}>
            Inspect in Files
          </button>
        </div>
      {/if}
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
