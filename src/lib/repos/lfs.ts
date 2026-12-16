/**
 * Native Git LFS frontend types, pointer parser, and IPC wrappers.
 *
 * Mirrors `src-tauri/src/engine/lfs/mod.rs` and `src-tauri/src/commands/lfs.rs`.
 */

import { invoke } from "../ipc/invoke";
import type { Guarded } from "../stores/harnessStore";

export const LFS_POINTER_VERSION = "https://git-lfs.github.com/spec/v1";
export const LFS_LEGACY_POINTER_VERSION = "https://hawser.github.com/spec/v1";
export const LFS_TRANSFER_PROGRESS_EVENT = "lfs-transfer-progress";

/** Mirrors Rust `LfsObjectInfo`. */
export interface LfsObjectInfo {
  path: string;
  oid: string;
  size: number;
  downloaded: boolean;
  smudged: boolean;
}

/** Mirrors Rust `LfsLock`. */
export interface LfsLock {
  id: string;
  path: string;
  owner: string;
  locked_at: string;
}

/** Mirrors Rust `LfsStatus`. */
export interface LfsStatus {
  enabled: boolean;
  endpoint: string | null;
  tracked_patterns: string[];
  objects: LfsObjectInfo[];
  locks: LfsLock[];
  local_cache_bytes: number;
  local_cache_objects: number;
  locks_error: string | null;
}

/** Mirrors Rust `LfsTransferProgress`. */
export interface LfsTransferProgress {
  oid: string;
  path: string | null;
  operation: string;
  bytes_transferred: number;
  bytes_total: number;
  objects_done: number;
  objects_total: number;
  done: boolean;
}

/** Mirrors Rust `LfsTransferProgressEvent` (emitted on `lfs-transfer-progress`). */
export interface LfsTransferProgressEvent extends LfsTransferProgress {
  id: string;
}

/** Mirrors Rust `LfsAction`, an internally tagged enum. */
export type LfsAction =
  | { kind: "pull"; path: string | null; remote: string | null }
  | { kind: "fetch"; path: string | null; remote: string | null }
  | { kind: "push"; remote: string | null }
  | { kind: "track"; pattern: string }
  | { kind: "untrack"; pattern: string }
  | { kind: "lock"; path: string; remote: string | null }
  | { kind: "unlock"; id: string; force: boolean; remote: string | null }
  | { kind: "list_locks"; remote: string | null }
  | { kind: "prune" };

/** Mirrors Rust `LfsActionResult`. */
export interface LfsActionResult {
  summary: string;
  transferred_objects: number;
  transferred_bytes: number;
  smudged_files: number;
  pruned_objects: number;
  freed_bytes: number;
  lock: LfsLock | null;
  locks: LfsLock[];
}

/** Mirrors Rust `LfsPreview`. */
export interface LfsPreview {
  path: string;
  oid: string;
  size: number;
  mime: string;
  cached: boolean;
  base64: string | null;
  text: string | null;
  truncated: boolean;
}

/** Parsed client-side Git LFS v1 pointer. */
export interface ParsedLfsPointer {
  version: string;
  oid: string;
  size: number;
}

/** Extracted old/new LFS pointers for a diff section. */
export interface LfsPointerDiff {
  oldPointer: ParsedLfsPointer | null;
  newPointer: ParsedLfsPointer | null;
}

const HEX_64 = /^[0-9a-f]{64}$/;

/** Parses a canonical Git LFS v1 pointer block. */
export function parseLfsPointer(raw: string): ParsedLfsPointer | null {
  if (!raw || raw.length > 1024) return null;
  let version: string | null = null;
  let oid: string | null = null;
  let size: number | null = null;

  for (const rawLine of raw.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line) continue;
    const spaceIdx = line.indexOf(" ");
    if (spaceIdx <= 0) return null;
    const key = line.slice(0, spaceIdx);
    const value = line.slice(spaceIdx + 1);
    if (!value) return null;

    if (key === "version") {
      if (
        version !== null ||
        (value !== LFS_POINTER_VERSION && value !== LFS_LEGACY_POINTER_VERSION)
      ) {
        return null;
      }
      version = value;
    } else if (key === "oid") {
      if (oid !== null || !value.startsWith("sha256:")) return null;
      const hex = value.slice("sha256:".length);
      if (!HEX_64.test(hex)) return null;
      oid = hex;
    } else if (key === "size") {
      if (size !== null || !/^\d+$/.test(value)) return null;
      const parsed = Number(value);
      if (!Number.isSafeInteger(parsed) || parsed < 0) return null;
      size = parsed;
    } else if (key.startsWith("ext-")) {
      continue;
    } else {
      return null;
    }
  }

  if (version === null || oid === null || size === null) return null;
  return { version, oid, size };
}

/**
 * Inspects a unified diff text and returns parsed old/new Git LFS pointers if the
 * file diff represents a Git LFS pointer file.
 */
export function extractLfsPointerDiff(diffText: string | null | undefined): LfsPointerDiff | null {
  if (
    !diffText ||
    (!diffText.includes(LFS_POINTER_VERSION) && !diffText.includes(LFS_LEGACY_POINTER_VERSION))
  ) {
    return null;
  }
  const oldLines: string[] = [];
  const newLines: string[] = [];
  let inHunk = false;

  for (const line of diffText.split(/\r?\n/)) {
    if (line.startsWith("@@ ")) {
      inHunk = true;
      continue;
    }
    if (!inHunk) continue;
    if (line.startsWith("diff --git ")) break;
    if (line.startsWith("+") && !line.startsWith("+++")) {
      newLines.push(line.slice(1));
    } else if (line.startsWith("-") && !line.startsWith("---")) {
      oldLines.push(line.slice(1));
    } else if (line.startsWith(" ")) {
      const content = line.slice(1);
      oldLines.push(content);
      newLines.push(content);
    }
  }

  const oldPointer = oldLines.length > 0 ? parseLfsPointer(oldLines.join("\n")) : null;
  const newPointer = newLines.length > 0 ? parseLfsPointer(newLines.join("\n")) : null;
  if (!oldPointer && !newPointer) return null;
  return { oldPointer, newPointer };
}

/** Formats byte counts for LFS pointer cards and cache summaries. */
export function formatLfsSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return "0 B";
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  const kb = bytes / 1024;
  if (kb < 1024) return `${kb.toFixed(1)} KB`;
  const mb = kb / 1024;
  if (mb < 1024) return `${mb.toFixed(1)} MB`;
  return `${(mb / 1024).toFixed(2)} GB`;
}

/** Shortens a 64-character SHA-256 OID for compact UI display. */
export function shortOid(oid: string): string {
  return oid.length > 12 ? `${oid.slice(0, 12)}…` : oid;
}

/** Summarizes tracked and missing LFS objects for the repository panel header. */
export function describeLfsSummary(status: LfsStatus): string {
  const total = status.objects.length;
  const missing = status.objects.filter((o) => !o.downloaded).length;
  if (total === 0) {
    return status.tracked_patterns.length > 0
      ? `${status.tracked_patterns.length} pattern${status.tracked_patterns.length === 1 ? "" : "s"}`
      : "Not configured";
  }
  if (missing === 0) {
    return `${total} tracked · all cached (${formatLfsSize(status.local_cache_bytes)})`;
  }
  return `${total} tracked · ${missing} missing`;
}

/** Reads local Git LFS status for `repoPath`. */
export function loadLfsStatus(repoPath: string): Promise<LfsStatus> {
  return invoke<LfsStatus>("cmd_lfs_status", { repoPath });
}

/** Runs a policy-gated Git LFS action, optionally streaming transfer progress under `progressId`. */
export function runLfsAction(
  repoPath: string,
  action: LfsAction,
  progressId?: string,
): Promise<Guarded<LfsActionResult>> {
  return invoke<Guarded<LfsActionResult>>("cmd_lfs_action", {
    repoPath,
    action,
    progressId: progressId ?? null,
  });
}

/** Loads an inline SHA-256-verified preview for a Git LFS pointer object. */
export function loadLfsPreview(
  repoPath: string,
  path: string,
  options?: { oid?: string; size?: number; fetchIfMissing?: boolean },
): Promise<LfsPreview> {
  return invoke<LfsPreview>("cmd_lfs_smudge_preview", {
    repoPath,
    path,
    oid: options?.oid ?? null,
    size: options?.size ?? null,
    fetchIfMissing: options?.fetchIfMissing ?? false,
  });
}
