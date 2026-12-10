import { writable } from "svelte/store";
import type { WorktreeInfo } from "../branches/types";
import { isCaseInsensitiveFs, sameRepo } from "../repos/paths";

export interface WorktreeStoreState {
  repoPath: string | null;
  worktrees: WorktreeInfo[];
}

const EMPTY_STATE: WorktreeStoreState = {
  repoPath: null,
  worktrees: [],
};

/**
 * Maps local branch names checked out in linked (non-main, non-bare) worktrees
 * to their WorktreeInfo record. BranchList uses this to render `wt` ownership
 * badges without changing Rust's `BranchInfo` IPC payload.
 */
export function linkedWorktreesByBranch(worktrees: WorktreeInfo[]): Map<string, WorktreeInfo> {
  const map = new Map<string, WorktreeInfo>();
  for (const wt of worktrees) {
    if (wt.is_main || wt.is_bare || !wt.branch) continue;
    if (!map.has(wt.branch)) {
      map.set(wt.branch, wt);
    }
  }
  return map;
}

/**
 * Returns the linked-worktree branch map when the store's snapshot belongs to
 * `repoPath`, or an empty map if the store holds another repository's rows.
 */
export function linkedWorktreesForRepo(
  state: WorktreeStoreState,
  repoPath: string | null,
): Map<string, WorktreeInfo> {
  if (!repoPath || !state.repoPath) return new Map();
  if (!sameRepo(state.repoPath, repoPath, { caseInsensitive: isCaseInsensitiveFs() })) {
    return new Map();
  }
  return linkedWorktreesByBranch(state.worktrees);
}

function createWorktreeStore() {
  const { subscribe, set } = writable<WorktreeStoreState>(EMPTY_STATE);

  return {
    subscribe,
    /** Publishes the latest `cmd_list_worktrees` snapshot for a repository. */
    setForRepo(repoPath: string, worktrees: WorktreeInfo[]) {
      set({ repoPath, worktrees });
    },
    /** Clears cached worktrees on repository switch or reset. */
    clear(repoPath: string | null = null) {
      set({ repoPath, worktrees: [] });
    },
  };
}

export const worktreeStore = createWorktreeStore();
