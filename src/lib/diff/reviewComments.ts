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

export const REVIEW_COMMENTS_STORAGE_KEY = "waylode.diff.review-comments.v1";
const MAX_SCOPES = 64;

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

export interface ReviewCommentFormatOptions {
  label?: string;
  prNumber?: number;
  maxBytes?: number;
  batchIndex?: number;
}

export interface ReviewCommentBatch {
  readonly batchIndex: number;
  readonly batchCount: number;
  readonly comments: readonly ReviewComment[];
  readonly text: string;
  readonly bytes: number;
  readonly includedCount: number;
  readonly omittedCount: number;
  readonly truncated: boolean;
}

export interface ReviewCommentDispatchResult {
  readonly sent: boolean;
  readonly text: string;
  readonly includedCount: number;
  readonly omittedCount: number;
  readonly batchIndex: number;
  readonly batchCount: number;
}

type ReviewCommentsRecord = Record<string, ReviewComment[]>;

const utf8Encoder = new TextEncoder();

export function utf8ByteLength(text: string): number {
  return utf8Encoder.encode(text).length;
}

function isValidSide(value: unknown): value is ReviewCommentSide {
  return value === "old" || value === "new" || value === "ctx";
}

function sanitizeComment(scopeKey: string, raw: unknown): ReviewComment | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const item = raw as Record<string, unknown>;
  const id = typeof item.id === "string" ? item.id.trim() : "";
  const filePath = typeof item.filePath === "string" ? item.filePath.trim() : "";
  const note = typeof item.note === "string" ? item.note.trim() : "";
  const startRaw = typeof item.startLine === "number" ? item.startLine : Number.NaN;
  if (!id || !filePath || !note || !Number.isFinite(startRaw) || startRaw < 1) return null;
  const startLine = Math.max(1, Math.floor(startRaw));
  const endRaw = typeof item.endLine === "number" && Number.isFinite(item.endLine) ? item.endLine : startLine;
  const endLine = Math.max(startLine, Math.floor(endRaw));
  const side: ReviewCommentSide = isValidSide(item.side) ? item.side : "new";
  const snippet = typeof item.snippet === "string" ? item.snippet.trim() : "";
  const createdAt =
    typeof item.createdAt === "number" && Number.isFinite(item.createdAt) ? item.createdAt : 0;
  return {
    id,
    scopeKey,
    filePath,
    startLine,
    endLine,
    side,
    snippet,
    note,
    createdAt,
  };
}

function trimScopes(record: ReviewCommentsRecord): ReviewCommentsRecord {
  const entries = Object.entries(record);
  if (entries.length <= MAX_SCOPES) return record;
  return Object.fromEntries(entries.slice(entries.length - MAX_SCOPES));
}

function readStorage(): ReviewCommentsRecord {
  try {
    const raw = globalThis.localStorage?.getItem(REVIEW_COMMENTS_STORAGE_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const out: ReviewCommentsRecord = {};
    for (const [scopeKey, list] of Object.entries(parsed as Record<string, unknown>)) {
      if (!scopeKey || !Array.isArray(list)) continue;
      const valid = list
        .map((entry) => sanitizeComment(scopeKey, entry))
        .filter((entry): entry is ReviewComment => entry !== null);
      if (valid.length > 0) {
        out[scopeKey] = valid;
      }
    }
    return trimScopes(out);
  } catch {
    return {};
  }
}

function writeStorage(record: ReviewCommentsRecord): void {
  try {
    const trimmed = trimScopes(record);
    globalThis.localStorage?.setItem(REVIEW_COMMENTS_STORAGE_KEY, JSON.stringify(trimmed));
  } catch {
    /* storage unavailable or quota exceeded: keep in-memory state */
  }
}

function nextId(): string {
  try {
    return crypto.randomUUID();
  } catch {
    return `rc-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
  }
}

function createReviewCommentsStore() {
  let state: ReviewCommentsRecord = readStorage();
  const { subscribe, set } = writable<ReviewCommentsRecord>(state);

  function commit(next: ReviewCommentsRecord) {
    const trimmed = trimScopes(next);
    state = trimmed;
    writeStorage(trimmed);
    set(trimmed);
  }

  return {
    subscribe,
    forScope(scopeKey: string): ReviewComment[] {
      return state[scopeKey] ?? [];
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
      const existing = state[input.scopeKey] ?? [];
      const next: ReviewCommentsRecord = { ...state };
      // Re-insert at tail for simple LRU retention when capped at MAX_SCOPES.
      delete next[input.scopeKey];
      next[input.scopeKey] = [...existing, comment];
      commit(next);
      return comment;
    },
    update(scopeKey: string, id: string, note: string): void {
      const trimmed = note.trim();
      if (!trimmed) {
        this.remove(scopeKey, id);
        return;
      }
      const list = state[scopeKey];
      if (!list) return;
      let changed = false;
      const updated = list.map((c) => {
        if (c.id !== id) return c;
        changed = true;
        return { ...c, note: trimmed };
      });
      if (!changed) return;
      const next: ReviewCommentsRecord = { ...state };
      delete next[scopeKey];
      next[scopeKey] = updated;
      commit(next);
    },
    remove(scopeKey: string, id: string): void {
      const list = state[scopeKey];
      if (!list) return;
      const filtered = list.filter((c) => c.id !== id);
      if (filtered.length === list.length) return;
      const next: ReviewCommentsRecord = { ...state };
      delete next[scopeKey];
      if (filtered.length > 0) {
        next[scopeKey] = filtered;
      }
      commit(next);
    },
    clearScope(scopeKey: string): void {
      if (!(scopeKey in state)) return;
      const next: ReviewCommentsRecord = { ...state };
      delete next[scopeKey];
      commit(next);
    },
    reloadForTest(): void {
      state = readStorage();
      set(state);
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

function formatBatchHeader(
  count: number,
  batchIndex: number,
  batchCount: number,
  options: { label?: string; prNumber?: number },
): string {
  const plural = count === 1 ? "" : "s";
  const batchSuffix = batchCount > 1 ? `batch ${batchIndex + 1} of ${batchCount}` : "";
  if (options.prNumber) {
    return batchSuffix
      ? `Please address these ${count} review comment${plural} on PR #${options.prNumber} (${batchSuffix}):`
      : `Please address these ${count} review comment${plural} on PR #${options.prNumber}:`;
  }
  if (options.label) {
    const safeLabel = safeText(options.label);
    return batchSuffix
      ? `Please address these ${count} review comment${plural} (${safeLabel}, ${batchSuffix}):`
      : `Please address these ${count} review comment${plural} (${safeLabel}):`;
  }
  return batchSuffix
    ? `Please address these ${count} review comment${plural} (${batchSuffix}):`
    : `Please address these ${count} review comment${plural}:`;
}

function truncateUtf8(text: string, maxBytes: number): string {
  if (maxBytes <= 0) return "";
  if (utf8ByteLength(text) <= maxBytes) return text;
  const ellipsis = "…";
  const ellipsisBytes = utf8ByteLength(ellipsis);
  if (maxBytes <= ellipsisBytes) return "";
  const budget = maxBytes - ellipsisBytes;
  let lo = 0;
  let hi = text.length;
  while (lo < hi) {
    const mid = Math.ceil((lo + hi) / 2);
    if (utf8ByteLength(text.slice(0, mid)) <= budget) {
      lo = mid;
    } else {
      hi = mid - 1;
    }
  }
  // Avoid splitting a UTF-16 surrogate pair at the truncation boundary.
  if (lo > 0) {
    const lastCode = text.charCodeAt(lo - 1);
    if (lastCode >= 0xd800 && lastCode <= 0xdbff) {
      lo -= 1;
    }
  }
  return `${text.slice(0, lo)}${ellipsis}`;
}

function formatCommentBlock(comment: ReviewComment, ordinal: number, includeSnippet = true): string {
  const anchor = formatLineAnchor(comment);
  const lines = [`${ordinal}. ${anchor}`];
  if (includeSnippet && comment.snippet) {
    const snippetLines = comment.snippet.split(/\r?\n/).slice(0, 12).map((l) => safeText(l));
    lines.push("```diff", ...snippetLines, "```");
  }
  lines.push(`Note: ${safeText(comment.note)}`);
  return lines.join("\n");
}

function fitSingleCommentBlock(
  comment: ReviewComment,
  ordinal: number,
  maxBlockBytes: number,
): { block: string; truncated: boolean } {
  const full = formatCommentBlock(comment, ordinal, true);
  if (utf8ByteLength(full) <= maxBlockBytes) {
    return { block: full, truncated: false };
  }
  const withoutSnippet = formatCommentBlock(comment, ordinal, false);
  if (utf8ByteLength(withoutSnippet) <= maxBlockBytes) {
    return { block: withoutSnippet, truncated: true };
  }
  const prefix = `${ordinal}. ${formatLineAnchor(comment)}\nNote: `;
  const noteBudget = maxBlockBytes - utf8ByteLength(prefix);
  if (noteBudget > 0) {
    const truncatedNote = truncateUtf8(safeText(comment.note), noteBudget);
    return { block: `${prefix}${truncatedNote}`, truncated: true };
  }
  return { block: truncateUtf8(withoutSnippet, maxBlockBytes), truncated: true };
}

/**
 * Partitions anchored review comments into deterministic batches where every
 * batch payload is guaranteed to fit within `maxBytes` (default
 * `AGENT_MESSAGE_MAX_BYTES`, 8,192 bytes). Single comments larger than the cap
 * are truncated in-place rather than silently dropped.
 */
export function partitionReviewCommentsForAgent(
  comments: readonly ReviewComment[],
  options: ReviewCommentFormatOptions = {},
): ReviewCommentBatch[] {
  if (comments.length === 0) return [];
  const maxBytes = Math.max(256, Math.floor(options.maxBytes ?? AGENT_MESSAGE_MAX_BYTES));

  // Reserve a conservative header budget covering multi-batch suffixes so
  // greedy packing never overflows once final batchCount is known.
  const reservedHeader = formatBatchHeader(comments.length, comments.length - 1, Math.max(2, comments.length), options);
  const headerReserveBytes = utf8ByteLength(reservedHeader);
  const bodyBudget = Math.max(64, maxBytes - headerReserveBytes - 2); // 2 bytes for "\n\n"

  const rawBatches: { comments: ReviewComment[]; blocks: string[]; truncated: boolean }[] = [];
  let currentComments: ReviewComment[] = [];
  let currentBlocks: string[] = [];
  let currentBytes = 0;
  let currentTruncated = false;

  for (let idx = 0; idx < comments.length; idx += 1) {
    const comment = comments[idx];
    const ordinal = idx + 1;
    const fitted = fitSingleCommentBlock(comment, ordinal, bodyBudget);
    const blockBytes = utf8ByteLength(fitted.block);

    if (currentComments.length === 0) {
      currentComments.push(comment);
      currentBlocks.push(fitted.block);
      currentBytes = blockBytes;
      currentTruncated = fitted.truncated;
      continue;
    }

    if (currentBytes + 2 + blockBytes <= bodyBudget) {
      currentComments.push(comment);
      currentBlocks.push(fitted.block);
      currentBytes += 2 + blockBytes;
      currentTruncated = currentTruncated || fitted.truncated;
    } else {
      rawBatches.push({
        comments: currentComments,
        blocks: currentBlocks,
        truncated: currentTruncated,
      });
      currentComments = [comment];
      currentBlocks = [fitted.block];
      currentBytes = blockBytes;
      currentTruncated = fitted.truncated;
    }
  }

  if (currentComments.length > 0) {
    rawBatches.push({
      comments: currentComments,
      blocks: currentBlocks,
      truncated: currentTruncated,
    });
  }

  const batchCount = rawBatches.length;
  return rawBatches.map((batch, batchIndex) => {
    const header = formatBatchHeader(batch.comments.length, batchIndex, batchCount, options);
    let text = `${header}\n\n${batch.blocks.join("\n\n")}`;
    let truncated = batch.truncated;
    if (utf8ByteLength(text) > maxBytes) {
      text = truncateUtf8(text, maxBytes);
      truncated = true;
    }
    const bytes = utf8ByteLength(text);
    const includedCount = batch.comments.length;
    return {
      batchIndex,
      batchCount,
      comments: batch.comments,
      text,
      bytes,
      includedCount,
      omittedCount: comments.length - includedCount,
      truncated,
    };
  });
}

export interface FormattedReviewCommentsBatch {
  readonly text: string;
  readonly includedIds: readonly string[];
  readonly omittedCount: number;
}

/**
 * Formats anchored review comments into a deterministic, control-char-safe
 * agent prompt capped to `AGENT_MESSAGE_MAX_BYTES` (one batch of
 * `partitionReviewCommentsForAgent`, the first by default), returning the
 * exact IDs included so callers only clear comments that were actually
 * delivered.
 */
export function formatReviewCommentsForAgentBatch(
  comments: readonly ReviewComment[],
  options: ReviewCommentFormatOptions = {},
): FormattedReviewCommentsBatch {
  const batches = partitionReviewCommentsForAgent(comments, options);
  if (batches.length === 0) {
    return { text: "", includedIds: [], omittedCount: comments.length };
  }
  const idx = Math.min(Math.max(0, Math.floor(options.batchIndex ?? 0)), batches.length - 1);
  const batch = batches[idx];
  return {
    text: batch.text,
    includedIds: batch.comments.map((comment) => comment.id),
    omittedCount: comments.length - batch.comments.length,
  };
}

/**
 * Formats anchored review comments into a deterministic, control-char-safe
 * agent prompt capped to `AGENT_MESSAGE_MAX_BYTES`. Defaults to the first
 * batch when comments span multiple batches.
 */
export function formatReviewCommentsForAgent(
  comments: readonly ReviewComment[],
  options: ReviewCommentFormatOptions = {},
): string {
  return formatReviewCommentsForAgentBatch(comments, options).text;
}

export interface ReviewCommentDispatchDeps {
  sendToTerminal: (text: string, checkout?: string) => Promise<boolean>;
  sendToMavi: (text: string) => void | boolean | Promise<boolean | void>;
}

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
  const batches = partitionReviewCommentsForAgent(comments, {
    label: options.label,
    prNumber: options.prNumber,
    maxBytes: options.maxBytes,
  });
  if (batches.length === 0) {
    return {
      sent: false,
      text: "",
      includedCount: 0,
      omittedCount: 0,
      batchIndex: 0,
      batchCount: 0,
    };
  }
  const idx = Math.min(Math.max(0, Math.floor(options.batchIndex ?? 0)), batches.length - 1);
  const batch = batches[idx];
  if (options.target === "mavi") {
    const result = await deps.sendToMavi(batch.text);
    return {
      sent: result !== false,
      text: batch.text,
      includedCount: batch.includedCount,
      omittedCount: batch.omittedCount,
      batchIndex: batch.batchIndex,
      batchCount: batch.batchCount,
    };
  }
  const ok = await deps.sendToTerminal(batch.text, options.checkout);
  return {
    sent: ok,
    text: batch.text,
    includedCount: batch.includedCount,
    omittedCount: batch.omittedCount,
    batchIndex: batch.batchIndex,
    batchCount: batch.batchCount,
  };
}
