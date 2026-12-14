/**
 * Fine-grained Svelte 5 reactive cells for terminal session activity.
 *
 * Each session id owns two independent reactive signals backed by Svelte 5's
 * `createSubscriber` (`svelte/reactivity`):
 *  - `structural`: title, attention, prompt/idle flags, providerSessionId, lastInputAt
 *  - `lastOutputAt`: output recency timestamp (updated at up to 1 Hz)
 *
 * Using `createSubscriber` ensures lazily-created cells (when a component reads
 * a session id before its first event arrives) are always tracked by `$derived`
 * and `$effect` contexts, and empty unsubscribed cells are pruned automatically.
 *
 * Reading `getStructural(sessionId)` subscribes only to that session's structural
 * cell — never to `lastOutputAt` and never to unrelated sessions. Reading
 * `getLastOutputAt(sessionId)` subscribes only to that session's output timestamp.
 */

import { createSubscriber } from "svelte/reactivity";
import type { SessionActivity } from "./sessionActivity";

interface ReactiveSignal<T> {
  get(): T;
  set(next: T): void;
  readonly value: T;
  readonly watched: boolean;
}

function createCellSignal<T>(initial: T, onUnwatch: () => void): ReactiveSignal<T> {
  let current = initial;
  let notify: (() => void) | null = null;
  const subscribe = createSubscriber((update) => {
    notify = update;
    return () => {
      notify = null;
      onUnwatch();
    };
  });
  return {
    get() {
      subscribe();
      return current;
    },
    set(next: T) {
      if (Object.is(current, next)) return;
      current = next;
      notify?.();
    },
    get value() {
      return current;
    },
    get watched() {
      return notify !== null;
    },
  };
}

interface SessionCell {
  structural: ReactiveSignal<SessionActivity | undefined>;
  lastOutputAt: ReactiveSignal<number | null>;
}

export interface SessionActivityCellStore {
  /** Tracks only structural fields for `sessionId` (never `lastOutputAt`). */
  getStructural(sessionId: string): SessionActivity | undefined;
  /** Tracks only `lastOutputAt` for `sessionId`. */
  getLastOutputAt(sessionId: string): number | null;
  /** Tracks both structural fields and `lastOutputAt` for `sessionId`. */
  get(sessionId: string): SessionActivity | undefined;
  /** Commits structural changes for one session id (or clears it when `undefined`). */
  writeStructural(sessionId: string, value: SessionActivity | undefined): void;
  /** Commits `lastOutputAt` for one session id (or clears it when `null`). */
  writeLastOutputAt(sessionId: string, lastOutputAt: number | null): void;
  /** Clears both cells for a forgotten/evicted session id. */
  clear(sessionId: string): void;
}

function stripOutputTimestamp(value: SessionActivity): SessionActivity {
  if (value.lastOutputAt === null) return value;
  return { ...value, lastOutputAt: null };
}

/**
 * Creates a per-session fine-grained reactive cell registry backed by Svelte 5
 * reactivity (`createSubscriber`).
 */
export function createSessionActivityCells(): SessionActivityCellStore {
  const cells = new Map<string, SessionCell>();

  const maybePrune = (sessionId: string) => {
    const cell = cells.get(sessionId);
    if (!cell) return;
    if (
      !cell.structural.watched &&
      !cell.lastOutputAt.watched &&
      cell.structural.value === undefined &&
      cell.lastOutputAt.value === null
    ) {
      cells.delete(sessionId);
    }
  };

  const ensureCell = (sessionId: string): SessionCell => {
    let cell = cells.get(sessionId);
    if (!cell) {
      const onUnwatch = () => maybePrune(sessionId);
      cell = {
        structural: createCellSignal<SessionActivity | undefined>(undefined, onUnwatch),
        lastOutputAt: createCellSignal<number | null>(null, onUnwatch),
      };
      cells.set(sessionId, cell);
    }
    return cell;
  };

  return {
    getStructural(sessionId: string): SessionActivity | undefined {
      if (!sessionId) return undefined;
      return ensureCell(sessionId).structural.get();
    },

    getLastOutputAt(sessionId: string): number | null {
      if (!sessionId) return null;
      return ensureCell(sessionId).lastOutputAt.get();
    },

    get(sessionId: string): SessionActivity | undefined {
      if (!sessionId) return undefined;
      const cell = ensureCell(sessionId);
      const structural = cell.structural.get();
      const lastOutputAt = cell.lastOutputAt.get();
      if (structural === undefined && lastOutputAt === null) return undefined;
      if (!structural) {
        return { lastOutputAt, title: null, attention: null };
      }
      if (structural.lastOutputAt === lastOutputAt) return structural;
      return { ...structural, lastOutputAt };
    },

    writeStructural(sessionId: string, value: SessionActivity | undefined): void {
      if (value === undefined) {
        const existing = cells.get(sessionId);
        if (existing) {
          existing.structural.set(undefined);
          maybePrune(sessionId);
        }
        return;
      }
      ensureCell(sessionId).structural.set(stripOutputTimestamp(value));
    },

    writeLastOutputAt(sessionId: string, lastOutputAt: number | null): void {
      if (lastOutputAt === null) {
        const existing = cells.get(sessionId);
        if (existing) {
          existing.lastOutputAt.set(null);
          maybePrune(sessionId);
        }
        return;
      }
      ensureCell(sessionId).lastOutputAt.set(lastOutputAt);
    },

    clear(sessionId: string): void {
      const existing = cells.get(sessionId);
      if (!existing) return;
      existing.structural.set(undefined);
      existing.lastOutputAt.set(null);
      maybePrune(sessionId);
    },
  };
}
