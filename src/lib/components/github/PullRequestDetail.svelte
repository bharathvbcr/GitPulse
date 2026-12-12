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
  import { ChevronDown, ChevronRight, ExternalLink, FileText, Loader, PanelRightOpen, RefreshCw, Search, ShieldCheck } from "@lucide/svelte";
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
    reviewCommentsToInlinePayload,
    runPrThreadAction,
    withVerdict,
  } from "../../github/prActions";
  import type {
    PrMergeMethod,
    PrReviewVerdict,
    PullRequestCheck,
    PullRequestDetail,
    PullRequestDiff,
    PullRequestFilePatch,
    PullRequestFilesPage,
    PullRequestReviewThread,
    PullRequestReviewThreads,
    PullRequestTimelinePage,
  } from "../../github/types";
  import {
    forgeKindLabel,
    forgePrNoun,
    forgePrPrefix,
    type ForgeCapabilities,
    type ForgeKind,
  } from "../../forge/client";
  import { shortHash } from "../../format";
  import UnifiedPatchView from "../UnifiedPatchView.svelte";
  import MarkdownBody from "../MarkdownBody.svelte";
  import {
    applyPatchToUnifiedFile,
    splitUnifiedPatch,
    unifiedPatchFileFromPrEntry,
    type UnifiedPatchFile,
  } from "../../diff/unifiedPatch";
  import ReviewCommentsDrawer from "../ReviewCommentsDrawer.svelte";
  import ReviewInspectorRail from "./ReviewInspectorRail.svelte";
  import {
    createPrReviewSession,
    type PrReviewSession,
    type PrReviewSessionState,
  } from "../../github/prReviewSession";
  import RunInspectorDrawer from "./RunInspectorDrawer.svelte";
  import {
    filterTimelineItems,
    mergeTimelinePages,
    prTimelineCache,
    prTimelineCacheKey,
    reviewVerdictLabel,
    reviewVerdictTone,
    timelineFilterCounts,
    type TimelineFilter,
  } from "../../github/runInspector";
  import {
    dispatchReviewCommentsToAgent,
    partitionReviewCommentsForAgent,
    reviewCommentsStore,
    type AddReviewCommentInput,
    type ReviewComment,
  } from "../../diff/reviewComments";
  import { prViewedScopeKey, viewedFilesStore } from "../../diff/viewedFiles";
  import { sendToAgentFromPage } from "../../terminal/sendFromPage";
  import { composeMaviThread } from "../../mavi/navigate";
  import { toastStore } from "../../stores/toastStore";
  import { repoStore } from "../../stores/repoStore";
  import { symbolNavigationStore } from "../../stores/symbolNavigationStore";
  import { buildDevmap, refreshDevmap } from "../../codeintel/client";
  import { buildFailureReason } from "../../codeintel/types";
  import { isStaleSourceFreshness, resolveSymbolDefinitionResult } from "../../codeintel/inlineNavigation";
  import { requestReveal } from "../../files/revealRequests";
  import { untrack } from "svelte";
  import { crossfade } from "svelte/transition";
  import { isMacOS } from "../../platform";
  import { liquidSelection } from "../../ui/transitions";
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
  import {
    dispatchPromptToAgent,
    formatPrFeedbackForAgent,
    selectDefaultPrFeedback,
  } from "../../github/agentHandoff";

  const macos = isMacOS();
  const [sendSelection, receiveSelection] = crossfade(liquidSelection());

  let {
    repoPath,
    number,
    slug,
    forgeKind = "git_hub",
    capabilities = null,
    remoteName = null,
    locked = false,
    onChanged,
    onCheckedOut,
    onWorktreeOpened,
    onBusyChange,
    onOpenReviewDrawer,
  }: {
    repoPath: string;
    number: number;
    slug: string;
    forgeKind?: ForgeKind | null;
    capabilities?: ForgeCapabilities | null;
    remoteName?: string | null;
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
    /** Launches the dedicated full-height PR review drawer for this pull request. */
    onOpenReviewDrawer?: () => void;
  } = $props();

  const resolvedKind = $derived<ForgeKind>(forgeKind ?? "git_hub");
  const prPrefix = $derived(forgePrPrefix(resolvedKind));
  const prNoun = $derived(forgePrNoun(resolvedKind));
  const forgeName = $derived(forgeKindLabel(resolvedKind));
  const caps = $derived<ForgeCapabilities>(
    capabilities ?? {
      diffs: true,
      approvals: true,
      merges: true,
      pipelines: true,
      releases: resolvedKind === "git_hub",
      comments: true,
      checkout: resolvedKind !== "bitbucket",
    },
  );

  type PrActiveAction =
    | "worktree"
    | "checkout"
    | "approve"
    | "comment"
    | "request_changes"
    | "merge"
    | "pending_submit"
    | "pending_discard"
    | "inline_review";

  let detail = $state<PullRequestDetail | null>(null);
  let loadError = $state<string | null>(null);
  let actionError = $state<string | null>(null);
  let activeAction = $state<PrActiveAction | null>(null);
  const busy = $derived(activeAction !== null);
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
      const next = await invoke<PullRequestDetail>(
        "cmd_github_pr_view",
        remoteName ? { repoPath, number, remoteName } : { repoPath, number },
      );
      if (guard.isLive()) detail = next;
    } catch (error) {
      if (guard.isLive()) loadError = describeFailureText({ verb: "load", object: `${prPrefix}${number}` }, error);
    }
  }

  $effect(() => {
    void number;
    void remoteName;
    void load();
    return () => inflight?.cancel();
  });

  const open = $derived(detail?.state === "OPEN");

  async function run(
    action: Parameters<typeof confirmAndRunPrAction>[1],
    done: string,
    kind: Exclude<PrActiveAction, "worktree" | "checkout">,
  ) {
    if (busy || locked) return;
    activeAction = kind;
    actionError = null;
    try {
      const result = await confirmAndRunPrAction(repoPath, action, slug, {
        pr: detail,
        forgeKind: resolvedKind,
        remoteName,
      });
      if (!result) return;
      reviewBody = "";
      onChanged(`${result.output || done}${result.policy ? ` — ${verdictLabel(result.policy)}` : ""}`);
      // The list reload may drop this pull request and unmount the row; the
      // effect's teardown then cancels this read, so it is not wasted work.
      await load();
    } catch (error) {
      actionError = action.kind === "merge"
        ? describeFailureText({ verb: "merge", object: `${prPrefix}${number}` }, error)
        : describeFailureText({ verb: "submit", object: "the review" }, error);
    } finally {
      activeAction = null;
    }
  }

  async function checkoutInPlace() {
    if (busy || locked) return;
    activeAction = "checkout";
    actionError = null;
    try {
      const result = await checkoutPullRequestInPlace(repoPath, number, remoteName);
      onCheckedOut(withVerdict(result.output || `Checked out ${prNoun.toLowerCase()} ${prPrefix}${number} in place.`, result.policy));
    } catch (error) {
      actionError = describeFailureText({ verb: "check out", object: `${prPrefix}${number}` }, error);
    } finally {
      activeAction = null;
    }
  }

  async function openInWorktree() {
    if (busy || locked) return;
    activeAction = "worktree";
    actionError = null;
    try {
      const result = await openPullRequestWorktree(repoPath, number, remoteName);
      (onWorktreeOpened ?? onChanged)(withVerdict(describePrWorktree(result.output), result.policy));
    } catch (error) {
      actionError = describeFailureText({ verb: "open", object: `#${number} in a worktree` }, error);
    } finally {
      activeAction = null;
    }
  }

  function review(verdict: PrReviewVerdict) {
    void run({ kind: "review", number, verdict, body: reviewBody }, "Review submitted.", verdict);
  }

  function merge() {
    if (!detail) return;
    void run(
      { kind: "merge", number, method: mergeMethod, delete_branch: deleteBranch, head_oid: detail.head_oid },
      `Merged #${number}.`,
      "merge",
    );
  }
  const PR_FILES_PER_PAGE = 100;
  const MAX_GITHUB_PR_FILES = 3_000;

  let activeTab = $state<"overview" | "files" | "checks" | "timeline">("overview");
  let prFiles = $state<UnifiedPatchFile[]>([]);
  let filesPage = $state(0);
  let hasMoreFiles = $state(false);
  let filesLoaded = $state(false);
  /** Non-GitHub forges return one bounded diff; these carry its truncation state. */
  let diffTruncated = $state(false);
  let diffTotalBytes = $state<number | undefined>(undefined);
  let diffLoading = $state(false);
  let loadingMoreFiles = $state(false);
  let diffError = $state<string | null>(null);
  let diffGuard: AsyncGuard | null = null;
  let loadedDiffKey = "";
  /** Commit the Files tab is filtered to (`""` = the whole pull request). GitHub only. */
  let selectedCommitSha = $state("");
  let reviewThreads = $state<PullRequestReviewThread[]>([]);
  let threadsLoading = $state(false);
  let threadsError = $state<string | null>(null);
  let threadsGuard: AsyncGuard | null = null;
  let loadedThreadsKey = "";
  let threadBusyId = $state<string | null>(null);
  let inlineReviewVerdict = $state<PrReviewVerdict>("comment");
  let inlineReviewSummary = $state("");
  let sendingTarget = $state<"terminal" | "mavi" | null>(null);
  const sendingComments = $derived(sendingTarget !== null);
  let activePrBatchIndex = $state(0);
  let patchView = $state<UnifiedPatchView>();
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
    const notice = { ...devmapNotice, busy: true };
    devmapNotice = notice;
    try {
      const outcome = mode === "build" ? await buildDevmap(repoPath) : await refreshDevmap(repoPath);
      if (outcome.ok) {
        toastStore.success(mode === "build" ? "DevMap index built." : "DevMap index refreshed.");
        devmapNotice = null;
      } else {
        const msg = buildFailureReason(outcome, `Failed to ${mode} DevMap index.`);
        toastStore.error(msg);
        devmapNotice = { ...notice, busy: false, reason: msg };
      }
    } catch (err) {
      const msg = err instanceof Error ? err.message : `Failed to ${mode} DevMap index.`;
      toastStore.error(msg);
      devmapNotice = { ...notice, busy: false, reason: msg };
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

  const activeViewTab = $derived($repoStore.activeTab);
  $effect(() => {
    const pending = $symbolNavigationStore.pendingRestore;
    const currentTab = activeViewTab;
    if (
      !pending ||
      currentTab !== "work" ||
      pending.origin.tab !== "work" ||
      pending.origin.prContext?.prNumber !== number
    ) {
      return;
    }
    const { nonce, origin } = pending;
    const prContext = origin.prContext;
    if (!prContext) return;
    const targetScroll = prContext.scrollTop;
    const targetTab = prContext.prTab ?? "files";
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

  let loadingFilePaths = $state<Set<string>>(new Set());
  let filePatchErrors = $state<Record<string, string>>({});
  let filePatchNotices = $state<Record<string, string>>({});

  function formatByteSize(bytes: number): string {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  const maxFilesNotice = $derived(
    resolvedKind === "git_hub" && detail && detail.changed_files > MAX_GITHUB_PR_FILES
      ? `GitHub's REST API lists at most ${MAX_GITHUB_PR_FILES.toLocaleString()} files per pull request (this PR has ${detail.changed_files.toLocaleString()} changed files).`
      : null,
  );

  // Viewer-owned GitHub PENDING draft review (#181), synced through
  // cmd_github_pr_review_state / cmd_github_pr_review_mutation. Published
  // threads stay on `reviewThreads` above (cmd_github_pr_review_threads).
  let inspectorOpen = $state(true);
  const showInspector = $derived(resolvedKind === "git_hub" && inspectorOpen);

  const reviewSession = $derived<PrReviewSession>(createPrReviewSession({ repoPath, number, slug }));
  let reviewState = $state<PrReviewSessionState>({
    phase: "idle",
    pullRequestId: "",
    remoteHeadOid: "",
    expectedHeadOid: "",
    headDrifted: false,
    viewerLogin: "",
    pendingReview: null,
    error: null,
    syncingIds: [],
  });

  $effect(() => {
    const session = reviewSession;
    const unsubscribe = session.subscribe((next) => {
      reviewState = next;
    });
    return () => {
      unsubscribe();
      session.reset();
    };
  });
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

  let timeline = $state<PullRequestTimelinePage | null>(null);
  let timelineLoading = $state(false);
  let timelineLoadingMore = $state(false);
  let timelineError = $state<string | null>(null);
  let timelineFilter = $state<TimelineFilter>("all");
  let timelineGuard: AsyncGuard | null = null;
  let loadedTimelineKey = "";

  let inspectedCheck = $state<PullRequestCheck | null>(null);

  const failedChecksCount = $derived(
    (detail?.checks ?? []).filter((c) => c.status === "failure").length,
  );
  const inFlightChecksCount = $derived(
    (detail?.checks ?? []).filter((c) => c.status === "pending").length,
  );
  const passedChecksCount = $derived(
    (detail?.checks ?? []).filter((c) => c.status === "success").length,
  );
  const firstFailedActionsCheck = $derived(
    (detail?.checks ?? []).find((c) => c.status === "failure" && c.run_id !== null) ?? null,
  );

  const timelineCounts = $derived(timelineFilterCounts(timeline?.items ?? []));
  const visibleTimelineItems = $derived(
    filterTimelineItems(timeline?.items ?? [], timelineFilter),
  );

  const reviewScopeKey = $derived(`pr:${repoPath}:${number}:${detail?.head_oid ?? ""}`);
  const prComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);
  // Viewed state is scoped per commit so ticking a file in one commit's diff
  // does not hide it in the whole-PR view.
  // Same key the full-height review drawer uses, so both views share ticks.
  const viewedScopeKey = $derived(
    prViewedScopeKey(repoPath, number, detail?.head_oid ?? "", selectedCommitSha),
  );
  const viewedPaths = $derived(new Set($viewedFilesStore[viewedScopeKey] ?? []));

  function togglePrFileViewed(filePath: string, viewed: boolean) {
    viewedFilesStore.setViewed(viewedScopeKey, filePath, viewed);
  }
  const prCommentBatches = $derived(
    partitionReviewCommentsForAgent(prComments, { prNumber: number }),
  );

  $effect(() => {
    // Clamp when the batch list changes; the index itself is not a trigger.
    const index = untrack(() => activePrBatchIndex);
    if (prCommentBatches.length === 0) {
      if (index !== 0) activePrBatchIndex = 0;
    } else if (index >= prCommentBatches.length) {
      activePrBatchIndex = prCommentBatches.length - 1;
    }
  });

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
    if (!filesLoaded || preReviewLoading) return;
    preReviewLoading = true;
    preReviewError = null;
    preReviewRailOpen = true;
    try {
      // The Files tab pages files (and may hold only some patches), so the
      // pre-review reads the whole pull request diff once, on demand.
      // The head OID keys the backend's streamed diff cache, so re-running the
      // pre-review on an unchanged head does not re-download the diff.
      const headOid = detail?.head_oid || undefined;
      const full = await invoke<PullRequestDiff>(
        "cmd_github_pr_diff",
        remoteName ? { repoPath, number, remoteName, headOid } : { repoPath, number, headOid },
      );
      const res = await harnessStore.preReview(repoPath, {
        kind: "raw_patch",
        patch: full.patch,
      });
      preReviewResult = res;
      dismissedFindingIds = new Set();
      promotedFindingIds = new Set();
      selectedFindingId = res.findings[0]?.id ?? null;
    } catch (error) {
      preReviewError = describeFailureText({ verb: "pre-review", object: `${prPrefix}${number}` }, error);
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

  function updatePrComment(id: string, note: string) {
    reviewCommentsStore.update(reviewScopeKey, id, note);
  }

  function removePrComment(id: string) {
    reviewCommentsStore.remove(reviewScopeKey, id);
  }

  function jumpToDiffLine(filePath: string, line: number, side: "old" | "new" = "new") {
    void patchView?.jumpToComment({ filePath, startLine: line, side });
  }

  /** Pending GitHub review comments are a GitHub-only feature (gh api graphql). */
  function loadPendingReview() {
    if (resolvedKind !== "git_hub") return;
    void reviewSession.load(detail?.head_oid ?? "");
  }

  async function handleSubmitPendingReview(verdict: PrReviewVerdict, body: string) {
    if (busy || locked) return;
    activeAction = "pending_submit";
    actionError = null;
    try {
      const outcome = await reviewSession.submitPendingReview(verdict, body, { pr: detail });
      if (outcome.submitted) {
        onChanged(outcome.message || "Submitted pending review.");
        await Promise.all([load(), loadReviewThreads(true)]);
      }
    } catch (error) {
      actionError = describeFailureText({ verb: "submit", object: "the pending review" }, error);
    } finally {
      activeAction = null;
    }
  }

  async function handleDiscardPendingReview() {
    if (busy || locked) return;
    activeAction = "pending_discard";
    actionError = null;
    try {
      const outcome = await reviewSession.discardPendingReview({ pr: detail });
      if (outcome.discarded) {
        toastStore.success(outcome.message || "Discarded pending review.");
        await load();
      }
    } catch (error) {
      actionError = describeFailureText({ verb: "discard", object: "the pending review" }, error);
    } finally {
      activeAction = null;
    }
  }

  async function publishInlineReview() {
    if (!detail || !open || prComments.length === 0 || busy || locked) return;
    if (!detail.head_oid) return;
    // Inline review publishing goes through gh; other forges have no inline path yet.
    if (resolvedKind !== "git_hub") return;
    activeAction = "inline_review";
    actionError = null;
    try {
      const action = {
        kind: "review" as const,
        number,
        verdict: inlineReviewVerdict,
        body: inlineReviewSummary,
        head_oid: detail.head_oid,
        comments: reviewCommentsToInlinePayload(prComments),
      };
      const result = await confirmAndRunPrAction(repoPath, action, slug, {
        pr: detail,
        forgeKind: resolvedKind,
        remoteName,
      });
      if (!result) return;
      const publishedCount = prComments.length;
      reviewCommentsStore.clearScope(reviewScopeKey);
      inlineReviewSummary = "";
      onChanged(
        withVerdict(
          `Published review with ${publishedCount} inline comment${publishedCount === 1 ? "" : "s"}.`,
          result.policy,
        ),
      );
      await Promise.all([load(), loadReviewThreads(true)]);
    } catch (error) {
      actionError = describeFailureText({ verb: "publish", object: "the review" }, error);
    } finally {
      activeAction = null;
    }
  }

  async function handleReplyThread(threadId: string, body: string) {
    if (threadBusyId || busy || locked) return;
    threadBusyId = threadId;
    actionError = null;
    try {
      const result = await runPrThreadAction(repoPath, { kind: "reply", thread_id: threadId, body });
      toastStore.success(withVerdict("Posted reply to review thread.", result.policy));
      await loadReviewThreads(true);
    } catch (error) {
      actionError = describeFailureText({ verb: "reply to", object: "the review thread" }, error);
    } finally {
      threadBusyId = null;
    }
  }

  async function handleToggleThreadResolved(threadId: string, resolve: boolean) {
    if (threadBusyId || busy || locked) return;
    threadBusyId = threadId;
    actionError = null;
    try {
      const result = await runPrThreadAction(repoPath, {
        kind: resolve ? "resolve" : "unresolve",
        thread_id: threadId,
      });
      toastStore.success(
        withVerdict(resolve ? "Resolved review thread." : "Reopened review thread.", result.policy),
      );
      await loadReviewThreads(true);
    } catch (error) {
      actionError = describeFailureText({ verb: resolve ? "resolve" : "reopen", object: "the review thread" }, error);
    } finally {
      threadBusyId = null;
    }
  }

  function jumpToPrComment(comment: ReviewComment) {
    void patchView?.jumpToComment(comment);
  }

  async function sendPrCommentsToAgent(target: "terminal" | "mavi", batchIndex = activePrBatchIndex) {
    if (prComments.length === 0 || sendingComments) return;
    sendingTarget = target;
    actionError = null;
    try {
      const res = await dispatchReviewCommentsToAgent(
        prComments,
        { target, checkout: repoPath, prNumber: number, batchIndex },
        {
          sendToTerminal: (text, checkout) => sendToAgentFromPage(text, checkout),
          sendToMavi: (text) => composeMaviThread(text),
        },
      );
      if (res.sent) {
        const countLabel = `${res.includedCount} review comment${res.includedCount === 1 ? "" : "s"}`;
        if (res.omittedCount > 0) {
          const remainingBatches = res.batchCount - 1;
          const remainingLabel = `${res.omittedCount} comment${res.omittedCount === 1 ? "" : "s"} remaining in ${remainingBatches} other batch${remainingBatches === 1 ? "" : "es"}.`;
          toastStore.warning(
            target === "mavi"
              ? `Opened Mavi composer with batch ${res.batchIndex + 1} of ${res.batchCount} (${countLabel}). ${remainingLabel}`
              : `Sent batch ${res.batchIndex + 1} of ${res.batchCount} (${countLabel}) to agent. ${remainingLabel}`,
          );
          if (res.batchIndex + 1 < res.batchCount) {
            activePrBatchIndex = res.batchIndex + 1;
          }
        } else {
          toastStore.success(
            target === "mavi"
              ? `Opened Mavi composer with ${countLabel}.`
              : `Sent ${countLabel} to agent.`,
          );
        }
      } else {
        const message = !res.text
          ? "Review comments could not be formatted to send."
          : target === "mavi"
            ? "Couldn't open Mavi composer with review comments."
            : "Couldn't send review comments to an agent.";
        actionError = message;
        if (!res.text) {
          toastStore.error(message);
        }
      }
    } catch (error) {
      const message = target === "mavi"
        ? describeFailureText({ verb: "open", object: "Mavi composer" }, error)
        : describeFailureText({ verb: "send", object: "review comments to an agent" }, error);
      actionError = message;
      toastStore.error(message);
    } finally {
      sendingTarget = null;
    }
  }

  // Remote PR feedback (failing checks, teammate reviews with substance, and
  // conversation comments) framed as untrusted data and bounded to the agent
  // message limit before it reaches a terminal agent or Mavi.
  const remoteFeedback = $derived(detail ? selectDefaultPrFeedback(detail) : null);
  const remoteFeedbackCount = $derived(
    (remoteFeedback?.checks?.length ?? 0) +
      (remoteFeedback?.reviews?.length ?? 0) +
      (remoteFeedback?.comments?.length ?? 0),
  );
  let sendingRemoteFeedback = $state(false);

  async function sendRemoteFeedbackToAgent(target: "terminal" | "mavi") {
    if (!remoteFeedback || remoteFeedbackCount === 0 || sendingRemoteFeedback) return;
    sendingRemoteFeedback = true;
    try {
      const res = await dispatchPromptToAgent(
        formatPrFeedbackForAgent(remoteFeedback),
        { target, checkout: repoPath },
        {
          sendToTerminal: (text, checkout) => sendToAgentFromPage(text, checkout),
          sendToMavi: (text) => composeMaviThread(text),
        },
      );
      if (res.sent) {
        const label = `${remoteFeedbackCount} feedback item${remoteFeedbackCount === 1 ? "" : "s"}`;
        toastStore.success(
          target === "mavi" ? `Opened Mavi composer with ${label}.` : `Sent ${label} to agent.`,
        );
      }
    } finally {
      sendingRemoteFeedback = false;
    }
  }

  async function loadFilePatch(filePath: string) {
    if (loadingFilePaths.has(filePath)) return;
    const guard = diffGuard;
    const nextLoading = new Set(loadingFilePaths);
    nextLoading.add(filePath);
    loadingFilePaths = nextLoading;

    if (filePath in filePatchErrors) {
      const { [filePath]: _removed, ...rest } = filePatchErrors;
      filePatchErrors = rest;
    }

    try {
      const res = await invoke<PullRequestFilePatch>("cmd_github_pr_file_patch", {
        repoPath,
        number,
        filePath,
      });
      if (guard && !guard.isLive()) return;
      prFiles = prFiles.map((file) =>
        file.path === filePath
          ? applyPatchToUnifiedFile(file, res.patch, {
              truncated: res.truncated,
              totalBytes: res.total_bytes,
            })
          : file,
      );
      if (res.truncated) {
        filePatchNotices = {
          ...filePatchNotices,
          [filePath]: `This file's patch exceeded the 4 MB per-file safety limit (${formatByteSize(res.total_bytes)} read) and was truncated. Open the PR on GitHub or check it out locally to inspect the full file.`,
        };
      }
    } catch (error) {
      if (guard && !guard.isLive()) return;
      filePatchErrors = {
        ...filePatchErrors,
        [filePath]: describeFailureText({ verb: "load", object: `patch for ${filePath}` }, error),
      };
    } finally {
      const after = new Set(loadingFilePaths);
      after.delete(filePath);
      loadingFilePaths = after;
    }
  }

  let contextNotice = $state<string | null>(null);

  async function loadPrFileLines(filePath: string): Promise<readonly string[] | null> {
    const headOid = selectedCommitSha || detail?.head_oid;
    if (!repoPath || !headOid) return null;
    contextNotice = null;
    try {
      const raw = await invoke<string>("cmd_get_file_content", {
        repoPath,
        filePath,
        commitId: headOid,
      });
      const split = raw.split(/\r?\n/);
      if (split.length > 0 && split[split.length - 1] === "") split.pop();
      return split;
    } catch (error) {
      contextNotice = describeFailureText({ verb: "load context for", object: filePath }, error);
      return null;
    }
  }

  async function loadDiff(force = false) {
    const commitSha = resolvedKind === "git_hub" ? selectedCommitSha : "";
    const key = `${repoPath}:${remoteName ?? ""}:${number}:${detail?.head_oid ?? ""}:${commitSha}`;
    if (!force && loadedDiffKey === key && filesLoaded) return;
    diffGuard?.cancel();
    const guard = createAsyncGuard();
    diffGuard = guard;
    diffLoading = true;
    diffError = null;
    contextNotice = null;
    try {
      // GitHub pages files through its REST API; other forges have no paginated
      // files endpoint, so they read the whole diff through the forge registry.
      // A single commit has no paginated files endpoint: read its bounded diff.
      const page =
        resolvedKind === "git_hub" && !commitSha
          ? await invoke<PullRequestFilesPage>("cmd_github_pr_files", {
              repoPath,
              number,
              page: 1,
              perPage: PR_FILES_PER_PAGE,
            })
          : null;
      const fullDiff =
        page !== null
          ? null
          : commitSha
            ? await invoke<PullRequestDiff>("cmd_github_pr_commit_diff", {
                repoPath,
                number,
                commitSha,
              })
            : await invoke<PullRequestDiff>(
                "cmd_github_pr_diff",
                remoteName ? { repoPath, number, remoteName } : { repoPath, number },
              );
      if (guard.isLive()) {
        if (page) {
          prFiles = page.files.map(unifiedPatchFileFromPrEntry);
          filesPage = page.page;
          hasMoreFiles = page.has_next_page;
          diffTruncated = false;
          diffTotalBytes = undefined;
        } else if (fullDiff) {
          prFiles = splitUnifiedPatch(fullDiff.patch);
          filesPage = 1;
          hasMoreFiles = false;
          diffTruncated = fullDiff.truncated;
          diffTotalBytes = fullDiff.total_bytes;
        }
        filesLoaded = true;
        filePatchErrors = {};
        filePatchNotices = {};
        loadingFilePaths = new Set();
        loadedDiffKey = key;
        // Pre-fetch patches for the first 2 auto-expanded files if GitHub omitted them.
        const initialCount = prFiles.length <= 6 ? prFiles.length : Math.min(2, prFiles.length);
        for (let i = 0; i < initialCount; i += 1) {
          const entry = prFiles[i];
          if (entry.patchLoaded === false) {
            void loadFilePatch(entry.path);
          }
        }
      }
    } catch (error) {
      if (guard.isLive()) {
        diffError = commitSha
          ? describeFailureText({ verb: "load", object: `commit ${shortHash(commitSha)}` }, error)
          : describeFailureText({ verb: "load", object: `${prPrefix}${number} files` }, error);
      }
    } finally {
      if (guard.isLive()) diffLoading = false;
    }
  }

  async function loadReviewThreads(force = false) {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (!force && loadedThreadsKey === key) return;
    // Review threads are read through `gh api graphql`, so only GitHub remotes have them.
    if (resolvedKind !== "git_hub") return;
    threadsGuard?.cancel();
    const guard = createAsyncGuard();
    threadsGuard = guard;
    threadsLoading = true;
    threadsError = null;
    try {
      const next = await invoke<PullRequestReviewThreads>("cmd_github_pr_review_threads", {
        repoPath,
        number,
      });
      if (guard.isLive()) {
        reviewThreads = next.threads;
        loadedThreadsKey = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
      }
    } catch (error) {
      if (guard.isLive()) threadsError = describeFailureText({ verb: "load", object: `#${number} review threads` }, error);
    } finally {
      if (guard.isLive()) threadsLoading = false;
    }
  }

  async function loadMoreFiles() {
    if (loadingMoreFiles || !hasMoreFiles) return;
    const guard = diffGuard;
    loadingMoreFiles = true;
    try {
      const nextPage = filesPage + 1;
      const page = await invoke<PullRequestFilesPage>("cmd_github_pr_files", {
        repoPath,
        number,
        page: nextPage,
        perPage: PR_FILES_PER_PAGE,
      });
      if (guard && !guard.isLive()) return;
      const seen = new Set(prFiles.map((f) => f.path));
      const appended = page.files
        .filter((f) => !seen.has(f.filename))
        .map(unifiedPatchFileFromPrEntry);
      prFiles = [...prFiles, ...appended];
      filesPage = page.page;
      hasMoreFiles = page.has_next_page;
    } catch (error) {
      if (guard && !guard.isLive()) return;
      diffError = describeFailureText({ verb: "load", object: `page ${filesPage + 1} of #${number} files` }, error);
    } finally {
      if (!guard || guard.isLive()) loadingMoreFiles = false;
    }
  }

  function selectCommit(nextSha: string) {
    if (nextSha === selectedCommitSha) return;
    selectedCommitSha = nextSha;
    prFiles = [];
    filesLoaded = false;
    hasMoreFiles = false;
    diffError = null;
    loadedDiffKey = "";
    if (activeTab === "files") void loadDiff(true);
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
        timelineError = describeFailureText({ verb: "load", object: `#${number} timeline` }, error);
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
    if (tab === "files") {
      void loadDiff();
      void loadReviewThreads();
      loadPendingReview();
    }
    if (tab === "timeline") void loadTimeline();
  }

  $effect(() => {
    void `${repoPath}:${number}`;
    diffGuard?.cancel();
    threadsGuard?.cancel();
    timelineGuard?.cancel();
    activeTab = "overview";
    selectedCommitSha = "";
    prFiles = [];
    filesPage = 0;
    hasMoreFiles = false;
    filesLoaded = false;
    diffTruncated = false;
    diffTotalBytes = undefined;
    diffLoading = false;
    loadingMoreFiles = false;
    diffError = null;
    loadingFilePaths = new Set();
    filePatchErrors = {};
    filePatchNotices = {};
    contextNotice = null;
    loadedDiffKey = "";
    resetPreReview();
    reviewThreads = [];
    threadsLoading = false;
    threadsError = null;
    loadedThreadsKey = "";
    inlineReviewSummary = "";
    inlineReviewVerdict = "comment";
    disclosureInitKey = "";
    checksOpen = false;
    discussionOpen = false;
    logModalOpen = false;
    logModalTarget = null;
    timeline = null;
    timelineLoading = false;
    timelineLoadingMore = false;
    timelineError = null;
    timelineFilter = "all";
    loadedTimelineKey = "";
    inspectedCheck = null;
    return () => {
      diffGuard?.cancel();
      threadsGuard?.cancel();
      timelineGuard?.cancel();
    };
  });

  $effect(() => {
    if (detail?.head_oid) {
      reviewSession.setExpectedHeadOid(detail.head_oid);
    }
  });

  $effect(() => {
    if (!detail) return;
    const key = `${repoPath}:${number}`;
    if (untrack(() => disclosureInitKey) === key) return;
    disclosureInitKey = key;
    checksOpen = shouldExpandChecksByDefault(detail.checks);
    discussionOpen = shouldExpandDiscussionByDefault(
      buildDiscussionTimeline(detail.comments, detail.reviews).length,
      Boolean(detail.comments_truncated || detail.reviews_truncated),
    );
  });

  /** Clearing the selection re-runs the effect below, which then reloads the whole-PR diff. */
  function clearSelectedCommit() {
    selectedCommitSha = "";
  }

  $effect(() => {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (
      selectedCommitSha &&
      detail &&
      !(detail.commits ?? []).some((commit) => commit.oid === selectedCommitSha)
    ) {
      // The selected commit left the PR (force-push): fall back to all changes;
      // the key mismatch below reloads the whole-PR diff.
      clearSelectedCommit();
      return;
    }
    const commitSha = resolvedKind === "git_hub" ? selectedCommitSha : "";
    const diffKey = `${repoPath}:${remoteName ?? ""}:${number}:${detail?.head_oid ?? ""}:${commitSha}`;
    if (activeTab === "files" && detail && loadedDiffKey !== "" && loadedDiffKey !== diffKey && !diffLoading && !diffError) {
      void loadDiff();
      loadPendingReview();
    }
    if (activeTab === "files" && detail && loadedThreadsKey !== "" && loadedThreadsKey !== key && !threadsLoading && !threadsError) {
      void loadReviewThreads();
    }
    const tlKey = prTimelineCacheKey(repoPath, number, detail?.head_oid ?? "");
    if (activeTab === "timeline" && detail && loadedTimelineKey !== "" && loadedTimelineKey !== tlKey && !timelineLoading && !timelineError) {
      void loadTimeline();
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
    <div class="my-2 flex flex-wrap items-center justify-between gap-2">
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
      {#if caps.diffs}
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
      {/if}
      {#if resolvedKind === "git_hub"}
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
          <span>Checks ({detail.checks?.length ?? 0})</span>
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
      {/if}
    </div>
    {#if onOpenReviewDrawer}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-testid="pr-detail-open-review-drawer"
        onclick={onOpenReviewDrawer}
      >
        Open review drawer
      </button>
    {/if}
    </div>
    {#if activeTab === "files"}
      {#if resolvedKind === "git_hub" && (detail.commits?.length ?? 0) > 0}
        <div class="flex flex-wrap items-center gap-2 text-micro text-textMuted">
          <label class="flex items-center gap-1.5 min-w-0 flex-1">
            <span class="shrink-0">Commit</span>
            <select
              class="gp-select min-w-0 max-w-full flex-1 font-mono text-micro"
              aria-label="Filter pull request diff by commit"
              data-testid="pr-commit-selector"
              value={selectedCommitSha}
              disabled={diffLoading}
              onchange={(e) => selectCommit((e.currentTarget as HTMLSelectElement).value)}
            >
              <option value="">All changes ({detail.commits.length} commit{detail.commits.length === 1 ? "" : "s"})</option>
              {#each detail.commits as commit (commit.oid)}
                <option value={commit.oid}>
                  {shortHash(commit.oid)} · {commit.message_headline || "(no commit message)"}{commit.author ? ` (${commit.author})` : ""}
                </option>
              {/each}
            </select>
          </label>
        </div>
      {/if}
      {#if diffLoading && !filesLoaded}
        <Skeleton variant="text" count={4} />
      {:else if diffError && !filesLoaded}
        <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
          <span>{diffError}</span>
          <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadDiff(true)}>Try again</button>
        </div>
      {:else if filesLoaded}
        {#if diffError}
          <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
            <span>{diffError}</span>
            <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadMoreFiles()}>Try again</button>
          </div>
        {/if}
        {#if threadsError}
          <div class="gp-notice flex items-center justify-between gap-2" data-tone="warn" role="status" data-testid="pr-review-threads-degraded">
            <span class="min-w-0 flex-1">{threadsError}</span>
            <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadReviewThreads(true)}>Try again</button>
          </div>
        {/if}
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
          {#if resolvedKind === "git_hub" && !inspectorOpen}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-testid="review-inspector-expand-btn"
              onclick={() => (inspectorOpen = true)}
            >
              <PanelRightOpen size={12} />
              <span>
                Review Inspector{#if (reviewState.pendingReview?.comments.length ?? 0) > 0} ({reviewState.pendingReview?.comments.length} pending){/if}
              </span>
            </button>
          {/if}
        </div>
        {#if prComments.length > 0}
          <div class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-2 text-micro" data-testid="pr-review-comments-bar">
            <div class="flex flex-wrap items-center gap-2 flex-1 min-w-0">
              <span class="gp-chip shrink-0" data-tone="accent" data-testid="pr-review-comments-count">
                {prComments.length} comment{prComments.length === 1 ? "" : "s"} anchored
              </span>
              <input
                type="text"
                class="gp-field flex-1 min-w-[180px] max-w-md text-xs"
                placeholder="Review summary…"
                aria-label="Review summary for #{number}"
                bind:value={inlineReviewSummary}
                disabled={busy || locked}
                data-testid="pr-inline-review-summary"
              />
              <select
                class="gp-select text-xs shrink-0"
                aria-label="Review verdict"
                bind:value={inlineReviewVerdict}
                disabled={busy || locked}
                data-testid="pr-inline-review-verdict"
              >
                <option value="comment">Comment</option>
                <option value="approve">Approve</option>
                <option value="request_changes">Request changes</option>
              </select>
              <button
                type="button"
                class="gp-btn shrink-0"
                data-variant="primary"
                data-size="sm"
                disabled={busy || locked || !open || !detail.head_oid || resolvedKind !== "git_hub"}
                title={resolvedKind === "git_hub" ? undefined : `Inline reviews are not yet supported on ${forgeName}`}
                data-testid="pr-publish-review-github"
                aria-busy={activeAction === "inline_review"}
                onclick={() => void publishInlineReview()}
              >
                {#if activeAction === "inline_review"}
                  <Loader size={12} class="animate-spin" />
                  <span>Publishing…</span>
                {:else}
                  Publish to GitHub
                {/if}
              </button>
            </div>
          </div>
          <ReviewCommentsDrawer
            comments={prComments}
            prNumber={number}
            sending={sendingComments}
            sendingTarget={sendingTarget}
            activeBatchIndex={activePrBatchIndex}
            onSelectBatch={(idx) => (activePrBatchIndex = idx)}
            onSend={(target, batchIndex) => void sendPrCommentsToAgent(target, batchIndex)}
            onUpdate={updatePrComment}
            onRemove={removePrComment}
            onClear={() => reviewCommentsStore.clearScope(reviewScopeKey)}
            onJump={jumpToPrComment}
            drawerTestId="pr-review-comments-drawer"
            sendTestId="pr-send-review-comments"
            maviTestId="pr-send-review-comments-mavi"
            maviLabel="Send to Mavi · Agent threads"
            maviTitle="Send review comments to Mavi (agent threads)"
          />
        {/if}
        {#if contextNotice}
          <div class="gp-notice text-micro" data-tone="warn" role="status" data-testid="pr-context-notice">
            <span class="min-w-0 flex-1">{contextNotice}</span>
            <button type="button" class="gp-btn shrink-0" data-size="sm" data-variant="ghost" onclick={() => (contextNotice = null)}>
              Dismiss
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
        <div class={preReviewRailOpen || showInspector ? "grid grid-cols-1 lg:grid-cols-[minmax(0,1fr)_20rem] gap-2 items-start" : ""}>
          <div class="min-w-0">
            <UnifiedPatchView
              bind:this={patchView}
              files={prFiles}
              totalFileCount={detail.changed_files}
              hasMoreFiles={hasMoreFiles}
              loadingMoreFiles={loadingMoreFiles}
              onLoadMoreFiles={() => void loadMoreFiles()}
              onLoadFilePatch={loadFilePatch}
              loadingFilePaths={loadingFilePaths}
              filePatchErrors={filePatchErrors}
              filePatchNotices={filePatchNotices}
              maxFilesNotice={maxFilesNotice}
              truncated={diffTruncated}
              totalBytes={diffTotalBytes}
              emptyMessage={selectedCommitSha
                ? "No textual file changes in this commit."
                : "No textual file changes in this pull request."}
              comments={prComments}
              {viewedPaths}
              onToggleViewed={togglePrFileViewed}
              reviewThreads={reviewThreads}
              threadBusyId={threadBusyId}
              onAddComment={addPrComment}
              onUpdateComment={updatePrComment}
              onRemoveComment={removePrComment}
              onReplyThread={handleReplyThread}
              onToggleThreadResolved={handleToggleThreadResolved}
              loadFileLines={loadPrFileLines}
              repoPath={repoPath}
              onSymbolClick={handlePrSymbolClick}
              findings={visiblePrFindings}
              {promotedFindingIds}
              onPromoteFinding={promotePrFinding}
              onDismissFinding={dismissPrFinding}
              pendingComments={resolvedKind === "git_hub" ? (reviewState.pendingReview?.comments ?? []) : []}
              canGithubReview={resolvedKind === "git_hub" && open}
              syncingIds={reviewState.syncingIds}
              onAddGithubComment={resolvedKind === "git_hub"
                ? (input) =>
                    reviewSession.addPendingComment({
                      path: input.filePath,
                      line: input.line,
                      side: input.side,
                      body: input.body,
                    })
                : undefined}
              onEditPendingComment={(commentId, body) => reviewSession.editPendingComment(commentId, body)}
              onDeletePendingComment={(commentId) => reviewSession.deletePendingComment(commentId)}
            />
          </div>
          {#if showInspector || preReviewRailOpen}
          <div class="min-w-0 space-y-2">
          {#if showInspector}
            <ReviewInspectorRail
              {number}
              state={reviewState}
              threads={reviewThreads}
              {threadsLoading}
              {open}
              busy={busy || locked}
              onJumpToLine={(filePath, line) => jumpToDiffLine(filePath, line)}
              onSubmitPendingReview={handleSubmitPendingReview}
              onDiscardPendingReview={handleDiscardPendingReview}
              onRefresh={async () => {
                await Promise.all([loadReviewThreads(true), reviewSession.load(detail?.head_oid ?? "")]);
              }}
              onCollapse={() => (inspectorOpen = false)}
            />
          {/if}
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
        </div>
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
            {#if (detail.checks?.length ?? 0) === 0}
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

        {#if (detail.checks?.length ?? 0) > 0}
          <div class="space-y-1.5">
            {#each detail.checks as check, idx (`${check.name}:${check.job_id ?? idx}`)}
              <div class="flex items-center justify-between gap-2 rounded-lg border border-edge bg-surface/80 px-2.5 py-2">
                <div class="min-w-0 flex-1">
                  <div class="flex flex-wrap items-center gap-1.5">
                    <span class="font-mono text-micro shrink-0 {checkStatusClass(check.status)}">{check.status}</span>
                    <span class="truncate font-medium text-textPrimary">{check.name}</span>
                    {#if check.workflow_name && check.workflow_name !== check.name}
                      <span class="text-micro text-textMuted font-mono">· {check.workflow_name}</span>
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
                      onclick={() => void openExternalUrl(check.url)}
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
                        <span class="text-textMuted">{relativeAge(item.created_at, Date.now()) || item.created_at}</span>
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
                        onclick={() => void openExternalUrl(item.url)}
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
      <div class="max-h-48 overflow-auto font-sans">
        <MarkdownBody source={detail.body} class="text-textPrimary/90 select-text" />
      </div>
      {#if detail.body_truncated}
        <div class="text-meta text-warn">The description is longer than shown here; open it on {forgeName} for the rest.</div>
      {/if}
    {:else}
      <div class="text-textMuted italic">No description.</div>
    {/if}

    {#if resolvedKind === "git_hub"}
      {#if remoteFeedbackCount > 0}
        <div class="flex flex-wrap items-center gap-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-1.5 text-micro" data-testid="pr-remote-handoff-bar">
          <span class="gp-chip" data-tone="accent" data-testid="pr-remote-handoff-count">
            {remoteFeedbackCount} feedback item{remoteFeedbackCount === 1 ? "" : "s"}
          </span>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={sendingRemoteFeedback}
            data-testid="pr-remote-handoff-agent"
            onclick={() => void sendRemoteFeedbackToAgent("terminal")}
          >
            Send feedback to agent
          </button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={sendingRemoteFeedback}
            data-testid="pr-remote-handoff-mavi"
            onclick={() => void sendRemoteFeedbackToAgent("mavi")}
          >
            Send to Mavi
          </button>
        </div>
      {/if}
      <section class="rounded-lg border border-edge bg-surface/50" data-testid="pr-overview-checks">
        <button
          type="button"
          class="flex w-full items-center justify-between gap-2 px-2.5 py-1.5 text-left text-meta font-medium text-textPrimary hover:bg-surface/80 rounded-lg"
          aria-expanded={checksOpen}
          aria-controls={checksOpen ? `pr-checks-${number}` : undefined}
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
          aria-controls={discussionOpen ? `pr-discussion-${number}` : undefined}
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

    {/if}

    {#if caps.checkout || resolvedKind === "git_hub"}
      <div class="flex flex-wrap gap-1.5">
        {#if resolvedKind === "git_hub"}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={busy || locked}
            aria-busy={activeAction === "worktree"}
            onclick={() => void openInWorktree()}
          >
            {#if activeAction === "worktree"}
              <Loader size={12} class="animate-spin" />
              <span>Opening worktree…</span>
            {:else}
              Open in new worktree
            {/if}
          </button>
        {/if}
        {#if caps.checkout}
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={busy || locked}
            aria-busy={activeAction === "checkout"}
            onclick={() => void checkoutInPlace()}
          >
            {#if activeAction === "checkout"}
              <Loader size={12} class="animate-spin" />
              <span>Checking out…</span>
            {:else}
              Checkout in place
            {/if}
          </button>
        {/if}
      </div>
    {/if}

    {#if open}
      {#if caps.approvals || caps.comments}
        <div class="space-y-1.5">
          <textarea
            class="gp-field-multi w-full min-h-16 font-sans"
            placeholder="Review comment (required to comment or request changes)"
            aria-label="Review comment for {prPrefix}{number}"
            bind:value={reviewBody}
            disabled={busy || locked}
          ></textarea>
          <div class="flex flex-wrap gap-1.5">
            {#if caps.approvals}
              <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked} aria-busy={activeAction === "approve"} onclick={() => review("approve")}>
                {#if activeAction === "approve"}<Loader size={12} class="animate-spin" /><span>Approving…</span>{:else}Approve…{/if}
              </button>
            {/if}
            {#if caps.comments}
              <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked || !reviewBody.trim()} aria-busy={activeAction === "comment"} onclick={() => review("comment")}>
                {#if activeAction === "comment"}<Loader size={12} class="animate-spin" /><span>Commenting…</span>{:else}Comment…{/if}
              </button>
            {/if}
            {#if caps.approvals}
              <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked || !reviewBody.trim()} aria-busy={activeAction === "request_changes"} onclick={() => review("request_changes")}>
                {#if activeAction === "request_changes"}<Loader size={12} class="animate-spin" /><span>Requesting changes…</span>{:else}Request changes…{/if}
              </button>
            {/if}
          </div>
        </div>
      {/if}
      {#if caps.merges}
        <div class="flex flex-wrap items-center gap-2 pt-3">
          <label class="flex items-center gap-1.5 text-meta text-textMuted">
            Merge as
            <select class="gp-select" bind:value={mergeMethod} disabled={busy || locked} aria-label="Merge method for {prPrefix}{number}">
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
            aria-busy={activeAction === "merge"}
            title={detail.is_draft ? "A draft cannot be merged" : `Merge, pinned to ${shortHash(detail.head_oid)}`}
            onclick={merge}
          >
            {#if activeAction === "merge"}
              <Loader size={12} class="animate-spin" />
              <span>Merging…</span>
            {:else}
              Merge…
            {/if}
          </button>
        </div>
      {/if}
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
