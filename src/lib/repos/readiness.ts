/**
 * Unified readiness preflight client and types mirroring `src-tauri/src/readiness.rs`
 * and `src-tauri/src/doctor.rs`.
 */
import { invoke } from "../ipc/invoke";
import { parseGitPreflight, type GitPreflight } from "./gitPreflight";

export type ReadinessStatus = "ok" | "warning" | "error" | "unchecked";

export type SandboxBackend = "seatbelt" | "bubblewrap" | "unsupported";

export interface GitIdentityReadiness {
  status: ReadinessStatus;
  scope: string;
  name: string | null;
  email: string | null;
  message: string | null;
  remediation: string | null;
}

export interface CredentialReadiness {
  status: ReadinessStatus;
  installed: boolean;
  authenticated: boolean;
  detail: string;
  remediation: string | null;
}

export interface SshReadiness {
  status: ReadinessStatus;
  agent_available: boolean;
  agent_identities_count: number;
  key_files_present: string[];
  detail: string;
  remediation: string | null;
}

export interface ClaudeReadiness {
  status: ReadinessStatus;
  key_saved: boolean;
  account_name: string | null;
  account_error: string | null;
  detail: string;
  remediation: string | null;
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

export interface SandboxSupport {
  available: boolean;
  backend: SandboxBackend;
  executable: string | null;
  detail: string;
}

export interface SystemDoctorReport {
  ok: boolean;
  fix_requested: boolean;
  binaries: BinaryCheck[];
  stale_processes: StaleProcessCheck[];
  mcp_duplicates: McpDuplicateCheck[];
  sandbox: SandboxSupport;
  fixes_applied: string[];
  warnings: string[];
}

export interface ReadinessReport {
  git: GitPreflight;
  identity: GitIdentityReadiness;
  github_cli: CredentialReadiness;
  ssh: SshReadiness;
  claude: ClaudeReadiness;
  doctor: SystemDoctorReport;
}

/** Runs the unified read-only readiness check off the UI thread. */
export async function fetchReadiness(repoPath?: string | null): Promise<ReadinessReport> {
  const raw = await invoke<ReadinessReport>("cmd_readiness_check", {
    repoPath: repoPath ?? null,
  });
  return {
    ...raw,
    git: parseGitPreflight(raw.git),
  };
}

/**
 * Runs opt-in safe doctor remediation (`fix: true`).
 * The backend enforces `confirmed === true` before terminating stale MCP
 * processes or updating MCP config files.
 */
export async function remediateDoctor(confirmed: boolean): Promise<SystemDoctorReport> {
  return invoke<SystemDoctorReport>("cmd_doctor_remediate", { confirmed });
}

/** True when doctor found stale MCP processes or fixable duplicate MCP configs. */
export function hasRemediableDoctorIssues(doctor: SystemDoctorReport): boolean {
  const hasStale = doctor.stale_processes.some((proc) => !proc.killed);
  const hasFixableMcp = doctor.mcp_duplicates.some((entry) => entry.status === "missing_env");
  return hasStale || hasFixableMcp;
}

/** High-level readiness summary for onboarding checklists and SetupWizard. */
export function readinessSummary(report: ReadinessReport): {
  coreReady: boolean;
  gitReady: boolean;
  identityReady: boolean;
  warningCount: number;
  uncheckedCount: number;
} {
  const gitReady = report.git.status === "ok";
  const identityReady = report.identity.status === "ok";
  const statuses: ReadinessStatus[] = [
    report.git.status === "ok"
      ? report.git.clone_ready
        ? "ok"
        : "warning"
      : report.git.status === "unchecked"
        ? "unchecked"
        : "error",
    report.identity.status,
    report.github_cli.status,
    report.ssh.status,
    report.claude.status,
    report.doctor.ok ? "ok" : "warning",
  ];
  const warningCount = statuses.filter((s) => s === "warning" || s === "error").length;
  const uncheckedCount = statuses.filter((s) => s === "unchecked").length;
  return {
    coreReady: gitReady && identityReady,
    gitReady,
    identityReady,
    warningCount,
    uncheckedCount,
  };
}
