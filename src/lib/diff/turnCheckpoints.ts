/**
 * IPC helpers and pure formatters for `refs/gitpulse/turns/` checkpoint browsing.
 */
import { invoke } from "../ipc/invoke";
import { shortHash } from "../format";
import { formatError } from "../ui/formatError";
import type { ConfirmPromptOptions } from "../stores/modalStore";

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

const DIRTY_WORKTREE_RESTORE_PATTERNS = [
  /working tree has uncommitted changes/i,
  /working tree became dirty before restore/i,
];

/**
 * True when `cmd_restore_turn_checkpoint` refused because the working tree has
 * uncommitted edits and requires an explicit destructive confirmation (`force: true`).
 */
export function isDirtyWorktreeRestoreError(err: unknown): boolean {
  const text = formatError(err);
  return DIRTY_WORKTREE_RESTORE_PATTERNS.some((pattern) => pattern.test(text));
}

export type TurnCheckpointRestoreOutcome =
  | { status: "cancelled" }
  | { status: "restored"; result: TurnCheckpointRestore };

export interface TurnCheckpointRestoreDeps {
  confirm: (options: Omit<ConfirmPromptOptions, "mode">) => Promise<boolean>;
  restore: (
    repoPath: string,
    checkpointRef: string,
    options?: { worktreePath?: string | null; force?: boolean },
  ) => Promise<TurnCheckpointRestore>;
  refreshRepo: (repoPath: string) => Promise<void>;
  refreshTurns: () => Promise<void>;
  notifySuccess: (message: string) => void;
}

/**
 * Runs the two-step confirmed turn checkpoint restore flow:
 * 1. Confirms restore (noting the undoable pre-restore snapshot).
 * 2. Calls `restore(..., { force: false })`.
 * 3. If the backend refuses a dirty working tree, prompts with a destructive
 *    confirmation and retries with `{ force: true }`.
 * 4. Refreshes repository status and turn checkpoints, then notifies via toast.
 */
export async function executeTurnCheckpointRestore(
  repoPath: string,
  turn: Pick<TurnCheckpointSummary, "id" | "label" | "ref_name" | "commit">,
  deps: TurnCheckpointRestoreDeps,
): Promise<TurnCheckpointRestoreOutcome> {
  const turnLabel = turn.label || turn.id;
  const confirmed = await deps.confirm({
    title: "Restore turn checkpoint?",
    message:
      `Restore tracked files to "${turnLabel}" (${shortHash(turn.commit)})?\n\n` +
      "An undoable pre-restore snapshot is saved before updating files, and HEAD stays on its current branch.",
    confirmLabel: "Restore",
    cancelLabel: "Cancel",
  });
  if (!confirmed) {
    return { status: "cancelled" };
  }

  let result: TurnCheckpointRestore;
  try {
    result = await deps.restore(repoPath, turn.ref_name, { force: false });
  } catch (err) {
    if (!isDirtyWorktreeRestoreError(err)) {
      throw err;
    }
    const forceConfirmed = await deps.confirm({
      title: "Overwrite uncommitted changes?",
      message:
        `The working tree has uncommitted changes. Overwrite tracked files with "${turnLabel}" (${shortHash(turn.commit)})?\n\n` +
        "A pre-restore snapshot is still saved before overwriting so you can undo.",
      confirmLabel: "Overwrite and restore",
      cancelLabel: "Cancel",
      destructive: true,
    });
    if (!forceConfirmed) {
      return { status: "cancelled" };
    }
    result = await deps.restore(repoPath, turn.ref_name, { force: true });
  }

  await deps.refreshRepo(repoPath);
  await deps.refreshTurns();
  deps.notifySuccess(`Restored "${turnLabel}" (snapshot #${result.op_snapshot_seq}).`);
  return { status: "restored", result };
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
