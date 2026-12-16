/**
 * Pure helpers for turn checkpoint badges, warnings, /rewind and /undo target
 * selection, and restore confirmation copy inside Mavi chat.
 */
import { formatOmissionSummary, totalOmittedFiles } from "../diff/turnCheckpoints";
import type { ThreadState, TurnCheckpointRecord, TurnCheckpoints } from "./types";

/** Whether a checkpoint omitted any untracked files (partial snapshot). */
export function isCheckpointPartial(record: TurnCheckpointRecord | null | undefined): boolean {
  if (!record?.omissions) return false;
  return totalOmittedFiles(record.omissions) > 0 || record.omissions.wholesale !== null;
}

/** Whether a checkpoint has a git ref that can be restored. */
export function isCheckpointRestorable(record: TurnCheckpointRecord | null | undefined): record is TurnCheckpointRecord & {
  readonly refName: string;
} {
  return Boolean(record && record.refName && record.outcome !== "skipped" && record.outcome !== "failed");
}

/**
 * Primary checkpoint to display for a turn (in timeline footers and the Changes
 * panel): prefers the completed `end` checkpoint, falling back to `start`.
 */
export function primaryTurnCheckpoint(
  entry: TurnCheckpoints | undefined,
): TurnCheckpointRecord | null {
  if (!entry) return null;
  if (entry.end) return entry.end;
  if (entry.start) return entry.start;
  return null;
}

/**
 * Best checkpoint to restore when rewinding to a specific turn from the
 * timeline or Changes panel: prefers `end` if restorable, else `start`.
 */
export function restorableTurnCheckpoint(
  entry: TurnCheckpoints | undefined,
): (TurnCheckpointRecord & { readonly refName: string }) | null {
  if (!entry) return null;
  if (isCheckpointRestorable(entry.end)) return entry.end;
  if (isCheckpointRestorable(entry.start)) return entry.start;
  return null;
}

/**
 * Best checkpoint to restore for `/undo` (reverting the latest turn's edits):
 * only accepts a restorable checkpoint representing the latest turn's undo
 * boundary — the latest turn's `start` snapshot, or the immediately preceding
 * turn's (`latest - 1`) `end` snapshot. Never falls back to an older turn's
 * `start` checkpoint or the latest turn's `end` checkpoint.
 */
export function selectUndoTarget(
  thread: ThreadState,
): { turn: number; checkpoint: TurnCheckpointRecord & { readonly refName: string } } | null {
  const turns = Object.keys(thread.turnCheckpoints)
    .map((k) => Number(k))
    .filter((n) => Number.isFinite(n))
    .sort((a, b) => b - a);
  if (turns.length === 0) return null;

  const latest = Math.max(turns[0]!, thread.turn);
  const latestEntry = thread.turnCheckpoints[latest];
  if (isCheckpointRestorable(latestEntry?.start)) {
    return { turn: latest, checkpoint: latestEntry.start };
  }
  if (latest > 1) {
    const prevEntry = thread.turnCheckpoints[latest - 1];
    if (isCheckpointRestorable(prevEntry?.end)) {
      return { turn: latest, checkpoint: prevEntry.end };
    }
  }
  return null;
}

/** Latest turn number that has any checkpoint record, for `/rewind`. */
export function selectRewindTurn(thread: ThreadState): number | null {
  const turns = Object.keys(thread.turnCheckpoints)
    .map((k) => Number(k))
    .filter((n) => Number.isFinite(n))
    .sort((a, b) => b - a);
  return turns[0] ?? null;
}

/** Compact identifier shown on badges (commit short hash, else tail of id). */
export function shortCheckpointId(record: TurnCheckpointRecord): string {
  if (record.commit) return record.commit.slice(0, 6);
  if (record.id) return record.id.slice(-6);
  return "none";
}

/** Human-readable status word for the Changes checkpoint strip. */
export function checkpointStatusWord(record: TurnCheckpointRecord): string {
  if (record.outcome === "skipped") return "skipped";
  if (record.outcome === "failed") return "failed";
  if (isCheckpointPartial(record)) return "partial";
  if (record.outcome === "unchanged") return "unchanged";
  if (record.outcome === "coalesced") return "coalesced";
  return "saved";
}

/** Warning tone when skipped, failed, or partial. */
export function checkpointTone(record: TurnCheckpointRecord): "warn" | "neutral" {
  if (record.outcome === "skipped" || record.outcome === "failed" || isCheckpointPartial(record)) {
    return "warn";
  }
  return "neutral";
}

/** Concise explanation for tooltips and warning pills. */
export function checkpointWarningText(record: TurnCheckpointRecord): string | null {
  if (record.outcome === "skipped" || record.outcome === "failed") {
    return record.reason || (record.outcome === "skipped" ? "Checkpoint was skipped." : "Checkpoint failed.");
  }
  if (record.omissions && isCheckpointPartial(record)) {
    const notes = formatOmissionSummary(record.omissions);
    return notes.length > 0 ? notes.join("; ") : "Some untracked files were omitted from this checkpoint.";
  }
  return null;
}

/** Builds the confirmation modal options for restoring a turn checkpoint. */
export function buildRestoreConfirmOptions(
  turn: number,
  checkpoint: TurnCheckpointRecord & { readonly refName: string },
  mode: "undo" | "rewind" = "rewind",
): { title: string; message: string; confirmLabel: string; cancelLabel: string; destructive: boolean } {
  const lines: string[] = [
    mode === "undo"
      ? `Revert the worktree to the checkpoint before Turn ${turn} (${checkpoint.refName}).`
      : `Restore the worktree to Turn ${turn} (${checkpoint.refName}).`,
  ];
  const warning = checkpointWarningText(checkpoint);
  if (warning) {
    lines.push(`Partial checkpoint note: ${warning}`);
  }
  lines.push(
    "Waylode saves a pre-restore safety snapshot of HEAD and tracked changes before restoring. Untracked files modified since this checkpoint are not included in the safety snapshot and may be overwritten.",
  );
  return {
    title: mode === "undo" ? `Undo Turn ${turn}?` : `Restore Turn ${turn}?`,
    message: lines.join("\n\n"),
    confirmLabel: mode === "undo" ? "Undo edits" : "Restore turn",
    cancelLabel: "Cancel",
    destructive: true,
  };
}
