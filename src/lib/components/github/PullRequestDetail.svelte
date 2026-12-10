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
  import type { PrMergeMethod, PrReviewVerdict, PullRequestCheck, PullRequestDetail, PullRequestDiff } from "../../github/types";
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
  import { ChevronDown, ChevronRight, ExternalLink, FileText } from "@lucide/svelte";
  import { openExternal as openExternalUrl } from "../../desktop/openExternal";
  import { relativeAge } from "../../github/remoteFilter";
  import {
    buildDiscussionTimeline,
    checkStatusClass,
    reviewStateLabel,
    reviewStateTone,
    shouldExpandChecksByDefault,
    shouldExpandDiscussionByDefault,
  } from "../../github/prOverview";
  import RunLogModal from "./RunLogModal.svelte";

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
  let checksOpen = $state(false);
  let discussionOpen = $state(false);
  let disclosureInitKey = $state("");
  let logModalOpen = $state(false);
  let logModalTarget = $state<{ runId: number; title: string; url: string } | null>(null);

  const checks = $derived(detail?.checks ?? []);
  const failedCheckCount = $derived(checks.filter((c) => c.status === "failure").length);
  const discussion = $derived(buildDiscussionTimeline(detail?.comments, detail?.reviews));
  const discussionTruncated = $derived(Boolean(detail?.comments_truncated || detail?.reviews_truncated));

  function openCheckLog(check: PullRequestCheck) {
    if (check.run_id === null) return;
    logModalTarget = {
      runId: check.run_id,
      title: check.workflow_name && check.workflow_name !== check.name
        ? `${check.workflow_name} / ${check.name}`
        : check.name,
      url: check.url,
    };
    logModalOpen = true;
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
    disclosureInitKey = "";
    checksOpen = false;
    discussionOpen = false;
    logModalOpen = false;
    logModalTarget = null;
    return () => {
      diffGuard?.cancel();
    };
  });

  $effect(() => {
    if (!detail) return;
    const key = `${repoPath}:${number}`;
    if (disclosureInitKey === key) return;
    disclosureInitKey = key;
    checksOpen = shouldExpandChecksByDefault(detail.checks);
    discussionOpen = shouldExpandDiscussionByDefault(
      buildDiscussionTimeline(detail.comments, detail.reviews).length,
      Boolean(detail.comments_truncated || detail.reviews_truncated),
    );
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

    <section class="rounded-lg border border-edge bg-surface/50" data-testid="pr-overview-checks">
      <button
        type="button"
        class="flex w-full items-center justify-between gap-2 px-2.5 py-1.5 text-left text-meta font-medium text-textPrimary hover:bg-surface/80 rounded-lg"
        aria-expanded={checksOpen}
        aria-controls="pr-checks-{number}"
        onclick={() => (checksOpen = !checksOpen)}
      >
        <span class="flex items-center gap-1.5 min-w-0">
          {#if checksOpen}
            <ChevronDown size={13} class="shrink-0 text-textMuted" />
          {:else}
            <ChevronRight size={13} class="shrink-0 text-textMuted" />
          {/if}
          <span>Checks</span>
          <span class="gp-chip" data-kind="count" data-tone="neutral">{checks.length}</span>
          {#if failedCheckCount > 0}
            <span class="gp-chip" data-tone="danger">{failedCheckCount} failed</span>
          {/if}
        </span>
        <span class="font-mono text-micro {checkStatusClass(detail.ci_status)}">{detail.ci_status}</span>
      </button>
      {#if checksOpen}
        <div id="pr-checks-{number}" class="px-2.5 pb-2 pt-1 space-y-1.5">
          {#if checks.length === 0}
            <div class="text-meta text-textMuted italic">No checks reported.</div>
          {:else}
            <div class="max-h-56 overflow-auto space-y-1">
              {#each checks as check, i (`${check.name}:${check.url}:${i}`)}
                <div class="flex items-center justify-between gap-2 rounded-md border border-edge bg-background/70 px-2 py-1" data-testid="pr-check-row">
                  <div class="min-w-0 flex-1">
                    <div class="flex items-center gap-1.5 min-w-0">
                      <span class="font-mono text-micro shrink-0 {checkStatusClass(check.status)}">{check.status}</span>
                      <span class="truncate text-textPrimary font-medium">{check.name}</span>
                      {#if check.workflow_name && check.workflow_name !== check.name}
                        <span class="truncate text-micro text-textMuted font-mono">· {check.workflow_name}</span>
                      {/if}
                    </div>
                  </div>
                  <div class="flex items-center gap-1 shrink-0">
                    {#if check.status === "failure" && check.run_id !== null}
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        data-testid="pr-check-view-log"
                        onclick={() => openCheckLog(check)}
                      >
                        <FileText size={12} />
                        <span>View failed log</span>
                      </button>
                    {:else if check.url}
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        data-testid="pr-check-external-link"
                        title="Open check on GitHub"
                        aria-label={`Open check ${check.name}`}
                        onclick={() => void openExternalUrl(check.url)}
                      >
                        <ExternalLink size={12} />
                        <span>Open</span>
                      </button>
                    {/if}
                  </div>
                </div>
              {/each}
            </div>
            {#if detail.checks_truncated}
              <div class="flex items-center justify-between gap-2 text-meta text-warn pt-1">
                <span>Showing the first {checks.length} checks; more exist on GitHub.</span>
                <button type="button" class="text-accent underline shrink-0" onclick={() => detail && void openExternalUrl(`${detail.url}/checks`)}>
                  View all checks
                </button>
              </div>
            {/if}
          {/if}
        </div>
      {/if}
    </section>

    <section class="rounded-lg border border-edge bg-surface/50" data-testid="pr-overview-discussion">
      <button
        type="button"
        class="flex w-full items-center justify-between gap-2 px-2.5 py-1.5 text-left text-meta font-medium text-textPrimary hover:bg-surface/80 rounded-lg"
        aria-expanded={discussionOpen}
        aria-controls="pr-discussion-{number}"
        onclick={() => (discussionOpen = !discussionOpen)}
      >
        <span class="flex items-center gap-1.5 min-w-0">
          {#if discussionOpen}
            <ChevronDown size={13} class="shrink-0 text-textMuted" />
          {:else}
            <ChevronRight size={13} class="shrink-0 text-textMuted" />
          {/if}
          <span>Recent discussion</span>
          <span class="gp-chip" data-kind="count" data-tone="neutral">{discussion.length}</span>
          {#if discussionTruncated}
            <span class="gp-chip" data-tone="warn">capped</span>
          {/if}
        </span>
      </button>
      {#if discussionOpen}
        <div id="pr-discussion-{number}" class="px-2.5 pb-2 pt-1 space-y-2">
          {#if discussionTruncated}
            <div class="gp-notice flex items-center justify-between gap-2" data-tone="warn" role="status" data-testid="pr-discussion-truncated">
              <span>Showing the most recent comments and reviews; older discussion exists on GitHub.</span>
              <button
                type="button"
                class="gp-btn shrink-0"
                data-size="sm"
                onclick={() => detail && void openExternalUrl(detail.url)}
              >
                <ExternalLink size={12} />
                <span>View full thread on GitHub</span>
              </button>
            </div>
          {/if}
          {#if discussion.length === 0}
            <div class="text-meta text-textMuted italic">No comments or reviews yet.</div>
          {:else}
            <div class="max-h-64 overflow-auto space-y-2">
              {#each discussion as entry (entry.key)}
                <div class="rounded-md border border-edge bg-background/70 px-2.5 py-2 space-y-1" data-testid="pr-discussion-item">
                  <div class="flex flex-wrap items-center justify-between gap-2 text-micro text-textMuted font-mono">
                    <div class="flex items-center gap-1.5 min-w-0">
                      <span class="font-medium text-textPrimary">{entry.author}</span>
                      {#if entry.kind === "review" && entry.state}
                        <span class="gp-chip" data-tone={reviewStateTone(entry.state)}>{reviewStateLabel(entry.state)}</span>
                      {/if}
                      {#if relativeAge(entry.timestamp, Date.now())}
                        <span>{relativeAge(entry.timestamp, Date.now())}</span>
                      {/if}
                    </div>
                    {#if entry.url}
                      <button
                        type="button"
                        class="gp-icon-btn"
                        title="Open on GitHub"
                        aria-label={`Open ${entry.author}'s ${entry.kind} on GitHub`}
                        onclick={() => void openExternalUrl(entry.url)}
                      >
                        <ExternalLink size={12} />
                      </button>
                    {/if}
                  </div>
                  {#if entry.body.trim()}
                    <div class="whitespace-pre-wrap break-words font-sans text-xs text-textPrimary/90 leading-relaxed">{entry.body}</div>
                  {/if}
                </div>
              {/each}
            </div>
          {/if}
        </div>
      {/if}
    </section>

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

<RunLogModal
  bind:open={logModalOpen}
  {repoPath}
  runId={logModalTarget?.runId ?? null}
  title={logModalTarget?.title ?? ""}
  url={logModalTarget?.url ?? ""}
/>
