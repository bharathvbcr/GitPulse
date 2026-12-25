// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The decisions the pull-request detail makes about what it holds: how checks
 * are ordered, whether preflight stands in the way of a merge, and whether the
 * commit on screen is still the pull request's head.
 */

import type { PrPreflightReport, PullRequestCheckRun } from "./types";

export interface CheckRow {
  readonly check: PullRequestCheckRun;
  /** Stable for one detail: its name and place in gh's order. */
  readonly key: string;
}

const CHECK_ORDER: Readonly<Record<string, number>> = { fail: 0, pending: 1, pass: 3 };

/**
 * Failing, running, then anything with no clear result, with the passing ones
 * apart so they can be folded. A bucket nobody named is never among them.
 */
export function arrangeChecks(checks: readonly PullRequestCheckRun[]): {
  readonly attention: readonly CheckRow[];
  readonly passing: readonly CheckRow[];
} {
  const rows = checks.map((check, index) => ({
    check,
    key: `${check.check_run_id ?? "ctx"}:${check.name}:${index}`,
  }));
  const rank = (row: CheckRow) => CHECK_ORDER[row.check.bucket] ?? 2;
  return {
    attention: rows.filter((row) => row.check.bucket !== "pass").sort((a, b) => rank(a) - rank(b)),
    passing: rows.filter((row) => row.check.bucket === "pass"),
  };
}

/** "1 failing, 2 running, 1 other, 12 passed", leaving out what there is none of. */
export function checksSummary(checks: readonly PullRequestCheckRun[]): string {
  const counts = { failing: 0, running: 0, other: 0, passed: 0 };
  for (const { bucket } of checks) {
    if (bucket === "fail") counts.failing += 1;
    else if (bucket === "pending") counts.running += 1;
    else if (bucket === "pass") counts.passed += 1;
    else counts.other += 1;
  }
  return Object.entries(counts)
    .filter(([, count]) => count > 0)
    .map(([word, count]) => `${count} ${word}`)
    .join(", ");
}

/** Whether preflight, run for `headOid`, says this must not be merged without an override. */
export function preflightBlocks(preflight: PrPreflightReport, headOid: string): boolean {
  return (
    preflight.verdict === "blocked" ||
    preflight.mergeability.state === "conflict" ||
    preflight.failing_checks.length > 0 ||
    preflight.ci_note.status === "failed" ||
    (preflight.head_oid !== "" && preflight.head_oid !== headOid)
  );
}

/**
 * Whether the list has since seen another head than the one on screen.
 *
 * `listAtRead` is the head the list held when the detail was asked for. A
 * detail read after the list can be the newer of the two, and then the list's
 * old head must not be announced as new commits.
 */
export function newCommitsArrived(
  listHead: string | undefined,
  shownHead: string,
  listAtRead: string | undefined,
): boolean {
  return Boolean(listHead && shownHead) && listHead !== shownHead && listHead !== listAtRead;
}

/**
 * Whether line numbers taken from the patch belong to the commit a review
 * would be pinned to. `unknown` when the head the patch was read at is missing.
 */
export function patchHeadState(patchHead: string | undefined, shownHead: string): "same" | "other" | "unknown" {
  if (!patchHead || !shownHead) return "unknown";
  return patchHead === shownHead ? "same" : "other";
}
