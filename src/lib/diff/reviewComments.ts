/**
 * Anchored multi-comment review queue for DiffViewer and PullRequestDetail.
 *
 * Allows reviewers to capture line/range comments across multiple files in a
 * diff or PR, displays anchored counts/pills, and formats them into a bounded
 * prompt dispatched through Waylode's agent bridge (`sendToAgentFromPage` or
 * `composeMaviThread`).
 */

import { writable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import type { PrReviewDraft } from "../github/types";
import { safeText } from "../terminal/agentPromptText";
import { AGENT_MESSAGE_MAX_BYTES } from "../workbench/sendToAgent";

export type ReviewCommentSide = "old" | "new" | "ctx";

export interface ReviewCommentPersistenceScope {
  repoPath: string;
  prNumber: number;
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

function normalizeSide(side: string): ReviewCommentSide {
  if (side === "old" || side === "ctx") return side;
  return "new";
}

function createReviewCommentsStore() {
  const byScope = new Map<string, ReviewComment[]>();
  const persistenceByScope = new Map<string, ReviewCommentPersistenceScope>();
  const { subscribe, set } = writable<Record<string, ReviewComment[]>>({});

  function publish() {
    const out: Record<string, ReviewComment[]> = {};
    for (const [k, list] of byScope.entries()) {
      out[k] = list;
    }
    set(out);
  }

  function persistUpsert(comment: ReviewComment) {
    const ctx = persistenceByScope.get(comment.scopeKey);
    if (!ctx) return;
    void invoke("cmd_pr_review_draft_upsert", {
      repoPath: ctx.repoPath,
      draft: {
        id: comment.id,
        repo_path: ctx.repoPath,
        pr_number: ctx.prNumber,
        file_path: comment.filePath,
        start_line: comment.startLine,
        end_line: comment.endLine,
        side: comment.side,
        snippet: comment.snippet,
        body: comment.note,
        created_at: comment.createdAt,
        updated_at: Date.now(),
      } satisfies PrReviewDraft,
    }).catch(() => {
      // Non-Tauri test environments or unavailable profile DB: keep reactive state intact.
    });
  }

  function persistDelete(scopeKey: string, id: string) {
    const ctx = persistenceByScope.get(scopeKey);
    if (!ctx) return;
    void invoke("cmd_pr_review_draft_delete", {
      repoPath: ctx.repoPath,
      draftId: id,
    }).catch(() => {});
  }

  function persistClear(scopeKey: string) {
    const ctx = persistenceByScope.get(scopeKey);
    if (!ctx) return;
    void invoke("cmd_pr_review_draft_clear", {
      repoPath: ctx.repoPath,
      prNumber: ctx.prNumber,
    }).catch(() => {});
  }

  return {
    subscribe,
    forScope(scopeKey: string): ReviewComment[] {
      return byScope.get(scopeKey) ?? [];
    },
    bindPersistence(scopeKey: string, context: ReviewCommentPersistenceScope): void {
      if (!scopeKey || !context.repoPath || context.prNumber <= 0) return;
      persistenceByScope.set(scopeKey, context);
    },
    hydrateScope(scopeKey: string, drafts: readonly PrReviewDraft[]): void {
      if (!scopeKey) return;
      const mapped: ReviewComment[] = drafts.map((d) => ({
        id: d.id,
        scopeKey,
        filePath: d.file_path,
        startLine: Math.max(1, d.start_line),
        endLine: Math.max(d.start_line, d.end_line),
        side: normalizeSide(d.side),
        snippet: d.snippet,
        note: d.body,
        createdAt: d.created_at,
      }));
      if (mapped.length === 0) {
        if (byScope.has(scopeKey)) {
          byScope.delete(scopeKey);
          publish();
        }
        return;
      }
      byScope.set(scopeKey, mapped);
      publish();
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
      persistUpsert(comment);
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
      let updated: ReviewComment | null = null;
      byScope.set(
        scopeKey,
        list.map((c) => {
          if (c.id !== id) return c;
          updated = { ...c, note: trimmed };
          return updated;
        }),
      );
      publish();
      if (updated) persistUpsert(updated);
    },
    remove(scopeKey: string, id: string): void {
      const list = byScope.get(scopeKey);
      if (!list) return;
      const next = list.filter((c) => c.id !== id);
      if (next.length === 0) byScope.delete(scopeKey);
      else byScope.set(scopeKey, next);
      publish();
      persistDelete(scopeKey, id);
    },
    clearScope(scopeKey: string): void {
      const had = byScope.has(scopeKey);
      byScope.delete(scopeKey);
      if (had) publish();
      persistClear(scopeKey);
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
