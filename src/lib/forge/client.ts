import { invoke } from "../ipc/invoke";
import type { GitHubContext, PullRequestDetail, PullRequestDiff } from "../github/types";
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

/** Mirrors Rust `GitLabContext` (`#[serde(flatten)]` over `GitHubContext`). */
export interface GitLabContext extends GitHubContext {
  cli_authenticated: boolean;
  read_only_fallback: boolean;
  setup_notice: string | null;
}

/** Mirrors Rust `GitLabPrAction` (`#[serde(tag = "kind", rename_all = "snake_case")]`). */
export type GitLabPrAction =
  | { kind: "create"; title: string; body: string; base: string; draft: boolean }
  | { kind: "approve"; number: number }
  | { kind: "comment"; number: number; body: string }
  | { kind: "merge"; number: number; squash: boolean; delete_branch: boolean; sha?: string | null }
  | { kind: "checkout"; number: number };

/** Mirrors Rust `GitLabPipelineAction` (`#[serde(tag = "kind", rename_all = "snake_case")]`). */
export type GitLabPipelineAction =
  | { kind: "trigger"; git_ref: string }
  | { kind: "retry"; pipeline_id: number }
  | { kind: "cancel"; pipeline_id: number };

/** Mirrors Rust `BitbucketDiffStatEntry`. */
export interface BitbucketDiffStatEntry {
  path: string;
  status: string;
  lines_added: number;
  lines_removed: number;
}

/** Mirrors Rust `BitbucketApprovalReceipt`. */
export interface BitbucketApprovalReceipt {
  approved: boolean;
  user: string;
  role: string;
  state: string;
}

/** Mirrors Rust `BitbucketMergeReceipt`. */
export interface BitbucketMergeReceipt {
  id: number;
  state: string;
  title: string;
  merge_commit_hash: string;
  url: string | null;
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

export function loadGitLabContext(repoPath: string): Promise<GitLabContext> {
  return invoke<GitLabContext>("cmd_gitlab_context", { repoPath });
}

export function viewGitLabMr(repoPath: string, number: number): Promise<PullRequestDetail> {
  return invoke<PullRequestDetail>("cmd_gitlab_mr_view", { repoPath, number });
}

export function fetchGitLabMrDiff(repoPath: string, number: number): Promise<PullRequestDiff> {
  return invoke<PullRequestDiff>("cmd_gitlab_mr_diff", { repoPath, number });
}

export function runGitLabPrAction(
  repoPath: string,
  action: GitLabPrAction,
): Promise<Guarded<string>> {
  return invoke<Guarded<string>>("cmd_gitlab_pr_action", { repoPath, action });
}

export function runGitLabPipelineAction(
  repoPath: string,
  action: GitLabPipelineAction,
): Promise<Guarded<string>> {
  return invoke<Guarded<string>>("cmd_gitlab_pipeline_action", { repoPath, action });
}

export function fetchBitbucketPrDiffstat(
  repo: ForgeRepoRef,
  prNumber: number,
): Promise<BitbucketDiffStatEntry[]> {
  return invoke<BitbucketDiffStatEntry[]>("cmd_bitbucket_pr_diffstat", { repo, prNumber });
}

export function fetchBitbucketPrDiff(
  repo: ForgeRepoRef,
  prNumber: number,
): Promise<PullRequestDiff> {
  return invoke<PullRequestDiff>("cmd_bitbucket_pr_diff", { repo, prNumber });
}

export function approveBitbucketPr(
  repo: ForgeRepoRef,
  prNumber: number,
): Promise<BitbucketApprovalReceipt> {
  return invoke<BitbucketApprovalReceipt>("cmd_bitbucket_pr_approve", { repo, prNumber });
}

export function mergeBitbucketPr(
  repo: ForgeRepoRef,
  prNumber: number,
  options: {
    mergeStrategy?: "merge_commit" | "squash" | "fast_forward" | null;
    closeSourceBranch?: boolean;
    message?: string | null;
  } = {},
): Promise<BitbucketMergeReceipt> {
  return invoke<BitbucketMergeReceipt>("cmd_bitbucket_pr_merge", {
    repo,
    prNumber,
    mergeStrategy: options.mergeStrategy ?? null,
    closeSourceBranch: options.closeSourceBranch ?? false,
    message: options.message ?? null,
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
