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
import type { PullRequestReviewThread, RunFailedLogSnippet } from "../github/types";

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

const UTF8_ENCODER = new TextEncoder();

function truncateToUtf8Bytes(text: string, maxBytes: number): string {
  if (maxBytes <= 0) return "";
  if (UTF8_ENCODER.encode(text).length <= maxBytes) return text;
  let lo = 0;
  let hi = text.length;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (UTF8_ENCODER.encode(text.slice(0, mid)).length <= maxBytes) {
      lo = mid;
    } else {
      hi = mid - 1;
    }
  }
  return text.slice(0, lo);
}

/** Formats a file/line anchor for a GitHub PR review thread. */
export function formatThreadLocation(thread: Pick<PullRequestReviewThread, "path" | "line" | "original_line">): string {
  const safePath = safeText(thread.path || "general");
  const line = thread.line ?? thread.original_line;
  return line && line > 0 ? `${safePath}:${line}` : safePath;
}

/**
 * Formats one or more GitHub PR review threads into a deterministic,
 * control-char-safe agent prompt strictly capped to `AGENT_MESSAGE_MAX_BYTES`.
 */
export function formatGitHubReviewThreadsForAgent(
  threads: readonly PullRequestReviewThread[],
  options: { prNumber: number; prTitle?: string },
): string {
  if (threads.length === 0) return "";
  const titleSuffix = options.prTitle?.trim() ? ` (${safeText(options.prTitle.trim())})` : "";
  const header = `Please address ${threads.length === 1 ? "this GitHub review thread" : `these ${threads.length} GitHub review threads`} on PR #${options.prNumber}${titleSuffix}:`;

  const blocks = threads.map((thread, idx) => {
    const location = formatThreadLocation(thread);
    const statusNote = thread.is_outdated ? " [outdated]" : "";
    const lines = [`${idx + 1}. ${location}${statusNote}`];
    for (const comment of thread.comments) {
      const author = safeText(comment.author || "reviewer");
      const body = safeText(comment.body || "").trim();
      if (body) {
        lines.push(`@${author}: ${body}`);
      }
    }
    if (lines.length === 1) {
      lines.push("(No comment text)");
    }
    return lines.join("\n");
  });

  const parts: string[] = [header];
  let omitted = 0;
  const maxOmissionNoteBytes = UTF8_ENCODER.encode(
    `\n\n[${blocks.length} additional review threads omitted due to prompt size limit]`,
  ).length;
  for (let i = 0; i < blocks.length; i += 1) {
    const block = blocks[i];
    const candidate = `${parts.join("\n\n")}\n\n${block}`;
    const reserve = i < blocks.length - 1 ? maxOmissionNoteBytes : 0;
    if (UTF8_ENCODER.encode(candidate).length + reserve <= AGENT_MESSAGE_MAX_BYTES) {
      parts.push(block);
    } else {
      if (parts.length === 1) {
        const prefix = `${header}\n\n`;
        const marker = "\n… [truncated]";
        const extraReserve = blocks.length > 1 ? maxOmissionNoteBytes : 0;
        const budget =
          AGENT_MESSAGE_MAX_BYTES -
          UTF8_ENCODER.encode(prefix).length -
          UTF8_ENCODER.encode(marker).length -
          extraReserve;
        if (budget > 0) {
          parts.push(`${truncateToUtf8Bytes(block, budget)}${marker}`);
          omitted = blocks.length - 1;
          break;
        }
      }
      omitted = blocks.length - i;
      break;
    }
  }
  if (omitted > 0) {
    const note = `[${omitted} additional review thread${omitted === 1 ? "" : "s"} omitted due to prompt size limit]`;
    const withNote = `${parts.join("\n\n")}\n\n${note}`;
    if (UTF8_ENCODER.encode(withNote).length <= AGENT_MESSAGE_MAX_BYTES) {
      parts.push(note);
    }
  }
  return truncateToUtf8Bytes(parts.join("\n\n"), AGENT_MESSAGE_MAX_BYTES);
}

export async function dispatchGitHubReviewThreadsToAgent(
  threads: readonly PullRequestReviewThread[],
  options: {
    target?: "terminal" | "mavi";
    checkout?: string;
    prNumber: number;
    prTitle?: string;
  },
  deps: ReviewCommentDispatchDeps,
): Promise<{ sent: boolean; text: string }> {
  const text = formatGitHubReviewThreadsForAgent(threads, {
    prNumber: options.prNumber,
    prTitle: options.prTitle,
  });
  if (!text) return { sent: false, text: "" };
  if (options.target === "mavi") {
    deps.sendToMavi(text);
    return { sent: true, text };
  }
  const ok = await deps.sendToTerminal(text, options.checkout);
  return { sent: ok, text };
}

export interface CiFailurePromptInput {
  runId?: number | null;
  workflowName?: string;
  checkName?: string;
  branch?: string;
  prNumber?: number;
  url?: string;
  snippet?: RunFailedLogSnippet | null;
}

const UNTRUSTED_CI_LOG_END_MARKER = "<<<UNTRUSTED_CI_LOG_END>>>";

/**
 * Formats a failing CI check or workflow run and its framed log snippet into
 * a bounded agent prompt capped to `AGENT_MESSAGE_MAX_BYTES`.
 */
export function formatCiFailureForAgent(input: CiFailurePromptInput): string {
  const name = safeText((input.checkName || input.workflowName || "CI check").trim());
  const contextBits: string[] = [];
  if (input.workflowName && input.checkName && input.workflowName !== input.checkName) {
    contextBits.push(`workflow: ${safeText(input.workflowName)}`);
  }
  if (input.prNumber) contextBits.push(`PR #${input.prNumber}`);
  if (input.branch) contextBits.push(`branch: ${safeText(input.branch)}`);
  if (input.runId) contextBits.push(`run #${input.runId}`);

  const headerLines = [
    `Please diagnose and fix the failing CI check "${name}"${contextBits.length ? ` (${contextBits.join(", ")})` : ""}.`,
  ];
  if (input.url) {
    headerLines.push(`Check URL: ${safeText(input.url)}`);
  }
  if (input.snippet?.truncated) {
    headerLines.push("Note: Failed CI logs were truncated to fit size limits.");
  }
  if ((input.snippet?.redacted_secrets ?? 0) > 0) {
    headerLines.push("Note: Potential secrets were redacted from the log snippet.");
  }

  const header = headerLines.join("\n");
  const framed = input.snippet?.framed_text?.trim();
  if (!framed) {
    return truncateToUtf8Bytes(header, AGENT_MESSAGE_MAX_BYTES);
  }

  const full = `${header}\n\n${framed}`;
  if (UTF8_ENCODER.encode(full).length <= AGENT_MESSAGE_MAX_BYTES) {
    return full;
  }

  const suffix = `\n… [truncated to fit prompt limit]\n${UNTRUSTED_CI_LOG_END_MARKER}`;
  const prefix = `${header}\n\n`;
  const budget =
    AGENT_MESSAGE_MAX_BYTES -
    UTF8_ENCODER.encode(prefix).length -
    UTF8_ENCODER.encode(suffix).length;
  if (budget <= 0) {
    return truncateToUtf8Bytes(header, AGENT_MESSAGE_MAX_BYTES);
  }
  const trimmedFramed = framed.endsWith(UNTRUSTED_CI_LOG_END_MARKER)
    ? framed.slice(0, framed.length - UNTRUSTED_CI_LOG_END_MARKER.length)
    : framed;
  return `${prefix}${truncateToUtf8Bytes(trimmedFramed, budget)}${suffix}`;
}

export async function dispatchCiFailureToAgent(
  input: CiFailurePromptInput,
  options: {
    target?: "terminal" | "mavi";
    checkout?: string;
  },
  deps: ReviewCommentDispatchDeps,
): Promise<{ sent: boolean; text: string }> {
  const text = formatCiFailureForAgent(input);
  if (!text) return { sent: false, text: "" };
  if (options.target === "mavi") {
    deps.sendToMavi(text);
    return { sent: true, text };
  }
  const ok = await deps.sendToTerminal(text, options.checkout);
  return { sent: ok, text };
}
