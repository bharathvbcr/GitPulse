/**
 * O(1) review-comment lookup index shared by `UnifiedPatchView` and `DiffViewer`.
 *
 * Pre-indexes anchored comments once per comment-list change so row renderers
 * never run per-row or per-file linear `.filter(...)` scans across the diff.
 */

import type { ReviewComment, ReviewCommentSide } from "./reviewComments";

const EMPTY_COMMENTS: readonly ReviewComment[] = Object.freeze([]);
/** Safety cap on range expansion per comment so a pathological range cannot blow up memory. */
const MAX_INDEXED_RANGE_SPAN = 5_000;

export interface CommentIndex {
  readonly byFileCount: ReadonlyMap<string, number>;
  readonly byAnchor: ReadonlyMap<string, readonly ReviewComment[]>;
}

/** Stable map key for one anchored diff line. */
export function commentAnchorKey(
  filePath: string,
  lineNumber: number,
  side: ReviewCommentSide,
): string {
  return `${filePath}\u0000${side}\u0000${lineNumber}`;
}

/** Builds O(1) lookup maps keyed by file path and by `(filePath, side, lineNumber)`. */
export function buildCommentIndex(comments: readonly ReviewComment[]): CommentIndex {
  const byFileCount = new Map<string, number>();
  const byAnchor = new Map<string, ReviewComment[]>();

  for (const comment of comments) {
    byFileCount.set(comment.filePath, (byFileCount.get(comment.filePath) ?? 0) + 1);

    const start = Math.max(1, Math.floor(comment.startLine));
    const rawEnd = Math.max(start, Math.floor(comment.endLine));
    const end = Math.min(rawEnd, start + MAX_INDEXED_RANGE_SPAN - 1);

    for (let line = start; line <= end; line += 1) {
      const key = commentAnchorKey(comment.filePath, line, comment.side);
      let bucket = byAnchor.get(key);
      if (!bucket) {
        bucket = [];
        byAnchor.set(key, bucket);
      }
      bucket.push(comment);
    }
  }

  return { byFileCount, byAnchor };
}

/** Returns the number of anchored comments on `filePath` in O(1) time. */
export function getFileCommentCount(index: CommentIndex, filePath: string): number {
  return index.byFileCount.get(filePath) ?? 0;
}

/** Returns all anchored comments for `(filePath, lineNumber, side)` in O(1) time. */
export function getLineComments(
  index: CommentIndex,
  filePath: string,
  lineNumber: number,
  side: ReviewCommentSide,
): readonly ReviewComment[] {
  if (lineNumber <= 0) return EMPTY_COMMENTS;
  return index.byAnchor.get(commentAnchorKey(filePath, lineNumber, side)) ?? EMPTY_COMMENTS;
}

/** Returns the number of anchored comments for `(filePath, lineNumber, side)` in O(1) time. */
export function getLineCommentCount(
  index: CommentIndex,
  filePath: string,
  lineNumber: number,
  side: ReviewCommentSide,
): number {
  return getLineComments(index, filePath, lineNumber, side).length;
}
