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
  import { verdictLabel, type Guarded } from "../../stores/harnessStore";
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
    PullRequestReviewThread,
    PullRequestReviewThreadsReport,
  } from "../../github/types";
  import { buildPrTriageQueue, formatTriageBlockersForAgent, type PrTriageBlocker } from "../../github/prTriage";
  import { shortHash } from "../../format";
  import UnifiedPatchView, { type PatchFocusAnchor } from "../UnifiedPatchView.svelte";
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
    initialTab = "overview",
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
    /** Which tab to open initially (e.g. `"triage"` from the PR row quick action). */
    initialTab?: "overview" | "triage" | "files";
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
  let reviewThreads = $state<PullRequestReviewThread[]>([]);
  let threadsLoading = $state(false);
  let threadsError = $state<string | null>(null);
  let resolvingThreadId = $state<string | null>(null);
  let deselectedBlockerIds = $state<Record<string, boolean>>({});
  let focusAnchor = $state<PatchFocusAnchor | null>(null);
  let focusSeq = 0;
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

  async function loadThreads(guard: AsyncGuard) {
    threadsLoading = true;
    threadsError = null;
    try {
      const report = await invoke<PullRequestReviewThreadsReport>("cmd_github_pr_review_threads", {
        repoPath,
        number,
      });
      if (guard.isLive()) {
        reviewThreads = report.threads ?? [];
        threadsError = report.error ?? null;
      }
    } catch (error) {
      if (guard.isLive()) {
        threadsError = failure("load", `review threads for #${number}`, error);
      }
    } finally {
      if (guard.isLive()) threadsLoading = false;
    }
  }

  async function load() {
    inflight?.cancel();
    const guard = createAsyncGuard();
    inflight = guard;
    loadError = null;
    try {
      const next = await invoke<PullRequestDetail>("cmd_github_pr_view", { repoPath, number });
      if (guard.isLive()) {
        detail = next;
        void loadThreads(guard);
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
  let activeTab = $state<"overview" | "triage" | "files">("overview");
  let diff = $state<PullRequestDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);
  let diffGuard: AsyncGuard | null = null;
  let loadedDiffKey = "";
  let sendingComments = $state(false);

  const reviewScopeKey = $derived(`pr:${repoPath}:${number}:${detail?.head_oid ?? ""}`);
  const prComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);
  const triageBlockers = $derived(
    buildPrTriageQueue({
      checks: detail?.checks ?? [],
      threads: reviewThreads,
      localComments: prComments,
    }),
  );
  const selectedTriageBlockers = $derived(
    triageBlockers.filter((item) => !deselectedBlockerIds[item.id]),
  );

  function toggleBlockerSelected(id: string, checked: boolean) {
    deselectedBlockerIds = { ...deselectedBlockerIds, [id]: !checked };
  }

  function selectAllBlockers() {
    deselectedBlockerIds = {};
  }

  function clearBlockerSelection() {
    const next: Record<string, boolean> = {};
    for (const item of triageBlockers) next[item.id] = true;
    deselectedBlockerIds = next;
  }

  function jumpToBlocker(blocker: PrTriageBlocker) {
    if (!blocker.filePath) return;
    focusSeq += 1;
    focusAnchor = {
      filePath: blocker.filePath,
      lineNumber: blocker.line ?? 1,
      seq: focusSeq,
    };
    activeTab = "files";
    void loadDiff();
  }

  async function resolveReviewThread(threadId: string) {
    if (resolvingThreadId) return;
    resolvingThreadId = threadId;
    actionError = null;
    try {
      const result = await invoke<Guarded<boolean>>(
        "cmd_github_resolve_review_thread",
        { repoPath, threadId },
      );
      reviewThreads = reviewThreads.map((t) =>
        t.id === threadId ? { ...t, is_resolved: result.output || true } : t,
      );
      toastStore.success(
        withVerdict("Resolved review thread.", result.policy),
      );
    } catch (error) {
      actionError = failure("resolve", "the review thread", error);
    } finally {
      resolvingThreadId = null;
    }
  }

  async function sendSelectedBlockers(target: "terminal" | "mavi") {
    if (selectedTriageBlockers.length === 0 || sendingComments) return;
    sendingComments = true;
    try {
      const prompt = formatTriageBlockersForAgent(selectedTriageBlockers, {
        prNumber: number,
        title: detail?.title,
        headRef: detail?.head_ref,
      });
      if (!prompt) return;
      if (target === "mavi") {
        composeMaviThread(prompt);
        toastStore.success(
          `Opened Mavi composer with ${selectedTriageBlockers.length} PR blocker${selectedTriageBlockers.length === 1 ? "" : "s"}.`,
        );
      } else {
        const sent = await sendToAgentFromPage(prompt, repoPath);
        if (sent) {
          toastStore.success(
            `Sent ${selectedTriageBlockers.length} PR blocker${selectedTriageBlockers.length === 1 ? "" : "s"} to agent.`,
          );
        }
      }
    } finally {
      sendingComments = false;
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

  function selectTab(tab: "overview" | "triage" | "files") {
    activeTab = tab;
    if (tab === "files") void loadDiff();
  }

  $effect(() => {
    void `${repoPath}:${number}:${initialTab}`;
    diffGuard?.cancel();
    activeTab = initialTab;
    diff = null;
    diffLoading = false;
    diffError = null;
    loadedDiffKey = "";
    deselectedBlockerIds = {};
    focusAnchor = null;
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
        aria-selected={activeTab === "triage"}
        data-active={activeTab === "triage" ? "true" : "false"}
        data-testid="pr-triage-tab"
        onclick={() => selectTab("triage")}
      >
        {#if macos && activeTab === "triage"}
          <span
            class="gp-liquid-selection gp-gpu"
            aria-hidden="true"
            in:receiveSelection={{ key: "pr-detail-view" }}
            out:sendSelection={{ key: "pr-detail-view" }}
          ></span>
        {/if}
        <span>Triage ({triageBlockers.length})</span>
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
    {#if activeTab === "triage"}
      <div class="space-y-2" data-testid="pr-triage-queue">
        {#if threadsError}
          <div class="gp-notice" data-tone="unknown" role="status">
            <span>{threadsError}</span>
          </div>
        {/if}
        {#if threadsLoading && triageBlockers.length === 0}
          <Skeleton variant="text" count={3} />
        {:else if triageBlockers.length === 0}
          <div class="rounded-lg border border-edge bg-surface/60 px-3 py-2 text-meta text-textMuted">
            No failing CI checks, unresolved review threads, or local draft comments on #{number}.
          </div>
        {:else}
          <div class="flex flex-wrap items-center gap-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-1.5 text-micro">
            <span class="gp-chip" data-tone="accent">
              {selectedTriageBlockers.length}/{triageBlockers.length} selected
            </span>
            <button
              type="button"
              class="gp-btn"
              data-variant="primary"
              data-size="sm"
              disabled={sendingComments || selectedTriageBlockers.length === 0}
              data-testid="pr-triage-send-agent"
              onclick={() => void sendSelectedBlockers("terminal")}
            >
              Send selected to agent
            </button>
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              disabled={sendingComments || selectedTriageBlockers.length === 0}
              data-testid="pr-triage-send-mavi"
              onclick={() => void sendSelectedBlockers("mavi")}
            >
              Send to Mavi
            </button>
            <button
              type="button"
              class="gp-btn ml-auto"
              data-variant="ghost"
              data-size="sm"
              onclick={selectAllBlockers}
            >
              Select all
            </button>
            <button
              type="button"
              class="gp-btn"
              data-variant="ghost"
              data-size="sm"
              onclick={clearBlockerSelection}
            >
              Clear
            </button>
          </div>

          <div class="space-y-1.5">
            {#each triageBlockers as blocker (blocker.id)}
              {@const checked = !deselectedBlockerIds[blocker.id]}
              <div
                class="rounded-lg border border-edge bg-surface/70 px-2.5 py-2 flex items-start gap-2"
                data-testid="pr-triage-blocker"
                data-kind={blocker.kind}
              >
                <div class="pt-0.5">
                  <Checkbox
                    ariaLabel={`Select blocker ${blocker.title}`}
                    {checked}
                    onchange={(next) => toggleBlockerSelected(blocker.id, next)}
                  />
                </div>
                <div class="min-w-0 flex-1 space-y-0.5">
                  <div class="flex flex-wrap items-center gap-1.5">
                    <span
                      class="gp-chip"
                      data-tone={blocker.kind === "ci_check" ? "danger" : blocker.kind === "review_thread" ? "warn" : "accent"}
                    >
                      {blocker.kind === "ci_check" ? "CI check" : blocker.kind === "review_thread" ? "GitHub thread" : "Local draft"}
                    </span>
                    {#if blocker.filePath}
                      <button
                        type="button"
                        class="font-mono text-micro text-accent hover:underline truncate text-left"
                        data-testid="pr-triage-jump"
                        onclick={() => jumpToBlocker(blocker)}
                      >
                        {blocker.title}
                      </button>
                    {:else}
                      <span class="font-mono text-micro text-textPrimary truncate">{blocker.title}</span>
                    {/if}
                    {#if blocker.author}
                      <span class="text-micro text-textMuted">@{blocker.author}</span>
                    {/if}
                    {#if blocker.outdated}
                      <span class="gp-chip" data-tone="neutral">outdated</span>
                    {/if}
                  </div>
                  <p class="text-micro text-textPrimary/90 whitespace-pre-wrap break-words">{blocker.summary}</p>
                </div>
                <div class="flex items-center gap-1 shrink-0">
                  {#if blocker.filePath}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      onclick={() => jumpToBlocker(blocker)}
                    >
                      Jump
                    </button>
                  {/if}
                  {#if blocker.threadId}
                    <button
                      type="button"
                      class="gp-btn"
                      data-size="sm"
                      disabled={resolvingThreadId !== null}
                      data-testid="pr-triage-resolve"
                      onclick={() => blocker.threadId && void resolveReviewThread(blocker.threadId)}
                    >
                      {resolvingThreadId === blocker.threadId ? "Resolving…" : "Resolve"}
                    </button>
                  {/if}
                  {#if blocker.localCommentId}
                    <button
                      type="button"
                      class="gp-btn"
                      data-variant="ghost"
                      data-size="sm"
                      onclick={() => blocker.localCommentId && removePrComment(blocker.localCommentId)}
                    >
                      Remove
                    </button>
                  {/if}
                </div>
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
          {focusAnchor}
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
