/**
 * Anchored multi-comment review queue for DiffViewer and PullRequestDetail.
 *
 * Persists anchored line/range comments in the host workbench SQLite profile
 * store via Tauri IPC (`cmd_review_comments_*`), synchronizes open windows via
 * the `review-comments-changed` event, falls back to memory-only storage in
 * headless web tests, and formats unresolved comments into a bounded prompt
 * capped to `AGENT_MESSAGE_MAX_BYTES` with explicit omission notices and
 * optional host-side review bundle artifacts.
 */

import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { writable } from "svelte/store";
import { invoke } from "../ipc/invoke";
import { isTauri } from "../platform";
import { safeText } from "../terminal/agentPromptText";
import { AGENT_MESSAGE_MAX_BYTES } from "../workbench/sendToAgent";

export type ReviewCommentSide = "old" | "new" | "ctx";

export const REVIEW_COMMENTS_CHANGED_EVENT = "review-comments-changed";

export interface ReviewComment {
  readonly id: string;
  readonly scopeKey: string;
  readonly repoPath?: string;
  readonly runId?: string | null;
  readonly filePath: string;
  readonly startLine: number;
  readonly endLine: number;
  readonly side: ReviewCommentSide;
  readonly snippet: string;
  readonly note: string;
  readonly resolved: boolean;
  readonly createdAt: number;
  readonly updatedAt: number;
}

export interface AddReviewCommentInput {
  scopeKey: string;
  repoPath?: string;
  runId?: string | null;
  filePath: string;
  startLine: number;
  endLine?: number;
  side?: ReviewCommentSide;
  snippet?: string;
  note: string;
}

export interface ReviewBundleArtifact {
  readonly path: string;
  readonly bytes: number;
  readonly runId?: string | null;
}

export interface AddReviewCommentIpcPayload {
  id: string;
  scopeKey: string;
  repoPath: string;
  runId: string | null;
  filePath: string;
  startLine: number;
  endLine: number;
  side: ReviewCommentSide;
  snippet: string;
  note: string;
}

export interface ReviewCommentsIpc {
  list: (scopeKey: string) => Promise<ReviewComment[]>;
  add: (input: AddReviewCommentIpcPayload) => Promise<ReviewComment>;
  update: (scopeKey: string, id: string, note: string) => Promise<ReviewComment>;
  toggleResolved: (scopeKey: string, id: string, resolved?: boolean) => Promise<ReviewComment>;
  remove: (scopeKey: string, id: string) => Promise<boolean>;
  clearScope: (scopeKey: string) => Promise<number>;
}

export interface ReviewCommentsStoreOptions {
  /** Override whether IPC is enabled (defaults to `isTauri()`). */
  ipcEnabled?: () => boolean;
  /** Override IPC transport (used by unit tests). */
  ipc?: ReviewCommentsIpc;
  /** Override event subscription for cross-window sync (used by unit tests). */
  subscribeChanged?: (handler: (scopeKey: string) => void) => Promise<UnlistenFn>;
  /** Called whenever a background IPC mutation fails and rolls back. */
  onError?: (error: unknown) => void;
}

const defaultIpc: ReviewCommentsIpc = {
  list: (scopeKey) => invoke<ReviewComment[]>("cmd_review_comments_list", { scopeKey }),
  add: (input) => invoke<ReviewComment>("cmd_review_comments_add", { input }),
  update: (scopeKey, id, note) =>
    invoke<ReviewComment>("cmd_review_comments_update", { scopeKey, id, note }),
  toggleResolved: (scopeKey, id, resolved) =>
    invoke<ReviewComment>("cmd_review_comments_toggle_resolved", {
      scopeKey,
      id,
      resolved: resolved ?? null,
    }),
  remove: (scopeKey, id) => invoke<boolean>("cmd_review_comments_remove", { scopeKey, id }),
  clearScope: (scopeKey) => invoke<number>("cmd_review_comments_clear_scope", { scopeKey }),
};

export interface ReviewCommentsChangedEvent {
  readonly scopeKey?: string;
}

function defaultSubscribeChanged(handler: (scopeKey: string) => void): Promise<UnlistenFn> {
  return listen<ReviewCommentsChangedEvent>(REVIEW_COMMENTS_CHANGED_EVENT, (event) => {
    const scopeKey = event.payload?.scopeKey;
    if (typeof scopeKey === "string" && scopeKey.length > 0) {
      handler(scopeKey);
    }
  });
}

/**
 * Writes a full markdown review bundle to the host profile directory so an
 * oversized agent prompt can cite its path instead of dropping feedback.
 */
export function writeReviewBundleArtifact(input: {
  scopeKey: string;
  repoPath: string;
  runId?: string | null;
  label?: string;
  content: string;
}): Promise<ReviewBundleArtifact> {
  return invoke<ReviewBundleArtifact>("cmd_review_comments_write_bundle", {
    scopeKey: input.scopeKey,
    repoPath: input.repoPath,
    runId: input.runId ?? null,
    label: input.label ?? null,
    content: input.content,
  });
}

function nextId(): string {
  try {
    return crypto.randomUUID();
  } catch {
    return `rc-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`;
  }
}

function normalizeComment(raw: ReviewComment): ReviewComment {
  return {
    id: raw.id,
    scopeKey: raw.scopeKey,
    repoPath: raw.repoPath ?? "",
    runId: raw.runId ?? null,
    filePath: raw.filePath,
    startLine: raw.startLine,
    endLine: raw.endLine,
    side: raw.side,
    snippet: raw.snippet ?? "",
    note: raw.note,
    resolved: Boolean(raw.resolved),
    createdAt: raw.createdAt,
    updatedAt: raw.updatedAt ?? raw.createdAt,
  };
}

export function createReviewCommentsStore(options: ReviewCommentsStoreOptions = {}) {
  const byScope = new Map<string, ReviewComment[]>();
  const watchedScopes = new Set<string>();
  const pendingOps = new Set<Promise<unknown>>();
  const { subscribe, set } = writable<Record<string, ReviewComment[]>>({});

  const ipc = options.ipc ?? defaultIpc;
  const isIpcEnabled = options.ipcEnabled ?? (() => (options.ipc ? true : isTauri()));
  const subscribeChanged = options.subscribeChanged ?? defaultSubscribeChanged;
  let listenerStarted = false;
  let unlisten: UnlistenFn | null = null;

  function publish() {
    const out: Record<string, ReviewComment[]> = {};
    for (const [k, list] of byScope.entries()) {
      out[k] = list;
    }
    set(out);
  }

  function track<T>(promise: Promise<T>): Promise<T> {
    pendingOps.add(promise);
    return promise.finally(() => {
      pendingOps.delete(promise);
    });
  }

  function ensureEventListener(): void {
    if (listenerStarted || !isIpcEnabled()) return;
    listenerStarted = true;
    void subscribeChanged((changedScope) => {
      if (watchedScopes.has(changedScope) || byScope.has(changedScope)) {
        void hydrate(changedScope);
      }
    })
      .then((fn) => {
        unlisten = fn;
      })
      .catch(() => {
        listenerStarted = false;
      });
  }

  async function hydrate(scopeKey: string): Promise<ReviewComment[]> {
    const trimmed = scopeKey.trim();
    if (!trimmed) return [];
    watchedScopes.add(trimmed);
    if (!isIpcEnabled()) {
      return byScope.get(trimmed) ?? [];
    }
    ensureEventListener();
    const op = track(
      ipc
        .list(trimmed)
        .then((rows) => {
          const normalized = rows.map(normalizeComment);
          if (normalized.length === 0) byScope.delete(trimmed);
          else byScope.set(trimmed, normalized);
          publish();
          return normalized;
        })
        .catch((err) => {
          options.onError?.(err);
          return byScope.get(trimmed) ?? [];
        }),
    );
    return op;
  }

  function removeScopeItem(scopeKey: string, id: string): void {
    const list = byScope.get(scopeKey);
    if (!list) return;
    const next = list.filter((c) => c.id !== id);
    if (next.length === 0) byScope.delete(scopeKey);
    else byScope.set(scopeKey, next);
    publish();
  }

  function replaceScopeItem(scopeKey: string, id: string, replacement: ReviewComment): void {
    const list = byScope.get(scopeKey);
    if (!list) return;
    byScope.set(
      scopeKey,
      list.map((c) => (c.id === id ? replacement : c)),
    );
    publish();
  }

  return {
    subscribe,
    hydrate,
    forScope(scopeKey: string): ReviewComment[] {
      return byScope.get(scopeKey) ?? [];
    },
    add(input: AddReviewCommentInput): ReviewComment | null {
      const note = input.note.trim();
      const scopeKey = input.scopeKey.trim();
      const filePath = input.filePath.trim();
      if (!scopeKey || !filePath || !note) return null;
      watchedScopes.add(scopeKey);
      const start = Math.max(1, Math.floor(input.startLine));
      const end = Math.max(start, Math.floor(input.endLine ?? start));
      const now = Date.now();
      const comment: ReviewComment = {
        id: nextId(),
        scopeKey,
        repoPath: input.repoPath ?? "",
        runId: input.runId ?? null,
        filePath,
        startLine: start,
        endLine: end,
        side: input.side ?? "new",
        snippet: (input.snippet ?? "").trim(),
        note,
        resolved: false,
        createdAt: now,
        updatedAt: now,
      };
      const existing = byScope.get(scopeKey) ?? [];
      byScope.set(scopeKey, [...existing, comment]);
      publish();

      if (isIpcEnabled()) {
        ensureEventListener();
        void track(
          ipc
            .add({
              id: comment.id,
              scopeKey: comment.scopeKey,
              repoPath: comment.repoPath ?? "",
              runId: comment.runId ?? null,
              filePath: comment.filePath,
              startLine: comment.startLine,
              endLine: comment.endLine,
              side: comment.side,
              snippet: comment.snippet,
              note: comment.note,
            })
            .then((saved) => {
              replaceScopeItem(scopeKey, comment.id, normalizeComment(saved));
            })
            .catch((err) => {
              removeScopeItem(scopeKey, comment.id);
              options.onError?.(err);
            }),
        );
      }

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
      const previous = list.find((c) => c.id === id);
      if (!previous) return;
      const optimistic: ReviewComment = {
        ...previous,
        note: trimmed,
        updatedAt: Date.now(),
      };
      replaceScopeItem(scopeKey, id, optimistic);

      if (isIpcEnabled()) {
        ensureEventListener();
        void track(
          ipc
            .update(scopeKey, id, trimmed)
            .then((saved) => {
              replaceScopeItem(scopeKey, id, normalizeComment(saved));
            })
            .catch((err) => {
              replaceScopeItem(scopeKey, id, previous);
              options.onError?.(err);
            }),
        );
      }
    },
    toggleResolved(scopeKey: string, id: string, resolved?: boolean): void {
      const list = byScope.get(scopeKey);
      if (!list) return;
      const previous = list.find((c) => c.id === id);
      if (!previous) return;
      const nextResolved = resolved ?? !previous.resolved;
      const optimistic: ReviewComment = {
        ...previous,
        resolved: nextResolved,
        updatedAt: Date.now(),
      };
      replaceScopeItem(scopeKey, id, optimistic);

      if (isIpcEnabled()) {
        ensureEventListener();
        void track(
          ipc
            .toggleResolved(scopeKey, id, nextResolved)
            .then((saved) => {
              replaceScopeItem(scopeKey, id, normalizeComment(saved));
            })
            .catch((err) => {
              replaceScopeItem(scopeKey, id, previous);
              options.onError?.(err);
            }),
        );
      }
    },
    remove(scopeKey: string, id: string): void {
      const list = byScope.get(scopeKey);
      if (!list) return;
      const idx = list.findIndex((c) => c.id === id);
      if (idx === -1) return;
      const previous = list[idx];
      removeScopeItem(scopeKey, id);

      if (isIpcEnabled()) {
        ensureEventListener();
        void track(
          ipc.remove(scopeKey, id).catch((err) => {
            const current = byScope.get(scopeKey) ?? [];
            if (!current.some((c) => c.id === previous.id)) {
              const restored = [...current];
              restored.splice(Math.min(idx, restored.length), 0, previous);
              byScope.set(scopeKey, restored);
              publish();
            }
            options.onError?.(err);
          }),
        );
      }
    },
    clearScope(scopeKey: string): void {
      const previous = byScope.get(scopeKey);
      if (previous && previous.length > 0) {
        byScope.delete(scopeKey);
        publish();
      }
      if (isIpcEnabled()) {
        ensureEventListener();
        void track(
          ipc.clearScope(scopeKey).catch((err) => {
            if (previous && previous.length > 0) {
              const current = byScope.get(scopeKey) ?? [];
              const mergedIds = new Set(current.map((c) => c.id));
              byScope.set(scopeKey, [
                ...previous.filter((c) => !mergedIds.has(c.id)),
                ...current,
              ]);
              publish();
            }
            options.onError?.(err);
          }),
        );
      }
    },
    /** Waits for all in-flight IPC mutations/hydrations to settle. */
    async whenIdle(): Promise<void> {
      while (pendingOps.size > 0) {
        await Promise.allSettled([...pendingOps]);
      }
    },
    dispose(): void {
      unlisten?.();
      unlisten = null;
      listenerStarted = false;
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

function formatCommentBlock(comment: ReviewComment, index: number): string {
  const anchor = formatLineAnchor(comment);
  const lines = [`${index + 1}. ${anchor}`];
  if (comment.snippet) {
    const snippetLines = comment.snippet
      .split(/\r?\n/)
      .slice(0, 12)
      .map((l) => safeText(l));
    lines.push("```diff", ...snippetLines, "```");
  }
  lines.push(`Note: ${safeText(comment.note)}`);
  return lines.join("\n");
}

function formatHeader(
  count: number,
  options: { label?: string; prNumber?: number },
): string {
  const noun = count === 1 ? "review comment" : "review comments";
  if (options.prNumber) {
    return `Please address these ${count} ${noun} on PR #${options.prNumber}:`;
  }
  if (options.label) {
    return `Please address these ${count} ${noun} (${safeText(options.label)}):`;
  }
  return `Please address these ${count} ${noun}:`;
}

export interface FormatReviewCommentsOptions {
  label?: string;
  prNumber?: number;
  /** Include resolved comments (defaults to false). */
  includeResolved?: boolean;
  /** Maximum UTF-8 bytes allowed for the prompt (defaults to `AGENT_MESSAGE_MAX_BYTES`). */
  maxBytes?: number;
  /** Optional on-disk path of the persisted full review bundle cited in the omission footer. */
  bundlePath?: string;
}

export interface FormattedReviewComments {
  readonly text: string;
  readonly includedCount: number;
  readonly omittedCount: number;
  readonly totalCount: number;
}

function filterActiveComments(
  comments: readonly ReviewComment[],
  includeResolved = false,
): ReviewComment[] {
  return comments.filter((c) => (includeResolved || !c.resolved) && c.note.trim().length > 0);
}

function buildOmissionFooter(omitted: number, maxBytes: number, bundlePath?: string): string {
  const plural = omitted === 1 ? "" : "s";
  const bundleNote = bundlePath
    ? ` Full review bundle saved to: ${safeText(bundlePath)}`
    : "";
  return `(${omitted} additional review comment${plural} omitted to fit the ${maxBytes}-byte limit.${bundleNote})`;
}

/**
 * Formats anchored review comments into a deterministic, control-char-safe
 * agent prompt capped to `maxBytes` (`AGENT_MESSAGE_MAX_BYTES` by default).
 *
 * Excludes resolved comments by default and reserves footer bytes so an
 * explicit omission notice (and optional bundle path) is always included
 * whenever comments do not fit.
 */
export function formatReviewCommentsForAgent(
  comments: readonly ReviewComment[],
  options: FormatReviewCommentsOptions = {},
): FormattedReviewComments {
  const active = filterActiveComments(comments, options.includeResolved === true);
  if (active.length === 0) {
    return { text: "", includedCount: 0, omittedCount: 0, totalCount: 0 };
  }

  const maxBytes = Math.max(256, options.maxBytes ?? AGENT_MESSAGE_MAX_BYTES);
  const encoder = new TextEncoder();
  const header = formatHeader(active.length, options);
  const blocks = active.map((comment, idx) => formatCommentBlock(comment, idx));

  const parts: string[] = [header];
  let includedCount = 0;

  for (let i = 0; i < blocks.length; i += 1) {
    const candidate = `${parts.join("\n\n")}\n\n${blocks[i]}`;
    const remainingAfter = blocks.length - (i + 1);
    const worstCase =
      remainingAfter > 0
        ? `${candidate}\n\n${buildOmissionFooter(remainingAfter, maxBytes, options.bundlePath)}`
        : candidate;
    if (encoder.encode(worstCase).length <= maxBytes) {
      parts.push(blocks[i]);
      includedCount += 1;
    } else {
      break;
    }
  }

  const omittedCount = active.length - includedCount;
  if (omittedCount > 0) {
    const footer = buildOmissionFooter(omittedCount, maxBytes, options.bundlePath);
    const withFooter = `${parts.join("\n\n")}\n\n${footer}`;
    if (encoder.encode(withFooter).length <= maxBytes) {
      parts.push(footer);
    } else {
      const shortFooter = buildOmissionFooter(omittedCount, maxBytes);
      const withShort = `${parts.join("\n\n")}\n\n${shortFooter}`;
      if (encoder.encode(withShort).length <= maxBytes) {
        parts.push(shortFooter);
      }
    }
  }

  return {
    text: parts.join("\n\n"),
    includedCount,
    omittedCount,
    totalCount: active.length,
  };
}

/**
 * Formats the complete, unbounded markdown review bundle written to disk when
 * a review batch exceeds `AGENT_MESSAGE_MAX_BYTES`.
 */
export function formatFullReviewBundleMarkdown(
  comments: readonly ReviewComment[],
  options: { label?: string; prNumber?: number; includeResolved?: boolean } = {},
): string {
  const active = filterActiveComments(comments, options.includeResolved === true);
  if (active.length === 0) return "";
  const title = options.prNumber
    ? `# Review Comments — PR #${options.prNumber}`
    : options.label
      ? `# Review Comments — ${safeText(options.label)}`
      : "# Review Comments";
  const blocks = active.map((comment, idx) => formatCommentBlock(comment, idx));
  return `${title}\n\n${blocks.join("\n\n")}\n`;
}

export interface ReviewCommentDispatchDeps {
  sendToTerminal: (text: string, checkout?: string) => Promise<boolean>;
  sendToMavi: (text: string) => void;
  /** Optional host-side bundle writer invoked when comments exceed `AGENT_MESSAGE_MAX_BYTES`. */
  writeReviewBundle?: (input: {
    scopeKey: string;
    repoPath: string;
    runId?: string | null;
    label?: string;
    content: string;
  }) => Promise<ReviewBundleArtifact>;
}

export interface ReviewCommentDispatchResult extends FormattedReviewComments {
  readonly sent: boolean;
  readonly bundlePath?: string;
}

export async function dispatchReviewCommentsToAgent(
  comments: readonly ReviewComment[],
  options: {
    target?: "terminal" | "mavi";
    checkout?: string;
    scopeKey?: string;
    repoPath?: string;
    runId?: string | null;
    label?: string;
    prNumber?: number;
    includeResolved?: boolean;
    maxBytes?: number;
  },
  deps: ReviewCommentDispatchDeps,
): Promise<ReviewCommentDispatchResult> {
  let formatted = formatReviewCommentsForAgent(comments, {
    label: options.label,
    prNumber: options.prNumber,
    includeResolved: options.includeResolved,
    maxBytes: options.maxBytes,
  });
  if (formatted.totalCount === 0 || !formatted.text) {
    return {
      sent: false,
      text: "",
      includedCount: 0,
      omittedCount: 0,
      totalCount: 0,
    };
  }

  let bundlePath: string | undefined;
  if (formatted.omittedCount > 0) {
    const writer =
      deps.writeReviewBundle ??
      (isTauri() && options.scopeKey ? writeReviewBundleArtifact : undefined);
    if (writer && options.scopeKey) {
      const fullMarkdown = formatFullReviewBundleMarkdown(comments, {
        label: options.label,
        prNumber: options.prNumber,
        includeResolved: options.includeResolved,
      });
      if (fullMarkdown) {
        try {
          const artifact = await writer({
            scopeKey: options.scopeKey,
            repoPath: options.repoPath ?? options.checkout ?? "",
            runId: options.runId ?? null,
            label: options.label ?? (options.prNumber ? `PR-${options.prNumber}` : undefined),
            content: fullMarkdown,
          });
          if (artifact.path) {
            bundlePath = artifact.path;
            formatted = formatReviewCommentsForAgent(comments, {
              label: options.label,
              prNumber: options.prNumber,
              includeResolved: options.includeResolved,
              maxBytes: options.maxBytes,
              bundlePath,
            });
          }
        } catch {
          // Bundle persistence is best-effort; still dispatch with exact omission notice.
        }
      }
    }
  }

  if (options.target === "mavi") {
    deps.sendToMavi(formatted.text);
    return { sent: true, ...formatted, ...(bundlePath ? { bundlePath } : {}) };
  }
  const ok = await deps.sendToTerminal(formatted.text, options.checkout);
  return { sent: ok, ...formatted, ...(bundlePath ? { bundlePath } : {}) };
}

/**
 * Formats an accurate user-facing toast summarizing what was dispatched,
 * including exact included/omitted counts and persisted bundle path.
 */
export function formatDispatchToast(
  result: ReviewCommentDispatchResult,
  target: "terminal" | "mavi",
): { kind: "success" | "warning" | "info"; message: string } {
  if (result.totalCount === 0) {
    return {
      kind: "info",
      message: "No unresolved review comments to send.",
    };
  }
  const noun = (n: number) => `review comment${n === 1 ? "" : "s"}`;
  const verb = target === "mavi" ? "Opened Mavi composer with" : "Sent";
  const dest = target === "mavi" ? "" : " to agent";
  if (result.omittedCount > 0) {
    const bundlePart = result.bundlePath
      ? ` Full bundle saved to ${result.bundlePath}.`
      : "";
    return {
      kind: "warning",
      message: `${verb} ${result.includedCount} of ${result.totalCount} ${noun(result.totalCount)}${dest} (${result.omittedCount} omitted due to the ${AGENT_MESSAGE_MAX_BYTES}-byte limit).${bundlePart}`,
    };
  }
  return {
    kind: "success",
    message: `${verb} ${result.includedCount} ${noun(result.includedCount)}${dest}.`,
  };
}
