/**
 * Working-tree status decorations and dashboard aggregates. Porcelain v1
 * codes are two characters (`XY`); untracked is `??`. Classification is
 * centralized so the explorer pills and the live dashboard cannot drift.
 */

import { ancestorsOf, type FileRow } from "./fileTree";
import type { FileStatusScope } from "./fileQuery";

import type { StatusLike } from "../repos/statusPoll";
export type { StatusLike };

export type FileChangeKind = "clean" | "staged" | "unstaged" | "untracked" | "conflict";

export interface StatusDashboard {
  staged: number;
  unstaged: number;
  untracked: number;
  conflicted: number;
  additions: number;
  deletions: number;
  dirty: number;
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
  if (status.is_staged) return "staged";
  return "unstaged";
}

export function statusMatchesScope(status: StatusLike | undefined, scope: FileStatusScope): boolean {
  if (scope === "all") return true;
  if (!status) return false;
  const kind = classifyFileChange(status);
  switch (scope) {
    case "staged":
      return kind === "staged";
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
  }
  return next;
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

/**
 * Sorted unique status paths — listing reload key, not churn numbers.
 * Joined with NUL (`\0`) because filenames on POSIX can contain newlines
 * whereas no filesystem path can contain a NUL byte.
 */
export function statusPathKey(statuses: readonly Pick<StatusLike, "path">[]): string {
  if (statuses.length === 0) return "";
  const paths = statuses.map((status) => status.path);
  paths.sort();
  return paths.join("\0");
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

const EMPTY_EXTRA_PATHS: readonly string[] = [];

/**
 * Extracts status-only paths from a `statusPathKey` membership string that are
 * absent from the cached repository listing set. Returns a shared empty array
 * when nothing is missing so downstream overlays keep reference identity.
 */
export function extraPathsFromMembership(
  statusMembership: string,
  listedSet: ReadonlySet<string>,
): readonly string[] {
  if (!statusMembership) return EMPTY_EXTRA_PATHS;
  const extra: string[] = [];
  let prev = "";
  for (const path of statusMembership.split("\0")) {
    if (!path || path === prev || listedSet.has(path)) continue;
    prev = path;
    extra.push(path);
  }
  return extra.length === 0 ? EMPTY_EXTRA_PATHS : extra;
}

/**
 * Partitions flat file rows into dirty and clean buckets and sorts only the
 * dirty rows by `status_code.localeCompare`, avoiding O(N log N) comparisons
 * across tens of thousands of clean files. Produces the exact same order as
 * `[...fileRows].sort((a, b) => (statusMap.get(a.path)?.status_code || "zz").localeCompare(...))`.
 */
export function sortFileRowsByStatus(
  fileRows: readonly FileRow[],
  statusMap: ReadonlyMap<string, Pick<StatusLike, "status_code">>,
): FileRow[] {
  if (statusMap.size === 0) return fileRows.slice();
  const dirtyBefore: FileRow[] = [];
  const cleanOrTie: FileRow[] = [];
  const dirtyAfter: FileRow[] = [];
  for (const row of fileRows) {
    const status = statusMap.get(row.path);
    if (!status || !status.status_code) {
      cleanOrTie.push(row);
      continue;
    }
    const cmp = status.status_code.localeCompare("zz");
    if (cmp < 0) dirtyBefore.push(row);
    else if (cmp > 0) dirtyAfter.push(row);
    else cleanOrTie.push(row);
  }
  if (dirtyBefore.length > 1) {
    dirtyBefore.sort((a, b) =>
      (statusMap.get(a.path)?.status_code || "zz").localeCompare(
        statusMap.get(b.path)?.status_code || "zz",
      ),
    );
  }
  if (dirtyAfter.length > 1) {
    dirtyAfter.sort((a, b) =>
      (statusMap.get(a.path)?.status_code || "zz").localeCompare(
        statusMap.get(b.path)?.status_code || "zz",
      ),
    );
  }
  if (dirtyBefore.length === 0 && dirtyAfter.length === 0) return cleanOrTie;
  if (dirtyAfter.length === 0) return dirtyBefore.concat(cleanOrTie);
  return dirtyBefore.concat(cleanOrTie, dirtyAfter);
}

/**
 * Partitions flat file rows so only rows with non-zero churn are sorted
 * descending by `additions + deletions`, preserving the existing relative
 * order of all zero-churn / clean rows without sorting them.
 */
export function sortFileRowsByChurn(
  fileRows: readonly FileRow[],
  statusMap: ReadonlyMap<string, Pick<StatusLike, "additions" | "deletions">>,
): FileRow[] {
  if (statusMap.size === 0) return fileRows.slice();
  const positive: FileRow[] = [];
  const zero: FileRow[] = [];
  const negative: FileRow[] = [];
  for (const row of fileRows) {
    const status = statusMap.get(row.path);
    if (!status) {
      zero.push(row);
      continue;
    }
    const churn = (status.additions || 0) + (status.deletions || 0);
    if (churn > 0) positive.push(row);
    else if (churn < 0) negative.push(row);
    else zero.push(row);
  }
  if (positive.length > 1) {
    positive.sort((a, b) => {
      const stA = statusMap.get(a.path);
      const stB = statusMap.get(b.path);
      const chA = (stA?.additions || 0) + (stA?.deletions || 0);
      const chB = (stB?.additions || 0) + (stB?.deletions || 0);
      return chB - chA;
    });
  }
  if (negative.length > 1) {
    negative.sort((a, b) => {
      const stA = statusMap.get(a.path);
      const stB = statusMap.get(b.path);
      const chA = (stA?.additions || 0) + (stA?.deletions || 0);
      const chB = (stB?.additions || 0) + (stB?.deletions || 0);
      return chB - chA;
    });
  }
  if (positive.length === 0 && negative.length === 0) return zero;
  if (negative.length === 0) return positive.concat(zero);
  return positive.concat(zero, negative);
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
    case "untracked":
      return "U";
    case "unstaged":
      return "M";
    default:
      return "";
  }
}
