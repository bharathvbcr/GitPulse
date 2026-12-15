import type { ReviewComment, ReviewCommentSide } from "./reviewComments";

/** Upper bound on line-range expansion per comment so pathological ranges cannot exhaust memory. */
export const MAX_INDEXED_COMMENT_RANGE = 500;

export function commentLineKey(
  filePath: string,
  side: ReviewCommentSide,
  lineNumber: number,
): string {
  return `${filePath}\u0000${side}\u0000${lineNumber}`;
}

export interface ReviewCommentIndex {
  readonly byLine: ReadonlyMap<string, readonly ReviewComment[]>;
  readonly byFile: ReadonlyMap<string, number>;
  readonly total: number;
  forLine(filePath: string, side: ReviewCommentSide, lineNumber: number): readonly ReviewComment[];
  countForLine(filePath: string, side: ReviewCommentSide, lineNumber: number): number;
  countForFile(filePath: string): number;
}

const EMPTY_COMMENTS: readonly ReviewComment[] = Object.freeze([]);

/**
 * Indexes review comments into an O(1) lookup map keyed by `(filePath, side, lineNumber)`
 * plus per-file totals. Multi-line comments are indexed on every line within
 * `[startLine, min(endLine, startLine + MAX_INDEXED_COMMENT_RANGE - 1)]`.
 */
export function buildReviewCommentIndex(
  comments: readonly ReviewComment[],
): ReviewCommentIndex {
  const byLine = new Map<string, ReviewComment[]>();
  const byFile = new Map<string, number>();

  for (const comment of comments) {
    byFile.set(comment.filePath, (byFile.get(comment.filePath) ?? 0) + 1);
    const start = Math.max(1, Math.floor(comment.startLine));
    const rawEnd = Math.max(start, Math.floor(comment.endLine));
    const end = Math.min(rawEnd, start + MAX_INDEXED_COMMENT_RANGE - 1);
    for (let line = start; line <= end; line += 1) {
      const key = commentLineKey(comment.filePath, comment.side, line);
      const bucket = byLine.get(key);
      if (bucket) bucket.push(comment);
      else byLine.set(key, [comment]);
    }
  }

  return {
    byLine,
    byFile,
    total: comments.length,
    forLine(filePath: string, side: ReviewCommentSide, lineNumber: number): readonly ReviewComment[] {
      if (comments.length === 0 || !filePath || lineNumber <= 0) return EMPTY_COMMENTS;
      return byLine.get(commentLineKey(filePath, side, lineNumber)) ?? EMPTY_COMMENTS;
    },
    countForLine(filePath: string, side: ReviewCommentSide, lineNumber: number): number {
      if (comments.length === 0 || !filePath || lineNumber <= 0) return 0;
      return byLine.get(commentLineKey(filePath, side, lineNumber))?.length ?? 0;
    },
    countForFile(filePath: string): number {
      if (comments.length === 0 || !filePath) return 0;
      return byFile.get(filePath) ?? 0;
    },
  };
}
