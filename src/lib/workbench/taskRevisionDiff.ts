// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** What one saved revision of a task changed from the one before it, field by field. */
import { STATUS_LABELS, type LockableField, type Task } from "./client";
import { dueLabel } from "./taskDue";
import { PRIORITY_LABELS } from "./taskPriority";

/** `gap` stands for unchanged lines left out; its text says how many. */
export interface RevisionLine { kind: "same" | "add" | "remove" | "gap"; text: string }
export interface RevisionFieldChange { field: string; label: string; lines: RevisionLine[] }

/** Above this many cells the line match is skipped: the changed block is shown as removed, then added. */
const MAX_MATCH_CELLS = 40_000;
/** Unchanged lines kept on each side of a change. */
const CONTEXT = 2;
/** The sheet's Keep switches: what Manvi may not rewrite. */
const KEPT_LABELS: Record<LockableField, string> = { title: "Title", description: "Description", acceptance_criteria: "Acceptance criteria" };
/** Lines drawn for one field. A log can be a megabyte. */
const MAX_LINES = 200;

/** Every line of both sides, unchanged ones included, in reading order. */
export function diffLines(before: readonly string[], after: readonly string[]): RevisionLine[] {
  // The shared start and end first: most edits touch a few lines, and a log only grows at its end.
  let start = 0;
  while (start < before.length && start < after.length && before[start] === after[start]) start++;
  let end = 0;
  while (end < before.length - start && end < after.length - start && before[before.length - 1 - end] === after[after.length - 1 - end]) end++;
  const a = before.slice(start, before.length - end), b = after.slice(start, after.length - end);
  const as = (kind: RevisionLine["kind"]) => (text: string): RevisionLine => ({ kind, text });
  const middle: RevisionLine[] = [];
  let i = 0, j = 0;
  if (a.length * b.length <= MAX_MATCH_CELLS) {
    // Longest common subsequence, from the end so the walk below reads forwards.
    const common = Array.from({ length: a.length + 1 }, () => new Array<number>(b.length + 1).fill(0));
    for (let x = a.length - 1; x >= 0; x--) {
      for (let y = b.length - 1; y >= 0; y--) common[x][y] = a[x] === b[y] ? common[x + 1][y + 1] + 1 : Math.max(common[x + 1][y], common[x][y + 1]);
    }
    while (i < a.length && j < b.length) {
      if (a[i] === b[j]) { middle.push(as("same")(a[i])); i++; j++; }
      else if (common[i + 1][j] >= common[i][j + 1]) middle.push(as("remove")(a[i++]));
      else middle.push(as("add")(b[j++]));
    }
  }
  return [
    ...before.slice(0, start).map(as("same")),
    ...middle, ...a.slice(i).map(as("remove")), ...b.slice(j).map(as("add")),
    ...before.slice(before.length - end).map(as("same")),
  ];
}

/** The changed lines with a little of what surrounds them, bounded. */
function condensed(lines: readonly RevisionLine[]): RevisionLine[] {
  const near = new Uint8Array(lines.length);
  lines.forEach((line, at) => {
    if (line.kind !== "same") near.fill(1, Math.max(0, at - CONTEXT), at + CONTEXT + 1);
  });
  const out: RevisionLine[] = [];
  for (let at = 0; at < lines.length;) {
    if (out.length >= MAX_LINES) {
      out.push({ kind: "gap", text: `${lines.length - at} more lines not shown` });
      break;
    }
    if (near[at]) { out.push(lines[at++]); continue; }
    const from = at;
    while (at < lines.length && !near[at]) at++;
    out.push({ kind: "gap", text: at - from === 1 ? "1 unchanged line" : `${at - from} unchanged lines` });
  }
  return out;
}

const split = (text: string) => (text ? text.split("\n") : []);

/**
 * `names` gives the names of the repositories and workspaces the board knows;
 * one it does not know is shown by its id. What is not a field (its place in a
 * column, a delete or restore) is not listed, so a revision can change none of these.
 */
export function diffTaskRevisions(older: Task, newer: Task, names: ReadonlyMap<string, string> = new Map()): RevisionFieldChange[] {
  const named = (id: string) => names.get(id) ?? id;
  const fields: [field: string, label: string, read: (task: Task) => string[]][] = [
    ["title", "Title", (task) => [task.title]],
    ["status", "Status", (task) => [STATUS_LABELS[task.status]]],
    ["archived", "Archived", (task) => [task.archived ? "In the archive" : "On the board"]],
    ["priority", "Priority", (task) => [PRIORITY_LABELS[task.priority] ?? String(task.priority)]],
    ["severity", "Severity", (task) => split(task.severity ?? "")],
    ["kind", "Type", (task) => [task.kind]],
    ["owner", "Owner", (task) => split(task.owner ?? "")],
    ["due_at", "Due date", (task) => (task.due_at === null ? [] : [dueLabel(task.due_at)])],
    ["description", "Description", (task) => split(task.description)],
    ["acceptance_criteria", "Acceptance criteria", (task) => task.acceptance_criteria],
    ["checklist", "Checklist", (task) => task.checklist.map((item) => `[${item.done ? "x" : " "}] ${item.text}`)],
    ["labels", "Labels", (task) => task.labels],
    ["repository_ids", "Repositories", (task) => task.repository_ids.map((id) => (id === task.primary_repository_id ? `${named(id)} (primary)` : named(id)))],
    ["home_workspace_id", "Home workspace", (task) => (task.home_workspace_id ? [named(task.home_workspace_id)] : [])],
    ["links", "Links", (task) => task.links.map((link) => `${link.kind.replaceAll("_", " ")}: ${link.item_id}`)],
    ["locked_fields", "Kept as written", (task) => (task.locked_fields ?? []).map((field) => KEPT_LABELS[field])],
    ["logs", "Logs", (task) => split(task.logs ?? "")],
  ];
  return fields.flatMap(([field, label, read]) => {
    const lines = diffLines(read(older), read(newer));
    return lines.some((line) => line.kind !== "same") ? [{ field, label, lines: condensed(lines) }] : [];
  });
}
