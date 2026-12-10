/**
 * O(1) spatial index for inline review comments, keyed by file path and
 * `(side, lineNumber)` so diff rendering scales independently of total
 * comment count instead of scanning `comments.filter(...)` per rendered line.
 */

import type { ReviewComment, ReviewCommentSide } from "./reviewComments";

const EMPTY_COMMENTS: readonly ReviewComment[] = Object.freeze([]);

export interface CommentIndex {
  readonly byFileAndLine: ReadonlyMap<string, ReadonlyMap<string, readonly ReviewComment[]>>;
  readonly fileCounts: ReadonlyMap<string, number>;
  readonly total: number;
}

export const EMPTY_COMMENT_INDEX: CommentIndex = Object.freeze({
  byFileAndLine: new Map(),
  fileCounts: new Map(),
  total: 0,
});

function lineBucketKey(side: ReviewCommentSide, lineNumber: number): string {
  return `${side}:${lineNumber}`;
}

/**
 * Indexes review comments by `filePath` and `(side, lineNumber)` in a single
 * pass. Multi-line range comments (`startLine..=endLine`) are indexed on every
 * covered line (capped at a sane span so pathological ranges stay bounded).
 */
export function buildCommentIndex(comments: readonly ReviewComment[]): CommentIndex {
  if (comments.length === 0) return EMPTY_COMMENT_INDEX;

  const byFileAndLine = new Map<string, Map<string, ReviewComment[]>>();
  const fileCounts = new Map<string, number>();

  for (const comment of comments) {
    fileCounts.set(comment.filePath, (fileCounts.get(comment.filePath) ?? 0) + 1);

    let fileMap = byFileAndLine.get(comment.filePath);
    if (!fileMap) {
      fileMap = new Map<string, ReviewComment[]>();
      byFileAndLine.set(comment.filePath, fileMap);
    }

    const start = Math.max(1, Math.floor(comment.startLine));
    const end = Math.min(start + 1_000, Math.max(start, Math.floor(comment.endLine)));
    for (let line = start; line <= end; line += 1) {
      const key = lineBucketKey(comment.side, line);
      let bucket = fileMap.get(key);
      if (!bucket) {
        bucket = [];
        fileMap.set(key, bucket);
      }
      bucket.push(comment);
    }
  }

  return {
    byFileAndLine,
    fileCounts,
    total: comments.length,
  };
}

/** O(1) lookup of review comments anchored at `(filePath, lineNumber, side)`. */
export function lookupLineComments(
  index: CommentIndex,
  filePath: string,
  lineNumber: number,
  side: ReviewCommentSide,
): readonly ReviewComment[] {
  if (index.total === 0 || lineNumber <= 0) return EMPTY_COMMENTS;
  const fileMap = index.byFileAndLine.get(filePath);
  if (!fileMap) return EMPTY_COMMENTS;
  return fileMap.get(lineBucketKey(side, lineNumber)) ?? EMPTY_COMMENTS;
}

/** O(1) lookup of total review comments anchored on `filePath`. */
export function lookupFileCommentCount(index: CommentIndex, filePath: string): number {
  if (index.total === 0) return 0;
  return index.fileCounts.get(filePath) ?? 0;
}
