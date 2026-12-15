/**
 * Pluggable diff source abstraction for `DiffViewer.svelte`.
 *
 * Allows any diff surface (local working tree, staged index, commit history,
 * remote GitHub pull requests, or agent turn checkpoints) to render through
 * one unified `DiffViewer` without coupling to global `$repoStore` or
 * `$graphStore` state, and routes all hunk context expansion through bounded
 * 500-line IPC slicing (`cmd_diff_read_context_lines`).
 */

import { invoke } from "../ipc/invoke";
import type { AddReviewCommentInput, ReviewComment } from "./reviewComments";
import type { PullRequestDetail, PullRequestDiff } from "../github/types";
import type { TurnCheckpointDiff } from "./turnCheckpoints";

/** Maximum lines returned in a single bounded context-expansion IPC call. */
export const MAX_CONTEXT_EXPAND_LINES = 500;

/** Mirrors `ContextLine` in `src-tauri/src/diff/context_expand.rs`. */
export interface ContextLine {
  lineNumber: number;
  text: string;
}

/** Mirrors `ContextLinesSlice` in `src-tauri/src/diff/context_expand.rs`. */
export interface ContextLinesSlice {
  filePath: string;
  startLine: number;
  endLine: number;
  totalLines: number;
  lines: ContextLine[];
  truncated: boolean;
}

export interface ReadContextLinesRequest {
  filePath: string;
  startLine: number;
  endLine: number;
  maxLines?: number;
}

export interface DiffSourceProvider {
  /** Unified diff patch text to render. */
  readonly patch: string;
  /** Optional display title for the diff header. */
  readonly title?: string;
  /** Optional empty-state message when the patch has no textual changes. */
  readonly emptyMessage?: string;
  /** Repository root path for IPC context reads and local DevMap queries. */
  readonly repoPath?: string | null;
  /** Revision OID on the new/head side (null for working tree or staged index). */
  readonly headOid: string | null;
  /** Revision OID or ref on the base/old side, when known. */
  readonly baseOid: string | null;
  /** True when the diff represents staged index changes. */
  readonly isStaged: boolean;
  /** True when staging/mutating actions must be disabled (PRs, checkpoints, history). */
  readonly isReadOnly: boolean;
  /** True when the diff comes from a remote commit (e.g., GitHub PR) so DevMap symbol jump discloses local index usage. */
  readonly isRemote?: boolean;
  /** True when the patch was truncated before reaching the viewer. */
  readonly truncated?: boolean;
  /** Optional explanation of why the patch was truncated. */
  readonly truncationReason?: string | null;
  /** True when potential secrets/env values were redacted from the patch. */
  readonly redacted?: boolean;
  /** Optional total patch byte size reported by the backend. */
  readonly totalBytes?: number;
  /** Bounded context-line reader (never fetches unbounded whole files). */
  readonly readContextLines: (req: ReadContextLinesRequest) => Promise<ContextLinesSlice>;
  /** Optional externally managed anchored review comments. */
  readonly comments?: readonly ReviewComment[];
  /** Optional callback invoked when the reviewer adds an inline comment. */
  readonly onAddComment?: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
  /** Optional callback invoked when the reviewer removes an inline comment. */
  readonly onRemoveComment?: (id: string) => void;
  /** Optional callback invoked when the reviewer clears all comments in scope. */
  readonly onClearComments?: () => void;
}

export interface ReadDiffContextLinesParams {
  repoPath: string;
  filePath: string;
  commitId?: string | null;
  isStaged?: boolean;
  allowRemoteFallback?: boolean;
  startLine: number;
  endLine: number;
  maxLines?: number;
}

/**
 * Invokes `cmd_diff_read_context_lines` with a strict 500-line cap per call.
 */
export async function readDiffContextLines(
  params: ReadDiffContextLinesParams,
): Promise<ContextLinesSlice> {
  const startLine = Math.max(1, Math.floor(params.startLine));
  const cappedMax = Math.max(
    1,
    Math.min(MAX_CONTEXT_EXPAND_LINES, Math.floor(params.maxLines ?? MAX_CONTEXT_EXPAND_LINES)),
  );
  const endLine = Math.max(
    startLine,
    Math.min(Math.floor(params.endLine), startLine + cappedMax - 1),
  );
  return invoke<ContextLinesSlice>("cmd_diff_read_context_lines", {
    repoPath: params.repoPath,
    filePath: params.filePath,
    commitId: params.commitId ?? null,
    isStaged: params.isStaged ?? false,
    allowRemoteFallback: params.allowRemoteFallback ?? false,
    startLine,
    endLine,
    maxLines: cappedMax,
  });
}

export interface RemotePrDiffProviderOptions {
  repoPath: string;
  number: number;
  detail: PullRequestDetail;
  diff: PullRequestDiff;
  comments?: readonly ReviewComment[];
  onAddComment?: (input: Omit<AddReviewCommentInput, "scopeKey">) => void;
  onRemoveComment?: (id: string) => void;
  onClearComments?: () => void;
}

/**
 * Builds a read-only `DiffSourceProvider` for a remote GitHub Pull Request.
 * Uses local commit blobs when available and falls back to `gh api` on the
 * backend when the PR head commit is not fetched locally.
 */
export function createRemotePrDiffProvider(
  options: RemotePrDiffProviderOptions,
): DiffSourceProvider {
  const { repoPath, number, detail, diff, comments, onAddComment, onRemoveComment, onClearComments } =
    options;
  const totalBytesLabel =
    diff.total_bytes > 0
      ? diff.total_bytes < 1024
        ? `${diff.total_bytes} B`
        : diff.total_bytes < 1024 * 1024
          ? `${Math.round(diff.total_bytes / 1024)} KB`
          : `${(diff.total_bytes / (1024 * 1024)).toFixed(1)} MB`
      : null;

  return {
    patch: diff.patch,
    title: `PR #${number} · ${detail.head_ref} → ${detail.base_ref}`,
    emptyMessage: "No textual file changes in this pull request.",
    repoPath,
    headOid: detail.head_oid || null,
    baseOid: detail.base_ref || null,
    isStaged: false,
    isReadOnly: true,
    isRemote: true,
    truncated: diff.truncated,
    truncationReason: diff.truncated
      ? totalBytesLabel
        ? `exceeded the inline preview cap (total size ${totalBytesLabel})`
        : "exceeded the inline preview cap"
      : null,
    totalBytes: diff.total_bytes,
    comments,
    onAddComment,
    onRemoveComment,
    onClearComments,
    readContextLines: (req) =>
      readDiffContextLines({
        repoPath,
        filePath: req.filePath,
        commitId: detail.head_oid || null,
        isStaged: false,
        allowRemoteFallback: true,
        startLine: req.startLine,
        endLine: req.endLine,
        maxLines: req.maxLines,
      }),
  };
}

export interface TurnCheckpointDiffProviderOptions {
  repoPath: string;
  diffData: TurnCheckpointDiff;
  title?: string;
}

/**
 * Builds a read-only `DiffSourceProvider` for a local agent turn checkpoint.
 */
export function createTurnCheckpointDiffProvider(
  options: TurnCheckpointDiffProviderOptions,
): DiffSourceProvider {
  const { repoPath, diffData, title } = options;
  return {
    patch: diffData.patch,
    title: title ?? `Turn ${diffData.id}`,
    emptyMessage: "No textual diff recorded for this turn.",
    repoPath,
    headOid: diffData.commit || null,
    baseOid: diffData.base_commit || null,
    isStaged: false,
    isReadOnly: true,
    isRemote: false,
    truncated: diffData.truncated,
    truncationReason: diffData.truncated ? "exceeded the turn checkpoint preview cap" : null,
    redacted: diffData.redacted,
    readContextLines: (req) =>
      readDiffContextLines({
        repoPath,
        filePath: req.filePath,
        commitId: diffData.commit || null,
        isStaged: false,
        allowRemoteFallback: false,
        startLine: req.startLine,
        endLine: req.endLine,
        maxLines: req.maxLines,
      }),
  };
}
