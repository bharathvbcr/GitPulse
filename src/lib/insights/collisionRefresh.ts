/**
 * Event-driven collision refresh coordination for the terminal dock.
 *
 * Replaces fixed 15-second idle polling in `TerminalPanel.svelte` with:
 * - An immediate initial read when a terminal panel becomes visible.
 * - Debounced refreshes driven by `repo-changed` notifications routed by
 *   repository family (`common_dir`), terminal session lifecycle events,
 *   agent touched-file events, and window focus.
 * - A slow fallback refresh (120 s when visible) to catch edits in unwatched
 *   sibling worktrees or non-recursive subdirectories on Linux and Windows.
 */

import { sameRepo, type PathIdentityOptions } from "../repos/paths";
import { createAdaptiveTimer, type AdaptiveHost } from "../runtime/adaptiveTimer";
import type { CollisionRisk } from "./types";

/** Debounce window for coalescing rapid repository/session events into one scan. */
export const COLLISION_DEBOUNCE_MS = 750;

/**
 * Slow fallback interval while visible so edits in unwatched sibling worktrees
 * or non-recursive subdirectories on Linux/Windows still surface eventually
 * without waking the backend during short idle windows.
 */
export const COLLISION_FALLBACK_INTERVAL_MS = 120_000;

export interface FamilyCandidate {
  path: string;
  family?: string | null;
}

/** Looks up the repository family key (`common_dir` identity) for `repoPath` among open tabs. */
export function resolveFamilyForPath(
  repoPath: string,
  tabs: readonly FamilyCandidate[],
  options: PathIdentityOptions,
): string | null {
  for (const tab of tabs) {
    if (sameRepo(tab.path, repoPath, options)) {
      return tab.family ?? null;
    }
  }
  return null;
}

/** True when `candidatePath` (with optional `candidateFamily`) belongs to the same checkout or family. */
export function matchesCollisionFamily(
  targetPath: string,
  targetFamily: string | null,
  candidatePath: string,
  candidateFamily: string | null,
  options: PathIdentityOptions,
): boolean {
  if (sameRepo(targetPath, candidatePath, options)) return true;
  return Boolean(targetFamily && candidateFamily && targetFamily === candidateFamily);
}

interface CollisionRepoSubscriber {
  repoPath: string;
  getFamily: () => string | null;
  pathOpts: PathIdentityOptions;
  onInvalidate: () => void;
}

const repoSubscribers = new Set<CollisionRepoSubscriber>();

/**
 * Subscribes a collision consumer to `repo-changed` invalidations for its
 * checkout and any sibling worktree sharing the same repository family.
 */
export function subscribeCollisionRepoChanged(
  target: {
    repoPath: string;
    getFamily: () => string | null;
    pathOpts: PathIdentityOptions;
  },
  onInvalidate: () => void,
): () => void {
  const entry: CollisionRepoSubscriber = {
    repoPath: target.repoPath,
    getFamily: target.getFamily,
    pathOpts: target.pathOpts,
    onInvalidate,
  };
  repoSubscribers.add(entry);
  return () => {
    repoSubscribers.delete(entry);
  };
}

/**
 * Notifies active collision subscribers whose checkout or repository family
 * matches `changedPath` / `changedFamily`.
 */
export function notifyCollisionRepoChanged(
  changedPath: string,
  changedFamily: string | null,
): void {
  for (const sub of repoSubscribers) {
    const subFamily = sub.getFamily();
    if (matchesCollisionFamily(sub.repoPath, subFamily, changedPath, changedFamily, sub.pathOpts)) {
      sub.onInvalidate();
    }
  }
}

export interface CollisionRefreshClock {
  setTimeout(handler: () => void, ms: number): unknown;
  clearTimeout(handle: unknown): void;
}

export interface FocusEventHost {
  addEventListener(type: "focus", listener: () => void): void;
  removeEventListener(type: "focus", listener: () => void): void;
}

export interface CollisionRefreshOptions {
  repoPath: string;
  fetchRisk: (repoPath: string) => Promise<CollisionRisk>;
  onResult: (risk: CollisionRisk | null) => void;
  debounceMs?: number;
  fallbackMs?: number;
  clock?: CollisionRefreshClock;
  adaptiveHost?: AdaptiveHost | null;
  focusHost?: FocusEventHost | null;
}

export interface CollisionRefreshController {
  /** Schedules a debounced collision refresh, coalescing rapid bursts. */
  schedule(): void;
  /** Cancels pending timers, stops fallback polling, and ignores late results. */
  dispose(): void;
}

function browserClock(): CollisionRefreshClock {
  return {
    setTimeout: (handler, ms) => globalThis.setTimeout(handler, ms),
    clearTimeout: (handle) => globalThis.clearTimeout(handle as ReturnType<typeof setTimeout>),
  };
}

function browserFocusHost(): FocusEventHost | null {
  if (typeof window === "undefined") return null;
  return window;
}

/**
 * Coordinates collision risk fetches for one visible `TerminalPanel`:
 * - Performs one immediate fetch on creation.
 * - Debounces event-driven triggers so rapid saves/output coalesce into one IPC call.
 * - Serializes overlapping requests so stale replies never overwrite newer state.
 * - Runs a slow adaptive fallback timer when visible and listens to window focus.
 */
export function createCollisionRefreshController(
  options: CollisionRefreshOptions,
): CollisionRefreshController {
  const debounceMs = options.debounceMs ?? COLLISION_DEBOUNCE_MS;
  const fallbackMs = options.fallbackMs ?? COLLISION_FALLBACK_INTERVAL_MS;
  const clock = options.clock ?? browserClock();
  const focusHost = options.focusHost === undefined ? browserFocusHost() : options.focusHost;

  let disposed = false;
  let debounceHandle: unknown = null;
  let inflight = false;
  let rerunAfterInflight = false;
  let sequence = 0;

  const clearDebounce = () => {
    if (debounceHandle === null) return;
    clock.clearTimeout(debounceHandle);
    debounceHandle = null;
  };

  const runFetch = () => {
    if (disposed) return;
    if (inflight) {
      rerunAfterInflight = true;
      return;
    }
    inflight = true;
    const reqId = ++sequence;
    void options
      .fetchRisk(options.repoPath)
      .then((risk) => {
        if (!disposed && reqId === sequence) {
          options.onResult(risk);
        }
      })
      .catch(() => {
        if (!disposed && reqId === sequence) {
          options.onResult(null);
        }
      })
      .finally(() => {
        inflight = false;
        if (!disposed && rerunAfterInflight) {
          rerunAfterInflight = false;
          runFetch();
        }
      });
  };

  const schedule = () => {
    if (disposed) return;
    clearDebounce();
    debounceHandle = clock.setTimeout(() => {
      debounceHandle = null;
      runFetch();
    }, debounceMs);
  };

  const onFocus = () => {
    schedule();
  };

  // One immediate read on open.
  runFetch();

  // Slow fallback timer when visible; pauses while backgrounded.
  const stopFallback =
    options.adaptiveHost === undefined
      ? createAdaptiveTimer(schedule, fallbackMs)
      : createAdaptiveTimer(schedule, fallbackMs, options.adaptiveHost);

  focusHost?.addEventListener("focus", onFocus);

  return {
    schedule,
    dispose() {
      if (disposed) return;
      disposed = true;
      clearDebounce();
      stopFallback();
      focusHost?.removeEventListener("focus", onFocus);
    },
  };
}
