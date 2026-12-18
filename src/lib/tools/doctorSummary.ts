/**
 * Typed IPC client for Waylode Doctor diagnostics and two-phase,
 * natively confirmed remediation.
 *
 * Mirrors `src-tauri/src/doctor_summary.rs` field-for-field. Remediation
 * always previews the exact backend targets via `cmd_waylode_doctor_fix_plan`
 * and sends that exact plan back to `cmd_waylode_doctor_apply_plan`, where
 * Rust re-validates the live targets and requires native OS confirmation.
 */
import { invoke } from "../ipc/invoke";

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

export interface SandboxSupport {
  available: boolean;
  backend: string;
  executable: string | null;
  detail: string;
}

export interface WaylodeDoctorSummary {
  ok: boolean;
  binaries: BinaryCheck[];
  stale_processes: StaleProcessCheck[];
  mcp_duplicates: McpDuplicateCheck[];
  sandbox: SandboxSupport;
  warnings: string[];
  missing_binaries: string[];
  fixable_count: number;
}

export interface DoctorStaleProcessTarget {
  pid: number;
  binary_id: string;
  binary_path: string;
  command: string;
  started_epoch_secs: number;
  binary_mtime_epoch_secs: number;
}

export interface DoctorMcpConfigTarget {
  host: string;
  config_path: string;
  server_names: string[];
  detail: string;
}

export interface DoctorFixPlan {
  digest: string;
  stale_processes: DoctorStaleProcessTarget[];
  mcp_configs: DoctorMcpConfigTarget[];
}

export interface DoctorFixApplyResult {
  applied: string[];
  summary: WaylodeDoctorSummary;
}

/** Fetches the read-only Waylode Doctor environment health summary. */
export async function fetchWaylodeDoctorSummary(): Promise<WaylodeDoctorSummary> {
  return invoke<WaylodeDoctorSummary>("cmd_waylode_doctor_summary");
}

/** Fetches a fresh read-only remediation plan naming exact repair targets. */
export async function fetchWaylodeDoctorFixPlan(): Promise<DoctorFixPlan> {
  return invoke<DoctorFixPlan>("cmd_waylode_doctor_fix_plan");
}

/**
 * Submits the exact previewed plan to Rust, which re-validates live targets
 * and prompts the user in a native OS dialog before mutating any process or
 * MCP configuration file.
 */
export async function applyWaylodeDoctorFixPlan(
  plan: DoctorFixPlan,
): Promise<DoctorFixApplyResult> {
  return invoke<DoctorFixApplyResult>("cmd_waylode_doctor_apply_plan", { plan });
}
