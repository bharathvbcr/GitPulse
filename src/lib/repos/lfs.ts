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
