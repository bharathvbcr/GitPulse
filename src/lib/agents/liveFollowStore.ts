/**
 * Live touched-file & fingerprint-history store for the Agents control plane.
 *
 * Subscribes to `agentEvents` (`terminal-agent-touched-file` hook events and
 * Mavi file-change dispatches) so the Live Follow view surfaces modified files
 * and cross-agent overlaps in real time between full git snapshots.
 */

import { writable, type Readable } from "svelte/store";
import { agentEvents, type TerminalAgentTouchedFilePayload } from "../terminal/agentEvents";
import { normalizeRelativePath } from "./changeFingerprint";

export const MAX_TRACKED_SESSIONS = 64;
export const MAX_FILES_PER_SESSION = 128;

export interface TouchedFileRecord {
  readonly path: string;
  readonly repoPath: string;
  readonly artifact: boolean;
  readonly touchCount: number;
  readonly firstTouchedAt: number;
  readonly lastTouchedAt: number;
}

export interface LiveFollowTrackerState {
  /** Keyed by session id (terminal PTY id or Mavi thread id). */
  readonly bySession: Readonly<Record<string, readonly TouchedFileRecord[]>>;
  /** Keyed by normalized repoPath for events whose id does not match a known session. */
  readonly byRepo: Readonly<Record<string, readonly TouchedFileRecord[]>>;
  /** Last recorded fingerprint digest per agent card id, for live delta detection. */
  readonly previousDigests: Readonly<Record<string, string>>;
}

export interface LiveFollowStore extends Readable<LiveFollowTrackerState> {
  /** Starts listening to `agentEvents` (`onTouchedFile`). Idempotent. */
  start(): () => void;
  /** Records one touched-file event (from hook or Mavi). */
  recordTouchedFile(payload: TerminalAgentTouchedFilePayload, at?: number): void;
  /** Snapshots the current fingerprint digests so subsequent updates compute `changed` vs `steady`. */
  commitDigests(digests: Readonly<Record<string, string>>): void;
  /** Removes a session's tracked files. */
  clearSession(sessionId: string): void;
  /** Clears all tracked state (for tests). */
  reset(): void;
}

const EMPTY_STATE: LiveFollowTrackerState = {
  bySession: {},
  byRepo: {},
  previousDigests: {},
};

function upsertRecord(
  existing: readonly TouchedFileRecord[],
  payload: TerminalAgentTouchedFilePayload,
  at: number,
): TouchedFileRecord[] {
  const norm = normalizeRelativePath(payload.path);
  if (!norm) return [...existing];
  const idx = existing.findIndex((item) => item.path === norm);
  if (idx >= 0) {
    const prev = existing[idx];
    const updated: TouchedFileRecord = {
      ...prev,
      artifact: payload.artifact,
      touchCount: prev.touchCount + 1,
      lastTouchedAt: at,
    };
    const next = existing.filter((_, i) => i !== idx);
    next.unshift(updated);
    return next.slice(0, MAX_FILES_PER_SESSION);
  }
  const created: TouchedFileRecord = {
    path: norm,
    repoPath: payload.repo_path,
    artifact: payload.artifact,
    touchCount: 1,
    firstTouchedAt: at,
    lastTouchedAt: at,
  };
  return [created, ...existing].slice(0, MAX_FILES_PER_SESSION);
}

function trimMap<T>(map: Record<string, T>, maxKeys: number): Record<string, T> {
  const keys = Object.keys(map);
  if (keys.length <= maxKeys) return map;
  const out: Record<string, T> = {};
  for (const key of keys.slice(keys.length - maxKeys)) {
    out[key] = map[key];
  }
  return out;
}

export function createLiveFollowStore(
  deps: {
    now?: () => number;
    subscribe?: (onTouchedFile: (payload: TerminalAgentTouchedFilePayload) => void) => () => void;
  } = {},
): LiveFollowStore {
  const now = deps.now ?? (() => Date.now());
  const subscribeEvents =
    deps.subscribe ?? ((onTouchedFile) => agentEvents.subscribePanelEvents({ onTouchedFile }));

  const store = writable<LiveFollowTrackerState>(EMPTY_STATE);
  let refCount = 0;
  let unsubscribeEvents: (() => void) | null = null;

  function recordTouchedFile(payload: TerminalAgentTouchedFilePayload, at: number = now()): void {
    if (!payload.path || !payload.repo_path) return;
    store.update((state) => {
      const nextSessionList = payload.id
        ? upsertRecord(state.bySession[payload.id] ?? [], payload, at)
        : null;
      const nextBySession =
        payload.id && nextSessionList
          ? trimMap({ ...state.bySession, [payload.id]: nextSessionList }, MAX_TRACKED_SESSIONS)
          : state.bySession;

      const nextRepoList = upsertRecord(state.byRepo[payload.repo_path] ?? [], payload, at);
      const nextByRepo = trimMap({ ...state.byRepo, [payload.repo_path]: nextRepoList }, MAX_TRACKED_SESSIONS);

      return {
        ...state,
        bySession: nextBySession,
        byRepo: nextByRepo,
      };
    });
  }

  function start(): () => void {
    refCount += 1;
    if (refCount === 1) {
      unsubscribeEvents = subscribeEvents((payload) => recordTouchedFile(payload));
    }
    let released = false;
    return () => {
      if (released) return;
      released = true;
      refCount = Math.max(0, refCount - 1);
      if (refCount === 0 && unsubscribeEvents) {
        unsubscribeEvents();
        unsubscribeEvents = null;
      }
    };
  }

  function commitDigests(digests: Readonly<Record<string, string>>): void {
    store.update((state) => {
      let changed = false;
      const next = { ...state.previousDigests };
      for (const [id, digest] of Object.entries(digests)) {
        if (next[id] !== digest) {
          next[id] = digest;
          changed = true;
        }
      }
      if (!changed) return state;
      return { ...state, previousDigests: next };
    });
  }

  function clearSession(sessionId: string): void {
    store.update((state) => {
      if (!(sessionId in state.bySession)) return state;
      const nextBySession = { ...state.bySession };
      delete nextBySession[sessionId];
      return { ...state, bySession: nextBySession };
    });
  }

  function reset(): void {
    store.set(EMPTY_STATE);
  }

  return {
    subscribe: store.subscribe,
    start,
    recordTouchedFile,
    commitDigests,
    clearSession,
    reset,
  };
}

export const liveFollowStore = createLiveFollowStore();
