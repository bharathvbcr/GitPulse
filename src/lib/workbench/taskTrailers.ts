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

/**
 * Extracts a linked GitHub issue number from core `Task` labels (`issue-42`, `#42`)
 * or title prefix (`[#42]`, `#42`, `[issue #42]`). Kept self-contained with zero
 * runtime imports so `CommitComposer` does not pull `issueTask.ts` into the main bundle.
 */
export function extractLinkedIssueNumber(task: Partial<Task> | null | undefined): number | null {
  if (!task) return null;
  if (Array.isArray(task.labels)) {
    for (const label of task.labels) {
      const m = typeof label === "string" ? /^(?:issue-|#)(\d{1,9})$/.exec(label) : null;
      if (m) {
        const n = Number(m[1]);
        if (Number.isInteger(n) && n > 0) return n;
      }
    }
  }
  if (typeof task.title === "string") {
    const m = /^(?:\[#(\d{1,9})\]|#(\d{1,9})|\[issue\s*#(\d{1,9})\])/i.exec(task.title.trim());
    const digits = m?.[1] ?? m?.[2] ?? m?.[3];
    if (digits) {
      const n = Number(digits);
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

/**
 * Linear-time check for whether the final paragraph of a commit message is a
 * git trailer block (`Key: value` on every line). Avoids catastrophic regex
 * backtracking on arbitrary commit message bodies.
 */
function hasTrailingTrailerBlock(body: string): boolean {
  const sepIdx = body.lastIndexOf("\n\n");
  if (sepIdx === -1) return false;
  const tail = body.slice(sepIdx + 2);
  const lines = tail.split("\n");
  return lines.length > 0 && lines.every((line) => /^[A-Za-z-]+:\s+\S/.test(line));
}

export function appendTaskTrailers(
  commitText: string,
  opts: { taskId: string; issueNumber?: number | null },
): string {
  let body = commitText.trimEnd();
  if (!body) return "";
  const taskId = opts.taskId.trim();
  if (!taskId) return body;
  const taskTrailer = `Task: ${taskId}`;
  const missing: string[] = [];

  // Reconcile any existing `Task:` trailer so amending in a worktree bound to a
  // different task never leaves conflicting `Task:` lines in the same commit.
  if (/^Task:\s*.+$/m.test(body)) {
    body = body.replace(/^Task:\s*.+$/m, taskTrailer);
  } else {
    missing.push(taskTrailer);
  }

  if (typeof opts.issueNumber === "number" && Number.isInteger(opts.issueNumber) && opts.issueNumber > 0) {
    const fixesTrailer = `Fixes #${opts.issueNumber}`;
    if (!new RegExp(`^Fixes\\s+#${opts.issueNumber}\\b`, "m").test(body)) {
      missing.push(fixesTrailer);
    }
  }
  if (missing.length === 0) return body;
  const separator = hasTrailingTrailerBlock(body) ? "\n" : "\n\n";
  return `${body}${separator}${missing.join("\n")}`;
}
