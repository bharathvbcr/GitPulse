/**
 * Anchored multi-comment review queue for DiffViewer and PullRequestDetail.
 *
 * Persists comments in Waylode's host-owned WAL-mode SQLite database when
 * running in Tauri and synchronizes all windows (including detached
 * PopoutShell windows) via `review-comments-changed` events. Falls back to an
 * in-memory store in browser-only unit tests when Tauri IPC is absent.
 */

import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { writable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";
import { safeText } from "../terminal/agentPromptText";
import { AGENT_MESSAGE_MAX_BYTES } from "../workbench/sendToAgent";

export type ReviewCommentSide = "old" | "new" | "ctx";

export interface ReviewComment {
  readonly id: string;
  readonly repoPath?: string;
  readonly scopeKey: string;
  readonly filePath: string;
  readonly startLine: number;
  readonly endLine: number;
  readonly side: ReviewCommentSide;
  readonly snippet: string;
  readonly note: string;
  readonly resolved?: boolean;
  readonly createdAt: number;
  readonly updatedAt?: number;
}

export interface AddReviewCommentInput {
  repoPath?: string;
  scopeKey: string;
  filePath: string;
  startLine: number;
  endLine?: number;
  side?: ReviewCommentSide;
  snippet?: string;
  note: string;
}

export interface LocalReviewComment {
  id: string;
  repo_path: string;
  scope_key: string;
  file_path: string;
  start_line: number;
  end_line: number;
  side: string;
  snippet: string;
  note: string;
  resolved: boolean;
  created_at: number;
  updated_at: number;
}

export interface ReviewDispatchRequestPayload {
  repoPath?: string;
  target?: "terminal" | "mavi";
  text?: string;
  checkout?: string;
}

interface ReviewCommentsChangedPayload {
  repoPath?: string | null;
  scopeKey?: string | null;
  kind?: string;
  source?: string;
}

function normalizeSide(side: string | undefined): ReviewCommentSide {
  if (side === "old" || side === "ctx") return side;
  return "new";
}

function fromWire(wire: LocalReviewComment): ReviewComment {
  return {
    id: wire.id,
    repoPath: wire.repo_path,
    scopeKey: wire.scope_key,
    filePath: wire.file_path,
    startLine: wire.start_line,
    endLine: wire.end_line,
    side: normalizeSide(wire.side),
    snippet: wire.snippet,
    note: wire.note,
    resolved: wire.resolved,
    createdAt: wire.created_at,
    updatedAt: wire.updated_at,
  };
}

function inferRepoPathFromScope(scopeKey: string): string | null {
  if (scopeKey.startsWith("diff:")) {
    const rest = scopeKey.slice("diff:".length);
    const sep = rest.indexOf("\u0000");
    const candidate = (sep >= 0 ? rest.slice(0, sep) : rest).trim();
    return candidate.length > 0 ? candidate : null;
  }
  if (scopeKey.startsWith("pr:")) {
    const rest = scopeKey.slice("pr:".length);
    const match = /^(.*):\d+:/.exec(rest);
    if (match && match[1].trim().length > 0) {
      return match[1].trim();
    }
  }
  return null;
}

function nextId(): string {
  try {
    return crypto.randomUUID();
  } catch {
    return `rc-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
  }
}

export function compareReviewComments(a: ReviewComment, b: ReviewComment): number {
  if (a.filePath !== b.filePath) return a.filePath < b.filePath ? -1 : 1;
  if (a.startLine !== b.startLine) return a.startLine - b.startLine;
  if (a.endLine !== b.endLine) return a.endLine - b.endLine;
  if (a.createdAt !== b.createdAt) return a.createdAt - b.createdAt;
  if (a.id !== b.id) return a.id < b.id ? -1 : 1;
  return 0;
}

function createReviewCommentsStore() {
  const byScope = new Map<string, ReviewComment[]>();
  const scopeRepos = new Map<string, string>();
  const { subscribe, set } = writable<Record<string, ReviewComment[]>>({});
  let unlistenChanged: UnlistenFn | null = null;
  let listenerStarted = false;

  function publish() {
    const out: Record<string, ReviewComment[]> = {};
    for (const [k, list] of byScope.entries()) {
      out[k] = list;
    }
    set(out);
  }

  function resolveRepoPath(scopeKey: string, explicit?: string): string | null {
    const trimmed = explicit?.trim();
    if (trimmed) {
      scopeRepos.set(scopeKey, trimmed);
      return trimmed;
    }
    const known = scopeRepos.get(scopeKey);
    if (known) return known;
    const inferred = inferRepoPathFromScope(scopeKey);
    if (inferred) {
      scopeRepos.set(scopeKey, inferred);
      return inferred;
    }
    return null;
  }

  async function refreshScopeFromHost(repoPath: string, scopeKey: string): Promise<ReviewComment[]> {
    if (!isTauri() || !repoPath || !scopeKey) {
      return byScope.get(scopeKey) ?? [];
    }
    try {
      const rows = await invoke<LocalReviewComment[]>("cmd_review_comments_list", {
        repoPath,
        scopeKey,
        includeResolved: true,
      });
      const list = rows.map(fromWire).sort(compareReviewComments);
      if (list.length === 0) byScope.delete(scopeKey);
      else byScope.set(scopeKey, list);
      publish();
      return list;
    } catch {
      return byScope.get(scopeKey) ?? [];
    }
  }

  function ensureEventListener(): void {
    if (listenerStarted || !isTauri()) return;
    listenerStarted = true;
    void listen<ReviewCommentsChangedPayload>("review-comments-changed", (event) => {
      const payload = event.payload ?? {};
      if (payload.kind && payload.kind !== "comments" && payload.kind !== "all") return;
      const targetScope = payload.scopeKey ?? null;
      if (targetScope) {
        const repoPath = scopeRepos.get(targetScope) ?? payload.repoPath ?? null;
        if (repoPath) {
          void refreshScopeFromHost(repoPath, targetScope);
        }
        return;
      }
      for (const [scopeKey, repoPath] of scopeRepos.entries()) {
        void refreshScopeFromHost(repoPath, scopeKey);
      }
    })
      .then((unlisten) => {
        unlistenChanged = unlisten;
      })
      .catch(() => {
        listenerStarted = false;
      });
  }

  return {
    subscribe,
    forScope(scopeKey: string): ReviewComment[] {
      return byScope.get(scopeKey) ?? [];
    },
    async syncScope(repoPath: string, scopeKey: string): Promise<ReviewComment[]> {
      if (!repoPath || !scopeKey) return byScope.get(scopeKey) ?? [];
      scopeRepos.set(scopeKey, repoPath);
      ensureEventListener();
      return refreshScopeFromHost(repoPath, scopeKey);
    },
    add(input: AddReviewCommentInput): ReviewComment | null {
      const note = input.note.trim();
      if (!input.scopeKey || !input.filePath || !note) return null;
      const start = Math.max(1, Math.floor(input.startLine));
      const end = Math.max(start, Math.floor(input.endLine ?? start));
      const now = Date.now();
      const repoPath = resolveRepoPath(input.scopeKey, input.repoPath);
      const comment: ReviewComment = {
        id: nextId(),
        repoPath: repoPath ?? undefined,
        scopeKey: input.scopeKey,
        filePath: input.filePath,
        startLine: start,
        endLine: end,
        side: input.side ?? "new",
        snippet: (input.snippet ?? "").trim(),
        note,
        resolved: false,
        createdAt: now,
        updatedAt: now,
      };
      const existing = byScope.get(input.scopeKey) ?? [];
      byScope.set(input.scopeKey, [...existing, comment]);
      publish();

      if (isTauri() && repoPath) {
        ensureEventListener();
        void invoke<LocalReviewComment>("cmd_review_comments_add", {
          input: {
            id: comment.id,
            repo_path: repoPath,
            scope_key: comment.scopeKey,
            file_path: comment.filePath,
            start_line: comment.startLine,
            end_line: comment.endLine,
            side: comment.side,
            snippet: comment.snippet,
            note: comment.note,
          },
        }).catch(() => {
          /* optimistic local state retained if host write fails */
        });
      }
      return comment;
    },
    update(scopeKey: string, id: string, note: string, repoPath?: string): void {
      const trimmed = note.trim();
      if (!trimmed) {
        this.remove(scopeKey, id, repoPath);
        return;
      }
      const list = byScope.get(scopeKey);
      if (list) {
        const now = Date.now();
        byScope.set(
          scopeKey,
          list.map((c) => (c.id === id ? { ...c, note: trimmed, updatedAt: now } : c)),
        );
        publish();
      }
      const resolvedRepo = resolveRepoPath(scopeKey, repoPath);
      if (isTauri() && resolvedRepo) {
        ensureEventListener();
        void invoke("cmd_review_comments_update", {
          repoPath: resolvedRepo,
          scopeKey,
          id,
          note: trimmed,
        }).catch(() => {});
      }
    },
    setResolved(scopeKey: string, id: string, resolved: boolean, repoPath?: string): void {
      const list = byScope.get(scopeKey);
      if (list) {
        const now = Date.now();
        byScope.set(
          scopeKey,
          list.map((c) => (c.id === id ? { ...c, resolved, updatedAt: now } : c)),
        );
        publish();
      }
      const resolvedRepo = resolveRepoPath(scopeKey, repoPath);
      if (isTauri() && resolvedRepo) {
        ensureEventListener();
        void invoke("cmd_review_comments_set_resolved", {
          repoPath: resolvedRepo,
          scopeKey,
          id,
          resolved,
        }).catch(() => {});
      }
    },
    remove(scopeKey: string, id: string, repoPath?: string): void {
      const list = byScope.get(scopeKey);
      if (list) {
        const next = list.filter((c) => c.id !== id);
        if (next.length === 0) byScope.delete(scopeKey);
        else byScope.set(scopeKey, next);
        publish();
      }
      const resolvedRepo = resolveRepoPath(scopeKey, repoPath);
      if (isTauri() && resolvedRepo) {
        ensureEventListener();
        void invoke("cmd_review_comments_delete", {
          repoPath: resolvedRepo,
          scopeKey,
          id,
        }).catch(() => {});
      }
    },
    clearScope(scopeKey: string, repoPath?: string): void {
      const had = byScope.has(scopeKey);
      if (had) {
        byScope.delete(scopeKey);
        publish();
      }
      const resolvedRepo = resolveRepoPath(scopeKey, repoPath);
      if (isTauri() && resolvedRepo) {
        ensureEventListener();
        void invoke("cmd_review_comments_clear_scope", {
          repoPath: resolvedRepo,
          scopeKey,
        }).catch(() => {});
      }
    },
    disposeForTest(): void {
      unlistenChanged?.();
      unlistenChanged = null;
      listenerStarted = false;
      byScope.clear();
      scopeRepos.clear();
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

function omissionFooter(omitted: number, maxBytes: number): string {
  return `... (${omitted} more review comment${omitted === 1 ? "" : "s"} omitted to fit the ${maxBytes}-byte limit. Call the MCP tool \`waylode_review_comments_list\` to retrieve the full review queue.)`;
}

export interface FormatReviewCommentsOptions {
  label?: string;
  prNumber?: number;
  /** Include resolved comments (default false — unresolved only). */
  includeResolved?: boolean;
  /** Maximum UTF-8 byte budget (default AGENT_MESSAGE_MAX_BYTES; pass Infinity for clipboard copy). */
  maxBytes?: number;
}

/**
 * Formats anchored review comments into a deterministic, control-char-safe
 * agent prompt. Excludes resolved comments by default, sorts deterministically
 * by file and line range, and appends an explicit omission count footer
 * pointing to `waylode_review_comments_list` when capped to `maxBytes`.
 */
export function formatReviewCommentsForAgent(
  comments: readonly ReviewComment[],
  options: FormatReviewCommentsOptions = {},
): string {
  const includeResolved = options.includeResolved ?? false;
  const filtered = (includeResolved ? [...comments] : comments.filter((c) => !c.resolved)).sort(
    compareReviewComments,
  );
  if (filtered.length === 0) return "";

  const header = options.prNumber
    ? `Please address these ${filtered.length} review comment${filtered.length === 1 ? "" : "s"} on PR #${options.prNumber}:`
    : options.label
      ? `Please address these ${filtered.length} review comment${filtered.length === 1 ? "" : "s"} (${safeText(options.label)}):`
      : `Please address these ${filtered.length} review comment${filtered.length === 1 ? "" : "s"}:`;

  const blocks = filtered.map((comment, idx) => {
    const anchor = formatLineAnchor(comment);
    const lines = [`${idx + 1}. ${anchor}`];
    if (comment.snippet) {
      const snippetLines = comment.snippet.split(/\r?\n/).slice(0, 12).map((l) => safeText(l));
      lines.push("```diff", ...snippetLines, "```");
    }
    lines.push(`Note: ${safeText(comment.note)}`);
    return lines.join("\n");
  });

  const maxBytes = options.maxBytes ?? AGENT_MESSAGE_MAX_BYTES;
  if (!Number.isFinite(maxBytes)) {
    return [header, ...blocks].join("\n\n");
  }

  const encoder = new TextEncoder();
  const full = [header, ...blocks].join("\n\n");
  if (encoder.encode(full).length <= maxBytes) {
    return full;
  }

  const parts: string[] = [header];
  let includedCount = 0;
  for (let i = 0; i < blocks.length; i += 1) {
    const remainingAfterThis = blocks.length - (i + 1);
    const nextParts = [...parts, blocks[i]];
    const candidate =
      remainingAfterThis > 0
        ? `${nextParts.join("\n\n")}\n\n${omissionFooter(remainingAfterThis, maxBytes)}`
        : nextParts.join("\n\n");
    if (encoder.encode(candidate).length <= maxBytes) {
      parts.push(blocks[i]);
      includedCount += 1;
    } else {
      break;
    }
  }

  const omitted = blocks.length - includedCount;
  if (omitted > 0) {
    const footer = omissionFooter(omitted, maxBytes);
    const withFooter = `${parts.join("\n\n")}\n\n${footer}`;
    if (encoder.encode(withFooter).length <= maxBytes) {
      return withFooter;
    }
    // If even header + footer exceeds a tiny custom budget, return footer or header bounded.
    if (encoder.encode(footer).length <= maxBytes) {
      return footer;
    }
  }
  return parts.join("\n\n");
}

export interface ReviewCommentDispatchDeps {
  sendToTerminal: (text: string, checkout?: string) => Promise<boolean>;
  sendToMavi: (text: string) => void | Promise<boolean>;
}

/**
 * Relays a review dispatch from a detached popout window (`PopoutShell`) to
 * the main window via the Tauri host command.
 */
export async function relayReviewDispatchToMain(
  repoPath: string,
  target: "terminal" | "mavi",
  text: string,
  checkout?: string,
): Promise<boolean> {
  if (!isTauri() || !repoPath || !text.trim()) return false;
  return invoke<boolean>("cmd_review_dispatch_to_main", {
    repoPath,
    target,
    text,
    checkout: checkout ?? repoPath,
  });
}

export async function dispatchReviewCommentsToAgent(
  comments: readonly ReviewComment[],
  options: {
    target?: "terminal" | "mavi";
    checkout?: string;
    label?: string;
    prNumber?: number;
    includeResolved?: boolean;
  },
  deps: ReviewCommentDispatchDeps,
): Promise<{ sent: boolean; text: string }> {
  const text = formatReviewCommentsForAgent(comments, {
    label: options.label,
    prNumber: options.prNumber,
    includeResolved: options.includeResolved,
  });
  if (!text) return { sent: false, text: "" };
  if (options.target === "mavi") {
    const result = await deps.sendToMavi(text);
    return { sent: result !== false, text };
  }
  const ok = await deps.sendToTerminal(text, options.checkout);
  return { sent: ok, text };
}
