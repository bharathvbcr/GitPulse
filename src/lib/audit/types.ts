/**
 * Wire types for `cmd_audit_timeline` (`src-tauri/src/engine/audit.rs`).
 *
 * Kept in sync with Rust by `scripts/check-coverage-types.mjs`.
 */

export type AuditSourceKind = "task_edit" | "board_event" | "landing" | "green_ref";

export interface BranchWatermark {
  ref_name: string;
  branch: string;
  verified_oid: string;
  tip_oid: string | null;
  ahead_count: number | null;
  at_tip: boolean;
  updated_at_ms: number;
}

export interface AuditFieldDiff {
  field: string;
  before: string | null;
  after: string | null;
}

export interface AuditSourceNotice {
  source: string;
  message: string;
}

export interface AuditEntry {
  id: string;
  source: string;
  timestamp_ms: number;
  title: string;
  summary: string;
  actor: string | null;
  branch: string | null;
  task_id: string | null;
  revision: number | null;
  event_kind: string | null;
  payload_summary: string | null;
  source_oid: string | null;
  landed_oid: string | null;
  status: string | null;
  reverted_by: string | null;
  is_reverted: boolean;
  field_diffs: AuditFieldDiff[];
}

export interface AuditTimelinePage {
  entries: AuditEntry[];
  watermarks: BranchWatermark[];
  notices: AuditSourceNotice[];
  has_more: boolean;
  next_cursor: string | null;
  total_loaded: number;
}

export interface AuditTimelineQuery {
  repoPath: string;
  sources?: AuditSourceKind[];
  branch?: string | null;
  taskId?: string | null;
  query?: string | null;
  revertedOnly?: boolean;
  cursor?: string | null;
  limit?: number;
}
