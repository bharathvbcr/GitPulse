/**
 * Pure state-machine helpers for `TurnRestoreDialog.svelte` and post-restore
 * undo plan construction. Kept framework-free so every guard (parked ops,
 * dirty confirmation, loading/restoring locks, and undo CAS expectations)
 * can be unit-tested directly.
 */
import { shortHash } from "../format";
import type { TurnCheckpointRestorePreview } from "./turnCheckpoints";

export type TurnRestoreDialogPhase =
  | "loading"
  | "error"
  | "blocked_parked_op"
  | "dirty_unconfirmed"
  | "ready"
  | "restoring";

export interface TurnRestoreDialogSnapshot {
  loading: boolean;
  restoring: boolean;
  error: string | null;
  preview: TurnCheckpointRestorePreview | null;
  overwriteUncommitted: boolean;
}

export function deriveRestoreDialogPhase(state: TurnRestoreDialogSnapshot): TurnRestoreDialogPhase {
  if (state.restoring) return "restoring";
  if (state.loading) return "loading";
  if (state.error || !state.preview) return "error";
  if (state.preview.parked_operation) return "blocked_parked_op";
  if (state.preview.dirty && !state.overwriteUncommitted) return "dirty_unconfirmed";
  return "ready";
}

export function canConfirmRestore(state: TurnRestoreDialogSnapshot): boolean {
  return deriveRestoreDialogPhase(state) === "ready";
}

export function displayBranchName(refName: string | null): string | null {
  if (!refName) return null;
  return refName.startsWith("refs/heads/") ? refName.slice("refs/heads/".length) : refName;
}

export function formatBranchSafetyCopy(preview: TurnCheckpointRestorePreview): {
  prefix: string;
  target: string;
  suffix: string;
} {
  const branch = displayBranchName(preview.current_branch);
  if (branch) {
    return {
      prefix: "HEAD stays attached to ",
      target: branch,
      suffix: ". A recovery snapshot will be saved first.",
    };
  }
  const head = preview.head_oid ? shortHash(preview.head_oid) : "HEAD";
  return {
    prefix: "HEAD stays detached at ",
    target: head,
    suffix: ". A recovery snapshot will be saved first.",
  };
}

export function formatParkedOpRemediation(operation: string): string {
  return `Cannot restore while a ${operation} is in progress. Finish or abort the ${operation} first, then try again.`;
}

export interface OpSnapshotRefExpectationInput {
  refname: string;
  current_oid: string | null;
}

export interface OpSnapshotUndoSource {
  seq: number;
  refs: readonly OpSnapshotRefExpectationInput[];
}

export interface TurnRestoreUndoPlan {
  seq: number;
  expected_refs: { refname: string; expected_oid: string | null }[];
  confirm_dirty: boolean;
}

/**
 * Builds the `OpUndoPlan` for undoing a turn-checkpoint restore.
 *
 * `confirm_dirty` is set to `true` because restoring a turn checkpoint updates
 * the working tree and index to the checkpoint tree without moving `HEAD`, so
 * the worktree legitimately differs from `HEAD` immediately after restore.
 */
export function buildTurnRestoreUndoPlan(snapshot: OpSnapshotUndoSource): TurnRestoreUndoPlan {
  return {
    seq: snapshot.seq,
    expected_refs: snapshot.refs.map((ref) => ({
      refname: ref.refname,
      expected_oid: ref.current_oid,
    })),
    confirm_dirty: true,
  };
}
