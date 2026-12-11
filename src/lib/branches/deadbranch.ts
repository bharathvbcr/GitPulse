import { plural } from "../format";
import { invoke } from "../ipc/invoke";
import type {
  DeadbranchBackupInfo,
  DeadbranchConfig,
  DeadbranchScanPageResult,
  DeadbranchScanResult,
  DeadbranchSeverity,
  StaleBranchInfo,
} from "./types";

export const DEADBRANCH_PAGE_SIZE = 100;

/**
 * Scans a repository for stale branches, ancestry merges, and squash/rebase merges via `git merge-tree`.
 * Returns summary metrics, a `scan_id` for pagination/search, and the first page of matching branches.
 */
export async function deadbranchScan(
  repoPath: string,
  config?: DeadbranchConfig,
  pageSize?: number,
): Promise<DeadbranchScanResult> {
  return invoke<DeadbranchScanResult>("cmd_deadbranch_scan", {
    repoPath,
    config: config ?? null,
    pageSize: pageSize ?? null,
  });
}

/**
 * Fetches a page of branches from an active backend scan session, with optional server-side search.
 */
export async function deadbranchScanPage(
  scanId: string,
  offset: number,
  limit: number,
  query?: string,
): Promise<DeadbranchScanPageResult> {
  const trimmed = query?.trim();
  return invoke<DeadbranchScanPageResult>("cmd_deadbranch_scan_page", {
    scanId,
    offset,
    limit,
    query: trimmed ? trimmed : null,
  });
}

/**
 * Lists available branch backup files for the repository.
 */
export async function deadbranchListBackups(
  repoPath: string,
): Promise<DeadbranchBackupInfo[]> {
  return invoke<DeadbranchBackupInfo[]>("cmd_deadbranch_list_backups", {
    repoPath,
  });
}

/**
 * Formats a human-readable age string from days.
 */
export function formatBranchAge(days: number): string {
  if (days <= 0) return "today";
  if (days === 1) return "1 day ago";
  if (days < 30) return `${days} days ago`;
  const months = Math.floor(days / 30);
  if (months === 1) return "1 month ago";
  if (months < 12) return `${months} months ago`;
  const years = Math.floor(days / 365);
  return years === 1 ? "1 year ago" : `${years} years ago`;
}

/**
 * Returns color classes and labels for severity badges.
 */
export function severityBadge(severity: DeadbranchSeverity): {
  label: string;
  bgClass: string;
  textClass: string;
  borderClass: string;
} {
  switch (severity) {
    case "fresh":
      return {
        label: "Fresh",
        bgClass: "bg-ok/10",
        textClass: "text-ok",
        borderClass: "border-ok/35",
      };
    case "moderate":
      return {
        label: "Moderate",
        bgClass: "bg-warn/10",
        textClass: "text-warn",
        borderClass: "border-warn/35",
      };
    case "stale":
      return {
        label: "Stale",
        bgClass: "bg-danger/10",
        textClass: "text-danger",
        borderClass: "border-danger/35",
      };
  }
}

/**
 * Formats an epoch timestamp into a relative or locale time.
 */
export function formatBackupTimestamp(timestampSec: number): string {
  if (!timestampSec) return "Unknown";
  const date = new Date(timestampSec * 1000);
  return date.toLocaleString(undefined, {
    month: "short",
    day: "numeric",
    year: "numeric",
    hour: "2-digit",
    minute: "2-digit",
  });
}

/**
 * Filters branches based on user search term, age, and merge mode.
 */
/**
 * The branches a fresh scan pre-selects for deletion, as full refs: merged,
 * and neither protected nor in use. A gone upstream never selects a branch on its own — only
 * `is_merged` does, and the backend sets that from ancestry or a tree comparison.
 */
export function preselectMerged(branches: StaleBranchInfo[]): Set<string> {
  const selected = new Set<string>();
  for (const b of branches) {
    if (!b.is_protected && !b.is_current_or_worktree && b.is_merged) {
      selected.add(b.full_ref);
    }
  }
  return selected;
}

/** The success toast: what was deleted, against what was selected. */
export function cleanedToast(deleted: number, selected: number): string {
  if (deleted === selected) return `Cleaned ${plural(deleted, "branch", "branches")}.`;
  return `Cleaned ${deleted} of ${selected} selected ${selected === 1 ? "branch" : "branches"}.`;
}

export function filterStaleBranches(
  branches: StaleBranchInfo[],
  query: string,
  minDays: number,
  mergedOnly: boolean,
  localOnly: boolean,
): StaleBranchInfo[] {
  const q = query.trim().toLowerCase();
  return branches.filter((b) => {
    if (q && !b.name.toLowerCase().includes(q) && !b.last_author.toLowerCase().includes(q)) {
      return false;
    }
    if (b.age_days < minDays && !b.is_merged) {
      return false;
    }
    if (mergedOnly && !b.is_merged) {
      return false;
    }
    if (localOnly && b.is_remote) {
      return false;
    }
    return true;
  });
}
