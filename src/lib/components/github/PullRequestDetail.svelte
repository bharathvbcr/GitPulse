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
  import { describeFailureText } from "../../ui/copy/describeFailure";
  import Skeleton from "../Skeleton.svelte";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { harnessStore, verdictLabel } from "../../stores/harnessStore";
  import { ShieldCheck } from "@lucide/svelte";
  import PreReviewRail from "../PreReviewRail.svelte";
  import {
    promoteFindingToReviewComment,
    type PreReviewFinding,
    type PreReviewResult,
  } from "../../diff/preReview";
  import {
    checkoutPullRequestInPlace,
    confirmAndRunPrAction,
    describePrWorktree,
    openPullRequestWorktree,
    withVerdict,
  } from "../../github/prActions";
  import type { PrMergeMethod, PrReviewVerdict, PullRequestDetail, PullRequestDiff } from "../../github/types";
  import { shortHash } from "../../format";
  import UnifiedPatchView from "../UnifiedPatchView.svelte";
  import MarkdownBody from "../MarkdownBody.svelte";
  import {
    dispatchReviewCommentsToAgent,
    reviewCommentsStore,
    type AddReviewCommentInput,
  } from "../../diff/reviewComments";
  import { sendToAgentFromPage } from "../../terminal/sendFromPage";
  import { composeMaviThread } from "../../mavi/navigate";
  import { toastStore } from "../../stores/toastStore";
  import { repoStore } from "../../stores/repoStore";
  import { symbolNavigationStore } from "../../stores/symbolNavigationStore";
  import { buildDevmap, refreshDevmap } from "../../codeintel/client";
  import { isStaleSourceFreshness, resolveSymbolDefinitionResult } from "../../codeintel/inlineNavigation";
  import { requestReveal } from "../../files/revealRequests";
  import { untrack } from "svelte";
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
      if (guard.isLive()) loadError = describeFailureText({ verb: "load", object: `#${number}` }, error);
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
        ? describeFailureText({ verb: "merge", object: `#${number}` }, error)
        : describeFailureText({ verb: "submit", object: "the review" }, error);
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
      actionError = describeFailureText({ verb: "check out", object: `#${number}` }, error);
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
      actionError = describeFailureText({ verb: "open", object: `#${number} in a worktree` }, error);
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
  let rootEl: HTMLDivElement | undefined = $state();
  let devmapNotice = $state<{
    kind: "unavailable" | "stale_not_found";
    symbolName: string;
    reason: string;
    busy: boolean;
  } | null>(null);

  function nearestScrollContainer(): HTMLElement | null {
    return (rootEl?.closest?.(".gp-page") as HTMLElement | null) ?? null;
  }

  async function runPrDevmapAction(mode: "build" | "refresh") {
    if (!devmapNotice || devmapNotice.busy) return;
    devmapNotice = { ...devmapNotice, busy: true };
    try {
      const outcome = mode === "build" ? await buildDevmap(repoPath) : await refreshDevmap(repoPath);
      if (outcome.ok) {
        toastStore.success(mode === "build" ? "DevMap index built." : "DevMap index refreshed.");
        devmapNotice = null;
      } else {
        const msg = outcome.error || `Failed to ${mode} DevMap index.`;
        toastStore.error(msg);
        devmapNotice = { ...devmapNotice, busy: false, reason: msg };
      }
    } catch (err) {
      const msg = err instanceof Error ? err.message : `Failed to ${mode} DevMap index.`;
      toastStore.error(msg);
      devmapNotice = { ...devmapNotice, busy: false, reason: msg };
    }
  }

  async function handlePrSymbolClick(
    symbolName: string,
    context: { filePath: string; lineNumber: number },
  ): Promise<void> {
    if (!repoPath || !symbolName) return;
    const result = await resolveSymbolDefinitionResult(repoPath, symbolName, context.filePath);
    if (result.status === "unavailable") {
      devmapNotice = {
        kind: "unavailable",
        symbolName,
        reason: result.reason,
        busy: false,
      };
      return;
    }
    if (result.status === "not_found") {
      if (isStaleSourceFreshness(result.source_freshness)) {
        devmapNotice = {
          kind: "stale_not_found",
          symbolName,
          reason: result.source_freshness.reason || "DevMap index is behind the working tree.",
          busy: false,
        };
      } else {
        devmapNotice = null;
        toastStore.info(`No DevMap definition found for "${symbolName}".`);
      }
      return;
    }

    devmapNotice = null;
    const scroller = nearestScrollContainer();
    symbolNavigationStore.push({
      repoPath,
      tab: "work",
      section: "remote",
      filePath: context.filePath,
      lineNumber: context.lineNumber > 0 ? context.lineNumber : undefined,
      symbolName,
      prContext: {
        prNumber: number,
        slug,
        prTab: activeTab,
        scrollTop: scroller?.scrollTop ?? 0,
      },
      sourceFreshness: result.source_freshness,
      staleReason: result.source_freshness.reason ?? null,
    });
    requestReveal(result.definition.filePath, result.definition.line, 1);
    repoStore.setActiveTab("code");
  }

  $effect(() => {
    const pending = $symbolNavigationStore.pendingRestore;
    const currentTab = $repoStore.activeTab;
    if (
      !pending ||
      currentTab !== "work" ||
      pending.origin.tab !== "work" ||
      pending.origin.prContext?.prNumber !== number
    ) {
      return;
    }
    const { nonce, origin } = pending;
    const targetScroll = origin.prContext.scrollTop;
    const targetTab = origin.prContext.prTab ?? "files";
    untrack(() => {
      if (activeTab !== targetTab) {
        selectTab(targetTab);
      }
      const applyScroll = () => {
        const scroller = nearestScrollContainer();
        if (scroller) scroller.scrollTop = targetScroll;
        symbolNavigationStore.consumeRestore(nonce);
      };
      if (typeof requestAnimationFrame === "function") {
        requestAnimationFrame(applyScroll);
      } else {
        applyScroll();
      }
    });
  });

  const reviewScopeKey = $derived(`pr:${repoPath}:${number}:${detail?.head_oid ?? ""}`);
  const prComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);

  let preReviewLoading = $state(false);
  let preReviewError = $state<string | null>(null);
  let preReviewResult = $state<PreReviewResult | null>(null);
  let preReviewRailOpen = $state(false);
  let selectedFindingId = $state<string | null>(null);
  let dismissedFindingIds = $state<Set<string>>(new Set());
  let promotedFindingIds = $state<Set<string>>(new Set());

  const visiblePrFindings = $derived(
    preReviewResult
      ? preReviewResult.findings.filter((f) => !dismissedFindingIds.has(f.id))
      : [],
  );

  function resetPreReview() {
    preReviewLoading = false;
    preReviewError = null;
    preReviewResult = null;
    preReviewRailOpen = false;
    selectedFindingId = null;
    dismissedFindingIds = new Set();
    promotedFindingIds = new Set();
  }

  async function runPrPreReview() {
    if (!diff || preReviewLoading) return;
    preReviewLoading = true;
    preReviewError = null;
    preReviewRailOpen = true;
    try {
      const res = await harnessStore.preReview(repoPath, {
        kind: "raw_patch",
        patch: diff.patch,
      });
      preReviewResult = res;
      dismissedFindingIds = new Set();
      promotedFindingIds = new Set();
      selectedFindingId = res.findings[0]?.id ?? null;
    } catch (error) {
      preReviewError = failure("pre-review", `#${number}`, error);
    } finally {
      preReviewLoading = false;
    }
  }

  function promotePrFinding(finding: PreReviewFinding, snippet = "") {
    if (promotedFindingIds.has(finding.id)) return;
    const added = promoteFindingToReviewComment(reviewScopeKey, finding, snippet);
    if (added) {
      promotedFindingIds = new Set([...promotedFindingIds, finding.id]);
      toastStore.success("Added pre-review finding to review queue.");
    }
  }

  function dismissPrFinding(findingId: string) {
    dismissedFindingIds = new Set([...dismissedFindingIds, findingId]);
    if (selectedFindingId === findingId) {
      const next = visiblePrFindings.find((f) => f.id !== findingId);
      selectedFindingId = next?.id ?? null;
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
      if (guard.isLive()) diffError = describeFailureText({ verb: "load", object: `#${number} files` }, error);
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
    resetPreReview();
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

<div bind:this={rootEl} data-pr-detail={number} class="mt-2 p-3 rounded-xl border border-edge bg-background/60 text-xs space-y-3">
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
        <div class="flex flex-wrap items-center gap-2" data-testid="pr-pre-review-bar">
          <button
            type="button"
            class="gp-btn border-ok/35 bg-ok/10 text-ok"
            data-size="sm"
            disabled={preReviewLoading}
            data-testid="pr-run-pre-review"
            onclick={() => void runPrPreReview()}
          >
            <ShieldCheck size={13} />
            <span>{preReviewLoading ? "Running pre-review…" : "Run pre-review"}</span>
          </button>
          {#if preReviewResult && !preReviewRailOpen}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-testid="pr-open-pre-review-rail"
              onclick={() => (preReviewRailOpen = true)}
            >
              Pre-review findings ({visiblePrFindings.length})
            </button>
          {/if}
        </div>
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
              title="Send review comments to Mavi (agent threads)"
              onclick={() => void sendPrCommentsToAgent("mavi")}
            >
              Send to Mavi · Agent threads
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
        {#if devmapNotice}
          <div
            class="gp-notice flex items-center justify-between gap-2 font-sans"
            data-tone="warn"
            data-testid="pr-devmap-notice"
            role="status"
          >
            <span class="min-w-0 truncate">
              {#if devmapNotice.kind === "unavailable"}
                DevMap unavailable for <code class="font-mono">{devmapNotice.symbolName}</code>: {devmapNotice.reason}
              {:else}
                No definition for <code class="font-mono">{devmapNotice.symbolName}</code> ({devmapNotice.reason})
              {/if}
            </span>
            <div class="flex shrink-0 items-center gap-1.5">
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-variant="primary"
                data-testid="pr-devmap-action-btn"
                disabled={devmapNotice.busy}
                onclick={() => void runPrDevmapAction(devmapNotice?.kind === "unavailable" ? "build" : "refresh")}
              >
                {#if devmapNotice.busy}
                  {devmapNotice.kind === "unavailable" ? "Building…" : "Refreshing…"}
                {:else}
                  {devmapNotice.kind === "unavailable" ? "Build DevMap" : "Refresh DevMap"}
                {/if}
              </button>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-variant="ghost"
                onclick={() => (devmapNotice = null)}
              >
                Dismiss
              </button>
            </div>
          </div>
        {/if}
        <div class={preReviewRailOpen ? "grid grid-cols-1 lg:grid-cols-[minmax(0,1fr)_20rem] gap-2 items-start" : ""}>
          <div class="min-w-0">
            <UnifiedPatchView
              patch={diff.patch}
              repoPath={repoPath}
              truncated={diff.truncated}
              totalBytes={diff.total_bytes}
              emptyMessage="No textual file changes in this pull request."
              comments={prComments}
              onAddComment={addPrComment}
              onRemoveComment={removePrComment}
              onSymbolClick={handlePrSymbolClick}
              findings={visiblePrFindings}
              {promotedFindingIds}
              onPromoteFinding={promotePrFinding}
              onDismissFinding={dismissPrFinding}
            />
          </div>
          {#if preReviewRailOpen}
            <div class="max-h-128 overflow-hidden rounded-lg border border-edge">
              <PreReviewRail
                result={preReviewResult}
                loading={preReviewLoading}
                error={preReviewError}
                {selectedFindingId}
                dismissedIds={dismissedFindingIds}
                promotedIds={promotedFindingIds}
                onSelectFinding={(f) => (selectedFindingId = f.id)}
                onPromoteFinding={(f) => promotePrFinding(f)}
                onDismissFinding={dismissPrFinding}
                onCollapse={() => (preReviewRailOpen = false)}
                onRetry={() => void runPrPreReview()}
              />
            </div>
          {/if}
        </div>
      {/if}
    {:else}
      {#if detail.body.trim()}
      <div class="max-h-48 overflow-auto font-sans">
        <MarkdownBody source={detail.body} class="text-textPrimary/90 select-text" />
      </div>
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
