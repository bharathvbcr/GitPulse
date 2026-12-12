import type { PrCheckCounts, PrCheckItem } from "./types";

const BUCKET_RANK: Record<string, number> = {
  failure: 0,
  pending: 1,
  unknown: 2,
  success: 3,
  neutral: 4,
};

/**
 * Sorts PR checks failure-first while preserving original relative order within
 * each status bucket.
 */
export function sortPrChecks(checks: readonly PrCheckItem[]): PrCheckItem[] {
  return checks
    .map((check, index) => ({ check, index }))
    .sort((a, b) => {
      const rankA = BUCKET_RANK[a.check.bucket] ?? 5;
      const rankB = BUCKET_RANK[b.check.bucket] ?? 5;
      if (rankA !== rankB) return rankA - rankB;
      return a.index - b.index;
    })
    .map((entry) => entry.check);
}

/**
 * Compact check-count summary for PR list rows and detail headers.
 * Falls back to `CI <ciStatus>` when no structured counts are available.
 */
export function formatCheckCountsLabel(
  ciStatus: string,
  counts?: PrCheckCounts | null,
): string {
  if (!counts || counts.total <= 0) {
    return `CI ${ciStatus}`;
  }
  const parts: string[] = [];
  if (counts.failed > 0) {
    parts.push(`${counts.failed} failed`);
  }
  if (counts.pending > 0) {
    parts.push(`${counts.pending} pending`);
  }
  if (counts.failed === 0 && counts.pending === 0 && counts.passed > 0) {
    parts.push(`${counts.passed}/${counts.total} passed`);
  } else if (counts.passed > 0) {
    parts.push(`${counts.passed}/${counts.total} passed`);
  }
  if (parts.length === 0) {
    if (counts.neutral > 0) {
      return `${counts.neutral}/${counts.total} skipped`;
    }
    return `CI ${ciStatus}`;
  }
  return parts.join(" · ");
}

/**
 * Detailed hover tooltip describing the full check count breakdown.
 */
export function formatCheckCountsTooltip(counts?: PrCheckCounts | null): string {
  if (!counts || counts.total <= 0) return "";
  const parts = [
    `${counts.passed} passed`,
    `${counts.failed} failed`,
    `${counts.pending} pending`,
  ];
  if (counts.neutral > 0) {
    parts.push(`${counts.neutral} skipped/neutral`);
  }
  return `${counts.total} checks: ${parts.join(", ")}`;
}

/** Semantic chip tone matching the design system's `.gp-chip[data-tone]`. */
export function checkBucketTone(bucket: string): "danger" | "warn" | "ok" | "neutral" {
  switch (bucket) {
    case "failure":
      return "danger";
    case "pending":
      return "warn";
    case "success":
      return "ok";
    default:
      return "neutral";
  }
}

/** Human-readable status label for a single PR check row. */
export function checkBucketLabel(check: Pick<PrCheckItem, "bucket" | "state">): string {
  if (check.state) {
    return check.state.toLowerCase().replace(/_/g, " ");
  }
  switch (check.bucket) {
    case "failure":
      return "failed";
    case "pending":
      return "pending";
    case "success":
      return "passed";
    case "neutral":
      return "skipped";
    default:
      return "unknown";
  }
}

/** Formats a byte count for truncation notices (e.g. `128 KB`). */
export function formatByteSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}
