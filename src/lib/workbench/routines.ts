/**
 * Typed client for saved Waylode routine templates and on-demand execution,
 * backed by `dc-store` via `cmd_workbench_request`.
 */

import { hostRequest } from "./hostRequest";
import { WorkbenchError } from "./client";

export const ROUTINE_PROVIDERS = ["claude", "codex", "agy"] as const;
export type RoutineProvider = (typeof ROUTINE_PROVIDERS)[number];

export const ROUTINE_PROVIDER_LABELS: Record<RoutineProvider, string> = {
  claude: "Claude Code",
  codex: "Codex",
  agy: "Antigravity",
};

export interface RoutineRunRecord {
  id: string;
  routine_id: string;
  task_id: string;
  run_id: string;
  branch: string | null;
  status: string;
  exit_code: number | null;
  error: string | null;
  started_at: number;
  finished_at: number | null;
}

export interface RoutineTemplate {
  id: string;
  name: string;
  prompt: string;
  repository: string;
  provider: RoutineProvider;
  model: string | null;
  branch_target: string | null;
  revision: number;
  created_at: number;
  updated_at: number;
  last_run: RoutineRunRecord | null;
}

export interface RoutineDraft {
  id: string;
  name: string;
  prompt: string;
  repository: string;
  provider: RoutineProvider;
  model?: string | null;
  branch_target?: string | null;
  expected_revision?: number;
}

export interface RoutineExecutionResult {
  routine_id: string;
  routine_run_id: string;
  task_id: string;
  run_id: string;
  branch: string | null;
  worktree_path: string | null;
  state: string;
  exit_code: number | null;
  error: string | null;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function asProvider(value: unknown): RoutineProvider {
  if (value === "claude" || value === "codex" || value === "agy") return value;
  return "claude";
}

function decodeRunRecord(raw: unknown): RoutineRunRecord | null {
  if (!isRecord(raw) || typeof raw.id !== "string") return null;
  return {
    id: raw.id,
    routine_id: typeof raw.routine_id === "string" ? raw.routine_id : "",
    task_id: typeof raw.task_id === "string" ? raw.task_id : "",
    run_id: typeof raw.run_id === "string" ? raw.run_id : "",
    branch: typeof raw.branch === "string" ? raw.branch : null,
    status: typeof raw.status === "string" ? raw.status : "unknown",
    exit_code: typeof raw.exit_code === "number" ? raw.exit_code : null,
    error: typeof raw.error === "string" ? raw.error : null,
    started_at: typeof raw.started_at === "number" ? raw.started_at : 0,
    finished_at: typeof raw.finished_at === "number" ? raw.finished_at : null,
  };
}

function decodeRoutine(raw: unknown): RoutineTemplate {
  if (!isRecord(raw) || typeof raw.id !== "string") {
    throw new WorkbenchError("protocol_error", "Invalid routine payload.");
  }
  return {
    id: raw.id,
    name: typeof raw.name === "string" ? raw.name : raw.id,
    prompt: typeof raw.prompt === "string" ? raw.prompt : "",
    repository: typeof raw.repository === "string" ? raw.repository : "",
    provider: asProvider(raw.provider),
    model: typeof raw.model === "string" && raw.model.length > 0 ? raw.model : null,
    branch_target:
      typeof raw.branch_target === "string" && raw.branch_target.length > 0
        ? raw.branch_target
        : null,
    revision: typeof raw.revision === "number" ? raw.revision : 1,
    created_at: typeof raw.created_at === "number" ? raw.created_at : 0,
    updated_at: typeof raw.updated_at === "number" ? raw.updated_at : 0,
    last_run: decodeRunRecord(raw.last_run),
  };
}

export async function listRoutines(repository?: string): Promise<RoutineTemplate[]> {
  const input: Record<string, unknown> = {};
  if (repository) input.repository = repository;
  const response = await hostRequest("routines.list", input);
  const items = Array.isArray(response.items) ? response.items : [];
  return items.map(decodeRoutine);
}

export async function saveRoutine(draft: RoutineDraft): Promise<RoutineTemplate> {
  const input: Record<string, unknown> = {
    id: draft.id,
    name: draft.name,
    prompt: draft.prompt,
    repository: draft.repository,
    provider: draft.provider,
  };
  if (draft.model && draft.model.trim()) input.model = draft.model.trim();
  if (draft.branch_target && draft.branch_target.trim()) {
    input.branch_target = draft.branch_target.trim();
  }
  if (typeof draft.expected_revision === "number") {
    input.expected_revision = draft.expected_revision;
  }
  const response = await hostRequest("routines.put", input);
  return decodeRoutine(response.item);
}

export async function deleteRoutine(id: string): Promise<void> {
  await hostRequest("routines.delete", { id });
}

export async function runRoutineOnce(id: string): Promise<RoutineExecutionResult> {
  const response = await hostRequest("routines.run", { id, wait: false });
  const raw = response.result;
  if (!isRecord(raw) || typeof raw.run_id !== "string") {
    throw new WorkbenchError("protocol_error", "Invalid routine execution response.");
  }
  return {
    routine_id: typeof raw.routine_id === "string" ? raw.routine_id : id,
    routine_run_id: typeof raw.routine_run_id === "string" ? raw.routine_run_id : "",
    task_id: typeof raw.task_id === "string" ? raw.task_id : "",
    run_id: raw.run_id,
    branch: typeof raw.branch === "string" ? raw.branch : null,
    worktree_path: typeof raw.worktree_path === "string" ? raw.worktree_path : null,
    state: typeof raw.state === "string" ? raw.state : "running",
    exit_code: typeof raw.exit_code === "number" ? raw.exit_code : null,
    error: typeof raw.error === "string" ? raw.error : null,
  };
}
