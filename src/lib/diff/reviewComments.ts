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
export type ReviewCommentSource = "local" | "remote";

/** Explicit delimiters framing untrusted remote comments, diff hunks, and CI logs. */
export const UNTRUSTED_CI_LOG_BEGIN = "<<<UNTRUSTED_CI_LOG_BEGIN>>>";
export const UNTRUSTED_CI_LOG_END = "<<<UNTRUSTED_CI_LOG_END>>>";

export interface ReviewThreadReply {
  readonly id: string;
  readonly author: string;
  readonly body: string;
  readonly createdAt: string;
  readonly url: string;
}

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
  /** `"local"` (default) for in-memory notes, `"remote"` for GitHub GraphQL review threads. */
  readonly source?: ReviewCommentSource;
  readonly threadId?: string;
  readonly author?: string;
  readonly isResolved?: boolean;
  readonly isOutdated?: boolean;
  readonly url?: string;
  readonly diffHunk?: string;
  readonly threadComments?: readonly ReviewThreadReply[];
}

/** Neutralizes spoofed untrusted-block delimiters and wraps text in explicit boundaries. */
export function frameUntrustedBlock(raw: string): string {
  const cleaned = safeText(raw)
    .replaceAll(UNTRUSTED_CI_LOG_BEGIN, "[UNTRUSTED_DELIMITER_STRIPPED]")
    .replaceAll(UNTRUSTED_CI_LOG_END, "[UNTRUSTED_DELIMITER_STRIPPED]");
  return `${UNTRUSTED_CI_LOG_BEGIN}\n${cleaned}\n${UNTRUSTED_CI_LOG_END}`;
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
    const metaTags: string[] = [];
    if (comment.source === "remote") {
      metaTags.push(comment.author ? `remote @${safeText(comment.author)}` : "remote");
    }
    if (comment.isResolved) metaTags.push("resolved");
    if (comment.isOutdated) metaTags.push("outdated");
    const tagSuffix = metaTags.length > 0 ? ` [${metaTags.join(", ")}]` : "";
    const lines = [`${idx + 1}. ${anchor}${tagSuffix}`];
    if (comment.source === "remote") {
      const remoteParts: string[] = [];
      if (comment.snippet) {
        const snippetLines = comment.snippet.split(/\r?\n/).slice(0, 12);
        remoteParts.push("```diff", ...snippetLines, "```");
      }
      if (comment.threadComments && comment.threadComments.length > 1) {
        for (const reply of comment.threadComments) {
          remoteParts.push(`@${reply.author || "reviewer"}: ${reply.body}`);
        }
      } else {
        remoteParts.push(`Note: ${comment.note}`);
      }
      lines.push(frameUntrustedBlock(remoteParts.join("\n")));
    } else {
      if (comment.snippet) {
        const snippetLines = comment.snippet.split(/\r?\n/).slice(0, 12).map((l) => safeText(l));
        lines.push("```diff", ...snippetLines, "```");
      }
      lines.push(`Note: ${safeText(comment.note)}`);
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
