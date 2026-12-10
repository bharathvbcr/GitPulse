/**
 * Shared diff line-anchoring helpers for review comments across DiffViewer,
 * MaviChanges, and MaviReviewWorkspace.
 *
 * Centralizing anchor resolution, range aggregation, and per-file/per-line
 * comment lookups ensures all review surfaces share one contract with
 * `reviewCommentsStore`.
 */
import type { ReviewComment, ReviewCommentSide } from "./reviewComments";

export interface LineAnchor {
  readonly filePath: string;
  readonly lineNumber: number;
  readonly side: ReviewCommentSide;
  readonly snippet: string;
}

export interface CommentComposerTarget {
  readonly filePath: string;
  readonly startLine: number;
  readonly endLine: number;
  readonly side: ReviewCommentSide;
  readonly snippet: string;
}

/** Canonical `reviewCommentsStore` scope key for a Mavi thread. */
export function maviReviewScopeKey(threadKey: string): string {
  return `mavi:${threadKey}`;
}

/** Counts anchored review comments grouped by repo-relative file path. */
export function countReviewCommentsByFile(comments: readonly ReviewComment[]): Map<string, number> {
  const counts = new Map<string, number>();
  for (const comment of comments) {
    counts.set(comment.filePath, (counts.get(comment.filePath) ?? 0) + 1);
  }
  return counts;
}

/** Returns all comments whose anchor range covers a given file, line, and side. */
export function commentsForAnchoredLine(
  comments: readonly ReviewComment[],
  filePath: string,
  lineNumber: number,
  side: ReviewCommentSide,
): ReviewComment[] {
  if (comments.length === 0 || lineNumber <= 0) return [];
  return comments.filter(
    (c) =>
      c.filePath === filePath &&
      c.side === side &&
      lineNumber >= c.startLine &&
      lineNumber <= c.endLine,
  );
}

/** Builds a single-line composer target from a resolved line anchor. */
export function composerTargetFromLine(anchor: LineAnchor): CommentComposerTarget {
  return {
    filePath: anchor.filePath,
    startLine: anchor.lineNumber,
    endLine: anchor.lineNumber,
    side: anchor.side,
    snippet: anchor.snippet,
  };
}

/**
 * Aggregates a sorted selection of line anchors into a single-file composer
 * target spanning `[minLine, maxLine]` of the first anchor's file.
 */
export function composerTargetFromSelection(
  anchors: readonly LineAnchor[],
): CommentComposerTarget | null {
  if (anchors.length === 0) return null;
  const first = anchors[0]!;
  const sameFile = anchors.filter((a) => a.filePath === first.filePath);
  const startLine = Math.min(...sameFile.map((a) => a.lineNumber));
  const endLine = Math.max(...sameFile.map((a) => a.lineNumber));
  return {
    filePath: first.filePath,
    startLine,
    endLine,
    side: first.side,
    snippet: sameFile.map((a) => a.snippet).join("\n"),
  };
}

/** Formats `filePath:startLine[-endLine]` for UI labels and badges. */
export function formatAnchorRange(
  target: Pick<CommentComposerTarget, "filePath" | "startLine" | "endLine">,
): string {
  return target.endLine > target.startLine
    ? `${target.filePath}:${target.startLine}-${target.endLine}`
    : `${target.filePath}:${target.startLine}`;
}
