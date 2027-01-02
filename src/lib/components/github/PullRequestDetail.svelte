<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { preflightForMerge, type MergePreflight } from "./mergePreflight";
  import {
    defaultForgeCapabilities,
    forgeKindLabel,
    forgePrNoun,
    type ForgeCapabilities,
    type ForgeKind,
  } from "../../forge/client";
  import Checkbox from "../Checkbox.svelte";
  /**
   * One pull request, read with `gh pr view`, and the things a reader does
   * to it from here: open it in a new worktree, check it out in place,
   * approve, comment / request changes, merge.
   *
   * Published actions go through `confirmAndRunPrAction`, which names what
   * will be published before sending it. A merge is pinned to the head commit
   * this view loaded (`--match-head-commit`), so a push made after the reader
   * looked makes gh refuse instead of merging what was never shown. For the
   * same reason a newer head is announced, never swapped in: inline comments
   * and the merge pin belong to the commit the reader looked at.
   */
  import { invoke } from "../../ipc/invoke";
  import { describeFailure } from "../../ui/copy/describeFailure";
  import {
    cachePrTriageReport,
    extractPatchPaths,
    runPrTriage,
    triageRiskTone,
    type PrTriageReport,
  } from "../../stores/lappiStore";
  import Skeleton from "../Skeleton.svelte";
  import PullRequestEditForm from "./PullRequestEditForm.svelte";
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { verdictLabel } from "../../stores/harnessStore";
  import {
    checkoutPullRequestInPlace,
    confirmAndRunPrAction,
    describePrWorktree,
    mapReviewCommentsToGitHub,
    openPullRequestWorktree,
    prActionFailure,
    setPullRequestFileViewed,
    withVerdict,
  } from "../../github/prActions";
  import type {
    CheckRunAnnotation,
    CheckRunAnnotationsReport,
    CheckRunLogsReport,
    DiffJumpTarget,
    PrAction,
    PrMergeMethod,
    PrOrderReport,
    PrPreflightReport,
    PrReviewVerdict,
    PullRequestCheckRun,
    PullRequestCommit,
    PullRequestCommitsReport,
    PullRequestCompare,
    PullRequestDetail,
    PullRequestDiff,
    PullRequestFileContent,
    PullRequestFileDiff,
    PullRequestFilesPage,
    PullRequestReviewThread,
    PullRequestThreadsReport,
    PullRequestTimelineItem,
    PullRequestTimelinePage,
    PullRequestViewedFiles,
  } from "../../github/types";
  import { createViewedSync, type ViewedFiles, type ViewedSync } from "../../github/prViewedSync";
  import { viewedFilesStore } from "../../diff/viewedFiles";
  import { formatDate, shortHash } from "../../format";
  import { FORK_CHIP_TITLE, isForkPr, prHeadLabel } from "../../provenance/pullRequests";
  import type { MarkdownCheckboxToggleEvent } from "../../files/markdownLinks";
  import PullRequestDiffViewer, { type RemoteCommitRangeSelection } from "./PullRequestDiffViewer.svelte";
  import { appendPullRequestFiles, withLoadedFileDiff } from "../../diff/pullRequestFiles";
  import { splitUnifiedPatch, type UnifiedPatchFile, type UnifiedPatchFileState } from "../../diff/unifiedPatch";
  import {
    NO_REVIEW_COMMENT_SEND_PROGRESS,
    partitionReviewCommentsForAgent,
    planReviewCommentSend,
    reviewSendProgressStore,
    sendReviewQueue,
    reviewCommentsStore,
    type AddReviewCommentInput,
  } from "../../diff/reviewComments";
  import { focusTabAt, handleTablistKeydown, panelId, tabProps } from "../../dom/tablist";
  import { pullRequestDiscussionPrompt, reviewThreadPrompt } from "../../github/prAgentPrompt";
  import { afterPrEditSaved, announcePrEditSaved, beginPrEditSave, onPrEditSaved, samePrEditText } from "../../github/prEditDraft";
  import type { AiReviewSeverity } from "../../diff/aiReview";
  import { filterManviFindings } from "../../diff/manviFindings";
  import {
    findingPlace,
    formatManviReviewComment,
    manviFindingAgentMessage,
    type ManviReview,
    type ManviReviewFinding,
  } from "../../github/manviReview";
  import {
    arrangeChecks,
    buildBranchProtectionChecklist,
    checksSummary,
    detailBlocksAutoMerge,
    detailBlocksMerge,
    newCommitsArrived,
    patchHeadState,
    preflightBlocks,
    preflightBlocksAutoMerge,
    preflightUnknownMergeabilityReason,
    type CheckRow,
  } from "../../github/prDetailView";
  import { authorName, ciFact, mergeFact, reviewFact, stateFact, type PrFact } from "../../github/prPresentation";
  import type { PullRequestTab } from "../../github/pullRequestFocus";
  import {
    checkActionDone,
    checkActionFailure,
    checkRowActions,
    confirmAndRunCheckAction,
    failedRunActions,
    sameCheckAction,
    type CheckAction,
  } from "../../github/checkActions";
  import { collectLogErrors, isLogErrorLine, stepLogError } from "../../github/checkLogs";
  import { annotationTone } from "../../diff/checkAnnotations";
  import { handlePullRequestLink } from "../../github/pullRequestLink";
  import { associationLabel, hiddenLabel } from "../../github/reviewThread";
  import {
    applySuggestionToLocalFile,
    type ApplyLocalSuggestionOutcome,
    type ApplySuggestionRequest,
  } from "../../github/suggestions";
  import { visiblePath } from "../../files/preview/archiveModel";
  import { parseTimestamp } from "../../github/prVelocity";
  import { openWebAddress, webAddress } from "../../github/webAddress";
  import { formatAge, formatSnapshotTime } from "../../storage/format";
  import { sendToAgentFromPage, sendUntrustedToAgentFromPage } from "../../terminal/sendFromPage";
  import { askConfirm } from "../../stores/modalStore";
  import { toastStore } from "../../stores/toastStore";
  import { repoStore } from "../../stores/repoStore";
  import { openReviewThreads } from "../../github/failureText";
  import { failedCheckMessage, handToAgent, reviewThreadsMessage, type AgentTarget } from "../../github/agentHandoff";
  import { addPullRequestTask, type PullRequestTaskSubject } from "../../workbench/githubTask";
  import PullRequestBody from "./PullRequestBody.svelte";
  import PullRequestByline from "./PullRequestByline.svelte";
  import PullRequestStackNavBar from "./PullRequestStackNavBar.svelte";
  import ReviewThreadCard from "./ReviewThreadCard.svelte";
  import AiReviewPanel from "../AiReviewPanel.svelte";
  import ManviReviewSection from "./ManviReviewSection.svelte";
  import type { PrStackContext } from "../../github/prStackChain";
  import { onDestroy, tick, untrack } from "svelte";
  import { SvelteSet } from "svelte/reactivity";
  import { crossfade } from "svelte/transition";
  import { isMacOS } from "../../platform";
  import { liquidSelection } from "../../ui/transitions";
  import {
    composerDraftStore,
    prEditDraftKey,
    prReplyDraftKey,
    prReviewDraftKey,
    type PullRequestEditDraft,
    type PullRequestReplyDraft,
    type PullRequestReviewDraft,
  } from "../../stores/composerDraftStore";

  const macos = isMacOS();
  const [sendSelection, receiveSelection] = crossfade(liquidSelection());

  let {
    repoPath,
    number,
    slug,
    locked = false,
    sharedPrOrder = undefined,
    sharedPrOrderLoading = false,
    sharedPrOrderError = null,
    onRefreshPrOrder = undefined,
    initialTab = undefined,
    listHeadOid = undefined,
    showTitle = false,
    forgeKind = "git_hub",
    capabilities = undefined,
    onChanged,
    onCheckedOut,
    onWorktreeOpened,
    onBusyChange,
    stackContext = null,
    onSelectPr = undefined,
    revision = undefined,
  }: {
    repoPath: string;
    number: number;
    slug: string;
    /** A list-row checkout or worktree open is already in flight. */
    locked?: boolean;
    /** Shared backend-cached PR ordering report provided by GitHubPanel. */
    sharedPrOrder?: PrOrderReport | null;
    sharedPrOrderLoading?: boolean;
    sharedPrOrderError?: string | null;
    onRefreshPrOrder?: () => Promise<PrOrderReport | null>;
    /** The tab to open on; a later change selects that one. */
    initialTab?: PullRequestTab;
    /** The head the list last saw, to notice a push made since this was read. */
    listHeadOid?: string;
    /** Set when it stands without the list row that already carries its title. */
    showTitle?: boolean;
    /** Active forge kind (`git_hub`, `git_lab`, `bitbucket`). */
    forgeKind?: ForgeKind;
    /** Capability matrix declared by the active forge provider. */
    capabilities?: ForgeCapabilities;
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
    /** Ordered stack context when this PR is part of a multi-PR chain. */
    stackContext?: PrStackContext | null;
    /** Switches the active expanded pull request when a sibling in the stack is clicked. */
    onSelectPr?: (number: number) => void;
    /**
     * The listing row's version (its `updated_at` and CI status). When the
     * parent's background refresh sees it move, the detail reloads in place
     * (checks, reviews, preflight) without resetting what the reader has open.
     */
    revision?: string;
  } = $props();

  const effectiveCapabilities = $derived(capabilities ?? defaultForgeCapabilities(forgeKind));
  const isGitHub = $derived(forgeKind === "git_hub");
  const prNoun = $derived(forgePrNoun(forgeKind));

  const initialReviewDraftKey = untrack(() => prReviewDraftKey(repoPath, number));
  let detail = $state<PullRequestDetail | null>(null);
  /** The pull request `detail` was read for: the markup drops it before the reset below runs. */
  let detailOf = $state("");
  let loadError = $state<string | null>(null);
  let refreshing = $state(false);
  /** When the detail on screen was read (epoch ms), and the list's head at the time it was asked for. */
  let readAt = $state(0);
  let listHeadAtRead = $state<string | undefined>(undefined);
  let actionError = $state<string | null>(null);
  let busy = $state(false);
  let reviewBody = $state(
    composerDraftStore.get<PullRequestReviewDraft>(initialReviewDraftKey)?.body ?? "",
  );
  let mergeMethod = $state<PrMergeMethod>("squash");
  let deleteBranch = $state(false);
  let overridePreflight = $state(false);
  let overrideReason = $state("");
  let editing = $state(false);
  let inflight: AsyncGuard | null = null;

  // Per-check annotations & cached Actions job logs (loaded on demand when any check is expanded)
  let expandedCheckKey = $state<string | null>(null);
  let annotationsByCheck = $state<Record<string, CheckRunAnnotationsReport>>({});
  let annotationsLoading = $state<Record<string, boolean>>({});
  let logsByCheck = $state<Record<string, CheckRunLogsReport>>({});
  let logsLoading = $state<Record<string, boolean>>({});
  let logSearchByCheck = $state<Record<string, string>>({});
  let expandedStepsByCheck = $state<Record<string, Record<number, boolean>>>({});
  let errorCursorByCheck = $state<Record<string, number>>({});
  let busyCheckAction = $state<CheckAction | null>(null);
  let checkActionNotice = $state<string | null>(null);
  let checkActionError = $state<string | null>(null);
  let annotationJumpTarget = $state<DiffJumpTarget | null>(null);
  let manviReview = $state<ManviReview | null>(null);
  let manviDismissedIds = $state<Set<string>>(new Set());
  let manviSeverityFilter = $state<AiReviewSeverity | "all">("all");
  let manviPersonaFilter = $state<string>("all");

  const visibleManviFindings = $derived(
    manviReview
      ? filterManviFindings(
          manviReview.findings,
          manviDismissedIds,
          manviSeverityFilter,
          manviPersonaFilter,
        )
      : [],
  );
  /** One pull request's diagnostics; replaced when the detail shows another. */
  let diagnosticsScope = createAsyncGuard();
  let showPassing = $state(false);

  // Local preflight state
  let preflight = $state<PrPreflightReport | null>(null);
  let preflightLoading = $state(false);
  let preflightError = $state<string | null>(null);
  let preflightGuard: AsyncGuard | null = null;

  // Cross-PR merge order & conflicts state
  let prOrder = $state<PrOrderReport | null>(null);
  let prOrderLoading = $state(false);
  let prOrderError = $state<string | null>(null);
  let prOrderGuard: AsyncGuard | null = null;

  /**
   * Which pull request this is, as one string. The list hands over a new object
   * for the same pull request on every refresh, and an effect that read
   * `number` itself would re-run then: a silent re-read that also threw away
   * the tab, the files and an override.
   */
  const detailKey = $derived(`${repoPath}:${number}`);
  const requestedTab = $derived(initialTab);
  const reviewDraftKey = $derived(prReviewDraftKey(repoPath, number));
  /** Where an unsaved title, base or description is kept while this row is closed. */
  const editDraftKey = $derived(prEditDraftKey(repoPath, detail?.repository ?? "", number));
  let hydratedReviewKey = initialReviewDraftKey;

  $effect(() => {
    const key = reviewDraftKey;
    if (key === hydratedReviewKey) return;
    hydratedReviewKey = key;
    reviewBody = composerDraftStore.get<PullRequestReviewDraft>(key)?.body ?? "";
  });

  $effect(() => {
    const key = reviewDraftKey;
    if (hydratedReviewKey !== key) return;
    if (reviewBody !== "") {
      composerDraftStore.set(key, { kind: "pr-review", body: reviewBody });
    } else if (composerDraftStore.has(key)) {
      composerDraftStore.delete(key);
    }
  });

  // The discussion comment's draft, kept across a closed row like the review's.
  const commentDraftKey = $derived(prReplyDraftKey(repoPath, number, "conversation"));
  let hydratedCommentKey = untrack(() => commentDraftKey);
  let commentBody = $state(
    composerDraftStore.get<PullRequestReplyDraft>(untrack(() => commentDraftKey))?.body ?? "",
  );

  $effect(() => {
    const key = commentDraftKey;
    if (key === hydratedCommentKey) return;
    hydratedCommentKey = key;
    commentBody = composerDraftStore.get<PullRequestReplyDraft>(key)?.body ?? "";
  });

  $effect(() => {
    const key = commentDraftKey;
    if (hydratedCommentKey !== key) return;
    if (commentBody !== "") {
      composerDraftStore.set(key, { kind: "pr-reply", body: commentBody });
    } else if (composerDraftStore.has(key)) {
      composerDraftStore.delete(key);
    }
  });

  /** "Couldn't <verb> <object>. <Reason>" for an error line. */
  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  /**
   * Marks an action as running and returns what ends it. The parent is told
   * when the action settles, not when this row unmounts: collapsing the row
   * mid-merge must not unlock every other pull request's actions.
   */
  function begin(): () => void {
    const notify = onBusyChange;
    busy = true;
    actionError = null;
    notify?.(true);
    return () => {
      busy = false;
      notify?.(false);
    };
  }

  async function loadPreflight(): Promise<PrPreflightReport | null> {
    preflightGuard?.cancel();
    const guard = createAsyncGuard();
    preflightGuard = guard;
    preflightLoading = true;
    preflightError = null;
    try {
      const next = await invoke<PrPreflightReport>("cmd_github_pr_preflight", {
        repoPath,
        number,
        baseRef: detail?.base_ref ?? null,
      });
      if (guard.isLive()) {
        preflight = next;
        // An override answers one report. It does not carry to the next clean one.
        if (detail && !preflightBlocks(next, detail.head_oid)) overridePreflight = false;
        return next;
      }
      return null;
    } catch (error) {
      if (guard.isLive()) {
        preflightError = failure("run preflight for", `#${number}`, error);
        // The report before it is no answer to whether merging is safe now.
        preflight = null;
      }
      return null;
    } finally {
      if (guard.isLive()) preflightLoading = false;
    }
  }

  async function loadPrOrder(): Promise<PrOrderReport | null> {
    prOrderGuard?.cancel();
    const guard = createAsyncGuard();
    prOrderGuard = guard;
    prOrderLoading = true;
    prOrderError = null;
    try {
      const next = await invoke<PrOrderReport>("cmd_github_pr_order", {
        repoPath,
        prNumbers: null,
      });
      if (guard.isLive()) {
        prOrder = next;
        return next;
      }
      return null;
    } catch (error) {
      if (guard.isLive()) prOrderError = failure("compute merge order for", `#${number}`, error);
      return null;
    } finally {
      if (guard.isLive()) prOrderLoading = false;
    }
  }

  function checkTone(bucket: string): string {
    if (bucket === "pass") return "ok";
    if (bucket === "fail") return "danger";
    if (bucket === "pending") return "warn";
    return "neutral";
  }

  function preflightTone(verdict: string): string {
    if (verdict === "ready") return "ok";
    if (verdict === "blocked") return "danger";
    if (verdict === "warn") return "warn";
    return "neutral";
  }

  /** Reads a check's annotations; again when asked, since a failed read is kept only to be shown. */
  async function loadAnnotations({ check, key }: CheckRow) {
    const scope = diagnosticsScope;
    const checkRunId = check.check_run_id;
    if (!checkRunId || annotationsLoading[key]) return;
    annotationsLoading[key] = true;
    let report: CheckRunAnnotationsReport;
    try {
      report = await invoke<CheckRunAnnotationsReport>("cmd_github_pr_check_annotations", { repoPath, checkRunId });
    } catch (error) {
      report = {
        available: false,
        check_run_id: checkRunId,
        annotations: [],
        truncated: false,
        error: failure("load annotations for", check.name, error),
      };
    }
    if (!scope.isLive()) return;
    annotationsByCheck[key] = report;
    annotationsLoading[key] = false;
  }

  function checkIsActionsJob(check: PullRequestCheckRun): boolean {
    return check.is_actions_job === true;
  }

  function numberedLines(lines: readonly string[]): { text: string; index: number }[] {
    return lines.map((text, index) => ({ text, index }));
  }

  function stepExpanded(checkKey: string, stepIndex: number, hasError: boolean): boolean {
    const map = expandedStepsByCheck[checkKey];
    if (map && stepIndex in map) return map[stepIndex];
    return hasError;
  }

  function toggleLogStep(checkKey: string, stepIndex: number, hasError: boolean) {
    const current = stepExpanded(checkKey, stepIndex, hasError);
    expandedStepsByCheck = {
      ...expandedStepsByCheck,
      [checkKey]: { ...(expandedStepsByCheck[checkKey] ?? {}), [stepIndex]: !current },
    };
  }

  function jumpLogError(checkKey: string, report: CheckRunLogsReport | undefined, delta: 1 | -1) {
    const matches = collectLogErrors(report, logSearchByCheck[checkKey] ?? "");
    if (matches.length === 0) return;
    const next = stepLogError(errorCursorByCheck[checkKey] ?? -1, delta, matches.length);
    errorCursorByCheck = { ...errorCursorByCheck, [checkKey]: next };
    const hit = matches[next];
    if (hit.stepIndex >= 0) {
      expandedStepsByCheck = {
        ...expandedStepsByCheck,
        [checkKey]: { ...(expandedStepsByCheck[checkKey] ?? {}), [hit.stepIndex]: true },
      };
    }
  }

  function jumpToAnnotation(ann: CheckRunAnnotation) {
    if (ann.path) jumpToLine(ann.path, ann.start_line || 1);
  }

  /** Opens the diff at a line of the head, which only the whole pull request shows. */
  function jumpToLine(path: string, line: number) {
    annotationJumpTarget = { path, line };
    if (activeRange.mode !== "all") void selectCommitRange({ mode: "all" });
    selectTab("files");
  }

  function dismissManviFinding(id: string) {
    const next = new Set(manviDismissedIds);
    next.add(id);
    manviDismissedIds = next;
  }

  function postManviFindingToReview(finding: ManviReviewFinding) {
    const place = findingPlace(finding);
    if (!place || !canPostFinding) return;
    addPrComment({
      filePath: place.path,
      startLine: place.line,
      endLine: place.line,
      side: "new",
      snippet: finding.quote || "",
      note: formatManviReviewComment(finding),
    });
    toastStore.success("Queued Manvi finding as a draft review comment.");
  }

  async function sendManviFindingToAgent(finding: ManviReviewFinding) {
    if (!detail) return;
    const text = manviFindingAgentMessage(
      { number, title: detail.title, headRef: prHeadLabel(detail), headOid: detail.head_oid },
      finding,
    );
    await handOver(text, "terminal");
  }

  async function runCheckAction(action: CheckAction) {
    if (busyCheckAction || busy || locked || !detail) return;
    const from = detailKey;
    busyCheckAction = action;
    checkActionError = null;
    checkActionNotice = null;
    try {
      const result = await confirmAndRunCheckAction(repoPath, action, detail.repository);
      if (!result) return;
      const message = withVerdict(checkActionDone(action), result.policy);
      toastStore.success(message);
      if (gone || from !== detailKey) return;
      checkActionNotice = message;
      await load();
    } catch (error) {
      const { verb, object } = checkActionFailure(action);
      const message = failure(verb, object, error);
      if (gone || from !== detailKey) toastStore.error(message);
      else checkActionError = message;
    } finally {
      busyCheckAction = null;
    }
  }

  async function loadLogs({ check, key }: CheckRow) {
    const scope = diagnosticsScope;
    const checkRunId = check.check_run_id;
    if (!checkRunId || logsLoading[key]) return;
    const headOid = detail?.head_oid ?? "";
    if (!checkIsActionsJob(check)) {
      logsByCheck[key] = {
        available: false,
        check_run_id: checkRunId,
        head_oid: headOid,
        cached: false,
        failed_steps: [],
        steps: [],
        log_tail: "",
        truncated: false,
        total_bytes: 0,
        error: "Job logs are only available for GitHub Actions jobs. Open Details to view external CI logs.",
      };
      return;
    }
    logsLoading[key] = true;
    let report: CheckRunLogsReport;
    try {
      report = await invoke<CheckRunLogsReport>("cmd_github_pr_check_logs", {
        repoPath,
        checkRunId,
        headOid,
        isActionsJob: true,
      });
    } catch (error) {
      report = {
        available: false,
        check_run_id: checkRunId,
        head_oid: headOid,
        cached: false,
        failed_steps: [],
        steps: [],
        log_tail: "",
        truncated: false,
        total_bytes: 0,
        error: failure("load job logs for", check.name, error),
      };
    }
    if (!scope.isLive()) return;
    logsByCheck[key] = report;
    logsLoading[key] = false;
  }

  function toggleCheckDiagnostics(row: CheckRow) {
    if (!effectiveCapabilities.check_logs) return;
    if (expandedCheckKey === row.key) {
      expandedCheckKey = null;
      return;
    }
    expandedCheckKey = row.key;
    if (!annotationsByCheck[row.key]) void loadAnnotations(row);
    if (!logsByCheck[row.key]) void loadLogs(row);
  }

  async function load() {
    inflight?.cancel();
    const guard = createAsyncGuard();
    inflight = guard;
    loadError = null;
    refreshing = true;
    const listHead = listHeadOid;
    try {
      const next = await invoke<PullRequestDetail>("cmd_github_pr_view", { repoPath, number });
      if (guard.isLive()) {
        detailOf = detailKey;
        detail = next;
        void refreshTriage();
        if (composerDraftStore.has(editDraftKey)) editing = true;
        readAt = Date.now();
        listHeadAtRead = listHead;
        if (next.state === "OPEN") {
          void loadPreflight();
          if (isGitHub && sharedPrOrder === undefined) {
            void loadPrOrder();
          }
        }
      }
    } catch (error) {
      if (guard.isLive()) loadError = failure("load", `#${number}`, error);
    } finally {
      if (guard.isLive()) refreshing = false;
    }
  }

  // An edit sent from this pull request's row before it closed may be saved only now.
  // What was read here can still be the text from before it.
  onDestroy(
    onPrEditSaved(({ key, saved }) => {
      // Before the first read nothing says whether it is this pull request.
      if (detail && key !== editDraftKey) return;
      if (detail) {
        detail = {
          ...detail,
          title: saved.title ?? detail.title,
          base_ref: saved.base ?? detail.base_ref,
          body: saved.body ?? detail.body,
        };
      }
      // A read that is under way can have begun before the save, so it begins again.
      if (refreshing || (!busy && !newCommits)) void load();
    }),
  );

  /** The reader's Refresh: the detail, and the conversation and threads once those have been read. */
  async function refresh() {
    if (timelineLoaded) void loadTimeline({ force: true });
    if (threads !== null) void loadThreads(true);
    await load();
  }

  /**
   * Reads again everything that can hold a merge back: the preflight alone
   * would leave an older detail blocking it. New commits are announced, not
   * swapped in, so then only the preflight is read.
   */
  async function readMergeState() {
    if (!newCommits) await load();
    // `load()` reads the preflight too, but not when GitHub gave no detail.
    if (newCommits || loadError) await loadPreflight();
  }

  $effect(() => {
    void detailKey;
    overridePreflight = false;
    diagnosticsScope = createAsyncGuard();
    detail = null;
    actionError = null;
    readAt = 0;
    showPassing = false;
    overrideReason = "";
    editing = false;
    expandedCheckKey = null;
    annotationsByCheck = {};
    logsByCheck = {};
    annotationsLoading = {};
    logsLoading = {};
    logSearchByCheck = {};
    expandedStepsByCheck = {};
    errorCursorByCheck = {};
    checkActionNotice = null;
    checkActionError = null;
    annotationJumpTarget = null;
    manviReview = null;
    manviDismissedIds = new Set();
    manviSeverityFilter = "all";
    manviPersonaFilter = "all";
    preflight = null;
    preflightError = null;
    prOrder = null;
    prOrderError = null;
    // Untracked: a new `listHeadOid` is announced, it does not re-read.
    untrack(() => void load());
    return () => {
      diagnosticsScope.cancel();
      inflight?.cancel();
      preflightGuard?.cancel();
      prOrderGuard?.cancel();
    };
  });

  // Clear Manvi review and dismissed IDs whenever the PR head commit changes.
  $effect(() => {
    const currentHead = detail?.head_oid;
    if (!currentHead) return;
    untrack(() => {
      if (manviReview && manviReview.head_oid !== currentHead) {
        manviReview = null;
        manviDismissedIds = new Set();
        manviSeverityFilter = "all";
        manviPersonaFilter = "all";
      }
    });
  });

  // A moved listing revision reloads in place: no reset of the open tab, the
  // expanded check or a typed override reason. `load()` cancels its own
  // predecessor, so this needs no teardown, and the first run (the mount the
  // effect above already loads for) is skipped.
  let loadedRevision = untrack(() => revision);
  $effect(() => {
    const next = revision;
    if (next === loadedRevision) return;
    loadedRevision = next;
    // New commits are announced instead: they are not swapped in under the reader.
    if (untrack(() => newCommits)) return;
    untrack(() => void load());
  });

  // An override is consent to merge past one head's preflight. When the
  // reviewed head moves (an in-place reload after a push), the consent and
  // its reason do not carry over to commits the reader has not seen.
  const detailHead = $derived(detail?.head_oid ?? "");
  $effect(() => {
    void detailHead;
    untrack(() => {
      overridePreflight = false;
      overrideReason = "";
    });
  });

  const open = $derived(detail?.state === "OPEN");
  const checks = $derived(detail?.checks ?? []);
  const checkRows = $derived(arrangeChecks(checks));
  const facts = $derived<PrFact[]>(
    detail
      ? [
          stateFact(detail.state, detail.is_draft),
          ciFact(detail.ci_status),
          reviewFact(detail),
          open ? mergeFact(detail.mergeable, detail.merge_state) : null,
        ].filter((fact): fact is PrFact => fact !== null)
      : [],
  );
  const openedAt = $derived(parseTimestamp(detail?.created_at));
  const updatedAt = $derived(parseTimestamp(detail?.updated_at));
  const newCommits = $derived(detail !== null && newCommitsArrived(listHeadOid, detail.head_oid, listHeadAtRead));
  const effectivePrOrder = $derived(sharedPrOrder !== undefined ? sharedPrOrder : prOrder);
  const effectivePrOrderLoading = $derived(
    sharedPrOrder !== undefined ? sharedPrOrderLoading : prOrderLoading,
  );
  const effectivePrOrderError = $derived(
    sharedPrOrder !== undefined ? sharedPrOrderError : prOrderError,
  );
  const currentOrderEntry = $derived(effectivePrOrder?.order.find((e) => e.number === number) ?? null);
  const currentConflicts = $derived(
    (effectivePrOrder?.conflicts ?? []).filter(
      (c) => c.state === "conflict" && (c.pr_a === number || c.pr_b === number),
    ),
  );
  const preflightBlocked = $derived(preflight !== null && detail !== null && preflightBlocks(preflight, detail.head_oid));
  const mergeBlocked = $derived(preflightBlocked || (detail !== null && detailBlocksMerge(detail, preflight)));
  const autoMergeBlocked = $derived(
    (preflight !== null && detail !== null && preflightBlocksAutoMerge(preflight, detail.head_oid)) ||
      (detail !== null && detailBlocksAutoMerge(detail, preflight)),
  );
  /** Overriding is offered when preflight/branch protection said no, and when preflight could not say anything. */
  const overrideOffered = $derived(mergeBlocked || (preflight === null && !preflightLoading));
  const mergeDisabled = $derived(
    busy || locked || Boolean(detail?.is_draft) || (mergeBlocked && !overridePreflight),
  );
  const autoMergeDisabled = $derived(
    busy || locked || Boolean(detail?.is_draft) || (autoMergeBlocked && !overridePreflight),
  );
  const unknownMergeabilityReason = $derived(
    preflightBlocked && preflight ? preflightUnknownMergeabilityReason(preflight) : null,
  );
  const branchProtectionChecklist = $derived(
    detail ? buildBranchProtectionChecklist(detail, preflight) : null,
  );

  let gone = false;
  onDestroy(() => (gone = true));

  /** Says why an action failed: here, or in a toast once this pull request is no longer on screen. */
  function failed(from: string, message: string) {
    if (gone || from !== detailKey) toastStore.error(message);
    else actionError = message;
  }

  async function run(action: Parameters<typeof confirmAndRunPrAction>[1], done: string) {
    if (busy || !detail) return;
    const end = begin();
    const from = detailKey;
    const draftKey = reviewDraftKey;
    const submittedInline = action.kind === "review" && (action.comments?.length ?? 0) > 0;
    const scopeAtSubmit = reviewScopeKey;
    const commentKeyAtSubmit = commentDraftKey;
    const editKeyAtSubmit = editDraftKey;
    const editAtSubmit = composerDraftStore.get<PullRequestEditDraft>(editKeyAtSubmit);
    const editSaveEnded = action.kind === "edit" ? beginPrEditSave(editKeyAtSubmit) : null;
    try {
      const result = await confirmAndRunPrAction(repoPath, action, detail.repository, { pr: detail });
      if (!result) return;
      if (action.kind === "review") {
        composerDraftStore.delete(draftKey);
        if (submittedInline) {
          reviewCommentsStore.clearScope(scopeAtSubmit);
          showFilesReviewForm = false;
        }
      }
      if (action.kind === "comment") {
        // The row may have closed while the comment was on its way, and then no
        // effect is left to drop the draft: reopening would offer it again.
        composerDraftStore.delete(commentKeyAtSubmit);
        if (commentDraftKey === commentKeyAtSubmit) commentBody = "";
      } else if ((action.kind === "review" || action.kind === "merge") && draftKey === reviewDraftKey) reviewBody = "";
      if (action.kind === "edit") {
        // The row may have been opened again meanwhile, and more typed there.
        const kept = composerDraftStore.get<PullRequestEditDraft>(editKeyAtSubmit);
        const { title, base, body } = action;
        const saved = {
          ...(title === undefined ? {} : { title }),
          ...(base === undefined ? {} : { base }),
          ...(body === undefined ? {} : { body }),
        };
        if (kept && editAtSubmit && samePrEditText(kept, editAtSubmit)) composerDraftStore.delete(editKeyAtSubmit);
        else if (kept) {
          const next = afterPrEditSaved({ start: kept.before, form: kept }, saved);
          composerDraftStore.set(editKeyAtSubmit, { kind: "pr-edit", ...next.form, before: next.start });
        }
        announcePrEditSaved({ key: editKeyAtSubmit, saved });
        if (from === detailKey) editing = false;
      }
      onChanged(`${result.output || done}${result.policy ? ` — ${verdictLabel(result.policy)}` : ""}`);
      if (gone || from !== detailKey) return;
      // The list reload may drop this pull request and unmount the row; the
      // effect's teardown then cancels this read, so it is not wasted work.
      if (action.kind === "comment") {
        await showPostedComment();
      } else {
        if (action.kind === "review" && timelineLoaded) void loadTimeline({ force: true });
        // The inline comments just sent are review threads on GitHub now.
        if (submittedInline && threads !== null) void loadThreads(true);
        await load();
      }
    } catch (error) {
      const { verb, object } = prActionFailure(action);
      const baseError = failure(verb, object, error);
      if (submittedInline) {
        failed(from, `${baseError} Local inline comments were kept. If the pull request has changed, refresh its diff and try again.`);
      } else {
        failed(from, baseError);
      }
    } finally {
      if (editSaveEnded) {
        editSaveEnded();
        // Without the save there is nothing to undo.
        const kept = composerDraftStore.get<PullRequestEditDraft>(editKeyAtSubmit);
        if (kept && samePrEditText(kept, kept.before)) composerDraftStore.delete(editKeyAtSubmit);
      }
      end();
    }
  }

  async function checkoutInPlace() {
    if (busy || locked || !detail) return;
    const end = begin();
    const from = detailKey;
    try {
      const result = await checkoutPullRequestInPlace(repoPath, detail.repository, number);
      onCheckedOut(withVerdict(result.output || `Checked out pull request #${number} in place.`, result.policy));
    } catch (error) {
      failed(from, failure("check out", `#${number}`, error));
    } finally {
      end();
    }
  }

  async function openInWorktree() {
    if (busy || locked || !detail) return;
    const end = begin();
    const from = detailKey;
    try {
      const result = await openPullRequestWorktree(repoPath, detail.repository, number);
      (onWorktreeOpened ?? onChanged)(withVerdict(describePrWorktree(result.output), result.policy));
    } catch (error) {
      failed(from, failure("open", `#${number} in a worktree`, error));
    } finally {
      end();
    }
  }

  function review(verdict: PrReviewVerdict, includeInline = includeInlineComments) {
    const attachInline = includeInline && prComments.length > 0 && Boolean(detail?.head_oid);
    if (attachInline && patchHead === "other") {
      actionError = "The files shown are from a newer commit than this review would name, so your inline comments could land on the wrong lines. Refresh, then submit again.";
      return;
    }
    const comments = attachInline ? mapReviewCommentsToGitHub(prComments) : undefined;
    // An approval always names the commit on screen; the host refuses it once the head moves.
    const pinned = (attachInline || verdict === "approve") && detail?.head_oid ? { commit_id: detail.head_oid } : {};
    void run(
      {
        kind: "review",
        number,
        verdict,
        body: reviewBody,
        ...pinned,
        ...(comments ? { comments } : {}),
      },
      "Review submitted.",
    );
  }

  /** Merges now, or has GitHub do it later: both send commits to the base branch, so both pass this. */
  async function merge(when: "now" | "auto") {
    if (!detail || busy) return;
    actionError = null;
    // Locked while it runs: a second click would start another and cancel this one.
    const end = begin();
    let checked: MergePreflight<PrPreflightReport>;
    try {
      checked = await preflightForMerge({
        current: () => (detail ? { repoPath, number, headOid: detail.head_oid } : null),
        loaded: preflight,
        load: loadPreflight,
        failed: () => preflightError !== null,
      });
    } finally {
      end();
    }
    if (!checked.ok) {
      actionError = checked.reason;
      return;
    }
    const { target, report: latestPreflight } = checked;
    if (!latestPreflight && !overridePreflight) {
      actionError = `Preflight couldn't be read, so nothing says #${target.number} is safe to merge. Run it again, or check "Override preflight" to merge without it.`;
      return;
    }
    const hasStaleHead =
      Boolean(latestPreflight?.head_oid) && latestPreflight?.head_oid !== target.headOid;
    const isBlocked =
      latestPreflight !== null &&
      (when === "auto"
        ? preflightBlocksAutoMerge(latestPreflight, target.headOid)
        : preflightBlocks(latestPreflight, target.headOid));
    if (isBlocked && !overridePreflight) {
      const actionLabel = when === "auto" ? "auto-merge" : "merge";
      if (hasStaleHead) {
        actionError = `Preflight blocked ${actionLabel}: remote head (${shortHash(latestPreflight?.head_oid ?? "")}) differs from reviewed head (${shortHash(target.headOid)}). Refresh the pull request or check "Override preflight".`;
      } else if (latestPreflight?.blockers.length) {
        actionError = `Preflight blocked ${actionLabel}: ${latestPreflight.blockers.join("; ")}. Resolve blockers or check "Override preflight".`;
      } else if (latestPreflight && preflightUnknownMergeabilityReason(latestPreflight)) {
        actionError = `Preflight blocked ${actionLabel}: ${preflightUnknownMergeabilityReason(latestPreflight)}`;
      } else {
        actionError = `Preflight blocked ${actionLabel}: policy gate refused this pull request. Resolve blockers or check "Override preflight".`;
      }
      return;
    }
    const trimmedReason = overrideReason.trim();
    const pinned = {
      number: target.number,
      method: mergeMethod,
      head_oid: target.headOid,
      override_preflight: overridePreflight,
      ...(overridePreflight && trimmedReason ? { override_reason: trimmedReason } : {}),
    };
    if (when === "auto") void run({ kind: "enable_auto_merge", ...pinned }, `Enabled auto-merge on #${target.number}.`);
    else void run({ kind: "merge", ...pinned, delete_branch: deleteBranch }, `Merged #${target.number}.`);
  }
  const TABS: readonly PullRequestTab[] = ["overview", "conversation", "files"];
  const visibleTabs = $derived<readonly PullRequestTab[]>(
    TABS.filter((id) =>
      id === "conversation"
        ? effectiveCapabilities.inline_threads
        : id === "files"
          ? effectiveCapabilities.view_diff
          : true,
    ),
  );
  /** Unique per instance: a pinned detail can stand beside the same number's row. */
  const uid = $props.id();
  const tabGroup = $derived(`pr-${number}-${uid}`);
  let activeTab = $state<PullRequestTab>("overview");
  let tablist = $state<HTMLElement | null>(null);
  /** The conversation is read when its tab is first opened, and then kept. */
  let conversationOpened = $state(false);
  /** The files tab stays mounted after first open so AI and Manvi reviews survive tab switches. */
  let filesOpened = $state(false);
  /**
   * Counts the visits to the files tab. The diff is made anew on each: its thread
   * cards read a reply draft once, and the conversation's cards write the same ones.
   */
  let filesVisit = $state(0);
  /** Comments GitHub hides that the reader opened, by id. */
  const shownHidden = new SvelteSet<string>();

  function postComment() {
    if (!commentBody.trim()) return;
    void run({ kind: "comment", number, body: commentBody }, "Comment posted.");
  }

  function toggleChecklistItem(event: MarkdownCheckboxToggleEvent) {
    if (!detail || busy || locked || detail.body_truncated) return;
    void run(
      {
        kind: "toggle_checklist_item",
        number,
        item_index: event.index,
        expected_checked: event.checked,
        expected_body: detail.body,
        item_label: event.label,
      },
      "Checklist updated.",
    );
  }

  let timelineItems = $state<PullRequestTimelineItem[]>([]);
  let timelineTotalCount = $state(0);
  let timelineHasNext = $state(false);
  let timelineCursor = $state<string | null>(null);
  let timelineLoaded = $state(false);
  let timelineLoading = $state(false);
  let timelineError = $state<string | null>(null);
  /** A comment was posted past the pages on screen. */
  let postedBelow = $state(false);
  let timelineGuard: AsyncGuard | null = null;
  /** What "Try again" repeats. */
  let lastTimelineLoad = { append: false, force: true };
  let diff = $state<PullRequestDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);
  let diffGuard: AsyncGuard | null = null;
  /** The changed files one by one, for a diff too large to load whole; null otherwise. */
  let prFiles = $state.raw<UnifiedPatchFile[] | null>(null);
  let prFileStates = $state.raw<Record<string, UnifiedPatchFileState>>({});
  let prFilesPage = $state(0);
  let prFilesHasMore = $state(false);
  let prFilesLoading = $state(false);
  let prFilesError = $state<string | null>(null);
  let prCommits = $state<PullRequestCommit[]>([]);
  let commitsLoadedKey = $state("");
  let commitsGuard: AsyncGuard | null = null;
  let activeRange = $state<RemoteCommitRangeSelection>({ mode: "all" });
  let rangeFiles = $state.raw<UnifiedPatchFile[] | null>(null);
  /** GitHub lists at most 300 files of a range. */
  let rangeTruncated = $state(false);
  /** Only the first page of commits is read. */
  let prCommitsTruncated = $state(false);
  let rangeFileStates = $state.raw<Record<string, UnifiedPatchFileState>>({});
  let rangeLoading = $state(false);
  let rangeError = $state<string | null>(null);
  let rangeGuard: AsyncGuard | null = null;
  /** The number and head on screen when the files were asked for. */
  let loadedDiffKey = $state("");
  let threads = $state<PullRequestThreadsReport | null>(null);
  let threadsLoading = $state(false);
  let threadsError = $state<string | null>(null);
  let threadsGuard: AsyncGuard | null = null;
  let loadedThreadsKey = $state("");
  /**
   * The head the threads on screen were read at, as GitHub said with them: it
   * can be newer than `detail` after a reply, or older before a re-read.
   */
  const threadsHead = $derived(threads?.head_oid ?? "");
  const unresolvedThreads = $derived((threads?.threads ?? []).filter((t) => !t.is_resolved).length);
  const openThreads = $derived(openReviewThreads(threads?.threads ?? []));
  /** Which files the reader has viewed; null until the Files tab first asks. */
  let viewedFiles = $state.raw<ViewedFiles | null>(null);
  let viewedSync: ViewedSync | null = null;
  let viewedKey = "";
  let sendingComments = $state(false);
  let sendingThread = $state(false);
  let showFilesReviewForm = $state(false);
  let filesReviewVerdict = $state<PrReviewVerdict>("comment");
  let includeInlineComments = $state(true);
  let triage = $state<PrTriageReport | null>(null);
  let triageLoading = $state(false);
  let triageError = $state<string | null>(null);
  let triageGuard: AsyncGuard | null = null;

  async function refreshTriage() {
    if (!detail) return;
    triageGuard?.cancel();
    const guard = createAsyncGuard();
    triageGuard = guard;
    triageLoading = true;
    triageError = null;
    try {
      // Paths of another commit's patch would be judged, and kept, as this one's.
      const filesCurrent = patchCurrent && patchHead !== "other";
      const paths = filesCurrent ? (prFiles?.map((file) => file.path) ?? (diff?.patch ? extractPatchPaths(diff.patch) : null)) : null;
      const next = await runPrTriage({
        repoPath,
        prNumber: number,
        baseRef: detail.base_ref,
        headRef: detail.head_ref,
        headOid: detail.head_oid,
        paths,
      });
      if (guard.isLive()) {
        triage = next;
        cachePrTriageReport(repoPath, number, detail.head_oid, next);
      }
    } catch (error) {
      if (guard.isLive()) triageError = failure("triage", `#${number}`, error);
    } finally {
      if (guard.isLive()) triageLoading = false;
    }
  }

  function triageTone(risk: string): string {
    if (risk === "unknown") return "neutral";
    return triageRiskTone(risk);
  }

  const reviewScopeKey = $derived(`pr:${repoPath}:${number}:${detail?.head_oid ?? ""}`);
  const prComments = $derived($reviewCommentsStore[reviewScopeKey] ?? []);
  const hasAttachedInline = $derived(prComments.length > 0 && includeInlineComments && Boolean(detail?.head_oid));
  // A queue too large for one agent message goes one batch per send. Progress is
  // kept per comment, not as a batch index, so removing or editing a comment
  // between sends cannot make another one skip its turn.
  const prSendPlan = $derived(planReviewCommentSend(prComments, reviewScopeKey, $reviewSendProgressStore[reviewScopeKey] ?? NO_REVIEW_COMMENT_SEND_PROGRESS));
  const prBatch = $derived(
    partitionReviewCommentsForAgent(prSendPlan.pending, { prNumber: number, alreadySent: prSendPlan.alreadySent })[0],
  );

  // A note still being written when the head moved stays with the commit it was
  // written on, counted with that commit's comments. Read from the draft store,
  // so it is found whichever tab was open, or none.
  $effect(() => {
    const scope = detail ? reviewScopeKey : null;
    if (!scope) return;
    untrack(() => {
      for (const { scopeKey, key, ...input } of composerDraftStore.diffComments(`pr:${repoPath}:${number}:`)) {
        if (scopeKey === scope) continue;
        reviewCommentsStore.add({ ...input, scopeKey });
        composerDraftStore.delete(key);
      }
    });
  });

  /** Inline comments left on an earlier head of this pull request. */
  const earlierScopes = $derived(
    detail === null
      ? []
      : Object.keys($reviewCommentsStore).filter(
          (key) =>
            key.startsWith(`pr:${repoPath}:${number}:`) && key !== reviewScopeKey && $reviewCommentsStore[key].length > 0,
        ),
  );
  const earlierComments = $derived(earlierScopes.flatMap((key) => $reviewCommentsStore[key]));
  const earlierCount = $derived(earlierComments.length);
  /** Asked for at the head on screen, and that head still the same afterwards. */
  const patchCurrent = $derived(loadedDiffKey === `${repoPath}:${number}:${detail?.head_oid ?? ""}`);
  const patchHead = $derived(
    !detail || (!diff && !prFiles)
      ? "same"
      : !patchCurrent
        ? "other"
        : diff
          ? patchHeadState(diff.head_oid, detail.head_oid)
          : "unknown",
  );
  /** A comment can only be placed on the whole diff of the commit on screen. */
  const canPostFinding = $derived(effectiveCapabilities.inline_threads && Boolean(diff || prFiles) && patchHead !== "other" && !diffLoading && !rangeFiles);
  /** Read from checks of the commit the files are of: after a push, the old ones name other lines. */
  const loadedAnnotations = $derived(
    patchHead === "other"
      ? []
      : [...checkRows.attention, ...checkRows.passing].flatMap(({ key }) => {
          const report = annotationsByCheck[key];
          return report?.available ? report.annotations : [];
        }),
  );

  async function discussInMavi() {
    if (!detail) return;
    const { composeMaviThread } = await import("../../mavi/navigate");
    composeMaviThread(pullRequestDiscussionPrompt(detail, slug));
  }

  function addPrComment(input: Omit<AddReviewCommentInput, "scopeKey">) {
    if (!effectiveCapabilities.inline_threads) return;
    reviewCommentsStore.add({ ...input, scopeKey: reviewScopeKey });
  }

  function removePrComment(id: string) {
    reviewCommentsStore.remove(reviewScopeKey, id);
  }

  async function sendPrCommentsToAgent(target: "terminal" | "mavi") {
    if (prComments.length === 0 || sendingComments) return;
    sendingComments = true;
    try {
      const { composeMaviThread } = await import("../../mavi/navigate");
      const outcome = await sendReviewQueue(
        prComments,
        { scopeKey: reviewScopeKey, target, checkout: repoPath, prNumber: number },
        {
          sendToTerminal: (text, checkout) => sendToAgentFromPage(text, checkout),
          sendToMavi: (text, onSent) => composeMaviThread(text, { onSent }),
        },
      );
      if (outcome) toastStore[outcome.kind](outcome.message);
    } finally {
      sendingComments = false;
    }
  }

  /** Writing one failure or thread list to the board; one at a time, so two clicks can't make two tasks. */
  let addingTask = $state(false);

  async function addToTasks(subject: PullRequestTaskSubject) {
    if (!detail || addingTask) return;
    addingTask = true;
    actionError = null;
    const from = detailKey;
    const target = { number, title: detail.title, url: detail.url, headRef: prHeadLabel(detail), headOid: subject.kind === "threads" ? threadsHead : detail.head_oid };
    try {
      const { created } = await addPullRequestTask(repoPath, target, subject);
      toastStore.add({
        kind: created ? "success" : "info",
        message: created ? `Added a task for #${target.number}.` : `#${target.number} already has a task for this.`,
        action: { label: "Open tasks", onClick: () => repoStore.setViewSection("work", "tasks") },
      });
    } catch (error) {
      failed(from, failure("create", "the task", error));
    } finally {
      addingTask = false;
    }
  }

  let handingOver = $state(false);

  /** Puts a failure or the open threads in front of an agent. Nothing is run: the person reads and sends it. */
  async function handOver(text: string, target: AgentTarget) {
    if (handingOver) return;
    handingOver = true;
    try {
      if ((await handToAgent(text, target, repoPath)) && target === "terminal") {
        toastStore.success("The text is in the agent's input line. Read it, then send it.");
      }
    } finally {
      handingOver = false;
    }
  }

  function checkMessage(check: PullRequestCheckRun, logs: CheckRunLogsReport | undefined): string {
    if (!detail) return "";
    return failedCheckMessage({ check, logs, pr: { number, title: detail.title }, branch: prHeadLabel(detail), headOid: detail.head_oid });
  }

  const threadsMessage = $derived(
    detail && threads
      ? reviewThreadsMessage({ number, title: detail.title, headRef: prHeadLabel(detail), headOid: threadsHead }, threads.threads, threads.truncated)
      : "",
  );

  async function sendThreadToAgent(thread: PullRequestReviewThread) {
    if (!detail || sendingThread) return;
    sendingThread = true;
    try {
      // It reports its own refusal: with no live agent the text goes nowhere.
      if (await sendUntrustedToAgentFromPage(reviewThreadPrompt({ number, head_oid: threadsHead }, slug, thread), repoPath)) {
        toastStore.success("Placed the thread in the agent's prompt. Read it there, then send it.");
      }
    } finally {
      sendingThread = false;
    }
  }

  async function loadThreads(force = false) {
    if (!effectiveCapabilities.inline_threads) return;
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (!force && loadedThreadsKey === key && threads !== null) return;
    threadsGuard?.cancel();
    const guard = createAsyncGuard();
    threadsGuard = guard;
    threadsLoading = true;
    threadsError = null;
    try {
      const next = await invoke<PullRequestThreadsReport>("cmd_github_pr_threads", { repoPath, number });
      if (guard.isLive()) {
        threads = next;
        loadedThreadsKey = key;
      }
    } catch (error) {
      if (guard.isLive()) threadsError = failure("load", `#${number} review threads`, error);
    } finally {
      if (guard.isLive()) threadsLoading = false;
    }
  }

  /** Reads the viewed marks of the head on screen; a moved head starts over with its own. */
  function loadViewed() {
    if (!isGitHub) return;
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (viewedKey === key) return;
    viewedSync?.dispose();
    viewedKey = key;
    // Bound now: a write can outlive this row, which a list reload may take away.
    // Scope local marks per PR (not per head_oid) so blob-SHA reconciliation keeps
    // unchanged files viewed across pushes and invalidates modified ones.
    const [repo, pr, scope, shown] = [repoPath, number, `pr:${repoPath}:${number}`, detail?.repository ?? ""];
    // Marks used to be kept per head commit; those made on this one still hold.
    if (detail?.head_oid) viewedFilesStore.adoptScope(scope, `${scope}:${detail.head_oid}`);
    viewedSync = createViewedSync({
      read: () => invoke<PullRequestViewedFiles>("cmd_github_pr_viewed_files", { repoPath: repo, number: pr }),
      write: (id, path, viewed) => setPullRequestFileViewed(repo, shown, pr, id, path, viewed),
      local: {
        paths: () => viewedFilesStore.getSet(scope),
        stale: () => viewedFilesStore.getStaleSet(scope),
        set: (path, viewed, id) => void viewedFilesStore.setViewed(scope, path, viewed, id ?? ""),
        reconcile: (ids) => viewedFilesStore.reconcile(scope, ids),
      },
      onChange: (next) => (viewedFiles = next),
    });
    void viewedSync.load();
  }

  async function loadCommits() {
    if (!isGitHub) return;
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (commitsLoadedKey === key) return;
    commitsGuard?.cancel();
    const guard = createAsyncGuard();
    commitsGuard = guard;
    try {
      const report = await invoke<PullRequestCommitsReport>("cmd_github_pr_commits", { repoPath, number });
      if (guard.isLive()) {
        prCommits = report.commits;
        prCommitsTruncated = report.truncated;
        commitsLoadedKey = key;
      }
    } catch {
      // Commit filter is optional enhancement; keep full-PR diff usable if unavailable.
    }
  }

  async function selectCommitRange(selection: RemoteCommitRangeSelection) {
    rangeGuard?.cancel();
    rangeError = null;
    if (selection.mode === "all") {
      activeRange = { mode: "all" };
      rangeFiles = null;
      rangeFileStates = {};
      rangeLoading = false;
      return;
    }
    const base = selection.baseSha || detail?.base_ref || "";
    const head = selection.headSha || detail?.head_oid || "";
    if (!base || !head) return;
    const guard = createAsyncGuard();
    rangeGuard = guard;
    activeRange = selection;
    rangeLoading = true;
    try {
      const compared = await invoke<PullRequestCompare>("cmd_github_pr_compare", { repoPath, base, head });
      if (!guard.isLive()) return;
      const listed = appendPullRequestFiles([], {}, compared.files);
      rangeFiles = listed.files;
      rangeFileStates = listed.states;
      rangeTruncated = compared.truncated;
    } catch (error) {
      if (guard.isLive()) {
        rangeError = failure("compare", `${base.slice(0, 7)}...${head.slice(0, 7)}`, error);
        // The files on screen are the whole pull request's again, so nothing may name the range.
        activeRange = { mode: "all" };
        rangeFiles = null;
        rangeFileStates = {};
      }
    } finally {
      if (guard.isLive()) rangeLoading = false;
    }
  }

  async function loadPrFileContent(path: string, blobSha?: string): Promise<PullRequestFileContent | null> {
    const refName = activeRange.headSha || detail?.head_oid || detail?.head_ref || "HEAD";
    return invoke<PullRequestFileContent>("cmd_github_pr_file_content", {
      repoPath,
      filePath: path,
      refName,
      blobSha: blobSha || null,
    });
  }

  const viewedError = $derived.by(() => {
    if (!viewedFiles?.error) return null;
    const { action, cause } = viewedFiles.error;
    return action === "read"
      ? failure("read", "the viewed files from GitHub", cause)
      : failure("save", "a viewed file on GitHub", cause);
  });

  /** Confirms and sends one review-thread action; `true` once GitHub took it. */
  async function runThreadAction(
    action: Extract<PrAction, { kind: "reply_thread" | "resolve_thread" }>,
    done: string,
  ): Promise<boolean> {
    if (busy || locked || !detail) return false;
    const end = begin();
    const from = detailKey;
    try {
      const result = await confirmAndRunPrAction(repoPath, action, detail.repository, { pr: detail });
      if (!result) return false;
      onChanged(withVerdict(result.output || done, result.policy));
      if (gone || from !== detailKey) return true;
      if (action.kind === "reply_thread" && timelineLoaded) void loadTimeline({ force: true });
      // A repository can hold a merge until its threads are resolved.
      await Promise.all([loadThreads(true), action.kind === "resolve_thread" ? readMergeState() : null]);
      return true;
    } catch (error) {
      const { verb, object } = prActionFailure(action);
      failed(from, failure(verb, object, error));
      return false;
    } finally {
      end();
    }
  }

  function replyToThread(threadId: string, body: string): Promise<boolean> {
    return runThreadAction({ kind: "reply_thread", number, thread_id: threadId, body }, "Reply posted.");
  }

  function resolveThread(threadId: string, resolved: boolean): Promise<boolean> {
    return runThreadAction(
      { kind: "resolve_thread", number, thread_id: threadId, resolved },
      resolved ? "Review thread resolved." : "Review thread unresolved.",
    );
  }

  async function applySuggestion(request: ApplySuggestionRequest): Promise<ApplyLocalSuggestionOutcome> {
    // The lines can match on another branch too, and the edit would land there.
    const head = await invoke<string>("cmd_get_head_id", { repoPath }).catch(() => "");
    if (!detail || head !== detail.head_oid) {
      const ok = await askConfirm({
        title: "Apply this suggestion here?",
        message: `This checkout is at ${head ? shortHash(head) : "a commit that could not be read"}, and the pull request is at ${shortHash(detail?.head_oid ?? "") || "an unknown commit"}. The change to ${visiblePath(request.filePath)} would be made in this checkout as it is.`,
        confirmLabel: "Apply here",
      });
      if (!ok) return { ok: false, message: "The suggestion was not applied." };
    }
    const outcome = await applySuggestionToLocalFile(repoPath, request);
    if (outcome.ok) {
      toastStore.success(outcome.message);
    } else {
      toastStore.error(outcome.message);
    }
    return outcome;
  }

  async function loadDiff(force = false) {
    const key = `${repoPath}:${number}:${detail?.head_oid ?? ""}`;
    if (!force && loadedDiffKey === key && (diff !== null || prFiles !== null)) return;
    diffGuard?.cancel();
    const guard = createAsyncGuard();
    diffGuard = guard;
    diffLoading = true;
    diffError = null;
    // The cancelled guard drops these answers, so their flags end here.
    prFilesLoading = false;
    prFileStates = Object.fromEntries(
      Object.entries(prFileStates).map(([path, state]) => [path, { ...state, loading: false }]),
    );
    try {
      let next: PullRequestDiff | null = null;
      let firstPage: PullRequestFilesPage | null = null;
      let listError: string | null = null;
      try {
        next = await invoke<PullRequestDiff>("cmd_github_pr_diff", { repoPath, number });
      } catch (error) {
        // GitHub refuses a very large diff as a whole and still lists its files.
        if (!guard.isLive()) return;
        if (!isGitHub) throw error;
        firstPage = await readFilesPage(1).catch(() => null);
        if (!firstPage?.files.length) throw error;
      }
      if (isGitHub && next?.truncated && guard.isLive()) {
        try {
          firstPage = await readFilesPage(1);
        } catch (error) {
          listError = failure("list", `the files of #${number}`, error);
        }
      }
      if (guard.isLive()) {
        diff = next;
        const listed = firstPage?.files.length ? appendPullRequestFiles([], {}, firstPage.files) : null;
        prFiles = listed?.files ?? null;
        prFileStates = listed?.states ?? {};
        prFilesPage = firstPage?.page ?? 0;
        prFilesHasMore = firstPage?.has_more ?? false;
        prFilesError = listError;
        loadedDiffKey = key;
        if ((!triage || triage.diff.source === "empty" || triage.diff.source === "pr_paths") && (next?.patch || prFiles)) {
          void refreshTriage();
        }
        // A push landed since the detail was read. Read the detail again; the
        // files are then read again too, because their own head was read after
        // them and could be newer than they are.
        if (next && patchHeadState(next.head_oid, detail?.head_oid ?? "") === "other") void load();
      }
    } catch (error) {
      if (guard.isLive()) diffError = failure("load", `#${number} files`, error);
    } finally {
      if (guard.isLive()) diffLoading = false;
    }
  }

  function readFilesPage(page: number): Promise<PullRequestFilesPage> {
    return invoke<PullRequestFilesPage>("cmd_github_pr_files", { repoPath, number, page });
  }

  async function loadMoreFiles() {
    const guard = diffGuard;
    // A reload replaces the list from page 1; a later page added to it would leave a gap.
    if (!guard || diffLoading || !prFiles || !prFilesHasMore || prFilesLoading) return;
    prFilesLoading = true;
    prFilesError = null;
    try {
      const next = await readFilesPage(prFilesPage + 1);
      if (!guard.isLive()) return;
      const listed = appendPullRequestFiles(prFiles, prFileStates, next.files);
      prFiles = listed.files;
      prFileStates = listed.states;
      prFilesPage = next.page;
      prFilesHasMore = next.has_more;
    } catch (error) {
      if (guard.isLive()) prFilesError = failure("list", `the files of #${number}`, error);
    } finally {
      if (guard.isLive()) prFilesLoading = false;
    }
  }

  async function loadPrFile(path: string) {
    const guard = diffGuard;
    if (!guard || diffLoading || !prFiles || prFileStates[path]?.loading) return;
    prFileStates = { ...prFileStates, [path]: { missing: true, loading: true } };
    try {
      const loaded = await invoke<PullRequestFileDiff>("cmd_github_pr_file_diff", { repoPath, number, filePath: path });
      if (!guard.isLive()) return;
      if (!loaded.found) throw new Error("GitHub's diff has no section for this file.");
      prFiles = withLoadedFileDiff(prFiles, loaded);
      prFileStates = {
        ...prFileStates,
        [path]: { truncated: loaded.truncated, totalBytes: loaded.total_bytes },
      };
    } catch (error) {
      if (guard.isLive()) {
        prFileStates = {
          ...prFileStates,
          [path]: { missing: true, error: failure("load", path, error) },
        };
      }
    }
  }

  function reviewStateTone(state: string): "ok" | "danger" | "neutral" {
    if (state === "APPROVED") return "ok";
    if (state === "CHANGES_REQUESTED") return "danger";
    return "neutral";
  }

  function reviewStateLabel(state: string): string {
    return state ? state.toLowerCase().replaceAll("_", " ") : "reviewed";
  }

  /** Pages read after posting a comment, so it is on screen; past these the notice says where it is. */
  const POSTED_COMMENT_PAGES = 6;

  /**
   * Reads on from the last cursor to the end, where a new comment is, so the
   * pages already loaded stay.
   */
  async function showPostedComment() {
    const from = detailKey;
    postedBelow = false;
    for (let page = 0; page < POSTED_COMMENT_PAGES; page += 1) {
      const cursor = timelineCursor;
      await loadTimeline({ append: cursor !== null, force: true, pageSize: 50 });
      if (gone || from !== detailKey) return;
      if (timelineError || !timelineHasNext || timelineCursor === cursor) break;
    }
    postedBelow = timelineHasNext;
  }

  async function loadTimeline(options: { append?: boolean; force?: boolean; pageSize?: number } = {}) {
    if (!effectiveCapabilities.inline_threads) return;
    const { append = false, force = false, pageSize = 25 } = options;
    if (!append && !force && (timelineLoaded || timelineLoading)) return;
    if (append && !timelineCursor) return;
    if (append && !force && (!timelineHasNext || timelineLoading)) return;
    lastTimelineLoad = { append, force: true };
    timelineGuard?.cancel();
    const guard = createAsyncGuard();
    timelineGuard = guard;
    timelineLoading = true;
    timelineError = null;
    try {
      const page = await invoke<PullRequestTimelinePage>("cmd_github_pr_timeline", {
        repoPath,
        number,
        after: append ? timelineCursor : null,
        pageSize,
      });
      if (!guard.isLive()) return;
      if (append) {
        const seen = new Set(timelineItems.map((item) => item.id).filter(Boolean));
        const nextItems = page.items.filter((item) => !item.id || !seen.has(item.id));
        timelineItems = [...timelineItems, ...nextItems];
      } else {
        timelineItems = page.items;
      }
      timelineTotalCount = page.total_count;
      timelineHasNext = page.has_next_page;
      if (!timelineHasNext) postedBelow = false;
      // An empty page carries no cursor; keep the one it was read from.
      timelineCursor = page.end_cursor ?? (append ? timelineCursor : null);
      timelineLoaded = true;
    } catch (error) {
      if (guard.isLive()) timelineError = failure("load", `#${number} conversation`, error);
    } finally {
      if (guard.isLive()) timelineLoading = false;
    }
  }

  function selectTab(tab: PullRequestTab) {
    // A tab the forge does not offer leads to the overview.
    if (!visibleTabs.includes(tab)) tab = "overview";
    const from = activeTab;
    activeTab = tab;
    if (tab === "files") {
      if (from !== "files") filesVisit += 1;
      filesOpened = true;
      return;
    }
    if (tab !== "conversation") return;
    conversationOpened = true;
    void loadTimeline();
    void loadThreads();
  }

  function onTabKeydown(event: KeyboardEvent) {
    const move = handleTablistKeydown(event.key, visibleTabs.indexOf(activeTab), visibleTabs.length);
    if (!move) return;
    event.preventDefault();
    selectTab(visibleTabs[move.index]);
    void tick().then(() => focusTabAt(tablist, move.index));
  }

  $effect(() => {
    void detailKey;
    diffGuard?.cancel();
    triageGuard?.cancel();
    timelineGuard?.cancel();
    threadsGuard?.cancel();
    commitsGuard?.cancel();
    rangeGuard?.cancel();
    conversationOpened = false;
    filesOpened = false;
    shownHidden.clear();
    showFilesReviewForm = false;
    includeInlineComments = true;
    timelineItems = [];
    timelineTotalCount = 0;
    timelineHasNext = false;
    postedBelow = false;
    timelineCursor = null;
    timelineLoaded = false;
    timelineLoading = false;
    timelineError = null;
    diff = null;
    diffLoading = false;
    diffError = null;
    prFiles = null;
    prFileStates = {};
    prFilesPage = 0;
    prFilesHasMore = false;
    prFilesLoading = false;
    prFilesError = null;
    prCommits = [];
    commitsLoadedKey = "";
    activeRange = { mode: "all" };
    rangeFiles = null;
    rangeFileStates = {};
    rangeLoading = false;
    rangeError = null;
    loadedDiffKey = "";
    threads = null;
    threadsLoading = false;
    threadsError = null;
    loadedThreadsKey = "";
    viewedSync?.dispose();
    viewedSync = null;
    viewedKey = "";
    viewedFiles = null;
    triage = null;
    triageLoading = false;
    triageError = null;
    untrack(() => selectTab(initialTab ?? "overview"));
    return () => {
      diffGuard?.cancel();
      triageGuard?.cancel();
      timelineGuard?.cancel();
      threadsGuard?.cancel();
      commitsGuard?.cancel();
      rangeGuard?.cancel();
      viewedSync?.dispose();
    };
  });

  $effect(() => {
    const tab = requestedTab;
    if (tab) untrack(() => selectTab(tab));
  });

  // Reads the files when their tab is open and they are not of the head on
  // screen when they were asked for.
  $effect(() => {
    const head = detail?.head_oid;
    if (activeTab !== "files" || head === undefined || diffLoading || diffError) return;
    if (loadedDiffKey === `${repoPath}:${number}:${head}`) return;
    untrack(() => void loadDiff());
  });

  // The same for the review threads and the viewed marks, which belong to a head too.
  $effect(() => {
    const head = detail?.head_oid;
    if (activeTab !== "files" || head === undefined) return;
    untrack(loadViewed);
    untrack(() => void loadCommits());
    if (threadsLoading || threadsError) return;
    // By key alone: an answer that held nothing was still an answer, and asking
    // again for it would never end.
    if (loadedThreadsKey === `${repoPath}:${number}:${head}`) return;
    untrack(() => void loadThreads());
  });

  // Reconcile persisted viewed-file blob SHAs whenever the loaded file list changes.
  $effect(() => {
    // An older commit's content is not what was marked: wait for the full diff.
    if (rangeFiles) return;
    const sourceFiles = prFiles ?? (diff?.patch ? splitUnifiedPatch(diff.patch) : null);
    if (!sourceFiles || !viewedSync) return;
    const shas = new Map<string, string>();
    for (const file of sourceFiles) {
      if (file.sha) shas.set(file.path, file.sha);
    }
    if (shas.size > 0) untrack(() => viewedSync?.reconcile(shas));
  });
</script>

{#snippet prReference(target: number)}
  {@const entry = effectivePrOrder?.order.find((candidate) => candidate.number === target)}
  <a
    class="gp-pr-ref"
    href={entry?.url || detail?.url.replace(/\/\d+$/, `/${target}`)}
    data-tip-pr={target}
    data-tip-pr-repo={repoPath}
    title={entry?.title ? `#${target} ${entry.title}` : `Pull request #${target}`}
    onclick={handlePullRequestLink}
    onauxclick={handlePullRequestLink}
  >#{target}</a>
{/snippet}

{#snippet tab(id: PullRequestTab)}
  <button
    type="button"
    {...tabProps(tabGroup, id, activeTab === id)}
    class="gp-seg-btn px-2! text-micro"
    data-active={activeTab === id ? "true" : "false"}
    data-testid="pr-tab-{id}"
    onclick={() => selectTab(id)}
    onkeydown={onTabKeydown}
  >
    {#if macos && activeTab === id}
      <span
        class="gp-liquid-selection gp-gpu"
        aria-hidden="true"
        in:receiveSelection={{ key: "pr-detail-view" }}
        out:sendSelection={{ key: "pr-detail-view" }}
      ></span>
    {/if}
    {#if id === "overview"}
      <span>Overview</span>
    {:else if id === "conversation"}
      <span>Conversation{timelineLoaded ? ` (${timelineTotalCount})` : ""}</span>
    {:else}
      <span>Files ({detail?.changed_files ?? 0})</span>
    {/if}
  </button>
{/snippet}

{#snippet checkRow(row: CheckRow)}
  {@const check = row.check}
  {@const isExpanded = expandedCheckKey === row.key}
  {@const annReport = annotationsByCheck[row.key]}
  {@const logReport = logsByCheck[row.key]}
  {@const extUrl = webAddress(check.details_url)}
  {@const offers = checkRowActions(check, checks)}
  <div class="rounded border border-edge bg-background/60 px-2 py-1 space-y-1" data-testid="pr-check-row">
    <div class="flex flex-wrap items-center gap-2">
      <span class="gp-chip" data-tone={checkTone(check.bucket)}>
        {check.conclusion || check.status}
      </span>
      <span class="font-mono text-textPrimary truncate flex-1 min-w-0">
        {#if check.workflow_name}<span class="text-textMuted">{check.workflow_name} / </span>{/if}{check.name}
      </span>
      {#if effectiveCapabilities.check_logs}
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-testid="pr-check-annotations-toggle"
        aria-expanded={isExpanded}
        onclick={() => toggleCheckDiagnostics(row)}
      >
        {isExpanded ? "Hide diagnostics" : "Logs & annotations"}
      </button>
      {/if}
      {#if offers.rerun}
        {@const rerun = offers.rerun}
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          data-testid="pr-check-rerun-job"
          disabled={Boolean(busyCheckAction) || busy || locked}
          onclick={() => void runCheckAction(rerun)}
        >
          {sameCheckAction(busyCheckAction, rerun) ? "Re-running…" : "Rerun job…"}
        </button>
      {/if}
      {#if offers.cancel}
        {@const cancel = offers.cancel}
        <button
          type="button"
          class="gp-btn"
          data-variant="danger"
          data-size="sm"
          data-testid="pr-check-cancel-run"
          disabled={Boolean(busyCheckAction) || busy || locked}
          title="Stops every unfinished job of this workflow run"
          onclick={() => void runCheckAction(cancel)}
        >
          {sameCheckAction(busyCheckAction, cancel) ? "Cancelling…" : "Cancel run…"}
        </button>
      {/if}
      {#if extUrl}
        <button
          type="button"
          class="gp-btn"
          data-variant="ghost"
          data-size="sm"
          aria-label="Details of {check.name} in your browser"
          onclick={() => void openWebAddress(extUrl)}
        >Details</button>
      {/if}
    </div>
    {#if isExpanded}
      {@const failureMessage = checkMessage(check, logReport)}
      <div class="pt-1.5 space-y-2 text-micro" data-testid="pr-check-annotations">
        <div class="flex flex-wrap items-center gap-2">
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="pr-check-add-task"
            disabled={addingTask || (!logReport && Boolean(check.check_run_id))}
            onclick={() => void addToTasks({ kind: "check", check, logs: logReport ?? null })}
          >Add to tasks</button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="pr-check-send-to-agent"
            disabled={handingOver || !failureMessage}
            onclick={() => void handOver(failureMessage, "terminal")}
          >Send to agent</button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={handingOver || !failureMessage}
            onclick={() => void handOver(failureMessage, "mavi")}
          >Send to Manvi</button>
        </div>
        {#if annotationsLoading[row.key]}
          <div class="text-textMuted">Loading annotations…</div>
        {:else if !check.check_run_id}
          <div class="text-textMuted">This is a commit status, not a check run, so GitHub keeps no annotations or logs for it.</div>
        {:else if annReport && !annReport.available}
          <div class="flex flex-wrap items-center gap-2 text-warn">
            <span class="min-w-0">{annReport.error || "Annotations unavailable."}</span>
            <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadAnnotations(row)}>Try again</button>
          </div>
        {:else if annReport && annReport.annotations.length === 0}
          <div class="text-textMuted">No check-run annotations reported by GitHub.</div>
        {:else if annReport}
          {#each annReport.annotations as ann, annIdx (annIdx)}
            <div class="rounded bg-surface/60 px-2 py-1 font-mono space-y-0.5">
              <div class="flex items-center gap-2 text-meta">
                <span class="gp-chip" data-tone={annotationTone(ann.annotation_level)}>{ann.annotation_level || "notice"}</span>
                {#if ann.path}
                  <button
                    type="button"
                    class="text-accent hover:underline font-mono text-left"
                    data-testid="pr-check-annotation-jump"
                    onclick={() => jumpToAnnotation(ann)}
                  >
                    {ann.path}{ann.start_line ? `:${ann.start_line}` : ""}
                  </button>
                {/if}
                {#if ann.title}<span class="text-textPrimary font-medium">{ann.title}</span>{/if}
              </div>
              {#if ann.message}<div class="whitespace-pre-wrap text-textPrimary/90">{ann.message}</div>{/if}
            </div>
          {/each}
          {#if annReport.truncated}
            <div class="text-meta text-warn">Showing first {annReport.annotations.length} annotations; open Details on GitHub for more.</div>
          {/if}
        {/if}
        {#if check.check_run_id}
          {@const logQuery = logSearchByCheck[row.key] ?? ""}
          {@const logQueryLower = logQuery.trim().toLowerCase()}
          {@const errorMatches = collectLogErrors(logReport, logQuery)}
          {@const activeErrorIdx = errorCursorByCheck[row.key] ?? -1}
          {@const activeError = activeErrorIdx >= 0 && activeErrorIdx < errorMatches.length ? errorMatches[activeErrorIdx] : null}
          <div class="pt-1.5 space-y-1.5" data-testid="pr-check-logs">
            <div class="flex flex-wrap items-center justify-between gap-2 text-meta font-medium text-textPrimary">
              <span>Job logs</span>
              <div class="flex items-center gap-1.5">
                {#if logReport?.cached}
                  <span class="gp-chip" data-tone="neutral">cached</span>
                {/if}
                {#if checkIsActionsJob(check) && !logsLoading[row.key]}
                  <button type="button" class="gp-btn" data-size="sm" onclick={() => void loadLogs(row)}>Refresh logs</button>
                {/if}
              </div>
            </div>
            {#if !checkIsActionsJob(check)}
              <div class="flex flex-wrap items-center gap-2 text-textMuted" data-testid="pr-check-logs-external">
                <span class="min-w-0">Job logs are only available for GitHub Actions jobs. Open Details to inspect external CI logs.</span>
              </div>
            {:else if logsLoading[row.key]}
              <div class="text-textMuted">Loading Actions job logs…</div>
            {:else if logReport && !logReport.available}
              <div class="flex flex-wrap items-center gap-2 text-warn">
                <span class="min-w-0">{logReport.error || "Job logs unavailable."}</span>
                <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadLogs(row)}>Try again</button>
              </div>
            {:else if logReport}
              <div class="flex flex-wrap items-center gap-1.5">
                <input
                  type="search"
                  class="gp-field flex-1 min-w-36 text-micro"
                  placeholder="Search job logs…"
                  aria-label="Search job logs for {check.name}"
                  data-testid="pr-check-log-search"
                  value={logQuery}
                  oninput={(e) => {
                    logSearchByCheck = { ...logSearchByCheck, [row.key]: (e.currentTarget as HTMLInputElement).value };
                    errorCursorByCheck = { ...errorCursorByCheck, [row.key]: -1 };
                  }}
                />
                <button
                  type="button"
                  class="gp-btn shrink-0"
                  data-size="sm"
                  data-testid="pr-check-log-prev-error"
                  disabled={errorMatches.length === 0}
                  onclick={() => jumpLogError(row.key, logReport, -1)}
                >Prev error</button>
                <button
                  type="button"
                  class="gp-btn shrink-0"
                  data-size="sm"
                  data-testid="pr-check-log-next-error"
                  disabled={errorMatches.length === 0}
                  onclick={() => jumpLogError(row.key, logReport, 1)}
                >Next error</button>
                {#if errorMatches.length > 0}
                  <span class="font-mono text-meta text-textMuted">
                    {activeErrorIdx >= 0 ? activeErrorIdx + 1 : 0}/{errorMatches.length}
                  </span>
                {/if}
              </div>
              {#if activeError}
                <div class="rounded bg-warn/25 px-2 py-1 font-mono whitespace-pre-wrap break-words text-textPrimary" role="status" data-testid="pr-check-log-current-error">{activeError.text}</div>
              {/if}
              {#if (logReport.steps ?? []).length > 0}
                <div class="space-y-1" data-testid="pr-check-log-steps">
                  {#each logReport.steps ?? [] as step, sIdx (sIdx)}
                    {@const filteredLines = logQueryLower
                      ? numberedLines(step.lines).filter(({ text }) => text.toLowerCase().includes(logQueryLower))
                      : numberedLines(step.lines)}
                    {@const isStepOpen = stepExpanded(row.key, sIdx, step.has_error)}
                    {#if !logQueryLower || filteredLines.length > 0 || step.name.toLowerCase().includes(logQueryLower)}
                      <div class="rounded border border-edge bg-surface/50 overflow-hidden">
                        <button
                          type="button"
                          class="flex w-full items-center justify-between gap-2 px-2 py-1 text-left font-mono text-micro hover:bg-surface/80"
                          aria-expanded={isStepOpen}
                          onclick={() => toggleLogStep(row.key, sIdx, step.has_error)}
                        >
                          <span class="truncate text-textPrimary">{isStepOpen ? "▾" : "▸"} {step.name}</span>
                          <span class="flex items-center gap-1.5 shrink-0">
                            {#if step.has_error}
                              <span class="gp-chip" data-tone="danger">error</span>
                            {/if}
                            <span class="text-textMuted">{filteredLines.length} lines</span>
                          </span>
                        </button>
                        {#if isStepOpen}
                          <div class="max-h-48 overflow-auto bg-background/90 px-2 py-1 font-mono text-micro space-y-0.5">
                            {#each filteredLines as { text: line, index: lineIndex } (lineIndex)}
                              {@const isCurrentErr = activeError?.stepIndex === sIdx && activeError.lineIndex === lineIndex}
                              <div
                                class="whitespace-pre-wrap break-words {isCurrentErr
                                  ? 'bg-warn/25 text-textPrimary font-medium rounded px-1'
                                  : isLogErrorLine(line)
                                    ? 'text-danger'
                                    : 'text-textPrimary/90'}"
                              >{line}</div>
                            {/each}
                            {#if step.truncated}
                              <div class="text-meta text-warn">Only this step's last lines and its errors are shown.</div>
                            {/if}
                          </div>
                        {/if}
                      </div>
                    {/if}
                  {/each}
                  {#if logReport.steps_omitted}
                    <div class="text-meta text-warn">{logReport.steps_omitted} more {logReport.steps_omitted === 1 ? "step is" : "steps are"} not listed.</div>
                  {/if}
                </div>
              {/if}
              {#if logReport.failed_steps.length > 0}
                <div class="space-y-1" data-testid="pr-check-failed-steps">
                  {#each logReport.failed_steps as step, sIdx (sIdx)}
                    <div class="rounded bg-surface/70 px-2 py-1 font-mono space-y-0.5">
                      <div class="text-danger font-medium">Step failed: {step.name}</div>
                      {#each step.error_lines as errLine, eIdx (eIdx)}
                        <div class="whitespace-pre-wrap text-textPrimary/90">{errLine}</div>
                      {/each}
                    </div>
                  {/each}
                </div>
              {/if}
              {#if logReport.log_tail}
                {@const filteredTail = logQueryLower
                  ? logReport.log_tail.split("\n").filter((l) => l.toLowerCase().includes(logQueryLower)).join("\n")
                  : logReport.log_tail}
                <pre class="max-h-56 overflow-auto rounded bg-background/90 border border-edge p-2 font-mono text-micro whitespace-pre-wrap text-textPrimary/90" data-testid="pr-check-log-tail">{filteredTail || "No log lines matched the filter."}</pre>
              {:else}
                <div class="text-textMuted">Job log output was empty.</div>
              {/if}
              {#if logReport.truncated}
                <div class="text-meta text-warn">Showing trailing 128 KiB of {Math.round(logReport.total_bytes / 1024)} KiB log output.</div>
              {/if}
            {/if}
          </div>
        {/if}
      </div>
    {/if}
  </div>
{/snippet}

<div data-pr-detail={number} class="mt-2 p-3 rounded-xl border border-edge bg-background/60 text-xs space-y-3">
  {#if loadError && !detail}
    <div class="gp-notice" data-tone="danger" role="alert">
      <span class="min-w-0 flex-1">{loadError}</span>
      <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void load()}>Try again</button>
    </div>
  {:else if !detail || detailOf !== detailKey}
    <Skeleton variant="text" count={2} />
  {:else}
    <div class="space-y-2" data-testid="pr-detail-header">
      {#if showTitle}
        <div class="text-sm font-medium text-textPrimary [overflow-wrap:anywhere]">
          {detail.title} <span class="font-mono font-normal text-textMuted">#{number}</span>
        </div>
      {/if}
      <div class="flex flex-wrap items-center gap-1.5">
        {#each facts as fact, index (index)}
          <span class="gp-chip" data-tone={fact.tone}>{fact.label}</span>
        {/each}
        {#if isForkPr(detail)}<span class="gp-chip" data-tone="warn" title={FORK_CHIP_TITLE}>fork</span>{/if}
        {#if detail.auto_merge_enabled}<span class="gp-chip" data-tone="accent" data-testid="pr-auto-merge-badge">Auto-merge</span>{/if}
        {#if threads && threads.threads.length > 0}
          <span class="gp-chip" data-tone={unresolvedThreads > 0 ? "warn" : "neutral"} data-testid="pr-unresolved-threads">
            {unresolvedThreads}{threads.truncated ? "+" : ""} unresolved {unresolvedThreads === 1 && !threads.truncated ? "thread" : "threads"}
          </span>
        {/if}
        <span class="ml-auto flex flex-wrap items-center gap-1.5">
          <button type="button" class="gp-btn" data-size="sm" onclick={() => void discussInMavi()}>Discuss in Manvi</button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="pr-detail-refresh"
            aria-label="Refresh pull request #{number}"
            disabled={refreshing || busy}
            onclick={() => void refresh()}
          >{refreshing ? "Refreshing…" : "Refresh"}</button>
          {#if webAddress(detail.url)}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              onclick={() => detail && void openWebAddress(detail.url)}
            >Open on {forgeKindLabel(forgeKind)}</button>
          {/if}
        </span>
      </div>
      <div class="flex flex-wrap gap-x-3 gap-y-1 text-meta text-textMuted font-mono">
        <span>by {authorName(detail.author) || "unknown"}</span>
        <span class="[overflow-wrap:anywhere]">{prHeadLabel(detail)} → {detail.base_ref} @ {shortHash(detail.head_oid)}</span>
        <span><span class="text-ok">+{detail.additions}</span> <span class="text-danger">−{detail.deletions}</span> in {detail.changed_files} file{detail.changed_files === 1 ? "" : "s"}</span>
        {#if openedAt !== null}<span title={formatDate(openedAt / 1000)}>opened {formatAge(openedAt, readAt)}</span>{/if}
        {#if updatedAt !== null}<span title={formatDate(updatedAt / 1000)}>updated {formatAge(updatedAt, readAt)}</span>{/if}
        <span>as of {formatSnapshotTime(readAt)}</span>
      </div>
      {#if stackContext && stackContext.total >= 2}
        <PullRequestStackNavBar
          {stackContext}
          currentNumber={number}
          {onSelectPr}
        />
      {/if}
    </div>
    {#if loadError}
      <div class="gp-notice" data-tone="danger" role="alert">
        <span class="min-w-0 flex-1">{loadError} What is shown is from the last read.</span>
        <button type="button" class="gp-btn shrink-0" data-size="sm" disabled={refreshing} onclick={() => void load()}>Try again</button>
      </div>
    {/if}
    {#if newCommits}
      <div class="gp-notice" data-tone="warn" data-testid="pr-new-commits">
        <span class="min-w-0 flex-1">New commits arrived. This still shows {shortHash(detail.head_oid)}; the head is now {shortHash(listHeadOid)}.</span>
        <button type="button" class="gp-btn shrink-0" data-size="sm" disabled={refreshing || busy} onclick={() => void refresh()}>Refresh</button>
      </div>
    {/if}
    {#if earlierCount > 0}
      <div class="gp-notice" data-tone="info" data-testid="pr-earlier-comments">
        <span class="min-w-0 flex-1">
          {earlierCount} inline comment{earlierCount === 1 ? " was" : "s were"} written on an earlier commit and {earlierCount === 1 ? "is" : "are"} not part of a review of this one.
        </span>
        <button
          type="button"
          class="gp-btn shrink-0"
          data-size="sm"
          disabled={busy}
          onclick={() => earlierScopes.forEach((key) => reviewCommentsStore.clearScope(key))}
        >Discard {earlierCount === 1 ? "it" : "them"}</button>
      </div>
      <!-- Their lines may be gone, so they are read here and not on the patch. -->
      <ul class="my-1 max-h-48 space-y-1 overflow-y-auto text-micro" data-testid="pr-earlier-comments-list">
        {#each earlierComments as comment (comment.id)}
          <li class="select-text">
            <span class="font-mono text-textMuted break-all">{comment.filePath}:{comment.startLine}</span>
            <span class="block whitespace-pre-wrap break-words text-textPrimary">{comment.note}</span>
          </li>
        {/each}
      </ul>
    {/if}
    <div
      bind:this={tablist}
      class="gp-segmented my-2 inline-flex p-0.5!"
      class:gp-liquid-tabs={macos}
      role="tablist"
      aria-label="Pull request view"
    >
      {#each visibleTabs as id (id)}{@render tab(id)}{/each}
    </div>
    <div role="tabpanel" id={panelId(tabGroup, "conversation")} aria-labelledby="{tabGroup}-tab-conversation" hidden={activeTab !== "conversation"}>
      {#if conversationOpened}
      <div class="space-y-3" data-testid="pr-conversation-panel">
        <div class="flex items-center justify-between gap-2 text-micro text-textMuted">
          <span>
            {#if timelineLoaded}
              Showing {timelineItems.length} of {timelineTotalCount} {timelineTotalCount === 1 ? "entry" : "entries"}
            {:else if timelineLoading}
              Loading conversation…
            {:else}
              Conversation
            {/if}
          </span>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={timelineLoading}
            onclick={() => void loadTimeline({ force: true })}
          >Refresh</button>
        </div>

        {#if timelineLoading && !timelineLoaded}
          <Skeleton variant="text" count={3} />
        {/if}
        {#if timelineError}
          <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
            <span>{timelineError}</span>
            <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadTimeline(lastTimelineLoad)}>Try again</button>
          </div>
        {/if}
        {#if threadsError}
          <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
            <span>{threadsError}</span>
            <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadThreads(true)}>Try again</button>
          </div>
        {/if}
        {#if threads && threads.threads.length > 0}
          <section class="space-y-2" aria-label="Review threads" data-testid="pr-conversation-threads">
            <div class="flex flex-wrap items-center justify-between gap-2 text-micro text-textMuted">
              <span>
                Review threads ({openThreads.length} unresolved / {threads.threads.length} total)
              </span>
              {#if threads.truncated}
                <span class="text-warn">Showing {threads.threads.length} of {threads.total_count} threads; the rest are on GitHub.</span>
              {/if}
            </div>
            <div class="overflow-hidden rounded border border-border bg-background py-1">
              {#each threads.threads as thread (thread.id)}
                <ReviewThreadCard
                  {thread}
                  showLocation
                  busy={busy || locked}
                  draftKey={prReplyDraftKey(repoPath, number, thread.id)}
                  onReply={replyToThread}
                  onResolve={resolveThread}
                  onApplySuggestion={applySuggestion}
                  onSend={sendThreadToAgent}
                  sending={sendingThread}
                  {repoPath}
                />
              {/each}
            </div>
          </section>
        {/if}
        {#if timelineLoaded && timelineItems.length === 0}
          <div class="text-meta text-textMuted italic">No comments or reviews yet.</div>
        {:else if timelineItems.length > 0}
          <div class="space-y-2.5" data-testid="pr-timeline-list">
            {#each timelineItems as item (item.id || `${item.kind}:${item.created_at}:${item.author}`)}
              <article class="rounded-lg border border-edge bg-surface/50 p-2.5 space-y-1.5" data-timeline-kind={item.kind}>
                <PullRequestByline
                  author={authorName(item.author) || "ghost"}
                  at={item.created_at}
                  url={item.url}
                  what={item.kind === "review" ? "review" : "comment"}
                >
                  {#if item.kind === "review"}
                    <span class="gp-chip" data-size="inline" data-tone={reviewStateTone(item.state)}>{reviewStateLabel(item.state)}</span>
                  {:else}
                    {@const association = associationLabel(item.author_association)}
                    <span>commented</span>
                    {#if association}<span class="gp-chip" data-size="inline" data-tone="neutral">{association}</span>{/if}
                    {#if item.edited}<span>edited</span>{/if}
                  {/if}
                </PullRequestByline>
                {#if item.minimized_reason}
                  <div class="flex flex-wrap items-center gap-2 text-meta text-textMuted">
                    <span>{hiddenLabel(item.minimized_reason)}</span>
                    <button
                      type="button"
                      class="gp-btn"
                      data-variant="ghost"
                      data-size="sm"
                      aria-expanded={shownHidden.has(item.id)}
                      onclick={() => (shownHidden.has(item.id) ? shownHidden.delete(item.id) : shownHidden.add(item.id))}
                    >{shownHidden.has(item.id) ? "Hide comment" : "Show comment"}</button>
                  </div>
                {/if}
                {#if (item.body.trim() || item.body_truncated) && (!item.minimized_reason || shownHidden.has(item.id))}
                  <PullRequestBody source={item.body} truncated={item.body_truncated} {repoPath} what={item.kind === "review" ? "review" : "comment"} />
                {/if}
                {#if item.review_comments.length > 0}
                  <div class="mt-2 space-y-2 pl-2.5">
                    {#each item.review_comments as rc (rc.id || `${rc.path}:${rc.line}:${rc.created_at}`)}
                      <div class="space-y-1 rounded-md bg-background/40 p-2">
                        <PullRequestByline author={authorName(rc.author) || "ghost"} at={rc.created_at} url={rc.url} what="comment">
                          <span class="font-mono text-textPrimary [overflow-wrap:anywhere]">{visiblePath(rc.path)}{rc.line ? `:${rc.line}` : ""}</span>
                        </PullRequestByline>
                        {#if rc.body.trim() || rc.body_truncated}
                          <PullRequestBody source={rc.body} truncated={rc.body_truncated} {repoPath} what="comment" />
                        {/if}
                      </div>
                    {/each}
                    {#if item.review_comments_truncated}
                      <div class="text-micro text-warn">More inline comments are on GitHub.</div>
                    {/if}
                  </div>
                {/if}
              </article>
            {/each}
          </div>

          {#if timelineHasNext && timelineCursor}
            <div>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                disabled={timelineLoading}
                data-testid="pr-timeline-load-more"
                onclick={() => void loadTimeline({ append: true })}
              >{timelineLoading ? "Loading…" : "Load more"}</button>
            </div>
          {/if}
        {/if}

        {#if postedBelow}
          <div class="gp-notice" data-tone="info" role="status" data-testid="pr-comment-posted-below">
            Your comment is posted. It comes after the entries loaded here.
          </div>
        {/if}
        <div class="space-y-1.5 pt-2">
          <textarea
            class="gp-field-multi w-full min-h-16 font-sans"
            placeholder="Write a comment (Markdown supported)"
            aria-label="Discussion comment for #{number}"
            bind:value={commentBody}
            disabled={busy || locked}
          ></textarea>
          <div class="flex items-center gap-1.5">
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-testid="pr-post-comment-btn"
              disabled={busy || locked || !commentBody.trim()}
              onclick={postComment}
            >Comment…</button>
          </div>
        </div>
      </div>
      {/if}
    </div>
    <div class="space-y-3" role="tabpanel" id={panelId(tabGroup, "files")} aria-labelledby="{tabGroup}-tab-files" hidden={activeTab !== "files"}>
    {#if filesOpened}
      <!-- Outside the diff: threads are shown nowhere else, and are read on their own. -->
      {#if threadsError}
        <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert" data-testid="pr-threads-error">
          <span>{threadsError}</span>
          <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadThreads(true)}>Try again</button>
        </div>
      {/if}
      {#if threads?.truncated}
        <div class="text-micro text-warn" data-testid="pr-threads-truncated">
          Showing {threads.threads.length} of {threads.total_count} review threads; the rest are on GitHub.
        </div>
      {/if}
      {#if threads && openThreads.length > 0}
        <div class="flex flex-wrap items-center gap-2 text-micro text-textMuted" data-testid="pr-open-threads-bar">
          <span>{openThreads.length} open review {openThreads.length === 1 ? "thread" : "threads"}</span>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="pr-threads-add-task"
            disabled={addingTask}
            onclick={() => threads && void addToTasks({ kind: "threads", threads: threads.threads, truncated: threads.truncated })}
          >Add to tasks</button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            data-testid="pr-threads-send-to-agent"
            disabled={handingOver || !threadsMessage}
            onclick={() => void handOver(threadsMessage, "terminal")}
          >Send to agent</button>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={handingOver || !threadsMessage}
            onclick={() => void handOver(threadsMessage, "mavi")}
          >Send to Manvi</button>
        </div>
      {/if}
      {#if detail.head_oid}
        <AiReviewPanel
          {repoPath}
          target={{ kind: "pull_request", number, head_oid: detail.head_oid }}
          subject={`#${number}`}
        />
        {#if isGitHub}
          <ManviReviewSection
            {repoPath}
            {number}
            headOid={detail.head_oid}
            compact={Boolean(diff || prFiles) && patchHead !== "other" && !rangeFiles}
            review={manviReview}
            onReview={(next) => {
              manviReview = next;
              manviDismissedIds = new Set();
              manviSeverityFilter = "all";
              manviPersonaFilter = "all";
            }}
            dismissedIds={manviDismissedIds}
            onDismissFinding={dismissManviFinding}
            severityFilter={manviSeverityFilter}
            onSeverityFilter={(next) => (manviSeverityFilter = next)}
            personaFilter={manviPersonaFilter}
            onPersonaFilter={(next) => (manviPersonaFilter = next)}
            onJump={patchHead === "other" ? undefined : jumpToLine}
            onPostFindingToReview={canPostFinding ? postManviFindingToReview : undefined}
            onSendFindingToAgent={(finding) => void sendManviFindingToAgent(finding)}
          />
        {/if}
      {/if}
      {#key filesVisit}
      {#if diffLoading && !diff && !prFiles}
        <Skeleton variant="text" count={4} />
      {:else if diffError}
        <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
          <span>{diffError}</span>
          <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadDiff(true)}>Try again</button>
        </div>
        {#if threads && threads.threads.length > 0}
          <div class="overflow-hidden rounded border border-border bg-background" data-testid="pr-threads-without-diff">
            {#each threads.threads as thread (thread.id)}
              <ReviewThreadCard
                {thread}
                showLocation
                busy={busy || locked}
                draftKey={prReplyDraftKey(repoPath, number, thread.id)}
                onReply={replyToThread}
                onResolve={resolveThread}
                onApplySuggestion={applySuggestion}
                onSend={sendThreadToAgent}
                sending={sendingThread}
                {repoPath}
              />
            {/each}
          </div>
        {/if}
      {:else if diff || prFiles}
        {#if prComments.length > 0}
          <div class="rounded-lg border border-accent/35 bg-accent/10 overflow-hidden text-micro" data-testid="pr-review-comments-bar">
            <div class="flex flex-wrap items-center gap-2 px-2.5 py-1.5">
              <span class="gp-chip" data-tone="accent" data-testid="pr-review-comments-count">
                {prComments.length} comment{prComments.length === 1 ? "" : "s"} anchored
              </span>
              {#if open}
                <button
                  type="button"
                  class="gp-btn"
                  data-variant="primary"
                  data-size="sm"
                  disabled={busy || locked}
                  aria-expanded={showFilesReviewForm}
                  data-testid="pr-open-github-review"
                  onclick={() => (showFilesReviewForm = !showFilesReviewForm)}
                >
                  Submit review to GitHub
                </button>
              {/if}
              <button
                type="button"
                class="gp-btn"
                data-variant={open ? undefined : "primary"}
                data-size="sm"
                disabled={sendingComments}
                data-testid="pr-send-review-comments"
                onclick={() => void sendPrCommentsToAgent("terminal")}
              >
                {#if prBatch && prBatch.batchCount > 1}
                  Send batch {prBatch.batchIndex + 1} of {prBatch.batchCount} ({prBatch.comments.length} of {prSendPlan.pending.length} unsent review comments) to agent
                {:else}
                  Send {prComments.length} review comment{prComments.length === 1 ? "" : "s"} to agent
                {/if}
              </button>
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                disabled={sendingComments}
                data-testid="pr-send-review-comments-mavi"
                onclick={() => void sendPrCommentsToAgent("mavi")}
              >
                Send to Manvi
              </button>
              <button
                type="button"
                class="gp-btn ml-auto"
                data-variant="ghost"
                data-size="sm"
                onclick={() => {
                  reviewCommentsStore.clearScope(reviewScopeKey);
                  showFilesReviewForm = false;
                }}
              >
                Clear
              </button>
            </div>
            {#if open && showFilesReviewForm}
              <div class="bg-surface/60 p-2.5 space-y-2" data-testid="pr-files-review-form">
                <div class="flex flex-wrap items-center justify-between gap-2">
                  <div class="gp-segmented inline-flex p-0.5!" role="group" aria-label="Review verdict">
                    <button
                      type="button"
                      class="gp-seg-btn px-2! text-micro"
                      aria-pressed={filesReviewVerdict === "comment"}
                      data-active={filesReviewVerdict === "comment" ? "true" : "false"}
                      onclick={() => (filesReviewVerdict = "comment")}
                    >
                      Comment
                    </button>
                    <button
                      type="button"
                      class="gp-seg-btn px-2! text-micro"
                      aria-pressed={filesReviewVerdict === "approve"}
                      data-active={filesReviewVerdict === "approve" ? "true" : "false"}
                      onclick={() => (filesReviewVerdict = "approve")}
                    >
                      Approve
                    </button>
                    <button
                      type="button"
                      class="gp-seg-btn px-2! text-micro"
                      aria-pressed={filesReviewVerdict === "request_changes"}
                      data-active={filesReviewVerdict === "request_changes" ? "true" : "false"}
                      onclick={() => (filesReviewVerdict = "request_changes")}
                    >
                      Request changes
                    </button>
                  </div>
                  <span class="font-mono text-meta text-textMuted">
                    Pinned to {shortHash(detail.head_oid)}
                  </span>
                </div>
                <textarea
                  class="gp-field-multi w-full min-h-14 font-sans"
                  placeholder="Optional review summary…"
                  aria-label="Review summary for #{number}"
                  bind:value={reviewBody}
                  disabled={busy || locked}
                ></textarea>
                <div class="flex items-center justify-end gap-1.5">
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="ghost"
                    data-size="sm"
                    disabled={busy}
                    onclick={() => (showFilesReviewForm = false)}
                  >
                    Cancel
                  </button>
                  <button
                    type="button"
                    class="gp-btn"
                    data-variant="primary"
                    data-size="sm"
                    disabled={busy || locked || patchHead === "other"}
                    data-testid="pr-submit-batched-review"
                    onclick={() => review(filesReviewVerdict, true)}
                  >
                    Submit review ({prComments.length} inline comment{prComments.length === 1 ? "" : "s"})
                  </button>
                </div>
              </div>
            {/if}
          </div>
        {/if}
        {#if prFiles}
          <div class="flex flex-wrap items-center justify-between gap-2 text-micro text-textMuted" data-testid="pr-files-listed">
            <span>
              {diff ? "This diff is too large to load whole" : "GitHub did not send this diff whole"}, so its files load separately. Listing {prFiles.length} of {detail.changed_files} files.
              {#if !prFilesHasMore && prFiles.length < detail.changed_files}GitHub lists no more than these; open it there for the rest.{/if}
            </span>
            {#if prFilesHasMore}
              <button
                type="button"
                class="gp-btn shrink-0"
                data-size="sm"
                data-testid="pr-files-load-more"
                disabled={diffLoading || prFilesLoading}
                onclick={() => void loadMoreFiles()}
              >
                {prFilesLoading ? "Loading…" : "List more files"}
              </button>
            {/if}
          </div>
        {/if}
        {#if prFilesError}
          <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
            <span>{prFilesError}</span>
            <button type="button" class="gp-btn shrink-0" data-size="sm" disabled={diffLoading} onclick={() => void (prFiles ? loadMoreFiles() : loadDiff(true))}>Try again</button>
          </div>
        {/if}
        {#if viewedFiles && (viewedError || viewedFiles.localOnly.length > 0)}
          <div class="gp-notice flex flex-wrap items-center justify-between gap-2" data-tone="warn" role="status" data-testid="pr-viewed-notice">
            <span class="min-w-0 flex-1">
              {#if viewedError}{viewedError}{/if}
              {#if viewedFiles.localOnly.length > 0}
                {viewedFiles.localOnly.length} viewed {viewedFiles.localOnly.length === 1 ? "file is" : "files are"} marked only on this computer.
              {:else if !viewedFiles.synced}
                Files you mark are kept on this computer.
              {/if}
            </span>
            {#if viewedFiles.synced && viewedFiles.localOnly.length > 0}
              <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => viewedSync?.sendLocal()}>Mark on GitHub</button>
            {:else if !viewedFiles.synced}
              <button type="button" class="gp-btn shrink-0" data-size="sm" disabled={viewedFiles.loading} onclick={() => void viewedSync?.load()}>Try again</button>
            {/if}
          </div>
        {/if}
        {#if patchHead === "other" && patchCurrent}
          <div class="gp-notice" data-tone="warn" data-testid="pr-patch-head">
            <span class="min-w-0 flex-1">
              These files are at {shortHash(diff?.head_oid ?? "")} and the pull request was read at {shortHash(detail.head_oid)}. Inline comments wait until both are of one commit.
            </span>
            <button type="button" class="gp-btn shrink-0" data-size="sm" disabled={refreshing || busy} onclick={() => void refresh()}>Refresh</button>
          </div>
        {:else if patchHead === "unknown"}
          <div class="gp-notice" data-tone="unknown" data-testid="pr-patch-head">
            <span class="min-w-0 flex-1">Couldn't tell which commit these files were read at, so an inline comment could land on the wrong line if there was a push just now.</span>
            <!-- Files listed one by one never say their commit, so asking again would not help. -->
            {#if diff}
              <button type="button" class="gp-btn shrink-0" data-size="sm" disabled={diffLoading} onclick={() => void loadDiff(true)}>Read files again</button>
            {/if}
          </div>
        {/if}
        {#if rangeError}
          <div class="gp-notice flex items-center justify-between gap-2" data-tone="danger" role="alert">
            <span>{rangeError}</span>
            <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => (rangeError = null)}>Dismiss</button>
          </div>
        {/if}
        <PullRequestDiffViewer
          patch={rangeFiles ? "" : (diff?.patch ?? "")}
          fileList={rangeFiles ?? prFiles}
          fileStates={rangeFiles ? rangeFileStates : prFileStates}
          onLoadFile={rangeFiles ? undefined : (path) => void loadPrFile(path)}
          onLoadFileContent={loadPrFileContent}
          truncated={rangeFiles ? rangeTruncated : !prFiles && diff?.truncated}
          totalBytes={rangeFiles ? undefined : diff?.total_bytes}
          emptyMessage="No textual file changes in this pull request."
          draftScopeKey={reviewScopeKey}
          comments={prComments}
          onAddComment={patchHead === "other" || diffLoading || rangeFiles || !effectiveCapabilities.inline_threads ? undefined : addPrComment}
          onRemoveComment={removePrComment}
          reviewThreads={effectiveCapabilities.inline_threads ? (threads?.threads ?? []) : []}
          threadsBusy={busy || locked}
          threadDraftKey={(threadId) => prReplyDraftKey(repoPath, number, threadId)}
          onReplyThread={effectiveCapabilities.inline_threads ? replyToThread : undefined}
          onResolveThread={effectiveCapabilities.inline_threads ? resolveThread : undefined}
          onApplySuggestion={applySuggestion}
          viewedPaths={isGitHub ? viewedFiles?.viewed : undefined}
          changedSinceViewed={isGitHub ? viewedFiles?.changed : undefined}
          onToggleViewed={rangeFiles || !isGitHub ? undefined : (path, viewed, sha) => viewedSync?.toggle(path, viewed, sha)}
          onSendThread={sendThreadToAgent}
          sendingThread={sendingThread}
          threadsRepoPath={repoPath}
          commits={prCommits}
          commitsTruncated={prCommitsTruncated}
          {activeRange}
          {rangeLoading}
          onSelectRange={(selection) => void selectCommitRange(selection)}
          annotations={loadedAnnotations}
          manviFindings={patchHead === "other" ? [] : visibleManviFindings}
          manviUnanchoredIds={manviReview?.unanchored_findings ?? []}
          onDismissManviFinding={dismissManviFinding}
          onPostManviFinding={canPostFinding ? postManviFindingToReview : undefined}
          onSendManviFinding={(finding) => void sendManviFindingToAgent(finding)}
          onJumpToManviFinding={jumpToLine}
          jumpTarget={annotationJumpTarget}
          onJumpHandled={() => (annotationJumpTarget = null)}
        />
      {/if}
      {/key}
    {/if}
    </div>
    <div class="space-y-3" role="tabpanel" id={panelId(tabGroup, "overview")} aria-labelledby="{tabGroup}-tab-overview" hidden={activeTab !== "overview"}>
    {#if detail.body.trim() || detail.body_truncated}
      {#key detailKey}
        <div data-testid="pr-description-body">
          <PullRequestBody
            source={detail.body}
            truncated={detail.body_truncated}
            {repoPath}
            what="description"
            onToggleCheckbox={isGitHub && !detail.body_truncated ? toggleChecklistItem : undefined}
          />
        </div>
      {/key}
    {:else}
      <div class="text-textMuted italic">No description.</div>
    {/if}

    {#if checks.length > 0}
      {@const failedRuns = failedRunActions(checks)}
      <div class="rounded-lg border border-edge bg-surface/40 p-2 space-y-1.5" data-testid="pr-checks-panel">
        <div class="flex flex-wrap items-center justify-between gap-2 text-meta font-medium text-textPrimary">
          <span>Checks ({checks.length})</span>
          <div class="flex flex-wrap items-center gap-1.5">
            <span class="font-normal text-textMuted">{checksSummary(checks)}</span>
            {#each failedRuns as run (run.runId)}
              <button
                type="button"
                class="gp-btn"
                data-size="sm"
                data-testid="pr-check-rerun-failed"
                disabled={Boolean(busyCheckAction) || busy || locked}
                onclick={() => void runCheckAction(run)}
              >
                {sameCheckAction(busyCheckAction, run) ? "Re-running…" : failedRuns.length > 1 ? `Rerun failed (${run.workflow})…` : "Rerun failed…"}
              </button>
            {/each}
          </div>
        </div>
        {#if checkActionNotice}
          <div class="gp-notice" data-tone="ok" role="status">{checkActionNotice}</div>
        {/if}
        {#if checkActionError}
          <div class="gp-notice" data-tone="danger" role="alert">{checkActionError}</div>
        {/if}
        <div class="space-y-1">
          {#each checkRows.attention as row (row.key)}{@render checkRow(row)}{/each}
          {#if checkRows.passing.length > 0}
            <button
              type="button"
              class="gp-btn"
              data-variant="ghost"
              data-size="sm"
              aria-expanded={showPassing}
              data-testid="pr-checks-passing"
              onclick={() => (showPassing = !showPassing)}
            >{showPassing ? "Hide" : "Show"} {checkRows.passing.length} passed</button>
            {#if showPassing}
              {#each checkRows.passing as row (row.key)}{@render checkRow(row)}{/each}
            {/if}
          {/if}
        </div>
      </div>
    {/if}

    {#if open}
      <div class="rounded-lg border border-edge bg-surface/40 p-2 space-y-1.5" data-testid="pr-preflight-panel">
        <div class="flex items-center justify-between gap-2">
          <div class="flex items-center gap-2">
            <span class="text-meta font-medium text-textPrimary">Local Preflight</span>
            {#if preflight}
              <span class="gp-chip" data-tone={preflightTone(preflight.verdict)}>{preflight.verdict}</span>
            {/if}
          </div>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={preflightLoading || refreshing || busy}
            onclick={() => void readMergeState()}
          >{preflightLoading || refreshing ? "Checking…" : "Re-run"}</button>
        </div>
        {#if preflightError}
          <div role="alert" class="text-danger text-meta">{preflightError}</div>
        {:else if preflight}
          <div class="flex flex-wrap gap-x-3 gap-y-1 text-meta font-mono text-textMuted">
            <span>tree: {preflight.working_tree_clean ? "clean" : `${preflight.dirty_files_count} dirty`}</span>
            <span>local CI note: {preflight.ci_note.status}</span>
            <span>merge-tree: {preflight.mergeability.state}</span>
          </div>
          {#if preflight.mergeability.conflict_paths.length > 0}
            <div class="text-danger text-meta font-mono">
              Conflicts ({preflight.mergeability.conflict_paths_total}): {preflight.mergeability.conflict_paths.slice(0, 5).join(", ")}
            </div>
          {/if}
          {#each preflight.blockers as blocker, bIdx (bIdx)}
            <div class="text-danger text-meta">• {blocker}</div>
          {/each}
          {#if preflight.merge_gate_passes && !mergeBlocked && preflight.blockers.length > 0}
            <div class="text-textMuted text-meta" data-testid="pr-preflight-advisory">
              This repository's gate policy makes these findings advisory, so Waylode does not hold the merge back.
            </div>
          {/if}
          {#if unknownMergeabilityReason}
            <div class="text-warn text-meta" data-testid="pr-preflight-unknown-block">
              {unknownMergeabilityReason}
            </div>
          {/if}
          {#each preflight.warnings as warning, wIdx (wIdx)}
            <div class="text-warn text-meta">• {warning}</div>
          {/each}
        {:else if preflightLoading}
          <div class="text-meta text-textMuted">Running local preflight…</div>
        {/if}
        {#if branchProtectionChecklist && branchProtectionChecklist.items.length > 0}
          <div class="space-y-1 pt-1" data-testid="pr-branch-protection-checklist">
            <div class="text-micro font-medium text-textPrimary">Branch protection checklist</div>
            <div class="grid gap-1 sm:grid-cols-2">
              {#each branchProtectionChecklist.items as item (item.id)}
                <div
                  class="flex items-center justify-between gap-2 rounded border border-edge bg-background/60 px-2 py-1 text-micro"
                  data-testid="pr-bp-item-{item.id}"
                >
                  <span class="text-textMuted">{item.label}</span>
                  <span class="gp-chip" data-size="inline" data-tone={item.tone}>{item.detail}</span>
                </div>
              {/each}
            </div>
            {#if branchProtectionChecklist.fallbackNotice}
              <div class="gp-notice text-micro" data-tone="warn" role="status" data-testid="pr-branch-protection-fallback">
                <span>{branchProtectionChecklist.fallbackNotice}</span>
              </div>
            {/if}
          </div>
        {/if}
      </div>

      {#if isGitHub}
      <div class="rounded-lg border border-edge bg-surface/40 p-2 space-y-1.5" data-testid="pr-order-panel">
        <div class="flex items-center justify-between gap-2">
          <div class="flex items-center gap-2">
            <span class="text-meta font-medium text-textPrimary">Cross-PR Merge Order</span>
            {#if currentOrderEntry && effectivePrOrder}
              <span class="gp-chip" data-tone={currentOrderEntry.conflicts_with.length > 0 || currentOrderEntry.in_cycle ? "warn" : "neutral"}>
                #{currentOrderEntry.rank} of {effectivePrOrder.order.length}
              </span>
              {#if effectivePrOrder.from_cache}
                <span class="gp-chip" data-tone="neutral">cached</span>
              {/if}
            {/if}
          </div>
          <button
            type="button"
            class="gp-btn"
            data-size="sm"
            disabled={effectivePrOrderLoading}
            onclick={() => void (onRefreshPrOrder ? onRefreshPrOrder() : loadPrOrder())}
          >{effectivePrOrderLoading ? "Analyzing…" : "Refresh"}</button>
        </div>
        {#if effectivePrOrderError}
          <div role="alert" class="text-danger text-meta">{effectivePrOrderError}</div>
        {:else if effectivePrOrder && !effectivePrOrder.available}
          <div class="text-warn text-meta">{effectivePrOrder.error || "Cross-PR ordering unavailable."}</div>
        {:else if effectivePrOrder}
          {#if currentOrderEntry}
            <div class="flex flex-wrap gap-x-3 gap-y-1 text-meta font-mono text-textMuted">
              {#if currentOrderEntry.depends_on.length > 0}
                <span class="text-warn">land first: {#each currentOrderEntry.depends_on as n, i (n)}{i > 0 ? ", " : ""}{@render prReference(n)}{/each}</span>
              {:else}
                <span>no upstream PR dependencies</span>
              {/if}
              {#if currentOrderEntry.in_cycle}
                <span class="text-danger">in dependency cycle</span>
              {/if}
              <span>code map: {effectivePrOrder.devmap_available ? "active" : "unavailable"}</span>
            </div>
          {/if}
          {#each currentConflicts as pair, cIdx (cIdx)}
            {@const peer = pair.pr_a === number ? pair.pr_b : pair.pr_a}
            <div class="text-danger text-meta font-mono">
              Conflicts with {@render prReference(peer)} ({pair.paths_total} file{pair.paths_total === 1 ? "" : "s"}): {pair.paths.slice(0, 5).join(", ")}
            </div>
          {/each}
          {#if effectivePrOrder.truncated}
            <div class="text-warn text-meta">Analysis truncated ({effectivePrOrder.pairs_checked}/{effectivePrOrder.pairs_total} pairs checked).</div>
          {/if}
        {:else if effectivePrOrderLoading}
          <div class="text-meta text-textMuted">Analyzing open pull requests…</div>
        {:else}
          <div class="text-meta text-textMuted">Not analyzed: the open pull requests haven't been listed. Refresh to analyze them now.</div>
        {/if}
      </div>
      {/if}
    {/if}

    {#if isGitHub}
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
    {/if}

    <div class="rounded-lg border border-edge bg-surface/60 p-2.5 space-y-2" data-testid="pr-local-triage">
      <div class="flex flex-wrap items-center justify-between gap-2">
        <div class="flex items-center gap-2">
          <span class="gp-label">Local triage</span>
          {#if triage}
            <span class="gp-chip" data-tone={triageTone(triage.deterministic_risk)} data-testid="pr-triage-risk">
              {triage.deterministic_risk} risk
            </span>
            {#if triage.advisor.advisory_label}
              <span class="gp-chip" data-tone="accent" data-testid="pr-triage-advisory">
                Lappi: {triage.advisor.advisory_label}
              </span>
            {/if}
            {#if triage.advisor.stack_conflict_label && triage.advisor.stack_conflict_label !== "none"}
              <span class="gp-chip" data-tone="warn" data-testid="pr-triage-stack-advisory">
                Stack: {triage.advisor.stack_conflict_label}
              </span>
            {/if}
            {#if triage.advisor.reviewer_route_label}
              <span class="gp-chip" data-tone="neutral" data-testid="pr-triage-reviewer-route">
                Route: {triage.advisor.reviewer_route_label}
              </span>
            {/if}
          {/if}
        </div>
        <button
          type="button"
          class="gp-btn"
          data-size="sm"
          disabled={triageLoading}
          data-testid="pr-triage-refresh"
          onclick={() => void refreshTriage()}
        >
          {triageLoading ? "Checking…" : triage ? "Refresh triage" : "Run local triage"}
        </button>
      </div>
      {#if triageError}
        <div class="gp-notice" data-tone="danger" role="alert">{triageError}</div>
      {:else if triage}
        <div class="flex flex-wrap gap-x-3 gap-y-1 text-micro text-textMuted font-mono">
          <span>
            Diff: {triage.diff.file_count} file{triage.diff.file_count === 1 ? "" : "s"}
            (+{triage.diff.additions} −{triage.diff.deletions})
          </span>
          <span>
            Worktree collisions: {triage.collisions.overlapping_pr_files}
            {#if !triage.collisions.scan_ok}(partial scan){/if}
          </span>
          {#if triage.stack_conflicts}
            <span>
              Stack overlap: {triage.stack_conflicts.conflicting_prs} PR{triage.stack_conflicts.conflicting_prs === 1 ? "" : "s"}
              {#if triage.stack_conflicts.overlapping_files > 0}
                ({triage.stack_conflicts.overlapping_files} file{triage.stack_conflicts.overlapping_files === 1 ? "" : "s"})
              {/if}
            </span>
          {/if}
          <span>
            {#if triage.impact.available}
              Impact: {triage.impact.total_impacted_files} file{triage.impact.total_impacted_files === 1 ? "" : "s"} ({triage.impact.total_impacted_edges} edges)
            {:else}
              Impact: unavailable locally
            {/if}
          </span>
          <span>
            Advisor: {triage.advisor.enabled
              ? (triage.advisor.advisory_label ?? (triage.advisor.reason ? triage.advisor.reason.replaceAll("_", " ") : triage.advisor.status.replaceAll("_", " ")))
              : "off"}
          </span>
        </div>
        {#if triage.collisions.items.length > 0}
          <div class="text-micro text-warn font-mono">
            Contended paths: {triage.collisions.items.slice(0, 5).map((item) => item.path).join(", ")}
          </div>
        {/if}
        {#if triage.reasons.length > 0}
          <ul class="text-micro text-textMuted space-y-0.5">
            {#each triage.reasons as reason}
              <li>{reason}</li>
            {/each}
          </ul>
        {/if}
      {:else}
        <p class="text-micro text-textMuted">
          Computes local diff scope, sibling worktree collisions, and code map impact on this machine. Nothing is uploaded.
        </p>
      {/if}
    </div>

    {#if open}
      <div class="space-y-1.5">
        {#if prComments.length > 0}
          <div class="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-accent/35 bg-accent/10 px-2.5 py-1.5 text-micro" data-testid="pr-overview-inline-notice">
            <span class="text-textPrimary">
              <span class="font-medium">{prComments.length} pending inline comment{prComments.length === 1 ? "" : "s"}</span>
              <span class="font-mono text-textMuted"> on {shortHash(detail.head_oid)}</span>
            </span>
            <label class="flex items-center gap-1.5 text-meta text-textPrimary">
              <Checkbox
                ariaLabel="Include pending inline comments in review"
                checked={includeInlineComments}
                disabled={busy || locked}
                onchange={(next) => (includeInlineComments = next)}
              />
              Include in review
            </label>
          </div>
        {/if}
        <textarea
          class="gp-field-multi w-full min-h-16 font-sans"
          placeholder={hasAttachedInline
            ? "Review summary (optional when inline comments are attached)"
            : "Review comment (required to comment or request changes)"}
          aria-label="Review comment for #{number}"
          bind:value={reviewBody}
          disabled={busy || locked}
        ></textarea>
        <div class="flex flex-wrap gap-1.5">
          {#if effectiveCapabilities.approve}
          <button type="button" class="gp-btn" data-size="sm" data-testid="pr-approve-btn" disabled={busy || locked} onclick={() => review("approve")}>Approve…</button>
          {/if}
          <button type="button" class="gp-btn" data-size="sm" data-testid="pr-comment-btn" disabled={busy || locked || (!reviewBody.trim() && !hasAttachedInline)} onclick={() => review("comment")}>Comment…</button>
          {#if isGitHub}
          <button type="button" class="gp-btn" data-size="sm" data-testid="pr-request-changes-btn" disabled={busy || locked || (!reviewBody.trim() && !hasAttachedInline)} onclick={() => review("request_changes")}>Request changes…</button>
          {/if}
        </div>
      </div>
      {#if effectiveCapabilities.merge}
      <div class="flex flex-wrap items-center gap-2 pt-3">
        <label class="flex items-center gap-1.5 text-meta text-textMuted">
          Merge as
          <select class="gp-select" bind:value={mergeMethod} disabled={busy || locked} aria-label="Merge method for #{number}">
            <option value="squash">squash</option>
            <option value="merge">merge commit</option>
            {#if isGitHub}
            <option value="rebase">rebase</option>
            {/if}
          </select>
        </label>
        <label class="flex items-center gap-1.5 text-meta text-textMuted">
          <Checkbox ariaLabel="Delete branch" checked={deleteBranch} disabled={busy || locked} onchange={(next) => (deleteBranch = next)} />
          delete branch
        </label>
        {#if overrideOffered}
          <label class="flex items-center gap-1.5 text-meta text-warn">
            <Checkbox ariaLabel="Override preflight" checked={overridePreflight} disabled={busy || locked} onchange={(next) => (overridePreflight = next)} />
            override preflight
          </label>
          {#if overridePreflight}
            <input
              class="gp-field w-56 text-meta!"
              data-size="sm"
              placeholder="Override reason (optional)"
              aria-label="Preflight override reason"
              bind:value={overrideReason}
              disabled={busy || locked}
            />
          {/if}
        {/if}
        <button
          type="button"
          class="gp-btn"
          data-variant="danger"
          data-size="sm"
          data-testid="pr-merge-btn"
          disabled={mergeDisabled}
          title={detail.is_draft
            ? "A draft cannot be merged"
            : mergeBlocked && !overridePreflight
              ? (unknownMergeabilityReason ?? "Merge is blocked by preflight or branch protection; resolve blockers or check Override preflight")
              : `Merge, pinned to ${shortHash(detail.head_oid)}`}
          onclick={() => void merge("now")}
        >Merge…</button>
      </div>
      {/if}
      {#if isGitHub && editing}
        <PullRequestEditForm
          {detail}
          draftKey={editDraftKey}
          disabled={busy || locked}
          onSave={(action) => void run(action, `Saved the changes to #${number}.`)}
          onCancel={() => (editing = false)}
        />
      {/if}
      {#if isGitHub || effectiveCapabilities.update_branch}
      <div class="flex flex-wrap gap-1.5" data-testid="pr-lifecycle">
        {#if isGitHub && !editing}
          <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked} onclick={() => (editing = true)}>Edit</button>
        {/if}
        {#if isGitHub}
          {#if detail.is_draft}
            <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked} onclick={() => void run({ kind: "ready", number }, `Marked #${number} ready for review.`)}>Mark ready for review…</button>
          {:else}
            <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked} onclick={() => void run({ kind: "ready", number, undo: true }, `Converted #${number} to a draft.`)}>Convert to draft…</button>
          {/if}
        {/if}
        {#if effectiveCapabilities.update_branch}
          <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked} title="Merge {detail.base_ref} into {prHeadLabel(detail)} on {forgeKindLabel(forgeKind)}" onclick={() => void run({ kind: "update_branch", number }, `Updated the branch of #${number}.`)}>Update branch…</button>
          <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked} title="Rebase {prHeadLabel(detail)} onto {detail.base_ref} on {forgeKindLabel(forgeKind)}" onclick={() => void run({ kind: "update_branch", number, rebase: true }, `Rebased the branch of #${number}.`)}>Rebase branch…</button>
        {/if}
        {#if isGitHub}
          {#if detail.auto_merge_enabled}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-testid="pr-auto-merge-btn"
              disabled={busy || locked}
              onclick={() => void run({ kind: "disable_auto_merge", number }, `Disabled auto-merge on #${number}.`)}
            >Disable auto-merge…</button>
          {:else if preflight?.auto_merge_allowed}
            <button
              type="button"
              class="gp-btn"
              data-size="sm"
              data-testid="pr-auto-merge-btn"
              disabled={autoMergeDisabled}
              title={detail.is_draft
                ? "Mark ready for review before enabling auto-merge"
                : autoMergeDisabled
                  ? "Auto-merge is blocked by a conflict, failing check, requested changes, or stale head; resolve blockers or check Override preflight"
                  : "GitHub merges it once the base branch's requirements are met"}
              onclick={() => void merge("auto")}
            >Enable auto-merge…</button>
          {/if}
          <button type="button" class="gp-btn" data-variant="danger" data-size="sm" disabled={busy || locked} onclick={() => void run({ kind: "close", number }, `Closed #${number}.`)}>Close…</button>
        {/if}
      </div>
      {/if}
      {#if isGitHub && preflight && !preflight.auto_merge_allowed && !detail.auto_merge_enabled}
        <div class="text-meta text-textMuted" data-testid="pr-auto-merge-off">
          Auto-merge is off for this repository. Its <code>.gitpulse/pr-gate-policy.json</code> can allow it.
        </div>
      {/if}
    {:else if isGitHub && detail.state === "CLOSED"}
      <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked} onclick={() => void run({ kind: "reopen", number }, `Reopened #${number}.`)}>Reopen…</button>
    {/if}
    </div>
  {/if}
  {#if actionError}<div class="gp-notice" data-tone="danger" role="alert">{actionError}</div>{/if}
</div>
