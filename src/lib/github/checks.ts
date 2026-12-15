/**
 * Helpers for rendering structured GitHub `statusCheckRollup` entries and
 * compact PR description excerpts in both the hover preview and detail view.
 */
import type { CheckItem } from "./types";

export type CheckBucket = "failure" | "pending" | "success" | "unknown";

export interface CategorizedChecks {
  readonly failure: readonly CheckItem[];
  readonly pending: readonly CheckItem[];
  readonly success: readonly CheckItem[];
  readonly unknown: readonly CheckItem[];
}

export interface CheckCounts {
  readonly total: number;
  readonly failure: number;
  readonly pending: number;
  readonly success: number;
  readonly unknown: number;
}

/**
 * Only `https://` URLs free of whitespace or control characters may become
 * clickable check log links.
 */
export function isSafeHttpsUrl(url: string | null | undefined): url is string {
  if (!url) return false;
  if (!url.startsWith("https://")) return false;
  for (let i = 0; i < url.length; i += 1) {
    const code = url.charCodeAt(i);
    if (code <= 0x20 || code === 0x7f) return false;
  }
  return true;
}

/**
 * Partitions checks into failure, pending, success, and unknown buckets
 * while preserving the order GitHub returned within each bucket.
 */
export function categorizeChecks(checks: readonly CheckItem[] | null | undefined): CategorizedChecks {
  const failure: CheckItem[] = [];
  const pending: CheckItem[] = [];
  const success: CheckItem[] = [];
  const unknown: CheckItem[] = [];
  if (!checks) return { failure, pending, success, unknown };
  for (const check of checks) {
    switch (check.bucket) {
      case "failure":
        failure.push(check);
        break;
      case "pending":
        pending.push(check);
        break;
      case "success":
        success.push(check);
        break;
      default:
        unknown.push(check);
        break;
    }
  }
  return { failure, pending, success, unknown };
}

/** Counts checks per bucket for inline badges and section headers. */
export function summarizeCheckCounts(checks: readonly CheckItem[] | null | undefined): CheckCounts {
  const grouped = categorizeChecks(checks);
  return {
    total: grouped.failure.length + grouped.pending.length + grouped.success.length + grouped.unknown.length,
    failure: grouped.failure.length,
    pending: grouped.pending.length,
    success: grouped.success.length,
    unknown: grouped.unknown.length,
  };
}

/**
 * Collapses whitespace and trims a PR description to a concise single-block
 * excerpt suitable for a hover preview card.
 */
export function excerptPrBody(body: string | null | undefined, maxChars = 260): string {
  if (!body) return "";
  const compact = body.replace(/\s+/g, " ").trim();
  if (!compact) return "";
  if (compact.length <= maxChars) return compact;
  const slice = compact.slice(0, Math.max(1, maxChars - 1)).trimEnd();
  return `${slice}…`;
}
