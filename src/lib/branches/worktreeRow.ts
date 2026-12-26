// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { BranchInfo, WorktreeInfo } from "./types";

/** A local branch a new worktree could check out. */
export interface ExistingBranch {
  name: string;
  /**
   * The worktree that has it checked out, which keeps every other worktree from
   * having it: git allows a branch in one worktree at a time.
   */
  heldBy: string | null;
}

/** The local branches, each with the worktree that holds it, the free ones first. */
export function existingBranches(
  branches: readonly Pick<BranchInfo, "name" | "is_remote">[],
  worktrees: readonly Pick<WorktreeInfo, "name" | "branch">[],
): ExistingBranch[] {
  const holders = new Map(worktrees.flatMap((wt) => (wt.branch ? [[wt.branch, wt.name] as const] : [])));
  const local = branches
    .filter((branch) => !branch.is_remote)
    .map(({ name }) => ({ name, heldBy: holders.get(name) ?? null }));
  return [...local.filter((branch) => !branch.heldBy), ...local.filter((branch) => branch.heldBy)];
}

/** What hovering a worktree's row says: what its glyphs and its count stand for. */
export function worktreeRowTitle(
  wt: Pick<
    WorktreeInfo,
    "path" | "branch" | "dirty_files" | "scan_note" | "is_locked" | "lock_reason" | "is_prunable" | "prunable_reason"
  >,
): string {
  const scanned = wt.dirty_files !== null;
  const changes = scanned ? `${wt.dirty_files} change(s)` : (wt.scan_note ?? "not scanned");
  const lines = [wt.path, `${wt.branch ?? "detached"} · ${changes}`];
  if (scanned && wt.scan_note) lines.push(wt.scan_note);
  if (wt.is_locked) lines.push(wt.lock_reason ? `Locked: ${wt.lock_reason}` : "Locked");
  if (wt.is_prunable) lines.push(wt.prunable_reason ? `Can be pruned: ${wt.prunable_reason}` : "Can be pruned");
  return lines.join("\n");
}
