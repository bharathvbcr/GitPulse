/**
 * IPC helpers and pure formatters for `refs/gitpulse/turns/` checkpoint browsing.
 */
import { invoke } from "../ipc/invoke";
import type { Guarded } from "../ipc/policy";
import type { OpSnapshotList, OpUndoOutcome, OpUndoPlan } from "../ops/model";
import { formatError } from "../ui/formatError";

/** Mirrors `TurnCheckpointSettings` in src-tauri/src/tool_config.rs. */
export interface TurnCheckpointSettings {
  enabled: boolean;
}

/** Mirrors `Omissions` in src-tauri/src/engine/turn_checkpoint.rs: what a checkpoint left out. */
export interface Omissions {
  untracked_found: number;
  untracked_admitted: number;
  env_files: number;
  secret_flagged: number;
  unreadable_or_special: number;
  too_large: number;
  nested_repos: number;
  tool_state: number;
  wholesale: string | null;
  wholesale_detail: string | null;
  cap_files: number;
  cap_bytes: number;
  found_bytes: number;
}

export interface TurnCheckpointSummary {
  id: string;
  ref_name: string;
  commit: string;
  tree: string;
  parent: string | null;
  created_at: number;
  label: string;
  event: string | null;
  session_id: string | null;
  branch: string | null;
  files: number;
  additions: number;
  deletions: number;
  stats_complete: boolean;
  omissions: Omissions;
}

export interface TurnCheckpointList {
  key: string;
  entries: TurnCheckpointSummary[];
  total: number;
  truncated: boolean;
}

export interface TurnCheckpointDiff {
  id: string;
  against: string | null;
  base_commit: string;
  commit: string;
  patch: string;
  truncated: boolean;
  redacted: boolean;
}

export interface TurnCheckpointRestore {
  checkpoint_ref: string;
  commit: string;
  tree: string;
  branch: string | null;
  head_before: string | null;
  head_after: string | null;
  op_snapshot_ref: string;
  op_snapshot_seq: number;
  forced: boolean;
}

export async function listTurnCheckpoints(
  repoPath: string,
  limit = 50,
): Promise<TurnCheckpointList> {
  return invoke<TurnCheckpointList>("cmd_list_turn_checkpoints", { repoPath, limit });
}

export async function diffTurnCheckpoint(
  repoPath: string,
  id: string,
  against: string | null = null,
): Promise<TurnCheckpointDiff> {
  return invoke<TurnCheckpointDiff>("cmd_diff_turn_checkpoint", { repoPath, id, against });
}

export async function restoreTurnCheckpoint(
  repoPath: string,
  checkpointRef: string,
  options: { worktreePath?: string | null; force?: boolean } = {},
): Promise<TurnCheckpointRestore> {
  return invoke<TurnCheckpointRestore>("cmd_restore_turn_checkpoint", {
    repoPath,
    worktreePath: options.worktreePath ?? null,
    checkpointRef,
    force: options.force ?? false,
  });
}

export async function getTurnCheckpointSettings(): Promise<TurnCheckpointSettings> {
  return invoke<TurnCheckpointSettings>("cmd_turn_checkpoint_settings");
}

export async function saveTurnCheckpointSettings(
  settings: TurnCheckpointSettings,
): Promise<TurnCheckpointSettings> {
  return invoke<TurnCheckpointSettings>("cmd_turn_checkpoint_settings_save", { settings });
}

/**
 * Returns true when `cmd_restore_turn_checkpoint` refused because the working
 * tree has uncommitted changes and requires an explicit `force: true` retry.
 */
export function isDirtyWorktreeRestoreError(err: unknown): boolean {
  const text = formatError(err).toLowerCase();
  return text.includes("force=true") && (text.includes("uncommitted") || text.includes("dirty"));
}

/**
 * Undoes a prior `cmd_restore_turn_checkpoint` using the pre-restore op
 * snapshot (`op_snapshot_ref` / `op_snapshot_seq`) recorded by the engine.
 */
export async function undoTurnCheckpointRestore(
  repoPath: string,
  opSnapshotRef: string,
  opSnapshotSeq: number,
): Promise<Guarded<OpUndoOutcome>> {
  const list = await invoke<OpSnapshotList>("cmd_list_op_snapshots", {
    repoPath,
    limit: 50,
  });
  const snap = list.entries.find(
    (entry) => entry.op_ref === opSnapshotRef || entry.seq === opSnapshotSeq,
  );
  if (!snap) {
    throw new Error(`Pre-restore snapshot ${opSnapshotRef} is no longer available.`);
  }
  const plan: OpUndoPlan = {
    seq: snap.seq,
    expected_refs: snap.refs.map((ref) => ({
      refname: ref.refname,
      expected_oid: ref.current_oid,
    })),
    confirm_dirty: true,
  };
  return invoke<Guarded<OpUndoOutcome>>("cmd_undo_op_snapshot", { repoPath, plan });
}

/**
 * Builds the confirmation copy for restoring a turn checkpoint, naming the
 * checkpoint label, short commit hash, and any omitted files.
 */
export function buildRestoreConfirmMessage(
  entry: TurnCheckpointSummary,
  shortCommit: string,
): string {
  const label = entry.label || entry.id;
  const lines = [
    `Restore "${label}" (${shortCommit}) into the working tree and index?`,
    "HEAD stays on your current branch, and a pre-restore snapshot is recorded so you can undo.",
  ];
  const hasOmissions =
    totalOmittedFiles(entry.omissions) > 0 || Boolean(entry.omissions.wholesale);
  if (hasOmissions) {
    const notes = formatOmissionSummary(entry.omissions);
    const detail = notes.length > 0 ? notes.join("; ") : "some files were omitted";
    lines.push(`Warning — checkpoint omissions: ${detail}. Omitted files were not captured in this checkpoint.`);
  }
  return lines.join("\n\n");
}

export interface GuardedRestoreHandlers {
  confirm: (options: {
    title: string;
    message: string;
    confirmLabel: string;
    destructive?: boolean;
  }) => Promise<boolean>;
  restore?: typeof restoreTurnCheckpoint;
  undo?: typeof undoTurnCheckpointRestore;
  onRestored?: () => void | Promise<void>;
  onUndone?: () => void | Promise<void>;
  notifySuccess: (
    message: string,
    action: { label: string; onClick: () => Promise<boolean | void> },
  ) => void;
  notifyInfo: (message: string) => void;
  notifyError: (message: string) => void;
  describeFailure: (err: unknown) => string;
  shortCommit: (commit: string) => string;
}

/**
 * Runs the guarded checkpoint restore flow:
 * 1. Confirm restore (naming label, short hash, and any checkpoint omissions).
 * 2. Attempt `restoreTurnCheckpoint` with `force: false`.
 * 3. If refused for uncommitted changes, ask a destructive confirmation before retrying with `force: true`.
 * 4. Refresh repository state and show a toast with an Undo action wired to `cmd_undo_op_snapshot`.
 */
export async function executeGuardedCheckpointRestore(
  repoPath: string,
  entry: TurnCheckpointSummary,
  handlers: GuardedRestoreHandlers,
): Promise<TurnCheckpointRestore | null> {
  const shortCommit = handlers.shortCommit(entry.commit);
  const confirmed = await handlers.confirm({
    title: "Restore checkpoint?",
    message: buildRestoreConfirmMessage(entry, shortCommit),
    confirmLabel: "Restore checkpoint",
  });
  if (!confirmed) return null;

  const doRestore = handlers.restore ?? restoreTurnCheckpoint;
  const doUndo = handlers.undo ?? undoTurnCheckpointRestore;

  let restored: TurnCheckpointRestore;
  try {
    restored = await doRestore(repoPath, entry.ref_name, { force: false });
  } catch (err) {
    if (!isDirtyWorktreeRestoreError(err)) {
      handlers.notifyError(handlers.describeFailure(err));
      return null;
    }
    const overwrite = await handlers.confirm({
      title: "Overwrite uncommitted changes?",
      message:
        `The working tree has uncommitted changes. Restoring "${entry.label || entry.id}" (${shortCommit}) will overwrite tracked modifications.\n\n` +
        "A pre-restore snapshot will be recorded so you can undo this restore.",
      confirmLabel: "Overwrite and restore",
      destructive: true,
    });
    if (!overwrite) return null;
    try {
      restored = await doRestore(repoPath, entry.ref_name, { force: true });
    } catch (retryErr) {
      handlers.notifyError(handlers.describeFailure(retryErr));
      return null;
    }
  }

  await handlers.onRestored?.();

  const restoredShort = handlers.shortCommit(restored.commit);
  handlers.notifySuccess(`Restored checkpoint ${restoredShort}`, {
    label: "Undo",
    onClick: async () => {
      try {
        await doUndo(repoPath, restored.op_snapshot_ref, restored.op_snapshot_seq);
        await handlers.onUndone?.();
        handlers.notifyInfo(`Undid restore of checkpoint ${restoredShort}.`);
      } catch (undoErr) {
        handlers.notifyError(handlers.describeFailure(undoErr));
        return false;
      }
    },
  });

  return restored;
}

export function totalOmittedFiles(omissions: Omissions): number {
  const skippedUntracked = Math.max(0, omissions.untracked_found - omissions.untracked_admitted);
  return (
    skippedUntracked +
    omissions.env_files +
    omissions.secret_flagged +
    omissions.unreadable_or_special +
    omissions.too_large +
    omissions.nested_repos +
    omissions.tool_state
  );
}

export function formatOmissionSummary(omissions: Omissions): string[] {
  const notes: string[] = [];
  if (omissions.wholesale) {
    const detail = omissions.wholesale_detail ? `: ${omissions.wholesale_detail}` : "";
    notes.push(`Skipped untracked snapshot (${omissions.wholesale}${detail})`);
  } else {
    const skippedUntracked = Math.max(0, omissions.untracked_found - omissions.untracked_admitted);
    if (skippedUntracked > 0) {
      notes.push(
        `${skippedUntracked} untracked file${skippedUntracked === 1 ? "" : "s"} skipped by cap`,
      );
    }
  }
  if (omissions.env_files > 0) {
    notes.push(`${omissions.env_files} .env file${omissions.env_files === 1 ? "" : "s"} excluded`);
  }
  if (omissions.secret_flagged > 0) {
    notes.push(
      `${omissions.secret_flagged} secret-flagged file${omissions.secret_flagged === 1 ? "" : "s"} excluded`,
    );
  }
  if (omissions.unreadable_or_special > 0) {
    notes.push(
      `${omissions.unreadable_or_special} unreadable or special file${omissions.unreadable_or_special === 1 ? "" : "s"} skipped`,
    );
  }
  if (omissions.too_large > 0) {
    notes.push(`${omissions.too_large} oversized file${omissions.too_large === 1 ? "" : "s"} skipped`);
  }
  if (omissions.nested_repos > 0) {
    notes.push(
      `${omissions.nested_repos} nested ${omissions.nested_repos === 1 ? "repository" : "repositories"} skipped`,
    );
  }
  if (omissions.tool_state > 0) {
    notes.push(`${omissions.tool_state} tool-state file${omissions.tool_state === 1 ? "" : "s"} skipped`);
  }
  return notes;
}

export function filterTurnCheckpoints(
  entries: readonly TurnCheckpointSummary[],
  query: string,
): TurnCheckpointSummary[] {
  const needle = query.trim().toLowerCase();
  if (!needle) return [...entries];
  return entries.filter((entry) =>
    [entry.label, entry.branch ?? "", entry.session_id ?? "", entry.id, entry.event ?? "", entry.commit]
      .some((field) => field.toLowerCase().includes(needle)),
  );
}

export function formatRelativeTurnTime(
  epochSeconds: number,
  nowSeconds = Math.floor(Date.now() / 1000),
): string {
  if (!Number.isFinite(epochSeconds) || epochSeconds <= 0) return "";
  const delta = Math.max(0, Math.floor(nowSeconds - epochSeconds));
  if (delta < 60) return "just now";
  const mins = Math.floor(delta / 60);
  if (mins < 60) return `${mins}m ago`;
  const hours = Math.floor(mins / 60);
  if (hours < 24) return `${hours}h ago`;
  const days = Math.floor(hours / 24);
  return `${days}d ago`;
}
