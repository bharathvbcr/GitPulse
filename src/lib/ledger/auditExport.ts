import { invoke } from "../ipc/invoke";
import type { Freshness } from "./types";

/** Mirrors `AuditExportFormat` in src-tauri/src/ledger/audit_export.rs. */
export type AuditExportFormat = "json" | "csv" | "ndjson" | "ocsf" | "cef";

/** The two formats the settings card offers as a file to save. */
export type AuditExportFileFormat = Extract<AuditExportFormat, "json" | "csv">;

/** Mirrors `SiemSinkKind` in src-tauri/src/remote/config.rs. */
export type SiemSinkKind = "webhook" | "syslog_tls" | "s3";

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
