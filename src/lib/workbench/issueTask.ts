/**
 * Issue to Task transformation and agent handoff preparation.
 *
 * Provides a robust, boundary-hardened bridge between the GitHub issue monitor
 * (the Open issues block of Work's Remote pane, through IssueTaskActions) and
 * Workbench tasks.
 *
 * Every issue converted through this module produces a well-formed TaskDraft
 * that satisfies all repository and SQLite workbench store invariants:
 * - Title length bounded to MAX_ISSUE_TASK_TITLE (300 characters).
 * - Description byte length strictly under 64 KB (65,536 bytes UTF-8).
 * - Label count bounded to MAX_ISSUE_TASK_LABELS (32) and normalized.
 * - Kind strictly mapped to valid Task kinds ("bug" | "feature" | "task").
 * - Priority normalized to 0..3.
 * - Rich agent instructions so coding agents (Codex, Claude, Grok, AGY)
 *   have actionable context to investigate, reproduce, fix, and test.
 */

import {
  newID,
  putTask,
  registerRepository,
  listTasks,
  taskWrite,
  freshTaskFields,
  explainError,
  type Task,
  type TaskCard,
  type TaskDraft,
  type TaskStatus,
} from "./client";
import { bounded, MAX_TASK_LABELS } from "./taskActions";
import { DEFAULT_PRIORITY, type Priority } from "./taskPriority";
import type { IssueInfo } from "../ops/model";
import {
  fetchGitHubIssue,
  linkGitHubIssue,
  type FetchedGitHubIssue,
  type GitHubIssueDetail,
  type IssueSnapshot,
} from "./githubSync";

export const MAX_ISSUE_TASK_TITLE = 300;
export const MAX_ISSUE_TASK_DESCRIPTION_BYTES = 65_536;
export const MAX_ISSUE_TASK_LABELS = MAX_TASK_LABELS; // 32
export const MAX_LABEL_LENGTH = 64;
export const MAX_ISSUE_HYDRATION_CONCURRENCY = 4;

export interface IssueTaskOptions {
  status?: TaskStatus;
  priority?: number;
  kind?: string;
  extraLabels?: readonly string[];
  guidance?: string;
  homeWorkspaceId?: string | null;
  /** Max concurrent `gh issue view` hydration calls during batch import (clamped to 1..4). */
  concurrency?: number;
  /** Optional override for testing on-demand issue hydration. */
  fetchIssue?: typeof fetchGitHubIssue;
  /** Optional override for testing sync link registration. */
  linkIssue?: typeof linkGitHubIssue;
}

export interface BatchCreateResult {
  created: Task[];
  skipped: number;
  errors: Array<{ number: number; title: string; error: string }>;
}

/** Sanitize title: trim, remove ASCII control characters, clamp to cap. */
export function sanitizeIssueTitle(rawTitle: unknown, issueNumber: number): string {
  const text = typeof rawTitle === "string" ? rawTitle : "";
  // Strip control chars (\x00-\x1F, \x7F) but preserve regular whitespace
  const stripped = text.replace(/[\x00-\x1F\x7F]+/g, " ").trim();
  const safeTitle = stripped.length > 0 ? stripped : `Issue #${issueNumber}`;
  const prefix = issueNumber > 0 ? `[#${issueNumber}] ` : "";
  const full = `${prefix}${safeTitle}`;

  if (full.length <= MAX_ISSUE_TASK_TITLE) {
    return full;
  }
  return `${full.slice(0, MAX_ISSUE_TASK_TITLE - 1)}…`;
}

/** Infer Task kind ("bug" | "feature" | "task") from issue labels. */
export function inferTaskKind(labels: readonly unknown[]): "bug" | "feature" | "task" {
  if (!Array.isArray(labels)) return "bug";
  const normalized = labels
    .filter((l): l is string => typeof l === "string")
    .map((l) => l.toLowerCase().trim());

  if (
    normalized.some((l) =>
      ["feature", "enhancement", "proposal", "feat", "request"].some((k) => l.includes(k)),
    )
  ) {
    return "feature";
  }

  if (
    normalized.some((l) =>
      ["doc", "docs", "documentation", "chore", "task", "refactor", "maintenance"].some((k) =>
        l.includes(k),
      ),
    )
  ) {
    return "task";
  }

  // Default to bug for issues
  return "bug";
}

/** Label words that name a priority on the board's scale (0 Urgent … 3 Low). */
const LABEL_PRIORITIES: Readonly<Record<string, Priority>> = Object.assign(Object.create(null), {
  p0: 0, critical: 0, blocker: 0, urgent: 0,
  p1: 1, high: 1, important: 1,
  p2: 2, medium: 2, normal: 2,
  p3: 3, low: 3, minor: 3, trivial: 3,
});

/** Namespaces a tracker puts before the word: `priority:high`, `prio/critical`. */
const LABEL_NAMESPACES: ReadonlySet<string> = new Set(["priority", "prio", "pri", "severity", "sev"]);

/** The priority one label names, or null: `P1`, `high`, `priority: high`, `prio/critical`, `p0: outage`. */
function labelPriority(label: string): Priority | null {
  const pieces = label.split(/\s*[:/]\s*/).filter(Boolean);
  if (pieces.length === 0) return null;
  const word = pieces.length === 1 || !LABEL_NAMESPACES.has(pieces[0]) ? pieces[0] : pieces[1];
  return word in LABEL_PRIORITIES ? LABEL_PRIORITIES[word] : null;
}

/**
 * Infer priority (0 Urgent … 3 Low) from issue labels. With several priority
 * labels the most urgent wins; with none, the default (Normal).
 */
export function inferTaskPriority(labels: readonly unknown[]): Priority {
  if (!Array.isArray(labels)) return DEFAULT_PRIORITY;
  let best: Priority = 3;
  let found = false;
  for (const label of labels) {
    if (typeof label !== "string") continue;
    const priority = labelPriority(label.toLowerCase().trim());
    if (priority === null) continue;
    found = true;
    if (priority < best) best = priority;
  }
  return found ? best : DEFAULT_PRIORITY;
}

/** Infer severity string ("critical" | "high" | null) from labels. */
export function inferTaskSeverity(labels: readonly unknown[]): string | null {
  if (!Array.isArray(labels)) return null;
  const normalized = labels
    .filter((l): l is string => typeof l === "string")
    .map((l) => l.toLowerCase().trim());

  if (normalized.some((l) => ["critical", "sev0", "sev1", "blocker"].includes(l))) {
    return "critical";
  }
  if (normalized.some((l) => ["sev2", "major", "high-severity"].includes(l))) {
    return "high";
  }
  return null;
}

/** Sanitize, bound, deduplicate and decorate labels for workbench. */
export function sanitizeIssueLabels(
  labels: readonly unknown[],
  issueNumber: number,
  extraLabels: readonly string[] = [],
): string[] {
  const result = new Set<string>();
  result.add("github-issue");
  if (issueNumber > 0) {
    result.add(`issue-${issueNumber}`);
  }

  const candidateStrings = [
    ...(Array.isArray(labels) ? labels : []),
    ...(Array.isArray(extraLabels) ? extraLabels : []),
  ];

  for (const raw of candidateStrings) {
    if (typeof raw !== "string") continue;
    const clean = raw
      .replace(/[\x00-\x1F\x7F]+/g, " ")
      .trim()
      .toLowerCase();
    if (!clean) continue;
    const bounded = clean.slice(0, MAX_LABEL_LENGTH).trim();
    if (!bounded) continue;
    result.add(bounded);
    if (result.size >= MAX_ISSUE_TASK_LABELS) break;
  }

  return Array.from(result).slice(0, MAX_ISSUE_TASK_LABELS);
}

/** Sanitize issue body Markdown while preserving newlines and tabs. */
export function sanitizeIssueBody(rawBody: unknown): string {
  if (typeof rawBody !== "string") return "";
  return rawBody
    .replace(/\r\n?/g, "\n")
    .replace(/[\x00-\x08\x0B\x0C\x0E-\x1F\x7F]+/g, " ")
    .trim();
}

function normalizeIssueState(state: string | undefined): "open" | "closed" {
  return typeof state === "string" && state.trim().toLowerCase() === "closed" ? "closed" : "open";
}

function buildIssueSnapshot(detail: GitHubIssueDetail): IssueSnapshot {
  return {
    title: detail.title,
    body: sanitizeIssueBody(detail.body),
    state: normalizeIssueState(detail.state),
    labels: Array.isArray(detail.labels) ? [...detail.labels] : [],
    updated_at: detail.updated_at?.trim() ? detail.updated_at.trim() : null,
  };
}

function mergeHydratedIssue(
  issue: IssueInfo,
  detail: GitHubIssueDetail,
): IssueInfo & { body: string } {
  return {
    ...issue,
    number: detail.number || issue.number,
    title: detail.title || issue.title,
    state: detail.state || issue.state,
    url: detail.url || issue.url,
    labels: detail.labels.length > 0 ? detail.labels : issue.labels,
    updated_at: detail.updated_at || issue.updated_at,
    body: sanitizeIssueBody(detail.body),
  };
}

async function mapWithConcurrency<T, R>(
  items: readonly T[],
  limit: number,
  worker: (item: T, index: number) => Promise<R>,
): Promise<R[]> {
  const results = new Array<R>(items.length);
  if (items.length === 0) return results;
  let nextIndex = 0;
  const workerCount = Math.min(Math.max(1, limit), items.length);
  await Promise.all(
    Array.from({ length: workerCount }, async () => {
      while (nextIndex < items.length) {
        const index = nextIndex;
        nextIndex += 1;
        results[index] = await worker(items[index], index);
      }
    }),
  );
  return results;
}

/** Build structured agent-ready markdown description bounded to 64 KB. */
export function formatAgentDescription(
  issue: Partial<IssueInfo> & { body?: string | null },
  guidance?: string,
): string {
  const num = typeof issue.number === "number" && !Number.isNaN(issue.number) ? issue.number : 0;
  const title = typeof issue.title === "string" ? issue.title.trim() : "";
  const author = typeof issue.author === "string" && issue.author.trim() ? issue.author.trim() : "unknown";
  const url = typeof issue.url === "string" && issue.url.trim() ? issue.url.trim() : "";
  const state = typeof issue.state === "string" && issue.state.trim() ? issue.state.trim() : "open";
  const updated = typeof issue.updated_at === "string" && issue.updated_at.trim() ? issue.updated_at.trim() : "";
  const labels = Array.isArray(issue.labels)
    ? issue.labels.filter((l): l is string => typeof l === "string").join(", ")
    : "";
  const body = sanitizeIssueBody(issue.body);

  const sections: string[] = [];

  sections.push(`## GitHub Issue #${num}: ${title}`);
  sections.push("");
  sections.push(`- **Issue URL**: ${url || "N/A"}`);
  sections.push(`- **Reported by**: ${author ? `@${author}` : "unknown"}`);
  sections.push(`- **State**: ${state}`);
  if (labels) sections.push(`- **GitHub Labels**: ${labels}`);
  if (updated) sections.push(`- **Last Updated**: ${updated}`);
  sections.push("");
  sections.push("---");
  sections.push("");
  if (body) {
    sections.push("### Issue Description");
    sections.push("");
    sections.push(body);
    sections.push("");
  }
  sections.push("### Context & Objective");
  sections.push(
    `This task was imported from GitHub issue #${num} via Remote's issue import so autonomous coding agents can resolve it.`,
  );

  if (guidance?.trim()) {
    sections.push("");
    sections.push("### Additional Instructions");
    sections.push(guidance.trim());
  }

  // How an agent should work is not written into the task. Every brief opens
  // with the store's agent guidance (dc-store `AGENT_GUIDANCE`), which every
  // lane delivers; a second, narrower copy stored here would age separately
  // and be read as part of the issue.

  const rawMarkdown = sections.join("\n");
  const encoder = new TextEncoder();
  const bytes = encoder.encode(rawMarkdown);

  if (bytes.length <= MAX_ISSUE_TASK_DESCRIPTION_BYTES) {
    return rawMarkdown;
  }

  // Bound to safe size
  const notice = "\n\n… [Description truncated to fit 64 KB storage limit]";
  const noticeBytes = encoder.encode(notice).length;
  const targetBytes = MAX_ISSUE_TASK_DESCRIPTION_BYTES - noticeBytes;

  const decoder = new TextDecoder("utf-8");
  return `${decoder.decode(bytes.slice(0, targetBytes))}${notice}`;
}

/** Formulate default acceptance criteria for an issue task. */
export function formatAcceptanceCriteria(issue: Partial<IssueInfo>): string[] {
  const num = typeof issue.number === "number" && !Number.isNaN(issue.number) ? issue.number : 0;
  const rawTitle = typeof issue.title === "string" ? issue.title : "";
  const cleanTitle = rawTitle.replace(/[\x00-\x1F\x7F]+/g, " ").trim();
  const criteria1 = cleanTitle
    ? `Resolve GitHub issue #${num}: ${cleanTitle}`.slice(0, 300).trim()
    : `Resolve GitHub issue #${num}`;
  return [
    criteria1,
    "Verify fix with automated test suite ensuring no regressions",
  ];
}

/** Check if a TaskCard matches a GitHub issue number by title or label. */
export function isIssueInTask(
  card: Pick<TaskCard, "title" | "labels">,
  issueNumber: number,
): boolean {
  if (!card || issueNumber <= 0) return false;
  if (card.labels && Array.isArray(card.labels)) {
    if (
      card.labels.includes(`issue-${issueNumber}`) ||
      card.labels.includes(`#${issueNumber}`)
    ) {
      return true;
    }
  }
  if (typeof card.title === "string") {
    // Match only if the issue number appears as the primary issue identifier
    // at the beginning of the title (e.g. "[#42] Fix...", "#42: Fix...", "#42 - Fix...", "[Issue #42] Fix...")
    // This strictly prevents false-positive collisions with cross-references
    // (e.g. "[#100] Fix bug referencing #42" must NOT match issue 42).
    const trimmed = card.title.trim();
    const pattern = new RegExp(
      `^(?:\\[#${issueNumber}\\]|#${issueNumber}(?::|\\s|-|\\]|\\b)|\\[issue\\s*#${issueNumber}\\])`,
      "i",
    );
    if (pattern.test(trimmed)) return true;
  }
  return false;
}

/**
 * The label that links a task to GitHub issue `issueNumber`.
 *
 * Filing a task as an issue writes this label back onto the task, and
 * `isIssueInTask` reads it, so a task pushed to GitHub is never imported back
 * from that issue as a second task. One spelling, owned here, for both sides.
 */
export function issueLinkLabel(issueNumber: number): string {
  return `issue-${issueNumber}`;
}

/**
 * The GitHub issue this task is already linked to, or null.
 *
 * Every candidate is confirmed through `isIssueInTask`, so this can never
 * name an issue the import side would not also treat as this task's.
 */
export function linkedIssueNumber(card: Pick<TaskCard, "title" | "labels">): number | null {
  if (!card) return null;
  const candidates: number[] = [];
  for (const label of Array.isArray(card.labels) ? card.labels : []) {
    const match = typeof label === "string" ? /^(?:issue-|#)(\d{1,9})$/.exec(label) : null;
    if (match) candidates.push(Number(match[1]));
  }
  if (typeof card.title === "string") {
    const match = /^(?:\[#(\d{1,9})\]|#(\d{1,9})|\[issue\s*#(\d{1,9})\])/i.exec(card.title.trim());
    const digits = match?.[1] ?? match?.[2] ?? match?.[3];
    if (digits) candidates.push(Number(digits));
  }
  return candidates.find((n) => n > 0 && isIssueInTask(card, n)) ?? null;
}

/** Find existing task matching issue number. */
export function findTaskForIssue(
  tasks: readonly TaskCard[] | null,
  issueNumber: number,
): TaskCard | undefined {
  if (!Array.isArray(tasks) || issueNumber <= 0) return undefined;
  return tasks.find((t) => isIssueInTask(t, issueNumber));
}

/** Check if issue number exists in task list. */
export function isIssueInTasks(
  tasks: readonly TaskCard[],
  issueNumber: number,
): boolean {
  return findTaskForIssue(tasks, issueNumber) !== undefined;
}

/** Transform an IssueInfo record (optionally hydrated with `body`) into a valid TaskDraft. */
export function issueToTaskDraft(
  issue: IssueInfo & { body?: string | null },
  repositoryId: string,
  options: IssueTaskOptions = {},
): TaskDraft {
  const num = typeof issue?.number === "number" && !Number.isNaN(issue.number) ? issue.number : 0;
  const title = sanitizeIssueTitle(issue?.title, num);
  const labels = sanitizeIssueLabels(issue?.labels ?? [], num, options.extraLabels);
  const kind = options.kind || inferTaskKind(issue?.labels ?? []);
  const priority =
    typeof options.priority === "number"
      ? Math.max(0, Math.min(3, Math.floor(options.priority)))
      : inferTaskPriority(issue?.labels ?? []);
  const severity = inferTaskSeverity(issue?.labels ?? []);
  const description = formatAgentDescription(issue, options.guidance);
  const acceptance_criteria = formatAcceptanceCriteria(issue);

  return {
    title,
    kind,
    status: options.status || "backlog",
    priority,
    severity,
    owner: null,
    due_at: null,
    labels,
    repository_ids: repositoryId ? [repositoryId] : [],
    primary_repository_id: repositoryId || "",
    home_workspace_id: options.homeWorkspaceId ?? null,
    position: 0,
    description,
    acceptance_criteria,
    ...freshTaskFields(),
  };
}

/**
 * Creates a workbench Task from a GitHub issue, hydrating the full issue body
 * on demand via `github_sync.fetch_issue`, registering the repository if
 * needed, and linking the task via `github_sync.link` with `last_seen`.
 */
export async function createTaskFromIssue(
  issue: IssueInfo,
  repoPath: string,
  options: IssueTaskOptions = {},
): Promise<Task> {
  if (!repoPath || !repoPath.trim()) {
    throw new Error("Couldn't create the task: the repository path isn't available.");
  }
  if (!issue || typeof issue.number !== "number" || issue.number <= 0) {
    throw new Error("Couldn't create the task: the issue information is invalid or missing.");
  }

  const fetchIssue = options.fetchIssue ?? fetchGitHubIssue;
  const linkIssue = options.linkIssue ?? linkGitHubIssue;

  // 1. Hydrate full IssueDetail (including body) on demand via `view_issue`.
  const hydrated = await bounded(
    fetchIssue({
      repo_path: repoPath,
      issue_number: issue.number,
    }),
  );

  // 2. Register or resolve repository in SQLite workbench store
  const repo = await bounded(registerRepository(repoPath));
  if (!repo || !repo.id) {
    throw new Error("Couldn't register the repository in the workbench store.");
  }

  // 3. Build draft with hydrated body and persist new task
  const merged = mergeHydratedIssue(issue, hydrated.issue);
  const draft = issueToTaskDraft(merged, repo.id, options);

  const taskId = newID();
  const writeBody = taskWrite(taskId, 0, draft);
  const saved = await bounded(putTask(writeBody));

  // 4. Register two-way sync link with hydrated `last_seen` snapshot
  await bounded(
    linkIssue({
      task_id: saved.id,
      repo_slug: hydrated.repo_slug,
      issue_number: hydrated.issue.number,
      issue_url: hydrated.issue.url || issue.url || undefined,
      outbound_opt_in: false,
      last_seen: buildIssueSnapshot(hydrated.issue),
    }),
  );

  return saved;
}

/** Why an import was refused before it wrote anything. */
export const TASK_CATALOG_UNREAD_MESSAGE =
  "The existing task list has not been read (it is still loading or failed to load), so issues cannot be checked against it. Refresh the tasks and try again.";

/**
 * Batch create workbench tasks from multiple GitHub issues, skipping any
 * issues that already have a corresponding task.
 *
 * Hydrates each issue's full body on demand with bounded concurrency (at most
 * 4 concurrent `gh` calls). If hydration fails for an issue, that issue is
 * reported in `result.errors` instead of silently saving a bodyless task.
 *
 * `existingTasks` is the catalog as it was actually read: `null` means it was
 * not (still loading, or the read failed), and the import refuses. An empty
 * array is a real, empty catalog. Treating an unread catalog as empty made
 * "Add all issues" re-create every task that already existed.
 */
export async function batchCreateTasksFromIssues(
  issues: readonly IssueInfo[],
  repoPath: string,
  existingTasks: readonly TaskCard[] | null,
  options: IssueTaskOptions = {},
): Promise<BatchCreateResult> {
  if (!repoPath || !repoPath.trim()) {
    throw new Error("Couldn't create the tasks: the repository path is missing.");
  }
  if (existingTasks === null) throw new Error(TASK_CATALOG_UNREAD_MESSAGE);

  const result: BatchCreateResult = {
    created: [],
    skipped: 0,
    errors: [],
  };

  if (!Array.isArray(issues) || issues.length === 0) {
    return result;
  }

  // Register repository once for the batch
  const repo = await bounded(registerRepository(repoPath));
  if (!repo || !repo.id) {
    throw new Error("Couldn't register the repository in the workbench store.");
  }

  const fetchIssue = options.fetchIssue ?? fetchGitHubIssue;
  const linkIssue = options.linkIssue ?? linkGitHubIssue;
  const concurrency = Math.max(
    1,
    Math.min(
      MAX_ISSUE_HYDRATION_CONCURRENCY,
      Math.floor(options.concurrency ?? MAX_ISSUE_HYDRATION_CONCURRENCY),
    ),
  );

  // Deduplicate against existing tasks and within the batch before hydrating
  const candidates: IssueInfo[] = [];
  const seenNumbers = new Set<number>();
  for (const issue of issues) {
    if (!issue || typeof issue.number !== "number" || issue.number <= 0) {
      continue;
    }
    if (seenNumbers.has(issue.number) || isIssueInTasks(existingTasks, issue.number)) {
      result.skipped += 1;
      continue;
    }
    seenNumbers.add(issue.number);
    candidates.push(issue);
  }

  if (candidates.length === 0) {
    return result;
  }

  type HydrationOutcome =
    | { ok: true; issue: IssueInfo; hydrated: FetchedGitHubIssue }
    | { ok: false; issue: IssueInfo; error: string };

  // Hydrate bodies on demand with bounded concurrency (<= 4 concurrent `gh` calls)
  const hydratedOutcomes = await mapWithConcurrency<IssueInfo, HydrationOutcome>(
    candidates,
    concurrency,
    async (issue) => {
      try {
        const hydrated = await bounded(
          fetchIssue({
            repo_path: repoPath,
            issue_number: issue.number,
          }),
        );
        return { ok: true, issue, hydrated };
      } catch (cause) {
        return { ok: false, issue, error: explainError(cause) };
      }
    },
  );

  // Persist tasks and register work_issue_sync links in original order
  for (const outcome of hydratedOutcomes) {
    if (!outcome.ok) {
      result.errors.push({
        number: outcome.issue.number,
        title: outcome.issue.title ?? "",
        error: outcome.error,
      });
      continue;
    }

    try {
      const merged = mergeHydratedIssue(outcome.issue, outcome.hydrated.issue);
      const draft = issueToTaskDraft(merged, repo.id, options);
      const taskId = newID();
      const writeBody = taskWrite(taskId, 0, draft);
      const saved = await bounded(putTask(writeBody));

      await bounded(
        linkIssue({
          task_id: saved.id,
          repo_slug: outcome.hydrated.repo_slug,
          issue_number: outcome.hydrated.issue.number,
          issue_url: outcome.hydrated.issue.url || outcome.issue.url || undefined,
          outbound_opt_in: false,
          last_seen: buildIssueSnapshot(outcome.hydrated.issue),
        }),
      );

      result.created.push(saved);
    } catch (cause) {
      result.errors.push({
        number: outcome.issue.number,
        title: outcome.issue.title ?? "",
        error: explainError(cause),
      });
    }
  }

  return result;
}

/**
 * Loads all tasks associated with a repository across all statuses
 * (backlog, ready, in_progress, review, done), paginating until all
 * tasks are retrieved or maxTasks is reached.
 */
export async function listAllRepositoryTasks(
  repositoryId: string,
  maxTasks = 1000,
): Promise<TaskCard[]> {
  if (!repositoryId) return [];
  const all: TaskCard[] = [];
  let cursor: string | undefined = undefined;

  while (all.length < maxTasks) {
    const page = await listTasks(
      { kind: "repository", id: repositoryId },
      undefined,
      "",
      cursor,
      200,
    );
    all.push(...page.items);
    if (!page.has_more || !page.next_cursor || page.items.length === 0) {
      break;
    }
    cursor = page.next_cursor;
  }

  return all.slice(0, maxTasks);
}
