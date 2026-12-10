import { invoke } from "../ipc/invoke";
import type { Freshness } from "./types";

export type AuditExportFormat = "json" | "csv" | "ndjson" | "ocsf";

export interface AuditExportRequest {
  repo_path: string;
  since_ts: string | null;
  limit: number | null;
  format: AuditExportFormat;
}

export interface AuditExportReport {
  repo_path: string;
  event_count: number;
  truncated: boolean;
  freshness: Freshness;
  sha256: string;
  content: string;
}

/**
 * Generates a redacted, hash-chained local audit export (JSON, CSV, NDJSON, or
 * OCSF v1.1.0) completely offline without any network or account requirement.
 */
export async function generateLocalAuditExport(
  req: AuditExportRequest,
): Promise<AuditExportReport> {
  return invoke<AuditExportReport>("cmd_audit_export_generate", { req });
}
