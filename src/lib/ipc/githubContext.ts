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

export function sharedGitHubContext<T>(
  repoPath: string,
  read: () => Promise<T>,
  options: { force?: boolean; now?: () => number } = {},
): Promise<T> {
  const now = options.now ?? Date.now;
  const held = entries.get(repoPath);
  if (held && !options.force && (held.keptAt === null || now() - held.keptAt < GITHUB_CONTEXT_FRESH_MS)) {
    return held.promise as Promise<T>;
  }
  const entry: Entry = { keptAt: null, promise: Promise.resolve() };
  entry.promise = read().then(
    (payload) => {
      if (entries.get(repoPath) === entry) {
        if (githubContextDegraded(payload)) entries.delete(repoPath);
        else entry.keptAt = now();
      }
      return payload;
    },
    (error: unknown) => {
      if (entries.get(repoPath) === entry) entries.delete(repoPath);
      throw error;
    },
  );
  entries.set(repoPath, entry);
  return entry.promise as Promise<T>;
}

/** Forget one repository's answer, or all of them (a refresh the person asked for). */
export function invalidateGitHubContext(repoPath?: string): void {
  if (repoPath === undefined) entries.clear();
  else entries.delete(repoPath);
}

/**
 * Sign-in, sign-out and a token change happen outside the app (`gh auth login`
 * in a terminal), so the app is never told. The only signal there is is the
 * person coming back to the window, so a held answer for the previous identity
 * is dropped then, and the next read asks `gh` again.
 */
export function invalidateOnReturn(target: Pick<EventTarget, "addEventListener" | "removeEventListener">): () => void {
  const clear = () => invalidateGitHubContext();
  target.addEventListener("focus", clear);
  return () => target.removeEventListener("focus", clear);
}

export const REMOTE_SYNC_INVALIDATED_EVENT = "remote-sync-invalidated";

export interface RemoteSyncInvalidatedPayload {
  repo_path: string;
  mutation: string;
}

type InvalidationListener = (payload: RemoteSyncInvalidatedPayload) => void;

const invalidationListeners = new Set<InvalidationListener>();
let tauriListenerAttached = false;

/**
 * Handles a backend `remote-sync-invalidated` event by immediately evicting the
 * cached context for that repository and notifying all subscribed panels.
 */
export function handleRemoteSyncInvalidated(payload: RemoteSyncInvalidatedPayload): void {
  if (!payload || typeof payload.repo_path !== "string" || payload.repo_path.length === 0) return;
  invalidateGitHubContext(payload.repo_path);
  for (const listener of invalidationListeners) {
    try {
      listener(payload);
    } catch {
      // One subscriber failing must not prevent other mounted panels from refreshing.
    }
  }
}

function ensureRemoteSyncListener(): void {
  if (tauriListenerAttached || typeof window === "undefined") return;
  tauriListenerAttached = true;
  void import("@tauri-apps/api/event")
    .then(({ listen }) =>
      listen<RemoteSyncInvalidatedPayload>(REMOTE_SYNC_INVALIDATED_EVENT, (event) => {
        if (event?.payload) handleRemoteSyncInvalidated(event.payload);
      }),
    )
    .catch(() => {
      // Non-Tauri environments (tests, browser harness) have no native event bus.
      tauriListenerAttached = false;
    });
}

/**
 * Subscribes a panel or store to backend `remote-sync-invalidated` events so it can
 * clear stale state and refresh immediately after `cmd_fetch`, `cmd_pull`, or `cmd_push`.
 */
export function subscribeRemoteSyncInvalidated(listener: InvalidationListener): () => void {
  invalidationListeners.add(listener);
  ensureRemoteSyncListener();
  return () => {
    invalidationListeners.delete(listener);
  };
}

if (typeof window !== "undefined") {
  invalidateOnReturn(window);
  ensureRemoteSyncListener();
}

/** The GitHub context for a repository, through the shared read. Read-only. */
export function readGitHubContext<T>(repoPath: string, options: { force?: boolean } = {}): Promise<T> {
  return sharedGitHubContext(repoPath, () => invoke<T>("cmd_github_context", { repoPath }), options);
}
