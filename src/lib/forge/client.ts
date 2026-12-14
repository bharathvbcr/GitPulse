import { invoke } from "../ipc/invoke";
import type { GitHubContext } from "../github/types";
import { askConfirm } from "../stores/modalStore";
import { harnessStore, type Guarded } from "../stores/harnessStore";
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

/** Mirrors Rust `ForgeReviewCapabilities` in `src-tauri/src/github/forge/mod.rs`. */
export interface ForgeReviewCapabilities {
  supports_inline_comments: boolean;
  supports_replies: boolean;
  supports_resolve: boolean;
  supports_batched_review: boolean;
}

/** Mirrors Rust `ForgeReviewComment` in `src-tauri/src/github/forge/mod.rs`. */
export interface ForgeReviewComment {
  id: string;
  author: string;
  body: string;
  created_at: string;
  html_url: string;
  in_reply_to_id: string | null;
}

/** Mirrors Rust `ForgeReviewThread` in `src-tauri/src/github/forge/mod.rs`. */
export interface ForgeReviewThread {
  id: string;
  path: string;
  line: number | null;
  original_line: number | null;
  side: string;
  is_resolved: boolean;
  is_outdated: boolean;
  comments: ForgeReviewComment[];
}

/** Mirrors Rust `ForgeInlineCommentInput` in `src-tauri/src/github/forge/mod.rs`. */
export interface ForgeInlineCommentInput {
  pr_number: number;
  path: string;
  line: number;
  side: string;
  body: string;
  commit_id: string | null;
  in_reply_to_id: string | null;
  thread_id: string | null;
}

/** Mirrors Rust `ForgeBatchedReviewInput` in `src-tauri/src/github/forge/mod.rs`. */
export interface ForgeBatchedReviewInput {
  pr_number: number;
  commit_id: string | null;
  event: string;
  body: string;
  comments: ForgeInlineCommentInput[];
}

/** Mirrors Rust `ForgeReviewThreadsReport` in `src-tauri/src/github/forge/mod.rs`. */
export interface ForgeReviewThreadsReport {
  forge: ForgeKind;
  pr_number: number;
  available: boolean;
  capabilities: ForgeReviewCapabilities;
  threads: ForgeReviewThread[];
  resolved_count: number;
  unresolved_count: number;
  error: string | null;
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

export function loadForgeReviewThreads(
  repoPath: string,
  prNumber: number,
): Promise<ForgeReviewThreadsReport> {
  return invoke<ForgeReviewThreadsReport>("cmd_forge_review_threads", {
    repoPath,
    prNumber,
  });
}

export async function postForgeInlineComment(
  repoPath: string,
  input: ForgeInlineCommentInput,
): Promise<Guarded<ForgeReviewComment>> {
  const result = await invoke<Guarded<ForgeReviewComment>>("cmd_forge_post_inline_comment", {
    repoPath,
    input,
  });
  harnessStore.recordVerdict(result.policy, repoPath);
  return result;
}

export async function setForgeThreadResolved(
  repoPath: string,
  prNumber: number,
  threadId: string,
  resolved: boolean,
): Promise<Guarded<boolean>> {
  const result = await invoke<Guarded<boolean>>("cmd_forge_set_thread_resolved", {
    repoPath,
    prNumber,
    threadId,
    resolved,
  });
  harnessStore.recordVerdict(result.policy, repoPath);
  return result;
}

export async function submitForgeBatchedReview(
  repoPath: string,
  input: ForgeBatchedReviewInput,
): Promise<Guarded<ForgeNoteReceipt>> {
  const result = await invoke<Guarded<ForgeNoteReceipt>>("cmd_forge_submit_review", {
    repoPath,
    input,
  });
  harnessStore.recordVerdict(result.policy, repoPath);
  return result;
}

export async function confirmAndPostForgeInlineComment(
  repoPath: string,
  input: ForgeInlineCommentInput,
  slug: string,
  forge: ForgeKind,
): Promise<Guarded<ForgeReviewComment> | null> {
  const isReply = Boolean(input.in_reply_to_id || input.thread_id);
  const forgeLabel = forgeKindLabel(forge);
  const confirmed = await askConfirm({
    title: isReply ? "Post Reply" : "Post Inline Review Comment",
    message: [
      isReply
        ? `Reply to review thread on #${input.pr_number}?`
        : `Post inline comment on ${input.path}:${input.line} (#${input.pr_number})?`,
      input.body.trim(),
      `This is published on ${forgeLabel} (${slug}) under your account.`,
    ].join("\n\n"),
    confirmLabel: isReply ? "Post Reply" : "Post Comment",
    destructive: false,
  });
  if (!confirmed) return null;
  return postForgeInlineComment(repoPath, input);
}

export async function confirmAndSetForgeThreadResolved(
  repoPath: string,
  prNumber: number,
  threadId: string,
  resolved: boolean,
  slug: string,
  forge: ForgeKind,
): Promise<Guarded<boolean> | null> {
  const forgeLabel = forgeKindLabel(forge);
  const action = resolved ? "Resolve" : "Reopen";
  const confirmed = await askConfirm({
    title: `${action} Review Thread`,
    message: [
      `${action} this inline review thread on #${prNumber}?`,
      `This updates the thread state on ${forgeLabel} (${slug}).`,
    ].join("\n\n"),
    confirmLabel: action,
    destructive: false,
  });
  if (!confirmed) return null;
  return setForgeThreadResolved(repoPath, prNumber, threadId, resolved);
}

export async function confirmAndSubmitForgeBatchedReview(
  repoPath: string,
  input: ForgeBatchedReviewInput,
  slug: string,
  forge: ForgeKind,
): Promise<Guarded<ForgeNoteReceipt> | null> {
  const forgeLabel = forgeKindLabel(forge);
  const count = input.comments.length;
  const confirmed = await askConfirm({
    title: "Submit Batched Review",
    message: [
      `Submit ${input.event.toLowerCase().replace("_", " ")} review on #${input.pr_number} with ${count} inline comment${count === 1 ? "" : "s"}?`,
      input.body.trim() ? `Summary:\n${input.body.trim()}` : "No top-level summary.",
      `This is published on ${forgeLabel} (${slug}) under your account.`,
    ].join("\n\n"),
    confirmLabel: "Submit Review",
    destructive: false,
  });
  if (!confirmed) return null;
  return submitForgeBatchedReview(repoPath, input);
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
