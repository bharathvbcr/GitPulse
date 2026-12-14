/**
 * IPC helpers and pure formatters for `refs/gitpulse/turns/` checkpoint browsing,
 * manual capture, guarded rewind, fork, and settings.
 */
import { invoke } from "../ipc/invoke";

/** Mirrors `TurnEvent` in src-tauri/src/engine/turn_checkpoint.rs. */
export type TurnEvent = "turn_start" | "turn_end";

/** Mirrors `CaptureOutcome` in src-tauri/src/engine/turn_checkpoint.rs. */
export type CaptureOutcome = "captured" | "unchanged" | "coalesced" | "skipped" | "failed";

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

/** Mirrors `CaptureResult` in src-tauri/src/engine/turn_checkpoint.rs. */
export interface CaptureResult {
  outcome: CaptureOutcome;
  event: TurnEvent;
  reason: string | null;
  key: string | null;
  id: string | null;
  ref_name: string | null;
  commit: string | null;
  tree: string | null;
  head: string | null;
  omissions: Omissions;
  pruned: number;
  prune_error: string | null;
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

/** Mirrors `TurnCheckpointFork` in src-tauri/src/engine/turn_checkpoint.rs. */
export interface TurnCheckpointFork {
  checkpoint_ref: string;
  commit: string;
  branch: string;
  worktree_path: string | null;
}

export async function getTurnCheckpointSettings(): Promise<TurnCheckpointSettings> {
  return invoke<TurnCheckpointSettings>("cmd_turn_checkpoint_settings");
}

export async function saveTurnCheckpointSettings(
  settings: TurnCheckpointSettings,
): Promise<TurnCheckpointSettings> {
  return invoke<TurnCheckpointSettings>("cmd_turn_checkpoint_settings_save", { settings });
}

export async function listTurnCheckpoints(
  repoPath: string,
  limit = 50,
  allBranches = false,
): Promise<TurnCheckpointList> {
  return invoke<TurnCheckpointList>("cmd_list_turn_checkpoints", {
    repoPath,
    limit,
    allBranches,
  });
}

export async function diffTurnCheckpoint(
  repoPath: string,
  id: string,
  against: string | null = null,
  options: { checkpointRef?: string | null; againstRef?: string | null } = {},
): Promise<TurnCheckpointDiff> {
  return invoke<TurnCheckpointDiff>("cmd_diff_turn_checkpoint", {
    repoPath,
    id,
    against,
    checkpointRef: options.checkpointRef ?? null,
    againstRef: options.againstRef ?? null,
  });
}

export async function captureTurnCheckpoint(
  repoPath: string,
  label: string | null = null,
): Promise<CaptureResult> {
  return invoke<CaptureResult>("cmd_capture_turn_checkpoint", { repoPath, label });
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

export async function forkTurnCheckpoint(
  repoPath: string,
  checkpointRef: string,
  branchName: string,
  worktreePath: string | null = null,
): Promise<TurnCheckpointFork> {
  return invoke<TurnCheckpointFork>("cmd_fork_turn_checkpoint", {
    repoPath,
    checkpointRef,
    branchName,
    worktreePath,
  });
}

/** Extracts `<key>` from `refs/gitpulse/turns/<key>/<stamp>`, or null if malformed. */
export function checkpointKeyOf(refName: string): string | null {
  const prefix = "refs/gitpulse/turns/";
  if (!refName.startsWith(prefix)) return null;
  const rest = refName.slice(prefix.length);
  const slash = rest.indexOf("/");
  if (slash <= 0) return null;
  return rest.slice(0, slash);
}

/** Detects a dirty-worktree refusal from `restore_turn_checkpoint`. */
export function isDirtyTreeRestoreError(message: string): boolean {
  const lower = message.toLowerCase();
  return lower.includes("uncommitted changes") || lower.includes("became dirty");
}

/** Suggests a valid default branch name when forking a checkpoint. */
export function defaultForkBranchName(entry: TurnCheckpointSummary): string {
  const suffix = entry.id.replace(/[^a-zA-Z0-9_-]/g, "").slice(-6) || shortStampFallback(entry.commit);
  return `checkpoint/${suffix}`;
}

function shortStampFallback(commit: string): string {
  return commit.slice(0, 7) || "fork";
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
