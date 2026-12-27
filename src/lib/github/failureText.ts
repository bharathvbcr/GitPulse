// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** What a failed check, or a pull request's open review threads, say, as plain text. Unframed: see `untrustedText.ts`. */
import type { CheckRunLogsReport, PullRequestCheckRun, PullRequestReviewThread } from "./types";
import { outsideLine } from "./untrustedText";

/** "CI / build": the workflow, then the check. */
export function checkName(check: Pick<PullRequestCheckRun, "name" | "workflow_name">): string {
  return [check.workflow_name, check.name].map((part) => outsideLine(part, 200)).filter(Boolean).join(" / ") || "(unnamed)";
}

/** The failed steps with their error lines, then the end of the job log; empty when GitHub returned neither. */
export function checkFailureText(report: Pick<CheckRunLogsReport, "failed_steps" | "log_tail"> | null | undefined): string {
  if (!report) return "";
  const steps = report.failed_steps.map((step) => [`Step failed: ${step.name}`, ...step.error_lines].join("\n"));
  const log = report.log_tail.trim();
  return [...(log ? [`End of the job log:\n${log}`] : []), ...steps].join("\n\n");
}

/** The threads somebody still has to act on. */
export function openReviewThreads(threads: readonly PullRequestReviewThread[]): PullRequestReviewThread[] {
  return threads.filter((thread) => !thread.is_resolved && thread.comments.length > 0);
}

/** One review thread: where it is, then every comment with its author. */
export function reviewThreadText(thread: PullRequestReviewThread, ordinal: number): string {
  const line = thread.line ?? thread.original_line;
  const where = `${thread.path}${line ? `:${thread.start_line && thread.start_line < line ? `${thread.start_line}-` : ""}${line}` : ""}`;
  const comments = thread.comments.map(
    (comment) => `${comment.author || "ghost"}: ${comment.body.trim()}${comment.body_truncated ? " [longer on GitHub]" : ""}`,
  );
  if (thread.comments_truncated) comments.push("[more replies on GitHub]");
  return [`${ordinal}. ${where}${thread.is_outdated ? " (outdated)" : ""}`, ...comments].join("\n");
}
