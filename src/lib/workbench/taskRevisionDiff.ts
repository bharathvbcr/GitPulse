import { STATUS_LABELS, type Task } from "./client";
import { PRIORITY_LABELS } from "./taskPriority";

export type DiffLineKind = "same" | "add" | "remove";

export interface DiffLine {
  kind: DiffLineKind;
  text: string;
}

export type FieldDiffKind = "added" | "removed" | "modified";

export interface TaskFieldDiff {
  field: string;
  label: string;
  kind: FieldDiffKind;
  lines: DiffLine[];
}

function formatPriority(priority: number): string {
  return PRIORITY_LABELS[priority] ?? String(priority);
}

function formatStatus(status: Task["status"]): string {
  return STATUS_LABELS[status] ?? status;
}

function formatDue(dueAt: number | null): string {
  if (dueAt === null) return "";
  return new Date(dueAt).toISOString().slice(0, 10);
}

/**
 * Simple LCS line diff for short lists (acceptance criteria, descriptions,
 * labels, logs) so unchanged lines remain visible as context while added and
 * removed lines stand out cleanly.
 */
export function diffLines(before: readonly string[], after: readonly string[]): DiffLine[] {
  const m = before.length;
  const n = after.length;
  // Cap DP table for very large log blobs to stay fast on the UI thread.
  if (m * n > 40_000) {
    const out: DiffLine[] = [];
    for (const line of before) out.push({ kind: "remove", text: line });
    for (const line of after) out.push({ kind: "add", text: line });
    return out;
  }

  const dp: number[][] = Array.from({ length: m + 1 }, () => new Array<number>(n + 1).fill(0));
  for (let i = m - 1; i >= 0; i--) {
    for (let j = n - 1; j >= 0; j--) {
      if (before[i] === after[j]) dp[i][j] = dp[i + 1][j + 1] + 1;
      else dp[i][j] = Math.max(dp[i + 1][j], dp[i][j + 1]);
    }
  }

  const result: DiffLine[] = [];
  let i = 0;
  let j = 0;
  while (i < m && j < n) {
    if (before[i] === after[j]) {
      result.push({ kind: "same", text: before[i] });
      i++;
      j++;
    } else if (dp[i + 1][j] >= dp[i][j + 1]) {
      result.push({ kind: "remove", text: before[i] });
      i++;
    } else {
      result.push({ kind: "add", text: after[j] });
      j++;
    }
  }
  while (i < m) {
    result.push({ kind: "remove", text: before[i++] });
  }
  while (j < n) {
    result.push({ kind: "add", text: after[j++] });
  }
  return result;
}

function scalarDiff(field: string, label: string, before: string, after: string): TaskFieldDiff | null {
  if (before === after) return null;
  const lines: DiffLine[] = [];
  if (before) lines.push({ kind: "remove", text: before });
  if (after) lines.push({ kind: "add", text: after });
  const kind: FieldDiffKind = !before ? "added" : !after ? "removed" : "modified";
  return { field, label, kind, lines };
}

function listDiff(
  field: string,
  label: string,
  before: readonly string[],
  after: readonly string[],
): TaskFieldDiff | null {
  if (before.length === after.length && before.every((v, idx) => v === after[idx])) return null;
  const lines = diffLines(before, after);
  const kind: FieldDiffKind = before.length === 0 ? "added" : after.length === 0 ? "removed" : "modified";
  return { field, label, kind, lines };
}

function textBlockDiff(field: string, label: string, before: string, after: string): TaskFieldDiff | null {
  if (before === after) return null;
  const beforeLines = before ? before.split("\n") : [];
  const afterLines = after ? after.split("\n") : [];
  const lines = diffLines(beforeLines, afterLines);
  const kind: FieldDiffKind = !before ? "added" : !after ? "removed" : "modified";
  return { field, label, kind, lines };
}

/**
 * Computes field-by-field differences between two saved revisions of a task
 * (`older` -> `newer`).
 */
export function diffTaskRevisions(
  older: Task,
  newer: Task,
  repoNames: ReadonlyMap<string, string> = new Map(),
): TaskFieldDiff[] {
  const diffs: Array<TaskFieldDiff | null> = [
    scalarDiff("title", "Title", older.title, newer.title),
    scalarDiff("status", "Status", formatStatus(older.status), formatStatus(newer.status)),
    scalarDiff("priority", "Priority", formatPriority(older.priority), formatPriority(newer.priority)),
    scalarDiff("severity", "Severity", older.severity ?? "", newer.severity ?? ""),
    scalarDiff("kind", "Type", older.kind, newer.kind),
    scalarDiff("owner", "Owner", older.owner ?? "", newer.owner ?? ""),
    scalarDiff("due_at", "Due date", formatDue(older.due_at), formatDue(newer.due_at)),
    textBlockDiff("description", "Description", older.description, newer.description),
    listDiff(
      "acceptance_criteria",
      "Acceptance criteria",
      older.acceptance_criteria.map((c, idx) => `${idx + 1}. ${c}`),
      newer.acceptance_criteria.map((c, idx) => `${idx + 1}. ${c}`),
    ),
    listDiff("labels", "Labels", older.labels, newer.labels),
    listDiff(
      "repository_ids",
      "Repositories",
      older.repository_ids.map((id) => repoNames.get(id) ?? id),
      newer.repository_ids.map((id) => repoNames.get(id) ?? id),
    ),
    textBlockDiff("logs", "Logs", older.logs ?? "", newer.logs ?? ""),
  ];

  return diffs.filter((entry): entry is TaskFieldDiff => entry !== null);
}
