import { invoke } from "../ipc/invoke";

export type AuditExportFormat = "json" | "csv" | "ndjson" | "ocsf" | "cef";

export interface AuditExportRequest {
  repo_path: string;
  since_ts?: string | null;
  limit?: number | null;
  format: AuditExportFormat;
}

export interface AuditExportFreshness {
  as_of: string | null;
  last_catch_up: string | null;
  stale: boolean;
  truncated: boolean;
  transcripts: number;
  transcripts_listed: number;
  transcripts_unlisted: number;
  skipped_lines: number;
  reflog_entries: number;
  failed_records: number;
  duplicates_refused: number;
  error: string | null;
}

export interface AuditExportReport {
  repo_path: string;
  event_count: number;
  truncated: boolean;
  freshness: AuditExportFreshness;
  sha256: string;
  content: string;
}

/**
 * Generates a redacted, hash-chained local audit export payload (JSON, CSV, NDJSON, OCSF, or CEF)
 * with a SHA-256 digest via the local-only `waylode-audit` backend.
 */
export async function generateAuditExport(req: AuditExportRequest): Promise<AuditExportReport> {
  return invoke<AuditExportReport>("cmd_audit_export_generate", { req });
}
