import type { PullRequestCheck, PullRequestComment, PullRequestReview } from "./types";

/** Unified entry in the PR Overview "Recent discussion" timeline. */
export interface DiscussionEntry {
  key: string;
  kind: "comment" | "review";
  author: string;
  body: string;
  timestamp: string;
  state: string;
  url: string;
}

/**
 * Maximum number of discussion items that expand by default in Overview.
 * Longer threads collapse so the review form and merge controls stay reachable.
 */
export const DISCUSSION_AUTO_EXPAND_LIMIT = 3;

/**
 * Merges PR comments and submitted reviews into a chronological timeline.
 * Stable on equal or missing timestamps so GitHub's order is preserved.
 */
export function buildDiscussionTimeline(
  comments: readonly PullRequestComment[] | undefined,
  reviews: readonly PullRequestReview[] | undefined,
): DiscussionEntry[] {
  const entries: Array<DiscussionEntry & { order: number; parsedMs: number }> = [];
  let order = 0;

  for (const comment of comments ?? []) {
    const parsedMs = Date.parse(comment.created_at);
    entries.push({
      key: `comment:${comment.url || order}:${comment.created_at}`,
      kind: "comment",
      author: comment.author || "unknown",
      body: comment.body,
      timestamp: comment.created_at,
      state: "",
      url: comment.url,
      order: order++,
      parsedMs: Number.isFinite(parsedMs) ? parsedMs : Number.MAX_SAFE_INTEGER,
    });
  }

  for (const review of reviews ?? []) {
    const parsedMs = Date.parse(review.submitted_at);
    entries.push({
      key: `review:${review.url || order}:${review.submitted_at}`,
      kind: "review",
      author: review.author || "unknown",
      body: review.body,
      timestamp: review.submitted_at,
      state: review.state,
      url: review.url,
      order: order++,
      parsedMs: Number.isFinite(parsedMs) ? parsedMs : Number.MAX_SAFE_INTEGER,
    });
  }

  entries.sort((a, b) => (a.parsedMs !== b.parsedMs ? a.parsedMs - b.parsedMs : a.order - b.order));
  return entries.map(({ order: _order, parsedMs: _parsedMs, ...rest }) => rest);
}

/** Expand Checks by default when any check is failing so reviewers spot failures immediately. */
export function shouldExpandChecksByDefault(checks: readonly PullRequestCheck[] | undefined): boolean {
  return (checks ?? []).some((check) => check.status === "failure");
}

/**
 * Collapse Recent discussion by default when empty or long (or truncated) so
 * the review form and merge controls remain reachable without scrolling.
 */
export function shouldExpandDiscussionByDefault(itemCount: number, truncated: boolean): boolean {
  return !truncated && itemCount > 0 && itemCount <= DISCUSSION_AUTO_EXPAND_LIMIT;
}

/** Text color class for a normalized PR check status. */
export function checkStatusClass(status: string): string {
  switch (status) {
    case "failure":
      return "text-danger";
    case "pending":
      return "text-warn";
    case "success":
      return "text-ok";
    default:
      return "text-textMuted";
  }
}

/** Human-readable label for a GitHub review state. */
export function reviewStateLabel(state: string): string {
  switch (state.toUpperCase()) {
    case "APPROVED":
      return "approved";
    case "CHANGES_REQUESTED":
      return "changes requested";
    case "COMMENTED":
      return "commented";
    case "DISMISSED":
      return "dismissed";
    default:
      return state.toLowerCase().replace(/_/g, " ");
  }
}

/** Chip tone for a GitHub review state. */
export function reviewStateTone(state: string): "ok" | "danger" | "warn" | "neutral" {
  switch (state.toUpperCase()) {
    case "APPROVED":
      return "ok";
    case "CHANGES_REQUESTED":
      return "danger";
    case "DISMISSED":
      return "warn";
    default:
      return "neutral";
  }
}

/** Formats a byte count into a compact human-readable label (e.g. "128 KiB"). */
export function formatByteCount(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1).replace(/\.0$/, "")} KiB`;
  return `${(bytes / (1024 * 1024)).toFixed(1).replace(/\.0$/, "")} MiB`;
}
