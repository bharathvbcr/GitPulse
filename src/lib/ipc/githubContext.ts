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
/** Minimum blur duration before focus return marks aged entries stale. */
export const GITHUB_CONTEXT_RETURN_BLUR_MS = 1_000;

interface Entry {
  /** Active in-flight read promise, if any. */
  inFlight: Promise<unknown> | null;
  /** Last clean (non-degraded) payload; never stores degraded or rejected results. */
  cleanPayload?: unknown;
  /** When `cleanPayload` finished cleanly; null when no clean payload is cached. */
  keptAt: number | null;
  /** True when focus return marked this clean entry stale for stale-while-revalidate. */
  stale: boolean;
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

function startRead<T>(
  repoPath: string,
  read: () => Promise<T>,
  now: () => number,
  existingClean?: { cleanPayload: unknown; keptAt: number },
): Entry {
  const entry: Entry = {
    inFlight: null,
    cleanPayload: existingClean?.cleanPayload,
    keptAt: existingClean?.keptAt ?? null,
    stale: existingClean !== undefined,
  };
  const promise = read().then(
    (payload) => {
      if (entries.get(repoPath) === entry) {
        entry.inFlight = null;
        if (githubContextDegraded(payload)) {
          entries.delete(repoPath);
        } else {
          entry.cleanPayload = payload;
          entry.keptAt = now();
          entry.stale = false;
        }
      }
      return payload;
    },
    (error: unknown) => {
      if (entries.get(repoPath) === entry) entries.delete(repoPath);
      throw error;
    },
  );
  entry.inFlight = promise;
  entries.set(repoPath, entry);
  return entry;
}

export function sharedGitHubContext<T>(
  repoPath: string,
  read: () => Promise<T>,
  options: { force?: boolean; now?: () => number } = {},
): Promise<T> {
  const now = options.now ?? Date.now;
  const held = entries.get(repoPath);
  if (held && !options.force) {
    if (held.keptAt !== null && held.stale) {
      // Stale-while-revalidate: serve the last clean payload immediately and
      // kick off at most one deduplicated background refresh.
      if (held.inFlight === null) {
        const refreshed = startRead(repoPath, read, now, {
          cleanPayload: held.cleanPayload,
          keptAt: held.keptAt,
        });
        // Prevent unhandled rejection if the background refresh fails; entry is
        // removed on failure so the next caller observes the failure directly.
        void refreshed.inFlight?.catch(() => {});
      }
      return Promise.resolve(held.cleanPayload as T);
    }
    if (held.inFlight !== null) {
      return held.inFlight as Promise<T>;
    }
    if (held.keptAt !== null && now() - held.keptAt < GITHUB_CONTEXT_FRESH_MS) {
      return Promise.resolve(held.cleanPayload as T);
    }
  }
  const entry = startRead(repoPath, read, now);
  return entry.inFlight as Promise<T>;
}

/** Forget one repository's answer, or all of them (a refresh the person asked for). */
export function invalidateGitHubContext(repoPath?: string): void {
  if (repoPath === undefined) entries.clear();
  else entries.delete(repoPath);
}

/**
 * Mark clean cached entries older than `GITHUB_CONTEXT_FRESH_MS` as stale so
 * the next read serves the cached payload immediately while refreshing once in
 * the background.
 */
export function markGitHubContextStale(now: number = Date.now()): void {
  for (const entry of entries.values()) {
    if (entry.keptAt !== null && now - entry.keptAt >= GITHUB_CONTEXT_FRESH_MS) {
      entry.stale = true;
    }
  }
}

/**
 * Sign-in, sign-out and a token change happen outside the app (`gh auth login`
 * in a terminal), so the app is never told. On focus return after an extended
 * blur, keep clean entries available for immediate rendering and mark entries
 * older than `GITHUB_CONTEXT_FRESH_MS` stale for stale-while-revalidate refresh.
 */
export function invalidateOnReturn(
  target: Pick<EventTarget, "addEventListener" | "removeEventListener">,
  options: { now?: () => number; extendedBlurMs?: number } = {},
): () => void {
  const now = options.now ?? Date.now;
  const extendedBlurMs = options.extendedBlurMs ?? GITHUB_CONTEXT_RETURN_BLUR_MS;
  let blurredAt: number | null = null;
  const onBlur = () => {
    if (blurredAt === null) blurredAt = now();
  };
  const onFocus = () => {
    if (blurredAt === null) return;
    const elapsed = now() - blurredAt;
    blurredAt = null;
    if (elapsed >= extendedBlurMs) {
      markGitHubContextStale(now());
    }
  };
  target.addEventListener("blur", onBlur);
  target.addEventListener("focus", onFocus);
  return () => {
    target.removeEventListener("blur", onBlur);
    target.removeEventListener("focus", onFocus);
  };
}

if (typeof window !== "undefined") invalidateOnReturn(window);

/** The GitHub context for a repository, through the shared read. Read-only. */
export function readGitHubContext<T>(repoPath: string, options: { force?: boolean } = {}): Promise<T> {
  return sharedGitHubContext(repoPath, () => invoke<T>("cmd_github_context", { repoPath }), options);
}
