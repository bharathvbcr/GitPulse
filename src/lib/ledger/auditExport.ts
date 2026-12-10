import { invoke } from "../ipc/invoke";
import type { Freshness } from "../ledger/types";

export type AuditExportFormat = "json" | "csv";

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

export async function generateAuditExport(req: AuditExportRequest): Promise<AuditExportReport> {
  return invoke<AuditExportReport>("cmd_audit_export_generate", { req });
}
