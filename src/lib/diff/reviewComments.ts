// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Anchored multi-comment review queue for DiffViewer and PullRequestDetail.
 *
 * Allows reviewers to capture line/range comments across multiple files in a
 * diff or PR, displays anchored counts/pills, and formats them into a bounded
 * prompt dispatched through Waylode's agent bridge (`sendToAgentFromPage` or
 * `composeMaviThread`).
 */

import { writable } from "svelte/store";
import { safeText } from "../terminal/agentPromptText";
import { AGENT_MESSAGE_MAX_BYTES } from "../workbench/sendToAgent";

export type ReviewCommentSide = "old" | "new" | "ctx";

export interface ReviewComment {
  readonly id: string;
  readonly scopeKey: string;
  readonly filePath: string;
  readonly startLine: number;
  readonly endLine: number;
  readonly side: ReviewCommentSide;
  readonly snippet: string;
  readonly note: string;
  readonly createdAt: number;
}

export interface AddReviewCommentInput {
  scopeKey: string;
  filePath: string;
  startLine: number;
  endLine?: number;
  side?: ReviewCommentSide;
  snippet?: string;
  note: string;
}

function nextId(): string {
  try {
    return crypto.randomUUID();
  } catch {
    return `rc-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
  }
}

function createReviewCommentsStore() {
  const byScope = new Map<string, ReviewComment[]>();
  const { subscribe, set } = writable<Record<string, ReviewComment[]>>({});

  function publish() {
    const out: Record<string, ReviewComment[]> = {};
    for (const [k, list] of byScope.entries()) {
      out[k] = list;
    }
    set(out);
  }

  return {
    subscribe,
    forScope(scopeKey: string): ReviewComment[] {
      return byScope.get(scopeKey) ?? [];
    },
    add(input: AddReviewCommentInput): ReviewComment | null {
      const note = input.note.trim();
      if (!input.scopeKey || !input.filePath || !note) return null;
      const start = Math.max(1, Math.floor(input.startLine));
      const end = Math.max(start, Math.floor(input.endLine ?? start));
      const comment: ReviewComment = {
        id: nextId(),
        scopeKey: input.scopeKey,
        filePath: input.filePath,
        startLine: start,
        endLine: end,
        side: input.side ?? "new",
        snippet: (input.snippet ?? "").trim(),
        note,
        createdAt: Date.now(),
      };
      const existing = byScope.get(input.scopeKey) ?? [];
      byScope.set(input.scopeKey, [...existing, comment]);
      publish();
      return comment;
    },
    update(scopeKey: string, id: string, note: string): void {
      const trimmed = note.trim();
      if (!trimmed) {
        this.remove(scopeKey, id);
        return;
      }
      const list = byScope.get(scopeKey);
      if (!list) return;
      byScope.set(
        scopeKey,
        list.map((c) => (c.id === id ? { ...c, note: trimmed } : c)),
      );
      publish();
    },
    remove(scopeKey: string, id: string): void {
      const list = byScope.get(scopeKey);
      if (!list) return;
      const next = list.filter((c) => c.id !== id);
      if (next.length === 0) byScope.delete(scopeKey);
      else byScope.set(scopeKey, next);
      publish();
    },
    clearScope(scopeKey: string): void {
      if (!byScope.has(scopeKey)) return;
      byScope.delete(scopeKey);
      publish();
    },
  };
}

export const reviewCommentsStore = createReviewCommentsStore();

function formatLineAnchor(comment: ReviewComment): string {
  const safePath = safeText(comment.filePath);
  return comment.endLine > comment.startLine
    ? `${safePath}:${comment.startLine}-${comment.endLine}`
    : `${safePath}:${comment.startLine}`;
}

const encoder = new TextEncoder();

function byteLength(text: string): number {
  return encoder.encode(text).length;
}

/** The longest prefix of `text` within `maxBytes` of UTF-8, ending in an ellipsis when it was cut; never splits a code point. */
function truncateUtf8(text: string, maxBytes: number): string {
  if (byteLength(text) <= maxBytes) return text;
  const ellipsis = "…";
  const budget = maxBytes - byteLength(ellipsis);
  if (budget <= 0) return "";
  let bytes = 0;
  let out = "";
  for (const char of text) {
    const width = byteLength(char);
    if (bytes + width > budget) break;
    out += char;
    bytes += width;
  }
  return `${out}${ellipsis}`;
}

interface ReviewCommentFormatOptions {
  label?: string;
  prNumber?: number;
  /** The byte cap of one message; defaults to `AGENT_MESSAGE_MAX_BYTES`. Tests lower it. */
  maxBytes?: number;
}

/** One agent message's worth of review comments. */
export interface ReviewCommentBatch {
  readonly batchIndex: number;
  readonly batchCount: number;
  readonly comments: readonly ReviewComment[];
  /** The prompt for this batch; never longer than the byte cap. */
  readonly text: string;
  /** Whether a comment in this batch lost its snippet or part of its note because it alone exceeded the cap. */
  readonly truncated: boolean;
}

function formatBatchHeader(
  count: number,
  batchIndex: number,
  batchCount: number,
  options: ReviewCommentFormatOptions,
): string {
  const subject = `Please address these ${count} review comment${count === 1 ? "" : "s"}`;
  const batch = batchCount > 1 ? `batch ${batchIndex + 1} of ${batchCount}` : "";
  if (options.prNumber) return `${subject} on PR #${options.prNumber}${batch ? ` (${batch})` : ""}:`;
  const detail = [options.label ? safeText(options.label) : "", batch].filter(Boolean).join(", ");
  return detail ? `${subject} (${detail}):` : `${subject}:`;
}

function formatCommentBlock(comment: ReviewComment, ordinal: number, includeSnippet: boolean): string {
  const lines = [`${ordinal}. ${formatLineAnchor(comment)}`];
  if (includeSnippet && comment.snippet) {
    const snippetLines = comment.snippet.split(/\r?\n/).slice(0, 12).map((l) => safeText(l));
    lines.push("```diff", ...snippetLines, "```");
  }
  lines.push(`Note: ${safeText(comment.note)}`);
  return lines.join("\n");
}

/** A comment's block within `maxBytes`: whole, else without its snippet, else with its note cut short. */
function fitCommentBlock(comment: ReviewComment, ordinal: number, maxBytes: number): { block: string; truncated: boolean } {
  const full = formatCommentBlock(comment, ordinal, true);
  if (byteLength(full) <= maxBytes) return { block: full, truncated: false };
  return { block: truncateUtf8(formatCommentBlock(comment, ordinal, false), maxBytes), truncated: true };
}

/**
 * Splits anchored review comments into deterministic, control-char-safe agent
 * prompts, each within the byte cap, that together carry every comment.
 *
 * Nothing is dropped: comments that do not fit one message go to the next
 * batch (numbering continues across batches), and a single comment larger
 * than a whole message is shortened and flagged `truncated` instead.
 */
export function partitionReviewCommentsForAgent(
  comments: readonly ReviewComment[],
  options: ReviewCommentFormatOptions = {},
): ReviewCommentBatch[] {
  if (comments.length === 0) return [];
  const maxBytes = Math.max(256, Math.floor(options.maxBytes ?? AGENT_MESSAGE_MAX_BYTES));
  const separator = "\n\n";

  // The common case: everything fits one message under the plain header.
  const whole = [
    formatBatchHeader(comments.length, 0, 1, options),
    ...comments.map((comment, idx) => formatCommentBlock(comment, idx + 1, true)),
  ].join(separator);
  if (byteLength(whole) <= maxBytes) {
    return [{ batchIndex: 0, batchCount: 1, comments, text: whole, truncated: false }];
  }

  // The batch count is unknown while packing, so reserve the longest header any batch could get.
  const reservedHeader = formatBatchHeader(comments.length, comments.length - 1, Math.max(2, comments.length), options);
  const bodyBudget = Math.max(64, maxBytes - byteLength(reservedHeader) - byteLength(separator));

  const packed: { comments: ReviewComment[]; blocks: string[]; bytes: number; truncated: boolean }[] = [];
  comments.forEach((comment, idx) => {
    const fitted = fitCommentBlock(comment, idx + 1, bodyBudget);
    const bytes = byteLength(fitted.block);
    const current = packed[packed.length - 1];
    if (current && current.bytes + byteLength(separator) + bytes <= bodyBudget) {
      current.comments.push(comment);
      current.blocks.push(fitted.block);
      current.bytes += byteLength(separator) + bytes;
      current.truncated ||= fitted.truncated;
    } else {
      packed.push({ comments: [comment], blocks: [fitted.block], bytes, truncated: fitted.truncated });
    }
  });

  return packed.map((batch, batchIndex) => {
    const header = formatBatchHeader(batch.comments.length, batchIndex, packed.length, options);
    const text = [header, ...batch.blocks].join(separator);
    // A label long enough to defeat the 64-byte floor above is the only way past the cap.
    const fits = byteLength(text) <= maxBytes;
    return {
      batchIndex,
      batchCount: packed.length,
      comments: batch.comments,
      text: fits ? text : truncateUtf8(text, maxBytes),
      truncated: batch.truncated || !fits,
    };
  });
}

/**
 * Formats one batch of anchored review comments (the first unless
 * `batchIndex` says otherwise) as an agent prompt within the byte cap. Use
 * `partitionReviewCommentsForAgent` to learn whether there are more.
 */
export function formatReviewCommentsForAgent(
  comments: readonly ReviewComment[],
  options: ReviewCommentFormatOptions & { batchIndex?: number } = {},
): string {
  return pickBatch(partitionReviewCommentsForAgent(comments, options), options.batchIndex)?.text ?? "";
}

function pickBatch(batches: readonly ReviewCommentBatch[], batchIndex = 0): ReviewCommentBatch | undefined {
  if (batches.length === 0) return undefined;
  const idx = Number.isFinite(batchIndex) ? Math.floor(batchIndex) : 0;
  return batches[Math.min(Math.max(0, idx), batches.length - 1)];
}

export interface ReviewCommentDispatchDeps {
  sendToTerminal: (text: string, checkout?: string) => Promise<boolean>;
  sendToMavi: (text: string) => void;
}

/** What one dispatch carried. `includedCount + omittedCount` is the whole queue. */
export interface ReviewCommentDispatchResult {
  sent: boolean;
  text: string;
  /** Comments in the batch that was handed over. */
  includedCount: number;
  /** Comments in the other batches, which this dispatch did not send. */
  omittedCount: number;
  batchIndex: number;
  batchCount: number;
  truncated: boolean;
}

/**
 * Hands one batch of review comments to the agent. A queue larger than one
 * message takes one dispatch per batch (`batchIndex`), and the result says how
 * many comments went so the caller never reports the whole queue as sent.
 */
export async function dispatchReviewCommentsToAgent(
  comments: readonly ReviewComment[],
  options: {
    target?: "terminal" | "mavi";
    checkout?: string;
    label?: string;
    prNumber?: number;
    batchIndex?: number;
    maxBytes?: number;
  },
  deps: ReviewCommentDispatchDeps,
): Promise<ReviewCommentDispatchResult> {
  const batch = pickBatch(
    partitionReviewCommentsForAgent(comments, {
      label: options.label,
      prNumber: options.prNumber,
      maxBytes: options.maxBytes,
    }),
    options.batchIndex,
  );
  if (!batch) {
    return { sent: false, text: "", includedCount: 0, omittedCount: 0, batchIndex: 0, batchCount: 0, truncated: false };
  }
  const result = {
    text: batch.text,
    includedCount: batch.comments.length,
    omittedCount: comments.length - batch.comments.length,
    batchIndex: batch.batchIndex,
    batchCount: batch.batchCount,
    truncated: batch.truncated,
  };
  if (options.target === "mavi") {
    deps.sendToMavi(batch.text);
    return { sent: true, ...result };
  }
  const ok = await deps.sendToTerminal(batch.text, options.checkout);
  return { sent: ok, ...result };
}

/**
 * The toast for a dispatch that was handed over: how many comments actually
 * went, and, when the queue needed more than one message, which batch this was
 * and how many comments are still to send.
 */
export function describeReviewCommentDispatch(
  result: ReviewCommentDispatchResult,
  target: "terminal" | "mavi",
): { kind: "success" | "warning"; message: string } {
  const count = `${result.includedCount} review comment${result.includedCount === 1 ? "" : "s"}`;
  const shortened = result.truncated ? " A comment too long for one message was shortened." : "";
  if (result.batchCount <= 1) {
    const message = target === "mavi" ? `Opened Mavi composer with ${count}.` : `Sent ${count} to agent.`;
    return { kind: result.truncated ? "warning" : "success", message: `${message}${shortened}` };
  }
  const batch = `batch ${result.batchIndex + 1} of ${result.batchCount} (${count})`;
  const others = result.batchCount - 1;
  const rest = `${result.omittedCount} more in ${others} other batch${others === 1 ? "" : "es"}; send again for the next batch.`;
  const message = target === "mavi" ? `Opened Mavi composer with ${batch}.` : `Sent ${batch} to agent.`;
  return { kind: "warning", message: `${message} ${rest}${shortened}` };
}
