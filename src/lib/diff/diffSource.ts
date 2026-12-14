import type { AddReviewCommentInput, ReviewComment, ReviewCommentSide } from "./reviewComments";
import type { PullRequestFile } from "../github/types";

export type DiffSourceFileStatus =
  | "added"
  | "deleted"
  | "modified"
  | "renamed"
  | "copied"
  | "binary"
  | "unknown";

export interface DiffSourceFile {
  path: string;
  oldPath?: string | null;
  status: DiffSourceFileStatus;
  additions?: number;
  deletions?: number;
  binary?: boolean;
  /** Optional 1-based page number hint for paginated PR file fetching. */
  page?: number;
}

/**
 * Abstract diff input shared across local git diffs (`DiffViewer`),
 * paginated GitHub pull request reviews (`PullRequestDetail`), and agent
 * turn checkpoints (`TurnCheckpointsPanel`).
 */
export interface DiffSource {
  kind: "local" | "pr" | "checkpoint" | "patch";
  /** Unified diff text to render (whole patch or currently selected file). */
  patch: string;
  /** Fallback title when the diff has no `diff --git` header. */
  title?: string;
  /** Currently active file path (for rail selection & language detection). */
  selectedFilePath?: string | null;
  /** Hides staging/mutating controls when true. */
  readOnly?: boolean;
  truncated?: boolean;
  truncationReason?: string | null;
  redacted?: boolean;
  totalBytes?: number;
  /** Loading / error state for lazy per-file fetching. */
  loading?: boolean;
  error?: string | null;
  onRetry?: () => void;
  /** Optional external file manifest (e.g. paginated GitHub PR files). */
  files?: readonly DiffSourceFile[];
  totalFileCount?: number;
  hasMoreFiles?: boolean;
  loadingMoreFiles?: boolean;
  onLoadMoreFiles?: () => void;
  onSelectFile?: (file: DiffSourceFile) => void;
  /** Inline review comment anchoring. */
  comments?: readonly ReviewComment[];
  onAddComment?: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
  onRemoveComment?: (id: string) => void;
  emptyMessage?: string;
}

export function normalizePrFileStatus(status: string): DiffSourceFileStatus {
  switch (status.toLowerCase()) {
    case "added":
      return "added";
    case "removed":
    case "deleted":
      return "deleted";
    case "renamed":
      return "renamed";
    case "copied":
      return "copied";
    case "modified":
    case "changed":
      return "modified";
    default:
      return "unknown";
  }
}

export function mapPrFilesToDiffSourceFiles(
  files: readonly PullRequestFile[],
  page: number,
): DiffSourceFile[] {
  return files.map((file) => ({
    path: file.filename,
    oldPath: file.previous_filename,
    status: normalizePrFileStatus(file.status),
    additions: file.additions,
    deletions: file.deletions,
    page,
  }));
}

export function commentLineKey(
  filePath: string,
  side: ReviewCommentSide,
  lineNumber: number,
): string {
  return `${filePath}\u0000${side}\u0000${lineNumber}`;
}

/**
 * Pre-indexes review comment counts per `(filePath, side, lineNumber)` so
 * per-row lookups during virtualized rendering run in O(1) instead of
 * scanning `reviewComments.filter(...)` on every visible row.
 */
export function countReviewCommentsByLine(
  comments: readonly ReviewComment[],
): Map<string, number> {
  const counts = new Map<string, number>();
  for (const c of comments) {
    const start = Math.max(1, c.startLine);
    const end = Math.max(start, c.endLine);
    // Guard against pathological ranges so indexing stays bounded.
    const cappedEnd = Math.min(end, start + 5_000);
    for (let ln = start; ln <= cappedEnd; ln += 1) {
      const key = commentLineKey(c.filePath, c.side, ln);
      counts.set(key, (counts.get(key) ?? 0) + 1);
    }
  }
  return counts;
}

/**
 * Pre-indexes review comment arrays per `(filePath, side, lineNumber)` for O(1)
 * inline thread rendering.
 */
export function indexReviewCommentsByLine(
  comments: readonly ReviewComment[],
): Map<string, ReviewComment[]> {
  const byLine = new Map<string, ReviewComment[]>();
  for (const c of comments) {
    const key = commentLineKey(c.filePath, c.side, Math.max(1, c.startLine));
    const list = byLine.get(key);
    if (list) list.push(c);
    else byLine.set(key, [c]);
  }
  return byLine;
}

export function countReviewCommentsByFile(
  comments: readonly ReviewComment[],
): Map<string, number> {
  const counts = new Map<string, number>();
  for (const c of comments) {
    counts.set(c.filePath, (counts.get(c.filePath) ?? 0) + 1);
  }
  return counts;
}
