/**
 * Git LFS and shared streaming task runner wire types and helpers.
 *
 * Structs here mirror `src-tauri/src/engine/lfs.rs` and
 * `src-tauri/src/engine/task_runner.rs` field-for-field.
 */

export const REPO_TASK_PROGRESS_EVENT = "repo-task-progress";

/** Mirrors `RepoTaskProgressEvent` in `src-tauri/src/engine/task_runner.rs`. */
export interface RepoTaskProgressEvent {
  operation_id: string;
  kind: string;
  phase: string;
  percent: number | null;
  bytes_done: number | null;
  bytes_total: number | null;
  files_done: number | null;
  files_total: number | null;
  message: string;
  done: boolean;
  cancelled: boolean;
}

/** Mirrors `LfsVersionInfo` in `src-tauri/src/engine/lfs.rs`. */
export interface LfsVersionInfo {
  installed: boolean;
  version: string | null;
  raw: string | null;
  error: string | null;
}

/** Mirrors `LfsTrackedPattern` in `src-tauri/src/engine/lfs.rs`. */
export interface LfsTrackedPattern {
  pattern: string;
  source: string;
}

/** Mirrors `LfsFileEntry` in `src-tauri/src/engine/lfs.rs`. */
export interface LfsFileEntry {
  oid: string;
  path: string;
  downloaded: boolean;
  size_display: string | null;
}

/** Mirrors `LfsLockInfo` in `src-tauri/src/engine/lfs.rs`. */
export interface LfsLockInfo {
  id: string;
  path: string;
  owner: string;
  locked_at: string | null;
}

/** Mirrors `LfsStatusReport` in `src-tauri/src/engine/lfs.rs`. */
export interface LfsStatusReport {
  version: LfsVersionInfo;
  patterns: LfsTrackedPattern[];
  files: LfsFileEntry[];
  files_truncated: boolean;
}

/** Mirrors `LfsLockList` in `src-tauri/src/engine/lfs.rs`. */
export interface LfsLockList {
  locks: LfsLockInfo[];
  truncated: boolean;
}

/** Formats a byte count into a compact human-readable label. */
export function formatTransferBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B";
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  const kib = bytes / 1024;
  if (kib < 1024) return `${kib.toFixed(kib >= 100 ? 0 : 1)} KB`;
  const mib = kib / 1024;
  if (mib < 1024) return `${mib.toFixed(mib >= 100 ? 0 : 1)} MB`;
  const gib = mib / 1024;
  return `${gib.toFixed(2)} GB`;
}

/** Summarizes a streaming progress event's bytes and file counts for the progress banner. */
export function formatTaskMetrics(event: RepoTaskProgressEvent): string {
  const parts: string[] = [];
  if (event.bytes_done !== null && event.bytes_total !== null && event.bytes_total > 0) {
    parts.push(`${formatTransferBytes(event.bytes_done)} / ${formatTransferBytes(event.bytes_total)}`);
  } else if (event.bytes_done !== null && event.bytes_done > 0) {
    parts.push(formatTransferBytes(event.bytes_done));
  }
  if (event.files_done !== null && event.files_total !== null && event.files_total > 0) {
    parts.push(`${event.files_done} of ${event.files_total} files`);
  }
  if (parts.length === 0 && event.percent !== null) {
    parts.push(`${event.percent}%`);
  }
  return parts.join(" · ");
}

/** Human-readable headline for a streaming task kind. */
export function taskHeadline(kind: string, phase: string): string {
  switch (kind) {
    case "lfs_pull":
      return "Pulling LFS objects...";
    case "lfs_fetch":
      return "Fetching LFS objects...";
    case "lfs_prune":
      return "Pruning local LFS cache...";
    case "submodule_add":
      return "Adding submodule...";
    case "submodule_update_remote":
      return "Updating submodules from remote...";
    case "submodule_update":
      return "Updating submodules...";
    default:
      return phase || "Running repository task...";
  }
}

/** Validates an LFS pattern before sending it over IPC. */
export function validateLfsPatternInput(pattern: string): string | null {
  const trimmed = pattern.trim();
  if (!trimmed) return "Enter a file pattern such as *.psd or assets/*.glb.";
  if (trimmed.startsWith("-")) return "Pattern must not start with '-'.";
  if (trimmed.length > 256) return "Pattern is too long (maximum 256 characters).";
  return null;
}

/** Generates a unique client-side operation id for streaming progress correlation. */
export function nextOperationId(prefix: string): string {
  return `${prefix}-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
}
