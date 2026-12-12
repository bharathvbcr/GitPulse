/**
 * Pure task branch-name and commit-trailer helpers. Kept apart from
 * `taskShare.ts` (which re-exports them) so the commit composer, which ships
 * in the entry chunk, does not pull the whole task-share client in with it.
 */

import type { Task } from "./client";

export function taskBranchName(taskId: string): string {
  const sanitized = taskId
    .trim()
    .replace(/[^A-Za-z0-9._-]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 80);
  return `task/${sanitized || "work"}`;
}

export function extractLinkedIssueNumber(task: Partial<Task> | null | undefined): number | null {
  const direct = task?.provenance?.issue_number;
  if (typeof direct === "number" && Number.isInteger(direct) && direct > 0) {
    return direct;
  }
  const ext = task?.external_url;
  if (typeof ext === "string") {
    const m = /\/issues\/(\d+)(?:[/?#]|$)/.exec(ext);
    if (m) {
      const n = Number(m[1]);
      if (Number.isInteger(n) && n > 0) return n;
    }
  }
  return null;
}

export function buildTaskTrailers(opts: {
  taskId: string;
  issueNumber?: number | null;
}): string {
  const lines = [`Task: ${opts.taskId.trim()}`];
  if (typeof opts.issueNumber === "number" && Number.isInteger(opts.issueNumber) && opts.issueNumber > 0) {
    lines.push(`Fixes #${opts.issueNumber}`);
  }
  return lines.join("\n");
}

export function appendTaskTrailers(
  commitText: string,
  opts: { taskId: string; issueNumber?: number | null },
): string {
  const body = commitText.trimEnd();
  if (!body) return "";
  const taskId = opts.taskId.trim();
  if (!taskId) return body;
  const missing: string[] = [];
  const taskTrailer = `Task: ${taskId}`;
  if (!new RegExp(`^Task:\\s*${taskId.replace(/[.*+?^${}()|[\]\\]/g, "\\$&")}\\s*$`, "m").test(body)) {
    missing.push(taskTrailer);
  }
  if (typeof opts.issueNumber === "number" && Number.isInteger(opts.issueNumber) && opts.issueNumber > 0) {
    const fixesTrailer = `Fixes #${opts.issueNumber}`;
    if (!new RegExp(`^Fixes\\s+#${opts.issueNumber}\\b`, "m").test(body)) {
      missing.push(fixesTrailer);
    }
  }
  if (missing.length === 0) return body;
  const separator = /\n\n(?:[A-Za-z-]+:\s.+\n?)+$/.test(body) ? "\n" : "\n\n";
  return `${body}${separator}${missing.join("\n")}`;
}
