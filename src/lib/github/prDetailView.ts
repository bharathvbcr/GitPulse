/**
 * Pure presentation and ordering helpers for the PR `Checks` and `Activity` tabs
 * and inline CI failure logs. Kept out of Svelte components so status mapping,
 * Actions log eligibility, and chronological timeline ordering are unit-tested.
 */
import type { PullRequestCheck, PullRequestComment, PullRequestReview } from "./types";

export type CheckOutcome = "failure" | "pending" | "success" | "neutral" | "unknown";

const FAILURE_STATES = new Set([
  "FAILURE",
  "ERROR",
  "CANCELLED",
  "TIMED_OUT",
  "ACTION_REQUIRED",
  "STARTUP_FAILURE",
  "STALE",
]);

const PENDING_STATES = new Set(["PENDING", "IN_PROGRESS", "QUEUED", "EXPECTED", "WAITING"]);
const SUCCESS_STATES = new Set(["SUCCESS"]);
const NEUTRAL_STATES = new Set(["NEUTRAL", "SKIPPED"]);

/** Classifies a single check entry's effective state into a UI outcome bucket. */
export function checkOutcome(check: Pick<PullRequestCheck, "status" | "conclusion">): CheckOutcome {
  const effective = (check.conclusion || check.status || "").trim().toUpperCase();
  if (!effective) return "unknown";
  if (FAILURE_STATES.has(effective)) return "failure";
  if (PENDING_STATES.has(effective)) return "pending";
  if (SUCCESS_STATES.has(effective)) return "success";
  if (NEUTRAL_STATES.has(effective)) return "neutral";
  if (effective === "COMPLETED") return "success";
  return "unknown";
}

/** True when a check finished in a failing/errored/timed-out state. */
export function isCheckFailed(check: Pick<PullRequestCheck, "status" | "conclusion">): boolean {
  return checkOutcome(check) === "failure";
}

/**
 * Only failing GitHub Actions checks with a positive run ID can fetch inline
 * failure logs via `gh run view <run_id> --log-failed`. Third-party status
 * checks have `run_id: null` and fall back to their external details URL.
 */
export function canFetchCheckLog(check: Pick<PullRequestCheck, "status" | "conclusion" | "run_id">): boolean {
  return isCheckFailed(check) && typeof check.run_id === "number" && check.run_id > 0;
}

/** Human-readable status badge label for a check entry. */
export function checkStatusLabel(check: Pick<PullRequestCheck, "status" | "conclusion">): string {
  const raw = (check.conclusion || check.status || "unknown").trim().toLowerCase();
  return raw.replace(/_/g, " ");
}

/** Semantic `gp-chip` data-tone for a check entry. */
export function checkStatusTone(check: Pick<PullRequestCheck, "status" | "conclusion">): "danger" | "warn" | "ok" | "neutral" {
  switch (checkOutcome(check)) {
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

export type PrActivityEntry =
  | {
      kind: "comment";
      id: string;
      author: string;
      body: string;
      timestamp: string;
      url: string;
    }
  | {
      kind: "review";
      id: string;
      author: string;
      state: string;
      body: string;
      timestamp: string;
      url: string;
    };

/**
 * Merges top-level comments and submitted reviews into a single chronological
 * timeline (oldest first). RFC 3339 timestamps from GitHub sort lexically.
 */
export function buildActivityTimeline(
  comments: readonly PullRequestComment[],
  reviews: readonly PullRequestReview[],
): PrActivityEntry[] {
  const items: Array<{ entry: PrActivityEntry; order: number }> = [];
  let order = 0;

  for (const c of comments) {
    items.push({
      order: order++,
      entry: {
        kind: "comment",
        id: `comment:${order}:${c.created_at}:${c.author}`,
        author: c.author || "unknown",
        body: c.body,
        timestamp: c.created_at,
        url: c.url,
      },
    });
  }

  for (const r of reviews) {
    items.push({
      order: order++,
      entry: {
        kind: "review",
        id: `review:${order}:${r.submitted_at}:${r.author}`,
        author: r.author || "unknown",
        state: r.state,
        body: r.body,
        timestamp: r.submitted_at,
        url: r.url,
      },
    });
  }

  items.sort((a, b) => {
    const ta = a.entry.timestamp;
    const tb = b.entry.timestamp;
    if (ta && tb && ta !== tb) return ta < tb ? -1 : 1;
    if (ta && !tb) return -1;
    if (!ta && tb) return 1;
    return a.order - b.order;
  });

  return items.map((item) => item.entry);
}

/** Human-readable label for a GitHub review verdict state. */
export function reviewStateLabel(state: string): string {
  switch (state.trim().toUpperCase()) {
    case "APPROVED":
      return "approved";
    case "CHANGES_REQUESTED":
      return "changes requested";
    case "COMMENTED":
      return "commented";
    case "DISMISSED":
      return "dismissed";
    default:
      return (state || "reviewed").toLowerCase().replace(/_/g, " ");
  }
}

/** Semantic `gp-chip` data-tone for a review verdict state. */
export function reviewStateTone(state: string): "ok" | "danger" | "neutral" {
  switch (state.trim().toUpperCase()) {
    case "APPROVED":
      return "ok";
    case "CHANGES_REQUESTED":
      return "danger";
    default:
      return "neutral";
  }
}

/** Compact human-readable byte size for log truncation notices. */
export function formatByteSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  const kib = bytes / 1024;
  if (kib < 1024) return `${kib >= 100 ? Math.round(kib) : kib.toFixed(1).replace(/\.0$/, "")} KiB`;
  const mib = kib / 1024;
  return `${mib.toFixed(1).replace(/\.0$/, "")} MiB`;
}
