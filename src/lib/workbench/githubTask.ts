/**
 * Pull-request and failed-CI-run workbench task creation, deduplication, and
 * remote review thread helpers.
 *
 * Mirrors `issueTask.ts`: every PR or failed workflow run gets a deterministic
 * link label (`pr-<number>` / `ci-run-<id>`) and title prefix so duplicate
 * imports are prevented automatically, while all untrusted remote text (review
 * comments, diff hunks, CI logs) is framed with `UNTRUSTED_CI_LOG_BEGIN` /
 * `UNTRUSTED_CI_LOG_END` and bounded under the 64 KB task description cap.
 */

import {
  freshTaskFields,
  newID,
  putTask,
  registerRepository,
  taskWrite,
  type Task,
  type TaskCard,
  type TaskDraft,
  type TaskStatus,
} from "./client";
import { bounded, MAX_TASK_LABELS } from "./taskActions";
import { DEFAULT_PRIORITY } from "./taskPriority";
import { AGENT_MESSAGE_MAX_BYTES } from "./sendToAgent";
import { safeText } from "../terminal/agentPromptText";
import type {
  PrReviewThread,
  PullRequestDetail,
  PullRequestInfo,
  WorkflowRunDiagnostics,
  WorkflowRunInfo,
} from "../github/types";
import {
  frameUntrustedBlock,
  UNTRUSTED_CI_LOG_BEGIN,
  UNTRUSTED_CI_LOG_END,
  type ReviewComment,
  type ReviewCommentSide,
} from "../diff/reviewComments";
import type { UnifiedFileDiff } from "../diff/unifiedPatch";

export const MAX_GITHUB_TASK_TITLE = 300;
export const MAX_GITHUB_TASK_DESCRIPTION_BYTES = 65_536;

export interface GitHubTaskOptions {
  status?: TaskStatus;
  priority?: number;
  extraLabels?: readonly string[];
  homeWorkspaceId?: string | null;
}

function clampUtf8(text: string, maxBytes: number, notice: string): string {
  const encoder = new TextEncoder();
  const bytes = encoder.encode(text);
  if (bytes.length <= maxBytes) return text;
  const noticeBytes = encoder.encode(notice).length;
  const targetBytes = Math.max(0, maxBytes - noticeBytes);
  const decoder = new TextDecoder("utf-8");
  return `${decoder.decode(bytes.slice(0, targetBytes))}${notice}`;
}

function cleanTitle(raw: string, fallback: string, prefix: string): string {
  const stripped = raw.replace(/[\x00-\x1F\x7F]+/g, " ").trim();
  const base = stripped.length > 0 ? stripped : fallback;
  const full = `${prefix}${base}`;
  if (full.length <= MAX_GITHUB_TASK_TITLE) return full;
  return `${full.slice(0, MAX_GITHUB_TASK_TITLE - 1)}…`;
}

// ---------------------------------------------------------------------------
// Remote GraphQL review threads -> ReviewComment & hunk anchoring
// ---------------------------------------------------------------------------

/** Converts GraphQL `PrReviewThread` nodes into merged `ReviewComment` records. */
export function remoteThreadsToReviewComments(
  threads: readonly PrReviewThread[],
  scopeKey: string,
  options: { unresolvedOnly?: boolean } = {},
): ReviewComment[] {
  const out: ReviewComment[] = [];
  for (const thread of threads) {
    if (options.unresolvedOnly && thread.is_resolved) continue;
    const first = thread.comments[0];
    if (!first) continue;
    const side: ReviewCommentSide = thread.diff_side === "LEFT" ? "old" : "new";
    const resolvedLine = thread.line ?? thread.original_line ?? 0;
    const resolvedStart = thread.start_line ?? thread.original_start_line ?? resolvedLine;
    const startLine = Math.max(0, Math.min(resolvedStart || resolvedLine, resolvedLine || resolvedStart));
    const endLine = Math.max(startLine, resolvedLine);
    const createdAt = Date.parse(first.created_at) || 0;
    const replySummary =
      thread.comments.length > 1
        ? thread.comments.map((c) => `@${c.author || "reviewer"}: ${c.body}`).join("\n\n")
        : first.body;

    out.push({
      id: `remote:${thread.id || first.id}`,
      scopeKey,
      filePath: thread.path,
      startLine,
      endLine,
      side,
      snippet: first.diff_hunk,
      note: replySummary,
      createdAt,
      source: "remote",
      threadId: thread.id,
      author: first.author,
      isResolved: thread.is_resolved,
      isOutdated: thread.is_outdated || thread.line === null,
      url: first.url,
      diffHunk: first.diff_hunk,
      threadComments: thread.comments.map((c) => ({
        id: c.id,
        author: c.author,
        body: c.body,
        createdAt: c.created_at,
        url: c.url,
      })),
    });
  }
  return out;
}

/**
 * Checks whether a review comment anchors onto any rendered line in `files`.
 *
 * Remote `RIGHT`-side (`new`) comments can anchor on added lines OR unchanged
 * context lines (`newLine`), and `LEFT`-side (`old`) comments can anchor on
 * deleted lines OR context lines (`oldLine`). Outdated threads whose line is
 * missing or no longer present in the patch return `false` so `UnifiedPatchView`
 * renders them in the outdated-hunk fallback section instead of dropping them.
 */
export function commentMatchesRenderedDiff(
  comment: ReviewComment,
  files: readonly UnifiedFileDiff[],
): boolean {
  if (comment.startLine <= 0) return false;
  if (comment.isOutdated && comment.source === "remote") return false;
  const file = files.find((f) => f.path === comment.filePath || f.oldPath === comment.filePath);
  if (!file || file.binary || file.hunks.length === 0) return false;

  for (const hunk of file.hunks) {
    for (const line of hunk.lines) {
      if (line.kind === "meta") continue;
      if (line.kind === "del") {
        const n = line.oldLine ?? 0;
        if (comment.side === "old" && n >= comment.startLine && n <= comment.endLine) return true;
      } else if (line.kind === "add") {
        const n = line.newLine ?? 0;
        if (comment.side === "new" && n >= comment.startLine && n <= comment.endLine) return true;
      } else {
        // Context line: matches ctx, or remote old/new on matching line number.
        const newNum = line.newLine ?? 0;
        const oldNum = line.oldLine ?? 0;
        if (comment.side === "ctx") {
          const n = newNum || oldNum;
          if (n >= comment.startLine && n <= comment.endLine) return true;
        } else if (comment.side === "new" && newNum >= comment.startLine && newNum <= comment.endLine) {
          return true;
        } else if (comment.side === "old" && oldNum >= comment.startLine && oldNum <= comment.endLine) {
          return true;
        }
      }
    }
  }
  return false;
}

/** Splits comments into those anchored on rendered diff lines vs outdated/unanchored fallback. */
export function partitionCommentsForDiff(
  comments: readonly ReviewComment[],
  files: readonly UnifiedFileDiff[],
): { anchored: ReviewComment[]; unanchored: ReviewComment[] } {
  const anchored: ReviewComment[] = [];
  const unanchored: ReviewComment[] = [];
  for (const c of comments) {
    if (commentMatchesRenderedDiff(c, files)) anchored.push(c);
    else unanchored.push(c);
  }
  return { anchored, unanchored };
}

// ---------------------------------------------------------------------------
// Pull Request -> Workbench Task & Agent Handoff
// ---------------------------------------------------------------------------

/** Canonical deduplication label linking a workbench task to a GitHub PR. */
export function prLinkLabel(prNumber: number): string {
  return `pr-${prNumber}`;
}

/** True when `card` is already linked to GitHub PR `prNumber`. */
export function isPrInTask(
  card: Pick<TaskCard, "title" | "labels">,
  prNumber: number,
): boolean {
  if (!card || prNumber <= 0) return false;
  if (Array.isArray(card.labels) && card.labels.includes(prLinkLabel(prNumber))) {
    return true;
  }
  if (typeof card.title === "string") {
    const trimmed = card.title.trim();
    const pattern = new RegExp(`^\\[pr\\s*#${prNumber}\\]`, "i");
    if (pattern.test(trimmed)) return true;
  }
  return false;
}

/** Finds an existing workbench task linked to `prNumber`. */
export function findTaskForPr(
  tasks: readonly TaskCard[] | null,
  prNumber: number,
): TaskCard | undefined {
  if (!Array.isArray(tasks) || prNumber <= 0) return undefined;
  return tasks.find((t) => isPrInTask(t, prNumber));
}

/** Builds a bounded workbench `TaskDraft` from a PR and optional selected review comments. */
export function prToTaskDraft(
  pr: Pick<PullRequestInfo | PullRequestDetail, "number" | "title" | "url" | "head_ref" | "base_ref" | "ci_status">,
  repositoryId: string,
  selectedComments: readonly ReviewComment[] = [],
  options: GitHubTaskOptions = {},
): TaskDraft {
  const num = pr.number;
  const title = cleanTitle(pr.title ?? "", `PR #${num}`, `[PR #${num}] `);
  const labelSet = new Set<string>(["github-pr", prLinkLabel(num)]);
  if (pr.ci_status === "failure") labelSet.add("ci-failure");
  for (const extra of options.extraLabels ?? []) {
    const clean = extra.replace(/[\x00-\x1F\x7F]+/g, " ").trim().toLowerCase();
    if (clean) labelSet.add(clean.slice(0, 64));
  }
  const labels = Array.from(labelSet).slice(0, MAX_TASK_LABELS);

  const sections: string[] = [
    `## GitHub Pull Request #${num}: ${safeText(pr.title || "")}`,
    "",
    `- **PR URL**: ${pr.url || "N/A"}`,
    `- **Branches**: \`${safeText(pr.head_ref)}\` → \`${safeText(pr.base_ref)}\``,
    `- **CI Status**: ${safeText(pr.ci_status || "unknown")}`,
    "",
    "---",
    "",
    "### Context & Objective",
    `Address review feedback and blockers on GitHub pull request #${num}.`,
  ];

  if (selectedComments.length > 0) {
    sections.push("", `### Selected Review Feedback (${selectedComments.length})`);
    const rawFeedback = selectedComments
      .map((c, idx) => {
        const loc = c.endLine > c.startLine ? `${c.filePath}:${c.startLine}-${c.endLine}` : `${c.filePath}:${c.startLine}`;
        const author = c.author ? ` (@${c.author})` : "";
        const flags = [c.isOutdated ? "outdated" : "", c.isResolved ? "resolved" : ""].filter(Boolean).join(", ");
        const header = `${idx + 1}. ${loc}${author}${flags ? ` [${flags}]` : ""}`;
        const hunk = c.diffHunk ? `\n\`\`\`diff\n${c.diffHunk}\n\`\`\`` : "";
        return `${header}${hunk}\n${c.note}`;
      })
      .join("\n\n");
    sections.push(frameUntrustedBlock(rawFeedback));
  }

  const description = clampUtf8(
    sections.join("\n"),
    MAX_GITHUB_TASK_DESCRIPTION_BYTES,
    "\n\n… [Description truncated to fit 64 KB storage limit]",
  );

  const acceptance_criteria = [
    selectedComments.length > 0
      ? `Address all ${selectedComments.length} selected review comment${selectedComments.length === 1 ? "" : "s"} on PR #${num}`
      : `Resolve review feedback and blockers on PR #${num}`,
    "Verify changes with automated tests and ensure CI checks pass",
  ];

  return {
    title,
    kind: "task",
    status: options.status ?? "backlog",
    priority:
      typeof options.priority === "number"
        ? Math.max(0, Math.min(3, Math.floor(options.priority)))
        : pr.ci_status === "failure"
          ? 1
          : DEFAULT_PRIORITY,
    severity: null,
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

/** Creates a deduplicated workbench `Task` for a GitHub pull request. */
export async function createTaskFromPr(
  pr: Pick<PullRequestInfo | PullRequestDetail, "number" | "title" | "url" | "head_ref" | "base_ref" | "ci_status">,
  repoPath: string,
  existingTasks: readonly TaskCard[] | null,
  selectedComments: readonly ReviewComment[] = [],
  options: GitHubTaskOptions = {},
): Promise<{ task: Task; existed: boolean }> {
  if (!repoPath?.trim()) {
    throw new Error("Couldn't create the task: the repository path isn't available.");
  }
  if (!pr || pr.number <= 0) {
    throw new Error("Couldn't create the task: pull request information is invalid.");
  }
  if (existingTasks === null) {
    throw new Error("The existing task list has not been read yet. Refresh tasks and try again.");
  }
  const existing = findTaskForPr(existingTasks, pr.number);
  if (existing) {
    return { task: existing as Task, existed: true };
  }
  const repo = await bounded(registerRepository(repoPath));
  if (!repo?.id) {
    throw new Error("Couldn't register the repository in the workbench store.");
  }
  const draft = prToTaskDraft(pr, repo.id, selectedComments, options);
  const saved = await bounded(putTask(taskWrite(newID(), 0, draft)));
  return { task: saved, existed: false };
}

/** Formats a PR summary + optional review comments into a bounded agent prompt. */
export function formatPrPromptForAgent(
  pr: Pick<PullRequestInfo | PullRequestDetail, "number" | "title" | "head_ref" | "base_ref" | "ci_status" | "url">,
  comments: readonly ReviewComment[] = [],
): string {
  const lines = [
    `Please review and address PR #${pr.number}: ${safeText(pr.title || "")}`,
    `Branch: ${safeText(pr.head_ref)} → ${safeText(pr.base_ref)} · CI: ${safeText(pr.ci_status || "unknown")}`,
    pr.url ? `URL: ${safeText(pr.url)}` : "",
  ].filter(Boolean);

  if (comments.length > 0) {
    const raw = comments
      .map((c, idx) => {
        const loc = c.endLine > c.startLine ? `${c.filePath}:${c.startLine}-${c.endLine}` : `${c.filePath}:${c.startLine}`;
        return `${idx + 1}. ${loc}${c.author ? ` (@${c.author})` : ""}\n${c.note}`;
      })
      .join("\n\n");
    lines.push("", frameUntrustedBlock(raw));
  }

  return clampUtf8(lines.join("\n"), AGENT_MESSAGE_MAX_BYTES, "\n… [truncated]");
}

// ---------------------------------------------------------------------------
// Failed CI Workflow Run -> Workbench Task & Agent Handoff
// ---------------------------------------------------------------------------

/** Canonical deduplication label linking a workbench task to a GitHub Actions run ID. */
export function runLinkLabel(runId: number): string {
  return `ci-run-${runId}`;
}

/** True when `card` is already linked to workflow run `runId`. */
export function isRunInTask(
  card: Pick<TaskCard, "title" | "labels">,
  runId: number,
): boolean {
  if (!card || runId <= 0) return false;
  if (Array.isArray(card.labels) && card.labels.includes(runLinkLabel(runId))) {
    return true;
  }
  if (typeof card.title === "string") {
    const trimmed = card.title.trim();
    const pattern = new RegExp(`^\\[ci\\s*#${runId}\\]`, "i");
    if (pattern.test(trimmed)) return true;
  }
  return false;
}

/** Finds an existing workbench task linked to `runId`. */
export function findTaskForRun(
  tasks: readonly TaskCard[] | null,
  runId: number,
): TaskCard | undefined {
  if (!Array.isArray(tasks) || runId <= 0) return undefined;
  return tasks.find((t) => isRunInTask(t, runId));
}

function ensureFramedSnippet(diagnostics: WorkflowRunDiagnostics | null | undefined): string {
  const framed = diagnostics?.log_snippet?.framed_text?.trim();
  if (!framed) return "";
  if (framed.startsWith(UNTRUSTED_CI_LOG_BEGIN) && framed.endsWith(UNTRUSTED_CI_LOG_END)) {
    return framed;
  }
  return frameUntrustedBlock(framed);
}

/** Builds a bounded workbench `TaskDraft` from a failed CI run and optional diagnostics. */
export function runToTaskDraft(
  run: Pick<WorkflowRunInfo, "id" | "name" | "title" | "head_branch" | "head_sha" | "url" | "conclusion">,
  repositoryId: string,
  diagnostics?: WorkflowRunDiagnostics | null,
  options: GitHubTaskOptions = {},
): TaskDraft {
  const id = run.id;
  const labelTitle = run.title || run.name || `Workflow run ${id}`;
  const title = cleanTitle(labelTitle, `Workflow run ${id}`, `[CI #${id}] `);

  const labelSet = new Set<string>(["github-ci", "ci-failure", runLinkLabel(id)]);
  for (const extra of options.extraLabels ?? []) {
    const clean = extra.replace(/[\x00-\x1F\x7F]+/g, " ").trim().toLowerCase();
    if (clean) labelSet.add(clean.slice(0, 64));
  }
  const labels = Array.from(labelSet).slice(0, MAX_TASK_LABELS);

  const failedJobs = (diagnostics?.jobs ?? []).filter((j) =>
    ["failure", "timed_out", "startup_failure", "action_required"].includes(
      (j.conclusion || "").toLowerCase(),
    ),
  );

  const sections: string[] = [
    `## Failed CI Run #${id}: ${safeText(labelTitle)}`,
    "",
    `- **Workflow**: ${safeText(run.name || labelTitle)}`,
    run.head_branch ? `- **Branch**: \`${safeText(run.head_branch)}\`` : "",
    run.head_sha ? `- **Commit**: \`${safeText(run.head_sha.slice(0, 12))}\`` : "",
    `- **Conclusion**: ${safeText(run.conclusion || "failure")}`,
    `- **Run URL**: ${run.url || "N/A"}`,
    "",
    "---",
    "",
    "### Context & Objective",
    `Investigate and fix the failing GitHub Actions workflow run #${id}.`,
  ].filter((line) => line !== "");

  if (failedJobs.length > 0) {
    sections.push("", "### Failing Jobs");
    for (const job of failedJobs) {
      const steps = job.failed_steps.length > 0 ? ` (failed steps: ${job.failed_steps.join(", ")})` : "";
      sections.push(`- **${safeText(job.name)}**: ${safeText(job.conclusion)}${safeText(steps)}`);
    }
  }

  const framedLog = ensureFramedSnippet(diagnostics);
  if (framedLog) {
    sections.push("", "### Failing Log Snippet (Redacted & Untrusted)", framedLog);
  }

  const description = clampUtf8(
    sections.join("\n"),
    MAX_GITHUB_TASK_DESCRIPTION_BYTES,
    "\n\n… [Description truncated to fit 64 KB storage limit]",
  );

  const acceptance_criteria = [
    failedJobs.length > 0
      ? `Fix failing CI job${failedJobs.length === 1 ? "" : "s"} (${failedJobs.map((j) => j.name).slice(0, 3).join(", ")}) for run #${id}`
      : `Fix failing GitHub Actions workflow "${safeText(run.name || labelTitle)}" (run #${id})`,
    "Re-run affected checks locally and verify no regressions",
  ];

  return {
    title,
    kind: "bug",
    status: options.status ?? "backlog",
    priority:
      typeof options.priority === "number"
        ? Math.max(0, Math.min(3, Math.floor(options.priority)))
        : 1,
    severity: "high",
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

/** Creates a deduplicated workbench `Task` for a failed GitHub Actions workflow run. */
export async function createTaskFromRun(
  run: Pick<WorkflowRunInfo, "id" | "name" | "title" | "head_branch" | "head_sha" | "url" | "conclusion">,
  repoPath: string,
  existingTasks: readonly TaskCard[] | null,
  diagnostics?: WorkflowRunDiagnostics | null,
  options: GitHubTaskOptions = {},
): Promise<{ task: Task; existed: boolean }> {
  if (!repoPath?.trim()) {
    throw new Error("Couldn't create the task: the repository path isn't available.");
  }
  if (!run || run.id <= 0) {
    throw new Error("Couldn't create the task: workflow run information is invalid.");
  }
  if (existingTasks === null) {
    throw new Error("The existing task list has not been read yet. Refresh tasks and try again.");
  }
  const existing = findTaskForRun(existingTasks, run.id);
  if (existing) {
    return { task: existing as Task, existed: true };
  }
  const repo = await bounded(registerRepository(repoPath));
  if (!repo?.id) {
    throw new Error("Couldn't register the repository in the workbench store.");
  }
  const draft = runToTaskDraft(run, repo.id, diagnostics, options);
  const saved = await bounded(putTask(taskWrite(newID(), 0, draft)));
  return { task: saved, existed: false };
}

/** Formats a failed workflow run + redacted log snippet into a bounded agent prompt. */
export function formatRunPromptForAgent(
  run: Pick<WorkflowRunInfo, "id" | "name" | "title" | "head_branch" | "head_sha" | "url" | "conclusion">,
  diagnostics?: WorkflowRunDiagnostics | null,
): string {
  const failedJobs = (diagnostics?.jobs ?? []).filter((j) =>
    ["failure", "timed_out", "startup_failure", "action_required"].includes(
      (j.conclusion || "").toLowerCase(),
    ),
  );
  const lines = [
    `Please investigate and fix failed GitHub Actions run #${run.id}: ${safeText(run.title || run.name)}`,
    `Workflow: ${safeText(run.name)}${run.head_branch ? ` · Branch: ${safeText(run.head_branch)}` : ""}${run.head_sha ? ` · SHA: ${safeText(run.head_sha.slice(0, 12))}` : ""}`,
    run.url ? `URL: ${safeText(run.url)}` : "",
  ].filter(Boolean);

  if (failedJobs.length > 0) {
    lines.push(
      "",
      "Failing jobs:",
      ...failedJobs.map((j) => {
        const steps = j.failed_steps.length > 0 ? ` — failed steps: ${j.failed_steps.join(", ")}` : "";
        return `- ${safeText(j.name)} (${safeText(j.conclusion)})${safeText(steps)}`;
      }),
    );
  }

  const framedLog = ensureFramedSnippet(diagnostics);
  if (framedLog) {
    lines.push("", "Failing log snippet (untrusted CI output):", framedLog);
  }

  return clampUtf8(lines.join("\n"), AGENT_MESSAGE_MAX_BYTES, "\n… [truncated]");
}
