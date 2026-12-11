/**
 * Typed workbench client for headless routine definitions, OS background
 * daemon service lifecycle (`launchd` / `systemd --user`), and synced run logs.
 *
 * Mirrors the Rust structs in `src-tauri/src/daemon/protocol.rs` field-for-field.
 */

import { hostRequest } from "./hostRequest";

export type RoutineScheduleKind = "cron" | "github_pr";
export type RoutineProvider = "claude" | "codex" | "grok" | "agy";
export type RoutineRunStatus = "running" | "succeeded" | "failed" | "skipped" | "auth_required";

export interface GitHubTriggerFilter {
  label?: string | null;
  author?: string | null;
  base_branch?: string | null;
}

export interface RoutineRecord {
  id: string;
  name: string;
  repo_path: string;
  schedule_kind: RoutineScheduleKind;
  cron_expr: string;
  github_filter?: GitHubTriggerFilter | null;
  prompt: string;
  provider: RoutineProvider;
  worktree: boolean;
  enabled: boolean;
  next_run_at?: number | null;
  last_run_at?: number | null;
  last_status?: string | null;
  last_error?: string | null;
  created_at: number;
  updated_at: number;
  revision: number;
}

export interface RoutineRunRecord {
  id: string;
  routine_id: string;
  routine_name: string;
  repo_path: string;
  trigger_source: string;
  status: RoutineRunStatus | string;
  workbench_task_id?: string | null;
  workbench_run_id?: string | null;
  summary?: string | null;
  error_message?: string | null;
  started_at: number;
  finished_at?: number | null;
}

export interface RoutineServiceStatus {
  platform: string;
  manager: string;
  installed: boolean;
  running: boolean;
  pid?: number | null;
  version?: string | null;
  unit_path?: string | null;
  lock_held: boolean;
  note?: string | null;
}

export interface RoutinesListResult {
  repo_path: string;
  routines: RoutineRecord[];
  runs: RoutineRunRecord[];
}

export interface RoutinesStatusResult {
  repo_path: string;
  service: RoutineServiceStatus;
  routine_count: number;
  enabled_count: number;
  active_runs: number;
  next_wake_at?: number | null;
  recent_runs: RoutineRunRecord[];
}

export interface RoutinesPutInput {
  id: string;
  name: string;
  repo_path: string;
  schedule_kind: RoutineScheduleKind;
  cron_expr: string;
  github_filter?: GitHubTriggerFilter | null;
  prompt: string;
  provider: RoutineProvider;
  worktree: boolean;
  enabled: boolean;
}

export const SCHEDULE_PRESETS = [
  { value: "@hourly", label: "Hourly (top of the hour)" },
  { value: "@daily", label: "Daily (2:00 AM UTC)" },
  { value: "@weekdays", label: "Weekdays (Mon–Fri 9:00 AM UTC)" },
  { value: "@weekly", label: "Weekly (Monday 9:00 AM UTC)" },
  { value: "custom", label: "Custom cron expression" },
] as const;

export function describeSchedule(routine: Pick<RoutineRecord, "schedule_kind" | "cron_expr">): string {
  if (routine.schedule_kind === "github_pr") {
    return "GitHub pull request trigger";
  }
  switch (routine.cron_expr.trim()) {
    case "@hourly":
      return "Hourly (@hourly)";
    case "@daily":
      return "Daily at 2:00 AM UTC (@daily)";
    case "@weekdays":
      return "Weekdays at 9:00 AM UTC (@weekdays)";
    case "@weekly":
      return "Weekly on Mondays (@weekly)";
    default:
      return `Cron: ${routine.cron_expr}`;
  }
}

export function formatUnixTimestamp(secs?: number | null): string {
  if (typeof secs !== "number" || !Number.isFinite(secs) || secs <= 0) {
    return "Not scheduled";
  }
  return new Date(secs * 1000).toLocaleString(undefined, {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

export async function listRoutines(
  repoPath?: string,
  includeRuns = true,
  runLimit = 25,
): Promise<RoutinesListResult> {
  const payload: Record<string, unknown> = { include_runs: includeRuns, run_limit: runLimit };
  if (repoPath) payload.repo_path = repoPath;
  const raw = await hostRequest("routines.list", payload);
  return {
    repo_path: typeof raw.repo_path === "string" ? raw.repo_path : "",
    routines: Array.isArray(raw.routines) ? (raw.routines as RoutineRecord[]) : [],
    runs: Array.isArray(raw.runs) ? (raw.runs as RoutineRunRecord[]) : [],
  };
}

export async function putRoutine(input: RoutinesPutInput): Promise<RoutineRecord> {
  const raw = await hostRequest("routines.put", { ...input });
  return raw as unknown as RoutineRecord;
}

export async function deleteRoutine(id: string, repoPath?: string): Promise<boolean> {
  const payload: Record<string, unknown> = { id };
  if (repoPath) payload.repo_path = repoPath;
  const raw = await hostRequest("routines.delete", payload);
  return raw.deleted === true;
}

export async function runRoutineNow(id: string, repoPath?: string): Promise<RoutineRunRecord> {
  const payload: Record<string, unknown> = { id };
  if (repoPath) payload.repo_path = repoPath;
  const raw = await hostRequest("routines.run_now", payload);
  return raw as unknown as RoutineRunRecord;
}

export async function getRoutinesStatus(repoPath?: string, runLimit = 25): Promise<RoutinesStatusResult> {
  const payload: Record<string, unknown> = { run_limit: runLimit };
  if (repoPath) payload.repo_path = repoPath;
  const raw = await hostRequest("routines.status", payload);
  return raw as unknown as RoutinesStatusResult;
}

export async function installRoutineService(): Promise<RoutineServiceStatus> {
  const raw = await hostRequest("routines.service.install", {});
  return raw.service as RoutineServiceStatus;
}

export async function startRoutineService(): Promise<RoutineServiceStatus> {
  const raw = await hostRequest("routines.service.start", {});
  return raw.service as RoutineServiceStatus;
}

export async function stopRoutineService(): Promise<RoutineServiceStatus> {
  const raw = await hostRequest("routines.service.stop", {});
  return raw.service as RoutineServiceStatus;
}
