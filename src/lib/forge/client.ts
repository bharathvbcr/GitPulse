import { invoke } from "../ipc/invoke";
import type {
  GitHubContext,
  PrReviewVerdict,
  PullRequestInfo,
  WorkflowRunInfo,
} from "../github/types";
import type { IssueInfo } from "../ops/model";
import type { Guarded } from "../stores/harnessStore";
import { taskWrite, type Task, type TaskDraft, type TaskStatus } from "../workbench/client";

/** Mirrors Rust `ForgeKind` (`#[serde(rename_all = "snake_case")]`). */
export type ForgeKind = "git_hub" | "git_lab" | "bitbucket";

/** Mirrors Rust `ForgeResourceKind` (`#[serde(rename_all = "snake_case")]`). */
export type ForgeResourceKind = "pull_requests" | "issues" | "pipelines" | "branches";

/** Mirrors Rust `ForgeReviewSide` (`#[serde(rename_all = "snake_case")]`). */
export type ForgeReviewSide = "left" | "right";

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

export interface ForgeBranch {
  name: string;
  head_oid: string;
  is_default: boolean;
  updated_at: string;
}

export interface ForgePageResult {
  resource: ForgeResourceKind;
  total_count: number | null;
  next_cursor: string | null;
  has_more: boolean;
  pull_requests: PullRequestInfo[];
  issues: IssueInfo[];
  pipelines: WorkflowRunInfo[];
  branches: ForgeBranch[];
}

export interface ForgeReviewThreadComment {
  id: string;
  author: string;
  body: string;
  created_at: string;
  url: string | null;
}

export interface ForgeReviewThread {
  id: string;
  file_path: string;
  line: number | null;
  original_line: number | null;
  side: ForgeReviewSide;
  is_resolved: boolean;
  is_outdated: boolean;
  comments: ForgeReviewThreadComment[];
}

export interface BatchedReviewComment {
  file_path: string;
  start_line: number | null;
  end_line: number;
  side: ForgeReviewSide;
  body: string;
}

export interface BatchedReviewRequest {
  pr_number: number;
  head_oid: string;
  verdict: PrReviewVerdict;
  body: string;
  comments: BatchedReviewComment[];
}

export interface ForgeReviewReceipt {
  review_id: string;
  url: string | null;
  submitted_comments: number;
  state: string;
}

export interface SavePrReviewDraftInput {
  id: number | null;
  repo_path: string;
  forge_kind: ForgeKind;
  pr_number: number;
  head_oid: string;
  file_path: string;
  start_line: number | null;
  end_line: number;
  side: ForgeReviewSide;
  body: string;
}

export interface PrReviewDraft {
  id: number;
  repo_path: string;
  forge_kind: ForgeKind;
  pr_number: number;
  head_oid: string;
  file_path: string;
  start_line: number | null;
  end_line: number;
  side: ForgeReviewSide;
  body: string;
  created_at: string;
  updated_at: string;
  is_stale: boolean;
}

export interface PrReviewDraftList {
  drafts: PrReviewDraft[];
  stale_count: number;
  current_head_oid: string | null;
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

export function listForgePage(
  repo: ForgeRepoRef,
  resource: ForgeResourceKind,
  cursor?: string | null,
  perPage = 50,
): Promise<ForgePageResult> {
  return invoke<ForgePageResult>("cmd_forge_list_page", {
    repo,
    resource,
    cursor: cursor ?? null,
    perPage,
  });
}

export function listForgeReviewThreads(
  repo: ForgeRepoRef,
  prNumber: number,
): Promise<ForgeReviewThread[]> {
  return invoke<ForgeReviewThread[]>("cmd_forge_review_threads", {
    repo,
    prNumber,
  });
}

export function listForgeReviewDrafts(
  repoPath: string,
  forgeKind: ForgeKind,
  prNumber: number,
  currentHeadOid?: string | null,
): Promise<PrReviewDraftList> {
  return invoke<PrReviewDraftList>("cmd_forge_review_drafts_list", {
    repoPath,
    forgeKind,
    prNumber,
    currentHeadOid: currentHeadOid ?? null,
  });
}

export function saveForgeReviewDraft(input: SavePrReviewDraftInput): Promise<PrReviewDraft> {
  return invoke<PrReviewDraft>("cmd_forge_review_draft_save", { input });
}

export function deleteForgeReviewDraft(id: number): Promise<boolean> {
  return invoke<boolean>("cmd_forge_review_draft_delete", { id });
}

export function submitForgeBatchedReview(
  repoPath: string,
  repo: ForgeRepoRef,
  review: BatchedReviewRequest,
  allowStale = false,
): Promise<Guarded<ForgeReviewReceipt>> {
  return invoke<Guarded<ForgeReviewReceipt>>("cmd_forge_submit_review", {
    repoPath,
    repo,
    review,
    allowStale,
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
