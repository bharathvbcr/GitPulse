/**
 * Desktop IPC client for shared `waylode doctor` diagnostics and confirmed fixes.
 *
 * Mirrors `src-tauri/src/doctor.rs` and `src-tauri/src/procguard/sandbox.rs`.
 */
import { invoke } from "../ipc/invoke";

export type SandboxBackend = "seatbelt" | "bubblewrap" | "unsupported";

export interface SandboxSupport {
  available: boolean;
  backend: SandboxBackend;
  executable: string | null;
  detail: string;
}

export interface BinaryCheck {
  id: string;
  installed: boolean;
  path: string | null;
  version: string | null;
  mtime_epoch_secs: number | null;
  reason: string | null;
}

export interface StaleProcessCheck {
  pid: number;
  binary_id: string;
  binary_path: string;
  command: string;
  started_epoch_secs: number;
  binary_mtime_epoch_secs: number;
  killed: boolean;
  fix_detail: string | null;
}

export interface McpDuplicateCheck {
  host: string;
  config_path: string;
  status: string;
  detail: string;
}

export interface DoctorReport {
  ok: boolean;
  fix_requested: boolean;
  binaries: BinaryCheck[];
  stale_processes: StaleProcessCheck[];
  mcp_duplicates: McpDuplicateCheck[];
  sandbox: SandboxSupport;
  fixes_applied: string[];
  warnings: string[];
}

/** Runs read-only environment diagnostics (companion binaries, stale MCP, duplicates, OS sandbox). */
export function getDoctorReport(): Promise<DoctorReport> {
  return invoke<DoctorReport>("cmd_doctor_report");
}

/**
 * Applies safe doctor remediations after explicit user confirmation.
 * Fails closed on the backend unless `confirmed === true`.
 */
export function runDoctorFix(confirmed: boolean): Promise<DoctorReport> {
  return invoke<DoctorReport>("cmd_doctor_fix", { confirmed });
}

/** Summarizes the concrete safe remediations that `runDoctorFix(true)` will perform. */
export function proposedDoctorFixes(report: DoctorReport | null): string[] {
  if (!report) return [];
  const actions: string[] = [];
  for (const proc of report.stale_processes) {
    if (!proc.killed) {
      actions.push(`Send SIGTERM to stale ${proc.binary_id} process (PID ${proc.pid})`);
    }
  }
  for (const dup of report.mcp_duplicates) {
    if (dup.status === "missing_env") {
      actions.push(`Set WAYLODE_MCP_NO_DEVMAP=1 in ${dup.host} (${dup.config_path})`);
    }
  }
  return actions;
}
