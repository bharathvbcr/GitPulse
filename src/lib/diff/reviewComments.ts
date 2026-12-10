/**
 * Anchored multi-comment review queue for DiffViewer and PullRequestDetail.
 *
 * Allows reviewers to capture line/range comments across multiple files in a
 * diff or PR, persists repo-scoped sessions to disk through Tauri commands so
 * notes survive restarts, and dispatches either an inline prompt (<= 8,192 B)
 * or a single-turn file-backed Markdown bundle (> 8,192 B) through Waylode's
 * agent bridge (`sendToAgentFromPage` or `composeMaviThread`).
 */

import { writable } from "svelte/store";
import { invoke } from "../ipc/invoke";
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

export interface ReviewSessionPersistence {
  load(repoPath: string): Promise<Record<string, ReviewComment[]>>;
  save(repoPath: string, scopeKey: string, comments: ReviewComment[]): Promise<void>;
  clear(repoPath: string, scopeKey?: string): Promise<void>;
  writeBundle(repoPath: string, content: string, label?: string): Promise<string>;
}

const SAVE_DEBOUNCE_MS = 250;

function hasTauriRuntime(): boolean {
  return (
    typeof window !== "undefined" &&
    typeof (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ !== "undefined"
  );
}

const tauriPersistence: ReviewSessionPersistence = {
  async load(repoPath: string): Promise<Record<string, ReviewComment[]>> {
    if (!hasTauriRuntime() || !repoPath) return {};
    return invoke<Record<string, ReviewComment[]>>("cmd_review_session_load", { repoPath });
  },
  async save(repoPath: string, scopeKey: string, comments: ReviewComment[]): Promise<void> {
    if (!hasTauriRuntime() || !repoPath || !scopeKey) return;
    await invoke<void>("cmd_review_session_save", { repoPath, scopeKey, comments });
  },
  async clear(repoPath: string, scopeKey?: string): Promise<void> {
    if (!hasTauriRuntime() || !repoPath) return;
    await invoke<void>("cmd_review_session_clear", { repoPath, scopeKey: scopeKey ?? null });
  },
  async writeBundle(repoPath: string, content: string, label?: string): Promise<string> {
    return invoke<string>("cmd_review_session_write_bundle", {
      repoPath,
      content,
      label: label ?? null,
    });
  },
};

/**
 * Best-effort extraction of `repoPath` from well-known scope key shapes:
 * - `diff:<repoPath>\u0000<commitId>\u0000<compareBase>`
 * - `pr:<repoPath>:<number>:<headOid>`
 */
export function extractRepoPathFromScope(scopeKey: string): string | null {
  if (scopeKey.startsWith("diff:")) {
    const rest = scopeKey.slice("diff:".length);
    const sep = rest.indexOf("\u0000");
    const repo = (sep === -1 ? rest : rest.slice(0, sep)).trim();
    return repo || null;
  }
  if (scopeKey.startsWith("pr:")) {
    const rest = scopeKey.slice("pr:".length);
    const lastColon = rest.lastIndexOf(":");
    if (lastColon <= 0) return null;
    const prevColon = rest.lastIndexOf(":", lastColon - 1);
    if (prevColon <= 0) return null;
    const repo = rest.slice(0, prevColon).trim();
    return repo || null;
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

export function createReviewCommentsStore(
  persistence: ReviewSessionPersistence = tauriPersistence,
  debounceMs = SAVE_DEBOUNCE_MS,
) {
  const byScope = new Map<string, ReviewComment[]>();
  const scopeToRepo = new Map<string, string>();
  const hydratedRepos = new Set<string>();
  const inflightHydrations = new Map<string, Promise<void>>();
  const saveTimers = new Map<string, ReturnType<typeof setTimeout>>();
  const { subscribe, set } = writable<Record<string, ReviewComment[]>>({});

  function publish() {
    const out: Record<string, ReviewComment[]> = {};
    for (const [k, list] of byScope.entries()) {
      out[k] = list;
    }
    set(out);
  }

  function resolveRepoPath(scopeKey: string): string | null {
    return scopeToRepo.get(scopeKey) ?? extractRepoPathFromScope(scopeKey);
  }

  function cancelPendingSave(scopeKey: string) {
    const timer = saveTimers.get(scopeKey);
    if (timer !== undefined) {
      clearTimeout(timer);
      saveTimers.delete(scopeKey);
    }
  }

  function scheduleSave(scopeKey: string) {
    const repoPath = resolveRepoPath(scopeKey);
    if (!repoPath) return;
    cancelPendingSave(scopeKey);
    const snapshot = [...(byScope.get(scopeKey) ?? [])];
    const timer = setTimeout(() => {
      saveTimers.delete(scopeKey);
      void persistence.save(repoPath, scopeKey, snapshot).catch(() => {
        // Persistence errors must not disrupt in-memory review editing.
      });
    }, debounceMs);
    saveTimers.set(scopeKey, timer);
  }

  return {
    subscribe,
    bindScopeRepo(scopeKey: string, repoPath: string): void {
      if (scopeKey && repoPath) {
        scopeToRepo.set(scopeKey, repoPath);
      }
    },
    async hydrateRepo(repoPath: string, options: { force?: boolean } = {}): Promise<void> {
      const normalized = repoPath.trim();
      if (!normalized) return;
      if (!options.force && hydratedRepos.has(normalized)) return;
      const existing = inflightHydrations.get(normalized);
      if (existing) return existing;

      const task = (async () => {
        try {
          const loaded = await persistence.load(normalized);
          let changed = false;
          for (const [scopeKey, comments] of Object.entries(loaded ?? {})) {
            if (!Array.isArray(comments) || comments.length === 0) continue;
            scopeToRepo.set(scopeKey, normalized);
            const current = byScope.get(scopeKey) ?? [];
            const seen = new Set(current.map((c) => c.id));
            const merged = [...current];
            for (const item of comments) {
              if (!item || typeof item.id !== "string" || seen.has(item.id)) continue;
              seen.add(item.id);
              merged.push(item);
              changed = true;
            }
            if (merged.length > 0) {
              merged.sort((a, b) => a.createdAt - b.createdAt);
              byScope.set(scopeKey, merged);
            }
          }
          hydratedRepos.add(normalized);
          if (changed) publish();
        } catch {
          // Allow future retries if hydration failed transiently.
        } finally {
          inflightHydrations.delete(normalized);
        }
      })();
      inflightHydrations.set(normalized, task);
      return task;
    },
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
      scheduleSave(input.scopeKey);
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
      scheduleSave(scopeKey);
    },
    remove(scopeKey: string, id: string): void {
      const list = byScope.get(scopeKey);
      if (!list) return;
      const next = list.filter((c) => c.id !== id);
      if (next.length === 0) byScope.delete(scopeKey);
      else byScope.set(scopeKey, next);
      publish();
      scheduleSave(scopeKey);
    },
    clearScope(scopeKey: string): void {
      cancelPendingSave(scopeKey);
      const repoPath = resolveRepoPath(scopeKey);
      const hadEntries = byScope.delete(scopeKey);
      if (hadEntries) {
        publish();
      }
      if (repoPath && hadEntries) {
        void persistence.clear(repoPath, scopeKey).catch(() => {
          // Best-effort disk clear.
        });
      }
    },
    async flushPendingForTest(): Promise<void> {
      const pending = [...saveTimers.entries()];
      for (const [scopeKey, timer] of pending) {
        clearTimeout(timer);
        saveTimers.delete(scopeKey);
        const repoPath = resolveRepoPath(scopeKey);
        if (repoPath) {
          await persistence.save(repoPath, scopeKey, [...(byScope.get(scopeKey) ?? [])]);
        }
      }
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

function buildReviewHeader(
  count: number,
  options: { label?: string; prNumber?: number } = {},
): string {
  if (options.prNumber) {
    return `Please address these ${count} review comment${count === 1 ? "" : "s"} on PR #${options.prNumber}:`;
  }
  if (options.label) {
    return `Please address these ${count} review comment${count === 1 ? "" : "s"} (${safeText(options.label)}):`;
  }
  return `Please address these ${count} review comment${count === 1 ? "" : "s"}:`;
}

function formatCommentBlock(comment: ReviewComment, index: number): string {
  const anchor = formatLineAnchor(comment);
  const lines = [`${index + 1}. ${anchor}`];
  if (comment.snippet) {
    const snippetLines = comment.snippet.split(/\r?\n/).slice(0, 12).map((l) => safeText(l));
    lines.push("```diff", ...snippetLines, "```");
  }
  lines.push(`Note: ${safeText(comment.note)}`);
  return lines.join("\n");
}

/**
 * Formats ALL anchored review comments into a complete, untruncated Markdown
 * document suitable for either inline delivery (when <= `AGENT_MESSAGE_MAX_BYTES`)
 * or file-backed handoff (when larger).
 */
export function formatReviewCommentsMarkdown(
  comments: readonly ReviewComment[],
  options: { label?: string; prNumber?: number } = {},
): string {
  if (comments.length === 0) return "";
  const header = buildReviewHeader(comments.length, options);
  const blocks = comments.map((comment, idx) => formatCommentBlock(comment, idx));
  return [header, ...blocks].join("\n\n");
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
  const header = buildReviewHeader(comments.length, options);
  const blocks = comments.map((comment, idx) => formatCommentBlock(comment, idx));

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

export interface ReviewBundleEstimate {
  byteLength: number;
  requiresFileBundle: boolean;
  formattedSize: string;
}

export function formatBundleSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  return `${(bytes / 1024).toFixed(1)} KB`;
}

/** Estimates UTF-8 payload size and whether single-turn file handoff will be used. */
export function estimateReviewBundle(
  comments: readonly ReviewComment[],
  options: { label?: string; prNumber?: number } = {},
): ReviewBundleEstimate {
  const full = formatReviewCommentsMarkdown(comments, options);
  const byteLength = new TextEncoder().encode(full).length;
  return {
    byteLength,
    requiresFileBundle: byteLength > AGENT_MESSAGE_MAX_BYTES,
    formattedSize: formatBundleSize(byteLength),
  };
}

/**
 * Builds a compact pointer prompt (guaranteed <= `AGENT_MESSAGE_MAX_BYTES`)
 * instructing the agent to read the full review bundle from `bundlePath`.
 */
export function buildReviewBundlePointerPrompt(
  comments: readonly ReviewComment[],
  bundlePath: string,
  options: { label?: string; prNumber?: number } = {},
): string {
  const safeBundlePath = safeText(bundlePath);
  const context = options.prNumber
    ? ` on PR #${options.prNumber}`
    : options.label
      ? ` (${safeText(options.label)})`
      : "";
  const fileCounts = new Map<string, number>();
  for (const comment of comments) {
    fileCounts.set(comment.filePath, (fileCounts.get(comment.filePath) ?? 0) + 1);
  }
  const uniqueFiles = [...fileCounts.entries()];
  const maxListedFiles = 15;
  const fileLines = uniqueFiles
    .slice(0, maxListedFiles)
    .map(([file, count]) => `- ${safeText(file)} (${count})`);
  if (uniqueFiles.length > maxListedFiles) {
    fileLines.push(`- ...and ${uniqueFiles.length - maxListedFiles} more file(s)`);
  }

  const baseHeader = [
    `Please address all ${comments.length} review comment${comments.length === 1 ? "" : "s"}${context}.`,
    `The complete review bundle (${uniqueFiles.length} file${uniqueFiles.length === 1 ? "" : "s"}) is saved at:`,
    safeBundlePath,
    "Read that file in full and address every anchored note in one pass.",
  ].join("\n");

  const withFiles =
    fileLines.length > 0 ? `${baseHeader}\n\nFiles covered:\n${fileLines.join("\n")}` : baseHeader;

  const encoder = new TextEncoder();
  if (encoder.encode(withFiles).length <= AGENT_MESSAGE_MAX_BYTES) {
    return withFiles;
  }
  return baseHeader;
}

export type ReviewDispatchMode = "inline" | "file-bundle";

export interface ReviewDispatchResult {
  sent: boolean;
  text: string;
  mode: ReviewDispatchMode;
  includedCount: number;
  bundlePath: string | null;
  error?: string;
}

export interface ReviewCommentDispatchDeps {
  sendToTerminal: (text: string, checkout?: string) => Promise<boolean>;
  sendToMavi: (text: string) => void;
  writeBundle?: (repoPath: string, content: string, label?: string) => Promise<string>;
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
): Promise<ReviewDispatchResult> {
  if (comments.length === 0) {
    return {
      sent: false,
      text: "",
      mode: "inline",
      includedCount: 0,
      bundlePath: null,
    };
  }

  const fullMarkdown = formatReviewCommentsMarkdown(comments, {
    label: options.label,
    prNumber: options.prNumber,
  });
  const byteLength = new TextEncoder().encode(fullMarkdown).length;

  let mode: ReviewDispatchMode = "inline";
  let promptText = fullMarkdown;
  let bundlePath: string | null = null;

  if (byteLength > AGENT_MESSAGE_MAX_BYTES) {
    mode = "file-bundle";
    const writeBundle = deps.writeBundle ?? tauriPersistence.writeBundle;
    const repoPath =
      options.checkout ?? extractRepoPathFromScope(comments[0]?.scopeKey ?? "") ?? "";
    const bundleLabel = options.prNumber ? `pr-${options.prNumber}` : options.label;
    try {
      bundlePath = await writeBundle(repoPath, fullMarkdown, bundleLabel);
    } catch (cause) {
      const reason = cause instanceof Error ? cause.message : String(cause);
      return {
        sent: false,
        text: "",
        mode: "file-bundle",
        includedCount: 0,
        bundlePath: null,
        error: `Couldn't write review bundle file: ${reason}`,
      };
    }
    promptText = buildReviewBundlePointerPrompt(comments, bundlePath, {
      label: options.label,
      prNumber: options.prNumber,
    });
  }

  if (options.target === "mavi") {
    deps.sendToMavi(promptText);
    return {
      sent: true,
      text: promptText,
      mode,
      includedCount: comments.length,
      bundlePath,
    };
  }

  const ok = await deps.sendToTerminal(promptText, options.checkout);
  return {
    sent: ok,
    text: promptText,
    mode,
    includedCount: ok ? comments.length : 0,
    bundlePath,
  };
}
