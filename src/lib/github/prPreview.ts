/**
 * Pure formatting helpers for inline pull request summaries and the local
 * hover/focus preview popover in `GitHubPanel.svelte`.
 *
 * Kept pure so every edge case (absent optional fields, zero diff stats,
 * label overflow past 4 chips, review verdict wording) is unit-tested
 * independently of the DOM.
 */

import type { PullRequestInfo } from "./types";

/** Maximum number of label chips shown in the PR hover preview popover. */
export const PR_PREVIEW_MAX_LABELS = 4;

export interface ReviewVerdictDisplay {
  label: string;
  tone: "ok" | "danger" | "warn" | "muted";
}

export interface PreviewLabelsSlice {
  visible: string[];
  overflow: number;
}

export interface CheckRollupDisplay {
  passed: number;
  failed: number;
  pending: number;
  total: number;
}

/** True when at least one diff-stat metric was reported for this PR. */
export function hasPrDiffStats(
  pr: Pick<PullRequestInfo, "additions" | "deletions" | "changed_files">,
): boolean {
  return (
    pr.additions !== undefined ||
    pr.deletions !== undefined ||
    pr.changed_files !== undefined
  );
}

/** Human-readable review verdict and semantic tone, or null when absent. */
export function reviewDecisionDisplay(decision: string | undefined): ReviewVerdictDisplay | null {
  const normalized = (decision ?? "").trim().toUpperCase();
  if (normalized === "") return null;
  if (normalized === "APPROVED") return { label: "Approved", tone: "ok" };
  if (normalized === "CHANGES_REQUESTED") return { label: "Changes requested", tone: "danger" };
  if (normalized === "REVIEW_REQUIRED") return { label: "Review required", tone: "warn" };
  const words = normalized.toLowerCase().replace(/_/g, " ");
  return { label: words[0].toUpperCase() + words.slice(1), tone: "muted" };
}

/** Up to `PR_PREVIEW_MAX_LABELS` non-empty labels plus the count of hidden ones. */
export function slicePreviewLabels(
  labels: readonly string[] | undefined,
  max = PR_PREVIEW_MAX_LABELS,
): PreviewLabelsSlice {
  const cleaned = (labels ?? []).map((label) => label.trim()).filter((label) => label !== "");
  const visible = cleaned.slice(0, max);
  return {
    visible,
    overflow: Math.max(0, cleaned.length - visible.length),
  };
}

/** Structured CI check counts when `statusCheckRollup` was returned, else null. */
export function prCheckRollupCounts(
  pr: Pick<PullRequestInfo, "checks_passed" | "checks_failed" | "checks_pending">,
): CheckRollupDisplay | null {
  if (
    pr.checks_passed === undefined &&
    pr.checks_failed === undefined &&
    pr.checks_pending === undefined
  ) {
    return null;
  }
  const passed = pr.checks_passed ?? 0;
  const failed = pr.checks_failed ?? 0;
  const pending = pr.checks_pending ?? 0;
  return { passed, failed, pending, total: passed + failed + pending };
}
