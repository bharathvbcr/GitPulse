/**
 * Pure presentation helpers for structured pull-request CI checks.
 *
 * Kept pure so both the list-row hover popover and the expanded
 * `PullRequestDetail` view share one ordering, one URL safety rule, and one
 * summary wording without duplicating classification tables.
 */

import type { PullRequestCheck } from "./types";

export type CheckTone = "danger" | "warn" | "ok" | "neutral";

export interface PrCheckSummary {
  label: string;
  tone: CheckTone;
  total: number;
  failed: number;
  pending: number;
  passed: number;
  unknown: number;
}

export interface PopoverCheckSlice {
  rows: PullRequestCheck[];
  hiddenPassing: number;
  hiddenOther: number;
}

/** Maximum number of individual check rows rendered in the hover popover. */
export const MAX_POPOVER_CHECKS = 8;

const STATUS_PRIORITY: Readonly<Record<string, number>> = {
  failure: 0,
  pending: 1,
  unknown: 2,
  success: 3,
};

/**
 * Validates that a check log URL uses an `https://` scheme before rendering
 * a clickable link or passing it to the OS opener.
 */
export function safeCheckUrl(url: string | null | undefined): string | null {
  if (typeof url !== "string") return null;
  const trimmed = url.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol !== "https:" || !parsed.hostname) return null;
    return parsed.href;
  } catch {
    return null;
  }
}

/** Maps a normalized check status bucket to a semantic UI tone. */
export function checkTone(status: string | null | undefined): CheckTone {
  const s = (status ?? "").trim().toLowerCase();
  if (s === "failure" || s === "failing" || s === "error" || s === "timed_out" || s === "cancelled") {
    return "danger";
  }
  if (s === "pending" || s === "in_progress" || s === "queued" || s === "waiting" || s === "requested") {
    return "warn";
  }
  if (s === "success" || s === "completed") {
    return "ok";
  }
  return "neutral";
}

/** Semantic text color token for a check status bucket. */
export function checkToneClass(status: string | null | undefined): string {
  switch (checkTone(status)) {
    case "danger":
      return "text-danger";
    case "warn":
      return "text-warn";
    case "ok":
      return "text-ok";
    default:
      return "text-textMuted";
  }
}

/**
 * Orders checks for triage: failures first, then pending, then unknown, then
 * passing, preserving payload order within each bucket.
 */
export function sortPrChecks(checks: readonly PullRequestCheck[] | null | undefined): PullRequestCheck[] {
  if (!checks || checks.length === 0) return [];
  return [...checks].sort((a, b) => {
    const pa = STATUS_PRIORITY[a.status] ?? 2;
    const pb = STATUS_PRIORITY[b.status] ?? 2;
    return pa - pb;
  });
}

/**
 * Compact badge text and tone for a PR's checks (e.g. `2/11 failed`,
 * `1/11 pending`, `11/11 passed`), falling back to `CI <ciStatus>` when
 * structured checks are absent.
 */
export function summarizePrChecks(
  checks: readonly PullRequestCheck[] | null | undefined,
  ciStatus: string,
): PrCheckSummary {
  if (!checks || checks.length === 0) {
    return {
      label: `CI ${ciStatus || "unknown"}`,
      tone: checkTone(ciStatus),
      total: 0,
      failed: 0,
      pending: 0,
      passed: 0,
      unknown: 0,
    };
  }
  let failed = 0;
  let pending = 0;
  let passed = 0;
  let unknown = 0;
  for (const check of checks) {
    switch (check.status) {
      case "failure":
        failed += 1;
        break;
      case "pending":
        pending += 1;
        break;
      case "success":
        passed += 1;
        break;
      default:
        unknown += 1;
        break;
    }
  }
  const total = checks.length;
  if (failed > 0) {
    return { label: `${failed}/${total} failed`, tone: "danger", total, failed, pending, passed, unknown };
  }
  if (pending > 0) {
    return { label: `${pending}/${total} pending`, tone: "warn", total, failed, pending, passed, unknown };
  }
  if (unknown > 0) {
    return { label: `${unknown}/${total} unknown`, tone: "neutral", total, failed, pending, passed, unknown };
  }
  return { label: `${passed}/${total} passed`, tone: "ok", total, failed, pending, passed, unknown };
}

/**
 * Caps the hover popover to `maxRows` prioritized checks (failures and pending
 * first) and reports how many passing or additional checks were folded into
 * the summary footer.
 */
export function partitionPopoverChecks(
  checks: readonly PullRequestCheck[] | null | undefined,
  maxRows = MAX_POPOVER_CHECKS,
): PopoverCheckSlice {
  const ordered = sortPrChecks(checks);
  const limit = Math.max(0, maxRows);
  const rows = ordered.slice(0, limit);
  const rest = ordered.slice(limit);
  let hiddenPassing = 0;
  let hiddenOther = 0;
  for (const check of rest) {
    if (check.status === "success") hiddenPassing += 1;
    else hiddenOther += 1;
  }
  return { rows, hiddenPassing, hiddenOther };
}

/** Human-readable label for a check's raw conclusion or normalized status. */
export function formatCheckConclusion(check: PullRequestCheck): string {
  const raw = (check.conclusion || check.status || "unknown").trim();
  return raw.toLowerCase().replaceAll("_", " ");
}

/** Human-readable label for GitHub's `review_decision` enum string. */
export function formatReviewDecision(decision: string | null | undefined): string {
  const raw = (decision ?? "").trim();
  if (!raw) return "";
  return raw.toLowerCase().replaceAll("_", " ");
}
