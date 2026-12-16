/**
 * Pure helpers for turn checkpoint browsing, rewind confirmation, and
 * non-destructive sibling worktree forking in `TurnRewindTimeline.svelte`.
 */
import {
  formatOmissionSummary,
  totalOmittedFiles,
  type TurnCheckpointSummary,
} from "../diff/turnCheckpoints";
import { ipcErrorKind } from "../ipc/invoke";

export type TurnRewindActionMode = "rewind" | "fork";

export interface TurnRewindPlan {
  readonly mode: TurnRewindActionMode;
  readonly checkpoint: TurnCheckpointSummary;
  readonly title: string;
  readonly refDisplay: string;
  readonly description: string;
  readonly confirmLabel: string;
  readonly omissions: readonly string[];
  readonly isPartial: boolean;
}

/** Short 6-char commit/id stamp matching the `cp: 9d12e4` chip format. */
export function shortCheckpointStamp(commitOrId: string | null | undefined): string {
  if (!commitOrId) return "";
  const trimmed = commitOrId.trim();
  return trimmed.slice(0, 6);
}

/** Human-readable turn title (e.g. `Turn 1`) with fallback to checkpoint id. */
export function turnDisplayLabel(checkpoint: TurnCheckpointSummary): string {
  const label = checkpoint.label.trim();
  if (label) return label;
  return `Checkpoint ${shortCheckpointStamp(checkpoint.commit || checkpoint.id)}`;
}

/** Filters checkpoints to one Mavi session when requested, or returns all. */
export function filterCheckpointsForSession(
  entries: readonly TurnCheckpointSummary[],
  sessionId: string | null | undefined,
  showAll: boolean,
): TurnCheckpointSummary[] {
  if (showAll || !sessionId) return [...entries];
  return entries.filter((entry) => entry.session_id === sessionId);
}

/** Builds the inline confirmation card content for a rewind or fork action. */
export function buildTurnRewindPlan(
  mode: TurnRewindActionMode,
  checkpoint: TurnCheckpointSummary,
): TurnRewindPlan {
  const label = turnDisplayLabel(checkpoint);
  const stamp = shortCheckpointStamp(checkpoint.commit || checkpoint.id);
  const omissions = formatOmissionSummary(checkpoint.omissions);
  const isPartial = totalOmittedFiles(checkpoint.omissions) > 0 || Boolean(checkpoint.omissions.wholesale);

  if (mode === "fork") {
    return {
      mode,
      checkpoint,
      title: `Confirm fork from ${label}`,
      refDisplay: `${checkpoint.ref_name} (${stamp})`,
      description: "Creates a sibling worktree without modifying current edits",
      confirmLabel: "Fork worktree",
      omissions,
      isPartial,
    };
  }

  return {
    mode,
    checkpoint,
    title: `Confirm rewind to ${label}`,
    refDisplay: `${checkpoint.ref_name} (${stamp})`,
    description: "Resets this worktree to the checkpoint and saves a pre-restore safety snapshot",
    confirmLabel: "Rewind worktree",
    omissions,
    isPartial,
  };
}

/** Builds a stable worktree slug from a checkpoint label and commit stamp. */
export function slugFromCheckpoint(checkpoint: TurnCheckpointSummary): string {
  const base = (checkpoint.label || "turn")
    .toLowerCase()
    .replace(/[^a-z0-9\s-]/g, " ")
    .split(/\s+/)
    .filter(Boolean)
    .slice(0, 3)
    .join("-");
  const stamp = shortCheckpointStamp(checkpoint.commit || checkpoint.id) || "fork";
  return `fork-${base || "turn"}-${stamp}`;
}

/**
 * Returns true only when `cmd_restore_turn_checkpoint` refused with the typed
 * `dirty_worktree` IPC error kind (as opposed to a parked merge/rebase or
 * missing ref), so the UI only offers a forced rewind retry for dirty-worktree
 * refusals without parsing error text.
 */
export function isDirtyWorktreeRestoreError(error: unknown): boolean {
  return ipcErrorKind(error) === "dirty_worktree";
}
