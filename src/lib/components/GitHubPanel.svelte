<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script module lang="ts">
  import { createRepoPanelCache } from "../panels/repoPanelCache";
  import {
    formatAge,
    hoursToFirstReview,
    openHours,
    summarizeVelocity,
  } from "../github/prVelocity";
  import type { WorkflowsReport, GitHubContext, GitHubWriteTarget } from "../github/types";
  import { forgetPullRequests, pullRequestReads, sameCheckoutFamily } from "../github/pullRequestReads";

  // Survive the per-tab remount so revisiting the GitHub view renders the
  // last-known context and workflow listing instantly; the fetches then
  // refresh them in place.
  const ctxCache = createRepoPanelCache<GitHubContext>();
  const workflowsCache = createRepoPanelCache<WorkflowsReport>();
</script>

<script lang="ts">
  import { keyedList } from "../ui/eachKeys";
  import { SvelteSet } from "svelte/reactivity";
  import { onMount, tick, untrack } from "svelte";
  import { registerViewScope } from "../keyboard/viewDispatcher";
  import { get } from "svelte/store";
  import { currentRepoPath, repoStore } from "../stores/repoStore";
  import { isCaseInsensitiveFs } from "../repos/paths";
  import { graphStore } from "../stores/graphStore";
  import { interfaceStore } from "../stores/interfaceStore";
  import { filterStore } from "../stores/filterStore";
  import { invoke } from "../ipc/invoke";
  import { invalidateGitHubContext, readGitHubContext } from "../ipc/githubContext";
  import FolderGit2 from "@lucide/svelte/icons/folder-git-2";
  import GitPullRequest from "@lucide/svelte/icons/git-pull-request";
  import ExternalLink from "@lucide/svelte/icons/external-link";
  import Play from "@lucide/svelte/icons/play";
  import GitBranch from "@lucide/svelte/icons/git-branch";
  import Tag from "@lucide/svelte/icons/tag";
  import Workflow from "@lucide/svelte/icons/workflow";
  import RotateCcw from "@lucide/svelte/icons/rotate-ccw";
  import Square from "@lucide/svelte/icons/square";
  import Terminal from "@lucide/svelte/icons/terminal";
  import LoaderCircle from "@lucide/svelte/icons/loader-circle";
  import CircleDot from "@lucide/svelte/icons/circle-dot";
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import Plus from "@lucide/svelte/icons/plus";
  import Search from "@lucide/svelte/icons/search";
  import X from "@lucide/svelte/icons/x";
  import ChevronDown from "@lucide/svelte/icons/chevron-down";
  import Layers from "@lucide/svelte/icons/layers";
  import { buildPrStackIndex, groupPullRequestsByStack } from "../github/prStackChain";
  import { openExternal as openExternalUrl } from "../desktop/openExternal";
  import PullRequestDetail from "./github/PullRequestDetail.svelte";
  import PullRequestCreate from "./github/PullRequestCreate.svelte";
  import GitHubRemotePicker from "./github/GitHubRemotePicker.svelte";
  import PrOrchestrationPanel from "./github/PrOrchestrationPanel.svelte";
  import FreshnessBadge from "./FreshnessBadge.svelte";
  import FirebasePanel from "./FirebasePanel.svelte";
  import OutgoingCommitReview from "./OutgoingCommitReview.svelte";
  import PageBody from "./PageBody.svelte";
  import IssueTaskActions from "./IssueTaskActions.svelte";
  import ReleasePublish from "./ReleasePublish.svelte";
  import RunFailureDetail from "./github/RunFailureDetail.svelte";
  import { freshnessStore } from "../provenance/store";
  import { FORK_CHIP_TITLE, isForkPr, prHeadFreshness, prHeadLabel, prRevisions } from "../provenance/pullRequests";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { harnessStore, verdictLabel, type Guarded } from "../stores/harnessStore";
  import type {
    CrossRepoInboxScope,
    CrossRepoPrInbox,
    CrossRepoPrItem,
    WorkflowInfo,
    WorkflowRunInfo,
    CiLocalReport,
    PrOrderEntry,
    PrOrderReport,
    PrState,
    PullRequestInfo,
    PullRequestPage,
    PullRequestSearch,
  } from "../github/types";
  import { mergeContext } from "../github/contextMerge";
  import { createMergeOrderLoader, NO_MERGE_ORDER, type MergeOrderState } from "../github/mergeOrderLoader";
  import { authorName, checksFact, reviewFact, stateFact } from "../github/prPresentation";
  import {
    pullRequestFocusRequest,
    requestPullRequestFocus,
    takePullRequestFocus,
    type PullRequestTab,
  } from "../github/pullRequestFocus";
  import {
    closePinnedPullRequest,
    NOTHING_OPEN,
    pullRequestActed,
    revealPullRequest,
    settleWithList,
    togglePullRequestRow,
    type PullRequestPlacement,
  } from "../github/pullRequestPlacement";
  import {
    canCancelRun,
    canRerunRun,
    ciLocalVerdict,
    ciStepClass,
    isWorkflowDispatchable,
    RUN_PREVIEW_COUNT,
    WORKFLOW_PREVIEW_COUNT,
    previewSlice,
    useCompactRows,
    workflowStateLabel,
  } from "../github/runActions";
  import ListPreviewToggle from "./ListPreviewToggle.svelte";
  import { formatReleaseDate } from "../ops/model";
  import { compareHead, pullRequestCreateUrl } from "../github/compareUrl";
  import {
    checkoutPullRequestInPlace,
    describePrWorktree,
    elsewhereNotice,
    openPullRequestWorktree,
    readWriteTarget,
    repositoryRef,
    withVerdict,
  } from "../github/prActions";
  import { checkoutsByRepository } from "../github/localCheckout";
  import {
    filterIssues,
    filterPullRequests,
    filterReleases,
    mergePullRequestPages,
    refreshFirstPage,
    parseDirectPrNumber,
    PR_FACET_LABELS,
    PR_FACETS,
    PR_ME_PRESETS,
    prQueryNeedsGitHub,
    PR_SORT_LABELS,
    PR_SORT_ORDERS,
    PR_STATE_HEADINGS,
    PR_STATE_LABELS,
    PR_STATES,
    prFacetCounts,
    prSearchRequest,
    relativeAge,
    runsOnBranch,
    sortPullRequestsByRisk,
    type PrFacet,
    type PrSortOrder,
  } from "../github/remoteFilter";
  import {
    cachePrTriageBatch,
    prTriageCache,
    prTriageCacheKey,
    runPrTriageBatch,
    triageRiskTone,
    type PrTriageBatchEntry,
  } from "../stores/lappiStore";
  import { formatError } from "../ui/formatError";
  import { describeFailure } from "../ui/copy/describeFailure";
  import { reportPanelError } from "../diagnostics/report";
  import EmptyState from "./EmptyState.svelte";
  import PageHeader from "./PageHeader.svelte";
  import Skeleton from "./Skeleton.svelte";
  import DeliveryTimeline from "./DeliveryTimeline.svelte";
  import { crossfade } from "svelte/transition";
  import { isMacOS } from "../platform";
  import { popoverTakesEscape } from "../ui/popover";
  import { liquidSelection } from "../ui/transitions";
  import { runTimelineRow, runTimelineRows } from "../github/runLifecycle";
  import { anyInFlight } from "../delivery/transitions";
  import { createLivePoll, type LiveState } from "../delivery/livePoll";
  import { createSurfaceActivity } from "../runtime/surfaceActivity";
  import type { GitHubRunsReport } from "../github/types";
  import LazyMount from "./LazyMount.svelte";
  import {
    defaultForgeCapabilities,
    discoverForgeRemote,
    forgeKindLabel,
    forgePrNoun,
    type ForgeCapabilities,
    type ForgeKind,
    type ForgeRepoRef,
  } from "../forge/client";

  let { active = true }: { active?: boolean } = $props();
  // `createAdaptiveTimer` reads `isActive()` inside the effects below, so the
  // surface goes through strictly-equal deriveds: interfaceStore publishes a
  // fresh object per preference write, and a bare `$interfaceStore` read
  // restarts the timers (and fires the immediate tick) on every one.
  const globalSurface = $derived($interfaceStore.globalSurface);
  const panelActive = $derived(active && globalSurface === "repository");
  const surface = createSurfaceActivity(() => panelActive);

  const loadForgeImportModal = () => import("./forge/ForgeImportModal.svelte");
  let forgeModalOpen = $state(false);
  let forgeModalMounted = $state(false);
  let discoveredForge = $state<ForgeRepoRef | null>(null);
  let prevForgeRepoPath: string | null | undefined = undefined;
  $effect(() => {
    if (forgeModalOpen) forgeModalMounted = true;
  });
  $effect(() => {
    const repo = $currentRepoPath;
    if (prevForgeRepoPath !== undefined && prevForgeRepoPath !== repo) {
      forgeModalOpen = false;
    }
    prevForgeRepoPath = repo;
    if (!repo) {
      discoveredForge = null;
      return;
    }
    void discoverForgeRemote(repo).then(
      (ref) => {
        if ($currentRepoPath === repo) discoveredForge = ref;
      },
      () => {},
    );
  });

  const BACKGROUND_REFRESH_MS = 60_000;
  const macos = isMacOS();
  const [sendSelection, receiveSelection] = crossfade(liquidSelection());

  // Replaced whole by each read, never edited in place.
  let ctx = $state.raw<GitHubContext | null>(null);

  const forgeKind = $derived<ForgeKind>(ctx?.forge_kind ?? discoveredForge?.kind ?? "git_hub");
  const capabilities = $derived<ForgeCapabilities>(ctx?.capabilities ?? defaultForgeCapabilities(forgeKind));
  const isGitHub = $derived(forgeKind === "git_hub");
  const prNoun = $derived(forgePrNoun(forgeKind));
  const prNounLower = $derived(prNoun.toLowerCase());
  const prSectionHeading = $derived.by(() => {
    if (forgeKind === "git_lab") {
      return prState === "all" ? "All Merge Requests" : `${PR_STATE_LABELS[prState]} Merge Requests`;
    }
    return PR_STATE_HEADINGS[prState];
  });

  /**
   * Runs from the live poll, superseding the ones the full context carried.
   *
   * Null until the first poll returns, so the panel shows the context's runs
   * immediately rather than an empty list waiting for a `gh` call. One derived
   * `runs` below is the single read every consumer uses — two lists of runs on
   * screen at once is a drift waiting to be noticed by a user rather than by
   * a test.
   */
  let liveRuns = $state<GitHubRunsReport | null>(null);
  let liveState = $state<LiveState>({ kind: "idle", reason: "" });
  /** Runs that went red while the panel was watching. */
  let failureNotice = $state<string | null>(null);
  /** Ticks the in-flight duration bars without refetching anything. */
  let timelineNow = $state(Date.now());

  // Read once per render pass: a fresh Date.now() per row would make two PRs
  // opened in the same second disagree about their age.
  let velocityNow = $state(Date.now());

  /* --- pull request pages, state filter, direct lookup -------------------
     The context carries the first page of open pull requests and is shared
     with the Work view, so it stays one bounded page. What a reader asks for
     past it (more pages, closed, merged) lives only here, in `prOverride`. */
  const PR_PAGE_SIZE = 50;
  let prState = $state<PrState>("open");
  let prOverride = $state<{
    state: PrState;
    items: PullRequestInfo[];
    hasNext: boolean;
    endCursor: string | null;
    totalCount: number | null;
    extraPagesLoaded: boolean;
  } | null>(null);
  let prsPageLoading = $state(false);
  let prsStateLoading = $state(false);
  let prsPageError = $state<string | null>(null);
  let prPageInflight: AsyncGuard | null = null;
  /** Bumped by every explicit reload: no listing row carries a revision for a pinned one. */
  let pinnedRevision = $state(0);

  const activePrs = $derived(
    prOverride && prOverride.state === prState ? prOverride.items : (ctx?.pull_requests ?? []),
  );
  const prsHasNext = $derived(
    prOverride && prOverride.state === prState ? prOverride.hasNext : (ctx?.prs_truncated ?? false),
  );
  const prsCursor = $derived(
    prOverride && prOverride.state === prState
      ? prOverride.endCursor
      : (ctx?.prs_end_cursor ?? null),
  );
  const prsTotalCount = $derived(
    prOverride && prOverride.state === prState
      ? prOverride.totalCount
      : (ctx?.prs_total_count ?? null),
  );
  const prsExtraPagesLoaded = $derived(
    prOverride !== null && prOverride.state === prState && prOverride.extraPagesLoaded,
  );
  /** The filter box: narrows the loaded rows as typed, and is what a search on GitHub sends. */
  let prQuery = $state("");
  /* What GitHub found for a submitted search. It stands in for the listing only
     while the filter box still holds that search and the picker that state, so
     editing either goes back to the loaded pull requests by itself. */
  let prSearchRead = $state<(PullRequestSearch & { query: string; state: PrState }) | null>(null);
  let prSearching = $state(false);
  let prSearchError = $state<string | null>(null);
  let prSearchInflight: AsyncGuard | null = null;
  const prSearch = $derived(
    prSearchRead && prSearchRead.query === prQuery.trim() && prSearchRead.state === prState ? prSearchRead : null,
  );
  /** The pull requests on screen before narrowing: a search's, or the loaded listing. */
  const listedPrs = $derived(prSearch ? prSearch.pull_requests : activePrs);
  /** Every open pull request loaded, whichever state is on screen. */
  const openPrs = $derived(prState === "open" ? listedPrs : (ctx?.pull_requests ?? []));
  const velocity = $derived(summarizeVelocity(activePrs, velocityNow));
  const prCreateUrl = $derived(
    pullRequestCreateUrl(
      ctx?.html_url ?? "",
      $repoStore.defaultBranch ?? "main",
      compareHead($repoStore.currentBranch ?? "", ctx?.remotes),
    ),
  );
  let choosingRemote = $state(false);
  /** Raised when another remote is chosen; a read begun before that is about the other repository. */
  let remoteEpoch = 0;
  let loading = $state(false);
  /** A background refresh is out; kept apart from `loading` so it never spins or disables anything. */
  let quietRefreshing = false;
  /** Why the last background refresh left the screen as it was; cleared by the next that lands. */
  let backgroundError = $state<string | null>(null);
  /** PR numbers with a checkout in flight; any in-flight checkout disables all. */
  const checkingOut = new SvelteSet<number>();
  /** PR numbers being opened in a new worktree. Either set disables both actions. */
  const openingWorktree = new SvelteSet<number>();
  /**
   * PR numbers whose detail is running its own action (review, merge, checkout
   * or worktree open). By number, so one detail settling or closing does not
   * unlock the rows while another's merge is still out.
   */
  const busyDetails = new SvelteSet<number>();
  const prActionsLocked = $derived(checkingOut.size > 0 || openingWorktree.size > 0 || busyDetails.size > 0);
  let inflight: AsyncGuard | null = null;

  // --- Actions workflows (CI/CD) ---
  let workflows = $state<WorkflowsReport | null>(null);
  let workflowsLoading = $state(false);
  let workflowsInflight: AsyncGuard | null = null;
  /** Ref a dispatched workflow runs at; prefilled from the current branch. */
  let dispatchRef = $state("");
  /** Selector of the one trigger in flight; non-null disables every action. */
  let triggering = $state(false);

  // --- Run actions (re-run / cancel) ---
  let busyRunAction = $state<string | null>(null);

  // --- CI:local ---
  let ciRunning = $state(false);
  let ciReport = $state<CiLocalReport | null>(null);
  let ciError = $state<string | null>(null);
  /** A CI run outlives branch switches; the guard retires superseded runs. */
  let ciInflight: AsyncGuard | null = null;

  /** Panel-scoped feedback for the last attempted action; cleared on reload. */
  let actionNotice = $state<string | null>(null);
  /** The pull requests whose detail (view, review, merge) is open, and where. */
  let placement = $state.raw<PullRequestPlacement>(NOTHING_OPEN);
  /** The repository `placement` speaks about: its numbers mean nothing in another. */
  let placementRepo: string | null = null;
  let creatingPr = $state(false);
  const currentBranchInfo = $derived($repoStore.branches.find((b) => b.is_current) ?? null);
  const currentBranch = $derived(currentBranchInfo?.name ?? null);
  /** The checked-out branch tracks nothing, or its remote branch is gone: the form offers to push it first. */
  const currentUnpublished = $derived(
    currentBranchInfo !== null && (!currentBranchInfo.upstream || currentBranchInfo.is_gone),
  );
  /** The checked-out branch name, compared by value so a status poll re-runs nothing keyed on it. */
  const checkedOutBranch = $derived($repoStore.currentBranch);
  let actionError = $state<string | null>(null);

  /* --- narrowing ----------------------------------------------------------
     Five listings on one screen with no way into any of them: thirty open
     pull requests rendered thirty cards and the reader scrolled. The counts
     that matter were already being computed for the velocity strip and
     connected to nothing. Facet and list share one predicate, so a chip's
     number and the rows under it cannot disagree. */
  let prFacet = $state<PrFacet>("all");
  let prSort = $state<PrSortOrder>("default");
  let prTriageBatchGuard: AsyncGuard | null = null;
  let issueQuery = $state("");
  /**
   * Latest release only, by default. The backend fetches up to fifty and the
   * rail rendered every one of them above the deploy section; what a reader
   * opens this rail for is what shipped last, and the pill beside the heading
   * still gets them the full history.
   */
  let latestReleaseOnly = $state(true);
  const visibleReleases = $derived(filterReleases(ctx?.releases ?? [], latestReleaseOnly));
  /** Narrows the run list to the checked-out branch. */
  let runsThisBranch = $state(false);
  /**
   * Reveal the whole workflow and run listings. Collapsed by default because
   * this rail is a single column: every row above the deploy section pushes
   * Firebase App Hosting further out of reach of anyone who does not already
   * know to keep scrolling.
   */
  let workflowsExpanded = $state(false);
  /** The one failed run whose jobs are shown under its row. */
  let openFailedRunId = $state<number | null>(null);
  let runsExpanded = $state(false);
  /** Collapses the CI:local report without discarding it. */
  let ciReportOpen = $state(true);

  function cachedTriageFor(
    repoPath: string | null | undefined,
    pr: { number: number; head_oid?: string },
  ): PrTriageBatchEntry | undefined {
    if (!repoPath) return undefined;
    return $prTriageCache[prTriageCacheKey(repoPath, pr.number, pr.head_oid)];
  }

  // Keyed on `$currentRepoPath`, which notifies only on a switch. A bare
  // `$repoStore.currentPath` re-ran this on every keystroke and status poll;
  // the teardown cancelled the batch in flight and the re-run asked again.
  $effect(() => {
    const repoPath = $currentRepoPath;
    const prs = openPrs;
    if (!repoPath || prs.length === 0) {
      prTriageBatchGuard?.cancel();
      return;
    }
    const cacheSnapshot = $prTriageCache;
    const missing = prs.filter(
      (pr) => !cacheSnapshot[prTriageCacheKey(repoPath, pr.number, pr.head_oid)],
    );
    if (missing.length === 0) return;

    prTriageBatchGuard?.cancel();
    const guard = createAsyncGuard();
    prTriageBatchGuard = guard;
    const requestedHeadOids = new Map<number, string>();
    const payload = missing.map((pr) => {
      const oid = pr.head_oid ?? "";
      requestedHeadOids.set(pr.number, oid);
      return {
        number: pr.number,
        base_ref: pr.base_ref,
        head_ref: pr.head_ref,
        head_oid: pr.head_oid || null,
      };
    });
    void runPrTriageBatch(repoPath, payload)
      .then((report) => {
        if (guard.isLive() && report?.items?.length) {
          cachePrTriageBatch(repoPath, report.items, requestedHeadOids);
        }
      })
      .catch(() => {
        // Local batch triage is advisory; leave uncached rows as unknown without disrupting the panel.
      });
    return () => {
      guard.cancel();
    };
  });

  const prCounts = $derived(prFacetCounts(activePrs));
  // GitHub matched its own rows (descriptions and qualifiers too), so they are not matched again here.
  const filteredPrs = $derived(
    prSearch ? listedPrs : filterPullRequests(activePrs, prFacet, prQuery, ctx?.viewer_login),
  );
  const visiblePrs = $derived(
    prSort === "risk"
      ? sortPullRequestsByRisk(
          filteredPrs,
          (pr) => cachedTriageFor($currentRepoPath, pr)?.deterministic_risk,
        )
      : filteredPrs,
  );

  // --- PR list keyboard navigation & @me presets --------------------------
  let prFilterInput = $state<HTMLInputElement | null>(null);
  let focusedPrNumber = $state<number | null>(null);

  function hasPrPreset(token: string): boolean {
    const lower = token.toLowerCase();
    return prQuery
      .trim()
      .split(/\s+/)
      .some((part) => part.toLowerCase() === lower);
  }

  function togglePrPreset(token: string) {
    const lower = token.toLowerCase();
    const parts = prQuery.trim().split(/\s+/).filter(Boolean);
    const exists = parts.some((part) => part.toLowerCase() === lower);
    prQuery = exists
      ? parts.filter((part) => part.toLowerCase() !== lower).join(" ")
      : [...parts, token].join(" ");
    if (prQueryNeedsGitHub(prQuery)) void searchPrs();
  }

  function focusPrRowElement(number: number) {
    const row = panelRoot?.querySelector<HTMLElement>(`[data-pr-row="${number}"]`);
    row?.scrollIntoView({ block: "nearest" });
    row?.focus({ preventScroll: true });
  }

  function stepFocusedPr(delta: 1 | -1): boolean {
    if (visiblePrs.length === 0) return false;
    const idx = focusedPrNumber === null
      ? -1
      : visiblePrs.findIndex((pr) => pr.number === focusedPrNumber);
    const nextIdx =
      delta === 1
        ? idx < 0
          ? 0
          : Math.min(idx + 1, visiblePrs.length - 1)
        : idx < 0
          ? visiblePrs.length - 1
          : Math.max(idx - 1, 0);
    const nextNum = visiblePrs[nextIdx]?.number ?? null;
    if (nextNum !== null) {
      focusedPrNumber = nextNum;
      focusPrRowElement(nextNum);
    }
    return true;
  }

  onMount(() =>
    registerViewScope({
      scope: "view:github",
      getRoot: () => panelRoot,
      isActive: () => panelActive && prViewMode === "repo",
      requireTargetInRoot: true,
      allowBodyTarget: true,
      handlers: {
        "github.focus_filter": () => {
          prFilterInput?.focus();
          prFilterInput?.select();
          return true;
        },
        "github.next_pr": () => stepFocusedPr(1),
        "github.prev_pr": () => stepFocusedPr(-1),
      },
    }),
  );

  function handlePrListKeydown(e: KeyboardEvent) {
    if (!panelActive || prViewMode !== "repo") return;
    if (e.ctrlKey || e.metaKey || e.altKey) return;
    const target = e.target as HTMLElement | null;
    // A dialog, the command palette or a terminal beside this panel keeps its own keys.
    if (e.defaultPrevented || (target && target !== document.body && !panelRoot?.contains(target))) return;
    const tag = target?.tagName ?? "";
    const isEditable =
      tag === "INPUT" ||
      tag === "TEXTAREA" ||
      tag === "SELECT" ||
      Boolean(target?.isContentEditable);

    if (e.key === "Escape") {
      // One press closes one thing, and a popover stands in front of this list.
      if (popoverTakesEscape()) return;
      if (isEditable) {
        target?.blur();
        e.preventDefault();
      } else if (creatingPr) {
        creatingPr = false;
        e.preventDefault();
      } else if (placement.row !== null) {
        placement = { ...placement, row: null };
        e.preventDefault();
      } else if (prFilterOn) {
        clearPrFilter();
        e.preventDefault();
      }
      return;
    }

    if (isEditable) return;

    // Only on the row itself: Enter on a button or link inside it is that control's.
    const row = target?.dataset.prRow;
    if (e.key === "Enter" && row) {
      e.preventDefault();
      togglePr(Number(row));
    }
  }

  // --- Lazy cross-repo PR inbox -------------------------------------------
  const INBOX_SCOPES: readonly { id: CrossRepoInboxScope; label: string }[] = [
    { id: "authored", label: "Authored by me" },
    { id: "review_requested", label: "Review requested" },
    { id: "involves", label: "Involving me" },
  ];
  let prViewMode = $state<"repo" | "inbox">("repo");
  let inboxScope = $state<CrossRepoInboxScope>("authored");
  let inboxData = $state<CrossRepoPrInbox | null>(null);
  let inboxLoading = $state(false);
  let inboxError = $state<string | null>(null);
  /** The open repositories an inbox row can be opened in, by GitHub repository. */
  let inboxCheckouts = $state.raw<ReadonlyMap<string, string>>(new Map());
  let inboxInflight: AsyncGuard | null = null;

  async function loadCrossRepoInbox(scope: CrossRepoInboxScope = inboxScope) {
    inboxInflight?.cancel();
    const guard = createAsyncGuard();
    inboxInflight = guard;
    inboxLoading = true;
    inboxError = null;
    try {
      const result = await invoke<CrossRepoPrInbox>("cmd_github_cross_repo_inbox", {
        scope,
        limit: 30,
      });
      if (!guard.isLive()) return;
      inboxData = result;
      const open = get(repoStore.openTabs).map((tab) => tab.path);
      const here = $currentRepoPath;
      const checkouts = await checkoutsByRepository(here ? [here, ...open.filter((path) => path !== here)] : open);
      if (guard.isLive()) inboxCheckouts = checkouts;
    } catch (err) {
      if (!guard.isLive()) return;
      inboxError = failure("load", "the cross-repo pull request inbox", err);
    } finally {
      if (guard.isLive()) inboxLoading = false;
    }
  }

  /** What was read for the selected scope; another scope's rows are not shown under its name. */
  const shownInbox = $derived(inboxData?.scope === inboxScope ? inboxData : null);

  function openCrossRepoInbox() {
    prViewMode = "inbox";
    if (!shownInbox) {
      void loadCrossRepoInbox(inboxScope);
    }
  }

  function selectInboxScope(scope: CrossRepoInboxScope) {
    inboxScope = scope;
    void loadCrossRepoInbox(scope);
  }

  async function openInboxPrLocally(item: CrossRepoPrItem, localPath: string) {
    if (localPath === $currentRepoPath) {
      prViewMode = "repo";
      void revealPr(item.number);
      return;
    }
    requestPullRequestFocus(localPath, item.number);
    await repoStore.openRepo(localPath);
  }
  let groupByStack = $state(false);
  const prStackIndex = $derived(prState === "open" ? buildPrStackIndex(ctx?.pull_requests ?? []) : null);
  const displayPrRows = $derived(
    groupByStack && prState === "open" && !prSearch
      ? groupPullRequestsByStack(visiblePrs)
      : visiblePrs.map((pr) => ({ pr, depth: 0, parentNumber: null, stackPosition: 1, stackSize: 1 })),
  );
  const directLookupNumber = $derived(parseDirectPrNumber(prQuery));
  const directLookupAvailable = $derived(
    directLookupNumber !== null && !activePrs.some((p) => p.number === directLookupNumber),
  );
  /** A search reaches only GitHub; other forges are filtered over what is loaded. */
  const searchesGitHub = $derived(discoveredForge === null || discoveredForge.kind === "git_hub");
  const prPresets = $derived(PR_ME_PRESETS.filter((preset) => searchesGitHub || !prQueryNeedsGitHub(preset.query)));
  const prSearchOffered = $derived(
    prQuery.trim() !== "" && prSearch === null && searchesGitHub,
  );
  const visibleIssues = $derived(filterIssues(ctx?.issues ?? [], issueQuery));

  // Shared backend-cached cross-PR merge order & conflict report. When it is
  // read is mergeOrderLoader.ts's; the effect below only says what is listed,
  // so replacing the context never cancels a read that is still out.
  let mergeOrder = $state.raw<MergeOrderState>(NO_MERGE_ORDER);
  const prOrder = $derived(mergeOrder.order);
  const prOrderLoading = $derived(mergeOrder.loading);
  const prOrderError = $derived(mergeOrder.error);
  const orderLoader = createMergeOrderLoader(
    (repoPath) => invoke<PrOrderReport>("cmd_github_pr_order", { repoPath, prNumbers: null }),
    (next) => (mergeOrder = next),
  );

  const orderByPr = $derived(
    new Map<number, PrOrderEntry>((prOrder?.order ?? []).map((entry) => [entry.number, entry])),
  );

  function loadPrOrder(): Promise<PrOrderReport | null> {
    return orderLoader.load();
  }

  // The memo below returns early on an unchanged signature, and Svelte runs
  // an effect's teardown before every re-run, so this effect has none: a
  // re-run for a fresh but equal listing (a cached context replaced by the
  // loaded one, a background refresh) would cancel the load in flight and the
  // memo hit would start none, leaving "loading" on for good. The loader
  // cancels its own predecessor; the panel's teardown disposes of it.
  $effect(() => {
    const repoPath = $currentRepoPath;
    const prs = ctx?.pull_requests ?? [];
    untrack(() => orderLoader.sync(repoPath, prs));
  });
  /**
   * The canonical run list for everything on screen.
   *
   * A live poll that came back `checked` supersedes the context's snapshot; a
   * poll that failed is ignored here and reported by the badge instead, so a
   * transport error never replaces real rows with an empty list.
   */
  const runsFromPoll = $derived(liveRuns?.checked === true);
  const runs = $derived(runsFromPoll ? (liveRuns?.runs ?? []) : (ctx?.workflow_runs ?? []));
  const runsTruncated = $derived(
    runsFromPoll ? (liveRuns?.truncated ?? false) : (ctx?.runs_truncated ?? false),
  );
  /**
   * Whether the source the rows on screen actually came from ran.
   *
   * Deliberately NOT the last poll's `checked`. A failed poll while the
   * context's rows are still on screen is a stale live view, not an absent
   * listing — reporting it as "could not read runs" would hide rows that were
   * genuinely fetched. The poll's own trouble is the badge's job: it reads
   * "retrying", and "paused" once the session gives up.
   */
  const runsChecked = $derived(runsFromPoll ? true : !ctx?.runs_error);
  const runsError = $derived(runsFromPoll ? null : (ctx?.runs_error ?? null));
  const visibleRuns = $derived(
    runsOnBranch(runs, runsThisBranch ? (checkedOutBranch ?? "") : ""),
  );
  /**
   * Timeline rows for the runs actually on screen, so the branch filter and
   * the visualization cannot disagree about what is being measured.
   */
  const runRows = $derived(runTimelineRows(visibleRuns));
  /**
   * The run cards actually drawn.
   *
   * Sliced from `visibleRuns`, below the branch filter and above nothing else:
   * the preview decides how many cards are drawn, never what is in scope. The
   * timeline above still measures every run the filter admitted, and the poll
   * still watches every run that was fetched — a collapsed section is not a
   * quieter one.
   */
  const previewedRuns = $derived(previewSlice(visibleRuns, runsExpanded, RUN_PREVIEW_COUNT));
  const visibleWfs = $derived(
    previewSlice(workflows?.workflows ?? [], workflowsExpanded, WORKFLOW_PREVIEW_COUNT),
  );
  /**
   * Density follows what is on screen, not what was fetched: the preview stays
   * comfortable and only the list the reader deliberately opened tightens.
   */
  const compactWfRows = $derived(useCompactRows(visibleWfs.length));
  const compactRunRows = $derived(useCompactRows(previewedRuns.length));
  /** True when a filter is on and has hidden every row that was fetched. */
  const prsNarrowedToNothing = $derived(
    listedPrs.length > 0 && visiblePrs.length === 0,
  );
  const issuesNarrowedToNothing = $derived(
    (ctx?.issues.length ?? 0) > 0 && visibleIssues.length === 0,
  );
  const releasesNarrowedToNothing = $derived(
    (ctx?.releases.length ?? 0) > 0 && visibleReleases.length === 0,
  );
  const prFilterOn = $derived(prFacet !== "all" || prQuery.trim() !== "");

  /** When the context on screen was fetched; drives the staleness stamp. */
  let fetchedAt = $state<number | null>(null);
  /** When the pull requests on screen were read; older than `fetchedAt` once their listing fails. */
  let prsReadAt = $state<number | null>(null);
  /** Counts the reads a person or an action asked for, so an older quiet one can tell it lost. */
  let askedReads = 0;
  /** Ticks the relative stamp without refetching anything. */
  let clockTick = $state(Date.now());

  // Visibility-aware: a ticker whose only job is to re-render a relative
  // stamp must not wake the renderer behind other windows or global surfaces.
  $effect(() =>
    surface.createAdaptiveTimer(() => { clockTick = Date.now(); }, 30_000, { immediate: true }),
  );
  // One read a minute while the pane is on screen and the window is in front;
  // the timer itself pauses behind other windows. Switching to another Work
  // section unmounts the pane, but the global Tasks, Agents and Fleet surfaces
  // only hide the repository surface, so the timer exists only while it shows.
  $effect(() => {
    const repo = $currentRepoPath;
    if (!repo || globalSurface !== "repository") return;
    return surface.createAdaptiveTimer(() => void refreshQuietly(repo), BACKGROUND_REFRESH_MS);
  });
  const fetchedAgo = $derived(
    fetchedAt === null ? "" : relativeAge(new Date(fetchedAt).toISOString(), clockTick),
  );

  /**
   * One poll of just the run listing.
   *
   * `cmd_github_runs` rather than `cmd_github_context`: one `gh` call instead
   * of four, because this is on a repeating timer. Returns whether the poll
   * succeeded, which is what the scheduler backs off on.
   *
   * A repository switch mid-poll is handled by discarding the answer: the
   * component is keyed on `currentPath`, but a resolve can still land after
   * the path moved, and applying it would show one repository's runs under
   * another's name.
   */
  async function pollRunsOnce(repo: string): Promise<boolean> {
    const epoch = remoteEpoch;
    try {
      const report = await invoke<GitHubRunsReport>("cmd_github_runs", { repoPath: repo });
      if ($repoStore.currentPath !== repo) return false;
      if (epoch !== remoteEpoch) return false;
      liveRuns = report;
      if (report.checked) {
        // Which runs just went red is the native observer's call, the one the
        // CI watcher also acts on (`github/outcome.rs`). The rule: a run is
        // announced only if it is red in this listing and the panel's own
        // previous listing showed it in flight, once. The observer keeps that
        // previous listing per repository (not what the watcher saw, and it
        // counts this listing even when the watcher's newer request came back
        // first, since the panel stops polling once nothing is in flight), drops it
        // after the 15-minute live-poll session ceiling, and announces nothing
        // on the panel's first look, so mounting the panel cannot replay a
        // failure it was not watching, however recently the watcher logged it.
        // The panel only words it.
        const wentRed = report.went_red.map(runTimelineRow);
        if (wentRed.length > 0) {
          failureNotice =
            wentRed.length === 1
              ? `${wentRed[0].label} — ${wentRed[0].stateLabel}`
              : `${wentRed.length} runs failed`;
        }
      }
      // `checked: false` is a failed poll even though the call resolved: the
      // report carries its own error rather than rejecting.
      return report.checked;
    } catch {
      return false;
    }
  }

  /**
   * The live poll, torn down and rebuilt per repository.
   *
   * Depends only on `currentPath` — `runs` is fed in through `sync` below
   * instead, because a driver rebuilt on every change to the run list would
   * lose the session budget every time a run's timestamp ticked over.
   */
  let livePoll: ReturnType<typeof createLivePoll> | null = null;
  $effect(() => {
    const repo = $currentRepoPath;
    liveRuns = null;
    failureNotice = null;
    liveState = { kind: "idle", reason: "" };
    if (!repo) return;
    const driver = createLivePoll({
      poll: () => pollRunsOnce(repo),
      onState: (next) => (liveState = next),
    });
    livePoll = driver;
    return () => {
      driver.dispose();
      if (livePoll === driver) livePoll = null;
    };
  });

  /**
   * Tell the driver whether anything is still moving.
   *
   * Reads `runs` — the unfiltered canonical list — deliberately. Gating the
   * poll on `visibleRuns` would stop watching a running job the moment someone
   * filtered it off screen, and the branch filter is a view, not a decision
   * about what to monitor.
   */
  $effect(() => {
    const moving = anyInFlight(runTimelineRows(runs));
    livePoll?.sync(moving);
  });

  /**
   * Advances the in-flight duration bars.
   *
   * Only while something is actually in flight: a settled row's bar is fixed,
   * so a ticking clock would invalidate the whole timeline every second to
   * redraw identical numbers.
   */
  $effect(() => {
    if (liveState.kind !== "live") return;
    // Also visibility-aware, and for a sharper reason than the stamp above:
    // this one fires every second, and `liveState` stays "live" while the
    // window is hidden — the poll's own timer stops, but this ticker would
    // not have.
    return surface.createAdaptiveTimer(() => { timelineNow = Date.now(); }, 1_000, { immediate: true });
  });

  function clearPrFilter() {
    prFacet = "all";
    prQuery = "";
    dropPrSearch();
  }

  function dropPrSearch() {
    prSearchInflight?.cancel();
    prSearchRead = null;
    prSearching = false;
    prSearchError = null;
  }

  /** Asks GitHub for what the filter box holds; one `gh` call, only when a person submits it. */
  async function searchPrs() {
    const repo = $repoStore.currentPath;
    const query = prQuery.trim();
    if (!repo || !query) return;
    const { state, search } = prSearchRequest(query, prState);
    // Results of this same search stay up while it is read again, open detail included.
    prSearchInflight?.cancel();
    prSearching = false;
    prSearchError = null;
    if (state !== prState) void selectPrState(state);
    if (!search) {
      // Only a state was named: that is the picker's own listing.
      prQuery = "";
      return;
    }
    const guard = createAsyncGuard();
    prSearchInflight = guard;
    prSearching = true;
    try {
      const found = await invoke<PullRequestSearch>("cmd_github_pr_search", { repoPath: repo, prState: state, search });
      if (!guard.isLive() || $repoStore.currentPath !== repo) return;
      prSearchRead = { ...found, query, state };
      velocityNow = Date.now();
    } catch (err) {
      if (guard.isLive()) prSearchError = failure("search", `${state} pull requests on GitHub`, err);
    } finally {
      if (guard.isLive()) prSearching = false;
    }
  }

  function openDirectPrLookup() {
    if (directLookupNumber === null) return;
    void revealPr(directLookupNumber);
  }

  async function selectPrState(nextState: PrState) {
    if (nextState === prState) return;
    const repo = $repoStore.currentPath;
    prPageInflight?.cancel();
    prState = nextState;
    prFacet = "all";
    // The rows are replaced; a pinned one is no row of theirs.
    placement = { ...placement, row: null };
    prsPageError = null;
    prsPageLoading = false;
    if (nextState === "open") {
      prOverride = null;
      prsStateLoading = false;
      return;
    }
    prOverride = {
      state: nextState,
      items: [],
      hasNext: false,
      endCursor: null,
      totalCount: null,
      extraPagesLoaded: false,
    };
    if (!repo) return;
    await fetchPrPage(repo, nextState, null, false);
  }

  async function fetchPrPage(
    repo: string,
    state: PrState,
    cursor: string | null,
    append: boolean,
  ) {
    prPageInflight?.cancel();
    const guard = createAsyncGuard();
    prPageInflight = guard;
    if (append) prsPageLoading = true;
    else prsStateLoading = true;
    prsPageError = null;
    try {
      const page = await invoke<PullRequestPage>("cmd_github_pr_page", {
        repoPath: repo,
        prState: state,
        cursor,
        pageSize: PR_PAGE_SIZE,
      });
      if (!guard.isLive() || $repoStore.currentPath !== repo || prState !== state) return;
      prOverride = {
        state,
        items: append ? mergePullRequestPages(activePrs, page.pull_requests) : page.pull_requests,
        hasNext: page.has_next_page,
        endCursor: page.end_cursor ?? null,
        totalCount: page.total_count ?? (append ? prsTotalCount : null),
        extraPagesLoaded: append,
      };
      velocityNow = Date.now();
    } catch (err) {
      if (!guard.isLive()) return;
      prsPageError = failure(append ? "load more" : "load", `${state} pull requests`, err);
    } finally {
      if (guard.isLive()) {
        prsPageLoading = false;
        prsStateLoading = false;
      }
    }
  }

  async function loadMorePrs() {
    const repo = $repoStore.currentPath;
    if (!repo || !prsHasNext || prsCursor === null || loading || prsPageLoading || prsStateLoading) return;
    await fetchPrPage(repo, prState, prsCursor, true);
  }

  function emptyContext(error: string): GitHubContext {
    return {
      available: false,
      cli_present: false,
      host: "",
      owner: "",
      repo: "",
      html_url: "",
      pull_requests: [],
      prs_truncated: false,
      prs_error: null,
      issues: [],
      issues_truncated: false,
      issues_error: null,
      workflow_runs: [],
      runs_error: null,
      runs_truncated: false,
      releases: [],
      releases_truncated: false,
      releases_error: null,
      warnings: [],
      error,
    };
  }

  /**
   * Takes every row off screen. Nothing on it is about the repository now in
   * use, and a failed reload keeps what it finds.
   */
  function dropRemoteRows() {
    ctx = null;
    workflows = null;
    liveRuns = null;
    prPageInflight?.cancel();
    prState = "open";
    prOverride = null;
    prsPageLoading = false;
    prsStateLoading = false;
    prsPageError = null;
    dropPrSearch();
    placement = NOTHING_OPEN;
    prsReadAt = null;
    failureNotice = null;
    creatingPr = false;
  }

  /** `#12` is another pull request now, here and in linked worktrees, which share the choice. */
  function forgetRepositoryReads(repo: string) {
    forgetPullRequests(repo);
    for (const tab of get(repoStore.openTabs)) {
      if (sameCheckoutFamily(tab.path, repo, get(repoStore.openTabs), { caseInsensitive: isCaseInsensitiveFs() })) forgetPullRequests(tab.path);
    }
  }

  /**
   * Drops the rows when `next` is about another repository than they are: the
   * default was changed outside the app (`gh repo set-default`). An action takes
   * its repository from the context, so a row left from the old one would act on
   * the new one's pull request of the same number, or its workflow file.
   */
  function followRepository(repo: string, next: GitHubContext) {
    if (!ctx?.owner || !next.owner) return;
    const shown = repositoryRef(ctx.host, ctx.owner, ctx.repo);
    if (shown === repositoryRef(next.host, next.owner, next.repo)) return;
    // A run poll that began before is about the old repository.
    remoteEpoch += 1;
    dropRemoteRows();
    // A listing that failed records nothing over what was read before, and
    // `#12` would go on showing the old repository's pull request.
    if (next.prs_error) forgetRepositoryReads(repo);
    workflowsCache.clear();
    void loadWorkflowsFor(repo);
  }

  /** Puts a read that worked on screen, keeping good pull requests when only their listing failed. */
  function showContext(repo: string, next: GitHubContext) {
    ctx = mergeContext(ctx, next);
    // The full context is the newer read, so the poll's older snapshot must
    // stop superseding it. Without this, a Refresh after a paused poll shows
    // fresh pull requests beside runs from whenever the poll last managed a
    // call — one panel, two ages, no way to tell.
    liveRuns = null;
    fetchedAt = Date.now();
    if (!next.prs_error) prsReadAt = fetchedAt;
    // One clock per fetch, so two pull requests opened in the same second
    // cannot disagree about their age.
    velocityNow = fetchedAt;
    ctxCache.set(repo, ctx);
  }

  /** `force` is every refresh a person or an action asked for; only the mount read may reuse a fresh one. */
  async function loadFor(repo: string, force = true) {
    inflight?.cancel();
    const guard = createAsyncGuard();
    inflight = guard;
    loading = true;
    askedReads += 1;
    try {
      const next = await readGitHubContext<GitHubContext>(repo, { force });
      if (!guard.isLive()) return;
      // gh reports a rate limit or an outage as a context carrying `error`. On
      // a panel already showing a good read, that is a failed refresh, not the
      // new truth: the listings stay, the failure is said, and the stamp keeps
      // describing what is on screen. An error never overwrites the cache.
      if (next.error && ctx && !ctx.error) {
        reportRefreshFailure(next.error);
        return;
      }
      followRepository(repo, next);
      showContext(repo, next);
      // Somebody asked for the truth: extra pages were read before it, so an
      // open listing starts over from the page that came with it.
      if (prState === "open" && !next.prs_error) {
        prPageInflight?.cancel();
        prOverride = null;
        prsPageLoading = false;
        prsPageError = null;
      }
      // An explicit fetch is the human action that revives a session which
      // gave up. Nothing else may.
      livePoll?.reset();
    } catch (err) {
      if (!guard.isLive()) return;
      if (ctx && !ctx.error) reportRefreshFailure(formatError(err));
      else ctx = emptyContext(formatError(err));
    } finally {
      if (guard.isLive()) loading = false;
    }
  }

  /**
   * The once-a-minute read that keeps issues, pull requests and releases from
   * going stale while the pane stays open.
   *
   * Silent by design: it spins nothing, disables nothing and never touches the
   * action banner. It reuses a read the Work view or a neighbour just made
   * (`force: false`), yields to any read a person asked for, and a failure
   * keeps what is on screen and says so beside the fetched stamp. It does not
   * revive the run poll; only an explicit Refresh does that.
   */
  async function refreshQuietly(repo: string) {
    if (quietRefreshing || loading || $repoStore.currentPath !== repo) return;
    if (prsPageLoading) return;
    quietRefreshing = true;
    const epoch = remoteEpoch;
    const asked = askedReads;
    try {
      const next = await readGitHubContext<GitHubContext>(repo, { force: false });
      if (epoch !== remoteEpoch) return;
      if ($repoStore.currentPath !== repo || loading) return;
      // A read somebody asked for began and landed meanwhile: it is the newer.
      if (asked !== askedReads) return;
      // The page in flight continues from the cursor on screen.
      if (prsPageLoading) return;
      if (next.error) {
        backgroundError = `Couldn't refresh GitHub in the background. ${next.error}`;
        return;
      }
      backgroundError = null;
      followRepository(repo, next);
      showContext(repo, next);
      if (prOverride?.state === "open" && !next.prs_error) {
        prOverride = next.prs_truncated
          ? {
              ...prOverride,
              items: refreshFirstPage(prOverride.items, next.pull_requests),
              totalCount: next.prs_total_count ?? null,
            }
          : null;
      }
    } catch (err) {
      if ($repoStore.currentPath === repo && epoch === remoteEpoch) {
        backgroundError = `Couldn't refresh GitHub in the background. ${formatError(err)}`;
      }
    } finally {
      quietRefreshing = false;
    }
  }

  /** "Couldn't <verb> <object>. <Reason>" for an error line. */
  function failure(verb: string, object: string, cause: unknown): string {
    const copy = describeFailure({ verb, object }, cause);
    return copy.detail ? `${copy.headline} ${copy.detail}` : copy.headline;
  }

  /** A failed refresh over data already on screen: keep the data, say what failed and how old it is. */
  function reportRefreshFailure(message: string) {
    actionError = `${failure("refresh", "the remote", message)} — showing ${fetchedAgo ? `data fetched ${fetchedAgo}` : "the last data read"}`;
  }

  async function loadWorkflowsFor(repo: string) {
    workflowsInflight?.cancel();
    const guard = createAsyncGuard();
    workflowsInflight = guard;
    workflowsLoading = true;
    try {
      const next = await invoke<WorkflowsReport>("cmd_github_workflows", { repoPath: repo });
      if (!guard.isLive()) return;
      workflows = next;
      workflowsCache.set(repo, next);
    } catch (err) {
      if (!guard.isLive()) return;
      workflows = {
        available: false,
        cli_present: true,
        workflows: [],
        truncated: false,
        error: formatError(err),
      };
    } finally {
      if (guard.isLive()) workflowsLoading = false;
    }
  }

  async function loadAll() {
    const repo = $repoStore.currentPath;
    if (!repo) return;
    actionNotice = null;
    actionError = null;
    pinnedRevision += 1;
    const tasks: Promise<unknown>[] = [loadFor(repo), loadWorkflowsFor(repo)];
    if (prState !== "open") {
      tasks.push(fetchPrPage(repo, prState, null, false));
    }
    if (prSearch) tasks.push(searchPrs());
    await Promise.all(tasks);
  }

  /**
   * Reloads, then confirms what an action did.
   *
   * `loadAll` clears the notice before its first await, so a notice set before
   * it is wiped; and the row that triggered the action may leave the list with
   * the reload (a merged pull request does), taking any confirmation kept on
   * the row with it. The confirmation is therefore the panel's, and set last.
   * A repository switched to mid-reload is not the one the action was on.
   */
  async function reloadThenNotice(message: string) {
    const repo = $repoStore.currentPath;
    // What was just merged may leave the list for good; it is not pinned then.
    if (placement.row) placement = pullRequestActed(placement, placement.row.number);
    await loadAll();
    if ($repoStore.currentPath !== repo) return;
    actionNotice = message;
  }

  // A pull request that has left the list (merged, closed, no longer fetched)
  // must not leave its detail open for the next one to inherit the number.
  // Judged against the fetched list, not the filtered one: narrowing the list
  // hides a row without forgetting which detail the reader had open.
  // One that a link asked for moves to the pinned card instead. A listing that
  // failed says nothing about who left.
  $effect(() => {
    const listed = listedPrs;
    // While another state's first page is out there is no list to have left.
    if (!ctx || prsStateLoading || (prState === "open" && !prSearch && ctx.prs_error)) return;
    untrack(() => {
      placement = settleWithList(placement, listed);
    });
  });

  $effect(() => {
    return () => {
      inflight?.cancel();
      workflowsInflight?.cancel();
      ciInflight?.cancel();
      prPageInflight?.cancel();
      prSearchInflight?.cancel();
      orderLoader.dispose();
    };
  });

  /**
   * Provenance freshness for every open pull request's head, in one batched
   * call.
   *
   * One base for the whole batch, so it is the repository's default branch
   * rather than each PR's own `base_ref` — which all but a stacked PR targets
   * anyway. The badge is claiming how far the mainline has moved past the
   * point where the head was verified, and for a stacked PR that is still a
   * true statement, just not the tightest one available.
   *
   * Each head is asked about under both `origin/<ref>` and `<ref>`; a head
   * that resolves under neither reads as *unknown*, never as unverified.
   *
   * The effect reads values compared by value, never `$repoStore` itself, so
   * a store emission that changed neither the repository nor its default
   * branch — a status poll, a diff selection — is not another batch.
   */
  const defaultBranchName = $derived(
    $repoStore.branches.find((b) => b.is_default && !b.is_remote)?.name ?? null,
  );

  const freshness = freshnessStore.consumer("pull-requests");
  $effect(() => {
    const repo = $currentRepoPath;
    const prs = openPrs;
    const base = defaultBranchName;
    if (!repo || prs.length === 0) return;
    void freshness.load(repo, prRevisions(prs), base);
  });

  // Reload context + workflows only when the real dependencies change: the
  // repository, and the checked-out branch for the dispatch-ref default. Both
  // compare by value, so a status poll or stats drain neither re-runs this
  // nor — through the teardown below — cancels a load already in flight,
  // which used to leave the spinner on with no load left to clear it.
  $effect(() => {
    const repo = $currentRepoPath;
    const branch = checkedOutBranch;
    return untrack(() => {
      // Hydrate last-known data synchronously so a revisit renders instantly;
      // the fetches below then refresh it in place.
      ctx = ctxCache.get(repo ?? "") ?? null;
      workflows = workflowsCache.get(repo ?? "") ?? null;
      // A hydrated context is from whenever it was fetched, not from now; the
      // refetch below stamps it. Narrowing does not survive a repository or
      // branch switch either — rows missing for a reason that scrolled away
      // with the previous repository is worse than showing all of them.
      fetchedAt = null;
      prsReadAt = null;
      if (placementRepo !== repo) {
        placementRepo = repo;
        placement = NOTHING_OPEN;
      }
      prPageInflight?.cancel();
      prState = "open";
      prOverride = null;
      prsPageLoading = false;
      prsStateLoading = false;
      prsPageError = null;
      clearPrFilter();
      issueQuery = "";
      runsThisBranch = false;
      latestReleaseOnly = true;
      workflowsExpanded = false;
      runsExpanded = false;
      ciReportOpen = true;
      checkingOut.clear();
      ciReport = null;
      ciError = null;
      ciRunning = false;
      actionNotice = null;
      actionError = null;
      backgroundError = null;
      // Dispatch ref is repo-scoped: default to the checked-out branch.
      dispatchRef = branch ?? "";
      if (!repo) {
        inflight?.cancel();
        workflowsInflight?.cancel();
        ciInflight?.cancel();
        loading = false;
        workflowsLoading = false;
        return undefined;
      }
      void loadFor(repo, false);
      void loadWorkflowsFor(repo);
      const startedCtx = inflight;
      const startedWf = workflowsInflight;
      return () => {
        if (inflight === startedCtx) startedCtx?.cancel();
        if (workflowsInflight === startedWf) startedWf?.cancel();
      };
    });
  });

  // --- a pull request asked for from elsewhere in the app -----------------
  let panelRoot = $state<HTMLElement | null>(null);

  /** Where actions say they publish. The remote is known before, or without, a listing. */
  const prSlug = $derived.by(() => {
    if (ctx?.owner) return `${ctx.owner}/${ctx.repo}`;
    const read = $pullRequestReads.get($currentRepoPath ?? "");
    if (read?.owner) return `${read.owner}/${read.repo}`;
    return discoveredForge?.kind === "git_hub" ? discoveredForge.full_path : "this repository";
  });

  /** The repository the rows on screen were listed from; actions pass it back. */
  const shownRepository = $derived.by(() => {
    if (ctx?.owner) return repositoryRef(ctx.host, ctx.owner, ctx.repo);
    const read = $pullRequestReads.get($currentRepoPath ?? "");
    return read?.owner ? repositoryRef(read.host, read.owner, read.repo) : "";
  });

  /** Said beside the workflow buttons when they act somewhere other than `origin`. */
  let writeTarget = $state<{ repo: string; target: GitHubWriteTarget } | null>(null);
  $effect(() => {
    const repo = $currentRepoPath;
    const listed = shownRepository;
    if (!repo || !listed) return;
    void readWriteTarget(repo).then(
      (target) => {
        if ($currentRepoPath === repo) writeTarget = { repo, target };
      },
      // Unsaid rather than guessed: the action itself still refuses any
      // repository but the one listed.
      () => {
        if ($currentRepoPath === repo) writeTarget = null;
      },
    );
  });
  const workflowNotice = $derived(
    writeTarget?.repo === $currentRepoPath && writeTarget.target.repository === shownRepository
      ? elsewhereNotice(writeTarget.target)
      : "",
  );

  /**
   * Shows a pull request, whatever its state: its row when the list on screen
   * holds it, the pinned card when it does not. The list is never waited for;
   * the detail reads any number on its own.
   */
  async function revealPr(number: number, tab: PullRequestTab = "overview") {
    if (!capabilities.view_detail) return;
    const listed = listedPrs.some((pr) => pr.number === number);
    const next = revealPullRequest(placement, { number, tab }, listed);
    // A row the filter hides draws no detail.
    if (next.row?.number === number && !visiblePrs.some((pr) => pr.number === number)) clearPrFilter();
    placement = next;
    await tick();
    const target = panelRoot?.querySelector<HTMLElement>(
      next.pin?.number === number ? `[data-pr-pinned="${number}"]` : `[data-pr-row="${number}"]`,
    );
    target?.scrollIntoView({ block: "start" });
    target?.focus({ preventScroll: true });
  }

  function togglePr(number: number) {
    if (!capabilities.view_detail) return;
    placement = togglePullRequestRow(placement, number);
  }

  /**
   * Reports one detail's own action. The number is taken now, by value: the
   * detail may settle its merge after its row collapsed, when a value read
   * through the markup would name another pull request, or none, and leave
   * this one locked.
   */
  function busyReporter(number: number): (busy: boolean) => void {
    return (busy) => {
      if (busy) busyDetails.add(number);
      else busyDetails.delete(number);
    };
  }

  // Declared after the load effect: on mount that one hydrates the cached list
  // this looks the number up in, and clears the filter and the placement.
  $effect(() => {
    const repo = $currentRepoPath;
    if (!$pullRequestFocusRequest) return;
    untrack(() => {
      const request = takePullRequestFocus(repo);
      if (request) void revealPr(request.number, request.tab);
    });
  });

  // Status roles on every verdict: they are defined per theme, so the label
  // keeps its contrast on the light theme's near-white card as well as the
  // dark one — on exactly the labels a reader opened this page to check.
  function ciClass(status: string): string {
    const s = status.toLowerCase();
    if (s === "success" || s === "completed") return "text-ok";
    if (s === "failure" || s === "cancelled" || s === "timed_out") return "text-danger";
    // `waiting`/`requested` sit behind deployment protections/approvals —
    // in flight, never a verdict.
    if (s === "pending" || s === "in_progress" || s === "queued" || s === "waiting" || s === "requested")
      return "text-warn";
    return "text-textMuted";
  }

  function runLabel(run: WorkflowRunInfo): string {
    return run.conclusion || run.status || "unknown";
  }

  /**
   * Opens advisory/GitHub URLs through the canonical OS opener. The shared
   * opener throws on failure (no window.open fallback: it could navigate the
   * app shell); here the failure is surfaced in-place via the action banner
   * and the persistent diagnostics ring.
   */
  async function openExternal(url: string) {
    try {
      await openExternalUrl(url);
    } catch (err) {
      actionError = reportPanelError("github", err);
    }
  }

  /**
   * Files a gated action's policy verdict with the harness store so the
   * journal records what the gate decided — including "no gate present".
   * These actions bypass repoStore.runMutating, so without this the verdict
   * would be dropped on the floor.
   */
  function fileVerdict(result: Guarded<unknown> | null, repoPath: string) {
    harnessStore.recordVerdict(result?.policy ?? null, repoPath);
  }

  /** Builds the action notice from gh's output, with verdict context. */
  function actionMessage(result: Guarded<string>, fallback: string): string {
    const base = result.output || fallback;
    return `${base}${result.policy ? ` — ${verdictLabel(result.policy)}` : ""}`;
  }

  async function openPrWorktree(number: number) {
    const repo = $repoStore.currentPath;
    if (!repo || prActionsLocked) return;
    openingWorktree.add(number);
    actionError = null;
    actionNotice = null;
    try {
      const result = await openPullRequestWorktree(repo, shownRepository, number);
      // No repoStore refresh: the checkout this panel shows did not change, and
      // a refresh reloads its commit graph (the github-panel harness pins that).
      if ($repoStore.currentPath !== repo) return;
      actionNotice = withVerdict(describePrWorktree(result.output), result.policy);
    } catch (err: unknown) {
      if ($repoStore.currentPath === repo) actionError = failure("open", "the pull request in a worktree", err);
    } finally {
      openingWorktree.delete(number);
    }
  }

  async function checkoutPr(number: number) {
    const repo = $repoStore.currentPath;
    if (!repo || prActionsLocked) return;
    // Track per-id so concurrent checkouts cannot clobber each other's
    // spinner state; while any is running every button is disabled.
    checkingOut.add(number);
    try {
      const result = await checkoutPullRequestInPlace(repo, shownRepository, number);
      if ($repoStore.currentPath !== repo) return;
      await repoStore.refresh(repo);
      if ($repoStore.currentPath !== repo) return;
      // Post-mutation reload keeps the visible filter context: a bare
      // loadGraph(repo) reset the graph to query=""/HEAD while the search field
      // still showed the selection. The backend applies every query term,
      // so the reload answers exactly what the scheduler keys on.
      await graphStore.loadGraph(repo, $filterStore.searchQuery, $filterStore.selectedBranch);
      actionNotice = withVerdict(result.output || `Checked out pull request #${number} in place.`, result.policy);
    } catch (err: unknown) {
      if ($repoStore.currentPath === repo) {
        repoStore.setError(failure("check out", `pull request #${number}`, err));
      }
    } finally {
      // Clear only this id unconditionally: this component remounts per repo
      // ({#key} on currentPath), so a stale settle after a switch cannot
      // clobber a newer instance — but a path-gated reset here would strand
      // the spinner when the user switches repos mid-checkout.
      checkingOut.delete(number);
    }
  }

  /**
   * A worktree opened from the detail: say where it landed. The checkout this
   * panel shows did not change, so nothing here is reloaded — a repoStore
   * refresh would reload this checkout's commit graph for nothing (the
   * github-panel harness pins that), and the Worktrees panel lists worktrees
   * itself.
   */
  function openedInWorktree(message: string) {
    if (!$repoStore.currentPath) return;
    actionError = null;
    actionNotice = message;
  }

  /** In-place checkout from the detail: the checkout already happened. */
  async function checkedOutInPlace(message: string) {
    const repo = $repoStore.currentPath;
    if (!repo) return;
    actionError = null;
    try {
      await repoStore.refresh(repo);
      if ($repoStore.currentPath !== repo) return;
      await graphStore.loadGraph(repo, $filterStore.searchQuery, $filterStore.selectedBranch);
      actionNotice = message;
    } catch (err: unknown) {
      if ($repoStore.currentPath === repo) repoStore.setError(failure("refresh", "the checkout", err));
    }
  }

  async function triggerWorkflow(workflow: WorkflowInfo) {
    const repo = $repoStore.currentPath;
    if (!repo || triggering || busyRunAction) return;
    const refName = dispatchRef.trim();
    if (!refName) {
      actionError = "Enter a branch or tag to dispatch against.";
      return;
    }
    triggering = true;
    actionError = null;
    actionNotice = null;
    try {
      // The backend returns { policy, output }; treating that object as a
      // string used to render "[object Object]" in the success banner.
      const result = await invoke<Guarded<string>>("cmd_github_trigger_workflow", {
        repoPath: repo,
        workflow: workflow.path,
        gitRef: refName,
        repository: shownRepository,
      });
      fileVerdict(result, repo);
      actionNotice = actionMessage(
        result,
        `Dispatched ${workflow.name || workflow.path} at ${refName}. It may take a moment to appear.`,
      );
      await Promise.all([loadFor(repo), loadWorkflowsFor(repo)]);
    } catch (err: unknown) {
      actionError = failure("dispatch", workflow.name || "the workflow", err);
    } finally {
      triggering = false;
    }
  }

  async function rerunRun(run: WorkflowRunInfo) {
    const repo = $repoStore.currentPath;
    if (!repo || busyRunAction || triggering) return;
    busyRunAction = `rerun:${run.id}`;
    actionError = null;
    actionNotice = null;
    try {
      const result = await invoke<Guarded<string>>("cmd_github_rerun_run", {
        repoPath: repo,
        runId: run.id,
        repository: shownRepository,
      });
      fileVerdict(result, repo);
      actionNotice = actionMessage(result, `Re-running “${run.title || run.name}”.`);
      await loadFor(repo);
    } catch (err: unknown) {
      actionError = failure("re-run", "the workflow run", err);
    } finally {
      busyRunAction = null;
    }
  }

  async function cancelRun(run: WorkflowRunInfo) {
    const repo = $repoStore.currentPath;
    if (!repo || busyRunAction || triggering) return;
    busyRunAction = `cancel:${run.id}`;
    actionError = null;
    actionNotice = null;
    try {
      const result = await invoke<Guarded<string>>("cmd_github_cancel_run", {
        repoPath: repo,
        runId: run.id,
        repository: shownRepository,
      });
      fileVerdict(result, repo);
      actionNotice = actionMessage(
        result,
        `Cancellation requested for “${run.title || run.name}”.`,
      );
      await loadFor(repo);
    } catch (err: unknown) {
      actionError = failure("cancel", "the workflow run", err);
    } finally {
      busyRunAction = null;
    }
  }

  async function chooseRemote(name: string) {
    const repo = $repoStore.currentPath;
    if (!repo || choosingRemote) return;
    choosingRemote = true;
    actionError = null;
    actionNotice = null;
    try {
      const result = await invoke<Guarded<string>>("cmd_github_set_default_remote", {
        repoPath: repo,
        name,
      });
      fileVerdict(result, repo);
      remoteEpoch += 1;
      invalidateGitHubContext(repo);
      forgetRepositoryReads(repo);
      ctxCache.clear();
      workflowsCache.clear();
      if ($repoStore.currentPath !== repo) return;
      dropRemoteRows();
      await reloadThenNotice(actionMessage(result, `Now using ${name}.`));
    } catch (err: unknown) {
      if ($repoStore.currentPath === repo) actionError = failure("switch to", name, err);
    } finally {
      choosingRemote = false;
    }
  }

  async function runCiLocally() {
    const repo = $repoStore.currentPath;
    if (!repo || ciRunning) return;
    // A CI run outlives branch switches (a PR checkout re-fires the mount
    // effect); the guard makes a superseded run's late result inert instead
    // of letting two pipelines race to write ciReport last.
    ciInflight?.cancel();
    const guard = createAsyncGuard();
    ciInflight = guard;
    ciRunning = true;
    ciReport = null;
    ciError = null;
    try {
      const report = await invoke<CiLocalReport>("cmd_ci_local", { repoPath: repo });
      if (!guard.isLive()) return;
      ciReport = report;
    } catch (err: unknown) {
      if (!guard.isLive()) return;
      ciError = failure("start", "CI:local", err);
    } finally {
      if (guard.isLive()) ciRunning = false;
    }
  }
</script>

<!-- "#12" inside a chip: hover shows its card, a click shows it here. -->
{#snippet prRefs(numbers: readonly number[])}
  {#each numbers as number, index (number)}{#if index > 0},{" "}{/if}<button
      type="button"
      class="gp-pr-ref"
      data-tip-pr={number}
      data-tip-pr-repo={$currentRepoPath}
      aria-label="Show pull request #{number}"
      onclick={() => void revealPr(number)}
    >#{number}</button>{/each}
{/snippet}

{#snippet prDetail(number: number, tab: PullRequestTab, repoPath: string, showTitle: boolean)}
  {@const pr = listedPrs.find((listed) => listed.number === number) ?? ctx?.pull_requests.find((listed) => listed.number === number)}
  <PullRequestDetail
    {repoPath}
    {number}
    slug={prSlug}
    {showTitle}
    {forgeKind}
    {capabilities}
    initialTab={tab}
    listHeadOid={pr?.head_oid}
    revision={pr ? `${pr.updated_at}\u0000${pr.ci_status}` : String(pinnedRevision)}
    locked={prActionsLocked}
    sharedPrOrder={prOrder}
    sharedPrOrderLoading={prOrderLoading}
    sharedPrOrderError={prOrderError}
    onRefreshPrOrder={loadPrOrder}
    onChanged={(message) => void reloadThenNotice(message)}
    onCheckedOut={(message) => void checkedOutInPlace(message)}
    onWorktreeOpened={(message) => openedInWorktree(message)}
    onBusyChange={busyReporter(number)}
    stackContext={prStackIndex?.byNumber.get(number) ?? null}
    onSelectPr={(target) => void revealPr(target)}
  />
{/snippet}

<svelte:window onkeydown={handlePrListKeydown} />

<div class="flex-1 flex flex-col bg-background h-full text-xs font-sans" bind:this={panelRoot}>
  <PageHeader title="Remote">
    {#snippet meta()}
      {#if ctx?.owner}
        {#if ctx.html_url}
          <button
            type="button"
            class="text-meta text-textMuted font-mono truncate hover:text-accent"
            onclick={() => ctx && openExternal(ctx.html_url)}
            title="Open {ctx.owner}/{ctx.repo} on {forgeKindLabel(forgeKind)}"
          >
            {ctx.owner}/{ctx.repo}
          </button>
        {:else}
          <span class="text-meta text-textMuted font-mono truncate">{ctx.owner}/{ctx.repo}</span>
        {/if}
      {/if}
      <GitHubRemotePicker
        remotes={ctx?.remotes ?? []}
        disabled={choosingRemote || loading}
        onChoose={(name) => void chooseRemote(name)}
      />
      <!-- How old what is on screen is. A listing carrying no timestamp reads
           as current however long it has been sitting there. -->
      {#if fetchedAgo}
        <span class="text-micro text-textMuted font-mono">fetched {fetchedAgo}</span>
      {/if}
      {#if backgroundError}
        <span class="min-w-0 truncate text-meta text-warn" role="status" title={backgroundError}>{backgroundError}</span>
      {/if}
    {/snippet}
    {#snippet actions()}
      {#if isGitHub && prCreateUrl}
        <button
          type="button"
          class="gp-btn"
          onclick={() => prCreateUrl && openExternal(prCreateUrl)}
          title="Open GitHub's new-pull-request form for {$repoStore.currentBranch} onto {$repoStore.defaultBranch ?? "main"}"
        >
          <span class="inline-flex items-center gap-1.5">
            <ExternalLink size={13} />
            Compare on GitHub
          </span>
        </button>
      {/if}
      {#if isGitHub && ctx?.html_url}
        <button type="button" class="gp-btn" onclick={() => ctx && openExternal(`${ctx.html_url}/actions`)}>
          Actions
        </button>
      {/if}
      <button type="button" class="gp-btn" onclick={runCiLocally} disabled={ciRunning}>
        <span class="inline-flex items-center gap-1.5">
          <Terminal size={13} />
          {ciRunning ? "Running…" : "Run CI locally"}
        </span>
      </button>
      <button
        type="button"
        class="gp-btn"
        onclick={() => (forgeModalOpen = true)}
        data-testid="remote-forge-modal-btn"
      >
        <span>Forge &amp; Trackers</span>
      </button>
      <!-- Busy whenever a read is out, not only on the first one: a refresh over
           data already on screen shows nothing else changing, so without this the
           click looks like it did nothing. Disabled too, so a second click does
           not start a read the first is still making. It re-enables when the read
           settles, failed or not — it is also the retry for the error card. -->
      <button type="button" onclick={loadAll} class="gp-btn" disabled={loading || workflowsLoading}>
        <span class="inline-flex items-center gap-1.5">
          {#if loading || workflowsLoading}
            <LoaderCircle size={13} class="animate-spin" />
          {/if}
          Refresh
        </span>
      </button>
    {/snippet}
  </PageHeader>
  <PageBody>
  {#if discoveredForge && discoveredForge.kind !== "git_hub"}
    <div class="gp-notice flex items-center justify-between gap-2" data-tone="accent" data-testid="non-github-forge-banner">
      <span class="text-meta">
        Detected {forgeKindLabel(discoveredForge.kind)} remote <code class="font-mono">{discoveredForge.full_path}</code> on <code class="font-mono">{discoveredForge.host}</code>.
      </span>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        onclick={() => (forgeModalOpen = true)}
      >
        Open {forgeKindLabel(discoveredForge.kind)} {forgePrNoun(discoveredForge.kind)}s
      </button>
    </div>
  {/if}
  <!-- The local pipeline's own result. It used to be a full-width banner at
       the top of the page that pushed every listing down and could not be put
       away; it is a card the reader folds up or dismisses when done with it. -->
  {#if ciRunning}
    <div class="p-3 rounded-xl border border-edge bg-surface text-textMuted text-xs">
      Running this repository's CI pipeline locally (type-check, tests, build, fmt, clippy, cargo test)…
    </div>
  {:else if ciError}
    <div class="gp-notice" data-tone="danger" role="alert">{ciError}</div>
  {:else if ciReport}
    <div class="rounded-xl border border-edge bg-surface">
      <div class="flex items-center justify-between gap-3 px-3 pt-3 {ciReportOpen ? 'pb-1' : 'pb-1'}">
        <button
          type="button"
          class="flex min-w-0 items-center gap-2 text-left"
          aria-expanded={ciReportOpen}
          onclick={() => (ciReportOpen = !ciReportOpen)}
          title={ciReportOpen ? "Hide the steps" : "Show the steps"}
        >
          <ChevronRight size={13} class="shrink-0 text-textMuted transition-transform {ciReportOpen ? 'rotate-90' : ''}" />
          <span class="font-medium {ciReport.failed > 0 ? 'text-danger' : 'text-ok'}">
            CI:local {ciLocalVerdict(ciReport)}
          </span>
          <span class="text-meta text-textMuted font-mono">
            {(ciReport.total_duration_ms / 1000).toFixed(1)}s total
          </span>
        </button>
        <button
          type="button"
          class="gp-icon-btn shrink-0"
          aria-label="Dismiss the CI:local report"
          title="Dismiss"
          onclick={() => (ciReport = null)}
        >
          <X size={13} />
        </button>
      </div>
      {#if ciReport.test_scope?.reason}
        <p
          class="mx-3 mb-1 text-meta font-mono leading-snug {ciReport.test_scope.fail_closed
            ? 'text-warn'
            : 'text-textMuted'}"
          title={ciReport.test_scope.reason}
        >
          {#if ciReport.test_scope.fail_closed}
            full suite — {ciReport.test_scope.reason}
          {:else}
            affected: {ciReport.test_scope.test_files.length} test file(s)
            {#if ciReport.test_scope.seeds.length > 0}
              from {ciReport.test_scope.seeds.length} changed path(s)
            {/if}
          {/if}
        </p>
      {/if}
      {#if ciReportOpen}
        <div class="space-y-1 px-3">
          {#each keyedList(ciReport.steps, (step) => step.name) as { item: step, key: renderKey } (renderKey)}
            <details class="group rounded-lg px-2 py-1 hover:bg-surfaceHover/60">
              <summary class="flex cursor-pointer list-none items-center justify-between gap-3">
                <span class="flex min-w-0 items-center gap-2">
                  <span class="{ciStepClass(step.status)} shrink-0 w-14">{step.status}</span>
                  <span class="truncate text-textPrimary">{step.name}</span>
                  <span class="truncate font-mono text-micro text-textMuted hidden @2xl:inline">{step.command}</span>
                </span>
                <span class="shrink-0 text-meta text-textMuted font-mono">{(step.duration_ms / 1000).toFixed(1)}s</span>
              </summary>
              {#if step.detail || step.command}
                <pre class="mt-1 mb-1 ml-16 whitespace-pre-wrap break-all rounded bg-background p-2 text-micro leading-relaxed text-textMuted overflow-x-auto">{step.detail || ""}</pre>
              {/if}
            </details>
          {/each}
        </div>
      {/if}
      <!-- Whether this run became a durable, git-native claim or stayed a
           number on a screen. Both states are stated: a run that was not
           recorded and a run nobody looked at leave the same empty space.
           Outside the fold, because a reader who has put the steps away still
           needs to know which of the two they have. -->
      <div class="mt-3 mx-3 mb-3 text-meta font-mono">
        {#if ciReport.recorded_commit}
          <span class="text-ok" title="Written to refs/notes/gitpulse/verification">
            recorded on {ciReport.recorded_commit.slice(0, 8)}
          </span>
        {:else}
          <span class="text-textMuted" title={ciReport.not_recorded_reason}>
            not recorded — {ciReport.not_recorded_reason || "no reason was given"}
          </span>
        {/if}
        {#if ciReport.signal_error}
          <!-- The task of an agent attempt was not told. Stated apart from the
               note above: the two are separate records and either can fail. -->
          <div class="mt-1 text-warn" role="status" data-testid="ci-signal-error">
            {ciReport.signal_error}
          </div>
        {/if}
      </div>
    </div>
  {/if}

  <!-- A local check, so it sits outside the GitHub branch below: it answers
       with gh missing, signed out or rate limited. -->
  <OutgoingCommitReview />

  <!-- Outside the listing branches below: a pull request pinned while the list
       is still out, or has failed, can be acted on too. -->
  {#if actionNotice || actionError}
    <div
      role={actionError ? "alert" : "status"}
      class="gp-notice flex-col! gap-0!"
      data-tone={actionError ? "danger" : "ok"}
    >
      <!-- Both when both are true: a merge that went through and a reload that
           then failed are two facts, and the error must not hide the first. -->
      {#if actionError && actionNotice}<div>{actionNotice}</div>{/if}
      <div>{actionError ?? actionNotice}</div>
    </div>
  {/if}

  <!-- A pull request the list does not hold, or that was asked for before the
       list was read. Never also open under its row. -->
  {#if $currentRepoPath}
    {@const repoPath = $currentRepoPath}
    <!-- A list of at most one: another number gets a detail of its own, and one
         that is closing keeps its own number while its last read settles. -->
    {#each placement.pin ? [placement.pin] : [] as pin (`${repoPath}:${pin.number}`)}
      <section
        class="gp-card scroll-mt-2 p-3.5 focus-visible:outline-2 focus-visible:outline-accent"
        data-pr-pinned={pin.number}
        aria-label="Pull request #{pin.number}"
        tabindex="-1"
      >
        <div class="flex items-center justify-between gap-3">
          <div class="flex min-w-0 items-center gap-2">
            <GitPullRequest size={14} class="shrink-0 text-accent" />
            <h3 class="gp-label">Pull request #{pin.number}</h3>
            {#if ctx && !ctx.error && !prsStateLoading && !(prState === "open" && ctx.prs_error) && !listedPrs.some((pr) => pr.number === pin.number)}
              <span class="truncate text-meta text-textMuted">Not in the {prState} pull requests listed below</span>
            {/if}
          </div>
          <button
            type="button"
            class="gp-icon-btn shrink-0"
            title="Close"
            aria-label="Close pull request #{pin.number}"
            onclick={() => (placement = closePinnedPullRequest(placement))}
          >
            <X size={14} />
          </button>
        </div>
        {@render prDetail(pin.number, pin.tab, repoPath, true)}
      </section>
    {/each}
  {/if}

  <!-- The workflows read is not waited for: it has its own placeholder in the
       rail, and the pull requests are what most readers came for. -->
  {#if loading && !ctx}
    <div class="space-y-4">
      <Skeleton variant="card" count={2} />
      <div class="space-y-2 pt-2">
        <Skeleton variant="text" count={4} height="2.5rem" />
      </div>
    </div>
  {:else if ctx?.error}
    <div class="gp-notice" data-tone="unknown" role="status">
      <div class="min-w-0 flex-1">
        <div>Couldn't read the remote.</div>
        <div>{ctx.error}</div>
        {#if ctx.html_url}
          <div class="mt-2">
            <button class="text-accent underline" onclick={() => ctx && openExternal(ctx.html_url)}>{ctx.html_url}</button>
          </div>
        {/if}
      </div>
      <button type="button" class="gp-btn shrink-0" data-size="sm" onclick={loadAll} disabled={loading || workflowsLoading}>Try again</button>
    </div>
  {:else if ctx}
    <!-- The snippet below runs after the branch is left behind in the type
         checker's eyes, so it reads the context through this binding. -->
    {@const c = ctx}
    {#if (ctx.warnings?.length ?? 0) > 0}
      <div class="gp-notice flex-col! gap-1!" data-tone="warn">
        {#each ctx.warnings as warning}
          <div>{warning}</div>
        {/each}
      </div>
    {/if}
    <!-- Two columns rather than a five-cell grid. The old layout put the
         listings in one grid whose rows are as tall as their tallest cell, so
         a repository with twenty pull requests left a screen of white space
         beside a three-line releases card — and it separated Workflows from
         the runs they produce by a row. The pull requests, which are what a
         reader acts on, get the wide column; everything about CI sits
         together in the rail. -->
    <div class="grid grid-cols-1 @4xl:grid-cols-3 gap-5 items-start">
      <div class="@4xl:col-span-2 space-y-5 min-w-0">
        <section>
          <div class="flex flex-wrap items-center justify-between gap-2 mb-2">
            <div class="flex items-center gap-2">
              <h3 class="gp-label">{prViewMode === "inbox" && isGitHub ? "Cross-repository PR inbox" : prSectionHeading}</h3>
              {#if isGitHub}
              <div class="gp-segmented" class:gp-liquid-tabs={macos} role="tablist" aria-label="Pull request view" data-testid="pr-view-switcher">
                <button
                  type="button"
                  role="tab"
                  aria-selected={prViewMode === "repo"}
                  data-active={prViewMode === "repo" ? "true" : "false"}
                  class="gp-seg-btn"
                  data-testid="pr-view-repo"
                  onclick={() => (prViewMode = "repo")}
                >
                  {#if macos && prViewMode === "repo"}
                    <span
                      class="gp-liquid-selection gp-gpu"
                      aria-hidden="true"
                      in:receiveSelection={{ key: "pr-view" }}
                      out:sendSelection={{ key: "pr-view" }}
                    ></span>
                  {/if}
                  <span>Repository</span>
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={prViewMode === "inbox"}
                  data-active={prViewMode === "inbox" ? "true" : "false"}
                  class="gp-seg-btn"
                  data-testid="pr-view-inbox"
                  onclick={openCrossRepoInbox}
                >
                  {#if macos && prViewMode === "inbox"}
                    <span
                      class="gp-liquid-selection gp-gpu"
                      aria-hidden="true"
                      in:receiveSelection={{ key: "pr-view" }}
                      out:sendSelection={{ key: "pr-view" }}
                    ></span>
                  {/if}
                  <span>Cross-repository inbox</span>
                </button>
              </div>
              {/if}
            </div>
            <div class="flex items-center gap-2">
              {#if prViewMode === "repo" && prFilterOn && !prSearch}
                <span class="text-meta text-textMuted font-mono">
                  {visiblePrs.length} of {activePrs.length}
                </span>
              {/if}
              {#if prViewMode === "repo" || !isGitHub}
                {#if capabilities.create}
                <button
                  type="button"
                  class="gp-btn flex items-center gap-1"
                  data-size="sm"
                  data-testid="pr-create-toggle"
                  aria-expanded={creatingPr}
                  onclick={() => (creatingPr = !creatingPr)}
                ><Plus size={12} /> New {prNounLower}</button>
                {/if}
              {:else}
                <button
                  type="button"
                  class="gp-btn flex items-center gap-1"
                  data-size="sm"
                  disabled={inboxLoading}
                  onclick={() => void loadCrossRepoInbox(inboxScope)}
                >
                  {#if inboxLoading}
                    <LoaderCircle size={12} class="animate-spin" /> Loading…
                  {:else}
                    Refresh inbox
                  {/if}
                </button>
              {/if}
            </div>
          </div>
          {#if prViewMode === "inbox"}
            <div class="mb-2 flex flex-wrap items-center gap-2" data-testid="cross-repo-inbox">
              <div class="gp-segmented" class:gp-liquid-tabs={macos} role="tablist" aria-label="Cross-repository inbox scope">
                {#each INBOX_SCOPES as scopeOption (scopeOption.id)}
                  <button
                    type="button"
                    role="tab"
                    aria-selected={inboxScope === scopeOption.id}
                    data-active={inboxScope === scopeOption.id ? "true" : "false"}
                    class="gp-seg-btn"
                    data-testid={`inbox-scope-${scopeOption.id}`}
                    onclick={() => selectInboxScope(scopeOption.id)}
                  >
                    {#if macos && inboxScope === scopeOption.id}
                      <span
                        class="gp-liquid-selection gp-gpu"
                        aria-hidden="true"
                        in:receiveSelection={{ key: "inbox-scope" }}
                        out:sendSelection={{ key: "inbox-scope" }}
                      ></span>
                    {/if}
                    <span>{scopeOption.label}</span>
                  </button>
                {/each}
              </div>
              {#if shownInbox}
                <span class="text-meta text-textMuted font-mono">
                  {shownInbox.items.length} PR{shownInbox.items.length === 1 ? "" : "s"}{shownInbox.truncated ? "+" : ""}
                </span>
              {/if}
            </div>

            {#if inboxError}
              <div class="gp-notice mb-2" data-tone="danger" role="alert">{inboxError}</div>
            {/if}

            {#if inboxLoading && !shownInbox}
              <div class="space-y-2" aria-busy="true">
                <Skeleton class="h-16 w-full" />
                <Skeleton class="h-16 w-full" />
              </div>
            {:else if shownInbox?.items.length === 0}
              <EmptyState icon={GitPullRequest} title="No pull requests in this cross-repository view" compact />
            {:else if shownInbox}
              <div class="space-y-2">
                {#each shownInbox.items as item (`${item.repo_slug}#${item.number}`)}
                  {@const itemState = stateFact(item.state, item.is_draft)}
                  {@const localPath = inboxCheckouts.get(item.repo_slug.toLowerCase()) ?? null}
                  <div
                    class="gp-card p-3.5 flex items-start justify-between gap-3 transition-colors hover:border-accent/35"
                    data-testid="inbox-pr-row"
                  >
                    <div class="min-w-0">
                      <div class="flex items-center gap-2 text-textPrimary font-medium flex-wrap">
                        <span class="gp-chip font-mono" data-tone="neutral">{item.repo_slug}</span>
                        <span class="truncate">#{item.number} {item.title}</span>
                        <span class="gp-chip" data-tone={itemState.tone}>{itemState.label}</span>
                      </div>
                      <div class="mt-1 text-meta text-textMuted font-mono">
                        {#if item.author}<span>by {authorName(item.author)}</span>{/if}
                        {#if relativeAge(item.updated_at, clockTick)}
                          <span class="ml-2">updated {relativeAge(item.updated_at, clockTick)}</span>
                        {/if}
                      </div>
                    </div>
                    <div class="flex items-center gap-1 shrink-0">
                      {#if localPath}
                        <button
                          type="button"
                          class="gp-btn"
                          data-size="sm"
                          data-testid="inbox-open-local"
                          onclick={() => void openInboxPrLocally(item, localPath)}
                          title={`Open ${item.repo_slug} #${item.number} in Waylode`}
                        >
                          Open in repository
                        </button>
                      {/if}
                      <button
                        type="button"
                        class="gp-icon-btn"
                        onclick={() => openExternal(item.url)}
                        title="Open on GitHub"
                        aria-label={`Open ${item.repo_slug} #${item.number} on GitHub`}
                      >
                        <ExternalLink size={14} />
                      </button>
                    </div>
                  </div>
                {/each}
              </div>
            {/if}
          {:else}
          {#if creatingPr && capabilities.create && $currentRepoPath}
            <PullRequestCreate
              repoPath={$currentRepoPath}
              repository={repositoryRef(ctx.host, ctx.owner, ctx.repo)}
              {forgeKind}
              {capabilities}
              headBranch={currentBranch}
              unpublished={currentUnpublished}
              remotes={ctx.remotes}
              defaultBase={$repoStore.defaultBranch ?? "main"}
              onCreated={(message) => { creatingPr = false; void reloadThenNotice(message); }}
              onCancel={() => (creatingPr = false)}
            />
          {/if}

          {#if prState === "open" && ctx.prs_error && activePrs.length > 0}
            <!-- The rows below are the last good read, kept on purpose. -->
            <div class="gp-notice mb-2!" data-tone="warn" role="status" data-testid="pr-list-stale">
              {failure("refresh", "the pull requests", ctx.prs_error)}
              Showing the last list that was read{prsReadAt === null ? "" : `, ${relativeAge(new Date(prsReadAt).toISOString(), clockTick)}`}.
            </div>
          {/if}

          <!-- Median rather than mean: one PR left open for a year should not
               become the headline number for the queue. Drafts are excluded
               because they are not waiting on anyone. -->
          {#if prState === "open" && activePrs.length > 0}
            <div class="mb-2 text-meta text-textMuted font-mono flex flex-wrap gap-x-3">
              <span title="Median time the {velocity.considered} non-draft pull requests in the loaded slice have been open">
                median open {formatAge(velocity.medianOpenHours)}
              </span>
              <span title="Median time from opening to the first submitted review, across pull requests that have one">
                median to first review {formatAge(velocity.medianFirstReviewHours)}
              </span>
              <span title="Longest-open non-draft pull request in the loaded slice">
                oldest {formatAge(velocity.oldestOpenHours)}
              </span>
              {#if prsHasNext}
                <span class="text-warn" title="Queue velocity and facet counts cover only the currently loaded pull request slice">
                  {#if prsTotalCount !== null}
                    Based on {activePrs.length} of {prsTotalCount} open PRs
                  {:else}
                    Based on {activePrs.length} loaded open PRs
                  {/if}
                </span>
              {/if}
            </div>
          {/if}

          {#if isGitHub && prState === "open" && ctx.pull_requests.length > 0 && $currentRepoPath}
            <div class="mb-3" data-testid="repo-merge-queue-orchestration">
              {#key $currentRepoPath}
                <PrOrchestrationPanel
                  repoPath={$currentRepoPath}
                  baseRef={ctx.pull_requests[0]?.base_ref ?? $repoStore.defaultBranch ?? null}
                  sharedPrOrder={prOrder}
                  sharedPrOrderLoading={prOrderLoading}
                  sharedPrOrderError={prOrderError}
                  onRefreshPrOrder={loadPrOrder}
                  onExecuted={(message, executedRepo) => {
                    if ($repoStore.currentPath !== executedRepo) return;
                    void reloadThenNotice(message);
                  }}
                />
              {/key}
            </div>
          {/if}

          <!-- The state tabs and the filter box stay when nothing is listed: a
               number typed here opens a pull request no page has loaded. -->
          <div class="mb-2 flex flex-wrap items-center gap-2">
            <div
              class="gp-segmented"
              class:gp-liquid-tabs={macos}
              role="tablist"
              aria-label="Pull request state"
              data-testid="pr-state-tabs"
            >
              {#each PR_STATES as candidateState (candidateState)}
                <button
                  type="button"
                  role="tab"
                  aria-selected={prState === candidateState}
                  data-active={prState === candidateState ? "true" : "false"}
                  data-testid={`pr-state-${candidateState}`}
                  class="gp-seg-btn"
                  onclick={() => void selectPrState(candidateState)}
                >
                  {#if macos && prState === candidateState}
                    <span
                      class="gp-liquid-selection gp-gpu"
                      aria-hidden="true"
                      in:receiveSelection={{ key: "pr-state" }}
                      out:sendSelection={{ key: "pr-state" }}
                    ></span>
                  {/if}
                  <span>{PR_STATE_LABELS[candidateState]}</span>
                </button>
              {/each}
            </div>
            <!-- The queue's own counts, as the way into it. "4 awaiting
                 review" used to be a number the reader then had to go find.
                 They describe a queue, so only the open listing has them. -->
            {#if prState === "open" && activePrs.length > 0 && !prSearch}
              <div
                class="gp-segmented"
                class:gp-liquid-tabs={macos}
                role="tablist"
                aria-label="Pull request filter"
                title={prsHasNext
                  ? prsTotalCount !== null
                    ? `Facet counts based on ${activePrs.length} of ${prsTotalCount} open PRs`
                    : `Facet counts based on ${activePrs.length} loaded open PRs`
                  : undefined}
              >
                {#each PR_FACETS as candidate (candidate)}
                  <button
                    type="button"
                    role="tab"
                    aria-selected={prFacet === candidate}
                    data-active={prFacet === candidate ? "true" : "false"}
                    disabled={candidate !== "all" && prCounts[candidate] === 0}
                    onclick={() => (prFacet = candidate)}
                    class="gp-seg-btn disabled:opacity-40 disabled:cursor-default"
                  >
                    {#if macos && prFacet === candidate}
                      <span
                        class="gp-liquid-selection gp-gpu"
                        aria-hidden="true"
                        in:receiveSelection={{ key: "pr-facet" }}
                        out:sendSelection={{ key: "pr-facet" }}
                      ></span>
                    {/if}
                    <span>{PR_FACET_LABELS[candidate]}<span class="ml-1 font-mono text-micro opacity-70">{prCounts[candidate]}</span></span>
                  </button>
                {/each}
              </div>
              <div class="gp-segmented" role="group" aria-label="Sort pull requests" data-testid="pr-sort-control">
                {#each PR_SORT_ORDERS as candidate (candidate)}
                  <button
                    type="button"
                    aria-pressed={prSort === candidate}
                    data-active={prSort === candidate ? "true" : "false"}
                    onclick={() => (prSort = candidate)}
                    class="gp-seg-btn"
                    data-testid={`pr-sort-${candidate}`}
                  >
                    <span>{PR_SORT_LABELS[candidate]}</span>
                  </button>
                {/each}
              </div>
              <button
                type="button"
                class="gp-btn flex items-center gap-1"
                data-size="sm"
                aria-pressed={groupByStack}
                data-active={groupByStack ? "true" : "false"}
                data-testid="pr-group-stack-toggle"
                title={ctx?.prs_truncated
                  ? "Group stacked pull requests by base/head branch (unloaded PRs remain flat)"
                  : "Group stacked pull requests by base/head branch"}
                onclick={() => (groupByStack = !groupByStack)}
              >
                <Layers size={12} />
                <span>Group by stack</span>
              </button>
            {/if}
            <label class="relative flex-1 min-w-44">
              <Search size={12} class="absolute left-2.5 top-1/2 -translate-y-1/2 text-textMuted pointer-events-none" />
              <input
                bind:this={prFilterInput}
                class="gp-field w-full pl-7!"
                type="search"
                placeholder="Filter by #number, title, branch, author:, label:, or @me"
                aria-label="Filter pull requests"
                bind:value={prQuery}
                onkeydown={(e) => {
                  if (e.key === "Enter" && directLookupAvailable) {
                    e.preventDefault();
                    openDirectPrLookup();
                  } else if (e.key === "Enter" && prSearchOffered) {
                    e.preventDefault();
                    void searchPrs();
                  }
                }}
              />
            </label>
            {#if capabilities.view_detail && directLookupAvailable && directLookupNumber !== null}
              <button
                type="button"
                class="gp-btn border-accent/35 text-accent"
                data-size="sm"
                onclick={openDirectPrLookup}
              >
                Open {forgeKind === "git_lab" ? "MR" : "PR"} #{directLookupNumber}
              </button>
            {/if}
            {#if prSearchOffered}
              <button
                type="button"
                class="gp-btn flex items-center gap-1"
                data-size="sm"
                disabled={prSearching}
                title={`Search all ${prState} pull requests on GitHub. Qualifiers such as author:, label:, review-requested:@me and is:merged work.`}
                onclick={() => void searchPrs()}
              >
                {#if prSearching}
                  <LoaderCircle size={12} class="animate-spin" /> Searching…
                {:else}
                  <Search size={12} /> Search GitHub
                {/if}
              </button>
            {/if}
            {#if prFilterOn}
              <button type="button" class="gp-btn" data-size="sm" onclick={clearPrFilter}>
                Clear
              </button>
            {/if}
          </div>

          <div
            class="mb-2 flex flex-wrap items-center gap-1.5"
            data-testid="pr-me-presets"
            role="group"
            aria-label="Quick pull request presets"
          >
            {#each prPresets as preset (preset.id)}
              {@const activePreset = hasPrPreset(preset.query)}
              <button
                type="button"
                class="gp-chip cursor-pointer"
                data-tone={activePreset ? "accent" : "neutral"}
                aria-pressed={activePreset}
                data-testid={`pr-preset-${preset.id}`}
                onclick={() => togglePrPreset(preset.query)}
              >
                {preset.label}
              </button>
            {/each}
            <span class="ml-auto text-micro text-textMuted font-mono hidden @xl:inline">
              j/k move · Enter open · / filter · Esc close
            </span>
          </div>

          {#if prSearchError && prQuery.trim() !== ""}
            <div class="gp-notice mb-2" data-tone="danger" role="status">{prSearchError}</div>
          {/if}
          {#if prSearch && listedPrs.length > 0}
            <p class="mb-2 text-meta text-textMuted" role="status">
              {#if prSearch.truncated}
                GitHub found more than {listedPrs.length} {prState} pull requests. The first {listedPrs.length} are shown; narrow the search to see others.
              {:else}
                GitHub found {listedPrs.length} {prState} pull request{listedPrs.length === 1 ? "" : "s"}.
              {/if}
            </p>
          {/if}

          {#if prSearch && listedPrs.length === 0}
            <EmptyState
              icon={Search}
              title="No {prState} pull request on GitHub matches this search"
              compact
              action={{ label: "Clear search", onClick: clearPrFilter }}
            />
          {:else if prsStateLoading && listedPrs.length === 0}
            <div class="space-y-2" aria-busy="true">
              <Skeleton class="h-16 w-full" />
              <Skeleton class="h-16 w-full" />
            </div>
          {:else if prState === "open" && ctx.prs_error && listedPrs.length === 0}
            <div class="gp-notice" data-tone="unknown" role="status">
              Pull request listing unavailable: {ctx.prs_error}
            </div>
          {:else if prsPageError && listedPrs.length === 0}
            <div class="gp-notice" data-tone="unknown" role="status">
              {prsPageError}
            </div>
          {:else if listedPrs.length === 0 && !prsHasNext}
            <EmptyState icon={GitPullRequest} title="No {prState} pull requests" compact />
          {:else if listedPrs.length === 0}
            <EmptyState icon={GitPullRequest} title="No {prState} pull requests shown" compact />
          {:else}
            {#if prsNarrowedToNothing}
              <!-- A filter matching nothing is not a repository with no open
                   pull requests, and must not borrow its wording. -->
              <EmptyState
                icon={Search}
                title="No pull request matches this filter"
                hint="{activePrs.length} {prState} pull requests are loaded.{directLookupAvailable && directLookupNumber !== null ? ` Open PR #${directLookupNumber} directly to inspect it.` : ''}{prSearchOffered && !directLookupAvailable ? ' Search GitHub to look past them.' : ''}"
                compact
                action={directLookupAvailable && directLookupNumber !== null
                  ? { label: `Open PR #${directLookupNumber}`, onClick: openDirectPrLookup }
                  : { label: "Clear filter", onClick: clearPrFilter }}
              />
            {:else}
              <div class="space-y-2">
                {#each displayPrRows as row (row.pr.number)}
                  {@const pr = row.pr}
                  {@const orderEntry = orderByPr.get(pr.number) ?? null}
                  {@const rowTriage = cachedTriageFor($currentRepoPath, pr)}
                  {@const rowRisk = rowTriage?.deterministic_risk ?? "unknown"}
                  {@const rowReview = reviewFact(pr)}
                  {@const checksBadge = checksFact(pr)}
                  {@const rowOpen = placement.row?.number === pr.number && placement.pin?.number !== pr.number}
                  {@const rowFocused = focusedPrNumber === pr.number}
                  <div
                    class="gp-card scroll-mt-2 p-3.5 transition-colors hover:border-accent/35 focus-visible:outline-2 focus-visible:outline-accent {rowFocused ? 'border-accent/65' : ''}"
                    style:margin-left={row.depth > 0 ? `${Math.min(row.depth, 4) * 1.25}rem` : undefined}
                    data-pr-row={pr.number}
                    data-focused={rowFocused ? "true" : undefined}
                    data-stack-depth={row.depth}
                    role="group"
                    aria-label="{prNoun} #{pr.number}"
                    tabindex="-1"
                    onfocusin={() => (focusedPrNumber = pr.number)}
                  >
                  <div class="flex items-start justify-between gap-3">
                    <div class="min-w-0">
                      <div class="flex items-center gap-2 text-textPrimary font-medium flex-wrap">
                        <GitPullRequest size={14} class="text-accent shrink-0" />
                        {#if capabilities.view_detail}
                          <button
                            type="button"
                            class="min-w-0 truncate text-left hover:text-accent"
                            aria-expanded={rowOpen}
                            data-tip-pr={pr.number}
                            data-tip-pr-repo={$currentRepoPath}
                            onclick={() => togglePr(pr.number)}
                          >#{pr.number} {pr.title}</button>
                        {:else}
                          <span class="min-w-0 truncate text-left">#{pr.number} {pr.title}</span>
                        {/if}
                        {#if groupByStack && row.stackSize > 1}
                          <span
                            class="gp-chip font-mono"
                            data-tone="accent"
                            data-testid="pr-row-stack-pos"
                            title={row.parentNumber !== null ? `Stacked on #${row.parentNumber}` : "Stack root pull request"}
                          >
                            stack {row.stackPosition}/{row.stackSize}{#if row.parentNumber !== null} · ↳ #{row.parentNumber}{/if}
                          </span>
                        {/if}
                        {#if pr.is_draft}
                          <span class="gp-chip" data-tone={stateFact(pr.state, true).tone}>{stateFact(pr.state, true).label}</span>
                        {/if}
                        {#if isForkPr(pr)}
                          <span class="gp-chip" data-tone="warn" title={FORK_CHIP_TITLE}>fork</span>
                        {/if}
                        <span class="gp-chip" data-tone={checksBadge.tone} data-testid="pr-row-checks">{checksBadge.label}</span>
                        {#if rowReview}
                          <span class="gp-chip" data-tone={rowReview.tone} data-testid="pr-row-review">{rowReview.label}</span>
                        {/if}
                        {#if pr.labels && pr.labels.length > 0}
                          {#each pr.labels.slice(0, 4) as label (label)}
                            <span class="gp-chip" data-tone="neutral" data-testid="pr-row-label">{label}</span>
                          {/each}
                        {/if}
                        {#if prState === "open"}
                          <span
                            class="gp-chip"
                            data-tone={triageRiskTone(rowRisk)}
                            data-testid="pr-row-risk"
                            title={rowTriage?.reasons?.join(" ") || "Local diff unavailable; open PR details to inspect."}
                          >
                            {rowRisk} risk
                          </span>
                          {#if (rowTriage?.stack_conflict_prs ?? 0) > 0}
                            <span
                              class="gp-chip"
                              data-tone="warn"
                              data-testid="pr-row-stack-conflict"
                              title={`Overlaps with ${rowTriage?.stack_conflict_prs} locally fetched PR(s) across ${rowTriage?.stack_conflict_files} file(s)`}
                            >
                              {rowTriage?.stack_conflict_prs} stack overlap
                            </span>
                          {/if}
                          <FreshnessBadge freshness={prHeadFreshness($freshnessStore.byRevision, pr)} />
                        {/if}
                        {#if orderEntry}
                          <span
                            class="gp-chip"
                            data-tone={orderEntry.conflicts_with.length > 0 || orderEntry.in_cycle ? "warn" : "neutral"}
                            data-testid="pr-order-rank"
                            title="Recommended position in the merge order: {orderEntry.rank} of {prOrder?.order.length ?? 0}"
                          >
                            merge order {orderEntry.rank}
                          </span>
                          {#if orderEntry.depends_on.length > 0}
                            <span
                              class="gp-chip"
                              data-tone="warn"
                              data-testid="pr-order-deps"
                              title="Merges after the pull requests it depends on"
                            >
                              after {@render prRefs(orderEntry.depends_on)}
                            </span>
                          {/if}
                          {#if orderEntry.conflicts_with.length > 0}
                            <span
                              class="gp-chip"
                              data-tone="danger"
                              data-testid="pr-order-conflicts"
                              title="Changes the same files in ways that conflict"
                            >
                              conflicts with {@render prRefs(orderEntry.conflicts_with)}
                            </span>
                          {/if}
                          {#if orderEntry.in_cycle}
                            <span class="gp-chip" data-tone="danger" data-testid="pr-order-cycle">cycle</span>
                          {/if}
                        {/if}
                      </div>
                      <div class="mt-1 text-meta text-textMuted font-mono">
                        <span class="[overflow-wrap:anywhere]">{prHeadLabel(pr)} → {pr.base_ref}</span>
                        {#if pr.author}<span class="ml-2">by {authorName(pr.author)}</span>{/if}
                        {#if pr.changed_files !== undefined && pr.changed_files > 0}
                          <span class="ml-2 tabular-nums" data-testid="pr-row-size">
                            <span class="text-ok">+{pr.additions ?? 0}</span>
                            <span class="text-danger">−{pr.deletions ?? 0}</span>
                            in {pr.changed_files} file{pr.changed_files === 1 ? "" : "s"}
                          </span>
                        {/if}
                        <span class="ml-2" title="{prState === "open" ? "Open for" : "Opened"} {formatAge(openHours(pr, velocityNow))}{prState === "open" ? "" : " ago"}">
                          {prState === "open" ? "open" : "opened"} {formatAge(openHours(pr, velocityNow))}{prState === "open" ? "" : " ago"}
                        </span>
                        {#if relativeAge(pr.updated_at, clockTick)}
                          <span class="ml-2">updated {relativeAge(pr.updated_at, clockTick)}</span>
                        {/if}
                        <!-- How long the first review took. What it decided is the chip's. -->
                        {#if hoursToFirstReview(pr) !== null}
                          <span class="ml-2" title="First review came {formatAge(hoursToFirstReview(pr))} after opening">
                            first review +{formatAge(hoursToFirstReview(pr))}
                          </span>
                        {:else if prState === "open" && !pr.is_draft}
                          <span class="ml-2" title="No review submitted yet">no review yet</span>
                        {/if}
                      </div>
                    </div>
                    <div class="flex items-center gap-1 shrink-0">
                      {#if capabilities.view_detail}
                      <button
                        type="button"
                        onclick={() => togglePr(pr.number)}
                        class="gp-icon-btn hover:text-accent"
                        aria-expanded={rowOpen}
                        title={rowOpen ? "Hide details" : "Details, review and merge"}
                        aria-label={`${rowOpen ? "Hide" : "Show"} details for ${prNounLower} #${pr.number}`}
                      >
                        {#if rowOpen}<ChevronDown size={14} />{:else}<ChevronRight size={14} />{/if}
                      </button>
                      {/if}
                      {#if isGitHub}
                      <button
                        type="button"
                        onclick={() => void openPrWorktree(pr.number)}
                        disabled={prActionsLocked}
                        class="gp-icon-btn hover:text-accent disabled:opacity-40 disabled:cursor-not-allowed"
                        title={openingWorktree.has(pr.number) ? "Opening worktree…" : "Open in new worktree"}
                        aria-label={openingWorktree.has(pr.number) ? `Opening pull request #${pr.number} in a worktree` : `Open pull request #${pr.number} in a new worktree`}
                      >
                        <FolderGit2 size={14} />
                      </button>
                      <button
                        type="button"
                        onclick={() => void checkoutPr(pr.number)}
                        disabled={prActionsLocked}
                        class="gp-icon-btn hover:text-accent disabled:opacity-40 disabled:cursor-not-allowed"
                        title={checkingOut.has(pr.number) ? "Checking out…" : "Checkout in place"}
                        aria-label={checkingOut.has(pr.number) ? `Checking out PR #${pr.number}` : `Checkout pull request #${pr.number} in place`}
                      >
                        <GitBranch size={14} />
                      </button>
                      {/if}
                      <button
                        type="button"
                        onclick={() => openExternal(pr.url)}
                        class="gp-icon-btn"
                        title="Open on {forgeKindLabel(forgeKind)}"
                        aria-label={`Open ${prNoun} #${pr.number} on ${forgeKindLabel(forgeKind)}`}
                      >
                        <ExternalLink size={14} />
                      </button>
                    </div>
                  </div>
                  {#if rowOpen && placement.row && $currentRepoPath}
                    {@render prDetail(pr.number, placement.row.tab, $currentRepoPath, false)}
                  {/if}
                  </div>
                {/each}
              </div>
            {/if}
            {#if !prSearch && (prsHasNext || prsExtraPagesLoaded)}
              <div class="mt-3 flex flex-wrap items-center justify-between gap-2 text-meta text-textMuted">
                <span>
                  {#if prsTotalCount !== null}
                    Showing {activePrs.length} of {prsTotalCount} {prState} pull requests
                  {:else}
                    Showing {activePrs.length} {prState} pull requests
                  {/if}
                </span>
                {#if prsHasNext && prsCursor !== null}
                  <button
                    type="button"
                    class="gp-btn flex items-center gap-1.5"
                    data-size="sm"
                    disabled={prsPageLoading || prsStateLoading || loading}
                    onclick={() => void loadMorePrs()}
                  >
                    {#if prsPageLoading}
                      <LoaderCircle size={12} class="animate-spin" />
                      Loading…
                    {:else}
                      Load {PR_PAGE_SIZE} more
                    {/if}
                  </button>
                {/if}
              </div>
            {/if}
            {#if prsPageError}
              <div class="gp-notice mt-2" data-tone="danger" role="status">
                {prsPageError}
              </div>
            {/if}
          {/if}
          {/if}
        </section>

        <section>
          <div class="flex items-center justify-between gap-3 mb-2">
            <h3 class="gp-label">Open issues</h3>
            {#if ctx.issues.length > 3}
              <label class="relative w-48">
                <Search size={12} class="absolute left-2.5 top-1/2 -translate-y-1/2 text-textMuted pointer-events-none" />
                <input
                  class="gp-field w-full pl-7!" data-size="sm"
                  type="search"
                  placeholder="Filter issues"
                  aria-label="Filter issues"
                  bind:value={issueQuery}
                />
              </label>
            {/if}
          </div>
          <IssueTaskActions issues={ctx.issues} onReported={() => void loadAll()}>
            {#snippet children(rowAction)}
          {#if c.issues_error}
            <div class="gp-notice" data-tone="unknown" role="status">
              Issue listing unavailable: {c.issues_error}
            </div>
          {:else if c.issues.length === 0 && !c.issues_truncated}
            <EmptyState icon={CircleDot} title="No open issues" compact />
          {:else if c.issues.length === 0}
            <EmptyState icon={CircleDot} title="No open issues shown" compact />
          {:else if issuesNarrowedToNothing}
            <EmptyState
              icon={Search}
              title="No issue matches this filter"
              hint="{c.issues.length} open issues are loaded."
              compact
              action={{ label: "Clear filter", onClick: () => (issueQuery = "") }}
            />
          {:else}
            <div class="grid gap-2 @2xl:grid-cols-2">
              {#each visibleIssues as issue (issue.number)}
                <div class="gp-card p-3.5 flex items-start justify-between gap-3 transition-colors hover:border-accent/35">
                  <div class="min-w-0">
                    <div class="flex items-center gap-2 text-textPrimary font-medium flex-wrap">
                      <CircleDot size={14} class="text-accent shrink-0" />
                      <span class="truncate">#{issue.number} {issue.title}</span>
                    </div>
                    <div class="mt-1 text-meta text-textMuted font-mono">
                      {issue.author || "unknown author"}
                      {#if relativeAge(issue.updated_at, clockTick)}
                        · updated {relativeAge(issue.updated_at, clockTick)}
                      {/if}
                      {#if issue.labels.length > 0}
                        · {issue.labels.slice(0, 4).join(", ")}
                      {/if}
                    </div>
                  </div>
                  <div class="flex items-center gap-1.5 shrink-0">
                    {@render rowAction(issue)}
                    <button
                      type="button"
                      onclick={() => openExternal(issue.url)}
                      class="gp-icon-btn shrink-0"
                      title="Open on GitHub"
                      aria-label={`Open issue #${issue.number} on GitHub`}
                    >
                      <ExternalLink size={14} />
                    </button>
                  </div>
                </div>
              {/each}
            </div>
          {/if}
          {#if c.issues_truncated}
            <div class="mt-2 text-warn text-meta">Showing {c.issues.length} issues; more open issues exist. This is not complete coverage.</div>
          {/if}
            {/snippet}
          </IssueTaskActions>
        </section>
      </div>

      <!-- The CI rail: what can be dispatched, what it produced, and what was
           shipped. Workflows and their runs used to sit a grid row apart. -->
      <div class="space-y-5 min-w-0">
        <section>
          <h3 class="gp-label mb-2">Workflows</h3>
          {#if workflowNotice}
            <div class="gp-notice mb-2!" data-tone="warn" role="status" data-testid="workflow-target">{workflowNotice}</div>
          {/if}
          {#if workflows?.error}
            <div class="gp-notice" data-tone="unknown" role="status">
              Workflow listing unavailable: {workflows.error}
            </div>
          {:else if !workflows}
            {#if workflowsLoading}
              <Skeleton variant="text" count={2} height="2.5rem" />
            {:else}
              <EmptyState icon={Workflow} title="No Actions workflows" compact />
            {/if}
          {:else if workflows.workflows.length === 0}
            <EmptyState icon={Workflow} title="No Actions workflows" compact />
          {:else}
            <div class="flex items-center gap-2 mb-2">
              <input
                class="gp-field flex-1 min-w-0"
                placeholder="branch or tag (dispatch ref)"
                bind:value={dispatchRef}
                aria-label="Dispatch ref"
              />
            </div>
            <div class={compactWfRows ? "space-y-1" : "space-y-2"}>
              {#each visibleWfs as wf (wf.id)}
                <!-- The compact row tightens padding and leading only. The
                     path stays on screen at every density because it is the
                     dispatch selector and the only thing that tells two
                     workflows with the same `name:` apart. -->
                <div class="{compactWfRows ? 'px-2.5 py-1.5 rounded-xl' : 'p-3 rounded-2xl'} bg-surface border border-edge shadow-card flex items-start justify-between gap-3 transition-colors hover:border-accent/35">
                  <div class="min-w-0">
                    <div class="flex items-center gap-2 text-textPrimary font-medium flex-wrap {compactWfRows ? 'text-sm leading-tight' : ''}">
                      <Workflow size={14} class="text-accent shrink-0" />
                      <span class="truncate">{wf.name}</span>
                      <span class="gp-chip" data-tone={isWorkflowDispatchable(wf.state) ? "ok" : "neutral"}>
                        {workflowStateLabel(wf.state)}
                      </span>
                    </div>
                    <div class="{compactWfRows ? 'mt-0 leading-tight' : 'mt-1'} text-meta text-textMuted font-mono truncate">{wf.path}</div>
                  </div>
                  <button
                    type="button"
                    onclick={() => void triggerWorkflow(wf)}
                    disabled={!isWorkflowDispatchable(wf.state) || triggering || busyRunAction !== null}
                    class="gp-icon-btn hover:text-accent disabled:opacity-40 disabled:cursor-not-allowed shrink-0"
                    title={isWorkflowDispatchable(wf.state)
                      ? `Dispatch ${wf.name} at ${dispatchRef.trim() || "<ref>"}`
                      : "Only active workflows can be dispatched"}
                    aria-label={isWorkflowDispatchable(wf.state)
                      ? `Dispatch ${wf.name} at ${dispatchRef.trim() || "<ref>"}`
                      : `Workflow ${wf.name} cannot be dispatched`}
                  >
                    <Play size={14} />
                  </button>
                </div>
              {/each}
            </div>
            <!-- Reports the fetched count, which is what this control can
                 actually reveal. Whether the backend capped the listing is a
                 separate fact, and the notice below still states it. -->
            <ListPreviewToggle
              class="mt-2"
              total={workflows.workflows.length}
              noun="workflows"
              bind:expanded={workflowsExpanded}
            />
            {#if workflows.truncated}
              <div class="mt-2 text-warn text-meta">Showing {workflows.workflows.length} workflows; more exist.</div>
            {/if}
          {/if}
        </section>

        <!-- Deploys sit in the CI rail beside the workflows and releases that
             produce them, rather than in a section of their own: a Firebase
             section would be empty for every repository that does not deploy
             to Firebase, which is the shape the Insights registry already
             records as a mistake.

             Above the runs and releases, not below them, because those two are
             the rail's long listings and this is the only one that is a
             destination. It used to sit last, which on a repository with
             twenty runs and ten releases meant a section that loads fine was
             unreachable without scrolling past everything that does not need
             reading. Both listings now preview, and this sits above them
             anyway: a reader who expands one should not lose their deploys. -->
        <!-- `$currentRepoPath`, never `$repoStore.currentPath`: a member read
             passed as a prop is not memoized, so every child effect reading
             the prop would re-run on each repoStore publish. -->
        <FirebasePanel repoPath={$currentRepoPath} active={panelActive} />

        <section>
          <div class="flex items-center justify-between gap-2 mb-2">
            <h3 class="gp-label">Workflow runs</h3>
            {#if $repoStore.currentBranch && runs.length > 0}
              <button
                type="button"
                class="gp-chip cursor-pointer"
                data-tone={runsThisBranch ? "accent" : "neutral"}
                aria-pressed={runsThisBranch}
                onclick={() => (runsThisBranch = !runsThisBranch)}
                title="Only runs whose head branch is {$repoStore.currentBranch}"
              >
                this branch
              </button>
            {/if}
          </div>
          {#if workflowNotice}
            <div class="gp-notice mb-2!" data-tone="warn" role="status" data-testid="run-target">{workflowNotice}</div>
          {/if}
          {#if failureNotice}
            <!-- Something went red while we were watching. Dismissible, and
                 never auto-cleared: a notice that disappears on the next poll
                 is one nobody standing up from their desk will ever see. -->
            <div
              class="gp-notice mb-2! justify-between"
              data-tone="danger"
              role="status"
            >
              <span class="min-w-0 wrap-break-word">
                Failed while watching: {failureNotice}
              </span>
              <button
                type="button"
                class="gp-btn shrink-0"
                data-size="sm"
                onclick={() => (failureNotice = null)}
              >
                Dismiss
              </button>
            </div>
          {/if}
          <!--
            Gated on the same list it measures, not on `runs`.

            `DeliveryTimeline` documents an empty `rows` with `checked: true`
            as a real, measured absence, and says so on screen: "No runs
            recorded for this repository." Gating on the unfiltered `runs`
            while measuring `visibleRuns` hands it a filter artifact instead —
            with runs fetched but none on this branch it would claim none were
            recorded, directly above the truthful "No run on this branch" that
            counts them. The filter case already has its own empty state, with
            an action to clear the filter, so let that one speak alone.
          -->
          {#if visibleRuns.length > 0}
            <div class="mb-2 min-w-0">
              <DeliveryTimeline
                title="Run duration and outcome"
                rows={runRows}
                now={timelineNow}
                checked={runsChecked}
                truncated={runsTruncated}
                error={runsError}
                sampleNoun="runs"
                live={liveState}
                onRescan={() => void loadAll()}
              />
            </div>
          {/if}
          {#if ctx.runs_error && runs.length === 0}
            <div class="gp-notice" data-tone="unknown" role="status">
              Run listing unavailable: {ctx.runs_error}
            </div>
          {:else if runs.length === 0}
            <EmptyState icon={Play} title="No recent Actions runs" compact />
          {:else if visibleRuns.length === 0}
            <EmptyState
              icon={Play}
              title="No run on this branch"
              hint="{runs.length} recent runs are loaded, none of them for {checkedOutBranch}."
              compact
              action={{ label: "Show all runs", onClick: () => (runsThisBranch = false) }}
            />
          {:else}
            <div class={compactRunRows ? "space-y-1" : "space-y-2"}>
              {#each previewedRuns as run (run.id)}
                <div class="{compactRunRows ? 'px-2.5 py-1.5 rounded-xl' : 'p-3 rounded-2xl'} bg-surface border border-edge shadow-card transition-colors hover:border-accent/35">
                  <div class="flex items-start justify-between gap-3">
                  <div class="min-w-0">
                    <div class="flex items-center gap-2 text-textPrimary font-medium {compactRunRows ? 'text-sm leading-tight' : ''}">
                      <Play size={14} class="text-accent shrink-0" />
                      <span class="truncate">{run.title || run.name}</span>
                    </div>
                    <div class="{compactRunRows ? 'mt-0 leading-tight' : 'mt-1'} text-meta text-textMuted font-mono">
                      {run.name}
                      {#if run.head_branch}
                        · {run.head_branch}
                      {/if}
                      {#if relativeAge(run.created_at, clockTick)}
                        · {relativeAge(run.created_at, clockTick)}
                      {/if}
                      <span class="{ciClass(runLabel(run))} ml-2">{runLabel(run)}</span>
                    </div>
                  </div>
                  <div class="flex items-center gap-1 shrink-0">
                    {#if run.outcome === "failed"}
                      <button
                        type="button"
                        class="gp-btn"
                        data-size="sm"
                        data-testid="run-failure-toggle"
                        aria-expanded={openFailedRunId === run.id}
                        aria-label={`${openFailedRunId === run.id ? "Hide" : "Show"} what failed in ${run.title || run.name}`}
                        onclick={() => (openFailedRunId = openFailedRunId === run.id ? null : run.id)}
                      >{openFailedRunId === run.id ? "Hide" : "What failed"}</button>
                    {/if}
                    {#if canCancelRun(run)}
                      <button
                        type="button"
                        onclick={() => void cancelRun(run)}
                        disabled={busyRunAction !== null || triggering}
                        class="gp-icon-btn" data-tone="danger"
                        title={busyRunAction === `cancel:${run.id}` ? "Canceling…" : "Cancel run"}
                        aria-label={busyRunAction === `cancel:${run.id}` ? `Canceling run ${run.title || run.name}` : `Cancel run ${run.title || run.name}`}
                      >
                        <Square size={13} />
                      </button>
                    {:else if canRerunRun(run)}
                      <button
                        type="button"
                        onclick={() => void rerunRun(run)}
                        disabled={busyRunAction !== null || triggering}
                        class="gp-icon-btn hover:text-accent disabled:opacity-40 disabled:cursor-not-allowed"
                        title={busyRunAction === `rerun:${run.id}` ? "Re-running…" : "Re-run workflow"}
                        aria-label={busyRunAction === `rerun:${run.id}` ? `Re-running run ${run.title || run.name}` : `Re-run workflow ${run.title || run.name}`}
                      >
                        <RotateCcw size={13} />
                      </button>
                    {/if}
                    <button
                      type="button"
                      onclick={() => openExternal(run.url)}
                      class="gp-icon-btn"
                      title="Open workflow run"
                      aria-label={`Open workflow run ${run.title || run.name}`}
                    >
                      <ExternalLink size={14} />
                    </button>
                  </div>
                  </div>
                  {#if run.outcome === "failed" && openFailedRunId === run.id && $currentRepoPath}
                    <RunFailureDetail
                      repoPath={$currentRepoPath}
                      runId={run.id}
                      workflowName={run.name}
                      branch={run.head_branch}
                      headSha={run.head_sha}
                    />
                  {/if}
                </div>
              {/each}
            </div>
            <!-- Counts what this control can actually reveal: the runs left
                 after the branch filter, not everything fetched. Whether the
                 backend withheld older runs is a separate fact, and the
                 notice below still states it. -->
            <ListPreviewToggle
              class="mt-2"
              total={visibleRuns.length}
              noun="runs"
              bind:expanded={runsExpanded}
            />
          {/if}
          {#if runsTruncated}
            <div class="mt-2 text-warn text-meta">Showing the {runs.length} most recent runs; older runs exist.</div>
          {/if}
        </section>

        <section>
          <div class="flex items-center justify-between gap-2 mb-2">
            <div class="flex items-center gap-2">
              <h3 class="gp-label">Releases</h3>
              {#if (ctx.releases?.length ?? 0) > 0}
                <span class="gp-chip" data-kind="count" data-tone="neutral">{ctx.releases.length}</span>
              {/if}
            </div>
            {#if (ctx.releases?.length ?? 0) > 0}
              <button
                type="button"
                class="gp-chip cursor-pointer"
                data-tone={latestReleaseOnly ? "accent" : "neutral"}
                aria-pressed={latestReleaseOnly}
                onclick={() => (latestReleaseOnly = !latestReleaseOnly)}
                title="Only releases marked latest"
              >
                latest only
              </button>
            {/if}
          </div>
          {#if ctx.releases_error}
            <div class="gp-notice" data-tone="unknown" role="status">
              Release listing unavailable: {ctx.releases_error}
            </div>
          {:else if !ctx.releases || ctx.releases.length === 0}
            <EmptyState icon={Tag} title="No releases found" compact />
          {:else if releasesNarrowedToNothing}
            <EmptyState
              icon={Tag}
              title="No latest release found"
              hint="{ctx.releases.length} releases are loaded, none of them marked latest."
              compact
              action={{ label: "Show all releases", onClick: () => (latestReleaseOnly = false) }}
            />
          {:else}
            <div class="space-y-2">
              {#each visibleReleases as release, i (`${release.tag_name || release.name || "release"}#${i}`)}
                <div class="gp-card p-3 flex items-start justify-between gap-3 transition-colors hover:border-accent/35">
                  <div class="min-w-0 flex-1">
                    <div class="flex items-center gap-2 text-textPrimary font-medium flex-wrap">
                      <Tag size={14} class="text-accent shrink-0" />
                      {#if release.tag_name}
                        <span class="font-mono text-accent">{release.tag_name}</span>
                      {/if}
                      {#if release.name && release.name !== release.tag_name}
                        <span class="truncate">{release.name}</span>
                      {/if}
                      {#if release.is_latest}
                        <span class="gp-chip" data-tone="ok">latest</span>
                      {/if}
                      {#if release.is_prerelease}
                        <span class="gp-chip" data-tone="warn">pre-release</span>
                      {/if}
                      {#if release.is_draft}
                        <span class="gp-chip" data-tone="neutral">draft</span>
                      {/if}
                    </div>
                    {#if release.published_at || release.created_at}
                      <div class="mt-1 text-meta text-textMuted">
                        {formatReleaseDate(release.published_at || release.created_at)}
                      </div>
                    {/if}
                  </div>
                  {#if release.url}
                    <button
                      type="button"
                      onclick={() => openExternal(release.url)}
                      class="gp-icon-btn shrink-0"
                      title="Open release on GitHub"
                      aria-label={`Open release ${release.tag_name || release.name} on GitHub`}
                    >
                      <ExternalLink size={14} />
                    </button>
                  {/if}
                </div>
              {/each}
            </div>
            {#if ctx.releases_truncated}
              <div class="mt-2 text-warn text-meta">Showing {ctx.releases.length} releases; more releases exist.</div>
            {/if}
          {/if}
          <ReleasePublish
            releases={ctx.releases ?? []}
            runs={runs}
            onPublished={(message) => void reloadThenNotice(message)}
          />
        </section>
      </div>
    </div>
  {/if}
  </PageBody>
  {#if forgeModalMounted}
    {#key $currentRepoPath ?? ""}
      <LazyMount
        load={loadForgeImportModal}
        name="Forge & Trackers"
        props={{
          isOpen: forgeModalOpen,
          initialTab: "forge",
          onClose: () => (forgeModalOpen = false),
        }}
      />
    {/key}
  {/if}
</div>
