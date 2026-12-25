// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * A task from a pull request: one failed check, or its open review threads.
 *
 * What GitHub returned was written by whoever can comment or make CI print, so
 * it reaches the description only through `frameUntrusted`. One subject has one
 * task: a second request finds the open one, and nothing is written while the
 * existing tasks can't be read.
 */
import { clipUtf8, pageLine } from "../terminal/agentPromptText";
import { redactDiagnosticText } from "../diagnostics/diagnostics";
import { checkFailureText, openReviewThreads, reviewThreadText } from "../github/failureText";
import type { CheckRunLogsReport, PullRequestCheckRun, PullRequestReviewThread } from "../github/types";
import { frameUntrusted } from "../github/untrustedText";
import { freshTaskFields, newID, putTask, registerRepository, taskWrite, type TaskCard, type TaskDraft } from "./client";
import { listAllRepositoryTasks, MAX_ISSUE_TASK_TITLE } from "./issueTask";
import { bounded } from "./taskActions";
import { DEFAULT_PRIORITY } from "./taskPriority";

/** Of the 64 KiB a description may hold; the rest is this module's own lines. */
export const MAX_OUTSIDE_TEXT_BYTES = 48 * 1024;
/** Where the look for an existing task stops. */
const MAX_TASKS_READ = 5000;

export interface PullRequestRef {
  number: number;
  title: string;
  url: string;
  headRef: string;
  headOid: string;
}

export type PullRequestTaskSubject =
  | { kind: "check"; check: Pick<PullRequestCheckRun, "name" | "workflow_name" | "check_run_id">; logs: CheckRunLogsReport | null }
  | { kind: "threads"; threads: readonly PullRequestReviewThread[]; truncated: boolean };

/** One line of outside text: redacted, no controls, no `@`. */
function line(raw: string, maxChars: number): string {
  return pageLine(redactDiagnosticText(raw), maxChars);
}

function checkLabel(checkRunId: number | null): string | null {
  return checkRunId ? `check-run-${checkRunId}` : null;
}

export function pullRequestTaskTitle(pr: Pick<PullRequestRef, "number">, subject: PullRequestTaskSubject): string {
  if (subject.kind === "threads") return `[PR #${pr.number}] Address the open review threads`;
  const name = [subject.check.workflow_name, subject.check.name].filter(Boolean).map((part) => line(part, 200)).join(" / ");
  return clipUtf8(`[PR #${pr.number}] Fix the failing check ${name || "(unnamed)"}`, MAX_ISSUE_TASK_TITLE, "…").text;
}

/**
 * The task this subject already has. One check run is one failure whatever its
 * task was renamed to or finished as; otherwise an unfinished task for the same
 * check, or for this pull request's threads, is the same work.
 */
export function findPullRequestTask(
  tasks: readonly TaskCard[],
  pr: Pick<PullRequestRef, "number">,
  subject: PullRequestTaskSubject,
): TaskCard | undefined {
  const mine = tasks.filter((task) => task.labels.includes("github-pr") && task.labels.includes(`pr-${pr.number}`));
  const live = mine.filter((task) => task.status !== "done" && !task.archived);
  if (subject.kind === "threads") return live.find((task) => task.labels.includes("review-threads"));
  const run = checkLabel(subject.check.check_run_id);
  const title = pullRequestTaskTitle(pr, subject);
  return (run ? mine.find((task) => task.labels.includes(run)) : undefined)
    ?? live.find((task) => task.labels.includes("ci-failure") && task.title === title);
}

export function pullRequestTaskDraft(pr: PullRequestRef, subject: PullRequestTaskSubject, repositoryId: string): TaskDraft {
  const header = [
    `Pull request #${pr.number}: ${line(pr.title, 300)}`,
    `Branch: ${line(pr.headRef, 255)} at ${line(pr.headOid, 40)}`,
    ...(/^https:\/\/\S{1,500}$/.test(pr.url) ? [pr.url] : []),
  ];
  let framed: string;
  let missing: string;
  let labels: string[];
  if (subject.kind === "check") {
    framed = frameUntrusted(checkFailureText(subject.logs), MAX_OUTSIDE_TEXT_BYTES, "end");
    missing = "The log of this check couldn't be read here. Read it on GitHub.";
    labels = ["github-pr", `pr-${pr.number}`, "ci-failure", checkLabel(subject.check.check_run_id) ?? ""].filter(Boolean);
  } else {
    const open = openReviewThreads(subject.threads);
    framed = frameUntrusted(open.map((thread, index) => reviewThreadText(thread, index + 1)).join("\n\n"), MAX_OUTSIDE_TEXT_BYTES, "start");
    if (subject.truncated) header.push("GitHub has more review threads than are listed here.");
    missing = "The review threads hold no text.";
    labels = ["github-pr", `pr-${pr.number}`, "review-threads"];
  }
  return {
    title: pullRequestTaskTitle(pr, subject),
    kind: subject.kind === "check" ? "bug" : "task",
    status: "backlog",
    priority: DEFAULT_PRIORITY,
    severity: null,
    owner: null,
    due_at: null,
    labels,
    repository_ids: [repositoryId],
    primary_repository_id: repositoryId,
    home_workspace_id: null,
    position: 0,
    description: `${header.join("\n")}\n\n${framed || missing}`,
    acceptance_criteria: [],
    ...freshTaskFields(),
  };
}

/** The subject's task, written once: `created` is false when the board already had it. */
export async function addPullRequestTask(
  repoPath: string,
  pr: PullRequestRef,
  subject: PullRequestTaskSubject,
): Promise<{ task: TaskCard; created: boolean }> {
  if (!repoPath.trim()) throw new Error("Couldn't create the task: the repository path isn't available.");
  const repo = await bounded(registerRepository(repoPath));
  if (!repo?.id) throw new Error("Couldn't register the repository in the workbench store.");
  const tasks = await listAllRepositoryTasks(repo.id, MAX_TASKS_READ);
  const existing = findPullRequestTask(tasks, pr, subject);
  if (existing) return { task: existing, created: false };
  return { task: await bounded(putTask(taskWrite(newID(), 0, pullRequestTaskDraft(pr, subject, repo.id)))), created: true };
}
