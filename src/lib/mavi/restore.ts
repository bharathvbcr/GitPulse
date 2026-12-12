/**
 * Whole-turn worktree rewind and one-click undo orchestration for Mavi threads.
 *
 * Keeps all confirmation prompts, omission warnings, dirty-worktree consent,
 * active-turn phase guards, and op-snapshot undo logic in one testable module.
 */
import {
  formatOmissionSummary,
  restoreTurnCheckpoint,
  undoTurnCheckpointRestore,
  type TurnCheckpointRestore,
} from "../diff/turnCheckpoints";
import { askConfirm } from "../stores/modalStore";
import { toastStore } from "../stores/toastStore";
import { appendTimelineNotice } from "./reduce";
import type { MaviPhase, NoticeItem, ThreadState, TurnCheckpointRecord } from "./types";

export interface RestoreTurnDeps {
  confirm?: typeof askConfirm;
  restore?: typeof restoreTurnCheckpoint;
  undo?: typeof undoTurnCheckpointRestore;
  toast?: Pick<typeof toastStore, "success" | "warning" | "error" | "info">;
  refreshRepo?: (repoPath: string) => void | Promise<void>;
}

/** Returns the restorable end-of-turn checkpoint record for `turn`, if any. */
export function restorableTurnCheckpoint(
  thread: ThreadState | null | undefined,
  turn: number,
): TurnCheckpointRecord | null {
  const end = thread?.turnCheckpoints?.[turn]?.end;
  if (!end?.refName) return null;
  if (end.outcome !== "captured" && end.outcome !== "unchanged") return null;
  return end;
}

/** True when an error from `cmd_restore_turn_checkpoint` indicates uncommitted local changes. */
export function isDirtyWorktreeError(err: unknown): boolean {
  const message = err instanceof Error ? err.message : String(err);
  return /working tree (?:has uncommitted changes|became dirty)/i.test(message);
}

/** Builds the confirmation message for restoring to `turn`, including any omission notes. */
export function buildRestoreConfirmMessage(turn: number, record: TurnCheckpointRecord): string {
  const lines = [
    `Restore tracked files and the index in this worktree to the state after Turn ${turn}.`,
    "HEAD stays on its current branch, and Waylode saves a pre-restore snapshot so you can undo this rewind.",
  ];
  if (record.omissions) {
    const notes = formatOmissionSummary(record.omissions);
    if (notes.length > 0) {
      lines.push(`Checkpoint omissions: ${notes.join("; ")}.`);
    }
  }
  return lines.join("\n\n");
}

/**
 * Restores a local Mavi worktree to the captured end-of-turn checkpoint for `turn`.
 *
 * Refuses while the thread is in `working` or `approval` phase, prompts with
 * `askConfirm` (including any `Omissions` summary), asks for explicit consent
 * before passing `force: true` on a dirty worktree, and surfaces the returned
 * pre-restore snapshot in both a timeline notice and toast with one-click Undo.
 */
export async function restoreMaviTurn(
  opts: {
    thread: ThreadState;
    root: string | null;
    phase: MaviPhase | null;
    turn: number;
  },
  deps: RestoreTurnDeps = {},
): Promise<TurnCheckpointRestore | null> {
  const confirm = deps.confirm ?? askConfirm;
  const restore = deps.restore ?? restoreTurnCheckpoint;
  const toast = deps.toast ?? toastStore;

  if (!opts.root) {
    toast.warning("Turn checkpoints apply to local worktrees only.");
    return null;
  }
  if (opts.phase === "working" || opts.phase === "approval") {
    toast.warning("Wait for the active turn or approval to finish before restoring files.");
    return null;
  }
  const checkpoint = restorableTurnCheckpoint(opts.thread, opts.turn);
  if (!checkpoint?.refName) {
    toast.warning(`Turn ${opts.turn} does not have a captured checkpoint to restore.`);
    return null;
  }

  const confirmed = await confirm({
    title: `Restore worktree to Turn ${opts.turn}?`,
    message: buildRestoreConfirmMessage(opts.turn, checkpoint),
    confirmLabel: "Restore turn",
    cancelLabel: "Cancel",
  });
  if (!confirmed) return null;

  let restored: TurnCheckpointRestore;
  try {
    restored = await restore(opts.root, checkpoint.refName, { force: false });
  } catch (err) {
    if (!isDirtyWorktreeError(err)) {
      const detail = err instanceof Error ? err.message : String(err);
      toast.error(`Couldn't restore Turn ${opts.turn}: ${detail}`);
      return null;
    }
    const forceConfirmed = await confirm({
      title: "Overwrite uncommitted changes?",
      message:
        `The worktree has uncommitted edits. Overwriting them will restore tracked files and the index to Turn ${opts.turn}. ` +
        "Waylode still saves a pre-restore snapshot so you can undo.",
      confirmLabel: "Overwrite and restore",
      cancelLabel: "Keep current files",
      destructive: true,
    });
    if (!forceConfirmed) return null;
    try {
      restored = await restore(opts.root, checkpoint.refName, { force: true });
    } catch (forceErr) {
      const detail = forceErr instanceof Error ? forceErr.message : String(forceErr);
      toast.error(`Couldn't restore Turn ${opts.turn}: ${detail}`);
      return null;
    }
  }

  const notice = appendTimelineNotice(opts.thread, {
    turn: opts.turn,
    tone: "info",
    text: `Worktree restored to Turn ${opts.turn} · Pre-restore snapshot #${restored.op_snapshot_seq} (${restored.op_snapshot_ref}) saved.`,
    undoRestore: {
      repoPath: opts.root,
      turn: opts.turn,
      opSnapshotRef: restored.op_snapshot_ref,
      opSnapshotSeq: restored.op_snapshot_seq,
      undone: false,
    },
  });

  await deps.refreshRepo?.(opts.root);

  toast.success(`Worktree restored to Turn ${opts.turn} · Pre-restore snapshot saved`, {
    label: "Undo restore",
    onClick: () => undoMaviRestore(opts.thread, notice, deps),
  });

  return restored;
}

/**
 * Reverts a prior turn-checkpoint restore via `cmd_undo_op_snapshot`.
 * Returns `false` if undo failed so a toast action stays available.
 */
export async function undoMaviRestore(
  thread: ThreadState,
  notice: NoticeItem,
  deps: RestoreTurnDeps = {},
): Promise<boolean> {
  const undo = deps.undo ?? undoTurnCheckpointRestore;
  const toast = deps.toast ?? toastStore;
  const info = notice.undoRestore;
  if (!info || info.undone) return true;

  try {
    await undo(info.repoPath, info.opSnapshotSeq);
    info.undone = true;
    appendTimelineNotice(thread, {
      turn: info.turn,
      tone: "info",
      text: `Undid restore to Turn ${info.turn} from snapshot #${info.opSnapshotSeq}.`,
    });
    await deps.refreshRepo?.(info.repoPath);
    toast.success(`Restored worktree to pre-rewind state (snapshot #${info.opSnapshotSeq}).`);
    return true;
  } catch (err) {
    const detail = err instanceof Error ? err.message : String(err);
    toast.error(`Couldn't undo restore: ${detail}`);
    return false;
  }
}
