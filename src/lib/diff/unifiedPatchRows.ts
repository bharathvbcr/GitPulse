/**
 * Pure row-flattening and O(1) comment indexing for `UnifiedPatchView.svelte`.
 *
 * Keeps all diff lines, headers, comments, composers, and expansion controls
 * in a single flat `PatchDisplayRow[]` array so `VirtualList` can window over
 * arbitrarily large multi-file patches in linear time.
 */

import type {
  ExpandedUnifiedDiffHunk,
  UnifiedDiffLine,
  UnifiedLinePosition,
  UnifiedPatchFile,
} from "./unifiedPatch";
import type { ReviewComment, ReviewCommentSide } from "./reviewComments";
import type { PendingReviewComment, PullRequestReviewThread } from "../github/types";

export const SOFT_LINE_LIMIT = 400;
export const LINE_CHUNK_SIZE = 400;

export interface DraftCommentAnchor {
  fileKey: string;
  filePath: string;
  startLine: number;
  endLine: number;
  side: ReviewCommentSide;
  snippet: string;
  /** First and last selected rows (hunk/line indexes) of a Shift-click range. */
  startPos: UnifiedLinePosition;
  endPos: UnifiedLinePosition;
  /** Row the composer renders under: the last line of the range. */
  rowKey: string;
}

export interface CommentIndexes {
  /** Comments covering `${filePath}:${side}:${lineNumber}` (every line of a range) for O(1) lookup. */
  byLine: Map<string, ReviewComment[]>;
  /** Comments keyed by their range's last line: each renders once, under that line. */
  anchoredAt: Map<string, ReviewComment[]>;
  /** Total comment count keyed by `filePath` for O(1) header badge lookup. */
  byFile: Map<string, number>;
}

export function lineCommentKey(filePath: string, side: ReviewCommentSide, lineNumber: number): string {
  return `${filePath}:${side}:${lineNumber}`;
}

/** Builds O(1) per-line and per-file comment lookup maps in a single pass. */
export function buildCommentIndexes(comments: readonly ReviewComment[]): CommentIndexes {
  const byLine = new Map<string, ReviewComment[]>();
  const anchoredAt = new Map<string, ReviewComment[]>();
  const byFile = new Map<string, number>();

  for (const comment of comments) {
    byFile.set(comment.filePath, (byFile.get(comment.filePath) ?? 0) + 1);
    const start = Math.max(1, Math.floor(comment.startLine));
    const end = Math.max(start, Math.floor(comment.endLine));
    // Guard against pathological multi-million-line ranges while covering all normal selections.
    const cappedEnd = Math.min(end, start + 1_000);
    const anchorKey = lineCommentKey(comment.filePath, comment.side, end);
    const anchored = anchoredAt.get(anchorKey);
    if (anchored) {
      anchored.push(comment);
    } else {
      anchoredAt.set(anchorKey, [comment]);
    }
    for (let line = start; line <= cappedEnd; line += 1) {
      const k = lineCommentKey(comment.filePath, comment.side, line);
      const bucket = byLine.get(k);
      if (bucket) {
        bucket.push(comment);
      } else {
        byLine.set(k, [comment]);
      }
    }
  }

  return { byLine, anchoredAt, byFile };
}

export type PatchDisplayRow =
  | {
      kind: "file-header";
      key: string;
      fileKey: string;
      file: UnifiedPatchFile;
      expanded: boolean;
      commentCount: number;
    }
  | {
      kind: "file-message";
      key: string;
      fileKey: string;
      filePath: string;
      message: string;
      tone: "muted" | "warn" | "danger";
      actionLabel?: string;
    }
  | {
      kind: "hunk-header";
      key: string;
      fileKey: string;
      header: string;
      filePath: string;
      hunkIdx: number;
      /** Whether this hunk's header offers context-expansion controls. */
      expandable: boolean;
      /** Lines still available above (0 = none); see `expandUnifiedPatchFile`. */
      canExpandAbove: number;
      canExpandBelow: boolean;
      canExpandBelowCount: number | null;
    }
  | {
      kind: "diff-line";
      key: string;
      fileKey: string;
      filePath: string;
      hunkIdx: number;
      lineIdx: number;
      line: UnifiedDiffLine;
      side: ReviewCommentSide;
      lineNum: number;
    }
  | {
      kind: "inline-comment";
      key: string;
      fileKey: string;
      comment: ReviewComment;
    }
  | {
      kind: "review-thread";
      key: string;
      fileKey: string;
      thread: PullRequestReviewThread;
    }
  | {
      kind: "pending-comment";
      key: string;
      fileKey: string;
      comment: PendingReviewComment;
    }
  | {
      kind: "comment-composer";
      key: string;
      fileKey: string;
      anchor: DraftCommentAnchor;
    }
  | {
      kind: "file-expand-lines";
      key: string;
      fileKey: string;
      filePath: string;
      shownLines: number;
      totalLines: number;
      remaining: number;
      nextStep: number;
    };

export interface IndexedPatchFile {
  file: UnifiedPatchFile;
  key: string;
}

export interface FlattenPatchRowsOptions {
  indexedFiles: readonly IndexedPatchFile[];
  isExpanded: (fileKey: string) => boolean;
  lineLimits: Readonly<Record<string, number>>;
  commentIndexes: CommentIndexes;
  draftAnchor: DraftCommentAnchor | null;
  loadingFilePaths?: ReadonlySet<string>;
  filePatchErrors?: Readonly<Record<string, string>>;
  filePatchNotices?: Readonly<Record<string, string>>;
  hasOnLoadFilePatch?: boolean;
  softLineLimit?: number;
  lineChunkSize?: number;
  /** Published GitHub review threads anchored to a diff line, rendered after the line. */
  threadsForLine?: (filePath: string, line: UnifiedDiffLine) => readonly PullRequestReviewThread[];
  /** Anchored GitHub review thread count per file, added to the header badge. */
  threadCountForFile?: (filePath: string) => number;
  /** The viewer's GitHub PENDING draft review comments anchored to a diff line. */
  pendingForLine?: (filePath: string, line: UnifiedDiffLine) => readonly PendingReviewComment[];
  /** Render hunk-header context-expansion controls (needs a `loadFileLines` source). */
  contextExpansion?: boolean;
}

/**
 * Flattens visible files, hunks, lines, inline comments, composers, and soft-cap
 * expansion footers into a single virtualizable `PatchDisplayRow[]` in O(emitted rows).
 */
export function flattenPatchDisplayRows(options: FlattenPatchRowsOptions): PatchDisplayRow[] {
  const {
    indexedFiles,
    isExpanded,
    lineLimits,
    commentIndexes,
    draftAnchor,
    loadingFilePaths,
    filePatchErrors,
    filePatchNotices,
    hasOnLoadFilePatch = false,
    softLineLimit = SOFT_LINE_LIMIT,
    lineChunkSize = LINE_CHUNK_SIZE,
    threadsForLine,
    threadCountForFile,
    pendingForLine,
    contextExpansion = false,
  } = options;

  const rows: PatchDisplayRow[] = [];

  for (const { file, key } of indexedFiles) {
    const expanded = isExpanded(key);
    rows.push({
      kind: "file-header",
      key: `fh:${key}`,
      fileKey: key,
      file,
      expanded,
      commentCount:
        (commentIndexes.byFile.get(file.path) ?? 0) + (threadCountForFile?.(file.path) ?? 0),
    });

    if (!expanded) continue;

    const patchError = filePatchErrors?.[file.path];
    if (patchError) {
      rows.push({
        kind: "file-message",
        key: `fm:err:${key}`,
        fileKey: key,
        filePath: file.path,
        message: patchError,
        tone: "danger",
        actionLabel: hasOnLoadFilePatch ? "Retry" : undefined,
      });
      continue;
    }

    if (loadingFilePaths?.has(file.path)) {
      rows.push({
        kind: "file-message",
        key: `fm:loading:${key}`,
        fileKey: key,
        filePath: file.path,
        message: `Loading patch for ${file.path}…`,
        tone: "muted",
      });
      continue;
    }

    if (file.patchLoaded === false) {
      rows.push({
        kind: "file-message",
        key: `fm:unloaded:${key}`,
        fileKey: key,
        filePath: file.path,
        message: "GitHub omitted this file's inline patch because it is large.",
        tone: "muted",
        actionLabel: hasOnLoadFilePatch ? "Load patch" : undefined,
      });
      continue;
    }

    const patchNotice = filePatchNotices?.[file.path];
    if (patchNotice) {
      rows.push({
        kind: "file-message",
        key: `fm:notice:${key}`,
        fileKey: key,
        filePath: file.path,
        message: patchNotice,
        tone: "warn",
      });
    }

    if (file.binary) {
      rows.push({
        kind: "file-message",
        key: `fm:bin:${key}`,
        fileKey: key,
        filePath: file.path,
        message: "Binary file differs.",
        tone: "muted",
      });
      continue;
    }

    if (file.hunks.length === 0) {
      rows.push({
        kind: "file-message",
        key: `fm:empty:${key}`,
        fileKey: key,
        filePath: file.path,
        message: "No line hunks (mode/rename change only).",
        tone: "muted",
      });
      continue;
    }

    const totalLines = file.totalLines;
    const limit = lineLimits[key] ?? softLineLimit;
    const shownLines = Math.min(limit, totalLines);
    const remaining = Math.max(0, totalLines - shownLines);

    for (let hunkIdx = 0; hunkIdx < file.hunks.length; hunkIdx += 1) {
      const hunk = file.hunks[hunkIdx];
      const priorLines = hunk.startLineOffset;
      if (priorLines >= limit) break;

      const bounds = hunk as Partial<ExpandedUnifiedDiffHunk>;
      rows.push({
        kind: "hunk-header",
        key: `hh:${key}:${hunkIdx}`,
        fileKey: key,
        header: hunk.header,
        filePath: file.path,
        hunkIdx,
        expandable: contextExpansion && file.status !== "deleted" && !file.binary,
        canExpandAbove: bounds.canExpandAbove ?? 0,
        canExpandBelow: bounds.canExpandBelow ?? false,
        canExpandBelowCount: bounds.canExpandBelowCount ?? null,
      });

      const maxInHunk = Math.min(hunk.lines.length, limit - priorLines);
      for (let lineIdx = 0; lineIdx < maxInHunk; lineIdx += 1) {
        const line = hunk.lines[lineIdx];
        const side: ReviewCommentSide =
          line.kind === "del" ? "old" : line.kind === "add" ? "new" : "ctx";
        const lineNum =
          side === "old" ? (line.oldLine ?? 0) : (line.newLine ?? line.oldLine ?? 0);
        const rowKey = `${key}:${hunkIdx}:${lineIdx}`;

        rows.push({
          kind: "diff-line",
          key: `dl:${rowKey}`,
          fileKey: key,
          filePath: file.path,
          hunkIdx,
          lineIdx,
          line,
          side,
          lineNum,
        });

        if (threadsForLine) {
          for (const thread of threadsForLine(file.path, line)) {
            rows.push({
              kind: "review-thread",
              key: `rt:${rowKey}:${thread.id}`,
              fileKey: key,
              thread,
            });
          }
        }

        if (pendingForLine) {
          for (const pending of pendingForLine(file.path, line)) {
            rows.push({
              kind: "pending-comment",
              key: `pc:${rowKey}:${pending.id}`,
              fileKey: key,
              comment: pending,
            });
          }
        }

        if (lineNum > 0) {
          const lineComments = commentIndexes.anchoredAt.get(
            lineCommentKey(file.path, side, lineNum),
          );
          if (lineComments) {
            for (const comment of lineComments) {
              rows.push({
                kind: "inline-comment",
                key: `ic:${rowKey}:${comment.id}`,
                fileKey: key,
                comment,
              });
            }
          }
        }

        if (draftAnchor?.rowKey === rowKey) {
          rows.push({
            kind: "comment-composer",
            key: `cc:${rowKey}`,
            fileKey: key,
            anchor: draftAnchor,
          });
        }
      }
    }

    if (remaining > 0) {
      rows.push({
        kind: "file-expand-lines",
        key: `fe:${key}`,
        fileKey: key,
        filePath: file.path,
        shownLines,
        totalLines,
        remaining,
        nextStep: Math.min(lineChunkSize, remaining),
      });
    }
  }

  return rows;
}
