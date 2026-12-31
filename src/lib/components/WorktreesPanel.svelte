<!-- SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram -->
<!-- SPDX-License-Identifier: MIT OR Apache-2.0 -->

<script module lang="ts">
  import type { ViewLoader } from "./LazyView.svelte";
  /**
   * The branch-name helper beside the new-branch field loads as its own chunk:
   * it is a convenience inside a panel, and imported eagerly it was one of the
   * modules that took `main` over the 640 KB production limit. Module scope,
   * because LazyView keys its cache on the loader's identity.
   */
  const loadBranchNameSuggestion: ViewLoader = () => import("./BranchNameSuggestion.svelte");
</script>

<script lang="ts">
  import { tick, untrack } from "svelte";
  import { get } from "svelte/store";
  import { isTauri } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import { describeError } from "../ui/copy/describeFailure";
  import Checkbox from "./Checkbox.svelte";
  import Toggle from "./Toggle.svelte";
  import Skeleton from "./Skeleton.svelte";
  import { worktreeSetupNotices, type AutoResolvedFile, type WorktreeHooksPreview, type WorktreeInfo, type WorktreeRemoval, type WorktreeRouteInfo } from "../branches/types";
  import { toastStore } from "../stores/toastStore";
  import { askConfirm } from "../stores/modalStore";
  import type { TaskScope, TaskView } from "../tasks/types";
  import { loadWorktreeTasks } from "../tasks/bindings";
  import { loadTaskScopes } from "../tasks/scopes";
  import { invoke, ipcErrorKind } from "../ipc/invoke";
  import { reportPanelError } from "../diagnostics/report";
  import { currentRepoPath, repoStore, type MutationOutcome, type MutationTarget } from "../stores/repoStore";
  import { repoScope } from "../repos/repoScope.svelte";
  import { reportFailure } from "../stores/mutationOutcome";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import FolderGit2 from "@lucide/svelte/icons/folder-git-2";
  import FolderInput from "@lucide/svelte/icons/folder-input";
  import Plus from "@lucide/svelte/icons/plus";
  import Trash2 from "@lucide/svelte/icons/trash-2";
  import ExternalLink from "@lucide/svelte/icons/external-link";
  import Lock from "@lucide/svelte/icons/lock";
  import Unlock from "@lucide/svelte/icons/unlock";
  import Sparkles from "@lucide/svelte/icons/sparkles";
  import Eraser from "@lucide/svelte/icons/eraser";
  import Wrench from "@lucide/svelte/icons/wrench";
  import AlertTriangle from "@lucide/svelte/icons/alert-triangle";
  import GitMerge from "@lucide/svelte/icons/git-merge";
  import GitFork from "@lucide/svelte/icons/git-fork";
  import Globe from "@lucide/svelte/icons/globe";
  import RefreshCw from "@lucide/svelte/icons/refresh-cw";
  import ChevronLeft from "@lucide/svelte/icons/chevron-left";
  import ChevronRight from "@lucide/svelte/icons/chevron-right";
  import Layers from "@lucide/svelte/icons/layers";
  import {
    buildBatchMergeLanes,
    eligibleLandWorktrees,
    isCleanAheadWorktree,
    laneReviewBase,
    stepReviewQueue,
    worktreeReviewQueue,
  } from "../worktrees/reviewQueue";
  import {
    LAND_QUEUE_TRAIN_EVENT,
    planWorktreeMergeQueue,
    selectRangeInCheckout,
    settledByRule,
    type LandQueueStatusSnapshot,
    type LandQueueTrainEvent,
    type MergeQueuePlanReport,
    type WorktreeMergeBatchResult,
  } from "../workbench/attemptWorktree";
  import { watchLandQueue, type LandQueueWatch } from "../workbench/landQueueWatch";
  import {
    askAndRestack,
    describeLeftOut,
    describeRestacks,
    describeUndo,
    hasNewTip,
    RESTACK_MODE_EXPLAINED,
    restacksToShow,
    withRestacked,
    withUnseenShown,
    type RestackRecord,
    type PostLandRestackStep,
    type StackRestackPlan,
  } from "../workbench/postLandRestack";
  import type { PostLandRestackMode, ToolConfigView } from "../tools/externalTools";
  import PostLandRestackSteps from "./PostLandRestackSteps.svelte";
  import SettledFiles from "./SettledFiles.svelte";
  import { openConflictProposal } from "../ui/workConflicts";
  import { openExternal } from "../desktop/openExternal";
  import { isSurfaceShortcutEligible } from "../ui/shortcutGuards";
  import { KEYMAP_ACTION_EVENT, keymapStore } from "../stores/keymapStore";
  import LazyView from "./LazyView.svelte";
  import { agentKind, agentKindLabel, agentSessionSlug, isAgentWorktree, isGitPulseLane } from "../work/agentWorktree";
  import { isCaseInsensitiveFs, sameRepo } from "../repos/paths";
  import { localBranchPullRequests } from "../github/branchPullRequests";
  import { currentPullRequests } from "../github/currentPullRequests";
  import PullRequestChip from "./github/PullRequestChip.svelte";
  import { browserStorage } from "../repos/persist";
  import { followRelocation, notFollowedNotice, repairQuestion, unsavedIn, type MovedByHand, type RepairPreview, type Relocation } from "../worktrees/relocate";
  import { submoduleLossNote } from "../repos/submodules";
  import { trustExtended } from "../repos/trustExtension";
  import { listAllLiveRuns, type TaskRun } from "../workbench/client";
  import { liveRunIn } from "../workbench/liveRun";
  import { squashesByDefault } from "../workbench/attemptBranch";
  import { existingBranches, worktreeRowTitle } from "../branches/worktreeRow";
  import { MERGE_MODES } from "../branches/mergeSelection";
  import { runStateLabel } from "../workbench/taskHandoff";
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
  let taskView = $state<TaskView | null>(null);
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
  let isCreating = $state(false);
  let removingPath = $state<string | null>(null);
  /** What the armed removal deletes besides the counted files. */
  let removeNote = $state<string | null>(null);
  /** The row whose first click is still being answered; a second click waits for it. */
  let checkingRemoval = $state<string | null>(null);
  let showAddForm = $state(false);
  let newPath = $state("");
  let newBranch = $state("");
  let startPoint = $state("");
  /** Check out a branch that exists, instead of making one or detaching. */
  let useExisting = $state(false);
  let existingBranch = $state("");
  const branchChoices = $derived(useExisting ? existingBranches($repoStore.branches, worktrees) : []);
  let cowCaches = $state(true);
  // The new worktree's DevMap index: a copy-on-write clone of the main
  // checkout's, then built for this worktree's own tree. The zero-copy pointer
  // is opt-in: only GitPulse reads it; the `devmap` agents run does not, and
  // DevMap's own hook cold-builds a full index beside it.
  let seedDevmap = $state(true);
  let zeroCopyDevmap = $state(false);
  let sparsePathsInput = $state("");
  // Repository hooks run shell commands from a file the working tree
  // controls, so they are off until asked for and, even then, run only when the
  // exact file text was approved here.
  let runHooks = $state(false);
  let hooksPreview = $state<WorktreeHooksPreview | null>(null);
  let hooksError = $state<string | null>(null);
  let hooksBusy = $state(false);

  async function readHooksPreview() {
    const repo = $repoStore.currentPath;
    // A tab switch ends this read's claim on the consent state: its finally
    // must not clear the busy flag of whatever the next repository started.
    const epoch = tabScope.epoch;
    hooksPreview = null;
    hooksError = null;
    if (!repo || !runHooks) return;
    hooksBusy = true;
    try {
      const preview = await invoke<WorktreeHooksPreview | null>("cmd_preview_worktree_hooks", { repoPath: repo });
      if ($repoStore.currentPath === repo) hooksPreview = preview;
    } catch (err: unknown) {
      if ($repoStore.currentPath === repo) hooksError = reportPanelError("worktrees", err);
    } finally {
      if (tabScope.isCurrent(epoch)) hooksBusy = false;
    }
  }

  async function approveHooks() {
    const repo = $repoStore.currentPath;
    const shown = hooksPreview;
    if (!repo || !shown) return;
    const epoch = tabScope.epoch;
    hooksBusy = true;
    hooksError = null;
    try {
      await invoke("cmd_approve_worktree_hooks", { repoPath: repo, content: shown.content });
    } catch (err: unknown) {
      const message = reportPanelError("worktrees", err);
      if (tabScope.isCurrent(epoch)) hooksError = message;
    } finally {
      if (tabScope.isCurrent(epoch)) hooksBusy = false;
    }
    if (tabScope.isCurrent(epoch)) await readHooksPreview();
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
  /** Whether that click named changed files to discard: only then may the second one force. */
  let removeNamedCost = false;
  let mergeTarget: MutationTarget | null = null;
  let forkConfirmPath = $state<string | null>(null);
  let forkingPath = $state<string | null>(null);
  let forkTarget: MutationTarget | null = null;
  let forkTimer: ReturnType<typeof setTimeout> | null = null;
  let isRepairing = $state(false);
  let movingPath = $state<string | null>(null);
  let moveDestination = $state("");
  let isMoving = $state(false);
  let moveTarget: MutationTarget | null = null;
  /** Rows with a lock or unlock in flight: a second click waits for the first, whose answer decides which one it is. */
  const locking = new Set<string>();
  let mergeTimer: ReturnType<typeof setTimeout> | null = null;
  let aiSummaries = $state<Record<string, string>>({});
  let loadingSummaries = $state<Record<string, boolean>>({});
  let batchSelected = $state<Set<string>>(new Set());
  let batchRemoveWorktrees = $state(true);
  let batchVerifyInScratch = $state(true);
  /** The person's own setting, or null until it is read. Never taken from a repository. */
  let restackSetting = $state<PostLandRestackMode | null>(null);
  let autoResolveSetting = $state<boolean | null>(null);
  /** Why what is saved has no effect in this run, if so. */
  let autoResolveUnavailable = $state<string | null>(null);
  let autoResolveBusy = $state(false);
  let autoResolveError = $state<string | null>(null);
  let restackSettingBusy = $state(false);
  let restackSettingError = $state<string | null>(null);
  let restackRecords = $state<RestackRecord[]>([]);
  let restackRecordsError = $state<string | null>(null);
  let batchBusy = $state(false);
  let batchConfirm = $state(false);
  let batchResult = $state<WorktreeMergeBatchResult | null>(null);
  let trainStatus = $state<LandQueueStatusSnapshot | null>(null);
  let landQueueWatch: LandQueueWatch | null = null;
  /** What the setting comes to in this repository; a live event does not carry it. */
  let restackModeHere = $state("");
  let restackBusy = $state<string | null>(null);
  let restackError = $state<string | null>(null);
  let restackLeftOut = $state<string | null>(null);
  /** What the last single merge settled by rule: kept here, because its notice goes away. */
  let mergeSettled = $state<{ branch: string; target: string; files: AutoResolvedFile[] } | null>(null);
  /** Why nothing can be restacked in this repository, or null. */
  let restackUnavailable = $state<string | null>(null);
  const earlierRestacks = $derived(restacksToShow(restackRecords, batchResult?.restack_id ?? null));
  let batchPlan = $state<MergeQueuePlanReport | null>(null);
  let batchPlanBusy = $state(false);
  let batchPlanError = $state<string | null>(null);
  let batchPlanGuard: AsyncGuard | null = null;
  let inflight: AsyncGuard | null = null;

  const reviewQueue = $derived(worktreeReviewQueue(worktrees));
  const reviewQueueIndex = $derived(
    reviewQueue.findIndex((wt) => wt.path === $currentRepoPath),
  );
  const eligibleLand = $derived(eligibleLandWorktrees(worktrees));
  /**
   * Live task attempts, read once per load when this repository has a
   * GitPulse task worktree (the host's own attempt worktrees), so its row can say
   * which task it is and what its agent is doing — and open that task. Not a
   * poll: the panel reloads on the same triggers it always did.
   */
  let liveRuns = $state<TaskRun[]>([]);
  let confirmTimer: ReturnType<typeof setTimeout> | null = null;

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
  const branchesStore = repoStore.branches;
  const pullRequestOf = $derived(
    localBranchPullRequests($currentPullRequests.byHead, $branchesStore, {
      defaultBranch: $repoStore.defaultBranch,
      remote: $currentPullRequests.read?.remote,
    }),
  );
  $effect(() => {
    void $currentRepoPath;
    void generation;
    void $trustExtended;
    untrack(() => void load());
    return () => {
      // A load that outlives its repo/generation must not apply: the next
      // effect run (or unmount) cancels it here, and load() re-checks below.
      inflight?.cancel();
      batchPlanGuard?.cancel();
      // Disarm any pending removal confirm; it must not leak across repos.
      if (confirmTimer !== null) clearTimeout(confirmTimer);
      confirmTimer = null;
      removingPath = null;
      removeNote = null;
      checkingRemoval = null;
      removeTarget = null;
      mergeTarget = null;
      if (mergeTimer !== null) clearTimeout(mergeTimer);
      mergeTimer = null;
      mergeConfirmPath = null;
      mergingPath = null;
      forkTarget = null;
      if (forkTimer !== null) clearTimeout(forkTimer);
      forkTimer = null;
      forkConfirmPath = null;
      forkingPath = null;
      movingPath = null;
      moveDestination = "";
      moveTarget = null;
    };
  });

  /**
   * Mounted once per window, so a tab switch re-points the store and nothing
   * else. The list above is the previous repository's until `load()` answers,
   * and the effect that starts it deliberately leaves the list alone on a
   * same-repository reload (a refresh must not blank it) — so the repository
   * change itself is what clears the rows, the task bindings, summaries, the
   * add-worktree form and any error. It runs before the DOM updates, so the
   * old repository's worktrees are never painted under the new one's name.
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
      isRepairing = false;
      isMoving = false;
      movingPath = null;
      moveDestination = "";
      moveTarget = null;
      isLoading = path !== null;
      isCreating = false;
      showAddForm = false;
      newPath = "";
      newBranch = "";
      startPoint = "";
      useExisting = false;
      existingBranch = "";
      cowCaches = true;
      seedDevmap = true;
      zeroCopyDevmap = false;
      sparsePathsInput = "";
      // The hooks consent belongs to the repository it was read for: a ticked
      // box and a preview of that repository's `.gitpulse/hooks` must not be
      // offered for approval under the next one.
      runHooks = false;
      hooksPreview = null;
      hooksError = null;
      hooksBusy = false;
      forkTarget = null;
      if (forkTimer !== null) clearTimeout(forkTimer);
      forkTimer = null;
      forkConfirmPath = null;
      forkingPath = null;
      batchSelected = new Set();
      batchConfirm = false;
      batchBusy = false;
      batchResult = null;
      trainStatus = null;
      restackModeHere = "";
      restackRecords = [];
      restackRecordsError = null;
      restackBusy = null;
      restackError = null;
      restackLeftOut = null;
      restackUnavailable = null;
      mergeSettled = null;
      batchPlanGuard?.cancel();
      batchPlan = null;
      batchPlanBusy = false;
      batchPlanError = null;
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
      void landQueueWatch?.refresh();
      void loadRestacks(repo, guard);
    } catch (err: unknown) {
      if (!guard.isLive()) return;
      error = reportPanelError("worktrees", err);
    } finally {
      if (guard.isLive()) isLoading = false;
    }
  }

  $effect(() => {
    const repo = $currentRepoPath;
    if (!repo) return;
    const watch = watchLandQueue({
      listen: (handler) =>
        isTauri()
          ? listen<LandQueueTrainEvent>(LAND_QUEUE_TRAIN_EVENT, (ev) => handler(ev.payload))
          : Promise.resolve(() => {}),
      status: () => invoke<LandQueueStatusSnapshot>("cmd_land_queue_status", { repoPath: repo, targetBranch: null }),
      show: (status) => {
        trainStatus = status;
        restackModeHere = status.post_land_restack_mode;
      },
    });
    landQueueWatch = watch;
    return () => {
      watch.stop();
      if (landQueueWatch === watch) landQueueWatch = null;
    };
  });

  /** The setting, and earlier restacks that were interrupted or can be undone. */
  async function loadRestacks(repo: string, guard: AsyncGuard) {
    try {
      const view = await invoke<ToolConfigView>("cmd_tool_config_get");
      if (!guard.isLive()) return;
      restackSetting = view.config.land_queue?.post_land_restack ?? "suggest";
      autoResolveSetting = view.config.land_queue?.auto_resolve_conflicts ?? false;
      autoResolveUnavailable = view.auto_resolve_unavailable ?? null;
      const records = await invoke<RestackRecord[]>("cmd_post_land_restacks", { repoPath: repo });
      if (!guard.isLive()) return;
      restackRecords = records;
      restackRecordsError = null;
      const why = await invoke<string | null>("cmd_restack_unavailable", { repoPath: repo });
      if (guard.isLive()) restackUnavailable = why;
    } catch (err: unknown) {
      if (guard.isLive()) restackRecordsError = reportPanelError("worktrees", err);
    }
  }

  /** The checkbox shows what is saved: turning it on can be declined in the dialog. */
  async function saveAutoResolveSetting(on: boolean) {
    autoResolveBusy = true;
    autoResolveError = null;
    try {
      autoResolveSetting = await invoke<boolean>("cmd_set_auto_resolve_conflicts", { on });
    } catch (err: unknown) {
      autoResolveError = reportPanelError("worktrees", err);
    } finally {
      autoResolveBusy = false;
    }
  }

  async function saveRestackSetting(select: HTMLSelectElement) {
    const mode = select.value as PostLandRestackMode;
    // Until it is saved the control shows what still applies.
    select.value = restackSetting ?? "";
    restackSettingBusy = true;
    restackSettingError = null;
    try {
      restackSetting = await invoke<PostLandRestackMode>("cmd_set_post_land_restack", { mode });
      await load();
    } catch (err: unknown) {
      restackSettingError = reportPanelError("worktrees", err);
    } finally {
      restackSettingBusy = false;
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
      const view = await invoke<TaskView>("cmd_task_view", { repoPath: repo });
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
      const { openTaskForRun } = await import("../workbench/taskOpen");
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

  async function toggleLock(wt: WorktreeInfo) {
    const target = repoStore.captureTarget();
    if (!target || locking.has(wt.path)) return;
    const epoch = tabScope.epoch;
    locking.add(wt.path);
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
      locking.delete(wt.path);
    }
  }

  async function prune() {
    // The repository the click was made in, held across the queue.
    const target = repoStore.captureTarget();
    if (!target) return;
    const epoch = tabScope.epoch;
    const outcome = await repoStore.pruneWorktrees(target);
    if (!reportFailure(outcome, "Couldn't prune worktrees")) return;
    // `load()` reads the ACTIVE repository; after a switch that is not the
    // one this prune was for.
    if (!tabScope.isCurrent(epoch)) return;
    await load();
  }

  /** The move or repair is done: tabs, stored state, and what did not follow. */
  async function afterRelocation(done: Relocation | undefined) {
    if (!done) return;
    await followRelocation(
      done,
      repoStore,
      () => ({ openTabs: get(repoStore).openTabs, activeId: get(repoStore).activeTabId }),
      browserStorage(),
    );
    const left = notFollowedNotice(done);
    if (left) toastStore.warning(left);
  }

  /**
   * Repairs the links of every worktree, or records `moved` at its new folder.
   * The folders something is written into are named first: whose they are by now
   * only the person can know for certain. False when it was not done.
   */
  async function repairLinks(target: MutationTarget, moved: MovedByHand | null, epoch: number): Promise<boolean> {
    let preview: RepairPreview;
    try {
      preview = await invoke<RepairPreview>("cmd_worktree_repair_preview", { repoPath: target.path });
    } catch (e: unknown) {
      const message = reportPanelError("worktrees", e);
      if (tabScope.isCurrent(epoch)) error = message;
      return false;
    }
    const question = repairQuestion(moved, preview);
    if (question !== null) {
      const agreed = await askConfirm({ title: "Repair worktree links", message: question, confirmLabel: "Repair" });
      if (!agreed) return false;
    }
    const outcome = await repoStore.repairWorktree({ moved, getsGitFile: preview.gets_git_file }, target, true);
    if (!outcome.ok) {
      showFailure(outcome, "Couldn't repair worktrees", epoch);
      return false;
    }
    await afterRelocation(outcome.output);
    return true;
  }

  async function repair() {
    const target = repoStore.captureTarget();
    if (!target || isRepairing) return;
    const epoch = tabScope.epoch;
    isRepairing = true;
    error = null;
    try {
      if ((await repairLinks(target, null, epoch)) && tabScope.isCurrent(epoch)) await load();
    } finally {
      if (tabScope.isCurrent(epoch)) isRepairing = false;
    }
  }

  function toggleMoveForm(wt: WorktreeInfo) {
    if (movingPath === wt.path) {
      cancelMove();
      return;
    }
    moveTarget = repoStore.captureTarget();
    movingPath = wt.path;
    moveDestination = wt.path;
  }

  function cancelMove() {
    movingPath = null;
    moveDestination = "";
    moveTarget = null;
  }

  /** Moves the folder, or records where somebody moved it to. */
  async function submitMove(wt: WorktreeInfo) {
    const target = moveTarget;
    const destinationPath = moveDestination.trim();
    if (!target || !destinationPath || isMoving) return;
    const unsaved = unsavedIn(wt.path);
    if (unsaved.length > 0) {
      error = `Save or discard your edits in this worktree first: ${unsaved.join(", ")}`;
      return;
    }
    const epoch = tabScope.epoch;
    isMoving = true;
    error = null;
    try {
      if (wt.is_prunable) {
        const moved = { recorded: wt.path, now_at: destinationPath };
        if (!(await repairLinks(target, moved, epoch))) return;
      } else {
        const outcome = await repoStore.moveWorktree(wt.path, destinationPath, target, true);
        if (!outcome.ok) return showFailure(outcome, "Couldn't move the worktree", epoch);
        await afterRelocation(outcome.output);
      }
      if (tabScope.isCurrent(epoch)) cancelMove();
      if (!repoStore.targetIsActive(target)) return;
      await load();
    } finally {
      if (tabScope.isCurrent(epoch)) isMoving = false;
    }
  }

  async function create() {
    const target = repoStore.captureTarget();
    const targetPath = newPath.trim();
    const branch = useExisting ? "" : newBranch.trim();
    const base = useExisting ? existingBranch : startPoint.trim();
    const sparsePaths = sparsePathsInput
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean);
    if (!target || !targetPath || (useExisting && !base)) return;
    const epoch = tabScope.epoch;
    isCreating = true;
    error = null;
    try {
      const outcome = await repoStore.addWorktree(
        {
          targetPath,
          newBranch: branch || null,
          startPoint: base || null,
          detach: !useExisting && !branch,
          cowCaches,
          runHooks,
          seedDevmap,
          zeroCopyDevmap,
          sparsePaths: sparsePaths.length > 0 ? sparsePaths : null,
        },
        target,
        true,
      );
      if (!outcome.ok) return showFailure(outcome, "Couldn't create the worktree", epoch);
      // Created, but not everything it was asked to do happened. Said now,
      // while the reader still knows which worktree they just made.
      for (const notice of worktreeSetupNotices(outcome.output ?? {}, "create")) toastStore.warning(notice);
      if (!repoStore.targetIsActive(target)) return;
      newPath = "";
      newBranch = "";
      startPoint = "";
      useExisting = false;
      existingBranch = "";
      sparsePathsInput = "";
      showAddForm = false;
      await load();
    } finally {
      // A create started in the repository left behind has no say over the
      // new one's button; the switch already cleared the flag.
      if (tabScope.isCurrent(epoch)) isCreating = false;
    }
  }

  /** Armed-confirm label; names the discard cost when changes would be lost. */
  function removeArmTitle(wt: WorktreeInfo): string {
    if (checkingRemoval === wt.path) return "Checking its submodules…";
    if (removingPath !== wt.path) return "Remove this worktree";
    if (wt.dirty_files === null || wt.dirty_files === undefined) {
      return "Not scanned for changes — click again to try a clean remove";
    }
    return wt.dirty_files > 0
      ? `Discard ${wt.dirty_files} changed files? ${removeNote ? `${removeNote} ` : ""}Click again to remove`
      : "Click again to remove";
  }

  /**
   * A worktree whose `pre_remove` hook keeps failing could otherwise never be
   * removed here, since a clean one is never forced. Any other failure, and a
   * declined offer, come back as they are.
   */
  async function offerPastFailedHook(
    outcome: MutationOutcome<WorktreeRemoval>,
    targetPath: string,
    target: MutationTarget,
  ): Promise<MutationOutcome<WorktreeRemoval>> {
    if (outcome.ok || ipcErrorKind(outcome.cause) !== "pre_remove_hook_failed") return outcome;
    const agreed = await askConfirm({
      title: "Remove the worktree anyway?",
      message: `${outcome.error}\n\nThe hook runs once more, and the worktree is removed even if it fails again. Files that are not committed there are deleted too.`,
      confirmLabel: "Remove anyway",
      destructive: true,
    });
    if (!agreed || !repoStore.targetIsActive(target)) return outcome;
    return repoStore.removeWorktree(targetPath, true, target, true);
  }

  async function remove(wt: WorktreeInfo) {
    const targetPath = wt.path;
    // Two-step confirm: the first click arms, the second removes. No native
    // dialog, so the flow stays keyboard-reachable and testable. The arming
    // timer is tracked so destroy (effect cleanup above) can clear it.
    if (removingPath !== wt.path) {
      if (checkingRemoval === wt.path) return;
      const armed = repoStore.captureTarget();
      if (!armed) return;
      const namesCost = (wt.dirty_files ?? 0) > 0;
      let note: string | null = null;
      removingPath = null;
      checkingRemoval = targetPath;
      // Only a forced removal deletes them; the host refuses the other one.
      if (namesCost) {
        note = await submoduleLossNote(targetPath);
        // The repository changed, or another row was clicked since.
        if (checkingRemoval !== targetPath) return;
      }
      checkingRemoval = null;
      if (!repoStore.targetIsActive(armed)) return;
      removeNote = note;
      removeNamedCost = namesCost;
      removeTarget = armed;
      removingPath = wt.path;
      if (confirmTimer !== null) clearTimeout(confirmTimer);
      confirmTimer = setTimeout(() => {
        confirmTimer = null;
        if (removingPath === wt.path) removingPath = null;
      }, note ? 8000 : 4000);
      return;
    }
    removingPath = null;
    const target = removeTarget;
    removeTarget = null;
    if (!target) return;
    const epoch = tabScope.epoch;
    // --force destroys uncommitted work. An unscanned worktree (null) is
    // not a verified-clean one: never force-remove it. A scanned dirty
    // tree is force-removed only after the armed confirm named the cost.
    const force = removeNamedCost && typeof wt.dirty_files === "number" && wt.dirty_files > 0;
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
    const done = force ? outcome : await offerPastFailedHook(outcome, targetPath, target);
    if (!done.ok) return showFailure(done, "Couldn't remove the worktree", epoch);
    // The worktree is gone; files that could not be deleted after it are a notice, not a failure.
    for (const notice of worktreeSetupNotices(done.output ?? {}, "remove")) toastStore.warning(notice);
    // T-F09: a tab on the removed directory is stranded on a deleted path,
    // active or not. Only the active one used to close; a background tab
    // stayed open, held a tab slot, and was re-reported by every workspace
    // sync. Closing the active one activates a surviving neighbor.
    const stranded = $repoStore.openTabs.find((tab) => tab.path === targetPath);
    if (stranded) await repoStore.closeTab(stranded.id);
    if (!repoStore.targetIsActive(target)) return;
    await load();
  }

  function open(wt: WorktreeInfo) {
    void repoStore.openRepo(wt.path);
  }

  async function forkLane(wt: WorktreeInfo) {
    if (forkingPath === wt.path) return;
    if (forkConfirmPath !== wt.path) {
      const armed = repoStore.captureTarget();
      if (!armed) return;
      forkTarget = armed;
      forkConfirmPath = wt.path;
      if (forkTimer !== null) clearTimeout(forkTimer);
      forkTimer = setTimeout(() => {
        forkTimer = null;
        if (forkConfirmPath === wt.path) {
          forkConfirmPath = null;
          forkTarget = null;
        }
      }, 4000);
      return;
    }
    forkConfirmPath = null;
    if (forkTimer !== null) {
      clearTimeout(forkTimer);
      forkTimer = null;
    }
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
          cowCaches,
          runHooks,
          seedDevmap,
          zeroCopyDevmap,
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
      if (tabScope.isCurrent(epoch)) forkingPath = null;
    }
  }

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

  /** Keeps the armed merge confirm open for another few seconds; the squash choice counts as attention. */
  function holdMergeConfirm(path: string) {
    if (mergeTimer !== null) clearTimeout(mergeTimer);
    mergeTimer = setTimeout(() => {
      mergeTimer = null;
      if (mergeConfirmPath === path) mergeConfirmPath = null;
    }, 4000);
  }

  async function mergeTeardown(wt: WorktreeInfo) {
    if (mergingPath === wt.path) return;
    if (mergeConfirmPath !== wt.path) {
      const armed = repoStore.captureTarget();
      if (!armed) return;
      mergeTarget = armed;
      mergeConfirmPath = wt.path;
      mergeSquash = squashesByDefault(wt.branch);
      holdMergeConfirm(wt.path);
      return;
    }
    mergeConfirmPath = null;
    const target = mergeTarget;
    mergeTarget = null;
    // The choice the confirmed row was showing. `mergeSquash` belongs to
    // whichever row is armed, and arming another while the trust check below is
    // out would change what this row sends.
    const squash = mergeSquash;
    if (!target) return;
    const epoch = tabScope.epoch;
    // The worktrees of the repository that is merged, read before anything is waited
    // for: by the time the merge answers, the panel can show another repository.
    const family = new Set(worktrees.map((one) => one.path));
    mergingPath = wt.path;
    error = null;
    mergeSettled = null;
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
      const settled = merged.auto_resolved?.length
        ? { branch: merged.merged_branch, target: merged.target_branch, files: merged.auto_resolved }
        : null;
      if (tabScope.isCurrent(epoch)) mergeSettled = settled;
      // The teardown removed the directory: a tab on it is stranded whether
      // or not it is the active one (T-F09, same as remove()). A worktree
      // that is still there keeps its tab.
      const stranded = merged.worktree_removed ? $repoStore.openTabs.find((tab) => tab.path === wt.path) : undefined;
      if (stranded) {
        await repoStore.closeTab(stranded.id);
        // Closing the tab in front clears this panel. The list stays when the next
        // tab is a worktree of the same repository.
        await tick();
        if (settled && family.has($repoStore.currentPath ?? "")) mergeSettled = settled;
      }
      if (!repoStore.targetIsActive(target)) return;
      await load();
    } finally {
      mergingPath = null;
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
    if (!target) return;
    const epoch = tabScope.epoch;
    const outcome = await repoStore.worktreeCowSync(wt.path, target);
    if (!reportFailure(outcome, "Couldn't sync the build cache")) return;
    if (!tabScope.isCurrent(epoch)) return;
    await load();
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

  async function stepReviewWorktree(delta: 1 | -1) {
    const next = stepReviewQueue(reviewQueue, $currentRepoPath, delta);
    if (!next) {
      toastStore.info("No worktrees in review queue.");
      return;
    }
    if (isCleanAheadWorktree(next) && next.branch) {
      // The branches are the repository's, the same in every worktree.
      const base = laneReviewBase($repoStore.branches, next.branch, $repoStore.defaultBranch);
      if (!base) {
        toastStore.error("Couldn't tell the default branch, so there is nothing to compare this worktree with.");
        return;
      }
      await selectRangeInCheckout(next.path, base, next.branch);
      return;
    }
    const opened = await repoStore.openRepo(next.path);
    if (opened) {
      void repoStore.previewUncommitted(next.path);
    }
  }

  function clearBatchPlan() {
    batchPlanGuard?.cancel();
    batchPlanGuard = null;
    batchPlan = null;
    batchPlanBusy = false;
    batchPlanError = null;
  }

  function toggleBatchSelect(path: string, checked: boolean) {
    const next = new Set(batchSelected);
    if (checked) next.add(path);
    else next.delete(path);
    batchSelected = next;
    batchConfirm = false;
    clearBatchPlan();
  }

  async function previewBatchPlan() {
    if (batchBusy || batchSelected.size === 0) return;
    const repo = $repoStore.currentPath;
    if (!repo) return;
    const lanes = buildBatchMergeLanes(worktrees, batchSelected, { verifyInScratch: batchVerifyInScratch });
    const targets = lanes.map((lane) => lane.branch);
    if (targets.length === 0) return;
    const epoch = tabScope.epoch;
    batchPlanGuard?.cancel();
    const guard = createAsyncGuard();
    batchPlanGuard = guard;
    batchPlanBusy = true;
    batchPlanError = null;
    try {
      const report = await planWorktreeMergeQueue(repo, null, targets);
      if (!guard.isLive() || !tabScope.isCurrent(epoch) || $repoStore.currentPath !== repo) return;
      batchPlan = report;
    } catch (err: unknown) {
      if (!guard.isLive() || !tabScope.isCurrent(epoch) || $repoStore.currentPath !== repo) return;
      batchPlan = null;
      batchPlanError = reportPanelError("worktrees", err);
    } finally {
      if (guard.isLive() && tabScope.isCurrent(epoch)) batchPlanBusy = false;
    }
  }

  async function runBatchLand() {
    if (batchBusy || batchSelected.size === 0) return;
    if (!batchConfirm) {
      batchConfirm = true;
      if (batchPlan === null && !batchPlanBusy) {
        void previewBatchPlan();
      }
      return;
    }
    batchConfirm = false;
    batchPlanGuard?.cancel();
    batchPlanBusy = false;
    const target = repoStore.captureTarget();
    if (!target) return;
    const epoch = tabScope.epoch;
    batchBusy = true;
    error = null;
    batchResult = null;
    try {
      const lanes = buildBatchMergeLanes(worktrees, batchSelected, { verifyInScratch: batchVerifyInScratch });
      if (lanes.length === 0) return;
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
      if (tabScope.isCurrent(epoch)) {
        batchResult = res;
        restackError = null;
      }
      const landedCount = res.outcomes.filter((o) => o.ok).length;
      const failedCount = res.outcomes.length - landedCount;
      for (const outcome of res.outcomes) {
        if (outcome.worktree_removed && outcome.worktree_path) {
          const stranded = $openTabsStore.find((t) => t.path === outcome.worktree_path);
          if (stranded) await repoStore.closeTab(stranded.id);
        }
      }
      if (failedCount === 0) {
        toastStore.success(`Landed ${landedCount} worktree${landedCount === 1 ? "" : "s"} into ${res.target_branch}.`);
      } else {
        toastStore.warning(`Land Queue: ${landedCount} landed, ${failedCount} held/failed.`);
      }
      if (tabScope.isCurrent(epoch)) {
        batchSelected = new Set();
        clearBatchPlan();
        await load();
      }
    } catch (err: unknown) {
      const msg = reportPanelError("worktrees", err);
      if (tabScope.isCurrent(epoch)) error = msg;
      else toastStore.error(`Land Queue failed: ${msg}`);
    } finally {
      if (tabScope.isCurrent(epoch)) batchBusy = false;
    }
  }

  /** `showFailure`, said beside the stacked branches instead of above the list. */
  function showRestackFailure(outcome: MutationOutcome, what: string, epoch: number) {
    if (outcome.ok) return;
    if (outcome.refused || !tabScope.isCurrent(epoch)) return showFailure(outcome, what, epoch);
    restackError = `${what}: ${reportPanelError("worktrees", outcome.cause ?? outcome.error)}`;
  }

  async function runRestack(step: PostLandRestackStep) {
    const target = repoStore.captureTarget();
    const repo = $repoStore.currentPath;
    if (!target || !repo || restackBusy !== null) return;
    const epoch = tabScope.epoch;
    restackBusy = step.branch;
    restackError = null;
    restackLeftOut = null;
    const failed: { outcome?: MutationOutcome } = {};
    try {
      const { branch, onto, fork_point: forkPoint } = step;
      const asked = await askAndRestack({
        plan: () =>
          invoke<StackRestackPlan[]>("cmd_plan_restack", { repoPath: repo, branch, onto, forkPoint, above: false }),
        confirm: async (message, branches) => {
          const agreed = await askConfirm({
            title: "Restack branch",
            message: step.note ? `${message}\n\n${withUnseenShown(`${step.branch}: ${step.note}`)}.` : message,
            confirmLabel: branches === 1 ? "Restack" : `Restack ${branches} branches`,
          });
          return agreed && tabScope.isCurrent(epoch);
        },
        restack: async (plan, agreed) => {
          const outcome = await repoStore.restackBranch(plan, agreed, target, true);
          if (!outcome.ok) {
            failed.outcome = outcome;
            throw outcome.cause ?? new Error(outcome.error);
          }
          if (!outcome.output) throw new Error(`Restacking ${plan.branch} gave no answer.`);
          return outcome.output;
        },
      });
      if (asked.declined) return;
      const told = describeRestacks([], asked.done, null);
      if (asked.done.some((done) => done.note)) toastStore.warning(told);
      else toastStore.success(told);
      if (!tabScope.isCurrent(epoch)) return;
      if (batchResult) {
        batchResult = {
          ...batchResult,
          restack_steps: withRestacked(batchResult.restack_steps ?? [], step.branch),
        };
      }
      restackLeftOut = describeLeftOut(asked.done.flatMap((done) => done.left_out));
      await load();
    } catch (err: unknown) {
      const what = withUnseenShown(`Couldn't restack ${step.branch}`);
      const { outcome } = failed;
      if (outcome) showRestackFailure(outcome, what, epoch);
      else if (tabScope.isCurrent(epoch)) restackError = `${what}: ${reportPanelError("worktrees", err)}`;
      else toastStore.error(`${what}: ${reportPanelError("worktrees", err)}`);
      // It can fail after branches moved. The message says so, and the rows have to.
      if (tabScope.isCurrent(epoch)) await load();
    } finally {
      if (tabScope.isCurrent(epoch)) restackBusy = null;
    }
  }

  async function undoRestack(id: string) {
    const target = repoStore.captureTarget();
    if (!target || restackBusy !== null) return;
    const epoch = tabScope.epoch;
    restackBusy = id;
    restackError = null;
    try {
      const outcome = await repoStore.undoPostLandRestack(id, target, true);
      if (!outcome.ok) return showRestackFailure(outcome, "Couldn't undo the restack", epoch);
      const record = outcome.output;
      const { text, look } = describeUndo(record);
      if (look) toastStore.warning(text);
      else toastStore.success(text);
      if (!tabScope.isCurrent(epoch)) return;
      restackLeftOut = look ? text : null;
      if (record && batchResult?.restack_id === id) {
        batchResult = {
          ...batchResult,
          restack_steps: record.steps,
          restack_id: record.undone ? null : id,
        };
      }
      await load();
    } finally {
      if (tabScope.isCurrent(epoch)) restackBusy = null;
    }
  }

  async function dismissRestack(id: string) {
    const repo = $repoStore.currentPath;
    if (!repo || restackBusy !== null) return;
    const epoch = tabScope.epoch;
    restackBusy = id;
    restackError = null;
    try {
      await invoke("cmd_acknowledge_post_land_restack", { repoPath: repo, id });
      if (tabScope.isCurrent(epoch)) await load();
    } catch (err: unknown) {
      if (tabScope.isCurrent(epoch)) restackError = reportPanelError("worktrees", err);
    } finally {
      if (tabScope.isCurrent(epoch)) restackBusy = null;
    }
  }

  let wtBracketPrefix: "[" | "]" | null = null;
  let wtBracketTimer: ReturnType<typeof setTimeout> | null = null;

  let panelRoot: HTMLDivElement | undefined = $state();

  function onWorktreeWindowKeydown(event: KeyboardEvent) {
    if (event.defaultPrevented || event.metaKey || event.ctrlKey || event.altKey) return;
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
          if (reviewQueue.length > 0) {
            event.preventDefault();
            void stepReviewWorktree(seqHit.action === "worktree.next_review" ? 1 : -1);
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
    if (event.key.toLowerCase() === "l" && wtBracketPrefix && reviewQueue.length > 0) {
      const delta = wtBracketPrefix === "]" ? 1 : -1;
      wtBracketPrefix = null;
      event.preventDefault();
      void stepReviewWorktree(delta);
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
        void stepReviewWorktree(action === "worktree.next_review" ? 1 : -1);
      }
    };
    window.addEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
    return () => window.removeEventListener(KEYMAP_ACTION_EVENT, onKeymapAction);
  });
</script>

<svelte:window onkeydown={onWorktreeWindowKeydown} />

<div bind:this={panelRoot}>
  <div class="gp-label flex items-center justify-between px-2 mb-1">
    <span class="flex items-center gap-1.5">
      <FolderGit2 size={11} />
      <span>Worktrees ({worktrees.length})</span>
    </span>
    <div class="flex items-center gap-1">
      <button
        onclick={repair}
        disabled={isRepairing}
        title={isRepairing ? "Repairing worktree links…" : "Repair worktree administrative links"}
        aria-label="Repair worktree links"
        class="p-0.5 rounded-full {isRepairing ? 'opacity-50 cursor-not-allowed' : 'hover:bg-surfaceHover hover:text-accent'} transition-colors"
      >
        <Wrench size={11} class={isRepairing ? "animate-spin" : ""} />
      </button>
      <button
        onclick={prune}
        title="Prune stale worktree metadata"
        aria-label="Prune stale worktree metadata"
        class="p-0.5 rounded-full hover:bg-surfaceHover hover:text-accent transition-colors"
      >
        <Eraser size={11} />
      </button>
      <button
        onclick={() => (showAddForm = !showAddForm)}
        title="Create a linked worktree for a parallel task"
        aria-label="Create worktree"
        class="p-0.5 rounded-full hover:bg-surfaceHover hover:text-accent transition-colors"
      >
        <Plus size={12} />
      </button>
    </div>
  </div>

  {#if showAddForm}
    <form
      class="gp-card mx-1 mb-1 p-2.5 space-y-1.5"
      onsubmit={(e) => {
        e.preventDefault();
        void create();
      }}
    >
      <input
        bind:value={newPath}
        aria-label="Worktree path"
        placeholder="/absolute/path for the worktree"
        required
        class="gp-field w-full font-mono"
      />
      <div class="gp-segmented p-0.5! inline-flex" role="group" aria-label="What the worktree checks out">
        <button
          type="button"
          class="gp-seg-btn px-1.5! text-micro"
          aria-pressed={!useExisting}
          data-active={!useExisting ? "true" : "false"}
          onclick={() => (useExisting = false)}
        >
          New branch
        </button>
        <button
          type="button"
          class="gp-seg-btn px-1.5! text-micro"
          aria-pressed={useExisting}
          data-active={useExisting ? "true" : "false"}
          onclick={() => (useExisting = true)}
        >
          Existing branch
        </button>
      </div>
      {#if useExisting}
        <select
          class="gp-select w-full font-mono"
          data-size="sm"
          bind:value={existingBranch}
          aria-label="Branch to check out"
          data-testid="worktree-existing-branch"
          required
        >
          <option value="" disabled>Choose a branch…</option>
          {#each branchChoices as choice (choice.name)}
            <option value={choice.name} disabled={choice.heldBy !== null}>
              {choice.name}{choice.heldBy === null ? "" : ` (checked out in ${choice.heldBy})`}
            </option>
          {/each}
        </select>
      {:else}
        <div class="flex gap-1.5">
          <input
            bind:value={newBranch}
            aria-label="New branch name"
            placeholder="new branch (optional)"
            class="gp-field flex-1 min-w-0 font-mono"
          />
          <input
            bind:value={startPoint}
            aria-label="Start point"
            placeholder="start point"
            class="gp-field flex-1 min-w-0 font-mono"
          />
        </div>
        <LazyView
          load={loadBranchNameSuggestion}
          name="branch name suggestions"
          props={{ onUse: (name: string) => (newBranch = name) }}
        />
      {/if}
      <input
        bind:value={sparsePathsInput}
        placeholder="sparse paths, comma-separated (optional, e.g. src/auth)"
        aria-label="Sparse checkout paths"
        class="gp-field w-full font-mono"
      />
      <Checkbox label="Share build caches (reflink / clonefile)" checked={cowCaches} onchange={(next) => (cowCaches = next)} />
      <Checkbox label="Seed the code map index (copy-on-write clone, then built here)" checked={seedDevmap} onchange={(next) => (seedDevmap = next)} />
      <Checkbox
        label="Link to the main code map instead of copying it (Waylode only)"
        description="Only Waylode reads the link; the code map tool that agents run does not, and builds a full index beside it."
        checked={zeroCopyDevmap}
        onchange={(next) => (zeroCopyDevmap = next)}
      />
      <Checkbox
        label="Run repository hooks (.gitpulse/hooks)"
        checked={runHooks}
        onchange={(next) => {
          runHooks = next;
          readHooksPreview();
        }}
      />
      {#if runHooks}
        <div class="rounded-xl bg-surface p-1.5 text-micro text-textMuted" data-testid="worktree-hooks-consent" data-waylode-protected="true">
          {#if hooksError}
            <p role="alert" class="text-danger">{hooksError}</p>
          {:else if hooksBusy && !hooksPreview}
            <p>Reading the hooks file…</p>
          {:else if !hooksPreview}
            <p>This repository has no hooks file.</p>
          {:else}
            <p>
              {hooksPreview.file} runs these as shell commands in the new worktree, when merging, and before a worktree is removed:
            </p>
            <pre class="mt-1 max-h-32 overflow-auto whitespace-pre-wrap font-mono text-textPrimary">{hooksPreview.content}</pre>
            {#if hooksPreview.approved}
              <p class="mt-1">Approved. Editing the file asks again.</p>
            {:else}
              <p class="mt-1">Not approved: nothing runs until you approve exactly this text.</p>
              <button type="button" class="gp-btn mt-1" data-variant="primary" data-size="sm" disabled={hooksBusy} onclick={approveHooks}>
                Approve these hooks
              </button>
            {/if}
          {/if}
        </div>
      {/if}
      <div class="flex items-center justify-between">
        <span class="text-micro text-textMuted">
          {useExisting ? "A branch can be checked out in one worktree at a time." : "No branch name creates a detached checkout."}
        </span>
        <button type="submit" disabled={isCreating || !newPath.trim() || (useExisting && !existingBranch)} class="gp-btn" data-variant="primary" data-size="sm">
          {isCreating ? "Adding…" : "Add"}
        </button>
      </div>
    </form>
  {/if}

  {#if error}
    <div role="alert" class="gp-notice mx-1 mb-1" data-tone="danger" title={error}>{error}</div>
  {/if}

  {#if reviewQueue.length > 0 || eligibleLand.length > 0}
    <div class="mx-1 mb-1.5 rounded-xl bg-surface/65 border border-edgeSoft px-2 py-1.5 space-y-1.5 text-micro" data-testid="worktrees-queue-bar">
      {#if reviewQueue.length > 0}
        <div class="flex items-center justify-between gap-1.5">
          <span class="text-textMuted font-medium" data-testid="worktrees-review-queue-label">
            Review queue: {reviewQueueIndex >= 0 ? `${reviewQueueIndex + 1}/` : ""}{reviewQueue.length} to review
          </span>
          <div class="flex items-center gap-1">
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              data-testid="worktree-queue-prev"
              title="Previous worktree to review ([l)"
              aria-label="Previous worktree to review"
              onclick={() => void stepReviewWorktree(-1)}
            >
              <ChevronLeft size={11} />
            </button>
            <button
              type="button"
              class="gp-icon-btn"
              data-size="sm"
              data-testid="worktree-queue-next"
              title="Next worktree to review (]l)"
              aria-label="Next worktree to review"
              onclick={() => void stepReviewWorktree(1)}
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
            onclick={() => {
              if (batchSelected.size === eligibleLand.length) batchSelected = new Set();
              else batchSelected = new Set(eligibleLand.map((w) => w.path));
              batchConfirm = false;
              clearBatchPlan();
            }}
          >
            {batchSelected.size === eligibleLand.length ? "Clear queue" : `Select ${eligibleLand.length} clean`}
          </button>
          <div class="flex items-center gap-1">
            <button
              type="button"
              class="gp-btn px-1.5! text-micro"
              data-size="sm"
              data-variant="ghost"
              disabled={batchBusy || batchPlanBusy || batchSelected.size === 0}
              data-testid="worktrees-land-plan-btn"
              onclick={() => void previewBatchPlan()}
            >
              {batchPlanBusy ? "Planning…" : "Preview plan"}
            </button>
            <button
              type="button"
              class="gp-btn px-2! text-micro flex items-center gap-1"
              data-size="sm"
              data-variant={batchConfirm ? "danger" : "primary"}
              disabled={batchBusy || batchSelected.size === 0}
              data-testid="worktrees-land-queue-btn"
              onclick={() => void runBatchLand()}
            >
              <Layers size={11} />
              <span>
                {batchBusy
                  ? "Landing…"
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
            onchange={(next) => (batchVerifyInScratch = next)}
          />
          <Checkbox
            label="Remove worktrees after land"
            checked={batchRemoveWorktrees}
            onchange={(next) => (batchRemoveWorktrees = next)}
          />
          <label class="inline-flex items-center gap-1">
            <span>Stacked branches after a landing</span>
            <select
              class="gp-select text-micro"
              data-testid="worktrees-post-land-restack-select"
              aria-describedby="worktrees-restack-explained"
              disabled={restackSetting === null || restackSettingBusy}
              value={restackSetting ?? ""}
              onchange={(e) => void saveRestackSetting(e.currentTarget)}
            >
              {#if restackSetting === null}<option value="">…</option>{/if}
              <option value="off">Off</option>
              <option value="suggest">Suggest</option>
              <option value="auto">Automatic</option>
            </select>
          </label>
          {#if restackSetting !== null}
            <p id="worktrees-restack-explained" class="basis-full" data-testid="worktrees-restack-explained">
              Your setting for every repository. {RESTACK_MODE_EXPLAINED[restackSetting]}
              {#if restackModeHere && restackModeHere !== restackSetting}
                <span class="text-warn" data-testid="worktrees-restack-lowered">
                  Here it is lowered to “{restackModeHere}”.
                </span>
              {/if}
            </p>
          {/if}
          {#if restackUnavailable && restackSetting !== "off"}
            <p class="basis-full text-warn" role="status" data-testid="worktrees-restack-unavailable">
              Nothing can be restacked here: {restackUnavailable}
            </p>
          {/if}
          {#if restackSettingError}
            <p class="basis-full text-danger" role="alert">{restackSettingError}</p>
          {/if}
        </div>
        {#if trainStatus && (trainStatus.active || trainStatus.slots.length > 0 || trainStatus.governor_clamp_reason)}
          <div class="space-y-1 mt-1 rounded-md border border-edgeSoft p-1.5 text-micro" data-testid="worktrees-live-train">
            <div class="flex flex-wrap items-center justify-between gap-1">
              <span class="font-medium">Merge train</span>
              <span class="flex items-center gap-1.5 font-mono text-textMuted">
                <span data-testid="worktrees-train-transition">{trainStatus.transition}</span>
                <span>depth {trainStatus.effective_depth}/{trainStatus.configured_depth}</span>
              </span>
            </div>
            {#if trainStatus.governor_clamp_reason}
              <p class="text-warn" role="status" data-testid="worktrees-train-governor-clamp">
                {trainStatus.governor_clamp_reason}
              </p>
            {/if}
            <div class="flex flex-wrap items-center gap-2 font-mono text-textMuted" data-testid="worktrees-train-telemetry">
              <span>hits {trainStatus.speculative_train_hits}</span>
              <span>inv {trainStatus.train_invalidations}</span>
              <span>bisect {trainStatus.bisection_steps}</span>
              <span>cache {trainStatus.tree_verify_cache_hits}</span>
              <span>cas {trainStatus.cas_attempts}</span>
            </div>
            {#if trainStatus.slots.length > 0}
              <div class="space-y-0.5" data-testid="worktrees-train-slots">
                {#each trainStatus.slots as slot (`${slot.slot_index}-${slot.branches.join(",")}`)}
                  <div class="flex items-center justify-between gap-1 font-mono">
                    <span class="truncate">Slot {slot.slot_index}: {slot.branches.join(", ")}</span>
                    <span class="shrink-0 text-textMuted">{slot.state}</span>
                  </div>
                {/each}
              </div>
            {/if}
          </div>
        {/if}
        {#if batchPlanBusy || batchPlanError || batchPlan}
          <div class="space-y-1 mt-1 rounded-md border border-edgeSoft p-1.5 text-micro" data-testid="worktrees-land-queue-plan">
            {#if batchPlanBusy}
              <p class="text-textMuted" role="status">Planning merge order…</p>
            {:else if batchPlanError}
              <p class="text-danger" role="alert">{batchPlanError}</p>
            {:else if batchPlan}
              <div class="flex flex-wrap items-center justify-between gap-1">
                <span class="font-medium">Merge plan</span>
                <span
                  class={batchPlan.has_conflicts === true
                    ? "text-danger"
                    : batchPlan.has_conflicts === false
                      ? "text-ok"
                      : "text-warn"}
                  data-testid="worktrees-plan-status"
                >
                  {batchPlan.has_conflicts === true
                    ? "Conflicts predicted"
                    : batchPlan.has_conflicts === false
                      ? "Clean plan"
                      : "Not fully checked"}
                </span>
              </div>
              {#if batchPlan.degraded_reason}
                <p class="text-warn" role="status" data-testid="worktrees-plan-degraded">
                  {batchPlan.degraded_reason}
                </p>
              {/if}
              {#if batchPlan.recommended_order.length > 0}
                <div class="font-mono text-textMuted" data-testid="worktrees-plan-order">
                  Order: {batchPlan.recommended_order.join(" → ")}
                </div>
              {/if}
              {#if batchPlan.compatible_batches.length > 0}
                <div class="space-y-0.5" data-testid="worktrees-plan-batches">
                  {#each batchPlan.compatible_batches as batch (batch.batch_index)}
                    <div class="font-mono text-textMuted">
                      Batch {batch.batch_index + 1}: {batch.targets.join(", ")}
                    </div>
                  {/each}
                </div>
              {/if}
            {/if}
          </div>
        {/if}
        {#if batchConfirm}
          <p class="text-warn" role="status">
            Click Confirm Land once more to batch-merge {batchSelected.size} selected branch{batchSelected.size === 1 ? "" : "es"}.
          </p>
        {/if}
      {/if}
      {#if batchResult}
        <div class="space-y-0.5 mt-1 pt-1" data-testid="worktrees-land-queue-result">
          <div class="flex flex-wrap items-center justify-between gap-1 text-micro text-textMuted" data-testid="worktrees-batch-plan-status">
            <span>{batchResult.plan_applied ? "Planned order applied" : "FIFO order"}</span>
            {#if batchResult.plan_degraded_reason}
              <span class="text-warn" data-testid="worktrees-batch-plan-degraded">{batchResult.plan_degraded_reason}</span>
            {/if}
          </div>
          {#if batchResult.governor_clamp_reason}
            <div class="text-micro text-warn" role="status" data-testid="worktrees-batch-governor-clamp">
              {batchResult.governor_clamp_reason}
            </div>
          {/if}
          {#each batchResult.outcomes as out (out.branch)}
            <div class="flex flex-wrap items-center justify-between gap-1 font-mono">
              <span class="flex items-center gap-1 min-w-0">
                <span class="truncate">{out.branch}</span>
                {#if out.plan_batch_index !== undefined && out.plan_batch_index !== null}
                  <span class="text-micro text-textMuted shrink-0" data-testid="worktrees-outcome-batch-index">
                    B{out.plan_batch_index + 1}
                  </span>
                {/if}
              </span>
              <span class="flex items-center gap-1.5 shrink-0">
                <span class={out.ok ? "text-ok" : "text-danger"}>
                  {out.ok ? (out.already_landed ? "already landed" : "landed") : out.error_code ?? "held"}
                </span>
                {#if !out.ok && out.proposal_ref}
                  <button
                    type="button"
                    class="gp-btn px-1.5! text-micro"
                    data-size="sm"
                    data-variant="ghost"
                    data-testid="worktrees-resolve-proposal-btn"
                    onclick={() => openConflictProposal(out.proposal_ref)}
                  >
                    Resolve proposal
                  </button>
                {/if}
              </span>
            </div>
            {#if (out.speculative_train_hits ?? 0) > 0 || (out.train_invalidations ?? 0) > 0 || (out.bisection_steps ?? 0) > 0 || (out.tree_verify_cache_hits ?? 0) > 0 || (out.cas_attempts ?? 0) > 0}
              <div class="text-micro font-mono text-textMuted" data-testid="worktrees-outcome-telemetry">
                hits {out.speculative_train_hits ?? 0} · inv {out.train_invalidations ?? 0} · bisect {out.bisection_steps ?? 0} (d{out.bisection_depth ?? 0}) · cache {out.tree_verify_cache_hits ?? 0} · cas {out.cas_attempts ?? 0}
              </div>
            {/if}
            {#if out.ok && out.auto_resolved?.length}
              <div class="text-micro text-warn" role="status" data-testid="worktrees-outcome-settled">
                {withUnseenShown(settledByRule(out.auto_resolved) ?? "")}
              </div>
              <SettledFiles files={out.auto_resolved} />
            {/if}
            {#if out.ok && out.scan_note}
              <div class="text-micro text-warn" role="status" data-testid="worktrees-outcome-scan">
                {out.scan_note}
              </div>
            {/if}
            {#if out.ok && !out.worktree_removed && out.removal_error}
              <div class="text-micro text-textMuted" data-testid="worktrees-outcome-kept">
                Landed; the worktree was kept: {out.removal_error}
              </div>
            {/if}
            {#if out.ok && out.branch_error}
              <div class="text-micro text-textMuted" data-testid="worktrees-outcome-branch-kept">
                Landed; {out.branch_deleted ? "the branch was deleted" : "the branch was kept"}: {out.branch_error}
              </div>
            {/if}
            {#if out.plan_degraded_reason && out.plan_degraded_reason !== batchResult.plan_degraded_reason}
              <div class="text-micro text-warn">{out.plan_degraded_reason}</div>
            {/if}
          {/each}
          {#if batchResult.restack_note || (batchResult.restack_steps?.length ?? 0) > 0}
            <div class="mt-2 pt-1 space-y-0.5" data-testid="worktrees-restack-steps">
              <div class="flex flex-wrap items-center justify-between gap-1 text-micro text-textMuted">
                <span class="font-medium">Stacked branches</span>
                {#if batchResult.restack_id}
                  {@const id = batchResult.restack_id}
                  <button
                    type="button"
                    class="gp-btn px-1.5! text-micro"
                    data-size="sm"
                    data-variant="ghost"
                    disabled={restackBusy !== null}
                    data-testid="worktrees-undo-restack-btn"
                    onclick={() => void undoRestack(id)}
                  >
                    {restackBusy === id ? "Undoing…" : "Undo restack"}
                  </button>
                {/if}
              </div>
              {#if batchResult.restack_note}
                <p class="text-micro text-warn">{batchResult.restack_note}</p>
              {/if}
              <PostLandRestackSteps
                steps={batchResult.restack_steps ?? []}
                busy={restackBusy}
                unavailable={restackUnavailable}
                onrestack={(step) => void runRestack(step)}
              />
            </div>
          {/if}
        </div>
      {/if}
    </div>
  {/if}

  {#if mergeSettled}
    <div class="px-2 text-micro" data-testid="worktrees-merge-settled">
      <p class="text-warn" role="status">
        {withUnseenShown(`Merged ${mergeSettled.branch} into ${mergeSettled.target}. ${settledByRule(mergeSettled.files) ?? ""}`)}
      </p>
      <SettledFiles files={mergeSettled.files} />
    </div>
  {/if}
  <div class="mx-1 mb-1.5 px-2 text-micro text-textMuted" data-testid="worktrees-auto-resolve">
    <Toggle
      label="Settle simple conflicts by rule"
      description="When you merge or restack one branch, in every repository. Covers imports, manifest keys and lockfile packages both sides added, and edits to separate functions. Waylode names each file afterwards, and runs the repository's checks before such a merge, not before a restack. Landing several together always tries these rules, and checks the result."
      checked={autoResolveSetting === true}
      disabled={autoResolveSetting === null || autoResolveBusy}
      onchange={(next) => void saveAutoResolveSetting(next)}
    />
    {#if autoResolveUnavailable}
      <p class="text-warn" role="status" data-testid="worktrees-auto-resolve-unavailable">
        {autoResolveSetting ? "On, but without effect now. " : ""}{autoResolveUnavailable}.
      </p>
    {/if}
    {#if autoResolveError}
      <p class="text-danger" role="alert">{autoResolveError}</p>
    {/if}
  </div>

  {#if restackError}
    <p class="px-2 text-micro text-danger" role="alert" data-testid="worktrees-restack-error">{restackError}</p>
  {/if}
  {#if restackLeftOut}
    <p class="px-2 text-micro text-textMuted" role="status" data-testid="worktrees-restack-left-out">{restackLeftOut}</p>
  {/if}
  {#if restackRecordsError}
    <p class="px-2 text-micro text-warn" role="status">Couldn't read earlier restacks: {restackRecordsError}</p>
  {/if}
  {#each earlierRestacks as record (record.id)}
    <div class="mx-1 mb-1 px-2 py-1.5 rounded-md border border-edgeSoft space-y-0.5" data-testid="worktrees-earlier-restack">
      <div class="flex flex-wrap items-center justify-between gap-1 text-micro">
        <span class={record.interrupted ? "text-warn" : "text-textMuted"} role="status">
          {record.interrupted
            ? `Waylode stopped while restacking onto ${record.target_branch}. Nothing was continued.`
            : `Last ${record.by_hand ? "" : "automatic "}restack, onto ${record.target_branch}`}
        </span>
        <span class="flex items-center gap-1">
          {#if hasNewTip(record)}
            <button
              type="button"
              class="gp-btn px-1.5! text-micro"
              data-size="sm"
              data-variant="ghost"
              disabled={restackBusy !== null}
              onclick={() => void undoRestack(record.id)}
            >
              {restackBusy === record.id ? "Undoing…" : "Undo restack"}
            </button>
          {/if}
          {#if record.interrupted}
            <button
              type="button"
              class="gp-btn px-1.5! text-micro"
              data-size="sm"
              data-variant="ghost"
              disabled={restackBusy !== null}
              onclick={() => void dismissRestack(record.id)}
            >
              Keep as it is
            </button>
          {/if}
        </span>
      </div>
      <PostLandRestackSteps steps={record.steps} />
      <p class="text-micro text-textMuted">
        The old commits are kept in <code data-testid="worktrees-restack-backup">{record.snapshot_ref}</code>.
      </p>
    </div>
  {/each}

  {#if isLoading && worktrees.length === 0}
    <div class="px-2 py-1"><Skeleton variant="tree-row" count={2} /></div>
  {:else}
    {#if onlyMain && !showAddForm}
      <div class="mx-1 mb-1 px-2 py-1.5 rounded-xl bg-surface/50 text-micro text-textMuted" data-testid="worktrees-empty">
        <p>No linked worktrees yet. A worktree checks out another branch in its own folder, so you can work on two things without stashing.</p>
        <button
          type="button"
          class="gp-btn mt-1"
          data-size="sm"
          onclick={() => (showAddForm = true)}
        >
          <Plus size={10} /> Create worktree
        </button>
      </div>
    {/if}
    <div class="space-y-0.5">
      {#each worktrees as wt (wt.path)}
        {@const pr = pullRequestOf(wt.branch)}
        <div
          class="px-2 py-1 rounded-2xl flex flex-col hover:bg-surfaceHover group transition-colors
            {wt.is_main ? '' : 'ring-1 ring-inset ring-accent/25'}"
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
            title={worktreeRowTitle(wt)}
          >
            <span class="truncate text-meta font-medium text-textPrimary">{wt.name}</span>
            <!-- Glyphs only, never text: the two marks small enough to share
                 line one without taking back what the name just gained. -->
            <span class="ml-auto flex items-center gap-1 shrink-0">
              {#if wt.is_locked}
                <Lock size={10} class="text-textMuted" />
              {/if}
              {#if wt.is_prunable}
                <AlertTriangle size={10} class="text-warn" />
              {/if}
            </span>
          </button>
          <!-- Overlaid, not in flow. In flow, this invisible rail of six buttons
               kept ~98px of line one reserved at all times, and the name gave
               it up: the same truncation the two-line row was built to end.
               It covers the name's tail only while it is shown, and takes no
               clicks while hidden; Tab still reaches it, which is what shows
               it to a keyboard. -->
          <div class="absolute right-0 top-1/2 -translate-y-1/2 flex items-center gap-0.5 rounded-full bg-surfaceHover pl-1 opacity-0 pointer-events-none group-hover:opacity-100 group-hover:pointer-events-auto group-focus-within:opacity-100 group-focus-within:pointer-events-auto">
            <button
              onclick={() => open(wt)}
              title={hasOpenTab(wt) ? "Show tab" : "Open"}
              aria-label={hasOpenTab(wt) ? `Show the open tab for ${wt.name}` : `Open ${wt.name}`}
              class="p-0.5 rounded-full hover:bg-surfaceHover hover:text-accent"
            >
              <ExternalLink size={11} />
            </button>
            <button
              onclick={() => void forkLane(wt)}
              disabled={forkingPath === wt.path}
              title={forkingPath === wt.path ? "Forking…" : forkConfirmPath === wt.path ? "Click Fork once more to create forked worktree" : "Fork this worktree and its Claude session"}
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
                onclick={() => void mergeTeardown(wt)}
                disabled={mergingPath === wt.path}
                title={mergingPath === wt.path ? "Merging…" : "Merge into the default branch and remove this worktree"}
                aria-label="Merge {wt.name} into the default branch and remove it"
                class="p-0.5 rounded-full {mergingPath === wt.path ? 'opacity-50 cursor-not-allowed' : mergeConfirmPath === wt.path ? 'text-warn' : 'hover:bg-surfaceHover hover:text-accent'}"
              >
                <GitMerge size={11} class={mergingPath === wt.path ? "animate-spin" : ""} />
              </button>
              <button
                onclick={() => void syncCowCaches(wt)}
                title="Sync build cache via CoW reflink"
                aria-label="Sync build cache"
                class="p-0.5 rounded-full hover:bg-surfaceHover hover:text-accent"
              >
                <RefreshCw size={10} />
              </button>
              <button
                onclick={() => toggleMoveForm(wt)}
                disabled={isMoving && movingPath === wt.path}
                title={wt.is_prunable ? "This worktree's folder was moved: say where it is now" : "Move this worktree to another folder"}
                aria-label={wt.is_prunable ? `Say where ${wt.name} is now` : `Move ${wt.name}`}
                data-testid="worktree-move"
                class="p-0.5 rounded-full {movingPath === wt.path ? 'text-accent' : 'hover:bg-surfaceHover hover:text-accent'}"
              >
                <FolderInput size={11} />
              </button>
              <button
                onclick={() => void toggleLock(wt)}
                title={wt.is_locked ? "Unlock this worktree" : "Lock this worktree"}
                aria-label={wt.is_locked ? `Unlock ${wt.name}` : `Lock ${wt.name}`}
                class="p-0.5 rounded-full hover:bg-surfaceHover hover:text-accent"
              >
                {#if wt.is_locked}
                  <Unlock size={11} />
                {:else}
                  <Lock size={11} />
                {/if}
              </button>
              <button
                onclick={() => void remove(wt)}
                title={removeArmTitle(wt)}
                aria-label={removeArmTitle(wt)}
                class="p-0.5 rounded-full {removingPath === wt.path ? 'text-danger' : 'hover:text-danger'}"
              >
                <Trash2 size={11} />
              </button>
            {/if}
            <button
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
           Line two: the branch, the session chips, and the change count.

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
            <!-- Before the branch: the branch is what gives way to a narrow sidebar. -->
            {#if pr}<PullRequestChip {pr} repoPath={$currentRepoPath ?? ""} inline />{/if}
            <span
              class="truncate text-micro font-mono text-textMuted"
            >{wt.branch ?? (wt.is_detached ? wt.head.slice(0, 7) : "")}</span>
          </span>
          {#if removingPath === wt.path}
            <!--
              The armed confirm reads here, under the trash button that armed
              it, rather than inside the action cluster on line one. There it
              was a 119px sentence spliced into the same flex line as the
              name, taking that width from the only item on the line that
              could give — at the exact moment the reader needs to know which
              worktree is about to lose work.

              It does not move the button it asks to click again, and did not
              before either: the cluster is right-anchored and the trash
              button is its last child, so the button stays pinned to the
              row's edge. `harness/branches.html` measures that, because line
              two must not be what finally breaks it.
            -->
            <span class="shrink-0 text-micro font-semibold text-danger whitespace-nowrap">
              {typeof wt.dirty_files === "number" && wt.dirty_files > 0
              ? `Discard ${wt.dirty_files} changed files?`
              : wt.dirty_files === null
                ? "Not scanned — clean remove?"
                : "Remove?"}
            </span>
          {:else if (wt.dirty_files ?? 0) > 0}
            <button type="button" class="shrink-0 rounded-full px-1.5 py-0.5 text-micro text-warn hover:bg-warn/15"
              title="Preview {wt.dirty_files} uncommitted changes in {wt.path}"
              onclick={() => void repoStore.previewUncommitted(wt.path)}>{wt.dirty_files} changed</button>
          {/if}
         </div>
         {#if removingPath === wt.path && removeNote}
           <p class="text-micro text-danger" role="status" data-testid="worktree-remove-note">{removeNote}</p>
         {/if}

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

          {#if mergeConfirmPath === wt.path}
            <div class="text-micro font-semibold text-warn pt-0.5" role="status">
              Merge {wt.branch ?? wt.name} into the default branch and remove this worktree? Press merge again to confirm.
            </div>
            <Checkbox
              label="Squash into one commit"
              description={MERGE_MODES.find((mode) => mode.mode === "squash")?.detail ?? ""}
              checked={mergeSquash}
              onchange={(next) => {
                mergeSquash = next;
                holdMergeConfirm(wt.path);
              }}
            />
          {/if}

          {#if forkConfirmPath === wt.path}
            <div class="text-micro font-semibold text-accent pt-0.5" role="status" data-testid="worktree-fork-confirm">
              Fork {wt.branch ?? wt.name} (HEAD, uncommitted changes, and saved Claude conversation) into a new worktree? Click Fork once more to run.
            </div>
          {/if}

          {#if movingPath === wt.path}
            <form
              class="pt-1 space-y-1"
              data-testid="worktree-move-form"
              onsubmit={(e) => {
                e.preventDefault();
                void submitMove(wt);
              }}
            >
              <p class="text-micro text-textMuted">
                {#if wt.is_prunable}
                  Git records {wt.branch ?? "this worktree"} at {wt.path}, but it is not there any more. Name the folder it is in now.
                {:else}
                  The whole folder moves, with your changes and any other repository inside it. Nothing may be running in it. Isolation settings, and the folders you trust in Claude Code or Codex, go on naming the old one.
                {/if}
              </p>
              <input
                bind:value={moveDestination}
                placeholder="/absolute/path"
                aria-label={wt.is_prunable ? `Folder ${wt.name} is in now` : `New folder for ${wt.name}`}
                required
                class="gp-field w-full font-mono text-micro"
              />
              <div class="flex items-center justify-end gap-1">
                <button
                  type="button"
                  onclick={cancelMove}
                  class="px-1.5 py-0.5 rounded text-micro text-textMuted hover:bg-surfaceHover"
                >
                  Cancel
                </button>
                <button
                  type="submit"
                  disabled={isMoving || !moveDestination.trim()}
                  class="px-1.5 py-0.5 rounded text-micro font-medium bg-accent/15 text-accent hover:bg-accent/25 disabled:opacity-50"
                >
                  {#if wt.is_prunable}
                    {isMoving ? "Repairing…" : "Repair"}
                  {:else}
                    {isMoving ? "Moving…" : "Move"}
                  {/if}
                </button>
              </div>
            </form>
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
                <span role="alert" class="text-micro text-warn truncate" title={bindingErrors[wt.path]}>task state unavailable</span>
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
                  class="gp-btn ml-auto shrink-0 opacity-0 group-hover:opacity-100 group-focus-within:opacity-100 focus-visible:opacity-100"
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
            <div role="alert" class="pl-1 pb-0.5 text-micro text-warn truncate" title={taskView?.error ?? taskStateError ?? ""}>
              task state unavailable
            </div>
          {/if}
        </div>
      {/each}
    </div>
  {/if}
</div>
