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
  import { untrack } from "svelte";
  import { describeError } from "../ui/copy/describeFailure";
  import Checkbox from "./Checkbox.svelte";
  import Skeleton from "./Skeleton.svelte";
  import LazyMount from "./LazyMount.svelte";
  import { loadWorktreeConfirmDialog } from "./lazyLoaders";
  import { worktreeSetupNotices, type WorktreeHooksPreview, type WorktreeInfo, type WorktreeRouteInfo } from "../branches/types";
  import { toastStore } from "../stores/toastStore";
  import type { TaskScope, TaskView } from "../tasks/types";
  import { loadWorktreeTasks } from "../tasks/bindings";
  import { loadTaskScopes } from "../tasks/scopes";
  import { invoke } from "../ipc/invoke";
  import { reportPanelError } from "../diagnostics/report";
  import { currentRepoPath, repoStore, type MutationOutcome, type MutationTarget } from "../stores/repoStore";
  import { worktreeStore } from "../stores/worktreeStore";
  import { repoScope } from "../repos/repoScope.svelte";
  import { reportFailure } from "../stores/mutationOutcome";
  import { createAsyncGuard, type AsyncGuard } from "../async/guard";
  import { portal } from "../dom/portal";
  import { LAYERS } from "../ui/layers";
  import { popover, popoverExit, restoreFocusTo, type DismissReason } from "../ui/popover";
  import { focusAdjacentToMenuOpener } from "../ui/focusTrap";
  import {
    FolderGit2,
    Plus,
    Trash2,
    ExternalLink,
    Lock,
    Unlock,
    Sparkles,
    Eraser,
    AlertTriangle,
    GitMerge,
    GitFork,
    Globe,
    RefreshCw,
    ChevronLeft,
    ChevronRight,
    Layers,
    MoreHorizontal,
  } from "@lucide/svelte";
  import {
    buildBatchMergeLanes,
    dirtyReviewQueue,
    eligibleLandWorktrees,
    stepReviewQueue,
  } from "../worktrees/reviewQueue";
  import type { WorktreeMergeBatchResult } from "../workbench/attemptWorktree";
  import { openExternal } from "../desktop/openExternal";
  import { isSurfaceShortcutEligible } from "../ui/shortcutGuards";
  import { KEYMAP_ACTION_EVENT, keymapStore } from "../stores/keymapStore";
  import LazyView from "./LazyView.svelte";
  import { agentKind, agentKindLabel, agentSessionSlug, isAgentWorktree, isGitPulseLane } from "../work/agentWorktree";
  import { isCaseInsensitiveFs, sameRepo } from "../repos/paths";
  import { trustExtended } from "../repos/trustExtension";
  import { listAllLiveRuns, type TaskRun } from "../workbench/client";
  import { liveRunIn } from "../workbench/liveRun";
  import { squashesByDefault } from "../workbench/attemptBranch";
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
  let isPruning = $state(false);
  let showAddForm = $state(false);
  let newPath = $state("");
  let newBranch = $state("");
  let startPoint = $state("");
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
  type WorktreeRowMenu = {
    wt: WorktreeInfo;
    trigger: HTMLElement;
  };

  type WorktreeConfirmDialog =
    | { kind: "remove"; wt: WorktreeInfo; target: MutationTarget }
    | { kind: "merge"; wt: WorktreeInfo; target: MutationTarget; squash: boolean }
    | { kind: "fork"; wt: WorktreeInfo; target: MutationTarget };

  let rowMenu = $state<WorktreeRowMenu | null>(null);
  let rowMenuEl: HTMLDivElement | undefined = $state();
  let rowMenuIndex = -1;

  let confirmDialog = $state<WorktreeConfirmDialog | null>(null);

  let mergingPath = $state<string | null>(null);
  let forkingPath = $state<string | null>(null);
  /** Reactive per-row busy sets so triggers and menu items disable while mutations run. */
  let lockingPaths = $state<Set<string>>(new Set());
  let removingPaths = $state<Set<string>>(new Set());
  let syncingPaths = $state<Set<string>>(new Set());
  let aiSummaries = $state<Record<string, string>>({});
  let loadingSummaries = $state<Record<string, boolean>>({});
  let batchSelected = $state<Set<string>>(new Set());
  let batchRemoveWorktrees = $state(true);
  let batchVerifyInScratch = $state(true);
  let batchBusy = $state(false);
  let batchConfirm = $state(false);
  let batchResult = $state<WorktreeMergeBatchResult | null>(null);
  let inflight: AsyncGuard | null = null;

  function togglePath(set: Set<string>, path: string, on: boolean): Set<string> {
    if (on === set.has(path)) return set;
    const next = new Set(set);
    if (on) next.add(path);
    else next.delete(path);
    return next;
  }

  function isRowBusy(path: string): boolean {
    return (
      lockingPaths.has(path) ||
      removingPaths.has(path) ||
      syncingPaths.has(path) ||
      mergingPath === path ||
      forkingPath === path
    );
  }

  function liveWorktree(stale: WorktreeInfo): WorktreeInfo {
    return worktrees.find((w) => w.path === stale.path) ?? stale;
  }

  function openRowMenu(e: MouseEvent, wt: WorktreeInfo) {
    e.preventDefault();
    e.stopPropagation();
    const trigger = e.currentTarget instanceof HTMLElement ? e.currentTarget : null;
    if (rowMenu?.wt.path === wt.path) {
      closeRowMenu({ restoreFocus: true });
      return;
    }
    if (!trigger) return;
    rowMenuIndex = -1;
    rowMenu = { wt, trigger };
  }

  function restoreTriggerFocus(path: string | null, fallback: HTMLElement | null) {
    const el = (path ? findRowTrigger(path) : null) ?? fallback;
    if (el?.isConnected) {
      el.focus();
      restoreFocusTo(el);
    }
  }

  function closeRowMenu(opts: { restoreFocus?: boolean } = {}) {
    const prev = rowMenu;
    rowMenu = null;
    rowMenuIndex = -1;
    if (opts.restoreFocus) restoreTriggerFocus(prev?.wt.path ?? null, prev?.trigger ?? null);
  }

  function runMenuAction(wt: WorktreeInfo, fn: (target: WorktreeInfo) => unknown) {
    closeRowMenu();
    void fn(wt);
  }

  function rowMenuItemEls(): HTMLButtonElement[] {
    if (!rowMenuEl) return [];
    return [...rowMenuEl.querySelectorAll<HTMLButtonElement>('[role="menuitem"]:not([disabled])')];
  }

  function handleRowMenuKeydown(e: KeyboardEvent) {
    if (e.key === "Tab") {
      e.preventDefault();
      const trigger = rowMenu?.trigger ?? null;
      if (rowMenuEl) focusAdjacentToMenuOpener(rowMenuEl, trigger, e.shiftKey);
      closeRowMenu();
      return;
    }
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      closeRowMenu({ restoreFocus: true });
      return;
    }
    const items = rowMenuItemEls();
    if (items.length === 0) return;
    let next = -1;
    if (e.key === "ArrowDown") next = rowMenuIndex < 0 ? 0 : (rowMenuIndex + 1) % items.length;
    else if (e.key === "ArrowUp") {
      next = rowMenuIndex < 0 ? items.length - 1 : (rowMenuIndex - 1 + items.length) % items.length;
    } else if (e.key === "Home") next = 0;
    else if (e.key === "End") next = items.length - 1;
    else return;
    e.preventDefault();
    rowMenuIndex = next;
    items[rowMenuIndex]?.focus();
  }

  const rowMenuShape = $derived.by(() => {
    if (!rowMenu) return "";
    const wt = liveWorktree(rowMenu.wt);
    return `${wt.path}|${wt.is_main}|${wt.is_locked}|${isRowBusy(wt.path)}|${Boolean(bindings[wt.path])}|${Boolean(loadingSummaries[wt.path])}`;
  });

  const rowMenuPopover = $derived({
    anchor: {
      kind: "element" as const,
      element: rowMenu?.trigger,
      gap: 4,
      place: "below" as const,
      align: "end" as const,
    },
    estimate: { width: 184, height: 220 },
    inset: 8,
    revision: rowMenuShape,
    dismiss: {
      inside: "[data-worktree-menu-trigger], [data-worktree-menu]",
      pointer: "pointerdown" as const,
      contextmenu: true,
      scroll: true,
      resize: true,
      escape: "capture" as const,
    },
    onDismiss: (reason: DismissReason) => closeRowMenu({ restoreFocus: reason === "escape" }),
  });

  $effect(() => {
    rowMenuShape;
    const el = rowMenuEl;
    if (!rowMenu || !el) return;
    if (!el.contains(document.activeElement)) el.focus();
  });

  function findRowTrigger(path: string): HTMLElement | null {
    return panelRoot?.querySelector<HTMLElement>(`[data-worktree-menu-trigger="${CSS.escape(path)}"]`) ?? null;
  }

  function openConfirmDialog(kind: "remove" | "merge" | "fork", wt: WorktreeInfo) {
    const openerEl = findRowTrigger(wt.path) ?? rowMenu?.trigger ?? null;
    closeRowMenu();
    if (openerEl?.isConnected) openerEl.focus();
    const target = repoStore.captureTarget();
    if (!target) return;
    confirmDialog =
      kind === "merge"
        ? { kind, wt, target, squash: squashesByDefault(wt.branch) }
        : { kind, wt, target };
  }

  function closeConfirmDialog(opts: { restoreFocus?: boolean } = {}) {
    const path = confirmDialog?.wt.path ?? null;
    confirmDialog = null;
    if (opts.restoreFocus) restoreTriggerFocus(path, null);
  }

  function submitConfirmDialog() {
    const current = confirmDialog;
    if (!current) return;
    confirmDialog = null;
    if (current.kind === "remove") {
      void remove(current.wt, current.target);
    } else if (current.kind === "merge") {
      void mergeTeardown(current.wt, current.target, current.squash);
    } else {
      void forkLane(current.wt, current.target);
    }
  }

  const dirtyQueue = $derived(dirtyReviewQueue(worktrees));
  const dirtyQueueIndex = $derived(
    dirtyQueue.findIndex((wt) => wt.path === $currentRepoPath),
  );
  const eligibleLand = $derived(eligibleLandWorktrees(worktrees));
  /**
   * Live task attempts, read once per load when this repository has a
   * GitPulse task worktree (the host's own attempt worktrees), so its row can say
   * which task it is and what its agent is doing — and open that task. Not a
   * poll: the panel reloads on the same triggers it always did.
   */
  let liveRuns = $state<TaskRun[]>([]);

  // Load trigger keyed on the real dependencies: the active repository and
  // its hydration epoch, both compared by value, so the store's other
  // publishes (every ~6s poll tick) neither cancel a load in flight nor
  // dismiss an open confirmation dialog. Extending trust widens what every
  // row here can report, and the offer that does it lives above the branch
  // list rather than in this panel — so the grant arrives as an announcement,
  // and a new count is a reason to reload for the same repository and
  // generation.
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
      closeRowMenu();
      confirmDialog = null;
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
      worktreeStore.clear(path);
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
      isCreating = false;
      isPruning = false;
      showAddForm = false;
      newPath = "";
      newBranch = "";
      startPoint = "";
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
      closeRowMenu();
      confirmDialog = null;
      lockingPaths = new Set();
      removingPaths = new Set();
      syncingPaths = new Set();
      mergingPath = null;
      forkingPath = null;
      batchSelected = new Set();
      batchConfirm = false;
      batchBusy = false;
      batchResult = null;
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
      worktreeStore.setForRepo(repo, next);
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
    if (!target || lockingPaths.has(wt.path)) return;
    const epoch = tabScope.epoch;
    lockingPaths = togglePath(lockingPaths, wt.path, true);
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
      if (tabScope.isCurrent(epoch)) lockingPaths = togglePath(lockingPaths, wt.path, false);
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

  async function create() {
    const target = repoStore.captureTarget();
    const targetPath = newPath.trim();
    const branch = newBranch.trim();
    const base = startPoint.trim();
    const sparsePaths = sparsePathsInput
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean);
    if (!target || !targetPath) return;
    const epoch = tabScope.epoch;
    isCreating = true;
    error = null;
    try {
      const outcome = await repoStore.addWorktree(
        {
          targetPath,
          newBranch: branch || null,
          startPoint: base || null,
          detach: !branch,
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
      sparsePathsInput = "";
      showAddForm = false;
      await load();
    } finally {
      // A create started in the repository left behind has no say over the
      // new one's button; the switch already cleared the flag.
      if (tabScope.isCurrent(epoch)) isCreating = false;
    }
  }

  async function remove(wt: WorktreeInfo, target: MutationTarget) {
    const targetPath = wt.path;
    if (removingPaths.has(targetPath)) return;
    const epoch = tabScope.epoch;
    removingPaths = togglePath(removingPaths, targetPath, true);
    try {
      // --force destroys uncommitted work. An unscanned worktree (null) is
      // not a verified-clean one: never force-remove it. A scanned dirty
      // tree is force-removed only after the confirm dialog named the cost.
      const force = typeof wt.dirty_files === "number" && wt.dirty_files > 0;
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
      if (!outcome.ok) return showFailure(outcome, "Couldn't remove the worktree", epoch);
      // The worktree is gone; files that could not be deleted after it are a notice, not a failure.
      for (const notice of worktreeSetupNotices(outcome.output ?? {}, "remove")) toastStore.warning(notice);
      // T-F09: a tab on the removed directory is stranded on a deleted path,
      // active or not. Only the active one used to close; a background tab
      // stayed open, held a tab slot, and was re-reported by every workspace
      // sync. Closing the active one activates a surviving neighbor.
      const stranded = $repoStore.openTabs.find((tab) => tab.path === targetPath);
      if (stranded) await repoStore.closeTab(stranded.id);
      if (!repoStore.targetIsActive(target)) return;
      await load();
    } finally {
      if (tabScope.isCurrent(epoch)) removingPaths = togglePath(removingPaths, targetPath, false);
    }
  }

  function open(wt: WorktreeInfo) {
    void repoStore.openRepo(wt.path);
  }

  async function forkLane(wt: WorktreeInfo, target: MutationTarget) {
    if (forkingPath === wt.path) return;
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

  /** Whether this worktree is the currently active checkout in the sidebar. */
  const isActiveWorktree = $derived((wt: WorktreeInfo) =>
    Boolean($currentRepoPath && sameRepo($currentRepoPath, wt.path, { caseInsensitive: isCaseInsensitiveFs() })),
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

  async function mergeTeardown(wt: WorktreeInfo, target: MutationTarget, squash: boolean) {
    if (mergingPath === wt.path) return;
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
      if (tabScope.isCurrent(epoch)) mergingPath = null;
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
    syncingPaths = togglePath(syncingPaths, wt.path, true);
    try {
      const outcome = await repoStore.worktreeCowSync(wt.path, target);
      if (!reportFailure(outcome, "Couldn't sync the build cache")) return;
      toastStore.success(`Synced build cache for ${wt.name}.`);
      if (!tabScope.isCurrent(epoch)) return;
      await load();
    } finally {
      if (tabScope.isCurrent(epoch)) syncingPaths = togglePath(syncingPaths, wt.path, false);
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
    batchConfirm = false;
  }

  async function runBatchLand() {
    if (batchBusy || batchSelected.size === 0) return;
    if (!batchConfirm) {
      batchConfirm = true;
      return;
    }
    batchConfirm = false;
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
      if (tabScope.isCurrent(epoch)) batchResult = res;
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

<div bind:this={panelRoot}>
  <div class="gp-label flex items-center justify-between px-2 mb-1">
    <span class="flex items-center gap-1.5">
      <FolderGit2 size={11} />
      <span>Worktrees ({worktrees.length})</span>
    </span>
    <div class="flex items-center gap-1">
      <button
        type="button"
        onclick={() => void load()}
        disabled={isLoading}
        title="Refresh worktrees"
        aria-label="Refresh worktrees"
        class="p-0.5 rounded-full hover:bg-surfaceHover hover:text-accent transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
      >
        <RefreshCw size={11} class={isLoading ? "animate-spin" : ""} />
      </button>
      <button
        type="button"
        onclick={prune}
        disabled={isPruning}
        title={isPruning ? "Pruning stale worktree metadata…" : "Prune stale worktree metadata"}
        aria-label="Prune stale worktree metadata"
        class="p-0.5 rounded-full hover:bg-surfaceHover hover:text-accent transition-colors disabled:opacity-50 disabled:cursor-not-allowed"
      >
        {#if isPruning}
          <RefreshCw size={11} class="animate-spin text-accent" />
        {:else}
          <Eraser size={11} />
        {/if}
      </button>
      <button
        type="button"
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
        placeholder="/absolute/path for the worktree"
        required
        class="gp-field w-full font-mono"
      />
      <div class="flex gap-1.5">
        <input
          bind:value={newBranch}
          placeholder="new branch (optional)"
          class="gp-field flex-1 min-w-0 font-mono"
        />
        <input
          bind:value={startPoint}
          placeholder="start point"
          class="gp-field flex-1 min-w-0 font-mono"
        />
      </div>
      <LazyView
        load={loadBranchNameSuggestion}
        name="branch name suggestions"
        props={{ onUse: (name: string) => (newBranch = name) }}
      />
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
        <div class="rounded-xl bg-surface p-1.5 text-micro text-textMuted" data-testid="worktree-hooks-consent">
          {#if hooksError}
            <p class="text-danger">{hooksError}</p>
          {:else if hooksBusy && !hooksPreview}
            <p>Reading the hooks file…</p>
          {:else if !hooksPreview}
            <p>This repository has no hooks file.</p>
          {:else}
            <p>
              {hooksPreview.file} runs these as shell commands in the new worktree and when merging:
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
        <span class="text-micro text-textMuted">No branch name creates a detached checkout.</span>
        <button type="submit" disabled={isCreating || !newPath.trim()} class="gp-btn" data-variant="primary" data-size="sm">
          {isCreating ? "Adding…" : "Add"}
        </button>
      </div>
    </form>
  {/if}

  {#if error}
    <div class="gp-notice mx-1 mb-1 flex items-center justify-between gap-2" data-tone="danger" title={error} data-testid="worktrees-error">
      <span class="min-w-0 truncate">{error}</span>
      <button
        type="button"
        onclick={() => void load()}
        disabled={isLoading}
        class="gp-btn shrink-0"
        data-variant="ghost"
        data-size="sm"
        data-testid="worktrees-retry"
      >
        Try again
      </button>
    </div>
  {/if}

  {#if dirtyQueue.length > 0 || eligibleLand.length > 0}
    <div class="mx-1 mb-1.5 rounded-xl bg-surface/65 border border-edge-soft px-2 py-1.5 space-y-1.5 text-micro" data-testid="worktrees-queue-bar">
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
            onclick={() => {
              if (batchSelected.size === eligibleLand.length) batchSelected = new Set();
              else batchSelected = new Set(eligibleLand.map((w) => w.path));
              batchConfirm = false;
            }}
          >
            {batchSelected.size === eligibleLand.length ? "Clear queue" : `Select ${eligibleLand.length} clean`}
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
        </div>
        {#if batchConfirm}
          <p class="text-warn" role="status">
            Click Confirm Land once more to batch-merge {batchSelected.size} selected branch{batchSelected.size === 1 ? "" : "es"}.
          </p>
        {/if}
      {/if}
      {#if batchResult}
        <div class="space-y-0.5 mt-1 pt-1" data-testid="worktrees-land-queue-result">
          {#each batchResult.outcomes as out (out.branch)}
            <div class="flex items-center justify-between gap-1 font-mono">
              <span class="truncate">{out.branch}</span>
              <span class={out.ok ? "text-ok" : "text-danger"}>
                {out.ok ? (out.already_landed ? "already landed" : "landed") : out.error_code ?? "held"}
              </span>
            </div>
          {/each}
        </div>
      {/if}
    </div>
  {/if}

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
        {@const active = isActiveWorktree(wt)}
        {@const openTab = hasOpenTab(wt)}
        {@const rowBusy = isRowBusy(wt.path)}
        <div
          data-testid="worktree-row"
          data-active={active ? "true" : undefined}
          class="px-2 py-1 rounded-2xl flex flex-col group transition-colors
            {active
              ? 'bg-accent/12 ring-1 ring-inset ring-accent/40 hover:bg-accent/15'
              : wt.is_main
                ? 'hover:bg-surfaceHover'
                : 'ring-1 ring-inset ring-accent/25 hover:bg-surfaceHover'}"
        >
         <!--
           Line one is the name's alone plus the single always-visible overflow
           menu trigger; line two carries status tags, session chips, branch,
           and change count.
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
            type="button"
            class="flex items-center gap-1.5 min-w-0 flex-1 text-left"
            onclick={() => open(wt)}
            oncontextmenu={(e) => openRowMenu(e, wt)}
            title="{wt.path}\n{wt.branch ?? 'detached'} · {wt.dirty_files === null ? (wt.scan_note ?? 'not scanned') : wt.dirty_files + ' change(s)'}{wt.dirty_files !== null && wt.scan_note ? '\n' + wt.scan_note : ''}"
          >
            <span class="truncate text-meta font-medium {active ? 'text-accent font-semibold' : 'text-textPrimary'}">{wt.name}</span>
            <!-- Glyphs only, never text: small status marks beside the name. -->
            <span class="ml-auto flex items-center gap-1 shrink-0">
              {#if rowBusy}
                <RefreshCw size={10} class="animate-spin text-accent" aria-label="Working…" data-testid="worktree-busy-indicator" />
              {/if}
              {#if wt.is_locked}
                <Lock size={10} class="text-textMuted" />
              {/if}
              {#if wt.is_prunable}
                <AlertTriangle size={10} class="text-warn" />
              {/if}
            </span>
          </button>
          <button
            type="button"
            class="p-0.5 rounded-full hover:bg-background text-textMuted hover:text-textPrimary focus-visible:outline-2 focus-visible:outline-accent shrink-0"
            onclick={(e) => openRowMenu(e, wt)}
            title="Worktree actions"
            aria-label="Worktree actions for {wt.name}"
            aria-haspopup="menu"
            aria-expanded={rowMenu?.wt.path === wt.path}
            data-testid="worktree-menu-trigger"
            data-worktree-menu-trigger={wt.path}
          >
            <MoreHorizontal size={12} aria-hidden="true" />
          </button>
         </div>

         <!--
           Line two: status tags, session chips, the branch, and the change count.
         -->
         <div class="flex items-center gap-1 min-w-0 leading-none">
          <span
            class="flex-1 min-w-0 flex items-center gap-1 overflow-hidden"
            style="mask-image: linear-gradient(to right, rgb(var(--c-text)) calc(100% - 14px), transparent); -webkit-mask-image: linear-gradient(to right, rgb(var(--c-text)) calc(100% - 14px), transparent);"
          >
            {#if active}
              <span class="gp-chip shrink-0 font-mono" data-size="inline" data-tone="accent" data-testid="worktree-status-active">active</span>
            {:else if openTab}
              <span class="gp-chip shrink-0 font-mono" data-size="inline" data-tone="neutral" data-testid="worktree-status-open">open</span>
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
            <button type="button" class="shrink-0 rounded-full px-1.5 py-0.5 text-micro text-warn hover:bg-warn/15"
              title="Preview {wt.dirty_files} uncommitted changes in {wt.path}"
              onclick={() => void repoStore.previewUncommitted(wt.path)}>{wt.dirty_files} changed</button>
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
                  type="button"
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
            <div class="pl-1 pb-0.5 text-micro text-warn truncate" title={taskView?.error ?? taskStateError ?? ""}>
              task state unavailable
            </div>
          {/if}
        </div>
      {/each}
    </div>
  {/if}
</div>

{#if rowMenu}
  {@const wt = liveWorktree(rowMenu.wt)}
  {@const busy = isRowBusy(wt.path)}
  {@const boundTask = taskView?.available ? (bindings[wt.path] ?? null) : null}
  <!-- svelte-ignore a11y_no_static_element_interactions a11y_click_events_have_key_events -->
  <div
    bind:this={rowMenuEl}
    data-worktree-menu
    data-testid="worktree-overflow-menu"
    use:portal={"body"}
    use:popover={rowMenuPopover}
    out:popoverExit
    class="fixed min-w-44 gp-menu gp-pop text-xs text-textPrimary focus:outline-hidden"
    style="z-index: {LAYERS.MENU};"
    role="menu"
    aria-orientation="vertical"
    aria-label="Worktree actions for {wt.name}"
    tabindex="-1"
    onclick={(e) => e.stopPropagation()}
    onkeydown={handleRowMenuKeydown}
  >
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      title={hasOpenTab(wt) ? "Show tab" : "Open"}
      aria-label={hasOpenTab(wt) ? `Show the open tab for ${wt.name}` : `Open ${wt.name}`}
      onclick={() => runMenuAction(wt, open)}
    >
      <ExternalLink size={12} aria-hidden="true" />
      {hasOpenTab(wt) ? "Show tab" : "Open"}
    </button>
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      disabled={busy}
      data-testid="worktree-fork"
      aria-label="Fork {wt.name}"
      onclick={() => openConfirmDialog("fork", wt)}
    >
      <GitFork size={12} aria-hidden="true" />
      {forkingPath === wt.path ? "Forking…" : "Fork…"}
    </button>
    {#if !wt.is_main}
      <button
        type="button"
        role="menuitem"
        class="gp-menu-item"
        disabled={busy}
        aria-label="Merge {wt.name} into the default branch and remove it"
        onclick={() => openConfirmDialog("merge", wt)}
      >
        <GitMerge size={12} aria-hidden="true" />
        {mergingPath === wt.path ? "Merging…" : "Merge & remove…"}
      </button>
      <button
        type="button"
        role="menuitem"
        class="gp-menu-item"
        disabled={busy}
        aria-label="Sync build cache"
        onclick={() => runMenuAction(wt, syncCowCaches)}
      >
        <RefreshCw size={12} class={syncingPaths.has(wt.path) ? "animate-spin" : ""} aria-hidden="true" />
        {syncingPaths.has(wt.path) ? "Syncing cache…" : "Sync build cache"}
      </button>
      <button
        type="button"
        role="menuitem"
        class="gp-menu-item"
        disabled={busy}
        aria-label={wt.is_locked ? `Unlock ${wt.name}` : `Lock ${wt.name}`}
        onclick={() => runMenuAction(wt, toggleLock)}
      >
        {#if wt.is_locked}
          <Unlock size={12} aria-hidden="true" />
          Unlock
        {:else}
          <Lock size={12} aria-hidden="true" />
          Lock
        {/if}
      </button>
    {/if}
    <button
      type="button"
      role="menuitem"
      class="gp-menu-item"
      disabled={Boolean(loadingSummaries[wt.path])}
      aria-label="AI summary for {wt.name}"
      onclick={() => runMenuAction(wt, fetchAiSummary)}
    >
      <Sparkles size={12} aria-hidden="true" />
      {loadingSummaries[wt.path] ? "Summarizing…" : "AI summary"}
    </button>
    {#if boundTask}
      <button
        type="button"
        role="menuitem"
        class="gp-menu-item"
        aria-label="Unbind task {boundTask} from {wt.name}"
        onclick={() => runMenuAction(wt, unbindTask)}
      >
        <Eraser size={12} aria-hidden="true" />
        Unbind task
      </button>
    {/if}
    {#if !wt.is_main}
      <button
        type="button"
        role="menuitem"
        class="gp-menu-item text-danger"
        disabled={busy}
        aria-label="Remove {wt.name}"
        onclick={() => openConfirmDialog("remove", wt)}
      >
        <Trash2 size={12} aria-hidden="true" />
        {removingPaths.has(wt.path) ? "Removing…" : "Remove…"}
      </button>
    {/if}
  </div>
{/if}

{#if confirmDialog}
  <LazyMount
    load={loadWorktreeConfirmDialog}
    name="Worktree confirmation dialog"
    props={{
      kind: confirmDialog.kind,
      wt: confirmDialog.wt,
      squash: confirmDialog.kind === "merge" ? confirmDialog.squash : false,
      onSquashChange: (next: boolean) => {
        if (confirmDialog?.kind === "merge") {
          confirmDialog = { ...confirmDialog, squash: next };
        }
      },
      onCancel: () => closeConfirmDialog({ restoreFocus: true }),
      onConfirm: () => submitConfirmDialog(),
    }}
  />
{/if}
