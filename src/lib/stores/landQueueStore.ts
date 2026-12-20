// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get, writable } from "svelte/store";
import type { WorktreeInfo } from "../branches/types";
import { invoke } from "../ipc/invoke";
import { listConflictProposals, type ProposalSummary } from "../diff/conflictSession";
import type { WorktreeMergeBatchResult } from "../workbench/attemptWorktree";
import { buildBatchMergeLanes, eligibleLandWorktrees } from "../worktrees/reviewQueue";
import { describeError } from "../ui/copy/describeFailure";

export interface SemanticSymbolRef {
  name: string;
  file?: string | null;
  kind?: string | null;
}

export interface SemanticSymbolLink {
  caller?: string;
  callee?: string;
  from?: string;
  to?: string;
  file?: string | null;
}

export interface MergeQueueConflictEdge {
  target_a: string;
  target_b: string;
  relation: string;
  direct_symbol_overlap: number;
  path_add_add_collisions: number;
  caller_callee_links: number;
  git_merge_tree_conflict: boolean;
  direct_symbols?: SemanticSymbolRef[];
  added_path_collisions?: string[];
  caller_callee_edges?: SemanticSymbolLink[];
  merge_tree_paths?: string[];
  dependency_direction?: string | null;
}

export interface MergeQueueTargetRisk {
  target: string;
  merge_base?: string | null;
  risk_score: number;
  risk_tier: string;
  blast_radius: number;
  conflict_degree: number;
  touched_symbols: number;
  hot_file_overlap: number;
  batch_index: number;
  rank: number;
}

export interface CompatibleBatch {
  batch_index: number;
  targets: string[];
  max_risk_score: number;
  total_risk_score: number;
}

export interface MergeQueuePlanReport {
  status: string;
  verified: boolean;
  csr_graph_available: boolean;
  csr_generation?: number | null;
  base_head_sha?: string | null;
  degraded_reason?: string | null;
  diagnostic_note?: string | null;
  has_conflicts: boolean | null;
  targets_requested: number;
  targets_analyzed: number;
  truncated?: boolean;
  targets: MergeQueueTargetRisk[];
  recommended_order: string[];
  conflict_matrix: MergeQueueConflictEdge[];
  compatible_batches: CompatibleBatch[];
  experimental_semantic_conflict_status?: string | null;
}

export interface RepoLandQueueState {
  selectedPaths: string[];
  verifyInScratch: boolean;
  removeWorktrees: boolean;
  plan: MergeQueuePlanReport | null;
  planLoading: boolean;
  planError: string | null;
  planSignature: string | null;
  proposals: ProposalSummary[];
  proposalsSkipped: number;
  proposalsLoading: boolean;
  proposalsError: string | null;
  batchBusy: boolean;
  batchError: string | null;
  batchResult: WorktreeMergeBatchResult | null;
}

export interface LandQueueStoreState {
  drawerOpen: boolean;
  drawerRepoPath: string | null;
  repos: Record<string, RepoLandQueueState>;
}

export function emptyRepoLandQueueState(): RepoLandQueueState {
  return {
    selectedPaths: [],
    verifyInScratch: true,
    removeWorktrees: true,
    plan: null,
    planLoading: false,
    planError: null,
    planSignature: null,
    proposals: [],
    proposalsSkipped: 0,
    proposalsLoading: false,
    proposalsError: null,
    batchBusy: false,
    batchError: null,
    batchResult: null,
  };
}

export async function planWorktreeMergeQueue(
  repoPath: string,
  targets: string[],
  targetBranch: string | null = null,
  budgetMs: number | null = null,
): Promise<MergeQueuePlanReport> {
  return invoke<MergeQueuePlanReport>("cmd_worktree_merge_queue_plan", {
    repoPath,
    targets,
    targetBranch,
    budgetMs,
  });
}

export function buildPlanSignature(
  repoPath: string,
  worktrees: WorktreeInfo[],
  selectedPaths: string[],
  contentRevision: string | null,
  targetBranch: string | null = null,
): { targets: string[]; signature: string } {
  const selectedSet = new Set(selectedPaths);
  const eligible = eligibleLandWorktrees(worktrees).filter((wt) => selectedSet.has(wt.path));
  const targets = eligible
    .map((wt) => wt.branch?.trim() ?? "")
    .filter((b) => b.length > 0);
  const laneParts = eligible
    .map((wt) => `${wt.branch?.trim() ?? ""}@${wt.head ?? ""}`)
    .sort();
  const signature = JSON.stringify([repoPath, targetBranch ?? "", contentRevision ?? "", laneParts]);
  return { targets, signature };
}

const PLAN_DEBOUNCE_MS = 160;

function createLandQueueStore() {
  const { subscribe, update, set } = writable<LandQueueStoreState>({
    drawerOpen: false,
    drawerRepoPath: null,
    repos: {},
  });

  const planSeqByRepo = new Map<string, number>();
  const proposalSeqByRepo = new Map<string, number>();
  const planTimers = new Map<string, ReturnType<typeof setTimeout>>();

  function ensureRepo(state: LandQueueStoreState, repoPath: string): RepoLandQueueState {
    return state.repos[repoPath] ?? emptyRepoLandQueueState();
  }

  function updateRepo(
    repoPath: string,
    updater: (repo: RepoLandQueueState) => RepoLandQueueState,
  ): void {
    update((state) => ({
      ...state,
      repos: {
        ...state.repos,
        [repoPath]: updater(ensureRepo(state, repoPath)),
      },
    }));
  }

  function clearPlanTimer(repoPath: string): void {
    const timer = planTimers.get(repoPath);
    if (timer !== undefined) {
      clearTimeout(timer);
      planTimers.delete(repoPath);
    }
  }

  function bumpPlanSeq(repoPath: string): number {
    const next = (planSeqByRepo.get(repoPath) ?? 0) + 1;
    planSeqByRepo.set(repoPath, next);
    return next;
  }

  function bumpProposalSeq(repoPath: string): number {
    const next = (proposalSeqByRepo.get(repoPath) ?? 0) + 1;
    proposalSeqByRepo.set(repoPath, next);
    return next;
  }

  function getRepoState(repoPath: string): RepoLandQueueState {
    return ensureRepo(get({ subscribe }), repoPath);
  }

  function openDrawer(
    repoPath: string,
    options?: {
      initialSelectedPaths?: string[];
      verifyInScratch?: boolean;
      removeWorktrees?: boolean;
    },
  ): void {
    update((state) => {
      const prev = ensureRepo(state, repoPath);
      const nextRepo: RepoLandQueueState = {
        ...prev,
        selectedPaths:
          options?.initialSelectedPaths !== undefined
            ? [...new Set(options.initialSelectedPaths)]
            : prev.selectedPaths,
        verifyInScratch:
          options?.verifyInScratch !== undefined
            ? options.verifyInScratch
            : prev.verifyInScratch,
        removeWorktrees:
          options?.removeWorktrees !== undefined
            ? options.removeWorktrees
            : prev.removeWorktrees,
      };
      return {
        ...state,
        drawerOpen: true,
        drawerRepoPath: repoPath,
        repos: {
          ...state.repos,
          [repoPath]: nextRepo,
        },
      };
    });
  }

  function closeDrawer(): void {
    const current = get({ subscribe });
    if (current.drawerRepoPath) {
      clearPlanTimer(current.drawerRepoPath);
    }
    update((state) => ({ ...state, drawerOpen: false }));
  }

  function setSelectedPaths(repoPath: string, paths: string[]): void {
    const unique = [...new Set(paths)];
    updateRepo(repoPath, (repo) => ({
      ...repo,
      selectedPaths: unique,
    }));
  }

  function toggleLane(repoPath: string, path: string, checked?: boolean): void {
    updateRepo(repoPath, (repo) => {
      const next = new Set(repo.selectedPaths);
      const shouldAdd = checked ?? !next.has(path);
      if (shouldAdd) next.add(path);
      else next.delete(path);
      return {
        ...repo,
        selectedPaths: [...next],
      };
    });
  }

  function deselectBranch(repoPath: string, worktrees: WorktreeInfo[], branch: string): void {
    const targetPath = worktrees.find((wt) => wt.branch?.trim() === branch.trim())?.path;
    if (!targetPath) return;
    toggleLane(repoPath, targetPath, false);
  }

  function selectCompatibleBatch(
    repoPath: string,
    worktrees: WorktreeInfo[],
    batchTargets: string[],
  ): void {
    const targetSet = new Set(batchTargets.map((t) => t.trim()));
    const eligible = eligibleLandWorktrees(worktrees);
    const nextPaths = eligible
      .filter((wt) => wt.branch && targetSet.has(wt.branch.trim()))
      .map((wt) => wt.path);
    setSelectedPaths(repoPath, nextPaths);
  }

  function setVerifyInScratch(repoPath: string, verifyInScratch: boolean): void {
    updateRepo(repoPath, (repo) => ({ ...repo, verifyInScratch }));
  }

  function setRemoveWorktrees(repoPath: string, removeWorktrees: boolean): void {
    updateRepo(repoPath, (repo) => ({ ...repo, removeWorktrees }));
  }

  function invalidatePlan(repoPath: string): void {
    clearPlanTimer(repoPath);
    bumpPlanSeq(repoPath);
    updateRepo(repoPath, (repo) => ({
      ...repo,
      planSignature: null,
      planLoading: false,
    }));
  }

  async function refreshPlan(
    repoPath: string,
    worktrees: WorktreeInfo[],
    contentRevision: string | null,
    options?: { targetBranch?: string | null; budgetMs?: number | null; force?: boolean },
  ): Promise<MergeQueuePlanReport | null> {
    clearPlanTimer(repoPath);
    const repoState = getRepoState(repoPath);
    const { targets, signature } = buildPlanSignature(
      repoPath,
      worktrees,
      repoState.selectedPaths,
      contentRevision,
      options?.targetBranch ?? null,
    );

    if (targets.length === 0) {
      bumpPlanSeq(repoPath);
      updateRepo(repoPath, (repo) => ({
        ...repo,
        plan: null,
        planLoading: false,
        planError: null,
        planSignature: signature,
      }));
      return null;
    }

    if (!options?.force && repoState.planSignature === signature && repoState.plan && !repoState.planError) {
      return repoState.plan;
    }

    const seq = bumpPlanSeq(repoPath);
    updateRepo(repoPath, (repo) => ({
      ...repo,
      planLoading: true,
      planError: null,
    }));

    try {
      const report = await planWorktreeMergeQueue(
        repoPath,
        targets,
        options?.targetBranch ?? null,
        options?.budgetMs ?? null,
      );
      if (planSeqByRepo.get(repoPath) !== seq) {
        return null;
      }
      updateRepo(repoPath, (repo) => ({
        ...repo,
        plan: report,
        planLoading: false,
        planError: null,
        planSignature: signature,
      }));
      return report;
    } catch (err: unknown) {
      if (planSeqByRepo.get(repoPath) !== seq) {
        return null;
      }
      const message = describeError(err);
      updateRepo(repoPath, (repo) => ({
        ...repo,
        planLoading: false,
        planError: message,
        planSignature: null,
      }));
      return null;
    }
  }

  function schedulePlanRefresh(
    repoPath: string,
    worktrees: WorktreeInfo[],
    contentRevision: string | null,
    options?: { targetBranch?: string | null; budgetMs?: number | null; delayMs?: number },
  ): void {
    clearPlanTimer(repoPath);
    const delay = options?.delayMs ?? PLAN_DEBOUNCE_MS;
    const timer = setTimeout(() => {
      planTimers.delete(repoPath);
      void refreshPlan(repoPath, worktrees, contentRevision, {
        targetBranch: options?.targetBranch ?? null,
        budgetMs: options?.budgetMs ?? null,
      });
    }, delay);
    planTimers.set(repoPath, timer);
  }

  async function refreshProposals(
    repoPath: string,
    branch: string | null = null,
  ): Promise<ProposalSummary[]> {
    const seq = bumpProposalSeq(repoPath);
    updateRepo(repoPath, (repo) => ({
      ...repo,
      proposalsLoading: true,
      proposalsError: null,
    }));
    try {
      const report = await listConflictProposals(repoPath, branch);
      if (proposalSeqByRepo.get(repoPath) !== seq) {
        return getRepoState(repoPath).proposals;
      }
      updateRepo(repoPath, (repo) => ({
        ...repo,
        proposals: report.proposals,
        proposalsSkipped: report.skipped,
        proposalsLoading: false,
        proposalsError: null,
      }));
      return report.proposals;
    } catch (err: unknown) {
      if (proposalSeqByRepo.get(repoPath) !== seq) {
        return getRepoState(repoPath).proposals;
      }
      const message = describeError(err);
      updateRepo(repoPath, (repo) => ({
        ...repo,
        proposalsLoading: false,
        proposalsError: message,
      }));
      return [];
    }
  }

  async function executeBatch(
    repoPath: string,
    worktrees: WorktreeInfo[],
    options: {
      targetBranch?: string | null;
      trustRepo: (path: string) => Promise<boolean>;
      isRepoActive: () => boolean;
      closeStrandedTab?: (path: string) => Promise<void>;
      onAfterLand?: () => Promise<void>;
    },
  ): Promise<WorktreeMergeBatchResult | null> {
    const repoState = getRepoState(repoPath);
    if (repoState.batchBusy || repoState.selectedPaths.length === 0) return null;

    const lanes = buildBatchMergeLanes(worktrees, new Set(repoState.selectedPaths), {
      verifyInScratch: repoState.verifyInScratch,
    });
    if (lanes.length === 0) return null;

    clearPlanTimer(repoPath);
    updateRepo(repoPath, (repo) => ({
      ...repo,
      batchBusy: true,
      batchError: null,
    }));

    try {
      for (const lane of lanes) {
        if (!lane.worktree_path) continue;
        const trusted = await options.trustRepo(lane.worktree_path);
        if (!trusted) {
          updateRepo(repoPath, (repo) => ({ ...repo, batchBusy: false }));
          return null;
        }
      }
      if (!options.isRepoActive()) {
        updateRepo(repoPath, (repo) => ({
          ...repo,
          batchBusy: false,
          batchError: "Repository changed while confirming batch merge; nothing was run.",
        }));
        return null;
      }

      const result = await invoke<WorktreeMergeBatchResult>("cmd_worktree_merge_batch", {
        repoPath,
        targetBranch: options.targetBranch ?? null,
        lanes,
        removeWorktrees: repoState.removeWorktrees,
      });

      const landedPaths = new Set(
        result.outcomes
          .filter((o) => o.ok && o.worktree_path)
          .map((o) => o.worktree_path as string),
      );
      for (const outcome of result.outcomes) {
        if (outcome.worktree_removed && outcome.worktree_path && options.closeStrandedTab) {
          await options.closeStrandedTab(outcome.worktree_path);
        }
      }

      updateRepo(repoPath, (repo) => ({
        ...repo,
        batchBusy: false,
        batchError: null,
        batchResult: result,
        selectedPaths: repo.selectedPaths.filter((p) => !landedPaths.has(p)),
        planSignature: null,
      }));

      await refreshProposals(repoPath);
      if (options.onAfterLand) {
        await options.onAfterLand();
      }
      return result;
    } catch (err: unknown) {
      const message = describeError(err);
      updateRepo(repoPath, (repo) => ({
        ...repo,
        batchBusy: false,
        batchError: message,
      }));
      throw err;
    }
  }

  function resetRepo(repoPath: string): void {
    clearPlanTimer(repoPath);
    bumpPlanSeq(repoPath);
    bumpProposalSeq(repoPath);
    update((state) => {
      const nextRepos = { ...state.repos };
      delete nextRepos[repoPath];
      return {
        ...state,
        drawerOpen: state.drawerRepoPath === repoPath ? false : state.drawerOpen,
        drawerRepoPath: state.drawerRepoPath === repoPath ? null : state.drawerRepoPath,
        repos: nextRepos,
      };
    });
  }

  function resetAll(): void {
    for (const timer of planTimers.values()) clearTimeout(timer);
    planTimers.clear();
    planSeqByRepo.clear();
    proposalSeqByRepo.clear();
    set({
      drawerOpen: false,
      drawerRepoPath: null,
      repos: {},
    });
  }

  return {
    subscribe,
    getRepoState,
    openDrawer,
    closeDrawer,
    setSelectedPaths,
    toggleLane,
    deselectBranch,
    selectCompatibleBatch,
    setVerifyInScratch,
    setRemoveWorktrees,
    invalidatePlan,
    refreshPlan,
    schedulePlanRefresh,
    refreshProposals,
    executeBatch,
    resetRepo,
    resetAll,
  };
}

export const landQueueStore = createLandQueueStore();
