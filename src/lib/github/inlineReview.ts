/**
 * GitHub pull-request inline review thread IPC client and pure diff-anchoring helpers.
 *
 * Wire interfaces mirror `src-tauri/src/diff/inline_review.rs` field-for-field.
 */

import { invoke } from "../ipc/invoke";
import type { Guarded } from "../stores/harnessStore";
import type { ReviewComment } from "../diff/reviewComments";
import type { PrReviewVerdict } from "./types";

/** Mirrors `PrReviewComment` in `src-tauri/src/diff/inline_review.rs`. */
export interface PrReviewComment {
  id: number;
  author: string;
  body: string;
  created_at: string;
  html_url: string;
  in_reply_to_id: number | null;
}

/** Mirrors `PrReviewThread` in `src-tauri/src/diff/inline_review.rs`. */
export interface PrReviewThread {
  id: string;
  path: string;
  line: number | null;
  original_line: number | null;
  side: "LEFT" | "RIGHT" | string;
  is_resolved: boolean;
  is_outdated: boolean;
  comments: PrReviewComment[];
}

/** Mirrors `PrReviewThreadsReport` in `src-tauri/src/diff/inline_review.rs`. */
export interface PrReviewThreadsReport {
  number: number;
  available: boolean;
  threads: PrReviewThread[];
  resolved_count: number;
  unresolved_count: number;
  error: string | null;
}

/** Mirrors `PrInlineCommentInput` in `src-tauri/src/diff/inline_review.rs`. */
export interface PrInlineCommentInput {
  number: number;
  path: string;
  line: number;
  side: "LEFT" | "RIGHT";
  body: string;
  commit_id?: string | null;
  in_reply_to_id?: number | null;
}

/** Mirrors `PrThreadResolutionResult` in `src-tauri/src/diff/inline_review.rs`. */
export interface PrThreadResolutionResult {
  thread_id: string;
  is_resolved: boolean;
}

/** Mirrors `PrBatchedReviewComment` in `src-tauri/src/diff/inline_review.rs`. */
export interface PrBatchedReviewComment {
  path: string;
  line: number;
  side: "LEFT" | "RIGHT";
  body: string;
}

/** Mirrors `PrBatchedReviewInput` in `src-tauri/src/diff/inline_review.rs`. */
export interface PrBatchedReviewInput {
  number: number;
  commit_id: string;
  event: PrReviewVerdict | "APPROVE" | "REQUEST_CHANGES" | "COMMENT";
  body: string;
  comments: PrBatchedReviewComment[];
}

/** Mirrors `PrReviewSubmitted` in `src-tauri/src/diff/inline_review.rs`. */
export interface PrReviewSubmitted {
  id: number;
  state: string;
  html_url: string;
  comment_count: number;
}

/** Fetches pull request inline review threads via GraphQL (with REST fallback). */
export function fetchPrReviewComments(
  repoPath: string,
  number: number,
): Promise<PrReviewThreadsReport> {
  return invoke<PrReviewThreadsReport>("cmd_github_pr_review_comments", {
    repoPath,
    number,
  });
}

/** Posts a single inline review comment or reply to an existing thread. */
export function postPrReviewComment(
  repoPath: string,
  input: PrInlineCommentInput,
): Promise<Guarded<PrReviewComment>> {
  return invoke<Guarded<PrReviewComment>>("cmd_github_pr_post_review_comment", {
    repoPath,
    input,
  });
}

/** Resolves or unresolves a GraphQL review thread on GitHub. */
export function setPrThreadResolved(
  repoPath: string,
  threadId: string,
  resolved: boolean,
): Promise<Guarded<PrThreadResolutionResult>> {
  return invoke<Guarded<PrThreadResolutionResult>>("cmd_github_pr_set_thread_resolved", {
    repoPath,
    threadId,
    resolved,
  });
}

/** Publishes a batched review (verdict, optional summary, and inline comments) in one request. */
export function submitPrBatchedReview(
  repoPath: string,
  input: PrBatchedReviewInput,
): Promise<Guarded<PrReviewSubmitted>> {
  return invoke<Guarded<PrReviewSubmitted>>("cmd_github_pr_submit_review", {
    repoPath,
    input,
  });
}

/**
 * True when the thread carries a real GitHub GraphQL node ID rather than a
 * synthetic `rest-*` fallback ID, so `resolveReviewThread` / `unresolveReviewThread`
 * mutations can target it.
 */
export function isResolvableThread(thread: Pick<PrReviewThread, "id">): boolean {
  const id = thread.id.trim();
  return id.length > 0 && !id.startsWith("rest-");
}

/** Matches PR review threads anchored to a given file path, line, and diff side. */
export function threadsAtPrLine(
  threads: readonly PrReviewThread[],
  filePath: string,
  oldLine: number | null,
  newLine: number | null,
): PrReviewThread[] {
  return threads.filter((t) => {
    if (t.path !== filePath) return false;
    const anchorLine = t.line ?? t.original_line;
    if (anchorLine === null) return false;
    if (t.side === "LEFT") return oldLine === anchorLine;
    return newLine === anchorLine;
  });
}

/** Converts local `reviewCommentsStore` drafts into GitHub batched review comment payloads. */
export function toBatchedReviewComments(
  comments: readonly ReviewComment[],
): PrBatchedReviewComment[] {
  return comments
    .filter((c) => c.filePath.trim().length > 0 && c.note.trim().length > 0)
    .map((c) => ({
      path: c.filePath.trim(),
      line: Math.max(1, Math.trunc(c.endLine || c.startLine)),
      side: c.side === "old" ? "LEFT" : "RIGHT",
      body: c.note.trim(),
    }));
}

/** Formats an ISO timestamp for compact display inside an inline thread card. */
export function formatThreadTimestamp(iso: string): string {
  if (!iso) return "";
  return iso.length >= 16 ? iso.slice(0, 16).replace("T", " ") : iso;
}
