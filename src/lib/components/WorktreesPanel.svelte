<script module lang="ts">
  import type { MountLoader } from "./LazyMount.svelte";
  /**
   * The create-worktree form and the Land Queue report each load as their own
   * chunk: imported eagerly they would push `main` over the 640 KB production
   * limit. Module scope, because LazyMount keys its cache on the loader's identity.
   */
  const loadCreateWorktreeModal: MountLoader = () => import("./CreateWorktreeModal.svelte");
  const loadWorktreeLandReportModal: MountLoader = () => import("./WorktreeLandReportModal.svelte");
  const loadWorktreeSetupModal: MountLoader = () => import("./WorktreeSetupModal.svelte");
</script>

<script lang="ts">
  import { untrack } from "svelte";
  import { describeError } from "../ui/copy/describeFailure";
  import Checkbox from "./Checkbox.svelte";
  import ErrorNotice from "./ErrorNotice.svelte";
  import ListPreviewToggle from "./ListPreviewToggle.svelte";
  import Skeleton from "./Skeleton.svelte";
  import LazyMount from "./LazyMount.svelte";
  import { LIST_PREVIEW_ROWS, previewSlice } from "../ui/previewList";
  import { worktreeSetupNotices, type WorktreeInfo, type WorktreeRouteInfo } from "../branches/types";
  import { toastStore } from "../stores/toastStore";
  import type { TaskLeasesView, TaskScope } from "../tasks/types";
  import { loadWorktreeTasks } from "../tasks/bindings";
  import { loadTaskScopes } from "../tasks/scopes";
  import { invoke } from "../ipc/invoke";
  import { reportPanelError } from "../diagnostics/report";
  import { currentRepoPath, repoStore, type MutationOutcome, type MutationTarget } from "../stores/repoStore";
  import { repoScope } from "../repos/repoScope.svelte";
  import { reportFailure } from "../stores/mutationOutcome";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import {
    FolderGit2,
    Plus,
    Trash,
    ExternalLink,
    Lock,
    LockOpen,
    Sparkles,
    Eraser,
    TriangleAlert,
    GitMerge,
    GitFork,
    Globe,
    RefreshCw,
    ChevronLeft,
    ChevronRight,
    Layers,
    LoaderCircle,
    X,
    Play,
    SlidersHorizontal,
  } from "@lucide/svelte";
  import {
    launchWorktreeRunAction,
    notifyWorktreeSetupNotices,
    worktreeSetupRequests,
    type WorktreeSetupTab,
  } from "../worktrees/setupRequests";
  import {
    buildBatchMergeLanes,
    dirtyReviewQueue,
    eligibleLandWorktrees,
    stepReviewQueue,
    summarizeBatchResult,
    worktreeScanSummary,
  } from "../worktrees/reviewQueue";
  import type { WorktreeMergeBatchResult } from "../workbench/attemptWorktree";
  import { openExternal } from "../desktop/openExternal";
  import { isSurfaceShortcutEligible } from "../ui/shortcutGuards";
  import { KEYMAP_ACTION_EVENT, keymapStore } from "../stores/keymapStore";
  import { agentKind, agentKindLabel, agentSessionSlug, isAgentWorktree, isGitPulseLane } from "../work/agentWorktree";
  import { isCaseInsensitiveFs, sameRepo } from "../repos/paths";
  import { trustExtended } from "../repos/trustExtension";
  import { listAllLiveRuns, type TaskRun } from "../workbench/client";
  import { liveRunIn } from "../workbench/liveRun";
  import { squashesByDefault } from "../workbench/attemptBranch";
  import { MERGE_MODES } from "../branches/mergeSelection";
  import { runStateLabel } from "../workbench/taskHandoff";
  import { openTaskForRun } from "../workbench/taskOpen";
  import { hostedClaude, resolveClaudeForkSource, resolveTranscriptAnswer } from "../terminal/hostedClaude";
  import { checkTranscripts } from "../terminal/transcripts";
  import { terminalLaunchRequests } from "../terminal/launchRequests";


  let worktrees = $state<WorktreeInfo[]>([]);
  /**
   * DevCouncil state for this repository, and which worktree is bound to what.
   *
   * A worktree stops being a directory and becomes a task in flight once it is
   * bound: every mutation inside it is then judged against that task's planned
   * files rather than against no plan at all.
   */
  let taskView = $state<TaskLeasesView | null>(null);
  let bindings = $state<Record<string, string | null>>({});
  /**
   * Why a worktree's binding could not be read, keyed by path. A row listed
   * here is neither bound nor unbound: it says so rather than passing for
   * unbound, which is a different safety posture (no planned-files fence).
   */
  let bindingErrors = $state<Record<string, string>>({});
  /** Why the task store itself could not be read; null when it was, or was never asked. */
  let taskStateError = $state<string | null>(null);
  /** Declared scope per bound task, for the planned-file summary. */
  let scopes = $state<Record<string, TaskScope>>({});
  let isLoading = $state(false);
  let error = $state<string | null>(null);
  let removeConfirmPath = $state<string | null>(null);
  let removingPath = $state<string | null>(null);
  // The create form and the Land Queue report live in their own lazily mounted
  // modals; each is mounted on first use and stays mounted afterwards.
  let showCreateModal = $state(false);
  let createModalMounted = $state(false);
  let showLandReport = $state(false);
  let landReportMounted = $state(false);
  // Offered after a non-forced removal of a scanned clean worktree failed in
  // its `pre_remove` hook: a forced removal reports the hook failure and still
  // removes the checkout. Never offered for an unscanned worktree.
  let forceRemoveFallback = $state<{ path: string; target: MutationTarget; error: string } | null>(null);
  // The Worktree Setup modal (lifecycle scripts, run action and
  // `.worktreeinclude`), and the row whose run script is starting.
  let setupModalOpen = $state(false);
  let setupModalTab = $state<WorktreeSetupTab>("scripts");
  let runningWorktreePath = $state<string | null>(null);

  function launchCreateModal() {
    createModalMounted = true;
    showCreateModal = true;
  }

  function launchLandReport() {
    landReportMounted = true;
    showLandReport = true;
  }
  function showWorktreeSetup(tab: WorktreeSetupTab = "scripts") {
    setupModalTab = tab;
    setupModalOpen = true;
  }

  // A "Review hooks" toast action (or any other caller) asks for Worktree
  // Setup by repository; only the panel showing that repository answers.
  $effect(() => {
    const req = $worktreeSetupRequests;
    const repo = $currentRepoPath;
    if (!req || !repo) return;
    if (!sameRepo(req.repoPath, repo, { caseInsensitive: isCaseInsensitiveFs() })) return;
    untrack(() => {
      showWorktreeSetup(req.tab);
      worktreeSetupRequests.close();
    });
  });

  async function runWorktree(wt: WorktreeInfo) {
    const repo = $repoStore.currentPath;
    if (!repo || runningWorktreePath === wt.path) return;
    const epoch = tabScope.epoch;
    runningWorktreePath = wt.path;
    try {
      await launchWorktreeRunAction(repo, wt.path, wt.name);
    } finally {
      if (tabScope.isCurrent(epoch) && runningWorktreePath === wt.path) runningWorktreePath = null;
    }
  }
  let mergeConfirmPath = $state<string | null>(null);
  let mergingPath = $state<string | null>(null);
  /** Whether the armed merge lands as one commit; set when the confirm is armed, changeable until it is pressed. */
  let mergeSquash = $state(false);
  /**
   * The repository each armed confirm was raised in, captured on the first
   * click. The second click runs there or is refused: it never lands on
   * whichever repository is in front by then.
   */
  let removeTarget: MutationTarget | null = null;
  let mergeTarget: MutationTarget | null = null;
  let forkConfirmPath = $state<string | null>(null);
  let forkingPath = $state<string | null>(null);
  let forkTarget: MutationTarget | null = null;
  /** Rows with a lock or unlock in flight: reactive so the lock button disables while IPC runs. */
  let lockingPaths = $state<Set<string>>(new Set());
  let isPruning = $state(false);
  let syncingPaths = $state<Set<string>>(new Set());
  let aiSummaries = $state<Record<string, string>>({});
  let loadingSummaries = $state<Record<string, boolean>>({});
  let batchSelected = $state<Set<string>>(new Set());
  let batchRemoveWorktrees = $state(true);
  let batchVerifyInScratch = $state(true);
  let batchBusy = $state(false);
  let batchActiveCount = $state(0);
  let batchConfirm = $state(false);
  let batchConfirmTimer: ReturnType<typeof setTimeout> | null = null;
  /** Latest Land Queue result per repository path, preserved even when `eligibleLand` clears. */
  let batchResultsByRepo = $state<Record<string, WorktreeMergeBatchResult>>({});
  let expandedWorktrees = $state(false);
  let inflight: AsyncGuard | null = null;

  const activeBatchResult = $derived(
    $currentRepoPath ? (batchResultsByRepo[$currentRepoPath] ?? null) : null,
  );
  const activeBatchSummary = $derived(
    activeBatchResult ? summarizeBatchResult(activeBatchResult) : null,
  );

  function disarmBatchConfirm() {
    if (batchConfirmTimer !== null) {
      clearTimeout(batchConfirmTimer);
      batchConfirmTimer = null;
    }
    batchConfirm = false;
  }

  function dismissBatchResult() {
    const repo = $currentRepoPath;
    showLandReport = false;
    if (!repo || !(repo in batchResultsByRepo)) return;
    const { [repo]: _, ...rest } = batchResultsByRepo;
    batchResultsByRepo = rest;
  }

  const dirtyQueue = $derived(dirtyReviewQueue(worktrees));
  const dirtyQueueIndex = $derived(
    dirtyQueue.findIndex(
      (wt) => $currentRepoPath !== null && sameRepo(wt.path, $currentRepoPath, { caseInsensitive: isCaseInsensitiveFs() }),
    ),
  );
  const eligibleLand = $derived(eligibleLandWorktrees(worktrees));
  const scanSummary = $derived(worktreeScanSummary(worktrees));
  /**
   * Live task attempts, read once per load when this repository has a
   * GitPulse task worktree (the host's own attempt worktrees), so its row can say
   * which task it is and what its agent is doing — and open that task. Not a
   * poll: the panel reloads on the same triggers it always did.
   */
  let liveRuns = $state<TaskRun[]>([]);

  function clearArmedConfirms() {
    removeConfirmPath = null;
    removeTarget = null;
    mergeConfirmPath = null;
    mergeTarget = null;
    forkConfirmPath = null;
    forkTarget = null;
  }

  // Load trigger keyed on the real dependencies: the active repository and
  // its hydration epoch, both compared by value, so the store's other
  // publishes (every ~6s poll tick) neither cancel a load in flight nor disarm
  // the row-delete confirm. Extending trust widens what every row here can
  // report, and the offer that does it lives above the branch list rather
  // than in this panel — so the grant arrives as an announcement, and a new
  // count is a reason to reload for the same repository and generation.
  const generation = $derived($repoStore.generation);
  // The open tabs alone, a field store that notifies only when the list is replaced.
  const openTabsStore = repoStore.openTabs;
  $effect(() => {
    void $currentRepoPath;
    void generation;
    void $trustExtended;
    untrack(() => void load());
    return () => {
      // A load that outlives its repo/generation must not apply: the next
      // effect run (or unmount) cancels it here, and load() re-checks below.
      inflight?.cancel();
      // Disarm any pending confirmations; they must not leak across repos.
      clearArmedConfirms();
      removingPath = null;
      mergingPath = null;
      forkingPath = null;
      disarmBatchConfirm();
    };
  });

  /**
   * Mounted once per window, so a tab switch re-points the store and nothing
   * else. The list above is the previous repository's until `load()` answers,
   * and the effect that starts it deliberately leaves the list alone on a
   * same-repository reload (a refresh must not blank it) — so the repository
   * change itself is what clears the rows, the task bindings, summaries, modal
   * visibility and any error. It runs before the DOM updates, so the old
   * repository's worktrees are never painted under the new one's name. The
   * create modal resets its own form and hooks consent on the same switch.
   */
  const tabScope = repoScope(
    () => $currentRepoPath,
    (path) => {
      inflight?.cancel();
      worktrees = [];
      taskView = null;
      bindings = {};
      bindingErrors = {};
      taskStateError = null;
      scopes = {};
      liveRuns = [];
      aiSummaries = {};
      loadingSummaries = {};
      error = null;
      isLoading = path !== null;
      showCreateModal = false;
      showLandReport = false;
      clearArmedConfirms();
      removingPath = null;
      mergingPath = null;
      setupModalOpen = false;
      runningWorktreePath = null;
      forkingPath = null;
      lockingPaths = new Set();
      syncingPaths = new Set();
      isPruning = false;
      batchSelected = new Set();
      disarmBatchConfirm();
      batchBusy = false;
      batchActiveCount = 0;
      expandedWorktrees = false;
    },
  );

  async function load() {
    const repo = $repoStore.currentPath;
    if (!repo) return;
    inflight?.cancel();
    const guard = createAsyncGuard();
    inflight = guard;
    isLoading = true;
    error = null;
    try {
      // The rows render diff stats, divergence from the default branch and dev-server
      // routes, which only the full scan measures; a listing that does not
      // ask is the cheap one.
      const next = await invoke<WorktreeInfo[]>("cmd_list_worktrees", { repoPath: repo, depth: "full" });
      if (!guard.isLive()) return;
      worktrees = next;
      await Promise.all([loadTaskState(repo, next, guard), loadLaneRuns(next, guard)]);
    } catch (err: unknown) {
      if (!guard.isLive()) return;
      error = reportPanelError("worktrees", err);
    } finally {
      if (guard.isLive()) isLoading = false;
    }
  }

  /**
   * Loads DevCouncil leases and each worktree's binding.
   *
   * Deliberately non-fatal: most repositories have no DevCouncil store, and
   * that is not an error. A failure here leaves the worktree list intact and
   * the panel's own job still works. It is not silent, though: a store or a
   * binding that could not be read says "task state unavailable" on the rows
   * it concerns, because a bound worktree that looks unbound reads as
   * unfenced.
   */
  async function loadTaskState(repo: string, list: WorktreeInfo[], guard: AsyncGuard) {
    try {
      const view = await invoke<TaskLeasesView>("cmd_task_view", { repoPath: repo });
      if (!guard.isLive()) return;
      taskView = view;
      taskStateError = null;
      const reads = await loadWorktreeTasks(invoke, repo, list.map((wt) => wt.path));
      if (!guard.isLive()) return;
      // Each read stands on its own: one failing marks its row and no other.
      const resolved: Record<string, string | null> = {};
      const unread: Record<string, string> = {};
      for (const read of reads) {
        if (read.ok) resolved[read.path] = read.taskId;
        else unread[read.path] = read.detail;
      }
      bindings = resolved;
      bindingErrors = unread;

      // The declared scope of each bound task, so a row can say how much this
      // worktree is authorised to touch. Fetched only for tasks actually bound
      // here — the store may hold hundreds.
      const wanted = Object.values(resolved).filter((t): t is string => !!t);
      const loaded = await loadTaskScopes(invoke, repo, wanted);
      if (!guard.isLive()) return;
      scopes = loaded;
    } catch (err: unknown) {
      if (!guard.isLive()) return;
      // Reported to diagnostics, not to the panel's error banner: task state is
      // an enrichment, and losing it must not read as "the worktrees failed".
      // Each row still says its task state is unavailable.
      taskStateError = reportPanelError("worktrees", err);
      taskView = null;
    }
  }

  /**
   * The live attempts GitPulse's own task worktrees belong to. Read only when
   * one is listed; a failed read is an enrichment lost, reported to
   * diagnostics, and the rows fall back to naming the worktree kind.
   */
  async function loadLaneRuns(list: WorktreeInfo[], guard: AsyncGuard) {
    if (!list.some((wt) => isGitPulseLane(agentKind(wt.path)))) {
      liveRuns = [];
      return;
    }
    try {
      const { runs } = await listAllLiveRuns();
      if (!guard.isLive()) return;
      liveRuns = runs;
    } catch (err: unknown) {
      if (!guard.isLive()) return;
      reportPanelError("worktrees", err);
      liveRuns = [];
    }
  }

  async function showLaneTask(run: TaskRun) {
    try {
      await openTaskForRun(run.id);
    } catch (err: unknown) {
      error = `That worktree's task couldn't be opened: ${reportPanelError("worktrees", err)}`;
    }
  }

  /** Active leases keyed by task, for the lease badge. */
  const leaseFor = $derived((taskId: string | null) =>
    taskId ? (taskView?.leases.find((l) => l.task_id === taskId) ?? null) : null,
  );

  async function bindTask(wt: WorktreeInfo, taskId: string) {
    const repo = $repoStore.currentPath;
    if (!repo) return;
    const epoch = tabScope.epoch;
    try {
      await invoke<number>("cmd_bind_worktree_task", {
        repoPath: repo,
        worktreePath: wt.path,
        taskId,
      });
      if (!tabScope.isCurrent(epoch)) return;
      bindings = { ...bindings, [wt.path]: taskId };
    } catch (err: unknown) {
      const message = reportPanelError("worktrees", err);
      if (tabScope.isCurrent(epoch)) error = message;
    }
  }

  async function unbindTask(wt: WorktreeInfo) {
    const repo = $repoStore.currentPath;
    if (!repo) return;
    const epoch = tabScope.epoch;
    try {
      await invoke<number>("cmd_unbind_worktree_task", {
        repoPath: repo,
        worktreePath: wt.path,
      });
      if (!tabScope.isCurrent(epoch)) return;
      bindings = { ...bindings, [wt.path]: null };
    } catch (err: unknown) {
      const message = reportPanelError("worktrees", err);
      if (tabScope.isCurrent(epoch)) error = message;
    }
  }

  /**
   * Says why a mutation did not run or did not finish. A refusal (the
   * repository changed) is a toast; any other failure is the panel's inline
   * error, once: the store was told the panel reports it (`handled`), so it is
   * not also an error banner.
   */
  function showFailure(outcome: MutationOutcome, what: string, epoch: number) {
    if (outcome.ok) return;
    if (outcome.refused) {
      reportFailure(outcome, what);
      return;
    }
    const message = reportPanelError("worktrees", outcome.cause ?? outcome.error);
    // The inline error belongs to the repository on screen. After a switch it
    // would be dropped with the old rows, and the store was told not to file a
    // banner, so a toast is the only place the failure can still be said.
    if (tabScope.isCurrent(epoch)) error = message;
    else toastStore.error(`${what}: ${message}`);
  }

  function withPath(set: Set<string>, path: string, present: boolean): Set<string> {
    const next = new Set(set);
    if (present) next.add(path);
    else next.delete(path);
    return next;
  }

  async function toggleLock(wt: WorktreeInfo) {
    const target = repoStore.captureTarget();
    if (!target || lockingPaths.has(wt.path)) return;
    const epoch = tabScope.epoch;
    lockingPaths = withPath(lockingPaths, wt.path, true);
    try {
      const outcome = wt.is_locked
        ? await repoStore.unlockWorktree(wt.path, target, true)
        : await repoStore.lockWorktree(wt.path, target, true);
      if (!outcome.ok) return showFailure(outcome, wt.is_locked ? "Couldn't unlock the worktree" : "Couldn't lock the worktree", epoch);
      // `load()` reads the ACTIVE repository; after a switch that is not the
      // one this lock was for, and the new one has just loaded itself.
      if (!tabScope.isCurrent(epoch)) return;
      await load();
    } finally {
      if (tabScope.isCurrent(epoch)) lockingPaths = withPath(lockingPaths, wt.path, false);
    }
  }

  async function prune() {
    // The repository the click was made in, held across the queue.
    const target = repoStore.captureTarget();
    if (!target || isPruning) return;
    const epoch = tabScope.epoch;
    isPruning = true;
    try {
      const outcome = await repoStore.pruneWorktrees(target);
      if (!reportFailure(outcome, "Couldn't prune worktrees")) return;
      toastStore.success("Pruned stale worktree metadata.");
      // `load()` reads the ACTIVE repository; after a switch that is not the
      // one this prune was for.
      if (!tabScope.isCurrent(epoch)) return;
      await load();
    } finally {
      if (tabScope.isCurrent(epoch)) isPruning = false;
    }
  }

  function armRemove(wt: WorktreeInfo) {
    if (removingPath !== null) return;
    if (removeConfirmPath === wt.path) {
      cancelRemove();
      return;
    }
    const armed = repoStore.captureTarget();
    if (!armed) return;
    clearArmedConfirms();
    removeTarget = armed;
    removeConfirmPath = wt.path;
  }

  function cancelRemove() {
    if (removingPath !== null) return;
    removeConfirmPath = null;
    removeTarget = null;
  }

  async function remove(wt: WorktreeInfo) {
    if (removingPath !== null || removeConfirmPath !== wt.path) return;
    const targetPath = wt.path;
    const target = removeTarget;
    removeTarget = null;
    if (!target) return;
    const epoch = tabScope.epoch;
    removingPath = targetPath;
    // --force destroys uncommitted work. An unscanned worktree (null) is
    // not a verified-clean one: never force-remove it. A scanned dirty
    // tree is force-removed only after the armed confirm named the cost.
    const force = typeof wt.dirty_files === "number" && wt.dirty_files > 0;
    forceRemoveFallback = null;
    try {
      // The trust check can itself fail (the path is no longer a repository): said, not thrown away.
      let trusted: string | null;
      try {
        trusted = await repoStore.trustRepo(targetPath);
      } catch (cause) {
        return showFailure({ ok: false, cause, error: describeError(cause, "worktrees") }, "Couldn't remove the worktree", epoch);
      }
      if (!trusted) return;
      // The trust prompt can sit open while the reader goes elsewhere: the
      // removal runs only in the repository whose row was confirmed, and says so
      // when that is no longer in front.
      if (!repoStore.targetIsActive(target)) {
        toastStore.error("Couldn't remove the worktree. The repository changed while it was waiting; nothing was run.");
        return;
      }
      const outcome = await repoStore.removeWorktree(targetPath, force, target, true);
      if (!outcome.ok) {
        // Only a failed `pre_remove` hook on a scanned clean worktree offers the
        // forced fallback; an unscanned worktree is never force-removed.
        const failure = outcome.error ?? "";
        if (!force && wt.dirty_files === 0 && failure.includes("Hook 'pre_remove'")) {
          forceRemoveFallback = { path: targetPath, target, error: failure };
        }
        return showFailure(outcome, "Couldn't remove the worktree", epoch);
      }
      // The worktree is gone; files that could not be deleted after it are a notice, not a failure.
      notifyWorktreeSetupNotices(outcome.output ?? {}, "remove", target.path);
      // T-F09: a tab on the removed directory is stranded on a deleted path,
      // active or not. Only the active one used to close; a background tab
      // stayed open, held a tab slot, and was re-reported by every workspace
      // sync. Closing the active one activates a surviving neighbor.
      const stranded = $repoStore.openTabs.find((tab) => tab.path === targetPath);
      if (stranded) await repoStore.closeTab(stranded.id);
      if (!repoStore.targetIsActive(target)) return;
      await load();
    } finally {
      if (tabScope.isCurrent(epoch)) {
        removingPath = null;
        if (removeConfirmPath === targetPath) removeConfirmPath = null;
      }
    }
  }

  function open(wt: WorktreeInfo) {
    void repoStore.openRepo(wt.path);
  }

  async function forceRemoveFailedWorktree() {
    const pending = forceRemoveFallback;
    if (!pending) return;
    const epoch = tabScope.epoch;
    forceRemoveFallback = null;
    if (!repoStore.targetIsActive(pending.target)) return;
    error = null;
    const outcome = await repoStore.removeWorktree(pending.path, true, pending.target, true);
    if (!outcome.ok) return showFailure(outcome, "Couldn't force-remove the worktree", epoch);
    notifyWorktreeSetupNotices(outcome.output ?? {}, "remove", pending.target.path);
    const stranded = $repoStore.openTabs.find((tab) => tab.path === pending.path);
    if (stranded) await repoStore.closeTab(stranded.id);
    if (!repoStore.targetIsActive(pending.target)) return;
    await load();
  }

  function armFork(wt: WorktreeInfo) {
    if (forkingPath !== null) return;
    if (forkConfirmPath === wt.path) {
      cancelFork();
      return;
    }
    const armed = repoStore.captureTarget();
    if (!armed) return;
    clearArmedConfirms();
    forkTarget = armed;
    forkConfirmPath = wt.path;
  }

  function cancelFork() {
    if (forkingPath !== null) return;
    forkConfirmPath = null;
    forkTarget = null;
  }

  async function forkLane(wt: WorktreeInfo) {
    if (forkingPath !== null || forkConfirmPath !== wt.path) return;
    const target = forkTarget;
    forkTarget = null;
    if (!target) return;
    const epoch = tabScope.epoch;
    forkingPath = wt.path;
    error = null;
    try {
      let trusted: string | null;
      try {
        trusted = await repoStore.trustRepo(wt.path);
      } catch (cause) {
        return showFailure({ ok: false, cause, error: describeError(cause, "worktrees") }, "Couldn't fork the worktree", epoch);
      }
      if (!trusted) return;
      if (!repoStore.targetIsActive(target)) {
        toastStore.error("Couldn't fork the worktree. The repository changed while it was waiting; nothing was run.");
        return;
      }
      const outcome = await repoStore.addWorktree(
        {
          targetPath: "",
          newBranch: null,
          startPoint: null,
          detach: false,
          // The create form's options live in its own modal now; a fork takes
          // the safe defaults (shared caches, seeded index, no repository hooks).
          cowCaches: true,
          runHooks: false,
          seedDevmap: true,
          zeroCopyDevmap: false,
          forkFrom: wt.path,
        },
        target,
        true,
      );
      if (!outcome.ok || !outcome.output) {
        return showFailure(outcome, "Couldn't fork the worktree", epoch);
      }
      const created = outcome.output;
      for (const notice of worktreeSetupNotices(created, "create")) toastStore.warning(notice);
      if (tabScope.isCurrent(epoch)) await load();
      try {
        const forkTrusted = await repoStore.trustRepo(created.path);
        if (!forkTrusted) return;
      } catch (cause) {
        toastStore.warning(`Fork created at ${created.path}, but trust check failed: ${describeError(cause, "worktrees")}`);
        return;
      }
      const pathOpts = { caseInsensitive: isCaseInsensitiveFs() };
      const { sessionId: sourceSessionId, mode: resumeMode } = resolveClaudeForkSource(
        hostedClaude,
        wt.path,
        created.source_session_id,
        pathOpts,
      );

      let readyPath: string | null = null;
      const opened = await repoStore.openRepo(created.path, {
        activate: true,
        onReady: (path) => {
          readyPath = path;
        },
      });
      const activeForkPath = opened ? (readyPath ?? created.path) : null;
      if (!activeForkPath) {
        toastStore.warning(`Forked worktree at ${created.path}, but its repository tab couldn't open.`);
        return;
      }
      if (!sourceSessionId) {
        toastStore.success(`Forked ${wt.name} into ${created.path}`);
        return;
      }
      const answers = await checkTranscripts([sourceSessionId]);
      const answer = answers.get(sourceSessionId) ?? {
        state: "unknown" as const,
        reason: "Waylode did not get an answer for it.",
      };
      const checked = resolveTranscriptAnswer(hostedClaude, sourceSessionId, "claude", answer);
      if (!checked.offer) {
        toastStore.warning(checked.note ?? "Forked worktree, but the source Claude transcript could not be verified.");
        return;
      }
      repoStore.setTerminalOpen(true);
      try {
        await terminalLaunchRequests.request(activeForkPath, "claude", undefined, undefined, {
          resume: { sessionId: checked.offer, mode: resumeMode, fork: true },
          name: `${wt.name} (forked)`,
        });
      } catch (launchCause) {
        toastStore.warning(`Forked worktree opened, but Claude session fork didn't launch: ${describeError(launchCause, "terminal")}`);
      }
    } finally {
      if (tabScope.isCurrent(epoch)) {
        forkingPath = null;
        if (forkConfirmPath === wt.path) forkConfirmPath = null;
      }
    }
  }

  /** Whether this worktree is the currently active repository checkout. */
  const isActiveWorktree = $derived((wt: WorktreeInfo) =>
    $currentRepoPath !== null && sameRepo($currentRepoPath, wt.path, { caseInsensitive: isCaseInsensitiveFs() }),
  );

  /**
   * Whether a tab is already open on this worktree. `openRepo` focuses that
   * tab rather than opening another, so the control has to say which of the
   * two it will do. Compared the way the tab strip compares paths.
   */
  const hasOpenTab = $derived((wt: WorktreeInfo) =>
    $repoStore.openTabs.some((tab) => sameRepo(tab.path, wt.path, { caseInsensitive: isCaseInsensitiveFs() })),
  );

  /** Nothing to list but the main checkout: the panel explains instead. */
  const onlyMain = $derived(
    !isLoading && !error && worktrees.length > 0 && worktrees.every((wt) => wt.is_main),
  );

  function armMerge(wt: WorktreeInfo) {
    if (mergingPath !== null) return;
    if (mergeConfirmPath === wt.path) {
      cancelMerge();
      return;
    }
    const armed = repoStore.captureTarget();
    if (!armed) return;
    clearArmedConfirms();
    mergeTarget = armed;
    mergeConfirmPath = wt.path;
    mergeSquash = squashesByDefault(wt.branch);
  }

  function cancelMerge() {
    if (mergingPath !== null) return;
    mergeConfirmPath = null;
    mergeTarget = null;
  }

  async function mergeTeardown(wt: WorktreeInfo) {
    if (mergingPath !== null || mergeConfirmPath !== wt.path) return;
    const target = mergeTarget;
    mergeTarget = null;
    // The choice the confirmed row was showing. `mergeSquash` belongs to
    // whichever row is armed, and arming another while the trust check below is
    // out would change what this row sends.
    const squash = mergeSquash;
    if (!target) return;
    const epoch = tabScope.epoch;
    mergingPath = wt.path;
    error = null;
    try {
      let trusted: string | null;
      try {
        trusted = await repoStore.trustRepo(wt.path);
      } catch (cause) {
        return showFailure({ ok: false, cause, error: describeError(cause, "worktrees") }, "Couldn't merge the worktree", epoch);
      }
      if (!trusted) return;
      // The trust prompt can sit open while the reader goes elsewhere. The
      // merge is the destructive one: it runs only in the repository whose
      // row was confirmed, and says so when that is no longer in front.
      if (!repoStore.targetIsActive(target)) {
        toastStore.error("Couldn't merge the worktree. The repository changed while it was waiting; nothing was run.");
        return;
      }
      const outcome = await repoStore.worktreeMergeTeardown(
        {
          worktreePath: wt.path,
          targetBranch: null,
          squash,
          // The commit this row showed: the host merges nothing if the branch moved since.
          expectedTip: wt.head,
        },
        target,
        true,
      );
      if (!outcome.ok) return showFailure(outcome, "Couldn't merge the worktree", epoch);
      const merged = outcome.output;
      if (!merged) {
        // The host answered without saying what it did: never read as a clean
        // merge, never silent, and the rows are reloaded to show what is there.
        showFailure({ ok: false, error: "The host did not report what the merge did; check the worktree list." }, "Couldn't confirm the merge", epoch);
        if (tabScope.isCurrent(epoch)) await load();
        return;
      }
      // The merge landed: a cleanup that did not finish is a notice below, not a failure.
      for (const notice of worktreeSetupNotices(merged, "merge")) toastStore.warning(notice);
      // The teardown removed the directory: a tab on it is stranded whether
      // or not it is the active one (T-F09, same as remove()). A worktree
      // that is still there keeps its tab.
      const stranded = merged.worktree_removed ? $repoStore.openTabs.find((tab) => tab.path === wt.path) : undefined;
      if (stranded) await repoStore.closeTab(stranded.id);
      if (!repoStore.targetIsActive(target)) return;
      await load();
    } finally {
      if (tabScope.isCurrent(epoch)) {
        mergingPath = null;
        if (mergeConfirmPath === wt.path) mergeConfirmPath = null;
      }
    }
  }

  async function fetchAiSummary(wt: WorktreeInfo) {
    const repo = $repoStore.currentPath;
    if (!repo) return;
    const epoch = tabScope.epoch;
    loadingSummaries = { ...loadingSummaries, [wt.path]: true };
    try {
      const summary = await invoke<string>("cmd_worktree_ai_summary", {
        repoPath: repo,
        worktreePath: wt.path,
        branch: wt.branch ?? null,
      });
      if (!tabScope.isCurrent(epoch)) return;
      aiSummaries = { ...aiSummaries, [wt.path]: summary };
    } catch (err: unknown) {
      if (!tabScope.isCurrent(epoch)) return;
      error = reportPanelError("worktrees", err);
    } finally {
      if (tabScope.isCurrent(epoch)) loadingSummaries = { ...loadingSummaries, [wt.path]: false };
    }
  }

  async function syncCowCaches(wt: WorktreeInfo) {
    const target = repoStore.captureTarget();
    if (!target || syncingPaths.has(wt.path)) return;
    const epoch = tabScope.epoch;
    syncingPaths = withPath(syncingPaths, wt.path, true);
    try {
      const outcome = await repoStore.worktreeCowSync(wt.path, target);
      if (!reportFailure(outcome, "Couldn't sync the build cache")) return;
      toastStore.success(`Synced build cache for ${wt.name}.`);
      if (!tabScope.isCurrent(epoch)) return;
      await load();
    } finally {
      if (tabScope.isCurrent(epoch)) syncingPaths = withPath(syncingPaths, wt.path, false);
    }
  }

  async function refreshRoutes(wt: WorktreeInfo) {
    try {
      const routes = await invoke<WorktreeRouteInfo[]>("cmd_worktree_routes", {
        worktreePath: wt.path,
        branch: wt.branch ?? null,
      });
      wt.active_routes = routes;
    } catch {
      // best-effort discovery
    }
  }

  async function openRoute(wt: WorktreeInfo, url: string) {
    try {
      await openExternal(url);
      void refreshRoutes(wt);
    } catch (err: unknown) {
      error = reportPanelError("worktrees", err);
    }
  }

  async function stepDirtyWorktree(delta: 1 | -1) {
    const next = stepReviewQueue(dirtyQueue, $currentRepoPath, delta);
    if (!next) {
      toastStore.info("No dirty worktrees in review queue.");
      return;
    }
    const opened = await repoStore.openRepo(next.path);
    if (opened) {
      void repoStore.previewUncommitted(next.path);
    }
  }

  function toggleBatchSelect(path: string, checked: boolean) {
    const next = new Set(batchSelected);
    if (checked) next.add(path);
    else next.delete(path);
    batchSelected = next;
    disarmBatchConfirm();
  }

  async function runBatchLand() {
    if (batchBusy || batchSelected.size === 0) return;
    if (!batchConfirm) {
      batchConfirm = true;
      // An armed Land Queue disarms itself after six seconds, so a stray
      // click later on never batch-merges what was selected long ago.
      if (batchConfirmTimer !== null) clearTimeout(batchConfirmTimer);
      batchConfirmTimer = setTimeout(() => {
        batchConfirmTimer = null;
        batchConfirm = false;
      }, 6000);
      return;
    }
    disarmBatchConfirm();
    const target = repoStore.captureTarget();
    if (!target) return;
    const epoch = tabScope.epoch;
    const lanes = buildBatchMergeLanes(worktrees, batchSelected, { verifyInScratch: batchVerifyInScratch });
    if (lanes.length === 0) return;
    batchBusy = true;
    batchActiveCount = lanes.length;
    error = null;
    try {
      for (const lane of lanes) {
        if (!lane.worktree_path) continue;
        const trusted = await repoStore.trustRepo(lane.worktree_path);
        if (!trusted) return;
      }
      if (!repoStore.targetIsActive(target)) {
        toastStore.error("Repository changed while confirming batch merge; nothing was run.");
        return;
      }
      const res = await invoke<WorktreeMergeBatchResult>("cmd_worktree_merge_batch", {
        repoPath: target.path,
        targetBranch: null,
        lanes,
        removeWorktrees: batchRemoveWorktrees,
      });
      batchResultsByRepo = { ...batchResultsByRepo, [target.path]: res };
      const summary = summarizeBatchResult(res);
      for (const outcome of res.outcomes) {
        if (outcome.worktree_removed && outcome.worktree_path) {
          const stranded = $openTabsStore.find((t) => t.path === outcome.worktree_path);
          if (stranded) await repoStore.closeTab(stranded.id);
        }
      }
      if (!summary.hasIssues) {
        toastStore.success(`Landed ${summary.landed} worktree${summary.landed === 1 ? "" : "s"} into ${res.target_branch}.`);
      } else if (summary.failed === 0) {
        toastStore.warning(
          `Land Queue: ${summary.landed} landed into ${res.target_branch} with ${summary.noticeCount} teardown notice${summary.noticeCount === 1 ? "" : "s"}.`,
        );
      } else {
        toastStore.warning(`Land Queue: ${summary.landed} landed, ${summary.failed} held/failed.`);
      }
      if (tabScope.isCurrent(epoch)) {
        batchSelected = new Set();
        if (summary.hasIssues) launchLandReport();
        await load();
      }
    } catch (err: unknown) {
      const msg = reportPanelError("worktrees", err);
      if (tabScope.isCurrent(epoch)) error = msg;
      else toastStore.error(`Land Queue failed: ${msg}`);
    } finally {
      if (tabScope.isCurrent(epoch)) {
        batchBusy = false;
        batchActiveCount = 0;
      }
    }
  }

  let wtBracketPrefix: "[" | "]" | null = null;
  let wtBracketTimer: ReturnType<typeof setTimeout> | null = null;

  let panelRoot: HTMLDivElement | undefined = $state();

  function onWorktreeWindowKeydown(event: KeyboardEvent) {
    if (event.defaultPrevented || event.metaKey || event.ctrlKey || event.altKey) return;
    if (
      event.key === "Escape" &&
      (removeConfirmPath !== null || mergeConfirmPath !== null || forkConfirmPath !== null) &&
      removingPath === null &&
      mergingPath === null &&
      forkingPath === null
    ) {
      event.preventDefault();
      clearArmedConfirms();
      return;
    }
    if (keymapStore.getState().leaderActive || keymapStore.isLeaderTrigger(event)) return;
    if (!isSurfaceShortcutEligible(panelRoot, event.target)) return;
    if (wtBracketPrefix) {
      const seqHit = keymapStore.resolveSequence(wtBracketPrefix, event, "global");
      if (seqHit?.kind === "unbound") {
        wtBracketPrefix = null;
        event.preventDefault();
        return;
      }
      if (seqHit?.kind === "action") {
        if (seqHit.action === "worktree.next_review" || seqHit.action === "worktree.prev_review") {
          wtBracketPrefix = null;
          if (dirtyQueue.length > 0) {
            event.preventDefault();
            void stepDirtyWorktree(seqHit.action === "worktree.next_review" ? 1 : -1);
          }
          return;
        }
      }
    }
    if (event.key === "[" || event.key === "]") {
      wtBracketPrefix = event.key;
      if (wtBracketTimer !== null) clearTimeout(wtBracketTimer);
      wtBracketTimer = setTimeout(() => {
        wtBracketPrefix = null;
        wtBracketTimer = null;
      }, 800);
      return;
    }
    if (event.key.toLowerCase() === "l" && wtBracketPrefix && dirtyQueue.length > 0) {
      const delta = wtBracketPrefix === "]" ? 1 : -1;
      wtBracketPrefix = null;
      event.preventDefault();
      void stepDirtyWorktree(delta);
      return;
    }
    wtBracketPrefix = null;
  }

  $effect(() => {
    if (typeof window === "undefined") return;
    const onKeymapAction = (rawEvent: Event) => {
      if (rawEvent.defaultPrevented) return;
      const action = (rawEvent as CustomEvent<{ action?: string }>).detail?.action;
      if (action === "worktree.next_review" || action === "worktree.prev_review") {
        rawEvent.preventDefault();
        void stepDirtyWorktree(action === "worktree.next_review" ? 1 : -1);
      }
    };
    window.addEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
    return () => window.removeEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
  });
</script>

<svelte:window onkeydown={onWorktreeWindowKeydown} />

{#snippet confirmBar(
  tone: "danger" | "warn" | "accent",
  testId: string,
  message: string,
  confirmLabel: string,
  confirmVariant: "danger" | "primary",
  busy: boolean,
  onConfirm: () => void,
  onCancel: () => void,
  showSquash?: boolean,
)}
  <div
    class="mt-1 rounded-xl bg-surface/80 border px-2 py-1.5 space-y-1.5 {tone === 'danger'
      ? 'border-danger/35'
      : tone === 'warn'
        ? 'border-warn/35'
        : 'border-accent/35'}"
    role="status"
    data-testid={testId}
  >
    <div class="text-micro font-semibold {tone === 'danger' ? 'text-danger' : tone === 'warn' ? 'text-warn' : 'text-accent'}">
      {message}
    </div>
    {#if showSquash}
      <Checkbox
        label="Squash into one commit"
        description={MERGE_MODES.find((mode) => mode.mode === "squash")?.detail ?? ""}
        checked={mergeSquash}
        onchange={(next) => {
          mergeSquash = next;
        }}
      />
    {/if}
    <div class="flex items-center gap-1.5">
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-variant={confirmVariant}
        data-testid="{testId}-btn"
        disabled={busy}
        onclick={onConfirm}
      >
        {confirmLabel}
      </button>
      <button
        type="button"
        class="gp-btn"
        data-size="sm"
        data-testid="{testId}-cancel"
        disabled={busy}
        onclick={onCancel}
      >
        Cancel
      </button>
    </div>
  </div>
{/snippet}

<div bind:this={panelRoot}>
  <div class="gp-label flex items-center justify-between px-2 mb-1">
    <span class="flex items-center gap-1.5">
      <FolderGit2 size={11} />
      <span>Worktrees ({worktrees.length})</span>
    </span>
    <div class="flex items-center gap-1">
      <button
        type="button"
        onclick={() => showWorktreeSetup("scripts")}
        title="Configure worktree lifecycle hooks, the run script and .worktreeinclude"
        aria-label="Worktree Setup"
        data-testid="worktree-setup-open"
        class="min-w-6 min-h-6 inline-flex items-center justify-center rounded-full hover:bg-surfaceHover hover:text-accent transition-colors"
      >
        <SlidersHorizontal size={11} />
      </button>
      <button
        type="button"
        onclick={() => void load()}
        disabled={isLoading}
        title={isLoading ? "Refreshing worktrees…" : "Refresh worktrees"}
        aria-label="Refresh worktrees"
        class="min-w-6 min-h-6 inline-flex items-center justify-center rounded-full transition-colors {isLoading ? 'opacity-50 cursor-not-allowed' : 'hover:bg-surfaceHover hover:text-accent'}"
      >
        <RefreshCw size={11} class={isLoading ? "animate-spin" : ""} />
      </button>
      <button
        type="button"
        onclick={prune}
        disabled={isPruning}
        title={isPruning ? "Pruning stale worktree metadata…" : "Prune stale worktree metadata"}
        aria-label="Prune stale worktree metadata"
        class="min-w-6 min-h-6 inline-flex items-center justify-center rounded-full transition-colors {isPruning ? 'opacity-50 cursor-not-allowed' : 'hover:bg-surfaceHover hover:text-accent'}"
      >
        <Eraser size={11} class={isPruning ? "animate-pulse" : ""} />
      </button>
      <button
        type="button"
        onclick={launchCreateModal}
        title="Create a linked worktree for a parallel task"
        aria-label="Create worktree"
        class="min-w-6 min-h-6 inline-flex items-center justify-center rounded-full hover:bg-surfaceHover hover:text-accent transition-colors"
      >
        <Plus size={12} />
      </button>
    </div>
  </div>

  {#if error}
    <div class="mx-1 mb-1">
      <ErrorNotice
        message={error}
        retrying={isLoading}
        retryLabel="Try again"
        retryTestId="worktrees-retry-btn"
        onRetry={() => void load()}
        onDismiss={() => {
          error = null;
          forceRemoveFallback = null;
        }}
        testId="worktrees-panel-error"
      />
      {#if forceRemoveFallback}
        <button
          type="button"
          class="gp-btn mt-1"
          data-size="sm"
          onclick={forceRemoveFailedWorktree}
          title={forceRemoveFallback.error}
          data-testid="worktree-force-remove-fallback"
        >
          Force remove
        </button>
      {/if}
    </div>
  {/if}

  {#if scanSummary.unscanned > 0}
    <div class="gp-notice mx-1 mb-1.5 text-micro" data-tone="warn" role="status" data-testid="worktrees-scan-notice">
      <TriangleAlert size={12} class="shrink-0 mt-0.5" style="color: var(--gp-notice-ink)" />
      <span>
        {scanSummary.scanned} of {scanSummary.total} worktrees scanned — unscanned worktrees are excluded from queue counts.
      </span>
    </div>
  {/if}

  {#if activeBatchResult && activeBatchSummary}
    <div
      class="mx-1 mb-1.5 rounded-xl border px-2 py-1 flex items-center justify-between gap-1.5 text-micro
        {activeBatchSummary.failed > 0
          ? 'bg-danger/10 border-danger/35 text-danger'
          : activeBatchSummary.noticeCount > 0
            ? 'bg-warn/10 border-warn/35 text-warn'
            : 'bg-ok/10 border-ok/35 text-ok'}"
      data-testid="worktrees-land-summary-pill"
    >
      <button
        type="button"
        class="flex-1 min-w-0 flex items-center gap-1.5 text-left hover:underline"
        onclick={launchLandReport}
        data-testid="worktrees-land-summary-open"
        title="Open full Land Queue report"
      >
        <Layers size={11} class="shrink-0" />
        <span class="truncate">
          Land Queue: {activeBatchSummary.landed} landed{#if activeBatchSummary.failed > 0}, {activeBatchSummary.failed} failed{/if}{#if activeBatchSummary.noticeCount > 0} · {activeBatchSummary.noticeCount} notice{activeBatchSummary.noticeCount === 1 ? "" : "s"}{/if}
        </span>
      </button>
      <button
        type="button"
        onclick={dismissBatchResult}
        aria-label="Dismiss Land Queue summary"
        title="Dismiss Land Queue summary"
        data-testid="worktrees-land-summary-dismiss"
        class="p-0.5 rounded-full hover:bg-surfaceHover shrink-0"
      >
        <X size={10} />
      </button>
    </div>
  {/if}

  {#if dirtyQueue.length > 0 || eligibleLand.length > 0}
    <div class="mx-1 mb-1.5 rounded-xl bg-surface/65 border border-edgeSoft px-2 py-1.5 space-y-1.5 text-micro" data-testid="worktrees-queue-bar">
      {#if dirtyQueue.length > 0}
        <div class="flex items-center justify-between gap-1.5">
          <span class="text-textMuted font-medium" data-testid="worktrees-review-queue-label">
            Review queue: {dirtyQueueIndex >= 0 ? `${dirtyQueueIndex + 1}/` : ""}{dirtyQueue.length} dirty
          </span>
          <div class="flex items-center gap-1">
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              data-testid="worktree-queue-prev"
              title="Previous dirty worktree ([l)"
              aria-label="Previous dirty worktree"
              onclick={() => void stepDirtyWorktree(-1)}
            >
              <ChevronLeft size={11} />
            </button>
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              data-testid="worktree-queue-next"
              title="Next dirty worktree (]l)"
              aria-label="Next dirty worktree"
              onclick={() => void stepDirtyWorktree(1)}
            >
              <ChevronRight size={11} />
            </button>
          </div>
        </div>
      {/if}
      {#if eligibleLand.length > 0}
        <div class="flex flex-wrap items-center justify-between gap-1.5 pt-0.5">
          <button
            type="button"
            class="gp-btn px-1.5! text-micro"
            data-size="sm"
            data-variant="ghost"
            disabled={batchBusy}
            onclick={() => {
              if (batchSelected.size === eligibleLand.length) batchSelected = new Set();
              else batchSelected = new Set(eligibleLand.map((w) => w.path));
              disarmBatchConfirm();
            }}
          >
            {batchSelected.size === eligibleLand.length ? "Clear queue" : `Select ${eligibleLand.length} clean`}
          </button>
          <div class="flex items-center gap-1">
            {#if batchConfirm && !batchBusy}
              <button
                type="button"
                class="gp-btn px-1.5! text-micro"
                data-size="sm"
                data-variant="ghost"
                data-testid="worktrees-land-queue-cancel"
                onclick={disarmBatchConfirm}
              >
                Cancel
              </button>
            {/if}
            <button
              type="button"
              class="gp-btn px-2! text-micro flex items-center gap-1"
              data-size="sm"
              data-variant={batchConfirm ? "danger" : "primary"}
              disabled={batchBusy || batchSelected.size === 0}
              data-testid="worktrees-land-queue-btn"
              onclick={() => void runBatchLand()}
            >
              {#if batchBusy}
                <LoaderCircle size={11} class="animate-spin" />
              {:else}
                <Layers size={11} />
              {/if}
              <span>
                {batchBusy
                  ? `Landing ${batchActiveCount} worktree${batchActiveCount === 1 ? "" : "s"}…`
                  : batchConfirm
                    ? `Confirm Land (${batchSelected.size})`
                    : `Land Queue (${batchSelected.size})`}
              </span>
            </button>
          </div>
        </div>
        <div class="flex flex-wrap items-center gap-3 pt-0.5 text-micro text-textMuted">
          <Checkbox
            label="Verify in scratch"
            checked={batchVerifyInScratch}
            disabled={batchBusy}
            onchange={(next) => (batchVerifyInScratch = next)}
          />
          <Checkbox
            label="Remove worktrees after land"
            checked={batchRemoveWorktrees}
            disabled={batchBusy}
            onchange={(next) => (batchRemoveWorktrees = next)}
          />
        </div>
        {#if batchConfirm}
          <p class="text-warn" role="status">
            Click Confirm Land once more to batch-merge {batchSelected.size} selected branch{batchSelected.size === 1 ? "" : "es"}.
          </p>
        {/if}
      {/if}
    </div>
  {/if}

  {#if isLoading && worktrees.length === 0}
    <div class="px-2 py-1"><Skeleton variant="tree-row" count={2} /></div>
  {:else}
    {#if onlyMain}
      <div class="mx-1 mb-1 px-2 py-1.5 rounded-xl bg-surface/50 text-micro text-textMuted" data-testid="worktrees-empty">
        <p>No linked worktrees yet. A worktree checks out another branch in its own folder, so you can work on two things without stashing.</p>
        <button
          type="button"
          class="gp-btn mt-1"
          data-size="sm"
          onclick={launchCreateModal}
        >
          <Plus size={10} /> Create worktree
        </button>
      </div>
    {/if}
    <div class="space-y-0.5">
      {#each previewSlice(worktrees, expandedWorktrees, LIST_PREVIEW_ROWS) as wt (wt.path)}
        {@const active = isActiveWorktree(wt)}
        {@const openTab = hasOpenTab(wt)}
        {@const isLocking = lockingPaths.has(wt.path)}
        {@const isSyncing = syncingPaths.has(wt.path)}
        {@const rowArmedOrBusy =
          removeConfirmPath === wt.path ||
          removingPath === wt.path ||
          mergeConfirmPath === wt.path ||
          mergingPath === wt.path ||
          forkConfirmPath === wt.path ||
          forkingPath === wt.path ||
          isLocking ||
          isSyncing}
        <div
          data-active={active ? "true" : undefined}
          class="px-2 py-1 rounded-2xl flex flex-col group transition-colors
            {active
              ? 'bg-accent/12 ring-1 ring-inset ring-accent/50 hover:bg-accent/16'
              : wt.is_main
                ? 'hover:bg-surfaceHover'
                : 'ring-1 ring-inset ring-accent/25 hover:bg-surfaceHover'}"
        >
         <!--
           Line one is the name's alone; line two carries everything that used
           to compete with it.

           The one-line row could not hold both. The name was the only flex
           item among shrink-0 chips, a branch capped at 90px and a
           permanently reserved action rail, so it was the only thing that
           could give — and it gave all of it. Measured at the 360px default
           width, `gitpulse-prompting-extraction-c8e628` rendered in 79px of
           the 210px it needs; at the 264px minimum it rendered in 0px, and
           the branch beside it painted straight through the change count.
           Branch rows hit this first and answered it the same way; the
           reasoning is written up in `sidebar/metrics.ts`.
         -->
         <div class="relative flex items-center gap-1.5 min-w-0">
          {#if !wt.is_main && !wt.is_bare && !wt.is_locked && wt.branch && wt.dirty_files === 0}
            <Checkbox
              ariaLabel={`Select ${wt.name} for Land Queue`}
              checked={batchSelected.has(wt.path)}
              onchange={(next) => toggleBatchSelect(wt.path, next)}
            />
          {/if}
          <button
            class="flex items-center gap-1.5 min-w-0 flex-1 text-left"
            onclick={() => open(wt)}
            title="{wt.path}\n{wt.branch ?? 'detached'} · {wt.dirty_files === null ? (wt.scan_note ?? 'not scanned') : wt.dirty_files + ' change(s)'}{wt.dirty_files !== null && wt.scan_note ? '\n' + wt.scan_note : ''}"
          >
            <span class="truncate text-meta {active ? 'font-semibold text-accent' : 'font-medium text-textPrimary'}">{wt.name}</span>
            <!-- Glyphs only, never text: the two marks small enough to share
                 line one without taking back what the name just gained. -->
            <span class="ml-auto flex items-center gap-1 shrink-0">
              {#if wt.is_locked}
                <Lock size={10} class="text-textMuted" />
              {/if}
              {#if wt.is_prunable}
                <TriangleAlert size={10} class="text-warn" />
              {/if}
            </span>
          </button>
          <!-- Overlaid, not in flow. In flow, this invisible rail of six buttons
               kept ~98px of line one reserved at all times, and the name gave
               it up: the same truncation the two-line row was built to end.
               It covers the name's tail only while it is shown, and takes no
               clicks while hidden; Tab still reaches it, which is what shows
               it to a keyboard. When a row is armed or busy, the rail stays
               visible even after pointer leave. -->
          <div
            class="absolute right-0 top-1/2 -translate-y-1/2 flex items-center gap-0.5 rounded-full bg-surfaceHover pl-1 {rowArmedOrBusy
              ? 'opacity-100 pointer-events-auto'
              : 'opacity-0 pointer-events-none group-hover:opacity-100 group-hover:pointer-events-auto group-focus-within:opacity-100 group-focus-within:pointer-events-auto'}"
          >
            <button
              type="button"
              onclick={() => void runWorktree(wt)}
              disabled={runningWorktreePath === wt.path}
              title={runningWorktreePath === wt.path ? "Starting run script…" : "Run worktree script (hooks file `run`)"}
              aria-label="Run {wt.name}"
              data-testid="worktree-run"
              class="p-0.5 rounded-full {runningWorktreePath === wt.path ? 'opacity-50 cursor-not-allowed' : 'hover:bg-surfaceHover hover:text-ok'}"
            >
              <Play size={11} />
            </button>
            <button
              type="button"
              onclick={() => open(wt)}
              title={hasOpenTab(wt) ? "Show tab" : "Open"}
              aria-label={hasOpenTab(wt) ? `Show the open tab for ${wt.name}` : `Open ${wt.name}`}
              class="p-0.5 rounded-full hover:bg-surfaceHover hover:text-accent"
            >
              <ExternalLink size={11} />
            </button>
            <button
              type="button"
              onclick={() => armFork(wt)}
              disabled={forkingPath === wt.path}
              title={forkingPath === wt.path ? "Forking…" : "Fork this worktree and its Claude session"}
              aria-label="Fork {wt.name}"
              data-testid="worktree-fork"
              class="p-0.5 rounded-full {forkingPath === wt.path ? 'opacity-50 cursor-not-allowed' : forkConfirmPath === wt.path ? 'text-accent' : 'hover:bg-surfaceHover hover:text-accent'}"
            >
              <GitFork size={11} class={forkingPath === wt.path ? "animate-pulse" : ""} />
            </button>
            {#if !wt.is_main}
              <!-- The armed confirm is said once, inline under the row; the
                   button keeps one stable name so it is not described twice. -->
              <button
                type="button"
                onclick={() => armMerge(wt)}
                disabled={mergingPath === wt.path}
                title={mergingPath === wt.path ? "Merging…" : "Merge into the default branch and remove this worktree"}
                aria-label="Merge {wt.name} into the default branch and remove it"
                class="p-0.5 rounded-full {mergingPath === wt.path ? 'opacity-50 cursor-not-allowed' : mergeConfirmPath === wt.path ? 'text-warn' : 'hover:bg-surfaceHover hover:text-accent'}"
              >
                <GitMerge size={11} class={mergingPath === wt.path ? "animate-spin" : ""} />
              </button>
              <button
                type="button"
                onclick={() => void syncCowCaches(wt)}
                disabled={isSyncing}
                title={isSyncing ? "Syncing build cache…" : "Sync build cache via CoW reflink"}
                aria-label="Sync build cache"
                class="p-0.5 rounded-full {isSyncing ? 'opacity-50 cursor-not-allowed' : 'hover:bg-surfaceHover hover:text-accent'}"
              >
                <RefreshCw size={10} class={isSyncing ? "animate-spin" : ""} />
              </button>
              <button
                type="button"
                onclick={() => void toggleLock(wt)}
                disabled={isLocking}
                title={isLocking ? (wt.is_locked ? "Unlocking…" : "Locking…") : wt.is_locked ? "LockOpen this worktree" : "Lock this worktree"}
                aria-label={wt.is_locked ? `LockOpen ${wt.name}` : `Lock ${wt.name}`}
                class="p-0.5 rounded-full {isLocking ? 'opacity-50 cursor-not-allowed' : 'hover:bg-surfaceHover hover:text-accent'}"
              >
                {#if wt.is_locked}
                  <LockOpen size={11} class={isLocking ? "animate-pulse" : ""} />
                {:else}
                  <Lock size={11} class={isLocking ? "animate-pulse" : ""} />
                {/if}
              </button>
              <button
                type="button"
                onclick={() => armRemove(wt)}
                disabled={removingPath === wt.path}
                title={removingPath === wt.path ? "Removing…" : "Remove this worktree"}
                aria-label="Remove this worktree"
                class="p-0.5 rounded-full {removingPath === wt.path ? 'opacity-50 cursor-not-allowed text-danger' : removeConfirmPath === wt.path ? 'text-danger' : 'hover:text-danger'}"
              >
                <Trash size={11} class={removingPath === wt.path ? "animate-pulse" : ""} />
              </button>
            {/if}
            <button
              type="button"
              onclick={() => void fetchAiSummary(wt)}
              title="Show high-density status & AI summary"
              aria-label="AI summary for {wt.name}"
              class="p-0.5 rounded-full hover:bg-surfaceHover hover:text-accent"
            >
              <Sparkles size={10} />
            </button>
          </div>
         </div>

         <!--
           Line two: the active/open state, branch, session chips, and change count.

           `overflow-hidden` plus the right-edge fade is load-bearing rather
           than tidiness. The chips are shrink-0, so on a sidebar dragged to
           its 264px minimum they would otherwise paint through the row's edge
           and under the count — which is precisely how `claude/gitpul` came
           to sit on top of `12 changed`. The mask only bites when content
           actually reaches the last 14px, so a clipped row looks clipped
           instead of looking like a shorter branch name.
         -->
         <div class="flex items-center gap-1 min-w-0 leading-none">
          <span
            class="flex-1 min-w-0 flex items-center gap-1 overflow-hidden"
            style="mask-image: linear-gradient(to right, rgb(var(--c-text)) calc(100% - 14px), transparent); -webkit-mask-image: linear-gradient(to right, rgb(var(--c-text)) calc(100% - 14px), transparent);"
          >
            {#if active}
              <span class="gp-chip shrink-0" data-tone="accent" data-kind="count" data-testid="worktree-active-badge">active</span>
            {:else if openTab}
              <span class="gp-chip shrink-0" data-tone="neutral" data-kind="count" data-testid="worktree-open-badge">open</span>
            {/if}
            {#if isAgentWorktree(wt.path)}
              {@const kind = agentKind(wt.path)}
              {@const slug = agentSessionSlug(wt.path)}
              {@const lane = isGitPulseLane(kind) ? liveRunIn(wt.path, liveRuns) : undefined}
              {#if lane}
                <!-- A GitPulse task worktree with a live attempt: which task,
                     what its agent is doing, and the way back to it. -->
                <button
                  type="button"
                  class="gp-chip shrink-0 min-w-0 max-w-[60%] cursor-pointer hover:bg-accent/20"
                  data-tone="accent"
                  data-kind="count"
                  data-testid="worktree-task"
                  title="Open the task this worktree's agent is working on: {lane.task_title} ({runStateLabel(lane.state)})"
                  onclick={() => void showLaneTask(lane)}
                >{lane.task_title || "Task"} · {runStateLabel(lane.state)}</button>
              {:else}
                <span
                  class="gp-chip shrink-0"
                  data-tone="accent"
                  data-kind="count"
                  title="{isGitPulseLane(kind) ? 'Waylode task worktree' : `Agent worktree (${agentKindLabel(kind)})`}{isGitPulseLane(kind) ? ' — no agent is running in it' : ''}{slug ? `: ${slug}` : ''}"
                >{agentKindLabel(kind)}</span>
              {/if}
            {/if}
            {#if wt.is_bare}
              <span class="gp-chip shrink-0" data-tone="neutral" data-kind="count">bare</span>
            {/if}
            <span
              class="truncate text-micro font-mono text-textMuted"
            >{wt.branch ?? (wt.is_detached ? wt.head.slice(0, 7) : "")}</span>
          </span>
          {#if (wt.dirty_files ?? 0) > 0}
            <button type="button" class="shrink-0 min-h-6 min-w-6 inline-flex items-center justify-center rounded-full px-1.5 py-0.5 text-micro text-warn hover:bg-warn/15"
              title="Preview {wt.dirty_files} uncommitted changes in {wt.path}"
              onclick={() => void repoStore.previewUncommitted(wt.path)}>{wt.dirty_files} changed</button>
          {:else if wt.dirty_files === null && !wt.is_bare}
            <span
              class="shrink-0 text-micro text-textMuted whitespace-nowrap"
              title={wt.scan_note ?? "Uncommitted changes were not scanned"}
            >not scanned</span>
          {/if}
         </div>

          <!-- Portless / Localhost routes badge -->
          {#if wt.active_routes && wt.active_routes.length > 0}
            <div class="flex items-center gap-1 flex-wrap pt-0.5 min-w-0">
              {#each wt.active_routes as route}
                <button
                  type="button"
                  onclick={() => void openRoute(wt, route.url)}
                  title="Open {route.url} in browser ({route.is_portless ? 'Portless: ' + route.hostname : 'Localhost'})"
                  class="gp-chip shrink-0 cursor-pointer font-mono hover:bg-ok/25"
                  data-tone="ok"
                  data-kind="count"
                >
                  <Globe size={9} />
                  <span>:{route.port}</span>
                  {#if route.is_portless}
                    <span class="text-micro opacity-75">portless</span>
                  {/if}
                </button>
              {/each}
            </div>
          {/if}

          <!-- High-density status board metrics: HEAD± uncommitted diff & base↕ divergence -->
          {#if wt.diff_stat || wt.main_divergence}
            <div class="flex items-center gap-2 text-micro font-mono text-textMuted pt-0.5 min-w-0">
              {#if wt.diff_stat && (wt.diff_stat.insertions > 0 || wt.diff_stat.deletions > 0)}
                <span title="HEAD± uncommitted changes: +{wt.diff_stat.insertions} -{wt.diff_stat.deletions} ({wt.diff_stat.files_changed} files)">
                  HEAD± <span class="text-ok font-semibold">+{wt.diff_stat.insertions}</span> <span class="text-danger font-semibold">-{wt.diff_stat.deletions}</span>
                </span>
              {/if}
              {#if wt.main_divergence && (wt.main_divergence.ahead > 0 || wt.main_divergence.behind > 0)}
                <span title="divergence from the default branch: {wt.main_divergence.ahead} ahead, {wt.main_divergence.behind} behind">
                  base↕ <span class="text-accent font-semibold">↑{wt.main_divergence.ahead}</span> <span class="text-warn font-semibold">↓{wt.main_divergence.behind}</span>
                </span>
              {/if}
            </div>
          {/if}

          {#if removeConfirmPath === wt.path}
            {@render confirmBar(
              "danger",
              "worktree-remove-confirm",
              typeof wt.dirty_files === "number" && wt.dirty_files > 0
                ? `Discard ${wt.dirty_files} changed files and remove ${wt.name}?`
                : wt.dirty_files === null
                  ? `Not scanned for changes — try a clean remove of ${wt.name}?`
                  : `Remove ${wt.name} and its directory?`,
              removingPath === wt.path ? "Removing…" : "Confirm remove",
              "danger",
              removingPath !== null,
              () => void remove(wt),
              cancelRemove,
            )}
          {/if}

          {#if mergeConfirmPath === wt.path}
            {@render confirmBar(
              "warn",
              "worktree-merge-confirm",
              `Merge ${wt.branch ?? wt.name} into the default branch and remove this worktree?`,
              mergingPath === wt.path ? "Merging…" : "Confirm merge",
              "danger",
              mergingPath !== null,
              () => void mergeTeardown(wt),
              cancelMerge,
              true,
            )}
          {/if}

          {#if forkConfirmPath === wt.path}
            {@render confirmBar(
              "accent",
              "worktree-fork-confirm",
              `Fork ${wt.branch ?? wt.name} (HEAD, uncommitted changes, and saved Claude conversation) into a new worktree?`,
              forkingPath === wt.path ? "Forking…" : "Confirm fork",
              "primary",
              forkingPath !== null,
              () => void forkLane(wt),
              cancelFork,
            )}
          {/if}

          {#if aiSummaries[wt.path]}
            <div class="text-micro font-mono text-textMuted bg-surface/80 rounded px-1.5 py-0.5 mt-0.5 truncate" title={aiSummaries[wt.path]}>
              ⚡ {aiSummaries[wt.path]}
            </div>
          {:else if loadingSummaries[wt.path]}
            <div class="text-micro text-faint italic mt-0.5">Summarizing diff…</div>
          {/if}

          <!--
            The task line. A worktree bound to a DevCouncil task has every
            mutation inside it judged against that task's planned files; an
            unbound one is judged against no plan at all, which the harness
            reports as task.absent. Showing which is which is the point: the
            two are different safety postures and used to look identical.
          -->
          {#if taskView?.available}
            {@const bound = bindings[wt.path] ?? null}
            {@const lease = leaseFor(bound)}
            <div class="flex items-center gap-1 pl-1 pb-0.5 min-w-0">
              {#if bindingErrors[wt.path]}
                <!-- Not bound and not unbound: the binding could not be read. -->
                <span class="text-micro text-warn truncate" title={bindingErrors[wt.path]}>task state unavailable</span>
              {:else if bound}
                <span
                  class="gp-chip shrink-0 font-mono" data-tone="accent" data-kind="count"
                  title="Mutations in this worktree are judged against {bound}'s planned files"
                >{bound}</span>
                {#if scopes[bound]}
                  {@const sc = scopes[bound]}
                  <span
                    class="shrink-0 text-micro text-textMuted"
                    title="Planned: {sc.planned_files.join(', ') || 'nothing'}{sc.agent_appended_files
                      .length
                      ? `\nAgent-appended: ${sc.agent_appended_files.join(', ')}`
                      : ''}{sc.forbidden_changes.length
                      ? `\nForbidden: ${sc.forbidden_changes.join(', ')}`
                      : ''}"
                  >{sc.planned_files.length} planned{sc.agent_appended_files.length
                    ? ` +${sc.agent_appended_files.length} widened`
                    : ""}</span>
                {/if}
                {#if lease}
                  <span
                    class="shrink-0 text-micro text-textMuted truncate"
                    title="Leased by {lease.owner}{lease.agent ? ` (${lease.agent})` : ''}{lease.expires_at
                      ? `, expires ${lease.expires_at}`
                      : ', no expiry'}"
                  >{lease.agent ?? lease.owner}{lease.expires_at ? "" : " · no expiry"}</span>
                {:else}
                  <!--
                    Bound but unleased is a real state, not a missing one: the
                    binding says what this checkout is for, the lease says who
                    currently holds it, and a task can be bound here while
                    nobody holds it.
                  -->
                  <span class="shrink-0 text-micro text-textMuted">not leased</span>
                {/if}
                <button
                  onclick={() => void unbindTask(wt)}
                  title="Clear this worktree's task binding"
                  class="gp-btn ml-auto shrink-0 opacity-0 group-hover:opacity-100 group-focus-within:opacity-100"
                  data-variant="ghost"
                  data-size="sm"
                >unbind</button>
              {:else if taskView.leases.length > 0}
                <select
                  class="gp-select"
                  aria-label="Bind {wt.name} to a task"
                  onchange={(e) => {
                    const id = (e.currentTarget as HTMLSelectElement).value;
                    if (id) void bindTask(wt, id);
                  }}
                >
                  <option value="">no task</option>
                  {#each taskView.leases as l (l.task_id)}
                    <option value={l.task_id}>{l.task_id}</option>
                  {/each}
                </select>
              {/if}
            </div>
          {:else if taskView?.error || taskStateError}
            <!--
              A store we could not read is not a repository without one. Saying
              so is the difference between "no tasks here" and "we do not know".
              The store reports its own error; a read that threw has no store
              answer at all, which is the same "we do not know".
            -->
            <div class="pl-1 pb-0.5 text-micro text-warn truncate" title={taskView?.error ?? taskStateError ?? ""}>
              task state unavailable
            </div>
          {/if}
        </div>
      {/each}
    </div>
    <div class="px-1">
      <ListPreviewToggle
        class="mt-2"
        total={worktrees.length}
        noun="worktrees"
        bind:expanded={expandedWorktrees}
      />
    </div>
  {/if}

  {#if createModalMounted}
    <LazyMount
      load={loadCreateWorktreeModal}
      name="Create worktree dialog"
      props={{
        isOpen: showCreateModal,
        onClose: () => (showCreateModal = false),
        onCreated: load,
      }}
    />
  {/if}

  {#if landReportMounted}
    <LazyMount
      load={loadWorktreeLandReportModal}
      name="Land Queue report"
      props={{
        isOpen: showLandReport,
        result: activeBatchResult,
        onClose: () => (showLandReport = false),
        onOpenWorktree: (path: string) => void repoStore.openRepo(path),
      }}
    />
  {/if}

  {#if setupModalOpen && $repoStore.currentPath}
    <LazyMount
      load={loadWorktreeSetupModal}
      name="Worktree Setup"
      props={{
        open: setupModalOpen,
        repoPath: $repoStore.currentPath,
        initialTab: setupModalTab,
        onclose: () => (setupModalOpen = false),
      }}
    />
  {/if}
</div>
