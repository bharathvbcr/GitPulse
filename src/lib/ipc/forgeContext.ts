import { invoke } from "./invoke";

/**
 * One owner for `cmd_forge_context` across GitHub, GitLab, and Bitbucket.
 *
 * The Work view, the Remote Forge panel, and the Stack viewer each need the
 * repository's forge context. This module answers all of them from one read:
 * a caller that arrives while the read is in flight joins it, and one that
 * arrives within `FORGE_CONTEXT_FRESH_MS` of a clean answer gets that answer.
 *
 * What is shared is the payload exactly as the backend sent it, so every
 * consumer sees the same `error`, `*_error`, `warnings`, `forge_kind`, and
 * `capabilities` fields and renders the same degradation. Sharing never turns
 * a failure into an empty result:
 *
 *  - a rejected read is handed to every caller that joined it and kept for none;
 *  - a payload that reports a failed or partial section is handed to the
 *    callers that joined it and is not kept, so the next caller reads again.
 */
export const FORGE_CONTEXT_FRESH_MS = 15_000;

interface Entry {
  promise: Promise<unknown>;
  /** When the read finished cleanly; null while it is in flight. */
  keptAt: number | null;
}

const entries = new Map<string, Entry>();

/** True when a section of the payload could not be read, or the whole of it. */
export function forgeContextDegraded(payload: unknown): boolean {
  if (payload === null || typeof payload !== "object") return true;
  for (const [key, value] of Object.entries(payload)) {
    if ((key === "error" || key.endsWith("_error")) && typeof value === "string" && value.length > 0) return true;
    if (key === "warnings" && Array.isArray(value) && value.length > 0) return true;
  }
  return false;
}

export function sharedForgeContext<T>(
  repoPath: string,
  read: () => Promise<T>,
  options: { force?: boolean; now?: () => number } = {},
): Promise<T> {
  const now = options.now ?? Date.now;
  const held = entries.get(repoPath);
  if (held && !options.force && (held.keptAt === null || now() - held.keptAt < FORGE_CONTEXT_FRESH_MS)) {
    return held.promise as Promise<T>;
  }
  const entry: Entry = { keptAt: null, promise: Promise.resolve() };
  entry.promise = read().then(
    (payload) => {
      if (entries.get(repoPath) === entry) {
        if (forgeContextDegraded(payload)) entries.delete(repoPath);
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
export function invalidateForgeContext(repoPath?: string): void {
  if (repoPath === undefined) entries.clear();
  else entries.delete(repoPath);
}

/**
 * Sign-in, sign-out and a token change happen outside the app (`gh auth login`
 * or OS Keychain update), so the app is never told. Dropping held answers on
 * window focus ensures the next read picks up updated credentials.
 */
export function invalidateOnReturn(target: Pick<EventTarget, "addEventListener" | "removeEventListener">): () => void {
  const clear = () => invalidateForgeContext();
  target.addEventListener("focus", clear);
  return () => target.removeEventListener("focus", clear);
}

if (typeof window !== "undefined") invalidateOnReturn(window);

/** The forge context for a repository, through the shared read. Read-only. */
export function readForgeContext<T>(repoPath: string, options: { force?: boolean } = {}): Promise<T> {
  return sharedForgeContext(repoPath, () => invoke<T>("cmd_forge_context", { repoPath }), options);
}
