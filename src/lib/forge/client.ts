import { invoke } from "../ipc/invoke";
import type {
  GitHubContext,
  PrMergeMethod,
  PrReviewVerdict,
  PullRequestDetail,
  PullRequestDiff,
} from "../github/types";
import type { PrWorktreeOpened } from "../github/prActions";
import type { Guarded } from "../stores/harnessStore";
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

export interface ForgePullRequest {
  number: number;
  title: string;
  state: string;
  head_ref: string;
  base_ref: string;
  url: string;
  is_draft: boolean;
  ci_status: string;
  created_at: string;
  updated_at: string;
  author: string;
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

export function forgeTokenEnvHint(kind: ForgeKind): string {
  switch (kind) {
    case "git_lab":
      return "GITLAB_TOKEN";
    case "bitbucket":
      return "BITBUCKET_TOKEN";
    case "git_hub":
    default:
      return "GITHUB_TOKEN";
  }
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

export function getForgePullRequestDetail(
  repo: ForgeRepoRef,
  prNumber: number,
): Promise<PullRequestDetail> {
  return invoke<PullRequestDetail>("cmd_forge_pr_detail", { repo, prNumber });
}

export function getForgePullRequestDiff(
  repo: ForgeRepoRef,
  prNumber: number,
): Promise<PullRequestDiff> {
  return invoke<PullRequestDiff>("cmd_forge_pr_diff", { repo, prNumber });
}

export function createForgePullRequest(params: {
  repoPath: string;
  repo: ForgeRepoRef;
  title: string;
  body: string;
  base: string;
  draft: boolean;
}): Promise<ForgePullRequest> {
  return invoke<ForgePullRequest>("cmd_forge_pr_create", {
    repoPath: params.repoPath,
    repo: params.repo,
    title: params.title,
    body: params.body,
    base: params.base,
    draft: params.draft,
  });
}

export function submitForgeReview(
  repo: ForgeRepoRef,
  prNumber: number,
  verdict: PrReviewVerdict,
  body: string,
): Promise<string> {
  return invoke<string>("cmd_forge_pr_review", {
    repo,
    prNumber,
    verdict,
    body,
  });
}

export function mergeForgePullRequest(
  repo: ForgeRepoRef,
  prNumber: number,
  method: PrMergeMethod,
  deleteBranch: boolean,
  headOid: string,
): Promise<string> {
  return invoke<string>("cmd_forge_pr_merge", {
    repo,
    prNumber,
    method,
    deleteBranch,
    headOid,
  });
}

export function openForgePullRequestWorktree(
  repoPath: string,
  repo: ForgeRepoRef,
  number: number,
  headRef: string,
  headOwner: string,
  cowCaches = true,
  runHooks = false,
): Promise<Guarded<PrWorktreeOpened>> {
  return invoke<Guarded<PrWorktreeOpened>>("cmd_forge_open_pr_worktree", {
    repoPath,
    repo,
    number,
    headRef,
    headOwner,
    cowCaches,
    runHooks,
  });
}

export function checkoutForgePullRequestInPlace(
  repoPath: string,
  repo: ForgeRepoRef,
  number: number,
  headRef: string,
): Promise<Guarded<string>> {
  return invoke<Guarded<string>>("cmd_forge_checkout_pr", {
    repoPath,
    repo,
    number,
    headRef,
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
