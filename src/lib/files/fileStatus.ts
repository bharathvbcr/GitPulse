// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Working-tree status decorations and dashboard aggregates. Porcelain v1
 * codes are two characters (`XY`); untracked is `??`. Classification is
 * centralized so the explorer pills and the live dashboard cannot drift.
 */

import { ancestorsOf } from "./fileTree";
import type { FileStatusScope } from "./fileQuery";

import type { StatusLike } from "../repos/statusPoll";
export type { StatusLike };

/** `partial` is staged with further edits on top (porcelain `MM`): it is on both sides. */
export type FileChangeKind = "clean" | "staged" | "partial" | "unstaged" | "untracked" | "conflict";

export interface StatusDashboard {
  staged: number;
  unstaged: number;
  untracked: number;
  conflicted: number;
  additions: number;
  deletions: number;
  dirty: number;
  /** Rows carrying a backend warning: their counts may understate (or omit) churn. */
  understated: number;
}

export function isUntrackedStatusCode(code: string): boolean {
  const compact = code.replaceAll(" ", "");
  return compact === "?" || compact === "??";
}

/** Porcelain's index and working-tree columns are independent. */
export function hasUnstagedChanges(status: Pick<StatusLike, "is_staged" | "status_code">): boolean {
  return !status.is_staged || (status.status_code.length === 2
    && status.status_code[1] !== " " && status.status_code[1] !== "?");
}

/** Project an existing record for a side-specific list without duplicating
 * repository-wide status rows or counting the combined churn on both sides. */
export function statusForSide<T extends Pick<StatusLike, "is_staged" | "additions" | "deletions" | "staged_additions" | "staged_deletions" | "unstaged_additions" | "unstaged_deletions">>(status: T, staged: boolean): T {
  return { ...status, is_staged: staged,
    additions: (staged ? status.staged_additions : status.unstaged_additions) ?? status.additions,
    deletions: (staged ? status.staged_deletions : status.unstaged_deletions) ?? status.deletions };
}

/**
 * One key per row of a keyed list, unique by construction. A path's first row
 * keeps the bare path; a repeat gets an occurrence suffix after a NUL, which no
 * path can contain, so it can never collide with another path. A keyed each
 * throws on a duplicate key where an index-keyed one cannot, and this is what
 * keeps a repeated row (a status source that reports one path twice) a repeated
 * row instead of a crashed sidebar.
 */
export function uniqueRowKeys(paths: readonly string[]): string[] {
  const seen = new Map<string, number>();
  return paths.map((path) => {
    const n = seen.get(path) ?? 0;
    seen.set(path, n + 1);
    return n === 0 ? path : `${path}\0${n}`;
  });
}

export function classifyFileChange(status: StatusLike | null | undefined): FileChangeKind {
  if (!status) return "clean";
  if (status.is_conflicted) return "conflict";
  if (isUntrackedStatusCode(status.status_code)) return "untracked";
  if (status.is_staged) return hasUnstagedChanges(status) ? "partial" : "staged";
  return "unstaged";
}

export function statusMatchesScope(status: StatusLike | undefined, scope: FileStatusScope): boolean {
  if (scope === "all") return true;
  if (!status) return false;
  const kind = classifyFileChange(status);
  switch (scope) {
    case "staged":
      return kind === "staged" || kind === "partial";
    case "unstaged":
      return kind !== "conflict" && kind !== "untracked" && hasUnstagedChanges(status);
    case "untracked":
      return kind === "untracked";
    case "conflict":
      return kind === "conflict";
    case "modified":
      return kind !== "conflict" && kind !== "untracked" && hasUnstagedChanges(status);
    default:
      return true;
  }
}

export function summarizeStatuses(statuses: readonly StatusLike[]): StatusDashboard {
  const next: StatusDashboard = {
    staged: 0,
    unstaged: 0,
    untracked: 0,
    conflicted: 0,
    additions: 0,
    deletions: 0,
    dirty: statuses.length,
    understated: 0,
  };
  for (const status of statuses) {
    const kind = classifyFileChange(status);
    if (kind === "conflict") next.conflicted += 1;
    else if (kind === "untracked") next.untracked += 1;
    else {
      if (status.is_staged) next.staged += 1;
      if (hasUnstagedChanges(status)) next.unstaged += 1;
    }
    next.additions += status.additions || 0;
    next.deletions += status.deletions || 0;
    if ((status.warnings?.length ?? 0) > 0) next.understated += 1;
  }
  return next;
}

/**
 * Tooltip for one row's churn when the backend flagged it, `undefined` when it
 * did not. A flagged count must not render like a verified one: the backend
 * leaves an uncounted file (past the untracked budget, unreadable, too large)
 * at 0 and says why here, so "+0 -0" alone would read as "no change".
 */
export function understatedChurnTitle(
  status: Pick<StatusLike, "warnings">,
): string | undefined {
  const warnings = status.warnings ?? [];
  return warnings.length > 0
    ? `Line counts may understate this file — ${warnings.join("; ")}`
    : undefined;
}

/** Tooltip for a total that includes flagged rows, `undefined` when none are. */
export function understatedTotalTitle(summary: Pick<StatusDashboard, "understated">): string | undefined {
  const n = summary.understated;
  return n > 0
    ? `Total added / deleted lines across all changed files — at least this much: ${n} file${n === 1 ? "" : "s"} couldn't be fully counted`
    : undefined;
}

/** Fingerprint including codes and churn — dashboard "last synced" key. */
export function statusLiveKey(statuses: readonly StatusLike[]): string {
  if (statuses.length === 0) return "";
  return statuses
    .map(
      (status) =>
        `${status.path}\t${status.status_code}\t${Number(status.is_staged)}\t${Number(status.is_conflicted)}\t${status.additions}\t${status.deletions}`,
    )
    .sort()
    .join("\n");
}

/** Sorted unique status paths — listing reload key, not churn numbers. */
export function statusPathKey(statuses: readonly Pick<StatusLike, "path">[]): string {
  if (statuses.length === 0) return "";
  const paths = statuses.map((status) => status.path);
  paths.sort();
  return paths.join("\n");
}

/**
 * How many dirty descendants each directory holds. Walking the ancestors is
 * the same pass the membership set needed, so counting is free and lets a
 * collapsed directory say how much it is hiding instead of only that it hides
 * something.
 */
export function dirtyAncestorCounts(statusPaths: readonly string[]): Map<string, number> {
  const counts = new Map<string, number>();
  for (const path of statusPaths) {
    for (const ancestor of ancestorsOf(path)) {
      counts.set(ancestor, (counts.get(ancestor) ?? 0) + 1);
    }
  }
  return counts;
}

export function mergeListedAndStatusPaths(
  listed: readonly string[],
  statusPaths: readonly string[],
): readonly string[] {
  // `listed` itself when nothing is added: the tree downstream is rebuilt
  // only when this array's identity changes, so a copy here would rebuild it
  // on every publish.
  if (statusPaths.length === 0) return listed;
  const seen = new Set(listed);
  const extra: string[] = [];
  for (const path of statusPaths) {
    if (seen.has(path)) continue;
    seen.add(path);
    extra.push(path);
  }
  if (extra.length === 0) return listed;
  return listed.concat(extra);
}

/**
 * Canonical badge styling for working-tree change kinds.
 * Centralized so FileTreePanel, FileViewer, and LivePulseDashboard cannot drift.
 */
export function statusBadgeClass(kind: FileChangeKind): string {
  switch (kind) {
    case "conflict":
      return "bg-danger/15 text-danger";
    case "staged":
      return "bg-ok/15 text-ok";
    case "untracked":
      return "bg-info/15 text-info";
    case "partial":
    case "unstaged":
      return "bg-warn/15 text-warn";
    default:
      return "";
  }
}

/**
 * Short (single character / code) or full label for working-tree change kinds.
 */
export function statusBadgeLabel(kind: FileChangeKind, full = false): string {
  if (full) {
    switch (kind) {
      case "conflict":
        return "Conflict";
      case "staged":
        return "Staged";
      case "partial":
        return "Staged, more edits";
      case "untracked":
        return "Untracked";
      case "unstaged":
        return "Modified";
      default:
        return "";
    }
  }
  switch (kind) {
    case "conflict":
      return "!C";
    case "staged":
      return "S";
    case "partial":
      return "S·M";
    case "untracked":
      return "U";
    case "unstaged":
      return "M";
    default:
      return "";
  }
}
