<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script lang="ts">
  import { preflightForMerge, type MergePreflight } from "./mergePreflight";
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
  import { createAsyncGuard, type AsyncGuard } from "../../async/guard";
  import { verdictLabel } from "../../stores/harnessStore";
  import {
    checkoutPullRequestInPlace,
    confirmAndRunPrAction,
    describePrWorktree,
    mapReviewCommentsToGitHub,
    openPullRequestWorktree,
    withVerdict,
  } from "../../github/prActions";
  import type {
    CheckRunAnnotationsReport,
    CheckRunLogsReport,
    PrMergeMethod,
    PrOrderReport,
    PrPreflightReport,
    PrReviewVerdict,
    PullRequestDetail,
    PullRequestDiff,
  } from "../../github/types";
  import { formatDate, shortHash } from "../../format";
  import UnifiedPatchView from "../UnifiedPatchView.svelte";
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
  import { pullRequestDiscussionPrompt } from "../../github/prAgentPrompt";
  import {
    arrangeChecks,
    checksSummary,
    newCommitsArrived,
    patchHeadState,
    preflightBlocks,
    type CheckRow,
  } from "../../github/prDetailView";
  import { authorName, ciFact, mergeFact, reviewFact, stateFact, type PrFact } from "../../github/prPresentation";
  import type { PullRequestTab } from "../../github/pullRequestFocus";
  import { handlePullRequestLink } from "../../github/pullRequestLink";
  import { parseTimestamp } from "../../github/prVelocity";
  import { openWebAddress, webAddress } from "../../github/webAddress";
  import { formatAge, formatSnapshotTime } from "../../storage/format";
  import { sendToAgentFromPage } from "../../terminal/sendFromPage";
  import { toastStore } from "../../stores/toastStore";
  import PullRequestBody from "./PullRequestBody.svelte";
  import PullRequestConversationView from "./PullRequestConversation.svelte";
  import { onDestroy, tick, untrack } from "svelte";
  import { crossfade } from "svelte/transition";
  import { isMacOS } from "../../platform";
  import { liquidSelection } from "../../ui/transitions";
  import {
    composerDraftStore,
    prReviewDraftKey,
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
    onChanged,
    onCheckedOut,
    onWorktreeOpened,
    onBusyChange,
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
    /**
     * The listing row's version (its `updated_at` and CI status). When the
     * parent's background refresh sees it move, the detail reloads in place
     * (checks, reviews, preflight) without resetting what the reader has open.
     */
    revision?: string;
  } = $props();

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
  let inflight: AsyncGuard | null = null;

  // Per-check annotations & cached Actions job logs (loaded on demand when a failing check is expanded)
  let expandedCheckKey = $state<string | null>(null);
  let annotationsByCheck = $state<Record<string, CheckRunAnnotationsReport>>({});
  let annotationsLoading = $state<Record<string, boolean>>({});
  let logsByCheck = $state<Record<string, CheckRunLogsReport>>({});
  let logsLoading = $state<Record<string, boolean>>({});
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

  async function loadLogs({ check, key }: CheckRow) {
    const scope = diagnosticsScope;
    const checkRunId = check.check_run_id;
    if (!checkRunId || logsLoading[key]) return;
    const headOid = detail?.head_oid ?? "";
    logsLoading[key] = true;
    let report: CheckRunLogsReport;
    try {
      report = await invoke<CheckRunLogsReport>("cmd_github_pr_check_logs", { repoPath, checkRunId, headOid });
    } catch (error) {
      report = {
        available: false,
        check_run_id: checkRunId,
        head_oid: headOid,
        cached: false,
        failed_steps: [],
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
        readAt = Date.now();
        listHeadAtRead = listHead;
        if (next.state === "OPEN") {
          void loadPreflight();
          if (sharedPrOrder === undefined) {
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

  /** The reader's Refresh: the detail, and the conversation once that has been opened. */
  async function refresh() {
    conversationRevision += 1;
    await load();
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
    expandedCheckKey = null;
    annotationsByCheck = {};
    logsByCheck = {};
    annotationsLoading = {};
    logsLoading = {};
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
  /** Overriding is offered when preflight said no, and when it could not say anything. */
  const overrideOffered = $derived(preflightBlocked || (preflight === null && !preflightLoading));

  let gone = false;
  onDestroy(() => (gone = true));

  /** Says why an action failed: here, or in a toast once this pull request is no longer on screen. */
  function failed(from: string, message: string) {
    if (gone || from !== detailKey) toastStore.error(message);
    else actionError = message;
  }

  async function run(action: Parameters<typeof confirmAndRunPrAction>[1], done: string) {
    if (busy) return;
    const end = begin();
    const from = detailKey;
    const draftKey = reviewDraftKey;
    const submittedInline = action.kind === "review" && (action.comments?.length ?? 0) > 0;
    const scopeAtSubmit = reviewScopeKey;
    try {
      const result = await confirmAndRunPrAction(repoPath, action, slug, { pr: detail });
      if (!result) return;
      if (action.kind === "review") {
        composerDraftStore.delete(draftKey);
        if (submittedInline) {
          reviewCommentsStore.clearScope(scopeAtSubmit);
          showFilesReviewForm = false;
        }
      }
      if (draftKey === reviewDraftKey) reviewBody = "";
      onChanged(`${result.output || done}${result.policy ? ` — ${verdictLabel(result.policy)}` : ""}`);
      // The list reload may drop this pull request and unmount the row; the
      // effect's teardown then cancels this read, so it is not wasted work.
      await refresh();
    } catch (error) {
      const baseError = action.kind === "merge"
        ? failure("merge", `#${number}`, error)
        : failure("submit", "the review", error);
      if (submittedInline) {
        failed(from, `${baseError} Local inline comments were kept. If the pull request has changed, refresh its diff and try again.`);
      } else {
        failed(from, baseError);
      }
    } finally {
      end();
    }
  }

  async function checkoutInPlace() {
    if (busy || locked) return;
    const end = begin();
    const from = detailKey;
    try {
      const result = await checkoutPullRequestInPlace(repoPath, number);
      onCheckedOut(withVerdict(result.output || `Checked out pull request #${number} in place.`, result.policy));
    } catch (error) {
      failed(from, failure("check out", `#${number}`, error));
    } finally {
      end();
    }
  }

  async function openInWorktree() {
    if (busy || locked) return;
    const end = begin();
    const from = detailKey;
    try {
      const result = await openPullRequestWorktree(repoPath, number);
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
    void run(
      {
        kind: "review",
        number,
        verdict,
        body: reviewBody,
        ...(attachInline && detail ? { commit_id: detail.head_oid, comments } : {}),
      },
      "Review submitted.",
    );
  }

  async function merge() {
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
    const isBlocked = latestPreflight !== null && preflightBlocks(latestPreflight, target.headOid);
    if (isBlocked && !overridePreflight) {
      if (hasStaleHead) {
        actionError = `Preflight blocked merge: remote head (${shortHash(latestPreflight?.head_oid ?? "")}) differs from reviewed head (${shortHash(target.headOid)}). Refresh the pull request or check "Override preflight".`;
      } else if (latestPreflight?.blockers.length) {
        actionError = `Preflight blocked merge: ${latestPreflight.blockers.join("; ")}. Resolve blockers or check "Override preflight".`;
      } else {
        actionError = `Preflight blocked merge: policy gate refused this pull request. Resolve blockers or check "Override preflight".`;
      }
      return;
    }
    const trimmedReason = overrideReason.trim();
    void run(
      {
        kind: "merge",
        number: target.number,
        method: mergeMethod,
        delete_branch: deleteBranch,
        head_oid: target.headOid,
        override_preflight: overridePreflight,
        ...(overridePreflight && trimmedReason ? { override_reason: trimmedReason } : {}),
      },
      `Merged #${target.number}.`,
    );
  }
  const TABS: readonly PullRequestTab[] = ["overview", "conversation", "files"];
  /** Unique per instance: a pinned detail can stand beside the same number's row. */
  const uid = $props.id();
  const tabGroup = $derived(`pr-${number}-${uid}`);
  let activeTab = $state<PullRequestTab>("overview");
  let tablist = $state<HTMLElement | null>(null);
  /** The conversation is read when its tab is first opened, and then kept. */
  let conversationOpened = $state(false);
  let conversationRevision = $state(0);
  let unresolved = $state<PrFact | null>(null);
  let diff = $state<PullRequestDiff | null>(null);
  let diffLoading = $state(false);
  let diffError = $state<string | null>(null);
  let diffGuard: AsyncGuard | null = null;
  /** The number and head on screen when `diff` was asked for. */
  let loadedDiffKey = $state("");
  let sendingComments = $state(false);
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
      const paths = diff?.patch && patchCurrent && patchHead !== "other" ? extractPatchPaths(diff.patch) : null;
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
    !diff || !detail ? "same" : patchCurrent ? patchHeadState(diff.head_oid, detail.head_oid) : "other",
  );

  async function discussInMavi() {
    if (!detail) return;
    const { composeMaviThread } = await import("../../mavi/navigate");
    composeMaviThread(pullRequestDiscussionPrompt(detail, slug));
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
        loadedDiffKey = key;
        if ((!triage || triage.diff.source === "empty" || triage.diff.source === "pr_paths") && next.patch) {
          void refreshTriage();
        }
        // A push landed since the detail was read. Read the detail again; the
        // files are then read again too, because their own head was read after
        // them and could be newer than they are.
        if (patchHeadState(next.head_oid, detail?.head_oid ?? "") === "other") void load();
      }
    } catch (error) {
      if (guard.isLive()) diffError = failure("load", `#${number} files`, error);
    } finally {
      if (guard.isLive()) diffLoading = false;
    }
  }

  function selectTab(tab: PullRequestTab) {
    activeTab = tab;
    if (tab === "conversation") conversationOpened = true;
  }

  function onTabKeydown(event: KeyboardEvent) {
    const move = handleTablistKeydown(event.key, TABS.indexOf(activeTab), TABS.length);
    if (!move) return;
    event.preventDefault();
    selectTab(TABS[move.index]);
    void tick().then(() => focusTabAt(tablist, move.index));
  }

  $effect(() => {
    void detailKey;
    diffGuard?.cancel();
    triageGuard?.cancel();
    conversationOpened = false;
    unresolved = null;
    untrack(() => selectTab(initialTab ?? "overview"));
    showFilesReviewForm = false;
    includeInlineComments = true;
    diff = null;
    diffLoading = false;
    diffError = null;
    loadedDiffKey = "";
    triage = null;
    triageLoading = false;
    triageError = null;
    return () => {
      diffGuard?.cancel();
      triageGuard?.cancel();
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
      <span>Conversation{unresolved && unresolved.tone !== "ok" ? ` (${unresolved.label.toLowerCase()})` : ""}</span>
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
  <div class="rounded border border-edge bg-background/60 px-2 py-1 space-y-1" data-testid="pr-check-row">
    <div class="flex flex-wrap items-center gap-2">
      <span class="gp-chip" data-tone={checkTone(check.bucket)}>
        {check.conclusion || check.status}
      </span>
      <span class="font-mono text-textPrimary truncate flex-1 min-w-0">
        {#if check.workflow_name}<span class="text-textMuted">{check.workflow_name} / </span>{/if}{check.name}
      </span>
      {#if check.bucket === "fail"}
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
      <div class="pt-1.5 space-y-2 text-micro" data-testid="pr-check-annotations">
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
                <span class="gp-chip" data-tone={ann.annotation_level === "failure" ? "danger" : "warn"}>{ann.annotation_level || "notice"}</span>
                <span class="text-textMuted">{ann.path}{ann.start_line ? `:${ann.start_line}` : ""}</span>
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
          <div class="pt-1.5 space-y-1.5" data-testid="pr-check-logs">
            <div class="flex items-center justify-between gap-2 text-meta font-medium text-textPrimary">
              <span>Job logs</span>
              {#if logReport?.cached}
                <span class="gp-chip" data-tone="neutral">cached</span>
              {/if}
            </div>
            {#if logsLoading[row.key]}
              <div class="text-textMuted">Loading Actions job logs…</div>
            {:else if logReport && !logReport.available}
              <div class="flex flex-wrap items-center gap-2 text-warn">
                <span class="min-w-0">{logReport.error || "Job logs unavailable."}</span>
                <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={() => void loadLogs(row)}>Try again</button>
              </div>
            {:else if logReport}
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
                <pre class="max-h-56 overflow-auto rounded bg-background/90 border border-edge p-2 font-mono text-micro whitespace-pre-wrap text-textPrimary/90" data-testid="pr-check-log-tail">{logReport.log_tail}</pre>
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
        <span class="ml-auto flex flex-wrap items-center gap-1.5">
          <button type="button" class="gp-btn" data-size="sm" onclick={() => void discussInMavi()}>Discuss in Mavi</button>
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
            >Open on GitHub</button>
          {/if}
        </span>
      </div>
      <div class="flex flex-wrap gap-x-3 gap-y-1 text-meta text-textMuted font-mono">
        <span>by {authorName(detail.author) || "unknown"}</span>
        <span class="[overflow-wrap:anywhere]">{detail.head_ref} → {detail.base_ref} @ {shortHash(detail.head_oid)}</span>
        <span><span class="text-ok">+{detail.additions}</span> <span class="text-danger">−{detail.deletions}</span> in {detail.changed_files} file{detail.changed_files === 1 ? "" : "s"}</span>
        {#if openedAt !== null}<span title={formatDate(openedAt / 1000)}>opened {formatAge(openedAt, readAt)}</span>{/if}
        {#if updatedAt !== null}<span title={formatDate(updatedAt / 1000)}>updated {formatAge(updatedAt, readAt)}</span>{/if}
        <span>as of {formatSnapshotTime(readAt)}</span>
      </div>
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
      {#each TABS as id (id)}{@render tab(id)}{/each}
    </div>
    <div role="tabpanel" id={panelId(tabGroup, "conversation")} aria-labelledby="{tabGroup}-tab-conversation" hidden={activeTab !== "conversation"}>
      {#if conversationOpened}
        <PullRequestConversationView
          {repoPath}
          {number}
          {slug}
          pr={detail}
          revision={conversationRevision}
          onUnresolved={(fact) => (unresolved = fact)}
        />
      {/if}
    </div>
    <div class="space-y-3" role="tabpanel" id={panelId(tabGroup, "files")} aria-labelledby="{tabGroup}-tab-files" hidden={activeTab !== "files"}>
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
                Send to Mavi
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
        {#if patchHead === "other" && patchCurrent}
          <div class="gp-notice" data-tone="warn" data-testid="pr-patch-head">
            <span class="min-w-0 flex-1">
              These files are at {shortHash(diff.head_oid)} and the pull request was read at {shortHash(detail.head_oid)}. Inline comments wait until both are of one commit.
            </span>
            <button type="button" class="gp-btn shrink-0" data-size="sm" disabled={refreshing || busy} onclick={() => void refresh()}>Refresh</button>
          </div>
        {:else if patchHead === "unknown"}
          <div class="gp-notice" data-tone="unknown" data-testid="pr-patch-head">
            <span class="min-w-0 flex-1">Couldn't tell which commit these files were read at, so an inline comment could land on the wrong line if there was a push just now.</span>
            <button type="button" class="gp-btn shrink-0" data-size="sm" disabled={diffLoading} onclick={() => void loadDiff(true)}>Read files again</button>
          </div>
        {/if}
        <UnifiedPatchView
          patch={diff.patch}
          truncated={diff.truncated}
          totalBytes={diff.total_bytes}
          emptyMessage="No textual file changes in this pull request."
          draftScopeKey={reviewScopeKey}
          comments={prComments}
          onAddComment={patchHead === "other" || diffLoading ? undefined : addPrComment}
          onRemoveComment={removePrComment}
        />
      {/if}
    {/if}
    </div>
    <div class="space-y-3" role="tabpanel" id={panelId(tabGroup, "overview")} aria-labelledby="{tabGroup}-tab-overview" hidden={activeTab !== "overview"}>
    {#if detail.body.trim() || detail.body_truncated}
      {#key detailKey}
        <PullRequestBody source={detail.body} truncated={detail.body_truncated} {repoPath} what="description" />
      {/key}
    {:else}
      <div class="text-textMuted italic">No description.</div>
    {/if}

    {#if checks.length > 0}
      <div class="rounded-lg border border-edge bg-surface/40 p-2 space-y-1.5" data-testid="pr-checks-panel">
        <div class="flex items-center justify-between gap-2 text-meta font-medium text-textPrimary">
          <span>Checks ({checks.length})</span>
          <span class="font-normal text-textMuted">{checksSummary(checks)}</span>
        </div>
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
            disabled={preflightLoading || busy}
            onclick={() => void loadPreflight()}
          >{preflightLoading ? "Checking…" : "Re-run"}</button>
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
          {#each preflight.warnings as warning, wIdx (wIdx)}
            <div class="text-warn text-meta">• {warning}</div>
          {/each}
        {:else if preflightLoading}
          <div class="text-meta text-textMuted">Running local preflight…</div>
        {/if}
      </div>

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
          <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked} onclick={() => review("approve")}>Approve…</button>
          <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked || (!reviewBody.trim() && !hasAttachedInline)} onclick={() => review("comment")}>Comment…</button>
          <button type="button" class="gp-btn" data-size="sm" disabled={busy || locked || (!reviewBody.trim() && !hasAttachedInline)} onclick={() => review("request_changes")}>Request changes…</button>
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
          disabled={busy || locked || detail.is_draft}
          title={detail.is_draft ? "A draft cannot be merged" : `Merge, pinned to ${shortHash(detail.head_oid)}`}
          onclick={() => void merge()}
        >Merge…</button>
      </div>
    {/if}
    </div>
  {/if}
  {#if actionError}<div class="gp-notice" data-tone="danger" role="alert">{actionError}</div>{/if}
</div>
