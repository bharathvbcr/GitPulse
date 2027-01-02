// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Git LFS wire types and formatting helpers shared across DiffViewer and
 * Repository Controls.
 *
 * Structs here mirror `src-tauri/src/engine/lfs.rs` field-for-field and are
 * verified by `bun run check:types`.
 */
import type { FileBlob } from "../files/types";

export const REPO_TASK_PROGRESS_EVENT = "repo-task-progress";

/** Mirrors `RepoTaskProgressEvent` in `src-tauri/src/engine/lfs.rs`. */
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

/** Mirrors `LfsObjectPreview` in `src-tauri/src/engine/lfs.rs`. */
export interface LfsObjectPreview {
  oid: string;
  downloaded: boolean;
  size_bytes: number | null;
  oversize: boolean;
  max_bytes: number;
  blob: FileBlob | null;
}

/** Mirrors `LfsTrackRule` in `src-tauri/src/engine/lfs.rs`. */
export interface LfsTrackRule {
  pattern: string;
  source: string;
  lockable: boolean;
}

/** Mirrors `LfsTrackedFile` in `src-tauri/src/engine/lfs.rs`. */
export interface LfsTrackedFile {
  path: string;
  oid: string;
  downloaded: boolean;
  size: string | null;
}

/** Mirrors `LfsLock` in `src-tauri/src/engine/lfs.rs`. */
export interface LfsLock {
  id: string;
  path: string;
  owner: string | null;
  locked_at: string | null;
}

/** Mirrors `LfsStatusReport` in `src-tauri/src/engine/lfs.rs`. */
export interface LfsStatusReport {
  installed: boolean;
  version: string | null;
  rules: LfsTrackRule[];
  files: LfsTrackedFile[];
  files_truncated: boolean;
  total_files: number;
}

/** Mirrors `LfsLocksReport` in `src-tauri/src/engine/lfs.rs`. */
export interface LfsLocksReport {
  installed: boolean;
  locks: LfsLock[];
  truncated: boolean;
  total: number;
}

/** Validates a Git LFS track/untrack glob pattern before sending it to the backend. */
export function validateLfsPattern(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return "Enter a file pattern to track (for example, *.psd).";
  if (trimmed.length > 512) return "Pattern is too long (maximum 512 characters).";
  if (/[\x00-\x1f\x7f]/.test(trimmed)) return "Pattern cannot contain control characters.";
  if (trimmed.startsWith("-") || trimmed.startsWith(":")) {
    return "Pattern cannot start with '-' or ':'.";
  }
  if (
    trimmed.startsWith("/") ||
    trimmed.startsWith("\\") ||
    /^[A-Za-z]:/.test(trimmed) ||
    trimmed.split(/[/\\]/).includes("..")
  ) {
    return "Pattern must stay inside the repository and cannot contain '..'.";
  }
  return null;
}

/** Validates a repository-relative file path for Git LFS lock and unlock actions. */
export function validateLfsPath(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return "Enter a repository-relative file path.";
  if (trimmed.length > 4096) return "File path is too long (maximum 4096 characters).";
  if (/[\x00-\x1f\x7f]/.test(trimmed)) return "File path cannot contain control characters.";
  if (trimmed.startsWith("-") || trimmed.startsWith(":")) {
    return "File path cannot start with '-' or ':'.";
  }
  if (
    trimmed.startsWith("/") ||
    trimmed.startsWith("\\") ||
    /^[A-Za-z]:/.test(trimmed) ||
    trimmed.split(/[/\\]/).includes("..")
  ) {
    return "File path must be repository-relative and cannot contain '..'.";
  }
  return null;
}

/** Parses a `cmd_lfs_status` payload, throwing if its shape is unreadable. */
export function parseLfsStatusReport(raw: unknown): LfsStatusReport {
  if (!raw || typeof raw !== "object") {
    throw new Error("Git LFS status was not readable.");
  }
  const rec = raw as Partial<Record<keyof LfsStatusReport, unknown>>;
  if (
    typeof rec.installed !== "boolean" ||
    (rec.version !== null && typeof rec.version !== "string") ||
    !Array.isArray(rec.rules) ||
    !Array.isArray(rec.files) ||
    typeof rec.files_truncated !== "boolean" ||
    typeof rec.total_files !== "number"
  ) {
    throw new Error("Git LFS status was not readable.");
  }

  const rules: LfsTrackRule[] = [];
  for (const item of rec.rules) {
    if (!item || typeof item !== "object") {
      throw new Error("Git LFS tracking rules were not readable.");
    }
    const r = item as Partial<Record<keyof LfsTrackRule, unknown>>;
    if (
      typeof r.pattern !== "string" ||
      typeof r.source !== "string" ||
      typeof r.lockable !== "boolean"
    ) {
      throw new Error("Git LFS tracking rules were not readable.");
    }
    rules.push({ pattern: r.pattern, source: r.source, lockable: r.lockable });
  }

  const files: LfsTrackedFile[] = [];
  for (const item of rec.files) {
    if (!item || typeof item !== "object") {
      throw new Error("Git LFS tracked files were not readable.");
    }
    const f = item as Partial<Record<keyof LfsTrackedFile, unknown>>;
    if (
      typeof f.path !== "string" ||
      typeof f.oid !== "string" ||
      typeof f.downloaded !== "boolean" ||
      (f.size !== null && typeof f.size !== "string")
    ) {
      throw new Error("Git LFS tracked files were not readable.");
    }
    files.push({ path: f.path, oid: f.oid, downloaded: f.downloaded, size: f.size });
  }

  return {
    installed: rec.installed,
    version: rec.version,
    rules,
    files,
    files_truncated: rec.files_truncated,
    total_files: rec.total_files,
  };
}

/** Parses a `cmd_lfs_list_locks` payload, throwing if its shape is unreadable. */
export function parseLfsLocksReport(raw: unknown): LfsLocksReport {
  if (!raw || typeof raw !== "object") {
    throw new Error("Git LFS locks list was not readable.");
  }
  const rec = raw as Partial<Record<keyof LfsLocksReport, unknown>>;
  if (
    typeof rec.installed !== "boolean" ||
    !Array.isArray(rec.locks) ||
    typeof rec.truncated !== "boolean" ||
    typeof rec.total !== "number"
  ) {
    throw new Error("Git LFS locks list was not readable.");
  }

  const locks: LfsLock[] = [];
  for (const item of rec.locks) {
    if (!item || typeof item !== "object") {
      throw new Error("Git LFS locks list was not readable.");
    }
    const l = item as Partial<Record<keyof LfsLock, unknown>>;
    if (
      typeof l.id !== "string" ||
      typeof l.path !== "string" ||
      (l.owner !== null && typeof l.owner !== "string") ||
      (l.locked_at !== null && typeof l.locked_at !== "string")
    ) {
      throw new Error("Git LFS locks list was not readable.");
    }
    locks.push({
      id: l.id,
      path: l.path,
      owner: l.owner,
      locked_at: l.locked_at,
    });
  }

  return {
    installed: rec.installed,
    locks,
    truncated: rec.truncated,
    total: rec.total,
  };
}

/** One-line summary for the Git LFS card header. */
export function describeLfsStatus(report: LfsStatusReport): string {
  if (!report.installed) return "git-lfs unavailable";
  const ruleCount = report.rules.length;
  const fileCount = report.total_files;
  if (ruleCount === 0 && fileCount === 0) return "No patterns tracked";
  const ruleLabel = `${ruleCount} pattern${ruleCount === 1 ? "" : "s"}`;
  const fileLabel = `${fileCount} file${fileCount === 1 ? "" : "s"}`;
  return `${ruleLabel} · ${fileLabel}`;
}

/** Consequence message shown during two-stage confirmation for untracking a pattern. */
export function lfsUntrackConsequence(pattern: string): string {
  return `Removes '${pattern}' from .gitattributes so future commits store matching files directly in Git instead of LFS. Existing LFS history is kept.`;
}

/** Consequence message shown during two-stage confirmation for force-unlocking a file. */
export function lfsForceUnlockConsequence(target: string): string {
  return `Force-unlocks '${target}' on the remote even if another contributor holds the lock. Coordinate with the owner to avoid conflicting binary edits.`;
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

/** Generates a unique client-side operation id for streaming progress correlation. */
export function nextOperationId(prefix: string): string {
  return `${prefix}-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 8)}`;
}
