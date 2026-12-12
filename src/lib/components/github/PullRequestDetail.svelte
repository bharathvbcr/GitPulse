<script lang="ts">
  import Checkbox from "../Checkbox.svelte";
  /**
   * Bidirectional Pull Request Review Workbench.
   *
   * Reads `gh pr view` + GraphQL `reviewThreads` (write-through cached in
   * `workbench.sqlite`), hydrates durable local draft comments, runs optional
   * read-only BYOK pre-review scans configured in `.devcouncil/config.yaml`,
   * and routes every GitHub mutation (review, merge, reply_thread,
   * resolve_thread, submit_review) through `confirmAndRunPrAction`.
   */
  import {
    AlertTriangle,
    CheckCircle2,
    Clock,
    ExternalLink,
    MessageSquare,
    RefreshCw,
    ShieldAlert,
    ShieldCheck,
    XCircle,
  } from "@lucide/svelte";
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
    DevCouncilReviewConfig,
    PrMergeMethod,
    PrReviewCacheBundle,
    PrReviewVerdict,
    PreReviewReport,
    PullRequestCheck,
    PullRequestDetail,
    PullRequestDiff,
    PullRequestReviewCommentInput,
    PullRequestReviewThread,
  } from "../../github/types";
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
  let cacheBundle = $state<PrReviewCacheBundle | null>(null);
  let loadError = $state<string | null>(null);
  let actionError = $state<string | null>(null);
  let busy = $state(false);
  let reviewBody = $state("");
  let pendingEvent = $state<"COMMENT" | "APPROVE" | "REQUEST_CHANGES">("COMMENT");
  let mergeMethod = $state<PrMergeMethod>("squash");
  let deleteBranch = $state(false);
  let inflight: AsyncGuard | null = null;

  let activeTab = $state<"overview" | "files">("overview");
  let diff = $state<PullRequestDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);
  let diffGuard: AsyncGuard | null = null;
  let loadedDiffKey = "";
  let sendingComments = $state(false);
  let focusedAnchor = $state<{ filePath: string; line: number; seq: number } | null>(null);
  let anchorSeq = 0;

  let reviewConfig = $state<DevCouncilReviewConfig | null>(null);
  let preReview = $state<PreReviewReport | null>(null);
  let preReviewLoading = $state(false);
  let preReviewError = $state<string | null>(null);

  /** "Couldn't <verb> <object>. <Reason>" for an error line. */
  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  $effect(() => {
    onBusyChange?.(busy);
    return () => onBusyChange?.(false);
  });

  const reviewScopeKey = $derived(`pr:${repoPath}:${number}:${detail?.head_oid ?? ""}`);
  const prComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);

  const effectiveChecks = $derived<PullRequestCheck[]>(
    detail?.checks && detail.checks.length > 0 ? detail.checks : (cacheBundle?.checks ?? []),
  );
  const effectiveThreads = $derived<PullRequestReviewThread[]>(
    detail?.review_threads && detail.review_threads.length > 0
      ? detail.review_threads
      : (cacheBundle?.threads ?? []),
  );
  const effectiveReviews = $derived(
    detail?.reviews && detail.reviews.length > 0
      ? detail.reviews
      : (cacheBundle?.snapshot?.reviews ?? []),
  );
  const effectiveIssueComments = $derived(
    detail?.comments && detail.comments.length > 0
      ? detail.comments
      : (cacheBundle?.snapshot?.comments ?? []),
  );

  const openThreadsCount = $derived(effectiveThreads.filter((t) => !t.is_resolved).length);
  const approvalBlockedByPreReview = $derived.by(() => {
    if (!preReview) return false;
    if (reviewConfig && !reviewConfig.block_approval_on_critical) return false;
    return (
      preReview.recommendation === "block" ||
      preReview.counts.critical > 0 ||
      preReview.findings.some((f) => f.severity === "error" && f.category === "security")
    );
  });

  const byokBadgeLabel = $derived.by(() => {
    if (preReview?.provider_label) return preReview.provider_label;
    const byok = reviewConfig?.byok;
    if (!byok) return "Static · Read-only";
    const provider = byok.provider === "bedrock" ? "Bedrock" : "Local";
    return `BYOK ${provider} · ${byok.model}`;
  });

  async function hydrateCacheAndConfig(guard: AsyncGuard) {
    try {
      const [bundle, config] = await Promise.all([
        invoke<PrReviewCacheBundle>("cmd_pr_review_cache_get", { repoPath, prNumber: number }).catch(
          () => null,
        ),
        invoke<DevCouncilReviewConfig>("cmd_devcouncil_review_config", { repoPath }).catch(
          () => null,
        ),
      ]);
      if (!guard.isLive()) return;
      if (config) reviewConfig = config;
      if (bundle) {
        cacheBundle = bundle;
        const scope = `pr:${repoPath}:${number}:${detail?.head_oid ?? bundle.snapshot?.head_oid ?? ""}`;
        reviewCommentsStore.bindPersistence(scope, { repoPath, prNumber: number });
        if (bundle.drafts.length > 0 && reviewCommentsStore.forScope(scope).length === 0) {
          reviewCommentsStore.hydrateScope(scope, bundle.drafts);
        }
      }
    } catch {
      // Cache hydration is best-effort.
    }
  }

  async function load() {
    inflight?.cancel();
    const guard = createAsyncGuard();
    inflight = guard;
    loadError = null;
    void hydrateCacheAndConfig(guard);
    try {
      const next = await invoke<PullRequestDetail>("cmd_github_pr_view", { repoPath, number });
      if (guard.isLive()) {
        detail = next;
        const scope = `pr:${repoPath}:${number}:${next.head_oid}`;
        reviewCommentsStore.bindPersistence(scope, { repoPath, prNumber: number });
        if (cacheBundle && cacheBundle.drafts.length > 0 && reviewCommentsStore.forScope(scope).length === 0) {
          reviewCommentsStore.hydrateScope(scope, cacheBundle.drafts);
        }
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

  $effect(() => {
    if (detail) {
      reviewCommentsStore.bindPersistence(reviewScopeKey, { repoPath, prNumber: number });
    }
  });

  const open = $derived(detail?.state === "OPEN");

  async function run(action: Parameters<typeof confirmAndRunPrAction>[1], done: string) {
    if (busy) return;
    busy = true;
    actionError = null;
    try {
      const result = await confirmAndRunPrAction(repoPath, action, slug, { pr: detail });
      if (!result) return;
      if (action.kind === "review" || action.kind === "submit_review") {
        reviewBody = "";
      }
      if (action.kind === "submit_review") {
        reviewCommentsStore.clearScope(reviewScopeKey);
      }
      onChanged(`${result.output || done}${result.policy ? ` — ${verdictLabel(result.policy)}` : ""}`);
      // The list reload may drop this pull request and unmount the row; the
      // effect's teardown then cancels this read, so it is not wasted work.
      await load();
    } catch (error) {
      actionError =
        action.kind === "merge"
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

  async function replyToThread(threadId: string, body: string) {
    await run(
      { kind: "reply_thread", number, thread_id: threadId, body },
      "Replied to review thread.",
    );
  }

  async function resolveThread(threadId: string, resolved: boolean) {
    await run(
      { kind: "resolve_thread", number, thread_id: threadId, resolved },
      resolved ? "Resolved review thread." : "Reopened review thread.",
    );
  }

  function publishPendingReview() {
    if (!detail) return;
    const inlineComments: PullRequestReviewCommentInput[] = prComments.map((c) => ({
      path: c.filePath,
      line: c.endLine,
      side: c.side === "old" ? "LEFT" : "RIGHT",
      body: c.note,
    }));
    void run(
      {
        kind: "submit_review",
        number,
        event: pendingEvent,
        body: reviewBody,
        comments: inlineComments,
        commit_id: detail.head_oid || null,
      },
      `Published review with ${inlineComments.length} inline comment${inlineComments.length === 1 ? "" : "s"}.`,
    );
  }

  function addPrComment(input: Omit<AddReviewCommentInput, "scopeKey">) {
    reviewCommentsStore.bindPersistence(reviewScopeKey, { repoPath, prNumber: number });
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

  async function loadDiff(force = false): Promise<PullRequestDiff | null> {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (!force && loadedDiffKey === key && diff !== null) return diff;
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
        return next;
      }
      return null;
    } catch (error) {
      if (guard.isLive()) diffError = failure("load", `#${number} files`, error);
      return null;
    } finally {
      if (guard.isLive()) diffLoading = false;
    }
  }

  async function runPreReviewScan() {
    if (!detail || preReviewLoading) return;
    preReviewLoading = true;
    preReviewError = null;
    try {
      const loadedDiff = diff ?? (await loadDiff());
      if (!loadedDiff) {
        preReviewError = diffError || "Could not load pull request diff for pre-review.";
        return;
      }
      const report = await invoke<PreReviewReport>("cmd_pre_review_scan", {
        repoPath,
        branch: detail.head_ref,
        baseOid: detail.base_ref,
        headOid: detail.head_oid,
        diffText: loadedDiff.patch,
      });
      preReview = report;
    } catch (error) {
      preReviewError = failure("run", "pre-review scan", error);
    } finally {
      preReviewLoading = false;
    }
  }

  function selectTab(tab: "overview" | "files") {
    activeTab = tab;
    if (tab === "files") void loadDiff();
  }

  function jumpToFileAnchor(filePath: string, line: number | null | undefined) {
    const targetLine = line && line > 0 ? line : 1;
    activeTab = "files";
    anchorSeq += 1;
    focusedAnchor = { filePath, line: targetLine, seq: anchorSeq };
    void loadDiff();
  }

  function checkTone(check: PullRequestCheck): "ok" | "danger" | "warn" | "neutral" {
    const value = (check.conclusion || check.status || "").toUpperCase();
    if (value === "SUCCESS" || value === "NEUTRAL" || value === "SKIPPED") return "ok";
    if (
      value === "FAILURE" ||
      value === "ERROR" ||
      value === "TIMED_OUT" ||
      value === "ACTION_REQUIRED" ||
      value === "STARTUP_FAILURE" ||
      value === "CANCELLED"
    ) {
      return "danger";
    }
    if (value === "PENDING" || value === "IN_PROGRESS" || value === "QUEUED") return "warn";
    return "neutral";
  }

  function findingTone(severity: string): "danger" | "warn" | "neutral" {
    if (severity === "critical" || severity === "error") return "danger";
    if (severity === "warning") return "warn";
    return "neutral";
  }

  $effect(() => {
    void `${repoPath}:${number}`;
    diffGuard?.cancel();
    activeTab = "overview";
    diff = null;
    diffLoading = false;
    diffError = null;
    loadedDiffKey = "";
    preReview = null;
    preReviewError = null;
    focusedAnchor = null;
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
    <!-- Workbench Header Bar -->
    <div class="flex flex-wrap items-center justify-between gap-2 pb-1">
      <div class="space-y-1 min-w-0">
        <div class="flex flex-wrap items-center gap-2">
          <span class="gp-chip" data-tone={open ? (detail.is_draft ? "neutral" : "ok") : "neutral"}>
            {detail.is_draft ? "draft" : detail.state.toLowerCase()}
          </span>
          <span class="font-mono text-textMuted">#{detail.number}</span>
          <span class="font-semibold text-textPrimary truncate">{detail.title}</span>
        </div>
        <div class="flex flex-wrap gap-x-3 gap-y-1 text-meta text-textMuted font-mono">
          <span>by {detail.author || "unknown"}</span>
          <span>{detail.head_ref} → {detail.base_ref} @ {shortHash(detail.head_oid)}</span>
          <span><span class="text-ok">+{detail.additions}</span> <span class="text-danger">−{detail.deletions}</span> in {detail.changed_files} files</span>
          <span>CI {detail.ci_status}</span>
          <span>{detail.mergeable.toLowerCase()} · {detail.merge_state.toLowerCase()}</span>
          {#if detail.review_decision}<span>{detail.review_decision.toLowerCase().replace("_", " ")}</span>{/if}
        </div>
      </div>

      <div class="gp-segmented inline-flex p-0.5!" class:gp-liquid-tabs={macos} role="tablist" aria-label="Pull request view">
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
    </div>

    <!-- Split-Pane Review Workbench: Primary 2/3 Canvas + Persistent 1/3 Inspector Rail -->
    <div class="grid grid-cols-1 lg:grid-cols-12 gap-3 items-start" data-testid="pr-review-workbench">
      <!-- Left Primary Canvas (2/3) -->
      <div class="lg:col-span-8 min-w-0 space-y-3">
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
              threads={effectiveThreads}
              {focusedAnchor}
              onAddComment={addPrComment}
              onRemoveComment={removePrComment}
              onReplyThread={replyToThread}
              onResolveThread={resolveThread}
            />
          {/if}
        {:else}
          {#if detail.body.trim()}
            <div class="max-h-56 overflow-auto whitespace-pre-wrap text-textPrimary/90 font-sans leading-relaxed rounded-lg border border-border/65 bg-background/50 p-3">{detail.body}</div>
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

          {#if effectiveReviews.length > 0 || effectiveIssueComments.length > 0}
            <div class="space-y-2 rounded-lg border border-border/65 bg-surface/40 p-2.5">
              <div class="gp-label text-textMuted">
                Activity ({effectiveReviews.length + effectiveIssueComments.length})
              </div>
              <div class="space-y-1.5 max-h-48 overflow-y-auto">
                {#each effectiveReviews as rev (rev.id || `${rev.author}:${rev.submitted_at}`)}
                  <div class="rounded border border-border/35 bg-background/70 px-2.5 py-1.5 space-y-0.5">
                    <div class="flex items-center justify-between gap-2 text-micro">
                      <span class="font-medium text-textPrimary">{rev.author || "reviewer"}</span>
                      <span class="gp-chip" data-tone={rev.state === "APPROVED" ? "ok" : rev.state === "CHANGES_REQUESTED" ? "danger" : "neutral"}>
                        {rev.state.toLowerCase().replace("_", " ")}
                      </span>
                    </div>
                    {#if rev.body.trim()}
                      <p class="whitespace-pre-wrap break-words text-textPrimary/85">{rev.body}</p>
                    {/if}
                  </div>
                {/each}
                {#each effectiveIssueComments as ic (ic.id || `${ic.author}:${ic.created_at}`)}
                  <div class="rounded border border-border/35 bg-background/70 px-2.5 py-1.5 space-y-0.5">
                    <div class="flex items-center justify-between gap-2 text-micro text-textMuted">
                      <span class="font-medium text-textPrimary">{ic.author || "commenter"}</span>
                      {#if ic.created_at}
                        <span class="font-mono text-micro">{ic.created_at.slice(0, 16).replace("T", " ")}</span>
                      {/if}
                    </div>
                    <p class="whitespace-pre-wrap break-words text-textPrimary/85">{ic.body}</p>
                  </div>
                {/each}
              </div>
            </div>
          {/if}

          {#if open}
            <div class="space-y-1.5">
              {#if approvalBlockedByPreReview}
                <div class="gp-notice" data-tone="danger" role="status">
                  <ShieldAlert size={13} class="shrink-0" />
                  <span>Pre-review flagged critical or security-error findings; quick approval is blocked until resolved.</span>
                </div>
              {/if}
              <textarea
                class="gp-field-multi w-full min-h-16 font-sans"
                placeholder="Review comment (required to comment or request changes)"
                aria-label="Review comment for #{number}"
                bind:value={reviewBody}
                disabled={busy || locked}
              ></textarea>
              <div class="flex flex-wrap gap-1.5">
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={busy || locked || approvalBlockedByPreReview}
                  onclick={() => review("approve")}
                >Approve…</button>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={busy || locked || !reviewBody.trim()}
                  onclick={() => review("comment")}
                >Comment…</button>
                <button
                  type="button"
                  class="gp-btn"
                  data-size="sm"
                  disabled={busy || locked || !reviewBody.trim()}
                  onclick={() => review("request_changes")}
                >Request changes…</button>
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
      </div>

      <!-- Right Persistent Inspector Rail (1/3) -->
      <aside
        class="lg:col-span-4 min-w-0 flex flex-col rounded-xl border border-edge bg-surface/60 overflow-hidden"
        aria-label="Pull request review inspector"
        data-testid="pr-inspector-rail"
      >
        <div class="p-3 space-y-3 max-h-[34rem] overflow-y-auto">
          <!-- Checks Section -->
          <section class="space-y-1.5" data-testid="pr-inspector-checks">
            <div class="flex items-center justify-between gap-2">
              <h4 class="gp-label text-textMuted">
                Checks ({effectiveChecks.length})
              </h4>
              <span class="gp-chip" data-tone={detail.ci_status === "success" ? "ok" : detail.ci_status === "failure" ? "danger" : detail.ci_status === "pending" ? "warn" : "neutral"}>
                {detail.ci_status}
              </span>
            </div>
            {#if effectiveChecks.length === 0}
              <div class="text-micro text-textMuted italic">No status checks reported.</div>
            {:else}
              <div class="space-y-1">
                {#each effectiveChecks as check, idx (`${check.name}:${idx}`)}
                  {@const tone = checkTone(check)}
                  <div class="flex items-center justify-between gap-2 rounded border border-border/35 bg-background/70 px-2 py-1 text-micro">
                    <span class="flex items-center gap-1.5 min-w-0">
                      {#if tone === "ok"}
                        <CheckCircle2 size={12} class="shrink-0 text-ok" />
                      {:else if tone === "danger"}
                        <XCircle size={12} class="shrink-0 text-danger" />
                      {:else if tone === "warn"}
                        <Clock size={12} class="shrink-0 text-warn" />
                      {:else}
                        <Clock size={12} class="shrink-0 text-textMuted" />
                      {/if}
                      <span class="truncate text-textPrimary">{check.name}</span>
                    </span>
                    <span class="flex items-center gap-1 shrink-0 font-mono text-micro text-textMuted">
                      <span>{(check.conclusion || check.status || "unknown").toLowerCase()}</span>
                      {#if check.details_url}
                        <a
                          href={check.details_url}
                          target="_blank"
                          rel="noreferrer"
                          class="text-accent hover:underline"
                          aria-label={`Open ${check.name} check details`}
                        >
                          <ExternalLink size={10} />
                        </a>
                      {/if}
                    </span>
                  </div>
                {/each}
              </div>
            {/if}
          </section>

          <!-- Reviews & Inline Threads Section -->
          <section class="space-y-1.5 pt-2" data-testid="pr-inspector-threads">
            <div class="flex items-center justify-between gap-2">
              <h4 class="gp-label text-textMuted">
                Reviews &amp; Threads ({effectiveThreads.length})
              </h4>
              {#if openThreadsCount > 0}
                <span class="gp-chip" data-tone="warn">{openThreadsCount} open</span>
              {/if}
            </div>
            {#if effectiveThreads.length === 0}
              <div class="text-micro text-textMuted italic">No inline review threads yet.</div>
            {:else}
              <div class="space-y-1.5">
                {#each effectiveThreads as thread (thread.id)}
                  {@const first = thread.comments[0]}
                  <button
                    type="button"
                    class="w-full text-left rounded border border-border/35 bg-background/70 hover:border-accent/35 px-2.5 py-1.5 space-y-1 transition-colors"
                    onclick={() => jumpToFileAnchor(thread.path, thread.line ?? thread.original_line)}
                  >
                    <div class="flex items-center justify-between gap-1.5">
                      <span class="flex items-center gap-1 font-mono text-micro text-accent truncate">
                        <MessageSquare size={11} class="shrink-0" />
                        <span class="truncate">{thread.path}:{thread.line ?? thread.original_line ?? 1}</span>
                      </span>
                      <span class="gp-chip shrink-0" data-tone={thread.is_resolved ? "ok" : "warn"}>
                        {thread.is_resolved ? "Resolved" : "Open"}
                      </span>
                    </div>
                    {#if first}
                      <div class="text-micro text-textMuted truncate">
                        <span class="font-medium text-textPrimary">{first.author}:</span> {first.body}
                      </div>
                    {/if}
                  </button>
                {/each}
              </div>
            {/if}
          </section>

          <!-- BYOK Pre-Review (Inspect Mode) Section -->
          <section class="space-y-2 pt-2" data-testid="pr-inspector-pre-review">
            <div class="flex items-center justify-between gap-2">
              <h4 class="gp-label text-textMuted">
                BYOK Pre-Review (Inspect)
              </h4>
              <span class="gp-chip" data-tone="neutral">{byokBadgeLabel}</span>
            </div>

            {#if preReviewError}
              <div class="gp-notice" data-tone="danger" role="alert">{preReviewError}</div>
            {/if}

            {#if preReview}
              <div class="flex flex-wrap items-center gap-1.5 text-micro">
                <span class="gp-chip" data-tone={preReview.recommendation === "approve" ? "ok" : preReview.recommendation === "block" ? "danger" : "warn"}>
                  {preReview.recommendation.replace("_", " ")}
                </span>
                <span class="font-mono text-textMuted">
                  {preReview.counts.critical + preReview.counts.error} errors · {preReview.counts.warning} warnings
                </span>
                {#if preReview.redactions_applied > 0}
                  <span class="gp-chip" data-tone="accent">{preReview.redactions_applied} redacted</span>
                {/if}
              </div>
              {#if preReview.byok_note}
                <div class="text-micro text-textMuted">{preReview.byok_note}</div>
              {/if}
              {#if preReview.findings.length === 0}
                <div class="flex items-center gap-1.5 text-micro text-ok">
                  <ShieldCheck size={13} />
                  <span>No inspect-mode issues found in this diff.</span>
                </div>
              {:else}
                <div class="space-y-1">
                  {#each preReview.findings as finding (finding.id)}
                    <button
                      type="button"
                      class="w-full text-left rounded border border-border/35 bg-background/70 hover:border-accent/35 px-2 py-1.5 space-y-0.5 transition-colors"
                      onclick={() => jumpToFileAnchor(finding.file, finding.line)}
                    >
                      <div class="flex items-center justify-between gap-1.5">
                        <span class="font-mono text-micro text-textPrimary truncate">
                          {finding.file}{finding.line ? `:${finding.line}` : ""}
                        </span>
                        <span class="gp-chip shrink-0" data-tone={findingTone(finding.severity)}>
                          {finding.severity}
                        </span>
                      </div>
                      <div class="text-micro text-textMuted flex items-start gap-1">
                        <AlertTriangle size={11} class="shrink-0 mt-0.5 text-warn" />
                        <span class="line-clamp-2">{finding.message}</span>
                      </div>
                    </button>
                  {/each}
                </div>
              {/if}
            {:else}
              <div class="text-micro text-textMuted">
                Read-only static + optional BYOK diff scan with secret redaction.
              </div>
            {/if}

            <button
              type="button"
              class="gp-btn w-full justify-center"
              data-size="sm"
              disabled={preReviewLoading}
              data-testid="pr-run-pre-review"
              onclick={() => void runPreReviewScan()}
            >
              <RefreshCw size={11} class={preReviewLoading ? "animate-spin" : ""} />
              <span>{preReviewLoading ? "Scanning diff…" : preReview ? "Re-run pre-review" : "Run pre-review"}</span>
            </button>
          </section>
        </div>

        <!-- Pinned Pending Drafts Footer -->
        <div class="bg-background/80 p-3 space-y-2" data-testid="pr-inspector-footer">
          <div class="flex items-center justify-between gap-2 text-micro">
            <span class="font-medium text-textPrimary" data-testid="pr-pending-drafts-count">
              {prComments.length} pending draft comment{prComments.length === 1 ? "" : "s"}
            </span>
            <span class="font-mono text-micro text-textMuted">SQLite local</span>
          </div>
          {#if open}
            <div class="flex items-center gap-1.5">
              <select
                class="gp-select text-micro"
                aria-label="Pending review verdict"
                bind:value={pendingEvent}
                disabled={busy || locked}
              >
                <option value="COMMENT">Comment</option>
                <option value="APPROVE" disabled={approvalBlockedByPreReview}>Approve</option>
                <option value="REQUEST_CHANGES">Request changes</option>
              </select>
              <button
                type="button"
                class="gp-btn flex-1 justify-center"
                data-variant="primary"
                data-size="sm"
                disabled={busy || locked || (prComments.length === 0 && !reviewBody.trim()) || (pendingEvent === "APPROVE" && approvalBlockedByPreReview)}
                data-testid="pr-publish-pending-review"
                onclick={publishPendingReview}
              >
                Publish pending review…
              </button>
            </div>
          {/if}
        </div>
      </aside>
    </div>
  {/if}
  {#if actionError}<div class="gp-notice" data-tone="danger" role="alert">{actionError}</div>{/if}
</div>
