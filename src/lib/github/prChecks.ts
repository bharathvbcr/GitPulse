/**
 * Pure presentation helpers for pull request status check rollups.
 *
 * Shared between `GitHubPanel.svelte` (compact PR list row counts) and
 * `PullRequestDetail.svelte` (sorted per-check breakdown) so both surfaces
 * agree on tone mapping, status labels, and URL safety.
 */
import type { PrCheckCounts, PrCheckItem } from "./types";

export type CheckChipTone = "danger" | "warn" | "ok" | "neutral";

export interface CheckCountPart {
  key: "failed" | "pending" | "unknown" | "passed" | "skipped";
  count: number;
  label: string;
  /** Semantic status string fed into `ciClass` so both views share tones. */
  statusTone: string;
  chipTone: CheckChipTone;
}

/** Semantic text-color class for a rollup or check status word. */
export function ciStatusClass(status: string): string {
  const s = status.toLowerCase();
  if (s === "success" || s === "completed" || s === "passed") return "text-ok";
  if (
    s === "failure" ||
    s === "failed" ||
    s === "cancelled" ||
    s === "timed_out" ||
    s === "error" ||
    s === "action_required" ||
    s === "startup_failure" ||
    s === "stale"
  ) {
    return "text-danger";
  }
  if (
    s === "pending" ||
    s === "in_progress" ||
    s === "queued" ||
    s === "waiting" ||
    s === "requested" ||
    s === "expected"
  ) {
    return "text-warn";
  }
  return "text-textMuted";
}

/** Maps a normalized Rust check bucket to a design-system `gp-chip` tone. */
export function checkBucketTone(bucket: string): CheckChipTone {
  switch (bucket) {
    case "failed":
      return "danger";
    case "pending":
      return "warn";
    case "passed":
      return "ok";
    default:
      return "neutral";
  }
}

/**
 * Returns non-zero check count segments in triage order (failures first,
 * then pending, unknown, passed, skipped).
 */
export function formatCheckCountParts(counts?: PrCheckCounts | null): CheckCountPart[] {
  if (!counts || counts.total <= 0) return [];
  const parts: CheckCountPart[] = [];
  if (counts.failed > 0) {
    parts.push({
      key: "failed",
      count: counts.failed,
      label: `${counts.failed} failed`,
      statusTone: "failure",
      chipTone: "danger",
    });
  }
  if (counts.pending > 0) {
    parts.push({
      key: "pending",
      count: counts.pending,
      label: `${counts.pending} pending`,
      statusTone: "pending",
      chipTone: "warn",
    });
  }
  if (counts.unknown > 0) {
    parts.push({
      key: "unknown",
      count: counts.unknown,
      label: `${counts.unknown} unknown`,
      statusTone: "unknown",
      chipTone: "neutral",
    });
  }
  if (counts.passed > 0) {
    parts.push({
      key: "passed",
      count: counts.passed,
      label: `${counts.passed} passed`,
      statusTone: "success",
      chipTone: "ok",
    });
  }
  if (counts.skipped > 0) {
    parts.push({
      key: "skipped",
      count: counts.skipped,
      label: `${counts.skipped} skipped`,
      statusTone: "skipped",
      chipTone: "neutral",
    });
  }
  return parts;
}

/** Tooltip text summarizing all non-zero check counts and the total. */
export function formatCheckCountsTitle(counts?: PrCheckCounts | null): string {
  const parts = formatCheckCountParts(counts);
  if (parts.length === 0 || !counts) return "No status checks reported";
  return `${parts.map((p) => p.label).join(", ")} (${counts.total} total check${counts.total === 1 ? "" : "s"})`;
}

/**
 * Human-readable status label for a single check row, preferring the specific
 * GitHub conclusion/status (e.g. `timed out`, `in progress`) when informative.
 */
export function checkStatusLabel(check: Pick<PrCheckItem, "bucket" | "status" | "conclusion">): string {
  const raw = (check.conclusion || check.status || "").trim();
  if (!raw) return check.bucket || "unknown";
  const normalized = raw.toLowerCase().replace(/_/g, " ");
  if (normalized === "success") return "passed";
  if (normalized === "completed" && check.bucket === "passed") return "passed";
  return normalized;
}

/**
 * Only `http://` and `https://` URLs are allowed to reach the OS opener.
 * Mirrors `sanitize_check_url` in `src-tauri/src/github/mod.rs`.
 */
export function isSafeCheckUrl(url?: string | null): boolean {
  if (!url) return false;
  const trimmed = url.trim();
  if (!/^https?:\/\//i.test(trimmed)) return false;
  for (let i = 0; i < trimmed.length; i += 1) {
    const code = trimmed.charCodeAt(i);
    if (code < 0x20 || code === 0x7f) return false;
  }
  return true;
}
