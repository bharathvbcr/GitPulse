/**
 * IPC helpers and pure formatters for `refs/gitpulse/turns/` checkpoint browsing
 * and selective restore.
 */
import { invoke } from "../ipc/invoke";
import type { MaviHunk } from "../mavi/types";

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

export interface TurnCheckpointPathsRestore {
  checkpoint_ref: string;
  commit: string;
  tree: string;
  branch: string | null;
  head_before: string | null;
  head_after: string | null;
  op_snapshot_ref: string;
  op_snapshot_seq: number;
  forced: boolean;
  restored_paths: string[];
  removed_paths: string[];
}

export interface CheckpointDiffFile {
  readonly path: string;
  readonly kind: "modified" | "added_after" | "deleted_after";
  readonly added: number;
  readonly removed: number;
  readonly hunks: MaviHunk[];
  readonly binary: boolean;
}

interface OpSnapshotRefEntry {
  refname: string;
  current_oid: string | null;
}

interface OpSnapshotEntry {
  seq: number;
  refs: OpSnapshotRefEntry[];
}

interface OpSnapshotListPayload {
  entries: OpSnapshotEntry[];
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

export async function restoreTurnCheckpointPaths(
  repoPath: string,
  checkpointRef: string,
  paths: readonly string[],
  options: { worktreePath?: string | null; force?: boolean } = {},
): Promise<TurnCheckpointPathsRestore> {
  return invoke<TurnCheckpointPathsRestore>("cmd_restore_turn_checkpoint_paths", {
    repoPath,
    worktreePath: options.worktreePath ?? null,
    checkpointRef,
    paths: [...paths],
    force: options.force ?? false,
  });
}

export async function undoOpSnapshotBySeq(repoPath: string, seq: number): Promise<void> {
  const list = await invoke<OpSnapshotListPayload>("cmd_list_op_snapshots", {
    repoPath,
    limit: 50,
  });
  const snap = list.entries.find((entry) => entry.seq === seq);
  if (!snap) {
    throw new Error(`Safety snapshot #${seq} is no longer available.`);
  }
  const plan = {
    seq: snap.seq,
    expected_refs: snap.refs.map((ref) => ({
      refname: ref.refname,
      expected_oid: ref.current_oid,
    })),
    confirm_dirty: true,
  };
  await invoke("cmd_undo_op_snapshot", {
    repoPath,
    plan,
  });
}

/**
 * Splits a multi-file unified diff (`diffTurnCheckpoint` patch) into per-file
 * entries for the selective restore preview.
 *
 * When diffing `targetCheckpoint` (base) -> `currentCheckpoint` (head):
 * - A `new file mode` entry (`--- /dev/null`) was created after the target
 *   checkpoint, so restoring to the target checkpoint will remove it (`added_after`).
 * - A `deleted file mode` entry (`+++ /dev/null`) was deleted after the target
 *   checkpoint, so restoring to the target checkpoint will bring it back (`deleted_after`).
 */
export function parseTurnCheckpointDiff(patch: string): CheckpointDiffFile[] {
  if (!patch.trim()) return [];
  const files: {
    path: string;
    kind: "modified" | "added_after" | "deleted_after";
    added: number;
    removed: number;
    hunks: MaviHunk[];
    binary: boolean;
  }[] = [];

  let current: (typeof files)[number] | null = null;
  let currentHunk: {
    oldStart: number;
    oldLines: number;
    newStart: number;
    newLines: number;
    lines: string[];
  } | null = null;

  for (const line of patch.split("\n")) {
    const diffMatch = /^diff --git a\/(.+?) b\/(.+)$/.exec(line);
    if (diffMatch) {
      current = {
        path: diffMatch[2]!,
        kind: "modified",
        added: 0,
        removed: 0,
        hunks: [],
        binary: false,
      };
      currentHunk = null;
      files.push(current);
      continue;
    }
    if (!current) continue;
    if (line.startsWith("new file mode ") || line === "--- /dev/null") {
      current.kind = "added_after";
      continue;
    }
    if (line.startsWith("deleted file mode ") || line === "+++ /dev/null") {
      current.kind = "deleted_after";
      continue;
    }
    if (/^Binary files /.test(line) || line === "GIT binary patch") {
      current.binary = true;
      continue;
    }
    const hunkHeader = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/.exec(line);
    if (hunkHeader) {
      currentHunk = {
        oldStart: Number(hunkHeader[1]),
        oldLines: hunkHeader[2] === undefined ? 1 : Number(hunkHeader[2]),
        newStart: Number(hunkHeader[3]),
        newLines: hunkHeader[4] === undefined ? 1 : Number(hunkHeader[4]),
        lines: [],
      };
      current.hunks.push(currentHunk);
      continue;
    }
    if (!currentHunk) continue;
    if (line.startsWith("+")) {
      current.added += 1;
      currentHunk.lines.push(line);
    } else if (line.startsWith("-")) {
      current.removed += 1;
      currentHunk.lines.push(line);
    } else if (line.startsWith(" ")) {
      currentHunk.lines.push(line);
    }
  }

  return files;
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
