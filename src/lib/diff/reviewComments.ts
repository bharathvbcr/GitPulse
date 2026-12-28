// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Anchored multi-comment review queue for DiffViewer and PullRequestDetail.
 *
 * Allows reviewers to capture line/range comments across multiple files in a
 * diff or PR, displays anchored counts/pills, and formats them into a bounded
 * prompt dispatched through Waylode's agent bridge (`sendToAgentFromPage` or
 * `composeMaviThread`).
 *
 * The queue is kept in `localStorage`, so a reload or restart does not lose
 * notes that were not sent yet.
 */

import { get, writable } from "svelte/store";
import { createDeferredWrite, flushOnPageHide } from "../async/deferredWrite";
import { movedPathKey } from "../repos/pathKey";
import { toastStore } from "../stores/toastStore";
import { fenceFor, safeText } from "../terminal/agentPromptText";
import { AGENT_MESSAGE_MAX_BYTES } from "../workbench/sendToAgent";

export const REVIEW_COMMENTS_STORAGE_KEY = "waylode.diff.review-comments.v1";
export const MAX_STORED_REVIEW_COMMENT_SCOPES = 64;
export const MAX_STORED_REVIEW_COMMENTS = 300;
/** Serialized characters; snippets are repository code, and the quota is shared with every other store. */
export const MAX_STORED_REVIEW_COMMENT_CHARS = 512 * 1024;
const PERSIST_DELAY_MS = 120;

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

export type ReviewCommentStorage = Pick<Storage, "getItem" | "setItem">;

function resolveLocalStorage(): ReviewCommentStorage | null {
  try {
    return globalThis.localStorage ?? null;
  } catch {
    return null;
  }
}

function parseStoredComment(raw: unknown, scopeKey: string): ReviewComment | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const { id, filePath, startLine, endLine, side, snippet, note, createdAt } = raw as Record<string, unknown>;
  if (typeof id !== "string" || !id || typeof filePath !== "string" || !filePath) return null;
  if (typeof note !== "string" || !note.trim()) return null;
  if (!Number.isInteger(startLine) || (startLine as number) < 1) return null;
  const start = startLine as number;
  return {
    id,
    scopeKey,
    filePath,
    startLine: start,
    endLine: Number.isInteger(endLine) ? Math.max(start, endLine as number) : start,
    side: side === "old" || side === "ctx" ? side : "new",
    snippet: typeof snippet === "string" ? snippet : "",
    note,
    createdAt: typeof createdAt === "number" && Number.isFinite(createdAt) ? createdAt : 0,
  };
}

/** The stored comments by scope, least recently changed scope first; corrupt entries are skipped. */
function readStoredComments(storage: ReviewCommentStorage | null): Map<string, ReviewComment[]> {
  const out = new Map<string, ReviewComment[]>();
  try {
    const parsed: unknown = JSON.parse(storage?.getItem(REVIEW_COMMENTS_STORAGE_KEY) ?? "{}");
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return out;
    for (const [scopeKey, entries] of Object.entries(parsed as Record<string, unknown>)) {
      if (!scopeKey || !Array.isArray(entries)) continue;
      const list = entries.map((e) => parseStoredComment(e, scopeKey)).filter((c): c is ReviewComment => c !== null);
      if (list.length > 0) out.set(scopeKey, list);
    }
  } catch {
    /* corrupt or restricted storage: start with an empty queue */
  }
  return out;
}

/** What fits the storage caps, preferring the scopes changed last and their newest comments. */
function withinStorageCaps(scopes: Map<string, ReviewComment[]>): Record<string, ReviewComment[]> {
  let count = 0;
  let chars = 0;
  const kept: [string, ReviewComment[]][] = [];
  for (const [scopeKey, list] of [...scopes].reverse()) {
    if (kept.length >= MAX_STORED_REVIEW_COMMENT_SCOPES) break;
    const fits = [...list].reverse().filter((comment) => {
      const size = JSON.stringify(comment).length;
      if (count >= MAX_STORED_REVIEW_COMMENTS || chars + size > MAX_STORED_REVIEW_COMMENT_CHARS) return false;
      count += 1;
      chars += size;
      return true;
    });
    if (fits.length > 0) kept.push([scopeKey, fits.reverse()]);
  }
  return Object.fromEntries(kept.reverse());
}

export function createReviewCommentsStore(storage: ReviewCommentStorage | null = resolveLocalStorage()) {
  const byScope = readStoredComments(storage);
  const { subscribe, set } = writable<Record<string, ReviewComment[]>>(Object.fromEntries(byScope));
  /** Comments added, reworded or removed since the last save, by scope. */
  const unsaved = new Map<string, Set<string>>();
  /** Comments the storage caps pushed out, until a save stores them again. */
  const dropped = new Set<string>();
  /** How many of those the queue still holds at the last save, so a rise is said. */
  let leftOut = 0;

  function sayLeftOut(stored: Map<string, ReviewComment[]>, kept: Record<string, ReviewComment[]>) {
    for (const list of stored.values()) for (const { id } of list) dropped.add(id);
    for (const list of Object.values(kept)) for (const { id } of list) dropped.delete(id);
    let now = 0;
    for (const list of byScope.values()) for (const { id } of list) if (dropped.has(id)) now += 1;
    if (now > leftOut) {
      toastStore.warning(
        `${now} unsent review ${now === 1 ? "comment is" : "comments are"} over the storage limit and will be lost when Waylode quits. Send or remove some.`,
      );
    }
    leftOut = now;
  }

  /**
   * Saves only this window's own changes over what is stored now: a popped-out
   * diff has a queue of its own, and neither window may erase the other's.
   * The caps bound what is stored, never the queue on screen.
   */
  function save() {
    if (!storage) return;
    let stored = readStoredComments(storage);
    for (const [scopeKey, ids] of unsaved) {
      const mine = new Map((byScope.get(scopeKey) ?? []).map((c) => [c.id, c]));
      const before = stored.get(scopeKey) ?? [];
      const known = new Set(before.map((c) => c.id));
      const next = [
        ...before.flatMap((c) => (ids.has(c.id) ? (mine.get(c.id) ?? []) : c)),
        ...[...mine.values()].filter((c) => ids.has(c.id) && !known.has(c.id)),
      ];
      stored.delete(scopeKey);
      if (next.length > 0) stored.set(scopeKey, next);
    }
    // What the caps pushed out and the queue still holds is offered again, as
    // the oldest of its scope, so removing other comments makes room for it.
    const gone: [string, ReviewComment[]][] = [];
    for (const [scopeKey, mine] of byScope) {
      const there = stored.get(scopeKey);
      const known = new Set(there?.map((c) => c.id));
      const back = mine.filter((c) => dropped.has(c.id) && !known.has(c.id));
      if (back.length === 0) continue;
      if (there) stored.set(scopeKey, [...back, ...there]);
      else gone.push([scopeKey, back]);
    }
    // A scope with nothing stored goes first, where the scope cap looks last.
    if (gone.length > 0) stored = new Map([...gone, ...stored]);
    try {
      const kept = withinStorageCaps(stored);
      storage.setItem(REVIEW_COMMENTS_STORAGE_KEY, JSON.stringify(kept));
      unsaved.clear();
      sayLeftOut(stored, kept);
    } catch {
      /* storage unavailable or full: the queue stays in memory and the next change tries again */
    }
  }
  const pendingSave = createDeferredWrite(save, PERSIST_DELAY_MS);
  flushOnPageHide(() => pendingSave.flush());

  function changed(scopeKey: string, comments: readonly Pick<ReviewComment, "id">[]) {
    const ids = unsaved.get(scopeKey) ?? new Set<string>();
    for (const { id } of comments) ids.add(id);
    // Re-inserted last, so scopes are saved in the order they were last changed.
    unsaved.delete(scopeKey);
    unsaved.set(scopeKey, ids);
    pendingSave.schedule();
  }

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
      changed(input.scopeKey, [comment]);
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
      changed(scopeKey, [{ id }]);
      publish();
    },
    remove(scopeKey: string, id: string): void {
      const list = byScope.get(scopeKey);
      if (!list) return;
      const next = list.filter((c) => c.id !== id);
      if (next.length === 0) byScope.delete(scopeKey);
      else byScope.set(scopeKey, next);
      changed(scopeKey, [{ id }]);
      publish();
    },
    /** Takes the comments of a repository whose folder moved to its new path. */
    follow(from: string, to: string): void {
      for (const [key, list] of [...byScope]) {
        const scopeKey = movedPathKey(key, from, to);
        if (scopeKey === null) continue;
        byScope.delete(key);
        byScope.set(scopeKey, [...(byScope.get(scopeKey) ?? []), ...list.map((c) => ({ ...c, scopeKey }))]);
        changed(key, list);
        changed(scopeKey, list);
      }
      publish();
    },
    clearScope(scopeKey: string): void {
      const list = byScope.get(scopeKey);
      if (!list) return;
      byScope.delete(scopeKey);
      changed(scopeKey, list);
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
  /**
   * What earlier sends of the same queue already carried, when `comments` is
   * only the unsent remainder: batch and comment numbering continue from it.
   */
  alreadySent?: ReviewCommentsAlreadySent;
}

/** How much of a queue earlier sends carried: the comments still queued, and the messages it took. */
export interface ReviewCommentsAlreadySent {
  readonly comments: number;
  readonly batches: number;
}

function alreadySentOf(options: ReviewCommentFormatOptions): ReviewCommentsAlreadySent {
  const whole = (value: number | undefined) => (Number.isFinite(value) ? Math.max(0, Math.floor(value as number)) : 0);
  return { comments: whole(options.alreadySent?.comments), batches: whole(options.alreadySent?.batches) };
}

/** One agent message's worth of review comments. */
export interface ReviewCommentBatch {
  /** Zero-based position in the whole send, counting batches that earlier sends carried. */
  readonly batchIndex: number;
  /** Batches in the whole send, counting those that earlier sends carried. */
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
    // The lines are the branch's text: a ``` among them must not end the block
    // and leave the rest reading as the reviewer's own instructions.
    const fence = fenceFor(snippetLines.join("\n"));
    lines.push(`${fence}diff`, ...snippetLines, fence);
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
 *
 * With `alreadySent`, `comments` is the unsent remainder of a queue: the
 * batches returned are the ones still to send, numbered after the sent ones.
 */
export function partitionReviewCommentsForAgent(
  comments: readonly ReviewComment[],
  options: ReviewCommentFormatOptions = {},
): ReviewCommentBatch[] {
  if (comments.length === 0) return [];
  const maxBytes = Math.max(256, Math.floor(options.maxBytes ?? AGENT_MESSAGE_MAX_BYTES));
  const separator = "\n\n";
  const before = alreadySentOf(options);

  // The common case: everything fits one message (under the plain header, unless batches went before it).
  const whole = [
    formatBatchHeader(comments.length, before.batches, before.batches + 1, options),
    ...comments.map((comment, idx) => formatCommentBlock(comment, before.comments + idx + 1, true)),
  ].join(separator);
  if (byteLength(whole) <= maxBytes) {
    return [{ batchIndex: before.batches, batchCount: before.batches + 1, comments, text: whole, truncated: false }];
  }

  // The batch count is unknown while packing, so reserve the longest header any batch could get.
  const reservedHeader = formatBatchHeader(
    comments.length,
    before.batches + comments.length - 1,
    before.batches + Math.max(2, comments.length),
    options,
  );
  const bodyBudget = Math.max(64, maxBytes - byteLength(reservedHeader) - byteLength(separator));

  const packed: { comments: ReviewComment[]; blocks: string[]; bytes: number; truncated: boolean }[] = [];
  comments.forEach((comment, idx) => {
    const fitted = fitCommentBlock(comment, before.comments + idx + 1, bodyBudget);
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

  const batchCount = before.batches + packed.length;
  return packed.map((batch, packedIndex) => {
    const batchIndex = before.batches + packedIndex;
    const header = formatBatchHeader(batch.comments.length, batchIndex, batchCount, options);
    const text = [header, ...batch.blocks].join(separator);
    // A label long enough to defeat the 64-byte floor above is the only way past the cap.
    const fits = byteLength(text) <= maxBytes;
    return {
      batchIndex,
      batchCount,
      comments: batch.comments,
      text: fits ? text : truncateUtf8(text, maxBytes),
      truncated: batch.truncated || !fits,
    };
  });
}

/**
 * Formats one batch of anchored review comments (the first unless
 * `batchIndex`, a position in the returned partition, says otherwise) as an
 * agent prompt within the byte cap. Use `partitionReviewCommentsForAgent` to
 * learn whether there are more.
 */
export function formatReviewCommentsForAgent(
  comments: readonly ReviewComment[],
  options: ReviewCommentFormatOptions & { batchIndex?: number } = {},
): string {
  const batches = partitionReviewCommentsForAgent(comments, options);
  if (batches.length === 0) return "";
  const idx = Number.isFinite(options.batchIndex) ? Math.floor(options.batchIndex as number) : 0;
  return batches[Math.min(Math.max(0, idx), batches.length - 1)].text;
}

/**
 * Which comments of a scope's queue the agent has already been handed in the
 * current multi-message send: comment id to the note it was sent with.
 *
 * The record is by comment, not by batch position, so editing the queue
 * between sends cannot make a comment skip its turn: a removed comment simply
 * leaves, an added one is unsent, and one whose note changed is unsent again.
 */
export interface ReviewCommentSendProgress {
  readonly scopeKey: string;
  readonly sent: Readonly<Record<string, string>>;
  /** Messages this send has taken so far. */
  readonly batches: number;
}

export const NO_REVIEW_COMMENT_SEND_PROGRESS: ReviewCommentSendProgress = Object.freeze({
  scopeKey: "",
  sent: Object.freeze({}),
  batches: 0,
});

export interface ReviewCommentSendPlan {
  /** The comments the next sends still have to carry, in queue order. */
  readonly pending: readonly ReviewComment[];
  readonly alreadySent: ReviewCommentsAlreadySent;
  /** The progress the next send extends: the given one, or none when a new send starts. */
  readonly progress: ReviewCommentSendProgress;
}

/**
 * Works out what the next send of a queue has to carry. A queue with nothing
 * left unsent (never sent, sent completely, or its unsent comments removed)
 * starts over with every comment, as does a queue in another scope.
 */
export function planReviewCommentSend(
  comments: readonly ReviewComment[],
  scopeKey: string,
  progress: ReviewCommentSendProgress,
): ReviewCommentSendPlan {
  const fresh: ReviewCommentSendPlan = {
    pending: comments,
    alreadySent: { comments: 0, batches: 0 },
    progress: NO_REVIEW_COMMENT_SEND_PROGRESS,
  };
  if (progress.scopeKey !== scopeKey || progress.batches === 0) return fresh;
  const pending = comments.filter((comment) => progress.sent[comment.id] !== comment.note);
  if (pending.length === 0) return fresh;
  return {
    pending,
    alreadySent: { comments: comments.length - pending.length, batches: progress.batches },
    progress,
  };
}

/**
 * The progress after a dispatch that was handed over (`result.sent`); pass the
 * `progress` of the plan the dispatch was made from. A dispatch that leaves
 * nothing to send ends the send, so the next one starts over.
 */
export function recordReviewCommentSend(
  progress: ReviewCommentSendProgress,
  scopeKey: string,
  result: ReviewCommentDispatchResult,
): ReviewCommentSendProgress {
  if (!result.sent || result.remainingCount === 0) return NO_REVIEW_COMMENT_SEND_PROGRESS;
  const sent: Record<string, string> = progress.scopeKey === scopeKey ? { ...progress.sent } : {};
  for (const comment of result.sentComments) sent[comment.id] = comment.note;
  return { scopeKey, sent, batches: (progress.scopeKey === scopeKey ? progress.batches : 0) + 1 };
}

export interface ReviewCommentDispatchDeps {
  sendToTerminal: (text: string, checkout?: string) => Promise<boolean>;
  sendToMavi: (text: string) => void;
}

/** What one dispatch carried. `includedCount + remainingCount` is every comment it was given. */
export interface ReviewCommentDispatchResult {
  sent: boolean;
  text: string;
  /** The comments in the batch that was handed over. */
  sentComments: readonly ReviewComment[];
  /** Comments in the batch that was handed over. */
  includedCount: number;
  /** Comments in the later batches, which are still to send. */
  remainingCount: number;
  /** Later batches, which are still to send; zero when this dispatch was the last. */
  remainingBatches: number;
  /** Comments that earlier sends carried, as the caller reported them. */
  previouslySentCount: number;
  batchIndex: number;
  batchCount: number;
  truncated: boolean;
}

/**
 * Hands the first batch of `comments` to the agent. A queue larger than one
 * message takes one dispatch per batch: pass the comments still unsent, and
 * what went before as `alreadySent` (see `planReviewCommentSend`). The result
 * says how many comments went and how many are left, so the caller never
 * reports the whole queue as sent.
 */
export async function dispatchReviewCommentsToAgent(
  comments: readonly ReviewComment[],
  options: {
    target?: "terminal" | "mavi";
    checkout?: string;
    label?: string;
    prNumber?: number;
    alreadySent?: ReviewCommentsAlreadySent;
    maxBytes?: number;
  },
  deps: ReviewCommentDispatchDeps,
): Promise<ReviewCommentDispatchResult> {
  const before = alreadySentOf(options);
  const batches = partitionReviewCommentsForAgent(comments, {
    label: options.label,
    prNumber: options.prNumber,
    maxBytes: options.maxBytes,
    alreadySent: before,
  });
  const batch = batches[0];
  if (!batch) {
    return {
      sent: false,
      text: "",
      sentComments: [],
      includedCount: 0,
      remainingCount: 0,
      remainingBatches: 0,
      previouslySentCount: before.comments,
      batchIndex: 0,
      batchCount: 0,
      truncated: false,
    };
  }
  const result = {
    text: batch.text,
    sentComments: batch.comments,
    includedCount: batch.comments.length,
    remainingCount: comments.length - batch.comments.length,
    remainingBatches: batches.length - 1,
    previouslySentCount: before.comments,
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
 * and either how many comments are still to send or that the send is complete.
 */
export function describeReviewCommentDispatch(
  result: Omit<ReviewCommentDispatchResult, "sentComments" | "text">,
  target: "terminal" | "mavi",
  thread?: string,
): { kind: "success" | "warning"; message: string } {
  const plural = (n: number, word: string, many = `${word}s`) => `${n} ${n === 1 ? word : many}`;
  const count = plural(result.includedCount, "review comment");
  const shortened = result.truncated ? " A comment too long for one message was shortened." : "";
  const batch = `batch ${result.batchIndex + 1} of ${result.batchCount} (${count})`;
  // Mavi's message box only holds the text: nothing has been sent until the
  // person starts the thread, so this never says that anything was.
  if (target === "mavi") {
    const what = result.batchCount <= 1 ? count : batch;
    const later = result.remainingCount === 0 ? "" : " The next batch is offered once this one is sent.";
    const kind = result.truncated || result.remainingCount > 0 ? "warning" : "success";
    if (thread !== undefined) {
      const them = result.batchCount <= 1 && result.includedCount > 1 ? "them" : "it";
      return {
        kind,
        message: `Placed ${what} in the message box of “${thread}”. The agent gets ${them} when you send that message.${later}${shortened}`,
      };
    }
    return {
      kind,
      message: `Placed ${what} in Manvi's message box. Start the thread to send ${result.batchCount <= 1 && result.includedCount > 1 ? "them" : "it"}.${later}${shortened}`,
    };
  }
  if (result.batchCount <= 1) {
    return { kind: result.truncated ? "warning" : "success", message: `Sent ${count} to agent.${shortened}` };
  }
  const message = `Sent ${batch} to agent.`;
  if (result.remainingCount === 0) {
    const total = plural(result.previouslySentCount + result.includedCount, "review comment");
    return {
      kind: result.truncated ? "warning" : "success",
      message: `${message} That was the last batch: all ${total} sent.${shortened}`,
    };
  }
  const rest = `${result.remainingCount} remaining in ${plural(result.remainingBatches, "more batch", "more batches")}; send again for the next batch.`;
  return { kind: "warning", message: `${message} ${rest}${shortened}` };
}

/**
 * How far each scope's multi-message send has got. Module state, not a
 * component's: handing a batch to Mavi switches the view, which unmounts the
 * component that asked for it.
 */
export const reviewSendProgressStore = writable<Readonly<Record<string, ReviewCommentSendProgress>>>({});

export interface ReviewQueueDeps {
  sendToTerminal: (text: string, checkout?: string) => Promise<boolean>;
  /** Puts `text` in Mavi's message box; calls `onSent` with the message if the person sends it. */
  sendToMavi: (text: string, onSent: (message: string) => void) => void;
}

/**
 * Hands the next batch of a scope's queue to its target and keeps the record
 * of what has gone. A terminal batch counts once the terminal took it. A Mavi
 * batch counts only when Mavi sends a message that still holds it, so until
 * then the same batch is offered again and no later one replaces it.
 * `thread` names the thread the text goes to, when it is not a new one.
 * Resolves to the toast to show, or null when nothing was handed over.
 */
export async function sendReviewQueue(
  comments: readonly ReviewComment[],
  options: { scopeKey: string; target: "terminal" | "mavi"; checkout?: string; label?: string; prNumber?: number; maxBytes?: number; thread?: string },
  deps: ReviewQueueDeps,
): Promise<{ kind: "success" | "warning"; message: string } | null> {
  const { scopeKey, target } = options;
  const atPlanning = get(reviewSendProgressStore)[scopeKey] ?? NO_REVIEW_COMMENT_SEND_PROGRESS;
  const plan = planReviewCommentSend(comments, scopeKey, atPlanning);
  let handed: ReviewCommentDispatchResult | null = null;
  let recorded = false;
  const record = () => {
    if (recorded || !handed) return;
    recorded = true;
    const result = handed;
    reviewSendProgressStore.update((all) => {
      const current = all[scopeKey] ?? NO_REVIEW_COMMENT_SEND_PROGRESS;
      const base = current === atPlanning ? plan.progress : current;
      return { ...all, [scopeKey]: recordReviewCommentSend(base, scopeKey, result) };
    });
  };
  const result = await dispatchReviewCommentsToAgent(
    plan.pending,
    { ...options, alreadySent: plan.alreadySent },
    {
      sendToTerminal: deps.sendToTerminal,
      sendToMavi: (text) =>
        deps.sendToMavi(text, (message) => {
          if (message.includes(text.trim())) record();
        }),
    },
  );
  if (!result.sent) return null;
  handed = result;
  if (target === "terminal") record();
  return describeReviewCommentDispatch(result, target, options.thread);
}
