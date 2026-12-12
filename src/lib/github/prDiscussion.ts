/**
 * Pure helpers for pull request conversation timelines and anchoring remote
 * GraphQL inline review threads onto unified diff lines.
 */
import type { UnifiedPatchFile } from "../diff/unifiedPatch";
import { formatRelativeTime } from "../format";
import type {
  PullRequestDiscussion,
  PullRequestIssueComment,
  PullRequestReview,
  PullRequestReviewThread,
} from "./types";

export type DiscussionTimelineItem =
  | {
      kind: "comment";
      id: string;
      timestamp: string;
      comment: PullRequestIssueComment;
    }
  | {
      kind: "review";
      id: string;
      timestamp: string;
      review: PullRequestReview;
    }
  | {
      kind: "thread";
      id: string;
      timestamp: string;
      thread: PullRequestReviewThread;
    };

/**
 * Merges issue comments, submitted reviews, and inline review threads into
 * ascending chronological order. Items with missing or unparseable timestamps
 * sort stably after dated items.
 */
export function buildDiscussionTimeline(discussion: PullRequestDiscussion): DiscussionTimelineItem[] {
  const items: Array<{ item: DiscussionTimelineItem; ms: number; order: number }> = [];
  let order = 0;

  const parseMs = (iso: string): number => {
    if (!iso) return Number.POSITIVE_INFINITY;
    const ms = Date.parse(iso);
    return Number.isNaN(ms) ? Number.POSITIVE_INFINITY : ms;
  };

  for (const comment of discussion.comments) {
    const timestamp = comment.created_at;
    items.push({
      item: { kind: "comment", id: `comment:${comment.id || order}`, timestamp, comment },
      ms: parseMs(timestamp),
      order: order++,
    });
  }

  for (const review of discussion.reviews) {
    const timestamp = review.submitted_at;
    items.push({
      item: { kind: "review", id: `review:${review.id || order}`, timestamp, review },
      ms: parseMs(timestamp),
      order: order++,
    });
  }

  for (const thread of discussion.review_threads) {
    const timestamp = thread.comments[0]?.created_at ?? "";
    items.push({
      item: { kind: "thread", id: `thread:${thread.id || order}`, timestamp, thread },
      ms: parseMs(timestamp),
      order: order++,
    });
  }

  items.sort((a, b) => (a.ms !== b.ms ? a.ms - b.ms : a.order - b.order));
  return items.map((entry) => entry.item);
}

/** Human-readable relative timestamp for an ISO-8601 GitHub timestamp. */
export function formatDiscussionTimestamp(iso: string, nowSec?: number): string {
  if (!iso) return "";
  const ms = Date.parse(iso);
  if (Number.isNaN(ms)) return iso;
  return formatRelativeTime(Math.floor(ms / 1000), nowSec);
}

/** Display label and chip tone for a GitHub GraphQL PullRequestReviewState. */
export function formatReviewState(state: string): { label: string; tone: "ok" | "danger" | "warn" | "neutral" } {
  switch (state.toUpperCase()) {
    case "APPROVED":
      return { label: "Approved", tone: "ok" };
    case "CHANGES_REQUESTED":
      return { label: "Changes requested", tone: "danger" };
    case "DISMISSED":
      return { label: "Dismissed", tone: "warn" };
    case "COMMENTED":
      return { label: "Commented", tone: "neutral" };
    default:
      return { label: state ? state.toLowerCase().replace(/_/g, " ") : "Reviewed", tone: "neutral" };
  }
}

/** Summarizes which GraphQL discussion connections hit the fetch cap. */
export function discussionTruncationSummary(discussion: PullRequestDiscussion): string | null {
  const parts: string[] = [];
  if (discussion.comments_truncated) parts.push("comments");
  if (discussion.reviews_truncated) parts.push("reviews");
  if (discussion.threads_truncated) parts.push("review threads");
  if (parts.length === 0) return null;
  return `More ${parts.join(", ")} exist on GitHub than shown here; open the pull request on GitHub to see the full discussion.`;
}

export interface AnchoredThreadsResult {
  /** Threads anchored to a specific diff row key (`${fileIdx}:${file.path}:${hunkIdx}:${lineIdx}`). */
  byRowKey: Map<string, PullRequestReviewThread[]>;
  /** Count of anchored remote threads per file path. */
  countByFile: Map<string, number>;
  /** Threads that are outdated, have no current line, or whose line is absent from the diff. */
  unanchored: PullRequestReviewThread[];
}

/**
 * Matches remote GraphQL review threads to parsed unified diff rows.
 *
 * Outdated threads, threads with `line === null`, and threads whose file/line
 * is not present in the current unified diff (including when the diff was
 * truncated) are placed in `unanchored` so no remote feedback is silently lost.
 */
export function anchorReviewThreads(
  files: readonly UnifiedPatchFile[],
  threads: readonly PullRequestReviewThread[],
): AnchoredThreadsResult {
  const byRowKey = new Map<string, PullRequestReviewThread[]>();
  const countByFile = new Map<string, number>();
  const unanchored: PullRequestReviewThread[] = [];

  if (threads.length === 0) {
    return { byRowKey, countByFile, unanchored };
  }

  // Index each file's visible lines by (path, side, lineNum) -> rowKey.
  // Context lines appear on both LEFT (oldLine) and RIGHT (newLine); specific
  // del/add lines take priority when both exist.
  const leftLineIndex = new Map<string, string>();
  const rightLineIndex = new Map<string, string>();

  for (let fileIdx = 0; fileIdx < files.length; fileIdx += 1) {
    const file = files[fileIdx];
    const fileKey = `${fileIdx}:${file.path}`;
    const candidatePaths = file.oldPath && file.oldPath !== file.path ? [file.path, file.oldPath] : [file.path];

    for (let hunkIdx = 0; hunkIdx < file.hunks.length; hunkIdx += 1) {
      const hunk = file.hunks[hunkIdx];
      for (let lineIdx = 0; lineIdx < hunk.lines.length; lineIdx += 1) {
        const line = hunk.lines[lineIdx];
        if (line.kind === "meta") continue;
        const rowKey = `${fileKey}:${hunkIdx}:${lineIdx}`;
        for (const p of candidatePaths) {
          if (line.oldLine !== null) {
            const k = `${p}\0${line.oldLine}`;
            if (line.kind === "del" || !leftLineIndex.has(k)) {
              leftLineIndex.set(k, rowKey);
            }
          }
          if (line.newLine !== null) {
            const k = `${p}\0${line.newLine}`;
            if (line.kind === "add" || !rightLineIndex.has(k)) {
              rightLineIndex.set(k, rowKey);
            }
          }
        }
      }
    }
  }

  for (const thread of threads) {
    if (thread.is_outdated || thread.line === null || thread.line <= 0) {
      unanchored.push(thread);
      continue;
    }
    const lookupKey = `${thread.path}\0${thread.line}`;
    const isLeft = thread.diff_side.toUpperCase() === "LEFT";
    const rowKey = isLeft
      ? leftLineIndex.get(lookupKey)
      : (rightLineIndex.get(lookupKey) ?? leftLineIndex.get(lookupKey));

    if (!rowKey) {
      unanchored.push(thread);
      continue;
    }

    const bucket = byRowKey.get(rowKey);
    if (bucket) {
      bucket.push(thread);
    } else {
      byRowKey.set(rowKey, [thread]);
    }
    countByFile.set(thread.path, (countByFile.get(thread.path) ?? 0) + 1);
  }

  return { byRowKey, countByFile, unanchored };
}
