/**
 * Anchored multi-comment review queue for DiffViewer and PullRequestDetail.
 *
 * Allows reviewers to capture line/range comments across multiple files in a
 * diff or PR, displays anchored counts/pills, and formats them into a bounded
 * prompt dispatched through Waylode's agent bridge (`sendToAgentFromPage` or
 * `composeMaviThread`).
 */

import { writable } from "svelte/store";
import {
  createDeferredWrite,
  flushOnPageHide,
  type DeferredWriteTimers,
} from "../async/deferredWrite";
import { safeText } from "../terminal/agentPromptText";
import { AGENT_MESSAGE_MAX_BYTES } from "../workbench/sendToAgent";

export const REVIEW_COMMENTS_STORAGE_KEY = "waylode.diff.review-comments.v1";
export const MAX_REVIEW_COMMENT_SCOPES = 64;
export const MAX_STORED_REVIEW_COMMENTS = 300;
const PERSIST_DELAY_MS = 120;
const OMISSION_RESERVE_BYTES = 80;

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
  readonly resolved: boolean;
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

export interface FormattedReviewComments {
  readonly text: string;
  readonly includedCount: number;
  readonly omittedCount: number;
  readonly totalCount: number;
}

export interface ReviewCommentStorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

export interface ReviewCommentsStoreOptions {
  storage?: ReviewCommentStorageLike | null;
  flushDelayMs?: number;
  timers?: DeferredWriteTimers;
  registerPageHide?: boolean;
}

function defaultStorage(): ReviewCommentStorageLike | null {
  try {
    return typeof globalThis.localStorage !== "undefined" ? globalThis.localStorage : null;
  } catch {
    return null;
  }
}

function nextId(): string {
  try {
    return crypto.randomUUID();
  } catch {
    return `rc-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
  }
}

function normalizeSide(value: unknown): ReviewCommentSide {
  return value === "old" || value === "new" || value === "ctx" ? value : "new";
}

function parseComment(raw: unknown, scopeKey: string): ReviewComment | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const item = raw as Record<string, unknown>;
  if (
    typeof item.id !== "string" ||
    item.id.length === 0 ||
    typeof item.filePath !== "string" ||
    item.filePath.length === 0 ||
    typeof item.note !== "string"
  ) {
    return null;
  }
  const note = item.note.trim();
  if (!note) return null;
  const rawStart = typeof item.startLine === "number" && Number.isFinite(item.startLine) ? item.startLine : NaN;
  if (!Number.isFinite(rawStart) || rawStart < 1) return null;
  const startLine = Math.max(1, Math.floor(rawStart));
  const rawEnd = typeof item.endLine === "number" && Number.isFinite(item.endLine) ? item.endLine : startLine;
  const endLine = Math.max(startLine, Math.floor(rawEnd));
  const createdAt =
    typeof item.createdAt === "number" && Number.isFinite(item.createdAt) ? item.createdAt : 0;

  return {
    id: item.id,
    scopeKey,
    filePath: item.filePath,
    startLine,
    endLine,
    side: normalizeSide(item.side),
    snippet: typeof item.snippet === "string" ? item.snippet : "",
    note,
    createdAt,
    resolved: item.resolved === true,
  };
}

/**
 * Enforces the LRU scope cap (64 scopes) and total stored comment cap (300 comments)
 * in-place on `byScope`, evicting the oldest entries from the least-recently-used
 * scopes first so recent review work is always preserved.
 */
function trimScopesInPlace(byScope: Map<string, ReviewComment[]>): void {
  while (byScope.size > MAX_REVIEW_COMMENT_SCOPES) {
    const oldestKey = byScope.keys().next().value;
    if (oldestKey === undefined) break;
    byScope.delete(oldestKey);
  }

  let total = 0;
  for (const list of byScope.values()) {
    total += list.length;
  }
  if (total <= MAX_STORED_REVIEW_COMMENTS) return;

  let excess = total - MAX_STORED_REVIEW_COMMENTS;
  for (const [scopeKey, list] of [...byScope.entries()]) {
    if (excess <= 0) break;
    if (list.length <= excess) {
      byScope.delete(scopeKey);
      excess -= list.length;
    } else {
      byScope.set(scopeKey, list.slice(excess));
      excess = 0;
    }
  }
}

function readStorage(storage: ReviewCommentStorageLike | null): Map<string, ReviewComment[]> {
  const byScope = new Map<string, ReviewComment[]>();
  if (!storage) return byScope;
  try {
    const raw = storage.getItem(REVIEW_COMMENTS_STORAGE_KEY);
    if (!raw) return byScope;
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return byScope;
    for (const [scopeKey, entries] of Object.entries(parsed as Record<string, unknown>)) {
      if (!scopeKey || !Array.isArray(entries)) continue;
      const valid: ReviewComment[] = [];
      for (const entry of entries) {
        const comment = parseComment(entry, scopeKey);
        if (comment) valid.push(comment);
      }
      if (valid.length > 0) {
        byScope.set(scopeKey, valid);
      }
    }
    trimScopesInPlace(byScope);
    return byScope;
  } catch {
    return new Map<string, ReviewComment[]>();
  }
}

function mapToRecord(byScope: Map<string, ReviewComment[]>): Record<string, ReviewComment[]> {
  const out: Record<string, ReviewComment[]> = {};
  for (const [k, list] of byScope.entries()) {
    out[k] = list;
  }
  return out;
}

function writeStorage(
  storage: ReviewCommentStorageLike | null,
  byScope: Map<string, ReviewComment[]>,
): void {
  if (!storage) return;
  try {
    storage.setItem(REVIEW_COMMENTS_STORAGE_KEY, JSON.stringify(mapToRecord(byScope)));
  } catch {
    /* storage unavailable or quota exceeded: keep in-memory state */
  }
}

export function createReviewCommentsStore(options: ReviewCommentsStoreOptions = {}) {
  const getStorage = () => (options.storage !== undefined ? options.storage : defaultStorage());
  let byScope = readStorage(getStorage());
  const { subscribe, set } = writable<Record<string, ReviewComment[]>>(mapToRecord(byScope));

  const pendingSave = createDeferredWrite(
    () => writeStorage(getStorage(), byScope),
    options.flushDelayMs ?? PERSIST_DELAY_MS,
    options.timers,
  );
  if (options.registerPageHide !== false) {
    flushOnPageHide(() => pendingSave.flush());
  }

  function touchScope(scopeKey: string, nextList: ReviewComment[]) {
    byScope.delete(scopeKey);
    if (nextList.length > 0) {
      byScope.set(scopeKey, nextList);
    }
  }

  function publish(persist = true) {
    trimScopesInPlace(byScope);
    set(mapToRecord(byScope));
    if (persist) {
      pendingSave.schedule();
    }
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
        resolved: false,
      };
      const existing = byScope.get(input.scopeKey) ?? [];
      touchScope(input.scopeKey, [...existing, comment]);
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
      let changed = false;
      const next = list.map((c) => {
        if (c.id !== id) return c;
        changed = true;
        return { ...c, note: trimmed };
      });
      if (!changed) return;
      touchScope(scopeKey, next);
      publish();
    },
    toggleResolved(scopeKey: string, id: string): void {
      const list = byScope.get(scopeKey);
      if (!list) return;
      let changed = false;
      const next = list.map((c) => {
        if (c.id !== id) return c;
        changed = true;
        return { ...c, resolved: !c.resolved };
      });
      if (!changed) return;
      touchScope(scopeKey, next);
      publish();
    },
    remove(scopeKey: string, id: string): void {
      const list = byScope.get(scopeKey);
      if (!list) return;
      const next = list.filter((c) => c.id !== id);
      if (next.length === list.length) return;
      touchScope(scopeKey, next);
      publish();
    },
    clearScope(scopeKey: string): void {
      if (!byScope.has(scopeKey)) return;
      byScope.delete(scopeKey);
      publish();
    },
    flush(): void {
      pendingSave.flush();
    },
    reloadForTest(): void {
      pendingSave.cancel();
      byScope = readStorage(getStorage());
      publish(false);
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

function omissionNotice(omittedCount: number): string {
  return `(${omittedCount} additional review comment${omittedCount === 1 ? "" : "s"} omitted to fit the prompt size limit.)`;
}

/**
 * Formats anchored review comments into a deterministic, control-char-safe
 * agent prompt strictly capped to `AGENT_MESSAGE_MAX_BYTES`.
 *
 * Excludes resolved comments by default and reserves 80 bytes for an explicit
 * omission notice so callers can warn reviewers whenever comments do not fit.
 */
export function formatReviewCommentsForAgent(
  comments: readonly ReviewComment[],
  options: {
    label?: string;
    prNumber?: number;
    includeResolved?: boolean;
    maxBytes?: number;
  } = {},
): FormattedReviewComments {
  const includeResolved = options.includeResolved === true;
  const maxBytes = Math.max(1, options.maxBytes ?? AGENT_MESSAGE_MAX_BYTES);
  const active = comments.filter(
    (c) => (includeResolved || !c.resolved) && c.note.trim().length > 0,
  );
  const totalCount = active.length;
  if (totalCount === 0) {
    return { text: "", includedCount: 0, omittedCount: 0, totalCount: 0 };
  }

  const header = options.prNumber
    ? `Please address these ${totalCount} review comment${totalCount === 1 ? "" : "s"} on PR #${options.prNumber}:`
    : options.label
      ? `Please address these ${totalCount} review comment${totalCount === 1 ? "" : "s"} (${safeText(options.label)}):`
      : `Please address these ${totalCount} review comment${totalCount === 1 ? "" : "s"}:`;

  const blocks = active.map((comment, idx) => {
    const anchor = formatLineAnchor(comment);
    const lines = [`${idx + 1}. ${anchor}`];
    if (comment.snippet) {
      const snippetLines = comment.snippet
        .split(/\r?\n/)
        .slice(0, 12)
        .map((l) => safeText(l));
      lines.push("```diff", ...snippetLines, "```");
    }
    lines.push(`Note: ${safeText(comment.note)}`);
    return lines.join("\n");
  });

  const encoder = new TextEncoder();
  const parts: string[] = [header];
  let includedCount = 0;
  let omittedCount = 0;

  for (let i = 0; i < blocks.length; i += 1) {
    const block = blocks[i];
    const hasMore = i < blocks.length - 1;
    const budget = hasMore ? Math.max(0, maxBytes - OMISSION_RESERVE_BYTES) : maxBytes;
    const candidate = `${parts.join("\n\n")}\n\n${block}`;
    if (encoder.encode(candidate).length <= budget) {
      parts.push(block);
      includedCount += 1;
    } else {
      omittedCount = blocks.length - includedCount;
      break;
    }
  }

  if (omittedCount > 0) {
    let notice = omissionNotice(omittedCount);
    while (
      parts.length > 1 &&
      encoder.encode(`${parts.join("\n\n")}\n\n${notice}`).length > maxBytes
    ) {
      parts.pop();
      includedCount -= 1;
      omittedCount += 1;
      notice = omissionNotice(omittedCount);
    }
    const withNotice = `${parts.join("\n\n")}\n\n${notice}`;
    if (encoder.encode(withNotice).length <= maxBytes) {
      parts.push(notice);
    } else {
      // Fallback for extremely small custom maxBytes: keep notice within byte cap.
      const fallback = encoder.encode(notice).length <= maxBytes ? notice : "";
      return { text: fallback, includedCount, omittedCount, totalCount };
    }
  }

  return {
    text: parts.join("\n\n"),
    includedCount,
    omittedCount,
    totalCount,
  };
}

export interface ReviewCommentDispatchDeps {
  sendToTerminal: (text: string, checkout?: string) => Promise<boolean>;
  sendToMavi: (text: string) => void;
}

export interface DispatchReviewCommentsResult extends FormattedReviewComments {
  readonly sent: boolean;
}

export async function dispatchReviewCommentsToAgent(
  comments: readonly ReviewComment[],
  options: {
    target?: "terminal" | "mavi";
    checkout?: string;
    label?: string;
    prNumber?: number;
    includeResolved?: boolean;
    maxBytes?: number;
  },
  deps: ReviewCommentDispatchDeps,
): Promise<DispatchReviewCommentsResult> {
  const formatted = formatReviewCommentsForAgent(comments, {
    label: options.label,
    prNumber: options.prNumber,
    includeResolved: options.includeResolved,
    maxBytes: options.maxBytes,
  });
  if (!formatted.text) {
    return { sent: false, ...formatted };
  }
  if (options.target === "mavi") {
    deps.sendToMavi(formatted.text);
    return { sent: true, ...formatted };
  }
  const ok = await deps.sendToTerminal(formatted.text, options.checkout);
  return { sent: ok, ...formatted };
}
