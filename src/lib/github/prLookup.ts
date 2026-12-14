/**
 * Branch-to-PR lookup and compact badge formatting for cached pull request reads.
 *
 * Pure helpers shared by BranchList, WorktreesPanel, and ViewBarGlance so every
 * surface agrees on which PR belongs to a branch, what tone its badge wears,
 * and how its staleness age is disclosed in its tooltip.
 */
import type { PullRequestInfo } from "./types";
import type { PullRequestRead } from "./pullRequestReads";
import { formatAge } from "../storage/format";

export type PrBadgeTone = "ok" | "danger" | "warn" | "neutral";

/** True when a PR is open and belongs to this repository's own branches (not a fork). */
export function isLocalOpenPullRequest(pr: PullRequestInfo): boolean {
  if (pr.is_cross_repository || !pr.head_ref) return false;
  const state = pr.state.toUpperCase();
  return state !== "CLOSED" && state !== "MERGED";
}

/**
 * Indexes open, non-fork pull requests by `head_ref` for O(1) per-row lookup
 * inside virtualized branch and worktree lists.
 */
export function openPullRequestsByBranch(
  prs: readonly PullRequestInfo[],
): ReadonlyMap<string, PullRequestInfo> {
  const byBranch = new Map<string, PullRequestInfo>();
  for (const pr of prs) {
    if (!isLocalOpenPullRequest(pr)) continue;
    if (!byBranch.has(pr.head_ref)) byBranch.set(pr.head_ref, pr);
  }
  return byBranch;
}

/** Finds the open non-fork PR whose head is `branch`, or null. */
export function pullRequestForBranch(
  read: PullRequestRead | undefined,
  branch: string | null | undefined,
): PullRequestInfo | null {
  if (!read || !branch) return null;
  return read.prs.find((pr) => pr.head_ref === branch && isLocalOpenPullRequest(pr)) ?? null;
}

/** Semantic tone for a compact PR badge chip. */
export function prBadgeTone(pr: PullRequestInfo): PrBadgeTone {
  const ci = pr.ci_status.toLowerCase();
  if (ci === "failure") return "danger";
  if (pr.review_decision.toUpperCase() === "CHANGES_REQUESTED") return "warn";
  if (ci === "pending") return "warn";
  if (ci === "success") return "ok";
  return "neutral";
}

/** Compact label for a `gp-chip` PR badge. */
export function prBadgeLabel(pr: PullRequestInfo): string {
  return `#${pr.number}`;
}

function ciStatusPhrase(ciStatus: string): string {
  switch (ciStatus.toLowerCase()) {
    case "success":
      return "checks passed";
    case "failure":
      return "checks failing";
    case "pending":
      return "checks running";
    case "none":
      return "no checks";
    default:
      return "checks unknown";
  }
}

function reviewPhrase(decision: string): string | null {
  switch (decision.toUpperCase()) {
    case "APPROVED":
      return "approved";
    case "CHANGES_REQUESTED":
      return "changes requested";
    case "REVIEW_REQUIRED":
      return "review required";
    default:
      return null;
  }
}

/**
 * Full tooltip and accessible description for a PR badge, always carrying the
 * original `readAt` age so persisted ledger snapshots never pose as live data.
 */
export function prBadgeTooltip(pr: PullRequestInfo, readAt: number, now: number = Date.now()): string {
  const kind = pr.is_draft ? "Draft PR" : "PR";
  const parts = [`${kind} #${pr.number}`, ciStatusPhrase(pr.ci_status)];
  const review = reviewPhrase(pr.review_decision);
  if (review) parts.push(review);
  parts.push(`as of ${formatAge(readAt, now)}`);
  return pr.title ? `${parts.join(", ")}: ${pr.title}` : parts.join(", ");
}
