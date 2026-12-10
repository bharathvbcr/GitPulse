import { invoke } from "../ipc/invoke";

/**
 * Mirrors Rust `crate::task_source::TaskSourceKind`.
 * Kept in lockstep by `scripts/enum-variant-contract.test.ts`.
 */
export type TaskSourceKind =
  | "local"
  | "github"
  | "jira"
  | "linear"
  | "trello"
  | "email"
  | "shared";

export type ExternalTrackerKind = "github" | "jira" | "linear" | "trello";

export type SourceAvailabilityKind = "ready" | "needs_setup" | "disabled";

export interface SourceCursor {
  source_kind: string;
  account_id: string;
  cursor: string;
  updated_at: number;
}

export interface TaskSourceStatus {
  kind: TaskSourceKind;
  label: string;
  availability: SourceAvailabilityKind;
  reason?: string | null;
  enabled: boolean;
  configured: boolean;
  consent_at?: number | null;
  has_token: boolean;
  account_id: string;
  base_url?: string | null;
  project_key?: string | null;
  email?: string | null;
  team_key?: string | null;
  board_id?: string | null;
  list_filter?: string | null;
  last_sync_at?: number | null;
  last_cursor?: string | null;
  pending_outbox_count: number;
}

export interface TaskSourceListResponse {
  sources: TaskSourceStatus[];
  total_pending_outbox: number;
}

export interface SaveTaskSourceConfigInput {
  kind: TaskSourceKind;
  enabled: boolean;
  consent_accepted: boolean;
  account_id?: string | null;
  base_url?: string | null;
  project_key?: string | null;
  email?: string | null;
  team_key?: string | null;
  board_id?: string | null;
  list_filter?: string | null;
  token?: string | null;
  clear_token?: boolean;
}

export interface SyncTaskSourceInput {
  kind: TaskSourceKind;
  repo_path: string;
  repository_id: string;
  limit?: number;
  full_resync?: boolean;
}

export interface SyncTaskSourceResponse {
  source_kind: TaskSourceKind;
  account_id: string;
  fetched: number;
  created: number;
  updated: number;
  failed: number;
  next_cursor?: SourceCursor | null;
  synced_at: number;
}

export interface EnqueueStatusSyncInput {
  task_id: string;
  source_kind: TaskSourceKind;
  external_id: string;
  repo_slug?: string | null;
  repo_path?: string | null;
  target_state: string;
  confirmed: boolean;
}

export interface EnqueueStatusSyncResponse {
  outbox_id: string;
  state: string;
  source_kind: TaskSourceKind;
  external_id: string;
}

export function listTaskSources(): Promise<TaskSourceListResponse> {
  return invoke<TaskSourceListResponse>("cmd_task_source_list");
}

export function saveTaskSourceConfig(
  input: SaveTaskSourceConfigInput,
): Promise<TaskSourceListResponse> {
  return invoke<TaskSourceListResponse>("cmd_task_source_save_config", { input });
}

export function syncTaskSource(
  input: SyncTaskSourceInput,
): Promise<SyncTaskSourceResponse> {
  return invoke<SyncTaskSourceResponse>("cmd_task_source_sync", { input });
}

export function enqueueTaskStatusSync(
  input: EnqueueStatusSyncInput,
): Promise<EnqueueStatusSyncResponse> {
  return invoke<EnqueueStatusSyncResponse>("cmd_task_source_enqueue_status_sync", { input });
}
