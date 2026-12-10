import { invoke } from "./invoke";

/**
 * One owner for `cmd_github_context`: four `gh` round trips, up to 45 s.
 *
 * The Work view, the GitHub panel and the MANVI panel each asked for it, each
 * with a cache of its own, and Work asked again on every return. This module
 * answers all of them from one read: a caller that arrives while the read is
 * in flight joins it, and one that arrives within `GITHUB_CONTEXT_FRESH_MS` of
 * a clean answer gets that answer.
 *
 * What is shared is the payload exactly as the backend sent it, so every
 * consumer sees the same `error`, `*_error` and `warnings` fields and renders
 * the same degradation. Sharing never turns a failure into an empty result:
 *
 *  - a rejected read is handed to every caller that joined it and kept for none;
 *  - a payload that reports a failed or partial section is handed to the
 *    callers that joined it and is not kept, so the next caller reads again.
 *
 * Each caller applies its own deadline and cancellation to the wait; abandoning
 * a wait does not abandon the read the others are sharing.
 */
export const GITHUB_CONTEXT_FRESH_MS = 15_000;

interface Entry {
  promise: Promise<unknown>;
  /** When the read finished cleanly; null while it is in flight. */
  keptAt: number | null;
}

const entries = new Map<string, Entry>();

/** True when a section of the payload could not be read, or the whole of it. */
export function githubContextDegraded(payload: unknown): boolean {
  if (payload === null || typeof payload !== "object") return true;
  for (const [key, value] of Object.entries(payload)) {
    if ((key === "error" || key.endsWith("_error")) && typeof value === "string" && value.length > 0) return true;
    if (key === "warnings" && Array.isArray(value) && value.length > 0) return true;
  }
  return false;
}

function cacheKey(repoPath: string, remoteName?: string | null): string {
  const remote = remoteName?.trim();
  return remote ? `${repoPath}\0${remote}` : repoPath;
}

export function sharedGitHubContext<T>(
  repoPath: string,
  read: () => Promise<T>,
  options: { force?: boolean; remoteName?: string | null; now?: () => number } = {},
): Promise<T> {
  const now = options.now ?? Date.now;
  const key = cacheKey(repoPath, options.remoteName);
  const held = entries.get(key);
  if (held && !options.force && (held.keptAt === null || now() - held.keptAt < GITHUB_CONTEXT_FRESH_MS)) {
    return held.promise as Promise<T>;
  }
  const entry: Entry = { keptAt: null, promise: Promise.resolve() };
  entry.promise = read().then(
    (payload) => {
      if (entries.get(key) === entry) {
        if (githubContextDegraded(payload)) entries.delete(key);
        else entry.keptAt = now();
      }
      return payload;
    },
    (error: unknown) => {
      if (entries.get(key) === entry) entries.delete(key);
      throw error;
    },
  );
  entries.set(key, entry);
  return entry.promise as Promise<T>;
}

export type GitHubContextInvalidationReason = "push" | "fetch" | "pull" | "manual";

export interface GitHubContextInvalidationEvent {
  repoPath: string;
  reason?: GitHubContextInvalidationReason;
}

type InvalidationListener = (event: GitHubContextInvalidationEvent) => void;

const invalidationListeners = new Set<InvalidationListener>();

/**
 * Subscribe to per-repository invalidations (such as a local git push/fetch/pull).
 * Global clears (`invalidateGitHubContext()` with no path, e.g. window focus)
 * drop cached entries without firing per-repo sync notifications.
 */
export function onGitHubContextInvalidated(listener: InvalidationListener): () => void {
  invalidationListeners.add(listener);
  return () => {
    invalidationListeners.delete(listener);
  };
}

/**
 * Forget one repository's answer (optionally scoped to one remote), or all of
 * them. A whole-repository invalidation notifies subscribers with `reason`.
 */
export function invalidateGitHubContext(
  repoPath?: string,
  remoteName?: string | null,
  options?: { reason?: GitHubContextInvalidationReason },
): void {
  if (repoPath === undefined) {
    entries.clear();
    return;
  }
  if (remoteName !== undefined) {
    entries.delete(cacheKey(repoPath, remoteName));
    return;
  }
  const prefix = `${repoPath}\0`;
  for (const key of [...entries.keys()]) {
    if (key === repoPath || key.startsWith(prefix)) entries.delete(key);
  }
  const event: GitHubContextInvalidationEvent = { repoPath, reason: options?.reason };
  for (const listener of Array.from(invalidationListeners)) {
    try {
      listener(event);
    } catch {
      // A failing subscriber must not block cache invalidation or other listeners.
    }
  }
}

export const invalidateRemoteContext = invalidateGitHubContext;

/**
 * Sign-in, sign-out and a token change happen outside the app (`gh auth login`
 * in a terminal), so the app is never told. The only signal there is is the
 * person coming back to the window, so a held answer for the previous identity
 * is dropped then, and the next read asks the forge again.
 */
export function invalidateOnReturn(target: Pick<EventTarget, "addEventListener" | "removeEventListener">): () => void {
  const clear = () => invalidateGitHubContext();
  target.addEventListener("focus", clear);
  return () => target.removeEventListener("focus", clear);
}

if (typeof window !== "undefined") invalidateOnReturn(window);

/** The unified remote context for a repository (optionally pinned to a remote), through the shared read. Read-only. */
export function readRemoteContext<T>(
  repoPath: string,
  options: { force?: boolean; remoteName?: string | null } = {},
): Promise<T> {
  const remote = options.remoteName?.trim() || null;
  return sharedGitHubContext(
    repoPath,
    () => invoke<T>("cmd_remote_context", remote ? { repoPath, remoteName: remote } : { repoPath }),
    { ...options, remoteName: remote },
  );
}

/** Backward-compatible alias for callers still importing `readGitHubContext`. */
export const readGitHubContext = readRemoteContext;
