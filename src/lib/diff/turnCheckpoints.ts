/**
 * IPC helpers and pure formatters for `refs/gitpulse/turns/` checkpoint browsing.
 */
import { invoke } from "../ipc/invoke";
import { shortHash } from "../format";
import { formatError } from "../ui/formatError";
import type { ConfirmPromptOptions } from "../stores/modalStore";
import type { Guarded } from "../stores/harnessStore";
import type { OpSnapshotList, OpUndoOutcome, OpUndoPlan } from "../ops/model";

export interface TurnCheckpointSettings {
  enabled: boolean;
  /** Per-repository overrides keyed by canonical common Git directory; omitted when empty. */
  repos?: Record<string, boolean>;
}

/** Mirrors `TurnCheckpointPreviewFile` in src-tauri/src/engine/turn_checkpoint.rs. */
export interface TurnCheckpointPreviewFile {
  path: string;
  status: "modified" | "added" | "deleted" | string;
}

/** Mirrors `TurnCheckpointRestorePreview` in src-tauri/src/engine/turn_checkpoint.rs. */
export interface TurnCheckpointRestorePreview {
  checkpoint_ref: string;
  commit: string;
  tree: string;
  branch: string | null;
  dirty: boolean;
  parked_op: string | null;
  tracked_to_revert: TurnCheckpointPreviewFile[];
  tracked_revert_count: number;
  overwritten_files: string[];
  overwritten_count: number;
  omissions: Omissions;
  truncated: boolean;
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
  file_paths?: string[];
  omissions: Omissions;
}

export interface TurnCheckpointList {
  key: string;
  entries: TurnCheckpointSummary[];
  total: number;
  truncated: boolean;
  has_more: boolean;
  next_offset: number;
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

export type TurnCheckpointFileStatus =
  | "added"
  | "modified"
  | "deleted"
  | "renamed"
  | "copied"
  | "typechange";

export interface TurnCheckpointFileEntry {
  path: string;
  old_path: string | null;
  status: TurnCheckpointFileStatus | string;
  additions: number;
  deletions: number;
  binary: boolean;
}

export interface TurnCheckpointFileList {
  id: string;
  against: string | null;
  base_commit: string;
  commit: string;
  files: TurnCheckpointFileEntry[];
  truncated: boolean;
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

export interface TurnCheckpointFilesRestore extends TurnCheckpointRestore {
  restored_paths: string[];
}

export interface TurnCheckpointPolicyView {
  default_enabled: boolean;
  repos: Record<string, boolean>;
  repo_common_dir: string | null;
  repo_override: boolean | null;
  effective_enabled: boolean;
}

export interface SaveTurnCheckpointPolicyInput {
  defaultEnabled?: boolean | null;
  repoPath?: string | null;
  repoCommonDir?: string | null;
  repoEnabled?: boolean | null;
  clearRepoOverride?: boolean;
}

export interface TurnSessionGroup {
  key: string;
  sessionId: string | null;
  label: string;
  dayLabel: string;
  entries: TurnCheckpointSummary[];
}

export async function listTurnCheckpoints(
  repoPath: string,
  limit = 50,
  offset?: number,
): Promise<TurnCheckpointList> {
  const args: { repoPath: string; limit: number; offset?: number } = { repoPath, limit };
  if (offset !== undefined && offset > 0) {
    args.offset = offset;
  }
  return invoke<TurnCheckpointList>("cmd_list_turn_checkpoints", args);
}

export async function listTurnCheckpointFiles(
  repoPath: string,
  id: string,
  against: string | null = null,
): Promise<TurnCheckpointFileList> {
  return invoke<TurnCheckpointFileList>("cmd_list_turn_checkpoint_files", {
    repoPath,
    id,
    against,
  });
}

export async function diffTurnCheckpoint(
  repoPath: string,
  id: string,
  against: string | null = null,
): Promise<TurnCheckpointDiff> {
  return invoke<TurnCheckpointDiff>("cmd_diff_turn_checkpoint", { repoPath, id, against });
}

export async function previewTurnCheckpointRestore(
  repoPath: string,
  checkpointRef: string,
  options: { worktreePath?: string | null } = {},
): Promise<TurnCheckpointRestorePreview> {
  return invoke<TurnCheckpointRestorePreview>("cmd_preview_turn_checkpoint_restore", {
    repoPath,
    worktreePath: options.worktreePath ?? null,
    checkpointRef,
  });
}

export async function diffTurnCheckpointFile(
  repoPath: string,
  id: string,
  filePath: string,
  options: { against?: string | null; oldPath?: string | null } = {},
): Promise<TurnCheckpointDiff> {
  return invoke<TurnCheckpointDiff>("cmd_diff_turn_checkpoint_file", {
    repoPath,
    id,
    against: options.against ?? null,
    filePath,
    oldPath: options.oldPath ?? null,
  });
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

export async function restoreTurnCheckpointFiles(
  repoPath: string,
  checkpointRef: string,
  paths: readonly string[],
  options: { worktreePath?: string | null; force?: boolean } = {},
): Promise<TurnCheckpointFilesRestore> {
  return invoke<TurnCheckpointFilesRestore>("cmd_restore_turn_checkpoint_files", {
    repoPath,
    worktreePath: options.worktreePath ?? null,
    checkpointRef,
    paths: [...paths],
    force: options.force ?? false,
  });
}

export async function getTurnCheckpointPolicy(
  repoPath: string | null = null,
): Promise<TurnCheckpointPolicyView> {
  return invoke<TurnCheckpointPolicyView>("cmd_turn_checkpoint_policy", {
    repoPath,
  });
}

export async function saveTurnCheckpointPolicy(
  input: SaveTurnCheckpointPolicyInput,
): Promise<TurnCheckpointPolicyView> {
  return invoke<TurnCheckpointPolicyView>("cmd_turn_checkpoint_policy_save", {
    defaultEnabled: input.defaultEnabled ?? null,
    repoPath: input.repoPath ?? null,
    repoCommonDir: input.repoCommonDir ?? null,
    repoEnabled: input.repoEnabled ?? null,
    clearRepoOverride: input.clearRepoOverride ?? false,
  });
}

/**
 * Undoes a pre-restore op snapshot recorded by a full or selective checkpoint
 * restore via `cmd_list_op_snapshots` and `cmd_undo_op_snapshot`.
 */
export async function undoTurnCheckpointRestore(
  repoPath: string,
  seq: number,
  confirmDirty = true,
): Promise<Guarded<OpUndoOutcome>> {
  const list = await invoke<OpSnapshotList>("cmd_list_op_snapshots", {
    repoPath,
    limit: 50,
  });
  const snap = list.entries.find((entry) => entry.seq === seq);
  if (!snap) {
    throw new Error(`Op snapshot #${seq} is no longer available.`);
  }
  const plan: OpUndoPlan = {
    seq: snap.seq,
    expected_refs: snap.refs.map((r) => ({
      refname: r.refname,
      expected_oid: r.current_oid,
    })),
    confirm_dirty: confirmDirty,
  };
  return invoke<Guarded<OpUndoOutcome>>("cmd_undo_op_snapshot", {
    repoPath,
    plan,
  });
}

/** Compact label for the Turns rail status bar matching the approved layout. */
export function formatCheckpointScopeLabel(view: TurnCheckpointPolicyView | null): string {
  if (!view) return "Checkpoints: Off (Global)";
  const state = view.effective_enabled ? "On" : "Off";
  const scope = view.repo_override !== null ? "This repository" : "Global";
  return `Checkpoints: ${state} (${scope})`;
}

/** Whether Apply rewind is permitted given the preview state and user confirmation. */
export function canApplyTurnCheckpointRewind(
  preview: TurnCheckpointRestorePreview | null,
  overwriteConfirmed: boolean,
  restoring = false,
): boolean {
  if (!preview || restoring) return false;
  if (preview.parked_op) return false;
  if (preview.dirty && !overwriteConfirmed) return false;
  return true;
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

function formatDayBucket(epochSeconds: number, nowSeconds: number): string {
  if (!Number.isFinite(epochSeconds) || epochSeconds <= 0) return "";
  const nowDate = new Date(nowSeconds * 1000);
  const entryDate = new Date(epochSeconds * 1000);
  const startOfNow = new Date(nowDate.getFullYear(), nowDate.getMonth(), nowDate.getDate()).getTime();
  const startOfEntry = new Date(
    entryDate.getFullYear(),
    entryDate.getMonth(),
    entryDate.getDate(),
  ).getTime();
  const dayDiff = Math.round((startOfNow - startOfEntry) / 86_400_000);
  if (dayDiff === 0) return "Today";
  if (dayDiff === 1) return "Yesterday";
  return entryDate.toLocaleDateString("en-US", { month: "short", day: "numeric" });
}

/**
 * Groups turn checkpoints by `session_id` while preserving the order of first
 * appearance (newest first).
 */
export function groupTurnsBySession(
  entries: readonly TurnCheckpointSummary[],
  nowSeconds = Math.floor(Date.now() / 1000),
): TurnSessionGroup[] {
  const groups = new Map<string, TurnSessionGroup>();
  for (const entry of entries) {
    const sid = entry.session_id?.trim() || null;
    const key = sid ? `session:${sid}` : "session:__unassigned__";
    let group = groups.get(key);
    if (!group) {
      const label = sid ? `Session ${sid.slice(0, 8)}` : "Unassigned session";
      const dayLabel = formatDayBucket(entry.created_at, nowSeconds);
      group = {
        key,
        sessionId: sid,
        label,
        dayLabel,
        entries: [],
      };
      groups.set(key, group);
    }
    group.entries.push(entry);
  }
  return Array.from(groups.values());
}

/** Extracts a readable repository name from a canonical common `.git` path. */
export function repoDisplayNameFromCommonDir(commonDir: string): string {
  const normalized = commonDir.replace(/\\/g, "/").replace(/\/+$/, "");
  const parts = normalized.split("/").filter(Boolean);
  if (parts.length === 0) return commonDir;
  const last = parts[parts.length - 1];
  if (last === ".git" && parts.length >= 2) {
    return parts[parts.length - 2];
  }
  return last.replace(/\.git$/, "") || last;
}

/** Computes the next selected turn index for keyboard navigation in the drawer. */
export function nextTurnIndexForKey(
  currentIndex: number,
  total: number,
  key: string,
): number | null {
  if (total <= 0) return null;
  switch (key) {
    case "ArrowDown":
    case "j":
      return currentIndex < 0 ? 0 : Math.min(total - 1, currentIndex + 1);
    case "ArrowUp":
    case "k":
      return currentIndex <= 0 ? 0 : currentIndex - 1;
    case "Home":
      return 0;
    case "End":
      return total - 1;
    default:
      return null;
  }
}

