import { invoke } from "../ipc/invoke";
import type {
  GitHubContext,
  PrMergeMethod,
  PullRequestDetail,
  PullRequestDiff,
} from "../github/types";
import type { PrWorktreeOpened } from "../github/prActions";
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

/** Mirrors Rust `ForgeTokenStatus` — never carries raw secret values. */
export interface ForgeTokenStatus {
  configured: boolean;
  source: string;
  keychain_supported: boolean;
  env_var_hint: string;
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

export function forgePrPrefix(kind: ForgeKind): "!" | "#" {
  return kind === "git_lab" ? "!" : "#";
}

/** True when a forge error message indicates missing or rejected credentials (HTTP 401/403). */
export function isForgeAuthError(message: string | null | undefined): boolean {
  if (!message) return false;
  const lower = message.toLowerCase();
  return (
    lower.includes("authentication required") ||
    lower.includes("http 401") ||
    lower.includes("http 403") ||
    lower.includes("requires a token")
  );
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

export function getForgeTokenStatus(kind: ForgeKind, host: string): Promise<ForgeTokenStatus> {
  return invoke<ForgeTokenStatus>("cmd_forge_token_status", { kind, host });
}

export function saveForgeToken(
  kind: ForgeKind,
  host: string,
  token: string,
): Promise<ForgeTokenStatus> {
  return invoke<ForgeTokenStatus>("cmd_forge_save_token", { kind, host, token });
}

export function deleteForgeToken(kind: ForgeKind, host: string): Promise<ForgeTokenStatus> {
  return invoke<ForgeTokenStatus>("cmd_forge_delete_token", { kind, host });
}

export function getForgePrDetail(repo: ForgeRepoRef, prNumber: number): Promise<PullRequestDetail> {
  return invoke<PullRequestDetail>("cmd_forge_pr_detail", { repo, prNumber });
}

export function getForgePrDiff(repo: ForgeRepoRef, prNumber: number): Promise<PullRequestDiff> {
  return invoke<PullRequestDiff>("cmd_forge_pr_diff", { repo, prNumber });
}

export function approveForgePr(repo: ForgeRepoRef, prNumber: number): Promise<string> {
  return invoke<string>("cmd_forge_approve_pr", { repo, prNumber });
}

export function mergeForgePr(
  repo: ForgeRepoRef,
  prNumber: number,
  method: PrMergeMethod,
  deleteBranch: boolean,
  headOid: string | null,
): Promise<string> {
  return invoke<string>("cmd_forge_merge_pr", {
    repo,
    prNumber,
    method,
    deleteBranch,
    headOid: headOid?.trim() ? headOid.trim() : null,
  });
}

export function checkoutForgePr(
  repoPath: string,
  headRef: string,
  prNumber: number,
): Promise<string> {
  return invoke<string>("cmd_forge_checkout_pr", { repoPath, headRef, prNumber });
}

export function openForgePrWorktree(
  repoPath: string,
  headRef: string,
  prNumber: number,
  cowCaches = true,
  runHooks = false,
): Promise<PrWorktreeOpened> {
  return invoke<PrWorktreeOpened>("cmd_forge_open_pr_worktree", {
    repoPath,
    headRef,
    prNumber,
    cowCaches,
    runHooks,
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
