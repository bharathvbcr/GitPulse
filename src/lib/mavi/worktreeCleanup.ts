/**
 * Safe worktree removal for Mavi threads.
 *
 * Only worktrees that Mavi itself created (`ownedByMavi === true`) may be
 * removed from Mavi's end-session or thread-remove dialogs, and removal always
 * passes `force: false` so dirty worktrees are refused cleanly without losing
 * uncommitted changes or deleting the thread record.
 */
import { get } from "svelte/store";
import { repoStore, type MutationTarget } from "../stores/repoStore";
import type { MutationOutcome } from "../stores/mutationOutcome";
import type { WorktreeRemoval } from "../branches/types";
import type { ThreadRecord, ThreadWorktree } from "./threads";

export interface WorktreeCleanupDeps {
  targetForPath: (repoPath: string) => Promise<MutationTarget | null>;
  removeWorktree: (
    targetPath: string,
    force: boolean,
    target?: MutationTarget | null,
    handled?: boolean,
  ) => Promise<MutationOutcome<WorktreeRemoval>>;
  closeStrandedTab: (worktreePath: string) => Promise<void>;
}

const defaultDeps: WorktreeCleanupDeps = {
  targetForPath: (repoPath) => repoStore.targetForPath(repoPath),
  removeWorktree: (targetPath, force, target, handled) =>
    repoStore.removeWorktree(targetPath, force, target, handled),
  closeStrandedTab: async (worktreePath) => {
    const stranded = get(repoStore).openTabs.find((tab) => tab.path === worktreePath);
    if (stranded) await repoStore.closeTab(stranded.id);
  },
};

export type WorktreeCleanupResult =
  | { readonly ok: true }
  | { readonly ok: false; readonly error: string; readonly outcome?: MutationOutcome<WorktreeRemoval> };

/** True only when this thread owns a Mavi-created sibling worktree eligible for cleanup. */
export function canRemoveThreadWorktree(record: Pick<ThreadRecord, "worktree"> | null | undefined): boolean {
  const wt = record?.worktree;
  return Boolean(wt && wt.ownedByMavi && wt.parentRepo.trim() && wt.worktreePath.trim());
}

/**
 * Removes a Mavi-owned worktree with `force: false` via `repoStore.removeWorktree`.
 *
 * Refuses immediately if `ownedByMavi` is not true. Callers must keep the thread
 * record intact when `{ ok: false }` is returned so dirty worktrees are never orphaned
 * without a trace.
 */
export async function removeOwnedThreadWorktree(
  worktree: ThreadWorktree | null | undefined,
  deps: WorktreeCleanupDeps = defaultDeps,
): Promise<WorktreeCleanupResult> {
  if (!worktree || !worktree.ownedByMavi) {
    return { ok: false, error: "This worktree was not created by Mavi and cannot be removed here." };
  }
  const parentRepo = worktree.parentRepo.trim();
  const worktreePath = worktree.worktreePath.trim();
  if (!parentRepo || !worktreePath) {
    return { ok: false, error: "Worktree ownership metadata is incomplete." };
  }
  const target = await deps.targetForPath(parentRepo);
  if (!target) {
    return { ok: false, error: "Couldn't open the parent repository to remove this worktree." };
  }
  const outcome = await deps.removeWorktree(worktreePath, false, target, true);
  if (!outcome.ok) {
    return {
      ok: false,
      outcome,
      error: outcome.error ?? "Couldn't remove the worktree (it may have uncommitted changes).",
    };
  }
  try {
    await deps.closeStrandedTab(worktreePath);
  } catch {
    // Best-effort tab cleanup after the worktree directory is already removed.
  }
  return { ok: true };
}
