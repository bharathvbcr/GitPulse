import { splitUnifiedPatch } from "../diff/unifiedPatch";
import { formatRelativeTime } from "../format";
import type {
  PullRequestComment,
  PullRequestCommentThread,
  PullRequestDetail,
  PullRequestReview,
} from "./types";

/**
 * Canonical anchor key for matching a GitHub REST inline review thread to a
 * line inside a parsed unified diff.
 */
export function remoteAnchorKey(path: string, side: string, line: number): string {
  const normalizedSide = side.toUpperCase() === "LEFT" ? "LEFT" : "RIGHT";
  return `${path}\0${normalizedSide}\0${line}`;
}

/**
 * Collects every `(path, side, line)` anchor present in `patch` so both the
 * inline diff renderer and the unanchored-threads fallback agree on exactly
 * which threads can attach to a visible diff line.
 */
export function diffLineAnchors(patch: string): Set<string> {
  const anchors = new Set<string>();
  const files = splitUnifiedPatch(patch);
  for (const file of files) {
    for (const hunk of file.hunks) {
      for (const line of hunk.lines) {
        if (line.kind === "del" && line.oldLine != null && line.oldLine > 0) {
          anchors.add(remoteAnchorKey(file.path, "LEFT", line.oldLine));
        } else if (line.kind === "add" && line.newLine != null && line.newLine > 0) {
          anchors.add(remoteAnchorKey(file.path, "RIGHT", line.newLine));
        } else if (line.kind === "ctx") {
          if (line.oldLine != null && line.oldLine > 0) {
            anchors.add(remoteAnchorKey(file.path, "LEFT", line.oldLine));
          }
          if (line.newLine != null && line.newLine > 0) {
            anchors.add(remoteAnchorKey(file.path, "RIGHT", line.newLine));
          }
        }
      }
    }
  }
  return anchors;
}

/**
 * Partitions remote REST review threads into:
 * - `anchored`: `line` is non-null and appears in the current unified diff.
 * - `unanchored`: `line` is null (outdated) or outside the current diff.
 */
export function partitionReviewThreads(
  patch: string,
  threads: readonly PullRequestCommentThread[],
): {
  anchored: PullRequestCommentThread[];
  unanchored: PullRequestCommentThread[];
} {
  const anchors = diffLineAnchors(patch);
  const anchored: PullRequestCommentThread[] = [];
  const unanchored: PullRequestCommentThread[] = [];

  for (const thread of threads) {
    if (
      thread.line != null &&
      thread.line > 0 &&
      anchors.has(remoteAnchorKey(thread.path, thread.side, thread.line))
    ) {
      anchored.push(thread);
    } else {
      unanchored.push(thread);
    }
  }

  return { anchored, unanchored };
}

export type PrConversationEntry =
  | { kind: "comment"; timestamp: string; comment: PullRequestComment }
  | { kind: "review"; timestamp: string; review: PullRequestReview };

/**
 * Merges top-level issue comments and submitted review summaries into a single
 * chronological conversation timeline.
 */
export function buildPrConversationTimeline(detail: PullRequestDetail): PrConversationEntry[] {
  const entries: PrConversationEntry[] = [];
  for (const comment of detail.comments ?? []) {
    entries.push({
      kind: "comment",
      timestamp: comment.created_at || comment.updated_at || "",
      comment,
    });
  }
  for (const review of detail.reviews ?? []) {
    entries.push({
      kind: "review",
      timestamp: review.submitted_at || "",
      review,
    });
  }
  entries.sort((a, b) => a.timestamp.localeCompare(b.timestamp));
  return entries;
}

/** Formats a GitHub review state into a readable label and design-system tone. */
export function formatReviewState(state: string): { label: string; tone: "ok" | "danger" | "neutral" } {
  switch (state.toUpperCase()) {
    case "APPROVED":
      return { label: "Approved", tone: "ok" };
    case "CHANGES_REQUESTED":
      return { label: "Changes requested", tone: "danger" };
    case "DISMISSED":
      return { label: "Dismissed", tone: "neutral" };
    case "COMMENTED":
      return { label: "Commented", tone: "neutral" };
    default:
      return { label: state.toLowerCase().replace(/_/g, " ") || "Reviewed", tone: "neutral" };
  }
}

/** Formats an ISO-8601 timestamp as relative time, returning "" if invalid. */
export function formatIsoRelative(iso: string): string {
  if (!iso) return "";
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) return "";
  return formatRelativeTime(Math.floor(ms / 1000));
}
