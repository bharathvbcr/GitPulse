import { invoke } from "../ipc/invoke";

export type TaskSourceKind =
  | "local"
  | "github"
  | "jira"
  | "linear"
  | "trello"
  | "email"
  | "shared";

export interface SourceCursor {
  source_kind: string;
  account_id: string;
  cursor: string;
  updated_at: number;
}

export interface TaskFilter {
  state: string | null;
  labels: string[];
  assignee: string | null;
  limit: number | null;
  since_cursor: SourceCursor | null;
}

export type Value = Record<string, unknown>;

export interface NormalizedExternalTask {
  external_id: string;
  source_kind: TaskSourceKind;
  dedup_key: string;
  title_clean: string;
  snippet_clean: string;
  state: string;
  labels: string[];
  assignee?: string;
  external_url?: string;
  updated_at: string;
  provenance: Value;
}

export interface SourceSyncReport {
  source_kind: TaskSourceKind;
  account_id: string;
  fetched: number;
  imported: number;
  skipped_existing: number;
  next_cursor?: SourceCursor;
  tasks: NormalizedExternalTask[];
}

export interface ExternalSourceStatus {
  kind: TaskSourceKind;
  label: string;
  state: string;
  reason: string;
  enabled: boolean;
  configured: boolean;
  account_id: string | null;
  base_url: string | null;
  project_or_board: string | null;
  email: string | null;
}

export interface ConfigureExternalSourceInput {
  kind: TaskSourceKind;
  enabled: boolean;
  consent: boolean;
  account_id: string | null;
  base_url: string | null;
  project_or_board: string | null;
  email: string | null;
  token: string | null;
}

/** Lists status for all local / BYOK external task sources (GitHub, Jira, Linear, Trello). */
export function getTaskSourcesStatus(): Promise<ExternalSourceStatus[]> {
  return invoke<ExternalSourceStatus[]>("cmd_task_sources_status");
}

/** Validates and persists local BYOK configuration (and optional Keychain token) for a source. */
export function configureTaskSource(
  input: ConfigureExternalSourceInput,
): Promise<ExternalSourceStatus> {
  return invoke<ExternalSourceStatus>("cmd_task_sources_configure", { input });
}

/** Fetches and sanitizes tasks from a local / BYOK external task source. */
export function syncTaskSource(
  sourceKind: TaskSourceKind,
  repoPath: string,
  filter?: Partial<TaskFilter> | null,
): Promise<SourceSyncReport> {
  const normalizedFilter: TaskFilter | null = filter
    ? {
        state: filter.state ?? null,
        labels: filter.labels ?? [],
        assignee: filter.assignee ?? null,
        limit: filter.limit ?? null,
        since_cursor: filter.since_cursor ?? null,
      }
    : null;
  return invoke<SourceSyncReport>("cmd_task_sources_sync", {
    sourceKind,
    repoPath,
    filter: normalizedFilter,
  });
}
