/**
 * Pure lookup, formatting, and repository-level summarization helpers for
 * cached pull requests (`pullRequestReads`).
 *
 * Every function here operates strictly on already-cached `PullRequestInfo`
 * payloads: zero IPC, zero background polling, and truthful absence (a
 * repository with no entry in `pullRequestReads` yields `null`, never zero).
 */
import type { PullRequestRead } from "./pullRequestReads";
import type { PullRequestInfo } from "./types";
import { formatAge } from "../storage/format";

export type PrBadgeTone = "neutral" | "ok" | "warn" | "danger";

export interface PrBadgeMeta {
  readonly text: string;
  readonly tone: PrBadgeTone;
  readonly ciLabel: string;
  readonly ciTone: PrBadgeTone;
  readonly reviewLabel: string;
  readonly reviewTone: PrBadgeTone;
  readonly label: string;
}

export interface RepoPullRequestSummary {
  readonly open: number;
  readonly failing: number;
  readonly pending: number;
  readonly changesRequested: number;
  readonly approved: number;
  readonly draft: number;
  readonly tone: PrBadgeTone;
  readonly prs: readonly PullRequestInfo[];
}

export function isOpenPullRequest(pr: PullRequestInfo): boolean {
  const state = pr.state.toUpperCase();
  return state !== "CLOSED" && state !== "MERGED";
}

/**
 * Indexes cached open, same-repository pull requests by `head_ref`.
 *
 * Cross-repository (fork) PRs are excluded because their `head_ref` names a
 * branch on the contributor's fork rather than a branch in this repository.
 * When multiple open PRs share a `head_ref`, the first one wins (matching
 * `branchPullRequest` in `viewBarGlance.ts`).
 */
export function indexPullRequestsByBranch(
  prs: readonly PullRequestInfo[],
): ReadonlyMap<string, PullRequestInfo> {
  const map = new Map<string, PullRequestInfo>();
  for (const pr of prs) {
    if (!pr.head_ref || pr.is_cross_repository || !isOpenPullRequest(pr)) continue;
    if (!map.has(pr.head_ref)) map.set(pr.head_ref, pr);
  }
  return map;
}

/** Looks up the open PR for a branch from a cached repository read. */
export function lookupBranchPullRequest(
  read: PullRequestRead | undefined,
  branch: string | null | undefined,
): PullRequestInfo | null {
  if (!read || !branch) return null;
  for (const pr of read.prs) {
    if (pr.head_ref === branch && !pr.is_cross_repository && isOpenPullRequest(pr)) {
      return pr;
    }
  }
  return null;
}

const CI_OK: { label: string; tone: PrBadgeTone } = { label: "checks passed", tone: "ok" };
const CI_FAIL: { label: string; tone: PrBadgeTone } = { label: "checks failing", tone: "danger" };
const CI_RUN: { label: string; tone: PrBadgeTone } = { label: "checks running", tone: "warn" };
const CI_NONE: { label: string; tone: PrBadgeTone } = { label: "no checks", tone: "neutral" };

const CI_META: Record<string, { label: string; tone: PrBadgeTone }> = {
  success: CI_OK,
  completed: CI_OK,
  failure: CI_FAIL,
  cancelled: CI_FAIL,
  timed_out: CI_FAIL,
  pending: CI_RUN,
  in_progress: CI_RUN,
  queued: CI_RUN,
  waiting: CI_RUN,
  requested: CI_RUN,
  none: CI_NONE,
};

const REVIEW_META: Record<string, { label: string; tone: PrBadgeTone }> = {
  APPROVED: { label: "approved", tone: "ok" },
  CHANGES_REQUESTED: { label: "changes requested", tone: "danger" },
  REVIEW_REQUIRED: { label: "review required", tone: "warn" },
};

export function ciStatusMeta(status: string): { label: string; tone: PrBadgeTone } {
  return CI_META[status.toLowerCase()] ?? { label: "checks unknown", tone: "neutral" };
}

export function reviewDecisionMeta(
  decision: string,
  isDraft: boolean,
): { label: string; tone: PrBadgeTone } {
  return (
    REVIEW_META[decision.toUpperCase()] ?? {
      label: isDraft ? "draft" : "review not reported",
      tone: "neutral",
    }
  );
}

const TONE_RANK: Record<PrBadgeTone, number> = { neutral: 0, ok: 1, warn: 2, danger: 3 };

/**
 * Computes compact badge metadata for a single pull request.
 *
 * Badge tone prioritizes CI failures and requested changes (`danger`), then
 * running checks or review-required (`warn`), then passing checks / approved
 * (`ok`), and falls back to `neutral`.
 */
export function prBadgeMeta(
  pr: PullRequestInfo,
  readAt: number | null,
  now: number = Date.now(),
): PrBadgeMeta {
  const ci = ciStatusMeta(pr.ci_status);
  const review = reviewDecisionMeta(pr.review_decision, pr.is_draft);
  const tone = TONE_RANK[review.tone] > TONE_RANK[ci.tone] ? review.tone : ci.tone;
  const age = readAt !== null ? `, as of ${formatAge(readAt, now)}` : "";
  const label = `${pr.is_draft ? "Draft pull request" : "Pull request"} #${pr.number}, ${ci.label}, ${review.label}${age}: ${pr.title}`;

  return {
    text: `#${pr.number}`,
    tone,
    ciLabel: ci.label,
    ciTone: ci.tone,
    reviewLabel: review.label,
    reviewTone: review.tone,
    label,
  };
}

/**
 * Summarizes cached open pull requests for a repository (used by Fleet).
 *
 * Returns `null` when the repository has no entry in `pullRequestReads` so
 * callers render an unscanned absence rather than a fabricated zero.
 */
export function summarizeRepoPullRequests(
  read: PullRequestRead | undefined,
): RepoPullRequestSummary | null {
  if (!read) return null;
  const openPrs = read.prs.filter(isOpenPullRequest);
  let failing = 0;
  let pending = 0;
  let changesRequested = 0;
  let approved = 0;
  let draft = 0;

  for (const pr of openPrs) {
    const ci = ciStatusMeta(pr.ci_status).tone;
    if (ci === "danger") failing += 1;
    else if (ci === "warn") pending += 1;
    const rev = pr.review_decision.toUpperCase();
    if (rev === "CHANGES_REQUESTED") changesRequested += 1;
    else if (rev === "APPROVED") approved += 1;
    if (pr.is_draft) draft += 1;
  }

  let tone: PrBadgeTone = "neutral";
  if (failing > 0 || changesRequested > 0) tone = "danger";
  else if (pending > 0) tone = "warn";
  else if (openPrs.length > 0) tone = "ok";

  return {
    open: openPrs.length,
    failing,
    pending,
    changesRequested,
    approved,
    draft,
    tone,
    prs: openPrs,
  };
}

/**
 * Extracts `owner/repo` from a GitHub pull request URL when no explicit slug
 * was supplied by the caller.
 */
export function repoSlugFromPrUrl(url: string): string {
  try {
    const parsed = new URL(url);
    const parts = parsed.pathname.split("/").filter(Boolean);
    if (parts.length >= 2) return `${parts[0]}/${parts[1]}`;
  } catch {
    // Malformed or empty URL.
  }
  return "";
}
