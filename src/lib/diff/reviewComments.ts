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
  sendToMavi: (text: string) => void | Promise<void>;
}

export interface MaviThreadTargetCandidate {
  readonly key: string;
  readonly target: { readonly kind: "local"; readonly root: string } | { readonly kind: "ssh"; readonly host: string; readonly dir: string };
}

function normalizeRepoRoot(path: string | null | undefined): string {
  return (path ?? "").replace(/\/+$/, "");
}

/**
 * Resolves the Mavi thread key that should receive review comments directly
 * via `maviStore.send`:
 * 1. Explicit `activeThreadKey` when provided (e.g. embedded DiffViewer).
 * 2. Otherwise, the open thread (`openKey`) if its local `root` matches `repoPath`.
 * 3. Otherwise, the first local thread record whose `root` matches `repoPath`.
 */
export function resolveMaviThreadKeyForRepo(
  repoPath: string | null | undefined,
  activeThreadKey: string | null | undefined,
  records: readonly MaviThreadTargetCandidate[],
  openKey?: string | null,
): string | null {
  if (activeThreadKey && activeThreadKey.trim()) return activeThreadKey;
  const normalized = normalizeRepoRoot(repoPath);
  if (!normalized) return null;
  if (openKey) {
    const open = records.find((r) => r.key === openKey);
    if (open && open.target.kind === "local" && normalizeRepoRoot(open.target.root) === normalized) {
      return open.key;
    }
  }
  const match = records.find(
    (r) => r.target.kind === "local" && normalizeRepoRoot(r.target.root) === normalized,
  );
  return match?.key ?? null;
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
    await deps.sendToMavi(text);
    return { sent: true, text };
  }
  const ok = await deps.sendToTerminal(text, options.checkout);
  return { sent: ok, text };
}
