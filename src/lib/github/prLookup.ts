/**
 * Pure pull-request index, repository summary, and compact badge formatting
 * derived from `pullRequestReads`.
 *
 * Everything here is O(1) lookup or a single pass over cached data — no IPC,
 * no store reads, no timers — so Branches, Worktrees, Fleet, and ViewBarGlance
 * can surface cached PR state without triggering any `cmd_github_context` call.
 */
import type { PullRequestInfo } from "./types";
import type { PullRequestRead } from "./pullRequestReads";
import type { GlanceTone } from "../ui/viewBarGlance";
import { formatAge } from "../storage/format";

/** Per-repository pull request summary for Fleet rows. */
export interface RepoPrSummary {
  readonly open: number;
  readonly failingCi: number;
  readonly changesRequested: number;
  readonly approved: number;
  /** When the underlying `pullRequestReads` entry was recorded (epoch ms). */
  readonly readAt: number;
}

/** Compact badge data for a branch or worktree row's open pull request. */
export interface PrBadgeInfo {
  readonly number: number;
  /** Short tabular text shown beside the PR icon (e.g. `#42`). */
  readonly text: string;
  readonly tone: GlanceTone;
  /** Accessible name and tooltip carrying draft, CI, review, age, and title. */
  readonly label: string;
}

const CI_INFO: Readonly<Record<string, { tone: GlanceTone; words: string }>> = {
  success: { tone: "ok", words: "checks passed" },
  failure: { tone: "danger", words: "checks failing" },
  pending: { tone: "warn", words: "checks running" },
  none: { tone: "neutral", words: "no checks" },
};

const REVIEW_WORDS: Readonly<Record<string, string>> = {
  APPROVED: "approved",
  CHANGES_REQUESTED: "changes requested",
  REVIEW_REQUIRED: "review required",
};

/** True when a pull request is still open (neither closed nor merged). */
export function isOpenPullRequest(pr: PullRequestInfo): boolean {
  const state = pr.state.toUpperCase();
  return state !== "CLOSED" && state !== "MERGED";
}

/**
 * True when a pull request is open and its head branch lives in this
 * repository rather than in a contributor's fork.
 */
export function isOpenLocalPullRequest(pr: PullRequestInfo): boolean {
  return !pr.is_cross_repository && isOpenPullRequest(pr);
}

/**
 * Indexes a repository's cached pull requests by local `head_ref` for O(1)
 * branch and worktree row lookups. Only open, non-cross-repository pull
 * requests are included; when multiple exist for the same branch, the first
 * match wins (matching `branchPullRequest`).
 */
export function indexPullRequestsByBranch(
  read: PullRequestRead | undefined,
): ReadonlyMap<string, PullRequestInfo> {
  const byBranch = new Map<string, PullRequestInfo>();
  if (!read) return byBranch;
  for (const pr of read.prs) {
    if (!pr.head_ref || !isOpenLocalPullRequest(pr)) continue;
    if (!byBranch.has(pr.head_ref)) {
      byBranch.set(pr.head_ref, pr);
    }
  }
  return byBranch;
}

/**
 * Summarizes a repository's cached pull requests for Fleet.
 *
 * Returns `null` when the repository has no cached read so the caller renders
 * `UNSCANNED` rather than a misleading zero.
 */
export function summarizeRepoPullRequests(
  read: PullRequestRead | undefined,
): RepoPrSummary | null {
  if (!read) return null;
  let open = 0;
  let failingCi = 0;
  let changesRequested = 0;
  let approved = 0;
  for (const pr of read.prs) {
    if (!isOpenPullRequest(pr)) continue;
    open += 1;
    if (pr.ci_status.toLowerCase() === "failure") failingCi += 1;
    const review = pr.review_decision.toUpperCase();
    if (review === "CHANGES_REQUESTED") changesRequested += 1;
    else if (review === "APPROVED") approved += 1;
  }
  return {
    open,
    failingCi,
    changesRequested,
    approved,
    readAt: read.at,
  };
}

/**
 * Formats a compact PR badge for branch and worktree rows, including draft
 * state, CI status, review decision, and read age in the accessible label.
 */
export function describePullRequestBadge(
  pr: PullRequestInfo,
  readAt: number,
  now: number,
): PrBadgeInfo {
  const ci = CI_INFO[pr.ci_status.toLowerCase()] ?? {
    tone: "neutral" as const,
    words: "checks unknown",
  };
  const draft = pr.is_draft ? "Draft pull request" : "Pull request";
  const review = REVIEW_WORDS[pr.review_decision.toUpperCase()] ?? "review not reported";
  return {
    number: pr.number,
    text: `#${pr.number}`,
    tone: ci.tone,
    label: `${draft} #${pr.number}, ${ci.words}, ${review}, as of ${formatAge(readAt, now)}: ${pr.title}`,
  };
}
