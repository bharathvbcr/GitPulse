/**
 * Direct worktree Git landing and checkpoint-undo IPC wrappers for Mavi.
 *
 * Every command passes the thread's `root` directly to Tauri commands instead
 * of calling `repoStore.openRepo(root)`, so reviewing and landing edits in an
 * isolated worktree never switches the repository tab. Every mutating command
 * still passes through Waylode's command gate and secret scanner in Rust.
 */
import { invoke } from "../ipc/invoke";
import type { FilePatch, UnifiedDiffLine } from "../diff/patchBuilder";
import type { OpSnapshotList, OpUndoOutcome, OpUndoPlan } from "../ops/model";
import type { FileStatus } from "../repos/storeTypes";
import type { Guarded } from "../stores/harnessStore";
import type { MaviHunk } from "./types";

/**
 * Converts a numbered `MaviHunk` (from an applied edit or `git diff`) into a
 * `FilePatch` suitable for `cmd_stage_selective_patch`, with every addition
 * and deletion line in the hunk selected.
 */
export function buildHunkFilePatch(filePath: string, hunk: MaviHunk): FilePatch {
  let oldLine = hunk.oldStart;
  let newLine = hunk.newStart;
  const lines: UnifiedDiffLine[] = [];

  for (const raw of hunk.lines) {
    const sign = raw[0];
    const content = raw.length > 0 ? raw.slice(1) : "";
    if (sign === "+") {
      lines.push({
        line_type: "Addition",
        new_line_no: newLine,
        content,
        is_selected: true,
      });
      newLine += 1;
    } else if (sign === "-") {
      lines.push({
        line_type: "Deletion",
        old_line_no: oldLine,
        content,
        is_selected: true,
      });
      oldLine += 1;
    } else {
      lines.push({
        line_type: "Context",
        old_line_no: oldLine,
        new_line_no: newLine,
        content,
        is_selected: false,
      });
      oldLine += 1;
      newLine += 1;
    }
  }

  return {
    old_path: filePath,
    new_path: filePath,
    hunks: [
      {
        old_start: hunk.oldStart,
        old_lines: hunk.oldLines,
        new_start: hunk.newStart,
        new_lines: hunk.newLines,
        header: `@@ -${hunk.oldStart},${hunk.oldLines} +${hunk.newStart},${hunk.newLines} @@`,
        lines,
      },
    ],
  };
}

export async function fetchWorktreeStatus(root: string): Promise<FileStatus[]> {
  return invoke<FileStatus[]>("cmd_get_status", { repoPath: root });
}

export async function stageWorktreeFile(root: string, filePath: string): Promise<Guarded<void>> {
  return invoke<Guarded<void>>("cmd_stage_file", { repoPath: root, filePath });
}

export async function unstageWorktreeFile(root: string, filePath: string): Promise<Guarded<void>> {
  return invoke<Guarded<void>>("cmd_unstage_file", { repoPath: root, filePath });
}

export async function stageWorktreeHunk(root: string, filePath: string, hunk: MaviHunk): Promise<void> {
  const filePatch = buildHunkFilePatch(filePath, hunk);
  await invoke<void>("cmd_stage_selective_patch", { repoPath: root, filePatch });
}

export async function discardWorktreeFile(root: string, filePath: string): Promise<Guarded<void>> {
  return invoke<Guarded<void>>("cmd_discard_changes", { repoPath: root, filePath });
}

export async function commitWorktree(
  root: string,
  message: string,
  options: { amend?: boolean; allowSecrets?: boolean } = {},
): Promise<Guarded<string>> {
  return invoke<Guarded<string>>("cmd_commit", {
    repoPath: root,
    message,
    amend: options.amend ?? false,
    allowSecrets: options.allowSecrets ?? false,
  });
}

/**
 * True when `restore_turn_checkpoint` refused because the worktree has
 * uncommitted changes and `force` was false.
 */
export function isDirtyWorktreeRestoreError(err: unknown): boolean {
  const message = err instanceof Error ? err.message : String(err);
  return /working tree (?:has uncommitted changes|became dirty)/i.test(message);
}

/**
 * Undoes a turn checkpoint restore using the pre-restore op snapshot recorded
 * under `refs/gitpulse/ops/*`.
 */
export async function undoTurnRestoreSnapshot(
  root: string,
  opSnapshotSeq: number,
): Promise<Guarded<OpUndoOutcome>> {
  const list = await invoke<OpSnapshotList>("cmd_list_op_snapshots", {
    repoPath: root,
    limit: 50,
  });
  const snap = list.snapshots.find((s) => s.seq === opSnapshotSeq);
  if (!snap) {
    throw new Error(`Pre-restore snapshot #${opSnapshotSeq} is no longer available.`);
  }
  const plan: OpUndoPlan = {
    seq: snap.seq,
    expected_refs: snap.refs.map((r) => ({
      refname: r.refname,
      expected_oid: r.current_oid,
    })),
    confirm_dirty: true,
  };
  return invoke<Guarded<OpUndoOutcome>>("cmd_undo_op_snapshot", {
    repoPath: root,
    plan,
  });
}
