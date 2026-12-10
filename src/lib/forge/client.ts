import { invoke } from "../ipc/invoke";
import type { GitHubContext } from "../github/types";
import {
  getTask,
  taskWrite,
  type Task,
  type TaskCard,
  type TaskDraft,
  type TaskStatus,
} from "../workbench/client";

/** Mirrors Rust `ForgeKind` (`#[serde(rename_all = "snake_case")]`). */
export type ForgeKind = "git_hub" | "git_lab" | "bitbucket";

export interface ForgeRepoRef {
  kind: ForgeKind;
  host: string;
  owner: string;
  name: string;
  full_path: string;
}

export interface ForgeNoteReceipt {
  id: string;
  url: string | null;
  body: string;
}

export type TrackerKind = "linear" | "jira";

/** Mirrors Rust `TaskSourceKind` (`#[serde(rename_all = "snake_case")]`). */
export type TaskSourceKind =
  | "local"
  | "github"
  | "jira"
  | "linear"
  | "trello"
  | "email"
  | "shared";

/** Mirrors Rust `TaskSourceAvailability` (`#[serde(rename_all = "snake_case")]`). */
export type TaskSourceAvailability = "ready" | "needs_setup" | "disabled";

/** The four interactive inbound issue-tracker providers supported in the UI. */
export type InboundTrackerProvider = "github" | "jira" | "linear" | "trello";

export interface SourceCursor {
  source_kind: string;
  account_id: string;
  cursor: string;
  updated_at: number;
}

export interface TaskFilter {
  state?: string | null;
  labels?: string[];
  assignee?: string | null;
  limit?: number | null;
  since_cursor?: SourceCursor | null;
}

export interface NormalizedExternalTask {
  external_id: string;
  source_kind: TaskSourceKind;
  dedup_key: string;
  title_clean: string;
  snippet_clean: string;
  state: string;
  labels: string[];
  assignee?: string | null;
  external_url?: string | null;
  updated_at: string;
  provenance: Record<string, unknown>;
}

export interface SourceSyncReport {
  source_kind: TaskSourceKind;
  account_id: string;
  fetched: number;
  imported: number;
  skipped_existing: number;
  next_cursor?: SourceCursor | null;
  tasks: NormalizedExternalTask[];
}

export interface TaskSourceStatus {
  source_kind: TaskSourceKind;
  availability: TaskSourceAvailability;
  reason?: string | null;
  has_credentials: boolean;
  cursor?: SourceCursor | null;
}

export interface GitHubSourceConfig {
  state?: string | null;
  labels: string[];
  assignee?: string | null;
  enabled: boolean;
  configured: boolean;
  consent_at?: number | null;
}

export interface JiraSourceConfig {
  base_url: string;
  project_key: string;
  email?: string | null;
  account_id: string;
  enabled: boolean;
  configured: boolean;
  consent_at?: number | null;
}

export interface LinearSourceConfig {
  team_key?: string | null;
  account_id: string;
  enabled: boolean;
  configured: boolean;
  consent_at?: number | null;
}

export interface TrelloSourceConfig {
  api_base_url?: string | null;
  board_id: string;
  list_filter?: string | null;
  account_id: string;
  enabled: boolean;
  configured: boolean;
  consent_at?: number | null;
}

export interface ExternalSourcesConfigFile {
  github?: GitHubSourceConfig | null;
  jira?: JiraSourceConfig | null;
  linear?: LinearSourceConfig | null;
  trello?: TrelloSourceConfig | null;
  cursors?: Record<string, SourceCursor>;
}

export interface SyncedTaskPreview {
  task: NormalizedExternalTask;
  targetId: string;
  action: "new" | "update";
  existingRevision: number;
}

export interface WorkbenchOutboxSeed {
  op: string;
  state: string;
  idempotency_key: string;
  payload_digest: string;
  confirmed: boolean;
  canonical_payload: Record<string, unknown>;
}

export interface WorkbenchImportedTask {
  id: string;
  title: string;
  description: string;
  status: string;
  priority: string;
  labels: string[];
  source_tracker: TrackerKind;
  external_key: string;
  external_id: string;
  external_url: string;
  updated_at: string;
  outbox_seed: WorkbenchOutboxSeed;
}

export function forgeKindLabel(kind: ForgeKind): string {
  switch (kind) {
    case "git_lab":
      return "GitLab";
    case "bitbucket":
      return "Bitbucket";
    case "git_hub":
    default:
      return "GitHub";
  }
}

export function forgePrNoun(kind: ForgeKind): string {
  return kind === "git_lab" ? "Merge Request" : "Pull Request";
}

export function discoverForgeRemote(repoPath: string): Promise<ForgeRepoRef | null> {
  return invoke<ForgeRepoRef | null>("cmd_forge_discover", { repoPath });
}

export function loadForgeContext(repo: ForgeRepoRef): Promise<GitHubContext> {
  return invoke<GitHubContext>("cmd_forge_load_context", { repo });
}

export function postForgeNote(
  repo: ForgeRepoRef,
  prNumber: number,
  body: string,
): Promise<ForgeNoteReceipt> {
  return invoke<ForgeNoteReceipt>("cmd_forge_post_note", {
    repo,
    prNumber,
    body,
  });
}

/** @deprecated Use `syncTaskSource({ sourceKind: "linear", ... })` instead. */
export function importLinearIssues(
  teamKey: string | null | undefined,
  limit = 20,
): Promise<WorkbenchImportedTask[]> {
  return invoke<WorkbenchImportedTask[]>("cmd_tracker_import_linear", {
    teamKey: teamKey?.trim() ? teamKey.trim() : null,
    limit,
  });
}

/** @deprecated Use `syncTaskSource({ sourceKind: "jira", ... })` instead. */
export function importJiraIssues(params: {
  siteBaseUrl: string;
  jql: string;
  email?: string | null;
  limit?: number;
}): Promise<WorkbenchImportedTask[]> {
  return invoke<WorkbenchImportedTask[]>("cmd_tracker_import_jira", {
    siteBaseUrl: params.siteBaseUrl.trim(),
    jql: params.jql.trim(),
    email: params.email?.trim() ? params.email.trim() : null,
    limit: params.limit ?? 20,
  });
}

/** Loads persisted non-secret external tracker settings and cursors from `external-sources.json`. */
export function loadTaskSourceConfig(): Promise<ExternalSourcesConfigFile> {
  return invoke<ExternalSourcesConfigFile>("cmd_task_source_config_load");
}

/** Validates and persists non-secret external tracker settings to `external-sources.json`. */
export function saveTaskSourceConfig(
  config: ExternalSourcesConfigFile,
): Promise<ExternalSourcesConfigFile> {
  return invoke<ExternalSourcesConfigFile>("cmd_task_source_config_save", { config });
}

/** Saves an API token for Jira, Linear, or Trello to the OS Keychain (never to `external-sources.json`). */
export function saveTaskSourceToken(
  sourceKind: TaskSourceKind,
  account: string,
  token: string,
): Promise<void> {
  return invoke<void>("cmd_task_source_save_token", {
    sourceKind,
    account: account.trim(),
    token,
  });
}

/** Checks provider availability, credential presence, and stored sync cursors for all four providers. */
export function getTaskSourceStatus(): Promise<TaskSourceStatus[]> {
  return invoke<TaskSourceStatus[]>("cmd_task_source_status");
}

/** Runs an inbound sync for GitHub, Jira, Linear, or Trello using persisted config and cursor. */
export function syncTaskSource(params: {
  sourceKind: TaskSourceKind;
  repoPath?: string | null;
  filter?: TaskFilter | null;
  incremental?: boolean;
}): Promise<SourceSyncReport> {
  return invoke<SourceSyncReport>("cmd_task_source_sync", {
    sourceKind: params.sourceKind,
    repoPath: params.repoPath?.trim() ? params.repoPath.trim() : null,
    filter: params.filter ?? null,
    incremental: params.incremental ?? true,
  });
}

export function mapImportedStatusToWorkbench(raw: string): TaskStatus {
  const lower = raw.trim().toLowerCase();
  if (
    lower === "done" ||
    lower === "closed" ||
    lower === "completed" ||
    lower === "resolved" ||
    lower === "canceled" ||
    lower === "cancelled"
  ) {
    return "done";
  }
  if (
    lower === "in_progress" ||
    lower === "in progress" ||
    lower === "started" ||
    lower === "in review" ||
    lower === "active"
  ) {
    return "in_progress";
  }
  return "ready";
}

export function mapImportedPriorityToWorkbench(raw: string): 0 | 1 | 2 | 3 {
  const lower = raw.trim().toLowerCase();
  if (lower === "urgent") return 0;
  if (lower === "high") return 1;
  if (lower === "low") return 3;
  return 2;
}

/** Produces a deterministic workbench task ID (`ext-<provider>-<slug>`) bounded to 128 chars. */
export function deterministicExternalTaskId(sourceKind: TaskSourceKind, externalId: string): string {
  const slug = externalId
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9_-]+/g, "-")
    .replace(/^-+|-+$/g, "");
  return `ext-${sourceKind}-${slug || "item"}`.slice(0, 128);
}

/** Compact deterministic label carrying a task's `dedup_key` prefix for idempotent matching. */
export function dedupLabelForKey(dedupKey: string): string {
  return `dedup:${dedupKey.trim().slice(0, 16)}`;
}

function isTaskNotFoundError(err: unknown): boolean {
  if (typeof err === "object" && err !== null && "code" in err) {
    return (err as { code?: unknown }).code === "not_found";
  }
  const msg = err instanceof Error ? err.message : String(err);
  return msg.toLowerCase().includes("not_found") || msg.toLowerCase().includes("not found");
}

/**
 * Resolves the target workbench task ID and current revision for an external item
 * by checking `existingTasks` (by deterministic ID or `dedup_key` label) and falling
 * back to `getTaskFn(deterministicId)`. Returns `{ id, revision: 0 }` when new.
 */
export async function resolveExistingTaskTarget(params: {
  deterministicId: string;
  dedupKey?: string;
  existingTasks?: readonly Pick<TaskCard, "id" | "revision" | "labels">[];
  getTaskFn?: (id: string) => Promise<Task | null>;
}): Promise<{ id: string; revision: number; exists: boolean }> {
  const dedupLabel = params.dedupKey ? dedupLabelForKey(params.dedupKey) : null;
  if (params.existingTasks) {
    const byId = params.existingTasks.find((t) => t.id === params.deterministicId);
    if (byId) {
      return { id: byId.id, revision: byId.revision, exists: true };
    }
    if (dedupLabel) {
      const byDedup = params.existingTasks.find((t) => t.labels.includes(dedupLabel));
      if (byDedup) {
        return { id: byDedup.id, revision: byDedup.revision, exists: true };
      }
    }
  }
  if (params.getTaskFn) {
    try {
      const existing = await params.getTaskFn(params.deterministicId);
      if (existing) {
        return { id: existing.id, revision: existing.revision, exists: true };
      }
    } catch (err) {
      if (!isTaskNotFoundError(err)) {
        throw err;
      }
    }
  }
  return { id: params.deterministicId, revision: 0, exists: false };
}

/** Classifies each synced external task as `new` or `update` against existing workbench tasks. */
export async function buildSyncTaskPreviews(
  tasks: readonly NormalizedExternalTask[],
  existingTasks?: readonly Pick<TaskCard, "id" | "revision" | "labels">[],
  getTaskFn?: (id: string) => Promise<Task | null>,
): Promise<SyncedTaskPreview[]> {
  const previews: SyncedTaskPreview[] = [];
  for (const task of tasks) {
    const deterministicId = deterministicExternalTaskId(task.source_kind, task.external_id);
    const resolved = await resolveExistingTaskTarget({
      deterministicId,
      dedupKey: task.dedup_key,
      existingTasks,
      getTaskFn,
    });
    previews.push({
      task,
      targetId: resolved.id,
      action: resolved.exists ? "update" : "new",
      existingRevision: resolved.revision,
    });
  }
  return previews;
}

export function buildWorkbenchTaskFromNormalized(
  imported: NormalizedExternalTask,
  repositoryId: string,
  requestId: string,
  options?: { targetId?: string; expectedRevision?: number },
): Record<string, unknown> {
  const targetId =
    options?.targetId ?? deterministicExternalTaskId(imported.source_kind, imported.external_id);
  const expectedRevision = options?.expectedRevision ?? 0;
  const urlLine = imported.external_url ? `\n\nSource: ${imported.external_url}` : "";
  const trackerLabel = `tracker:${imported.source_kind}`;
  const dedupLabel = dedupLabelForKey(imported.dedup_key);
  const labels = Array.from(new Set([...imported.labels, trackerLabel, dedupLabel]));
  const titlePrefix = imported.title_clean.startsWith(`[${imported.external_id}]`)
    ? imported.title_clean
    : `[${imported.external_id}] ${imported.title_clean}`;
  const draft: TaskDraft = {
    title: titlePrefix,
    description: `${imported.snippet_clean}${urlLine}`.trim(),
    kind: "task",
    status: mapImportedStatusToWorkbench(imported.state),
    priority: 2,
    severity: null,
    owner: imported.assignee ?? null,
    due_at: null,
    labels,
    repository_ids: [repositoryId],
    primary_repository_id: repositoryId,
    home_workspace_id: null,
    position: 0,
    archived: false,
    acceptance_criteria: [],
    checklist: [],
    links: [],
  };
  return {
    ...taskWrite(targetId, expectedRevision, draft),
    request_id: requestId,
  };
}

export function buildWorkbenchTaskFromImport(
  imported: WorkbenchImportedTask,
  repositoryId: string,
  requestId: string,
  expectedRevision = 0,
): Record<string, unknown> {
  const urlLine = imported.external_url ? `\n\nSource: ${imported.external_url}` : "";
  const draft: TaskDraft = {
    title: imported.title,
    description: `${imported.description}${urlLine}`.trim(),
    kind: "task",
    status: mapImportedStatusToWorkbench(imported.status),
    priority: mapImportedPriorityToWorkbench(imported.priority),
    severity: null,
    owner: null,
    due_at: null,
    labels: [...imported.labels],
    repository_ids: [repositoryId],
    primary_repository_id: repositoryId,
    home_workspace_id: null,
    position: 0,
    archived: false,
    acceptance_criteria: [],
    checklist: [],
    links: [],
  };
  return {
    ...taskWrite(imported.id, expectedRevision, draft),
    request_id: requestId,
  };
}

/**
 * Upserts normalized `task_source` tasks into `work_items`, reading each existing
 * task's current revision first (by deterministic ID or `dedup_key`) to prevent
 * `revision_conflict` failures on repeat sync runs.
 */
export async function importNormalizedTasksToWorkbench(
  items: readonly NormalizedExternalTask[],
  repositoryId: string,
  putTaskFn: (input: Record<string, unknown>) => Promise<Task>,
  makeRequestId: () => string,
  options?: {
    existingTasks?: readonly Pick<TaskCard, "id" | "revision" | "labels">[];
    getTaskFn?: (id: string) => Promise<Task | null>;
  },
): Promise<{ imported: Task[]; updated: number; created: number; failed: Array<{ id: string; error: string }> }> {
  const imported: Task[] = [];
  const failed: Array<{ id: string; error: string }> = [];
  let updated = 0;
  let created = 0;
  const getTaskFn = options?.getTaskFn ?? getTask;
  for (const item of items) {
    const deterministicId = deterministicExternalTaskId(item.source_kind, item.external_id);
    try {
      const target = await resolveExistingTaskTarget({
        deterministicId,
        dedupKey: item.dedup_key,
        existingTasks: options?.existingTasks,
        getTaskFn,
      });
      const payload = buildWorkbenchTaskFromNormalized(item, repositoryId, makeRequestId(), {
        targetId: target.id,
        expectedRevision: target.revision,
      });
      imported.push(await putTaskFn(payload));
      if (target.exists) updated += 1;
      else created += 1;
    } catch (err) {
      failed.push({
        id: deterministicId,
        error: err instanceof Error ? err.message : String(err),
      });
    }
  }
  return { imported, updated, created, failed };
}

export async function importTasksToWorkbench(
  items: readonly WorkbenchImportedTask[],
  repositoryId: string,
  putTaskFn: (input: Record<string, unknown>) => Promise<Task>,
  makeRequestId: () => string,
  getTaskFn?: (id: string) => Promise<Task | null>,
): Promise<{ imported: Task[]; failed: Array<{ id: string; error: string }> }> {
  const imported: Task[] = [];
  const failed: Array<{ id: string; error: string }> = [];
  for (const item of items) {
    try {
      const target = await resolveExistingTaskTarget({
        deterministicId: item.id,
        getTaskFn,
      });
      const payload = buildWorkbenchTaskFromImport(
        item,
        repositoryId,
        makeRequestId(),
        target.revision,
      );
      imported.push(await putTaskFn(payload));
    } catch (err) {
      failed.push({
        id: item.id,
        error: err instanceof Error ? err.message : String(err),
      });
    }
  }
  return { imported, failed };
}
