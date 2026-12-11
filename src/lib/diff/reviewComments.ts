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
import type {
  PrInlineReviewComment,
  PrReviewThread,
  PrThreadComment,
} from "../github/types";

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

/**
 * Formats anchored review comments into a deterministic, control-char-safe
 * agent prompt capped to `AGENT_MESSAGE_MAX_BYTES`.
 */
export function formatReviewCommentsForAgent(
  comments: readonly ReviewComment[],
  options: { label?: string; prNumber?: number } = {},
): string {
  if (comments.length === 0) return "";
  const header = options.prNumber
    ? `Please address these ${comments.length} review comment${comments.length === 1 ? "" : "s"} on PR #${options.prNumber}:`
    : options.label
      ? `Please address these ${comments.length} review comment${comments.length === 1 ? "" : "s"} (${safeText(options.label)}):`
      : `Please address these ${comments.length} review comment${comments.length === 1 ? "" : "s"}:`;

  const blocks = comments.map((comment, idx) => {
    const anchor = formatLineAnchor(comment);
    const lines = [`${idx + 1}. ${anchor}`];
    if (comment.snippet) {
      const snippetLines = comment.snippet.split(/\r?\n/).slice(0, 12).map((l) => safeText(l));
      lines.push("```diff", ...snippetLines, "```");
    }
    lines.push(`Note: ${safeText(comment.note)}`);
    return lines.join("\n");
  });

  const encoder = new TextEncoder();
  const parts: string[] = [header];
  for (const block of blocks) {
    const candidate = `${parts.join("\n\n")}\n\n${block}`;
    if (encoder.encode(candidate).length <= AGENT_MESSAGE_MAX_BYTES) {
      parts.push(block);
    } else {
      break;
    }
  }
  return parts.join("\n\n");
}

export interface ReviewCommentDispatchDeps {
  sendToTerminal: (text: string, checkout?: string) => Promise<boolean>;
  sendToMavi: (text: string) => void;
}

export async function dispatchReviewCommentsToAgent(
  comments: readonly ReviewComment[],
  options: {
    target?: "terminal" | "mavi";
    checkout?: string;
    label?: string;
    prNumber?: number;
  },
  deps: ReviewCommentDispatchDeps,
): Promise<{ sent: boolean; text: string }> {
  const text = formatReviewCommentsForAgent(comments, {
    label: options.label,
    prNumber: options.prNumber,
  });
  if (!text) return { sent: false, text: "" };
  if (options.target === "mavi") {
    deps.sendToMavi(text);
    return { sent: true, text };
  }
  const ok = await deps.sendToTerminal(text, options.checkout);
  return { sent: ok, text };
}

/** Bidirectional PR review session state for one PR scope. */
export interface PrReviewSessionState {
  readonly threads: readonly PrReviewThread[];
  readonly replyDrafts: Readonly<Record<string, string>>;
}

const EMPTY_SESSION: PrReviewSessionState = Object.freeze({
  threads: [],
  replyDrafts: {},
});

function createPrReviewSessionStore() {
  const byScope = new Map<string, PrReviewSessionState>();
  const { subscribe, set } = writable<Record<string, PrReviewSessionState>>({});

  function publish() {
    const out: Record<string, PrReviewSessionState> = {};
    for (const [k, state] of byScope.entries()) {
      out[k] = state;
    }
    set(out);
  }

  function getOrEmpty(scopeKey: string): PrReviewSessionState {
    return byScope.get(scopeKey) ?? EMPTY_SESSION;
  }

  return {
    subscribe,
    forScope(scopeKey: string): PrReviewSessionState {
      return getOrEmpty(scopeKey);
    },
    threadsForScope(scopeKey: string): readonly PrReviewThread[] {
      return getOrEmpty(scopeKey).threads;
    },
    replyDraft(scopeKey: string, threadId: string): string {
      return getOrEmpty(scopeKey).replyDrafts[threadId] ?? "";
    },
    syncThreads(scopeKey: string, threads: readonly PrReviewThread[]): void {
      if (!scopeKey) return;
      const prev = getOrEmpty(scopeKey);
      byScope.set(scopeKey, {
        threads: [...threads],
        replyDrafts: prev.replyDrafts,
      });
      publish();
    },
    applyThreadReply(scopeKey: string, threadId: string, comment: PrThreadComment): void {
      const prev = byScope.get(scopeKey);
      if (!prev) return;
      const nextThreads = prev.threads.map((t) =>
        t.id === threadId
          ? {
              ...t,
              comments: t.comments.some((c) => c.id === comment.id)
                ? t.comments
                : [...t.comments, comment],
            }
          : t,
      );
      const nextDrafts = { ...prev.replyDrafts };
      delete nextDrafts[threadId];
      byScope.set(scopeKey, { threads: nextThreads, replyDrafts: nextDrafts });
      publish();
    },
    applyThreadResolution(scopeKey: string, threadId: string, isResolved: boolean): void {
      const prev = byScope.get(scopeKey);
      if (!prev) return;
      byScope.set(scopeKey, {
        ...prev,
        threads: prev.threads.map((t) =>
          t.id === threadId ? { ...t, is_resolved: isResolved } : t,
        ),
      });
      publish();
    },
    setReplyDraft(scopeKey: string, threadId: string, body: string): void {
      if (!scopeKey || !threadId) return;
      const prev = getOrEmpty(scopeKey);
      const nextDrafts = { ...prev.replyDrafts };
      if (body.length === 0) {
        delete nextDrafts[threadId];
      } else {
        nextDrafts[threadId] = body;
      }
      byScope.set(scopeKey, {
        threads: prev.threads,
        replyDrafts: nextDrafts,
      });
      publish();
    },
    clearReplyDraft(scopeKey: string, threadId: string): void {
      this.setReplyDraft(scopeKey, threadId, "");
    },
    clearScope(scopeKey: string): void {
      if (!byScope.has(scopeKey)) return;
      byScope.delete(scopeKey);
      publish();
    },
  };
}

export const prReviewSessionStore = createPrReviewSessionStore();

/** Maps local draft review comments to GitHub GraphQL inline review comments. */
export function toInlineReviewComments(
  comments: readonly ReviewComment[],
): PrInlineReviewComment[] {
  return comments
    .filter((c) => c.filePath.trim().length > 0 && c.note.trim().length > 0 && c.endLine > 0)
    .map((c) => ({
      path: c.filePath,
      line: c.endLine,
      start_line: c.endLine > c.startLine ? c.startLine : null,
      side: c.side === "old" ? "LEFT" : "RIGHT",
      body: c.note.trim(),
    }));
}

function formatThreadAnchor(thread: PrReviewThread): string {
  const safePath = safeText(thread.path || "pull-request");
  const line = thread.line ?? thread.original_line;
  if (!line) return safePath;
  if (thread.start_line && thread.start_line < line) {
    return `${safePath}:${thread.start_line}-${line}`;
  }
  return `${safePath}:${line}`;
}

/**
 * Formats one or more synced GitHub review threads into a bounded,
 * control-char-safe prompt for a local terminal agent or Mavi.
 */
export function formatPrThreadsForAgent(
  threads: readonly PrReviewThread[],
  options: { prNumber?: number; label?: string } = {},
): string {
  if (threads.length === 0) return "";
  const header = options.prNumber
    ? `Please address ${threads.length === 1 ? "this GitHub review thread" : `these ${threads.length} GitHub review threads`} on PR #${options.prNumber}:`
    : options.label
      ? `Please address ${threads.length === 1 ? "this GitHub review thread" : `these ${threads.length} GitHub review threads`} (${safeText(options.label)}):`
      : `Please address ${threads.length === 1 ? "this GitHub review thread" : `these ${threads.length} GitHub review threads`}:`;

  const blocks = threads.map((thread, idx) => {
    const anchor = formatThreadAnchor(thread);
    const status = thread.is_resolved ? "resolved" : thread.is_outdated ? "outdated" : "unresolved";
    const lines = [`${idx + 1}. ${anchor} (${status})`];
    const firstHunk = thread.comments.find((c) => c.diff_hunk.trim().length > 0)?.diff_hunk ?? "";
    if (firstHunk) {
      const hunkLines = firstHunk.split(/\r?\n/).slice(-10).map((l) => safeText(l));
      lines.push("```diff", ...hunkLines, "```");
    }
    for (const comment of thread.comments.slice(0, 8)) {
      const author = safeText(comment.author || "reviewer");
      lines.push(`@${author}: ${safeText(comment.body)}`);
    }
    return lines.join("\n");
  });

  const encoder = new TextEncoder();
  const parts: string[] = [header];
  for (const block of blocks) {
    const candidate = `${parts.join("\n\n")}\n\n${block}`;
    if (encoder.encode(candidate).length <= AGENT_MESSAGE_MAX_BYTES) {
      parts.push(block);
    } else {
      break;
    }
  }
  return parts.join("\n\n");
}

/**
 * Formats both local draft comments and synced GitHub review threads together
 * into a single bounded prompt for an agent or Mavi.
 */
export function formatReviewSessionForAgent(
  input: {
    drafts?: readonly ReviewComment[];
    threads?: readonly PrReviewThread[];
  },
  options: { prNumber?: number; label?: string } = {},
): string {
  const sections: string[] = [];
  if (input.threads && input.threads.length > 0) {
    sections.push(formatPrThreadsForAgent(input.threads, options));
  }
  if (input.drafts && input.drafts.length > 0) {
    sections.push(formatReviewCommentsForAgent(input.drafts, options));
  }
  if (sections.length === 0) return "";
  const combined = sections.join("\n\n");
  const encoder = new TextEncoder();
  if (encoder.encode(combined).length <= AGENT_MESSAGE_MAX_BYTES) {
    return combined;
  }
  return sections[0] ?? "";
}

export async function dispatchPrThreadsToAgent(
  threads: readonly PrReviewThread[],
  options: {
    target?: "terminal" | "mavi";
    checkout?: string;
    label?: string;
    prNumber?: number;
  },
  deps: ReviewCommentDispatchDeps,
): Promise<{ sent: boolean; text: string }> {
  const text = formatPrThreadsForAgent(threads, {
    label: options.label,
    prNumber: options.prNumber,
  });
  if (!text) return { sent: false, text: "" };
  if (options.target === "mavi") {
    deps.sendToMavi(text);
    return { sent: true, text };
  }
  const ok = await deps.sendToTerminal(text, options.checkout);
  return { sent: ok, text };
}
