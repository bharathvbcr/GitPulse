/**
 * Single-pass row flattening for virtualized `UnifiedPatchView` rendering and
 * adapter helpers for paginated GitHub PR file manifests.
 */

import type { PullRequestFileEntry } from "../github/types";
import {
  getFileCommentCount,
  getLineComments,
  type CommentIndex,
} from "./commentIndex";
import type { ReviewComment, ReviewCommentSide } from "./reviewComments";
import {
  splitUnifiedPatch,
  type UnifiedDiffLine,
  type UnifiedFileStatus,
  type UnifiedPatchFile,
} from "./unifiedPatch";

export interface UnifiedPatchFileLoadState {
  loading?: boolean;
  error?: string | null;
  truncated?: boolean;
  totalBytes?: number;
  patchMissing?: boolean;
}

export interface IndexedUnifiedPatchFile {
  readonly file: UnifiedPatchFile;
  readonly key: string;
}

export type UnifiedPatchRow =
  | {
      readonly kind: "file-header";
      readonly key: string;
      readonly fileKey: string;
      readonly file: UnifiedPatchFile;
      readonly open: boolean;
      readonly commentCount: number;
    }
  | {
      readonly kind: "file-notice";
      readonly key: string;
      readonly fileKey: string;
      readonly message: string;
      readonly tone: "muted" | "warn" | "danger";
      readonly retryFilePath?: string;
    }
  | {
      readonly kind: "hunk-header";
      readonly key: string;
      readonly fileKey: string;
      readonly header: string;
    }
  | {
      readonly kind: "diff-line";
      readonly key: string;
      readonly fileKey: string;
      readonly filePath: string;
      readonly line: UnifiedDiffLine;
      readonly side: ReviewCommentSide;
      readonly lineNum: number;
      readonly commentCount: number;
    }
  | {
      readonly kind: "inline-comment";
      readonly key: string;
      readonly fileKey: string;
      readonly comment: ReviewComment;
    };

function mapGitHubFileStatus(status: string): UnifiedFileStatus {
  switch (status.toLowerCase()) {
    case "added":
      return "added";
    case "removed":
    case "deleted":
      return "deleted";
    case "renamed":
    case "copied":
      return "renamed";
    default:
      return "modified";
  }
}

/**
 * Converts one GitHub REST PR file manifest entry (plus an optional on-demand
 * single-file unified diff) into a `UnifiedPatchFile` without losing file-level
 * stats when GitHub omitted the inline REST `patch`.
 */
export function parseGitHubFileEntry(
  entry: PullRequestFileEntry,
  onDemandPatch?: string | null,
): UnifiedPatchFile {
  const mappedStatus = mapGitHubFileStatus(entry.status);
  const oldPath = entry.previous_filename ?? null;

  if (onDemandPatch && onDemandPatch.length > 0) {
    const parsed = splitUnifiedPatch(onDemandPatch);
    const match =
      parsed.find((f) => f.path === entry.filename || f.oldPath === entry.filename) ??
      parsed[0];
    if (match) {
      return {
        ...match,
        path: entry.filename,
        oldPath: match.oldPath ?? oldPath,
        status: match.binary ? "binary" : mappedStatus,
        additions: entry.additions || match.additions,
        deletions: entry.deletions || match.deletions,
      };
    }
  }

  if (entry.patch && entry.patch.length > 0) {
    const syntheticHeader = [
      `diff --git a/${oldPath ?? entry.filename} b/${entry.filename}`,
      mappedStatus === "added" ? "new file mode 100644" : null,
      mappedStatus === "deleted" ? "deleted file mode 100644" : null,
      mappedStatus === "renamed" && oldPath ? `rename from ${oldPath}` : null,
      mappedStatus === "renamed" && oldPath ? `rename to ${entry.filename}` : null,
      `--- ${mappedStatus === "added" ? "/dev/null" : `a/${oldPath ?? entry.filename}`}`,
      `+++ ${mappedStatus === "deleted" ? "/dev/null" : `b/${entry.filename}`}`,
      entry.patch,
    ]
      .filter((line): line is string => line !== null)
      .join("\n");
    const parsed = splitUnifiedPatch(syntheticHeader);
    const first = parsed[0];
    if (first) {
      return {
        ...first,
        path: entry.filename,
        oldPath,
        status: first.binary ? "binary" : mappedStatus,
        additions: entry.additions,
        deletions: entry.deletions,
      };
    }
  }

  return {
    path: entry.filename,
    oldPath,
    status: mappedStatus,
    additions: entry.additions,
    deletions: entry.deletions,
    binary: false,
    hunks: [],
  };
}

function formatBytes(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${Math.round(bytes / 1024)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

/**
 * Flattens visible files, hunks, diff lines, and inline review comments into a
 * single row array in one linear O(N) pass for fixed-height `VirtualList`
 * rendering. Replaces nested unvirtualized `#each` blocks and O(H^2)
 * `priorLines` recalculation.
 */
export function flattenUnifiedPatchRows(
  indexedFiles: readonly IndexedUnifiedPatchFile[],
  isExpanded: (fileKey: string) => boolean,
  commentIndex: CommentIndex,
  fileLoadStates?: Readonly<Record<string, UnifiedPatchFileLoadState>>,
): UnifiedPatchRow[] {
  const rows: UnifiedPatchRow[] = [];

  for (const { file, key: fileKey } of indexedFiles) {
    const open = isExpanded(fileKey);
    const commentCount = getFileCommentCount(commentIndex, file.path);

    rows.push({
      kind: "file-header",
      key: `fh:${fileKey}`,
      fileKey,
      file,
      open,
      commentCount,
    });

    if (!open) continue;

    const loadState = fileLoadStates?.[file.path];
    if (loadState?.loading) {
      rows.push({
        kind: "file-notice",
        key: `fn:${fileKey}:loading`,
        fileKey,
        message: `Loading diff for ${file.path}…`,
        tone: "muted",
      });
      continue;
    }

    if (loadState?.error) {
      rows.push({
        kind: "file-notice",
        key: `fn:${fileKey}:error`,
        fileKey,
        message: loadState.error,
        tone: "danger",
        retryFilePath: file.path,
      });
      continue;
    }

    if (loadState?.patchMissing && file.hunks.length === 0 && !file.binary) {
      rows.push({
        kind: "file-notice",
        key: `fn:${fileKey}:pending`,
        fileKey,
        message: `Loading diff for ${file.path}…`,
        tone: "muted",
        retryFilePath: file.path,
      });
      continue;
    }

    if (file.binary) {
      rows.push({
        kind: "file-notice",
        key: `fn:${fileKey}:binary`,
        fileKey,
        message: "Binary file differs.",
        tone: "muted",
      });
      continue;
    }

    if (file.hunks.length === 0) {
      rows.push({
        kind: "file-notice",
        key: `fn:${fileKey}:empty`,
        fileKey,
        message: "No line hunks (mode/rename change only).",
        tone: "muted",
      });
      continue;
    }

    if (loadState?.truncated) {
      const sizeSuffix =
        loadState.totalBytes && loadState.totalBytes > 0
          ? ` (total file diff ${formatBytes(loadState.totalBytes)})`
          : "";
      rows.push({
        kind: "file-notice",
        key: `fn:${fileKey}:truncated`,
        fileKey,
        message: `File diff exceeded the per-file preview cap and was truncated${sizeSuffix}.`,
        tone: "warn",
      });
    }

    for (let hunkIdx = 0; hunkIdx < file.hunks.length; hunkIdx += 1) {
      const hunk = file.hunks[hunkIdx];
      rows.push({
        kind: "hunk-header",
        key: `hh:${fileKey}:${hunkIdx}`,
        fileKey,
        header: hunk.header,
      });

      for (let lineIdx = 0; lineIdx < hunk.lines.length; lineIdx += 1) {
        const line = hunk.lines[lineIdx];
        const side: ReviewCommentSide =
          line.kind === "del" ? "old" : line.kind === "add" ? "new" : "ctx";
        const lineNum =
          side === "old" ? (line.oldLine ?? 0) : (line.newLine ?? line.oldLine ?? 0);
        const lineComments =
          lineNum > 0 ? getLineComments(commentIndex, file.path, lineNum, side) : [];

        rows.push({
          kind: "diff-line",
          key: `dl:${fileKey}:${hunkIdx}:${lineIdx}`,
          fileKey,
          filePath: file.path,
          line,
          side,
          lineNum,
          commentCount: lineComments.length,
        });

        for (let cIdx = 0; cIdx < lineComments.length; cIdx += 1) {
          const comment = lineComments[cIdx];
          rows.push({
            kind: "inline-comment",
            key: `ic:${fileKey}:${hunkIdx}:${lineIdx}:${comment.id}`,
            fileKey,
            comment,
          });
        }
      }
    }
  }

  return rows;
}
