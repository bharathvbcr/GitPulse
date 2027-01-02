// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Canonical in-memory and sessionStorage-backed draft store for all authoring
 * composers (Mavi new thread, PR creation and edits, PR review body/replies, and
 * inline diff review comments).
 *
 * Follows the bounded deferred-write and page-hide flush pattern established
 * by `commitDraftStore.ts`:
 * - Keystrokes update an in-memory Map immediately and schedule a single
 *   deferred write to `sessionStorage` (flushed on `pagehide` / hidden).
 * - Entry count and total serialized byte size are bounded with LRU eviction
 *   so large or abundant drafts never exceed storage quotas.
 * - Binary attachment payloads (`dataBase64`, `previewDataUrl`) stay in memory
 *   only and are stripped before writing to `sessionStorage`.
 * - Storage quota, security, or parse errors fail silently rather than
 *   interrupting typing.
 */
import { createDeferredWrite, flushOnPageHide } from "../async/deferredWrite";
import type { ReviewCommentSide } from "../diff/reviewComments";
import type { PrEditText } from "../github/prEditDraft";
import type { MaviModeId } from "../mavi/client";
import { movedPathKey } from "../repos/pathKey";
import { isEffortLevel, type EffortLevel } from "../terminal/agentDefaults";
import type { MaviAttachmentDraft, MaviAttachmentKind } from "../mavi/types";

export {
  confirmDiscardDraft,
  guardDraftAction,
  type DiscardDraftGuardOptions,
} from "./composerDraftGuard";

export const STORAGE_KEY_COMPOSER_DRAFTS = "gitpulse.composer-drafts.v1";
export const MAX_PERSISTED_DRAFTS = 64;
export const MAX_PERSISTED_BYTES = 64 * 1024;
export const MAX_PERSISTED_ATTACHMENTS = 16;
export const DEFAULT_FLUSH_DELAY_MS = 400;

export interface ComposerDraftStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem?(key: string): void;
}

export interface ComposerDraftStoreOptions {
  storage?: ComposerDraftStorage | null;
  flushDelayMs?: number;
  maxDrafts?: number;
  maxBytes?: number;
}

export interface MaviNewThreadDraft {
  readonly kind: "mavi-new-thread";
  readonly message: string;
  readonly where: "local" | "ssh";
  readonly host: string;
  readonly dir: string;
  readonly newWorktree: boolean;
  readonly agent?: "claude" | "agy";
  readonly model?: string;
  readonly effort?: EffortLevel;
  readonly mode?: MaviModeId;
  readonly attachments: readonly MaviAttachmentDraft[];
}

export interface PullRequestCreateDraft {
  readonly kind: "pr-create";
  readonly title: string;
  readonly body: string;
  readonly base: string;
  readonly draft: boolean;
  readonly head?: string;
  readonly reviewers?: readonly string[];
  readonly labels?: readonly string[];
  readonly assignees?: readonly string[];
  readonly pushIfMissing?: boolean;
}

/** Unsaved text for an open pull request, and the text it started from. */
export interface PullRequestEditDraft extends PrEditText {
  readonly kind: "pr-edit";
  readonly before: PrEditText;
}

export interface PullRequestReviewDraft {
  readonly kind: "pr-review";
  readonly body: string;
}

export interface PullRequestReplyDraft {
  readonly kind: "pr-reply";
  readonly body: string;
}

export interface DiffCommentDraft {
  readonly kind: "diff-comment";
  readonly note: string;
}

export type ComposerDraft =
  | MaviNewThreadDraft
  | PullRequestCreateDraft
  | PullRequestEditDraft
  | PullRequestReviewDraft
  | PullRequestReplyDraft
  | DiffCommentDraft;

/** An unsaved inline comment, with the place its key names. */
export interface StoredDiffComment {
  readonly key: string;
  readonly scopeKey: string;
  readonly filePath: string;
  readonly side: ReviewCommentSide;
  readonly startLine: number;
  readonly endLine: number;
  readonly note: string;
}

export interface ComposerDraftStore {
  /** Reads the draft stored under `key`, or `undefined` if absent. */
  get<T extends ComposerDraft = ComposerDraft>(key: string): T | undefined;
  /** Stores or updates a draft under `key` (refreshing its LRU position). */
  set(key: string, draft: ComposerDraft): void;
  /** Removes the draft stored under `key`. */
  delete(key: string): void;
  /** Whether a draft exists for `key`. */
  has(key: string): boolean;
  /** The inline comments being written in scopes that start with `scopePrefix`. */
  diffComments(scopePrefix: string): StoredDiffComment[];
  /** Removes all drafts from memory and schedules storage cleanup. */
  clear(): void;
  /** Number of drafts currently held in memory. */
  size(): number;
  /** Takes the drafts of a repository whose folder moved to its new path. */
  follow(from: string, to: string): void;
  /** Flushes any pending deferred write to `sessionStorage` immediately. */
  flush(): void;
}

/** Scoped key for the Mavi new-thread composer, isolated per repository path. */
export function maviNewThreadDraftKey(repoPath: string | null | undefined): string {
  return `mavi-new-thread:${repoPath ?? ""}`;
}

/** Scoped key for the Pull Request creation form, isolated per repo and head branch. */
export function prCreateDraftKey(repoPath: string, headBranch: string | null | undefined): string {
  return `pr-create:${repoPath}\u0000${headBranch ?? ""}`;
}

/**
 * Scoped key for an unsaved Pull Request edit. The GitHub repository is part of
 * it, since another remote of the same folder has its own #12.
 */
export function prEditDraftKey(repoPath: string, repository: string, prNumber: number): string {
  return `pr-edit:${repoPath}\u0000${repository}\u0000${prNumber}`;
}

/** Scoped key for the Pull Request review body, isolated per repo and PR number. */
export function prReviewDraftKey(repoPath: string, prNumber: number): string {
  return `pr-review:${repoPath}\u0000${prNumber}`;
}

/** Scoped key for a Pull Request review thread reply, isolated per repo, PR, and thread ID. */
export function prReplyDraftKey(repoPath: string, prNumber: number, threadId: string): string {
  return `pr-reply:${repoPath}\u0000${prNumber}\u0000${threadId}`;
}

/** Scoped key for an inline diff review comment, isolated per scope, file, side, and line range. */
export function diffCommentDraftKey(
  scopeKey: string,
  filePath: string,
  side: string,
  startLine: number,
  endLine: number,
): string {
  return `diff-comment:${scopeKey}\u0000${filePath}\u0000${side}\u0000${startLine}-${endLine}`;
}

const VALID_ATTACHMENT_KINDS = new Set<string>(["image", "file", "directory"]);
const VALID_MAVI_MODES = new Set<MaviModeId>([
  "ask",
  "auto_review",
  "bypass",
  "edit",
  "inspect",
  "preapproved",
]);

/**
 * Strips binary payloads (`dataBase64`, `previewDataUrl`) and drops
 * in-memory-only attachments (no filesystem `path`) before writing to
 * `sessionStorage`, while bounding the number of persisted path references.
 */
function sanitizeAttachmentsForStorage(
  attachments: readonly MaviAttachmentDraft[],
): MaviAttachmentDraft[] {
  const out: MaviAttachmentDraft[] = [];
  for (const item of attachments) {
    if (out.length >= MAX_PERSISTED_ATTACHMENTS) break;
    if (!item || typeof item.path !== "string" || item.path.length === 0) continue;
    out.push({
      id: item.id,
      path: item.path,
      relativePath: item.relativePath ?? null,
      name: item.name,
      kind: item.kind,
      mimeType: item.mimeType ?? null,
      sizeBytes: item.sizeBytes ?? null,
      warning: item.warning ?? null,
    });
  }
  return out;
}

function sanitizeDraftForStorage(draft: ComposerDraft): ComposerDraft {
  if (draft.kind !== "mavi-new-thread") return draft;
  return {
    ...draft,
    attachments: sanitizeAttachmentsForStorage(draft.attachments),
  };
}

function parseAttachment(raw: unknown): MaviAttachmentDraft | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const obj = raw as Record<string, unknown>;
  if (
    typeof obj.id !== "string" ||
    typeof obj.path !== "string" ||
    obj.path.length === 0 ||
    typeof obj.name !== "string" ||
    typeof obj.kind !== "string" ||
    !VALID_ATTACHMENT_KINDS.has(obj.kind)
  ) {
    return null;
  }
  return {
    id: obj.id,
    path: obj.path,
    relativePath: typeof obj.relativePath === "string" ? obj.relativePath : null,
    name: obj.name,
    kind: obj.kind as MaviAttachmentKind,
    mimeType: typeof obj.mimeType === "string" ? obj.mimeType : null,
    sizeBytes: typeof obj.sizeBytes === "number" && Number.isFinite(obj.sizeBytes) ? obj.sizeBytes : null,
    warning: typeof obj.warning === "string" ? obj.warning : null,
  };
}

function parseEditText(raw: unknown): PrEditText | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const { title, base, body } = raw as Record<string, unknown>;
  if (typeof title !== "string" || typeof base !== "string" || typeof body !== "string") return null;
  return { title, base, body };
}

function parseDraft(raw: unknown): ComposerDraft | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const obj = raw as Record<string, unknown>;
  switch (obj.kind) {
    case "mavi-new-thread": {
      if (
        typeof obj.message !== "string" ||
        (obj.where !== "local" && obj.where !== "ssh") ||
        typeof obj.host !== "string" ||
        typeof obj.dir !== "string" ||
        typeof obj.newWorktree !== "boolean"
      ) {
        return null;
      }
      const attachments: MaviAttachmentDraft[] = [];
      if (Array.isArray(obj.attachments)) {
        for (const item of obj.attachments) {
          if (attachments.length >= MAX_PERSISTED_ATTACHMENTS) break;
          const parsed = parseAttachment(item);
          if (parsed) attachments.push(parsed);
        }
      }
      return {
        kind: "mavi-new-thread",
        message: obj.message,
        where: obj.where,
        host: obj.host,
        dir: obj.dir,
        newWorktree: obj.newWorktree,
        agent: obj.agent === "claude" || obj.agent === "agy" ? obj.agent : undefined,
        model: typeof obj.model === "string" ? obj.model : undefined,
        effort: isEffortLevel(obj.effort) ? obj.effort : undefined,
        mode:
          typeof obj.mode === "string" && VALID_MAVI_MODES.has(obj.mode as MaviModeId)
            ? (obj.mode as MaviModeId)
            : undefined,
        attachments,
      };
    }
    case "pr-create": {
      if (
        typeof obj.title !== "string" ||
        typeof obj.body !== "string" ||
        typeof obj.base !== "string" ||
        typeof obj.draft !== "boolean"
      ) {
        return null;
      }
      const strList = (v: unknown): string[] | undefined =>
        Array.isArray(v)
          ? v.filter((item): item is string => typeof item === "string" && item.trim().length > 0)
          : undefined;
      return {
        kind: "pr-create",
        title: obj.title,
        body: obj.body,
        base: obj.base,
        draft: obj.draft,
        ...(typeof obj.head === "string" ? { head: obj.head } : {}),
        ...(strList(obj.reviewers)?.length ? { reviewers: strList(obj.reviewers) } : {}),
        ...(strList(obj.labels)?.length ? { labels: strList(obj.labels) } : {}),
        ...(strList(obj.assignees)?.length ? { assignees: strList(obj.assignees) } : {}),
        ...(typeof obj.pushIfMissing === "boolean" ? { pushIfMissing: obj.pushIfMissing } : {}),
      };
    }
    case "pr-edit": {
      const text = parseEditText(obj);
      const before = parseEditText(obj.before);
      return text && before ? { kind: "pr-edit", ...text, before } : null;
    }
    case "pr-review": {
      if (typeof obj.body !== "string" || obj.body === "") return null;
      return { kind: "pr-review", body: obj.body };
    }
    case "pr-reply": {
      if (typeof obj.body !== "string" || obj.body === "") return null;
      return { kind: "pr-reply", body: obj.body };
    }
    case "diff-comment": {
      if (typeof obj.note !== "string" || obj.note === "") return null;
      return { kind: "diff-comment", note: obj.note };
    }
    default:
      return null;
  }
}

function loadPersistedDrafts(
  storage: ComposerDraftStorage,
  maxDrafts: number,
  maxBytes: number,
): Map<string, ComposerDraft> {
  const out = new Map<string, ComposerDraft>();
  try {
    const raw = storage.getItem(STORAGE_KEY_COMPOSER_DRAFTS);
    if (!raw || raw.length > maxBytes * 2) return out;
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return out;
    let totalBytes = 0;
    for (const [key, value] of Object.entries(parsed as Record<string, unknown>)) {
      if (out.size >= maxDrafts) break;
      if (!key) continue;
      const draft = parseDraft(value);
      if (!draft) continue;
      const entryBytes = key.length + JSON.stringify(draft).length;
      if (totalBytes + entryBytes > maxBytes) continue;
      totalBytes += entryBytes;
      out.set(key, draft);
    }
  } catch {
    // Corrupt or restricted storage must never break composers.
  }
  return out;
}

function savePersistedDrafts(
  storage: ComposerDraftStorage,
  drafts: Map<string, ComposerDraft>,
  maxDrafts: number,
  maxBytes: number,
): void {
  try {
    if (drafts.size === 0) {
      if (typeof storage.removeItem === "function") storage.removeItem(STORAGE_KEY_COMPOSER_DRAFTS);
      else storage.setItem(STORAGE_KEY_COMPOSER_DRAFTS, "{}");
      return;
    }
    // Keep the most recently updated drafts within entry count and byte budgets.
    const entries = [...drafts.entries()];
    const kept: Array<[string, ComposerDraft]> = [];
    let totalBytes = 2; // "{}"
    for (let i = entries.length - 1; i >= 0; i -= 1) {
      if (kept.length >= maxDrafts) break;
      const [key, rawDraft] = entries[i];
      if (!key) continue;
      const sanitized = sanitizeDraftForStorage(rawDraft);
      const serialized = JSON.stringify(sanitized);
      // Key JSON + colon + value JSON + comma overhead.
      const entryBytes = JSON.stringify(key).length + 1 + serialized.length + (kept.length > 0 ? 1 : 0);
      if (totalBytes + entryBytes > maxBytes) continue;
      totalBytes += entryBytes;
      kept.push([key, sanitized]);
    }
    kept.reverse();
    const payload: Record<string, ComposerDraft> = {};
    for (const [key, draft] of kept) {
      payload[key] = draft;
    }
    storage.setItem(STORAGE_KEY_COMPOSER_DRAFTS, JSON.stringify(payload));
  } catch {
    // Quota or storage errors stay silent rather than blocking typing.
  }
}

export function resolveSessionStorage(): ComposerDraftStorage | null {
  try {
    if (typeof window !== "undefined" && window.sessionStorage) {
      return window.sessionStorage;
    }
  } catch {
    // Restricted WebView or storage access error.
  }
  return null;
}

export function createComposerDraftStore(options: ComposerDraftStoreOptions = {}): ComposerDraftStore {
  const storage = options.storage === undefined ? null : options.storage;
  const maxDrafts = options.maxDrafts ?? MAX_PERSISTED_DRAFTS;
  const maxBytes = options.maxBytes ?? MAX_PERSISTED_BYTES;
  const drafts = storage ? loadPersistedDrafts(storage, maxDrafts, maxBytes) : new Map<string, ComposerDraft>();

  const writer = storage
    ? createDeferredWrite(
        () => savePersistedDrafts(storage, drafts, maxDrafts, maxBytes),
        options.flushDelayMs ?? DEFAULT_FLUSH_DELAY_MS,
      )
    : null;
  if (writer) {
    flushOnPageHide(() => writer.flush());
  }
  const schedulePersist = () => writer?.schedule();

  return {
    get<T extends ComposerDraft = ComposerDraft>(key: string): T | undefined {
      return drafts.get(key) as T | undefined;
    },
    set(key: string, draft: ComposerDraft): void {
      if (!key) return;
      // Delete and re-insert to keep Map iteration order LRU (oldest first).
      drafts.delete(key);
      drafts.set(key, draft);
      while (drafts.size > maxDrafts) {
        const oldest = drafts.keys().next().value;
        if (oldest === undefined) break;
        drafts.delete(oldest);
      }
      schedulePersist();
    },
    delete(key: string): void {
      if (!drafts.delete(key)) return;
      schedulePersist();
    },
    has(key: string): boolean {
      return drafts.has(key);
    },
    diffComments(scopePrefix: string): StoredDiffComment[] {
      const found: StoredDiffComment[] = [];
      for (const [key, draft] of drafts) {
        if (draft.kind !== "diff-comment" || !key.startsWith(`diff-comment:${scopePrefix}`)) continue;
        const [scope, filePath, side, lines] = key.split("\u0000");
        const range = /^(\d+)-(\d+)$/.exec(lines ?? "");
        if (!range || !filePath || (side !== "new" && side !== "old" && side !== "ctx")) continue;
        found.push({
          key,
          scopeKey: scope.slice("diff-comment:".length),
          filePath,
          side,
          startLine: Number(range[1]),
          endLine: Number(range[2]),
          note: draft.note,
        });
      }
      return found;
    },
    clear(): void {
      if (drafts.size === 0) return;
      drafts.clear();
      schedulePersist();
    },
    size(): number {
      return drafts.size;
    },
    follow(from: string, to: string): void {
      for (const [key, draft] of [...drafts]) {
        const moved = movedPathKey(key, from, to);
        if (moved === null || drafts.has(moved)) continue;
        drafts.delete(key);
        drafts.set(moved, draft.kind === "mavi-new-thread" && draft.dir === from ? { ...draft, dir: to } : draft);
        schedulePersist();
      }
    },
    flush(): void {
      writer?.flush();
    },
  };
}

/** Shared application-wide composer draft store backed by `sessionStorage`. */
export const composerDraftStore = createComposerDraftStore({
  storage: resolveSessionStorage(),
});
