// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What a pull request's state is called and how it is toned, decided once.
 *
 * The list row, the detail, the hover card, the header glance and the branch
 * chips all show the same four facts: open or not, checks, review, mergeable.
 * Each used to keep its own table, so a pull request with changes requested
 * was red in one place and green ("reviewed") in another.
 *
 * A value no table names is `unknown`, never a pass.
 */

import type { PrDraftSuggestion, PullRequestInfo } from "./types";

export type PrTone = "neutral" | "ok" | "warn" | "danger" | "unknown";

export interface PrFact {
  readonly label: string;
  readonly tone: PrTone;
}

const CI: Readonly<Record<string, PrFact>> = {
  success: { label: "Checks passed", tone: "ok" },
  failure: { label: "Checks failing", tone: "danger" },
  pending: { label: "Checks running", tone: "warn" },
  none: { label: "No checks", tone: "neutral" },
};

/** The rolled-up check state (`ci_status`). */
export function ciFact(status: string | null | undefined): PrFact {
  return CI[(status ?? "").trim().toLowerCase()] ?? { label: "Checks unknown", tone: "unknown" };
}

/** Best first: a check chip never has a better tone than `ci_status`. */
const CHECK_TONES: readonly PrTone[] = ["ok", "neutral", "unknown", "warn", "danger"];

const PAST_THE_COUNTS: Partial<Record<PrTone, string>> = {
  danger: " (failing)",
  warn: " (running)",
  unknown: " (unknown)",
};

/**
 * How many checks passed. The counts can be of the first page only, so the tone
 * is the worse of theirs and that of `ci_status`, and a total that was cut is
 * written with a `+`.
 */
export function checksFact(
  pr: Pick<
    PullRequestInfo,
    "ci_status" | "checks_passed" | "checks_failed" | "checks_pending" | "checks_total" | "checks_truncated"
  >,
): PrFact {
  const ci = ciFact(pr.ci_status);
  const total = pr.checks_total ?? 0;
  if (total <= 0) return ci;
  const passed = pr.checks_passed ?? 0;
  const failed = pr.checks_failed ?? 0;
  const counted: PrTone =
    failed > 0 ? "danger" : (pr.checks_pending ?? 0) > 0 ? "warn" : passed === total ? "ok" : ci.tone;
  const worse = CHECK_TONES.indexOf(ci.tone) > CHECK_TONES.indexOf(counted);
  const label = `${passed}/${total}${pr.checks_truncated ? "+" : ""} checks`;
  if (failed > 0) return { label: `${label} (${failed} failed)`, tone: "danger" };
  return worse
    ? { label: `${label}${PAST_THE_COUNTS[ci.tone] ?? ""}`, tone: ci.tone }
    : { label, tone: counted };
}

/** What the form says once a title and description were filled in, by `asked`. */
export function draftNotice(draft: PrDraftSuggestion, asked: "commits" | "ai"): string {
  const count = draft.truncated ? `the newest ${draft.commit_count}` : `${draft.commit_count}`;
  const commits = `commit${draft.commit_count === 1 ? "" : "s"}`;
  if (asked === "commits") return `Filled from ${count} local ${commits}.`;
  if (!draft.fallback && draft.warnings.length === 0) return `Draft generated with ${draft.provider} from ${count} ${commits}.`;
  const why = draft.warnings.join(" ") || "AI provider unavailable; filled from local commits instead.";
  return draft.truncated ? `${why} Only ${count} ${commits} were read.` : why;
}

/** A login as people read it: `gh` writes an app's as `app/renovate`. */
export function authorName(login: string | null | undefined): string {
  return (login ?? "").replace(/^app\//, "");
}

/** Open, draft, merged or closed. */
export function stateFact(state: string | null | undefined, isDraft = false): PrFact {
  switch ((state ?? "").trim().toUpperCase()) {
    case "OPEN":
      return isDraft ? { label: "Draft", tone: "neutral" } : { label: "Open", tone: "ok" };
    case "MERGED":
      return { label: "Merged", tone: "neutral" };
    case "CLOSED":
      return { label: "Closed", tone: "neutral" };
    default:
      return { label: "State unknown", tone: "unknown" };
  }
}

/**
 * The review decision. GitHub leaves it empty where no review is required, so
 * an empty decision says only whether anyone has reviewed.
 */
export function reviewFact(pr: {
  readonly review_decision: string;
  readonly first_review_at?: string;
  readonly is_draft?: boolean;
}): PrFact | null {
  switch (pr.review_decision.trim().toUpperCase()) {
    case "APPROVED":
      return { label: "Approved", tone: "ok" };
    case "CHANGES_REQUESTED":
      return { label: "Changes requested", tone: "danger" };
    case "REVIEW_REQUIRED":
      return { label: "Review required", tone: pr.is_draft ? "neutral" : "warn" };
    case "":
      if (pr.first_review_at) return { label: "Reviewed", tone: "neutral" };
      return null;
    default:
      return { label: "Review state unknown", tone: "unknown" };
  }
}

/** Whether GitHub would merge it, from `mergeable` and `mergeStateStatus`. */
export function mergeFact(mergeable: string, mergeState: string): PrFact {
  if (mergeable.trim().toUpperCase() === "CONFLICTING") return { label: "Has conflicts", tone: "danger" };
  switch (mergeState.trim().toUpperCase()) {
    case "CLEAN":
      return { label: "Ready to merge", tone: "ok" };
    case "HAS_HOOKS":
      return { label: "Ready to merge", tone: "ok" };
    case "DIRTY":
      return { label: "Has conflicts", tone: "danger" };
    case "BLOCKED":
      return { label: "Merge blocked", tone: "warn" };
    case "BEHIND":
      return { label: "Behind its base", tone: "warn" };
    case "UNSTABLE":
      return { label: "Mergeable, checks not passing", tone: "warn" };
    case "DRAFT":
      return { label: "Draft", tone: "neutral" };
    default:
      return { label: "Merge state unknown", tone: "unknown" };
  }
}

/** One plain line for screen readers and text tooltips. */
export function pullRequestLine(pr: PullRequestInfo): string {
  const review = reviewFact(pr);
  return [
    `${pr.is_draft ? "Draft pull request" : "Pull request"} #${pr.number}`,
    ciFact(pr.ci_status).label.toLowerCase(),
    ...(review ? [review.label.toLowerCase()] : []),
  ].join(", ");
}
