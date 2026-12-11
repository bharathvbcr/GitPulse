import { invoke } from "../ipc/invoke";
import type { GitHubContext, PullRequestInfo } from "../github/types";
import { taskWrite, type Task, type TaskDraft, type TaskStatus } from "../workbench/client";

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

/** Mirrors Rust `PrBacklogQuery` in `src-tauri/src/github/forge/backlog_cache.rs`. */
export interface PrBacklogQuery {
  offset?: number;
  limit?: number;
  facet?: string;
  search?: string;
}

/** Mirrors Rust `PrBacklogFacetCounts` in `src-tauri/src/github/forge/backlog_cache.rs`. */
export interface PrBacklogFacetCounts {
  all: number;
  awaiting_review: number;
  failing: number;
  ready: number;
  drafts: number;
}

/** Mirrors Rust `PrBacklogSyncStatus` in `src-tauri/src/github/forge/backlog_cache.rs`. */
export interface PrBacklogSyncStatus {
  forge_kind: ForgeKind;
  host: string;
  full_path: string;
  status: string;
  synced_count: number;
  total_count: number | null;
  complete: boolean;
  last_synced_at: string | null;
  resume_at_epoch: number | null;
  quota_remaining: number | null;
  quota_limit: number | null;
  last_error: string | null;
}

/** Mirrors Rust `PrBacklogPage` in `src-tauri/src/github/forge/backlog_cache.rs`. */
export interface PrBacklogPage {
  items: PullRequestInfo[];
  total_cached: number;
  total_remote: number | null;
  matching_count: number;
  offset: number;
  limit: number;
  facet_counts: PrBacklogFacetCounts;
  sync: PrBacklogSyncStatus;
}

export type TrackerKind = "linear" | "jira";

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

export function queryPrBacklog(params: {
  repoPath?: string | null;
  repo?: ForgeRepoRef | null;
  query?: PrBacklogQuery;
}): Promise<PrBacklogPage> {
  return invoke<PrBacklogPage>("cmd_forge_pr_backlog_query", {
    repoPath: params.repoPath ?? null,
    repo: params.repo ?? null,
    query: {
      offset: params.query?.offset ?? 0,
      limit: params.query?.limit ?? 50,
      facet: params.query?.facet ?? "all",
      search: params.query?.search ?? "",
    },
  });
}

export function triggerPrBacklogSync(params: {
  repoPath?: string | null;
  repo?: ForgeRepoRef | null;
  forceFull?: boolean;
}): Promise<PrBacklogSyncStatus> {
  return invoke<PrBacklogSyncStatus>("cmd_forge_pr_backlog_sync", {
    repoPath: params.repoPath ?? null,
    repo: params.repo ?? null,
    forceFull: params.forceFull ?? false,
  });
}

export function getPrBacklogStatus(params: {
  repoPath?: string | null;
  repo?: ForgeRepoRef | null;
}): Promise<PrBacklogSyncStatus> {
  return invoke<PrBacklogSyncStatus>("cmd_forge_pr_backlog_status", {
    repoPath: params.repoPath ?? null,
    repo: params.repo ?? null,
  });
}

export function importLinearIssues(
  teamKey: string | null | undefined,
  limit = 20,
): Promise<WorkbenchImportedTask[]> {
  return invoke<WorkbenchImportedTask[]>("cmd_tracker_import_linear", {
    teamKey: teamKey?.trim() ? teamKey.trim() : null,
    limit,
  });
}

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

export function mapImportedStatusToWorkbench(raw: string): TaskStatus {
  const lower = raw.trim().toLowerCase();
  if (lower === "done") return "done";
  if (lower === "in_progress") return "in_progress";
  return "ready";
}

export function mapImportedPriorityToWorkbench(raw: string): 0 | 1 | 2 | 3 {
  const lower = raw.trim().toLowerCase();
  if (lower === "urgent") return 0;
  if (lower === "high") return 1;
  if (lower === "low") return 3;
  return 2;
}

export function buildWorkbenchTaskFromImport(
  imported: WorkbenchImportedTask,
  repositoryId: string,
  requestId: string,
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
    ...taskWrite(imported.id, 0, draft),
    request_id: requestId,
  };
}

export async function importTasksToWorkbench(
  items: readonly WorkbenchImportedTask[],
  repositoryId: string,
  putTaskFn: (input: Record<string, unknown>) => Promise<Task>,
  makeRequestId: () => string,
): Promise<{ imported: Task[]; failed: Array<{ id: string; error: string }> }> {
  const imported: Task[] = [];
  const failed: Array<{ id: string; error: string }> = [];
  for (const item of items) {
    try {
      const payload = buildWorkbenchTaskFromImport(item, repositoryId, makeRequestId());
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
