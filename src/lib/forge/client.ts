import { writable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import type {
  GitHubContext,
  GitHubRunsReport,
  PrAction,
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

/** Mirrors Rust `ForgeCapabilities` in `src-tauri/src/github/forge/mod.rs`. */
export interface ForgeCapabilities {
  can_create_pr: boolean;
  can_view_pr_diff: boolean;
  can_approve_pr: boolean;
  can_comment_pr: boolean;
  can_request_changes: boolean;
  can_merge_pr: boolean;
  supports_squash_merge: boolean;
  supports_rebase_merge: boolean;
  supports_delete_branch_on_merge: boolean;
  supports_draft_pr: boolean;
  can_create_issue: boolean;
  can_trigger_pipeline: boolean;
  can_rerun_pipeline: boolean;
  can_cancel_pipeline: boolean;
  supports_workflows_list: boolean;
  supports_releases: boolean;
  supports_security_alerts: boolean;
}

export interface ActiveForgeState {
  repoPath: string;
  forge: ForgeRepoRef | null;
  capabilities: ForgeCapabilities;
}

/**
 * Publishes the active repository's discovered forge and capability matrix so
 * child widgets (such as IssueTaskActions) can adapt without prop drilling.
 */
export const activeForgeStore = writable<ActiveForgeState | null>(null);

export interface ForgeNoteReceipt {
  id: string;
  url: string | null;
  body: string;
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

export function forgePrNounPlural(kind: ForgeKind): string {
  return kind === "git_lab" ? "merge requests" : "pull requests";
}

export function forgePrPrefix(kind: ForgeKind): string {
  return kind === "git_lab" ? "!" : "#";
}

export function forgePipelineNoun(kind: ForgeKind): string {
  return kind === "git_hub" ? "Workflow runs" : "Pipelines";
}

export function defaultForgeCapabilities(kind: ForgeKind): ForgeCapabilities {
  switch (kind) {
    case "git_lab":
      return {
        can_create_pr: true,
        can_view_pr_diff: true,
        can_approve_pr: true,
        can_comment_pr: true,
        can_request_changes: true,
        can_merge_pr: true,
        supports_squash_merge: true,
        supports_rebase_merge: false,
        supports_delete_branch_on_merge: true,
        supports_draft_pr: true,
        can_create_issue: true,
        can_trigger_pipeline: true,
        can_rerun_pipeline: true,
        can_cancel_pipeline: true,
        supports_workflows_list: false,
        supports_releases: false,
        supports_security_alerts: false,
      };
    case "bitbucket":
      return {
        can_create_pr: true,
        can_view_pr_diff: true,
        can_approve_pr: true,
        can_comment_pr: true,
        can_request_changes: true,
        can_merge_pr: true,
        supports_squash_merge: true,
        supports_rebase_merge: false,
        supports_delete_branch_on_merge: true,
        supports_draft_pr: false,
        can_create_issue: true,
        can_trigger_pipeline: true,
        can_rerun_pipeline: false,
        can_cancel_pipeline: true,
        supports_workflows_list: false,
        supports_releases: false,
        supports_security_alerts: false,
      };
    case "git_hub":
    default:
      return {
        can_create_pr: true,
        can_view_pr_diff: true,
        can_approve_pr: true,
        can_comment_pr: true,
        can_request_changes: true,
        can_merge_pr: true,
        supports_squash_merge: true,
        supports_rebase_merge: true,
        supports_delete_branch_on_merge: true,
        supports_draft_pr: true,
        can_create_issue: true,
        can_trigger_pipeline: true,
        can_rerun_pipeline: true,
        can_cancel_pipeline: true,
        supports_workflows_list: true,
        supports_releases: true,
        supports_security_alerts: true,
      };
  }
}

export function discoverForgeRemote(repoPath: string): Promise<ForgeRepoRef | null> {
  return invoke<ForgeRepoRef | null>("cmd_forge_discover", { repoPath });
}

export function getForgeCapabilities(kind: ForgeKind): Promise<ForgeCapabilities> {
  return invoke<ForgeCapabilities>("cmd_forge_capabilities", { kind });
}

export function loadForgeContext(repo: ForgeRepoRef): Promise<GitHubContext> {
  return invoke<GitHubContext>("cmd_forge_load_context", { repo });
}

export function loadForgeRuns(repoPath: string, repo: ForgeRepoRef): Promise<GitHubRunsReport> {
  return invoke<GitHubRunsReport>("cmd_forge_runs", { repoPath, repo });
}

export function viewForgePullRequest(
  repoPath: string,
  repo: ForgeRepoRef,
  number: number,
): Promise<PullRequestDetail> {
  return invoke<PullRequestDetail>("cmd_forge_pr_view", { repoPath, repo, number });
}

export function fetchForgePullRequestDiff(
  repoPath: string,
  repo: ForgeRepoRef,
  number: number,
): Promise<PullRequestDiff> {
  return invoke<PullRequestDiff>("cmd_forge_pr_diff", { repoPath, repo, number });
}

export function runForgePrAction(
  repoPath: string,
  repo: ForgeRepoRef,
  action: PrAction,
): Promise<Guarded<string>> {
  return invoke<Guarded<string>>("cmd_forge_pr_action", { repoPath, repo, action });
}

export function checkoutForgePullRequest(
  repoPath: string,
  repo: ForgeRepoRef,
  number: number,
): Promise<Guarded<string>> {
  return invoke<Guarded<string>>("cmd_forge_checkout_pr", { repoPath, repo, number });
}

export function openForgePullRequestWorktree(
  repoPath: string,
  repo: ForgeRepoRef,
  number: number,
  cowCaches = true,
  runHooks = false,
): Promise<Guarded<PrWorktreeOpened>> {
  return invoke<Guarded<PrWorktreeOpened>>("cmd_forge_open_pr_worktree", {
    repoPath,
    repo,
    number,
    cowCaches,
    runHooks,
  });
}

export function createForgeIssue(
  repoPath: string,
  repo: ForgeRepoRef,
  title: string,
  body: string,
  labels: string[],
): Promise<Guarded<string>> {
  return invoke<Guarded<string>>("cmd_forge_create_issue", {
    repoPath,
    repo,
    title,
    body,
    labels,
  });
}

export function triggerForgePipeline(
  repoPath: string,
  repo: ForgeRepoRef,
  gitRef: string,
  workflow?: string | null,
): Promise<Guarded<string>> {
  return invoke<Guarded<string>>("cmd_forge_trigger_pipeline", {
    repoPath,
    repo,
    gitRef,
    workflow: workflow ?? null,
  });
}

export function rerunForgePipeline(
  repoPath: string,
  repo: ForgeRepoRef,
  runId: number,
): Promise<Guarded<string>> {
  return invoke<Guarded<string>>("cmd_forge_rerun_pipeline", { repoPath, repo, runId });
}

export function cancelForgePipeline(
  repoPath: string,
  repo: ForgeRepoRef,
  runId: number,
): Promise<Guarded<string>> {
  return invoke<Guarded<string>>("cmd_forge_cancel_pipeline", { repoPath, repo, runId });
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
