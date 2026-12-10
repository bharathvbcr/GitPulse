import { invoke } from "../ipc/invoke";
import type { GitHubContext } from "../github/types";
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

export interface GitLabConnectionStatus {
  configured_hosts: string[];
  host: string;
  has_keychain_token: boolean;
  has_env_token: boolean;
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

export function getGitLabConnectionStatus(
  host?: string | null,
): Promise<GitLabConnectionStatus> {
  return invoke<GitLabConnectionStatus>("cmd_forge_gitlab_connection_status", {
    host: host?.trim() ? host.trim() : null,
  });
}

export function saveGitLabConnection(params: {
  host: string;
  token?: string | null;
  saveHost?: boolean;
}): Promise<GitLabConnectionStatus> {
  return invoke<GitLabConnectionStatus>("cmd_forge_gitlab_save_connection", {
    host: params.host.trim(),
    token: params.token?.trim() ? params.token.trim() : null,
    saveHost: params.saveHost ?? true,
  });
}

export function deleteGitLabConnection(
  host: string,
  removeHost = false,
): Promise<GitLabConnectionStatus> {
  return invoke<GitLabConnectionStatus>("cmd_forge_gitlab_delete_connection", {
    host: host.trim(),
    removeHost,
  });
}

export function checkoutForgeMr(repoPath: string, mrIid: number): Promise<string> {
  return invoke<string>("cmd_forge_checkout_mr", {
    repoPath,
    mrIid,
  });
}

const HTTPS_FORGE_REPO_URL = /^https:\/\/[^/\s]+\/[^/\s]+(?:\/[^/\s]+)+$/i;

/** Builds the GitLab web URL for creating a merge request, supporting nested subgroups. */
export function gitlabMergeRequestCreateUrl(
  htmlUrl: string,
  base?: string | null,
  head?: string | null,
): string | null {
  const repo = htmlUrl.trim().replace(/\/+$/, "");
  if (!HTTPS_FORGE_REPO_URL.test(repo)) return null;
  const cleanHead = head?.trim() ?? "";
  const cleanBase = base?.trim() ?? "";
  if (cleanHead && cleanBase && cleanHead !== cleanBase && !/\s/.test(cleanHead) && !/\s/.test(cleanBase)) {
    return `${repo}/-/merge_requests/new?merge_request[source_branch]=${encodeURIComponent(cleanHead)}&merge_request[target_branch]=${encodeURIComponent(cleanBase)}`;
  }
  return `${repo}/-/merge_requests/new`;
}

/** Builds the GitLab web URL for a merge request's Changes (diff) tab. */
export function gitlabMergeRequestDiffUrl(mrUrl: string): string | null {
  const clean = mrUrl.trim().replace(/\/+$/, "");
  if (!clean.startsWith("https://")) return null;
  return clean.endsWith("/diffs") ? clean : `${clean}/diffs`;
}

/** Builds the GitLab web URL for a project's CI/CD pipelines page. */
export function gitlabPipelinesUrl(htmlUrl: string): string | null {
  const repo = htmlUrl.trim().replace(/\/+$/, "");
  if (!HTTPS_FORGE_REPO_URL.test(repo)) return null;
  return `${repo}/-/pipelines`;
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
