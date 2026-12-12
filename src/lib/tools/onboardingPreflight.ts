/**
 * Typed IPC clients and parsers for onboarding preflight checks:
 * - `cmd_gh_auth_status`: read-only GitHub CLI presence & auth readiness (no secrets).
 * - `cmd_waylode_doctor_summary`: parsed `waylode doctor --json` health summary.
 */
import { invoke } from "../ipc/invoke";

/** Mirrors the Rust `GhAuthStatus` payload (non-secret readiness only). */
export interface GhAuthStatus {
  cli_present: boolean;
  authenticated: boolean;
  host: string;
  detail: string | null;
}

/** Mirrors the Rust `WaylodeDoctorSummary` payload. */
export interface WaylodeDoctorSummary {
  available: boolean;
  ok: boolean;
  binaries_installed: number;
  binaries_total: number;
  missing_binaries: string[];
  stale_process_count: number;
  mcp_issue_count: number;
  warnings: string[];
  remediation_command: string | null;
}

function asStringArray(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  return value.filter((item): item is string => typeof item === "string" && item.trim().length > 0);
}

function asNonNegativeInt(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) && value >= 0 ? Math.trunc(value) : 0;
}

/** Narrows `cmd_gh_auth_status` IPC output; throws on malformed payloads. */
export function parseGhAuthStatus(raw: unknown): GhAuthStatus {
  if (!raw || typeof raw !== "object") {
    throw new Error("Invalid GitHub CLI auth status");
  }
  const record = raw as Record<string, unknown>;
  if (typeof record.cli_present !== "boolean" || typeof record.authenticated !== "boolean") {
    throw new Error("Invalid GitHub CLI auth status");
  }
  const host = typeof record.host === "string" && record.host.trim() ? record.host.trim() : "github.com";
  const detail = typeof record.detail === "string" && record.detail.trim() ? record.detail.trim() : null;
  return {
    cli_present: record.cli_present,
    authenticated: record.authenticated,
    host,
    detail,
  };
}

/** Narrows `cmd_waylode_doctor_summary` IPC output; throws on malformed payloads. */
export function parseWaylodeDoctorSummary(raw: unknown): WaylodeDoctorSummary {
  if (!raw || typeof raw !== "object") {
    throw new Error("Invalid waylode doctor summary");
  }
  const record = raw as Record<string, unknown>;
  if (typeof record.available !== "boolean" || typeof record.ok !== "boolean") {
    throw new Error("Invalid waylode doctor summary");
  }
  const remediation =
    typeof record.remediation_command === "string" && record.remediation_command.trim()
      ? record.remediation_command.trim()
      : null;
  return {
    available: record.available,
    ok: record.ok,
    binaries_installed: asNonNegativeInt(record.binaries_installed),
    binaries_total: asNonNegativeInt(record.binaries_total),
    missing_binaries: asStringArray(record.missing_binaries),
    stale_process_count: asNonNegativeInt(record.stale_process_count),
    mcp_issue_count: asNonNegativeInt(record.mcp_issue_count),
    warnings: asStringArray(record.warnings),
    remediation_command: remediation,
  };
}

/** Probes `gh --version` and `gh auth status` via read-only IPC. */
export async function fetchGhAuthStatus(repoPath?: string | null): Promise<GhAuthStatus> {
  const raw = await invoke<unknown>("cmd_gh_auth_status", { repoPath: repoPath ?? null });
  return parseGhAuthStatus(raw);
}

/** Runs `waylode doctor --json` via read-only IPC and returns a parsed summary. */
export async function fetchWaylodeDoctorSummary(): Promise<WaylodeDoctorSummary> {
  const raw = await invoke<unknown>("cmd_waylode_doctor_summary");
  return parseWaylodeDoctorSummary(raw);
}
