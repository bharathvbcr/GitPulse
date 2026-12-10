/**
 * Shared reactive dispatch controller for local repository, base branch,
 * custom branch naming, idle worktree selection, and unified checkout
 * occupancy across Mavi (`MaviNewThread`) and the Task Board (`TaskHandoffForm`).
 */
import { get } from "svelte/store";
import { invoke } from "../ipc/invoke";
import type { BranchInfo, WorktreeCreated, WorktreeInfo } from "../branches/types";
import { worktreeSetupNotices } from "../branches/types";
import { isCaseInsensitiveFs, sameRepo } from "../repos/paths";
import { repoStore, type MutationTarget } from "../stores/repoStore";
import { runningAgents, terminalSessions, type TerminalSessionRecord } from "../terminal/sessionRegistry";
import { listAllLiveRuns, type TaskRun } from "../workbench/client";
import { maviStore } from "./store.svelte";
import type { ThreadRecord } from "./threads";
import { planWorktree, sanitizeBranchName, slugFromMessage, type WorktreePlan } from "./worktreeStart";

export type DispatchMode = "current" | "existing" | "new";

export interface CheckoutOccupancy {
  readonly maviThreads: number;
  readonly terminalAgents: number;
  readonly workbenchRuns: number;
  readonly busy: boolean;
  readonly reason: string | null;
}

export interface OpenRepoOption {
  readonly id: string;
  readonly path: string;
  readonly name: string;
  readonly branch: string | null;
}

export interface DispatchWorktreeOption {
  readonly info: WorktreeInfo;
  readonly occupancy: CheckoutOccupancy;
  readonly idle: boolean;
}

export type ProvisionedWorktree =
  | {
      readonly ok: true;
      /** The repository the worktree was created from. */
      readonly parentRepo: string;
      readonly path: string;
      readonly branch: string;
      readonly startPoint: string | null;
      readonly notices: string[];
    }
  | {
      readonly ok: false;
      readonly error: string;
      readonly refused?: boolean;
    };

export interface DispatchControllerDeps {
  listBranches: (repoPath: string) => Promise<BranchInfo[]>;
  listWorktrees: (repoPath: string) => Promise<WorktreeInfo[]>;
  listLiveRuns: () => Promise<TaskRun[]>;
  addWorktree: (
    request: {
      targetPath: string;
      newBranch: string | null;
      startPoint: string | null;
      detach: boolean;
      cowCaches: boolean;
      runHooks: boolean;
      seedDevmap?: boolean;
      zeroCopyDevmap?: boolean;
      sparsePaths?: string[] | null;
    },
    target?: MutationTarget | null,
  ) => Promise<{
    ok: boolean;
    refused?: boolean;
    error?: string | null;
    output?: Partial<WorktreeCreated> | null;
  }>;
  getOpenTabs: () => readonly OpenRepoOption[];
  subscribeOpenTabs?: (fn: (tabs: readonly OpenRepoOption[]) => void) => () => void;
  getCurrentRepoPath: () => string | null;
  getMaviRecords: () => readonly ThreadRecord[];
  getMaviPhase: (record: ThreadRecord) => string | undefined;
  getTerminalSessions: () => readonly TerminalSessionRecord[];
  subscribeTerminalSessions?: (fn: (sessions: readonly TerminalSessionRecord[]) => void) => () => void;
  nowSeconds: () => number;
  caseInsensitive: () => boolean;
}

export interface DispatchControllerOptions {
  initialRepoPath?: string | null;
  initialMode?: DispatchMode;
  preferWorktree?: boolean;
  slugSource?: () => string;
  deps?: Partial<DispatchControllerDeps>;
}

const HOLDING_STATES = new Set<TaskRun["state"]>(["prepared", "starting", "running", "unresolved"]);

function defaultDeps(): DispatchControllerDeps {
  return {
    listBranches: (repoPath) =>
      invoke<BranchInfo[]>("cmd_list_branches", { repoPath }).catch(() => []),
    listWorktrees: (repoPath) =>
      invoke<WorktreeInfo[]>("cmd_list_worktrees", { repoPath, depth: "listing" }).catch(() => []),
    listLiveRuns: () =>
      listAllLiveRuns()
        .then((res) => res.runs)
        .catch(() => []),
    addWorktree: (request, target) => repoStore.addWorktree(request, target, true),
    getOpenTabs: () =>
      get(repoStore.openTabs).map((tab) => ({
        id: tab.id,
        path: tab.path,
        name: tab.name,
        branch: tab.currentBranch ?? null,
      })),
    subscribeOpenTabs: (fn) =>
      repoStore.openTabs.subscribe((tabs) =>
        fn(
          tabs.map((tab) => ({
            id: tab.id,
            path: tab.path,
            name: tab.name,
            branch: tab.currentBranch ?? null,
          })),
        ),
      ),
    getCurrentRepoPath: () => get(repoStore.currentPath),
    getMaviRecords: () => maviStore.records,
    getMaviPhase: (record) => maviStore.summaryOf(record)?.phase,
    getTerminalSessions: () => get(terminalSessions),
    subscribeTerminalSessions: (fn) => terminalSessions.subscribe(fn),
    nowSeconds: () => Math.floor(Date.now() / 1000),
    caseInsensitive: () => isCaseInsensitiveFs(),
  };
}

/** Pure occupancy calculation for a checkout path across Mavi threads, terminal agents, and persisted workbench runs. */
export function computeCheckoutOccupancy(
  checkoutPath: string,
  sources: {
    maviRecords: readonly ThreadRecord[];
    getMaviPhase: (record: ThreadRecord) => string | undefined;
    terminalSessions: readonly TerminalSessionRecord[];
    workbenchRuns: readonly TaskRun[];
    nowSeconds: number;
    caseInsensitive: boolean;
  },
): CheckoutOccupancy {
  if (!checkoutPath.trim()) {
    return { maviThreads: 0, terminalAgents: 0, workbenchRuns: 0, busy: false, reason: null };
  }
  const opts = { caseInsensitive: sources.caseInsensitive };

  const maviThreads = sources.maviRecords.filter((r) => {
    if (r.target.kind !== "local") return false;
    const phase = sources.getMaviPhase(r);
    return Boolean(phase && phase !== "ended" && sameRepo(r.target.root, checkoutPath, opts));
  }).length;

  const terminalAgents = runningAgents(sources.terminalSessions).filter((record) =>
    sameRepo(record.checkout ?? record.repoPath, checkoutPath, opts),
  ).length;

  const workbenchRuns = sources.workbenchRuns.filter((run) => {
    if (!HOLDING_STATES.has(run.state)) return false;
    if (run.state === "prepared" && run.expires_at <= sources.nowSeconds) return false;
    return sameRepo(run.cwd, checkoutPath, opts);
  }).length;

  const busy = maviThreads > 0 || terminalAgents > 0 || workbenchRuns > 0;
  let reason: string | null = null;
  if (busy) {
    const parts: string[] = [];
    if (maviThreads > 0) {
      parts.push(maviThreads === 1 ? "a live Mavi thread" : `${maviThreads} live Mavi threads`);
    }
    if (terminalAgents > 0) {
      parts.push(terminalAgents === 1 ? "a running terminal agent" : `${terminalAgents} running terminal agents`);
    }
    if (workbenchRuns > 0) {
      parts.push(workbenchRuns === 1 ? "an active task run" : `${workbenchRuns} active task runs`);
    }
    reason = `Occupied by ${parts.join(", ")}.`;
  }

  return { maviThreads, terminalAgents, workbenchRuns, busy, reason };
}

export function createDispatchController(options: DispatchControllerOptions = {}) {
  const base = defaultDeps();
  const deps: DispatchControllerDeps = {
    ...base,
    ...options.deps,
    subscribeOpenTabs:
      options.deps?.subscribeOpenTabs ??
      (options.deps?.getOpenTabs ? undefined : base.subscribeOpenTabs),
    subscribeTerminalSessions:
      options.deps?.subscribeTerminalSessions ??
      (options.deps?.getTerminalSessions ? undefined : base.subscribeTerminalSessions),
  };

  const initialTabs = deps.getOpenTabs();
  let openRepos = $state<readonly OpenRepoOption[]>(initialTabs);
  let sessions = $state<readonly TerminalSessionRecord[]>(deps.getTerminalSessions());

  const initialPath =
    options.initialRepoPath?.trim() ||
    deps.getCurrentRepoPath() ||
    initialTabs[0]?.path ||
    "";

  let selectedRepoPath = $state<string>(initialPath);
  let mode = $state<DispatchMode>(options.initialMode ?? (options.preferWorktree ? "new" : "current"));
  let selectedWorktreePath = $state<string>("");
  let startPoint = $state<string | null>(null);
  let customBranch = $state<string>("");

  let branches = $state<BranchInfo[]>([]);
  let worktrees = $state<WorktreeInfo[]>([]);
  let workbenchRuns = $state<TaskRun[]>([]);
  let loading = $state(false);

  let requestSeq = 0;

  const unsubTabs = deps.subscribeOpenTabs?.((tabs) => {
    openRepos = tabs;
  });
  const unsubSessions = deps.subscribeTerminalSessions?.((next) => {
    sessions = next;
  });

  function occupancyFor(path: string): CheckoutOccupancy {
    return computeCheckoutOccupancy(path, {
      maviRecords: deps.getMaviRecords(),
      getMaviPhase: deps.getMaviPhase,
      terminalSessions: sessions,
      workbenchRuns,
      nowSeconds: deps.nowSeconds(),
      caseInsensitive: deps.caseInsensitive(),
    });
  }

  const currentOccupancy = $derived(occupancyFor(selectedRepoPath));

  const localBranches = $derived(
    branches.filter((b) => !b.is_remote && !b.is_gone),
  );

  const existingWorktrees = $derived.by<DispatchWorktreeOption[]>(() => {
    const opts = { caseInsensitive: deps.caseInsensitive() };
    return worktrees
      .filter((w) => !w.is_bare && !w.is_prunable && (!selectedRepoPath || !sameRepo(w.path, selectedRepoPath, opts)))
      .map((info) => {
        const occupancy = occupancyFor(info.path);
        return { info, occupancy, idle: !occupancy.busy };
      });
  });

  const idleWorktrees = $derived(existingWorktrees.filter((w) => w.idle));

  const effectiveSlug = $derived(slugFromMessage(options.slugSource?.() ?? "thread"));

  const sanitizedCustomBranch = $derived(customBranch.trim() ? sanitizeBranchName(customBranch) : null);

  const customBranchInvalid = $derived(Boolean(customBranch.trim()) && sanitizedCustomBranch === null);

  const worktreePlan = $derived<WorktreePlan | null>(
    selectedRepoPath ? planWorktree(selectedRepoPath, effectiveSlug, customBranch.trim() || null) : null,
  );

  const resolvedTargetPath = $derived.by(() => {
    if (mode === "current") return selectedRepoPath;
    if (mode === "existing") return selectedWorktreePath;
    return worktreePlan?.path ?? "";
  });

  const targetOccupancy = $derived<CheckoutOccupancy>(
    mode === "new"
      ? { maviThreads: 0, terminalAgents: 0, workbenchRuns: 0, busy: false, reason: null }
      : occupancyFor(resolvedTargetPath),
  );

  const blockReason = $derived.by<string | null>(() => {
    if (!selectedRepoPath) return "Select an open repository first.";
    if (mode === "current") {
      return currentOccupancy.busy ? currentOccupancy.reason : null;
    }
    if (mode === "existing") {
      if (!selectedWorktreePath) return "Select an idle worktree.";
      const occ = occupancyFor(selectedWorktreePath);
      return occ.busy ? occ.reason : null;
    }
    if (customBranchInvalid) return "Enter a valid branch name.";
    if (!worktreePlan) return "Couldn't compute a sibling worktree path for this repository.";
    return null;
  });

  async function refresh(repoPath: string = selectedRepoPath): Promise<void> {
    const seq = ++requestSeq;
    loading = true;
    try {
      const [nextBranches, nextWorktrees, nextRuns] = await Promise.all([
        repoPath ? deps.listBranches(repoPath) : Promise.resolve([]),
        repoPath ? deps.listWorktrees(repoPath) : Promise.resolve([]),
        deps.listLiveRuns(),
      ]);
      if (seq !== requestSeq) return;
      branches = nextBranches;
      worktrees = nextWorktrees;
      workbenchRuns = nextRuns;

      // Auto-select first idle worktree if existing mode is active and current choice is gone/busy
      if (mode === "existing") {
        const stillValid = idleWorktrees.some((w) => w.info.path === selectedWorktreePath);
        if (!stillValid) {
          selectedWorktreePath = idleWorktrees[0]?.info.path ?? "";
        }
      }
    } finally {
      if (seq === requestSeq) loading = false;
    }
  }

  function selectRepo(repoPath: string): void {
    if (repoPath === selectedRepoPath) return;
    selectedRepoPath = repoPath;
    selectedWorktreePath = "";
    startPoint = null;
    void refresh(repoPath);
  }

  function setMode(next: DispatchMode): void {
    mode = next;
    if (next === "existing" && !selectedWorktreePath) {
      selectedWorktreePath = idleWorktrees[0]?.info.path ?? "";
    }
  }

  function setWorktreePath(path: string): void {
    selectedWorktreePath = path;
  }

  function setStartPoint(branch: string | null): void {
    startPoint = branch && branch.trim() ? branch.trim() : null;
  }

  function setCustomBranch(name: string): void {
    customBranch = name;
  }

  /**
   * Creates the sibling worktree. Repository setup hooks are requested unless
   * the caller passes `runHooks: false`; a caller that asks the person passes
   * `runHooks: true` only after they approved the exact hooks file text
   * (`cmd_approve_worktree_hooks`), and the backend runs only approved hooks.
   */
  async function provisionNewWorktree(
    fallbackTitle?: string,
    provisionOptions: { readonly runHooks?: boolean } = {},
  ): Promise<ProvisionedWorktree> {
    if (!selectedRepoPath) {
      return { ok: false, error: "Select an open repository first." };
    }
    const slug = slugFromMessage(fallbackTitle || options.slugSource?.() || "thread");
    const plan = planWorktree(selectedRepoPath, slug, customBranch.trim() || null);
    if (!plan) {
      return { ok: false, error: "Couldn't work out where to put a sibling worktree for this repository." };
    }
    const tab = openRepos.find((t) => sameRepo(t.path, selectedRepoPath, { caseInsensitive: deps.caseInsensitive() }));
    const target: MutationTarget = { tabId: tab?.id ?? "", path: selectedRepoPath };
    const outcome = await deps.addWorktree(
      {
        targetPath: plan.path,
        newBranch: plan.branch,
        startPoint: startPoint || null,
        detach: false,
        cowCaches: true,
        // The backend still runs only hooks whose exact file content was
        // approved; unapproved hooks come back as a `hook_notice`. A caller
        // that asked the person (MaviNewThread's hooks toggle) passes its
        // answer; otherwise the request runs them, as agent worktrees do.
        runHooks: provisionOptions.runHooks ?? true,
        zeroCopyDevmap: false,
        seedDevmap: true,
        sparsePaths: null,
      },
      target,
    );
    if (!outcome.ok) {
      return {
        ok: false,
        refused: outcome.refused,
        error: outcome.error ?? "Couldn't create the worktree.",
      };
    }
    const notices = worktreeSetupNotices(outcome.output ?? {}, "create");
    return {
      ok: true,
      parentRepo: selectedRepoPath,
      path: outcome.output?.path ?? plan.path,
      branch: plan.branch,
      startPoint: startPoint || null,
      notices,
    };
  }

  function destroy(): void {
    unsubTabs?.();
    unsubSessions?.();
  }

  return {
    get openRepos() { return openRepos; },
    get selectedRepoPath() { return selectedRepoPath; },
    get mode() { return mode; },
    get selectedWorktreePath() { return selectedWorktreePath; },
    get startPoint() { return startPoint; },
    get customBranch() { return customBranch; },
    get customBranchInvalid() { return customBranchInvalid; },
    get branches() { return branches; },
    get localBranches() { return localBranches; },
    get worktrees() { return worktrees; },
    get existingWorktrees() { return existingWorktrees; },
    get idleWorktrees() { return idleWorktrees; },
    get workbenchRuns() { return workbenchRuns; },
    get loading() { return loading; },
    get currentOccupancy() { return currentOccupancy; },
    get targetOccupancy() { return targetOccupancy; },
    get worktreePlan() { return worktreePlan; },
    get resolvedTargetPath() { return resolvedTargetPath; },
    get blockReason() { return blockReason; },
    occupancyFor,
    refresh,
    selectRepo,
    setMode,
    setWorktreePath,
    setStartPoint,
    setCustomBranch,
    provisionNewWorktree,
    destroy,
  };
}

export type DispatchController = ReturnType<typeof createDispatchController>;
