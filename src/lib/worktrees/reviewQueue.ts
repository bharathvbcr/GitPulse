/**
 * Pure helpers for the WorktreesPanel Multi-Worktree Review Queue Stepper
 * (`[l` / `]l` across dirty worktrees) and Land Queue batch merge selection.
 */

import type { WorktreeInfo } from "../branches/types";
import type { WorktreeMergeBatchLane } from "../workbench/attemptWorktree";
import { squashesByDefault } from "../workbench/attemptBranch";

/** Worktrees with uncommitted changes, in stable listing order. */
export function dirtyReviewQueue(worktrees: readonly WorktreeInfo[]): WorktreeInfo[] {
  return worktrees.filter((wt) => (wt.dirty_files ?? 0) > 0);
}

/**
 * Steps to the next or previous dirty worktree relative to `currentPath`,
 * wrapping cleanly across the queue.
 */
export function stepReviewQueue(
  queue: readonly WorktreeInfo[],
  currentPath: string | null,
  delta: 1 | -1,
): WorktreeInfo | null {
  if (queue.length === 0) return null;
  const idx = currentPath ? queue.findIndex((wt) => wt.path === currentPath) : -1;
  if (idx < 0) {
    return delta === 1 ? queue[0] : queue[queue.length - 1];
  }
  const nextIdx = (idx + delta + queue.length) % queue.length;
  return queue[nextIdx] ?? null;
}

/**
 * Linked worktrees eligible for batch landing via `cmd_worktree_merge_batch`:
 * non-main, non-bare, checked out on a named branch, not locked, and clean.
 */
export function eligibleLandWorktrees(worktrees: readonly WorktreeInfo[]): WorktreeInfo[] {
  return worktrees.filter(
    (wt) =>
      !wt.is_main &&
      !wt.is_bare &&
      !wt.is_locked &&
      Boolean(wt.branch) &&
      wt.dirty_files === 0,
  );
}

export function buildBatchMergeLanes(
  worktrees: readonly WorktreeInfo[],
  selectedPaths: ReadonlySet<string>,
  options: { squashOverride?: boolean | null; verifyInScratch?: boolean } = {},
): WorktreeMergeBatchLane[] {
  const out: WorktreeMergeBatchLane[] = [];
  for (const wt of worktrees) {
    if (!selectedPaths.has(wt.path) || !wt.branch || wt.is_main) continue;
    out.push({
      worktree_path: wt.path,
      branch: wt.branch,
      source_oid: wt.head || null,
      squash:
        options.squashOverride !== undefined && options.squashOverride !== null
          ? options.squashOverride
          : squashesByDefault(wt.branch),
      commit_message: null,
      hot_files: null,
      verify_in_scratch: options.verifyInScratch ?? false,
    });
  }
  return out;
}

const RESERVED_WORKTREE_SEGMENT = /^(.*)[/\\]\.gitpulse[/\\]worktrees(?:[/\\].*)?$/i;

function detectPathSeparator(path: string): "/" | "\\" {
  const lastBackslash = path.lastIndexOf("\\");
  const lastSlash = path.lastIndexOf("/");
  return lastBackslash > lastSlash ? "\\" : "/";
}

function stripTrailingSeparators(path: string): string {
  // Keep POSIX root "/" or Windows drive root like "C:\" intact.
  if (path === "/" || /^[a-zA-Z]:[\\/]$/.test(path)) return path;
  return path.replace(/[\\/]+$/, "");
}

function splitParentAndName(path: string): { parent: string; name: string; sep: "/" | "\\" } | null {
  const cleaned = stripTrailingSeparators(path.trim());
  if (!cleaned) return null;
  const sep = detectPathSeparator(cleaned);
  const idx = Math.max(cleaned.lastIndexOf("/"), cleaned.lastIndexOf("\\"));
  if (idx < 0) return null;
  const name = cleaned.slice(idx + 1);
  if (!name) return null;
  const parent = idx === 0 ? "/" : /^[a-zA-Z]:$/.test(cleaned.slice(0, idx)) ? `${cleaned.slice(0, idx)}${sep}` : cleaned.slice(0, idx);
  return { parent, name, sep };
}

function sanitizeBranchSlug(branch: string | null | undefined): string {
  const raw = (branch ?? "").trim();
  if (!raw) return "worktree";
  const slug = raw
    .replace(/[^a-zA-Z0-9._-]+/g, "-")
    .replace(/-+/g, "-")
    .replace(/^[.-]+|[.-]+$/g, "");
  return slug || "worktree";
}

function joinWithSeparator(parent: string, leaf: string, sep: "/" | "\\"): string {
  if (parent === "/" || /^[a-zA-Z]:[\\/]$/.test(parent)) {
    return `${parent}${leaf}`;
  }
  return `${stripTrailingSeparators(parent)}${sep}${leaf}`;
}

/**
 * Builds a default sibling folder path for a new linked worktree from the
 * active repository path and optional branch name.
 *
 * Never places the suggested path inside `.gitpulse/worktrees/` (which
 * `cmd_add_worktree` reserves for task provisioning), even if the active
 * checkout itself lives under that directory or `parentOverride` points there.
 */
export function suggestSiblingWorktreePath(
  repoPath: string | null | undefined,
  branch?: string | null,
  parentOverride?: string | null,
): string {
  if (!repoPath || !repoPath.trim()) return "";
  const trimmedRepo = stripTrailingSeparators(repoPath.trim());
  const reservedRepoMatch = trimmedRepo.match(RESERVED_WORKTREE_SEGMENT);
  const effectiveRepo = reservedRepoMatch?.[1] ? stripTrailingSeparators(reservedRepoMatch[1]) : trimmedRepo;
  const parts = splitParentAndName(effectiveRepo);
  if (!parts) return "";

  const slug = sanitizeBranchSlug(branch);
  const folderName = `${parts.name}-${slug}`;

  const rawOverride = parentOverride?.trim() ?? "";
  if (rawOverride) {
    const cleanedOverride = stripTrailingSeparators(rawOverride);
    const reservedOverrideMatch = cleanedOverride.match(RESERVED_WORKTREE_SEGMENT);
    if (!reservedOverrideMatch) {
      const overrideSep = detectPathSeparator(cleanedOverride);
      return joinWithSeparator(cleanedOverride, folderName, overrideSep);
    }
  }

  return joinWithSeparator(parts.parent, folderName, parts.sep);
}

