import { invoke } from "../ipc/invoke";
import type { GitHubContext, PullRequestInfo, WorkflowRunInfo } from "../github/types";
import type { IssueInfo } from "../ops/model";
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

/** Mirrors Rust `ForgePageSection` (`#[serde(rename_all = "snake_case")]`). */
export type ForgePageSection = "pull_requests" | "issues" | "pipelines";

/** Mirrors Rust `ForgeSectionPage` returned by `cmd_forge_load_page`. */
export interface ForgeSectionPage {
  section: ForgePageSection;
  pull_requests?: PullRequestInfo[];
  issues?: IssueInfo[];
  workflow_runs?: WorkflowRunInfo[];
  total_count?: number;
  next_cursor?: string;
  truncated: boolean;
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

export function loadForgePage(
  repo: ForgeRepoRef,
  section: ForgePageSection,
  cursor?: string | null,
  perPage?: number | null,
): Promise<ForgeSectionPage> {
  return invoke<ForgeSectionPage>("cmd_forge_load_page", {
    repo,
    section,
    cursor: cursor?.trim() ? cursor.trim() : null,
    perPage: perPage ?? null,
  });
}

/**
 * Formats a loaded-versus-total count without presenting a partial page as a complete total.
 * Examples:
 * - loaded=30, total=142, truncated=true  -> "30 of 142"
 * - loaded=30, total=undefined, truncated=true -> "30+"
 * - loaded=12, total=12, truncated=false  -> "12"
 */
export function formatForgeCount(
  loaded: number,
  total: number | undefined,
  truncated: boolean | undefined,
): string {
  const safeLoaded = Math.max(0, Math.trunc(loaded));
  if (typeof total === "number" && Number.isFinite(total)) {
    const safeTotal = Math.max(safeLoaded, Math.trunc(total));
    if (safeTotal > safeLoaded || truncated) {
      return `${safeLoaded.toLocaleString()} of ${safeTotal.toLocaleString()}`;
    }
    return safeTotal.toLocaleString();
  }
  if (truncated) {
    return `${safeLoaded.toLocaleString()}+`;
  }
  return safeLoaded.toLocaleString();
}

/**
 * Builds an amber truncation notice summarizing every truncated section in a forge context,
 * or returns `null` when all sections are complete.
 */
export function formatForgeTruncationNotice(
  ctx: GitHubContext,
  kind: ForgeKind,
): string | null {
  const prNounPlural = kind === "git_lab" ? "open merge requests" : "open pull requests";
  const parts: string[] = [];

  if (ctx.prs_truncated) {
    parts.push(`${formatForgeCount(ctx.pull_requests.length, ctx.prs_total, ctx.prs_truncated)} ${prNounPlural}`);
  }
  if (ctx.issues_truncated) {
    parts.push(`${formatForgeCount(ctx.issues.length, ctx.issues_total, ctx.issues_truncated)} issues`);
  }
  if (ctx.runs_truncated) {
    parts.push(`${formatForgeCount(ctx.workflow_runs.length, ctx.runs_total, ctx.runs_truncated)} pipelines`);
  }

  if (parts.length === 0) return null;
  const joined =
    parts.length === 1
      ? parts[0]
      : parts.length === 2
        ? `${parts[0]} and ${parts[1]}`
        : `${parts.slice(0, -1).join(", ")}, and ${parts[parts.length - 1]}`;
  return `Showing first ${joined}. Load more to inspect older items.`;
}

/**
 * Collects deduplicated warnings and per-section `*_error` messages for display in a warning notice.
 */
export function collectForgeWarnings(ctx: GitHubContext): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  const pushUnique = (msg: string | null | undefined) => {
    const trimmed = msg?.trim();
    if (!trimmed) return;
    if (seen.has(trimmed)) return;
    seen.add(trimmed);
    out.push(trimmed);
  };

  for (const w of ctx.warnings ?? []) {
    pushUnique(w);
  }
  for (const sectionErr of [ctx.prs_error, ctx.issues_error, ctx.runs_error, ctx.releases_error]) {
    const trimmed = sectionErr?.trim();
    if (!trimmed) continue;
    // Avoid duplicating a per-section error already included as a substring in `warnings`.
    const alreadyCovered = out.some((w) => w.includes(trimmed));
    if (!alreadyCovered) {
      pushUnique(trimmed);
    }
  }
  return out;
}

/**
 * Merges a subsequent `ForgeSectionPage` into an existing `GitHubContext`,
 * deduplicating items by primary key and updating totals, cursors, and truncation flags.
 */
export function mergeForgePageIntoContext(
  ctx: GitHubContext,
  page: ForgeSectionPage,
): GitHubContext {
  if (page.section === "pull_requests") {
    const incoming = page.pull_requests ?? [];
    const seen = new Set(ctx.pull_requests.map((pr) => pr.number));
    const merged = [...ctx.pull_requests, ...incoming.filter((pr) => !seen.has(pr.number))];
    const nextTotal = page.total_count ?? ctx.prs_total;
    const nextCursor = page.next_cursor;
    const truncated =
      Boolean(nextCursor) || (typeof nextTotal === "number" && merged.length < nextTotal);
    return {
      ...ctx,
      pull_requests: merged,
      prs_total: nextTotal,
      prs_next_cursor: nextCursor,
      prs_truncated: truncated,
    };
  }

  if (page.section === "issues") {
    const incoming = page.issues ?? [];
    const seen = new Set(ctx.issues.map((issue) => issue.number));
    const merged = [...ctx.issues, ...incoming.filter((issue) => !seen.has(issue.number))];
    const nextTotal = page.total_count ?? ctx.issues_total;
    const nextCursor = page.next_cursor;
    const truncated =
      Boolean(nextCursor) || (typeof nextTotal === "number" && merged.length < nextTotal);
    return {
      ...ctx,
      issues: merged,
      issues_total: nextTotal,
      issues_next_cursor: nextCursor,
      issues_truncated: truncated,
    };
  }

  const incoming = page.workflow_runs ?? [];
  const seen = new Set(ctx.workflow_runs.map((run) => run.id));
  const merged = [...ctx.workflow_runs, ...incoming.filter((run) => !seen.has(run.id))];
  const nextTotal = page.total_count ?? ctx.runs_total;
  const nextCursor = page.next_cursor;
  const truncated =
    Boolean(nextCursor) || (typeof nextTotal === "number" && merged.length < nextTotal);
  return {
    ...ctx,
    workflow_runs: merged,
    runs_total: nextTotal,
    runs_next_cursor: nextCursor,
    runs_truncated: truncated,
  };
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
