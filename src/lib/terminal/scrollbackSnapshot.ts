/**
 * Bounded visual ANSI scrollback snapshot cache backed by `@xterm/addon-serialize`.
 *
 * Unlike plain-text `retainedOutput()`, `SerializeAddon.serialize()` preserves
 * SGR colors, bold/dim attributes, hyperlinks, and cursor layout. Keeping a
 * bounded snapshot per tab allows visual state restoration (for example across
 * ended-buffer release or split rehydration) without unbounded memory growth.
 */

import { browserAdaptiveHost, createAdaptiveTimer, type AdaptiveHost } from "../runtime/adaptiveTimer";

export const MAX_SCROLLBACK_SNAPSHOT_BYTES = 256 * 1024;
export const MAX_SCROLLBACK_SNAPSHOT_ENTRIES = 32;
/** Default periodic snapshot cadence for dirty live tabs (30 seconds). */
export const PERIODIC_SNAPSHOT_INTERVAL_MS = 30_000;
/** Minimum quiet window after output before periodic serialization runs, avoiding UI jank during fast bursts. */
export const SNAPSHOT_QUIET_MS = 1_500;

const SGR_RESET_PREFIX = "\u001b[0m";
const ANSI_ESCAPE = /\u001b\[[0-9;:?]*[ -/]*[@-~]|\u001b\][^\u0007\u001b]*(?:\u0007|\u001b\\)/g;
const encoder = new TextEncoder();
const decoder = new TextDecoder("utf-8", { fatal: false });

/** Shape persisted by `cmd_terminal_save_snapshot` / returned by `cmd_terminal_load_snapshot`. */
export interface PersistedTerminalSnapshot {
  version: number;
  session_id: string;
  data: string;
  written_offset: number;
  rows: number;
  cols: number;
  saved_at_ms: number;
}

export interface OffsetTracker {
  /** Resets tracking for a fresh spawn (`0, 0`) or attach (`written_offset, replayed_bytes`). */
  reset(anchorOffset?: number, replayedBytes?: number): void;
  /** Records bytes that xterm.js has finished painting. */
  notePainted(bytes: number): void;
  /** Marks the local byte count out of sync with the host after output shedding (`Route::Shed`). */
  noteSkipped(): void;
  /**
   * Returns the exact host `Ring::written` offset corresponding to what
   * xterm.js has painted so far, or `null` if still mid-replay or desynced.
   */
  currentOffset(): number | null;
}

/**
 * Tracks the exact monotonic host `Ring::written` byte offset corresponding to
 * bytes painted into xterm.js, accounting for stripped cursor queries in attach
 * replays and shedding gaps.
 */
export function createOffsetTracker(): OffsetTracker {
  let anchorOffset = 0;
  let replayedBytes = 0;
  let paintedBytes = 0;
  let desynced = false;

  return {
    reset(nextAnchor = 0, nextReplayed = 0) {
      anchorOffset = Math.max(0, Math.floor(nextAnchor));
      replayedBytes = Math.max(0, Math.floor(nextReplayed));
      paintedBytes = 0;
      desynced = false;
    },
    notePainted(bytes) {
      if (bytes <= 0 || desynced) return;
      paintedBytes += bytes;
    },
    noteSkipped() {
      desynced = true;
    },
    currentOffset() {
      if (desynced || paintedBytes < replayedBytes) return null;
      return anchorOffset + (paintedBytes - replayedBytes);
    },
  };
}

export interface SnapshotPersisterOptions {
  /** Returns the current live backend session id, or null if not live / exited. */
  sessionId: () => string | null;
  /** Returns the current xterm.js grid dimensions, or null if unavailable. */
  dimensions: () => { rows: number; cols: number } | null;
  /** Returns the current synchronized host `Ring::written` offset, or null if unavailable. */
  writtenOffset: () => number | null;
  /** Runs `SerializeAddon.serialize()` safely. */
  serialize: () => string | null;
  /** Persists the clipped snapshot to disk (e.g. `cmd_terminal_save_snapshot`). */
  save: (payload: {
    sessionId: string;
    data: string;
    writtenOffset: number;
    rows: number;
    cols: number;
  }) => Promise<void> | void;
  /** Periodic interval in ms (defaults to `PERIODIC_SNAPSHOT_INTERVAL_MS`). */
  intervalMs?: number;
  /**
   * Where the periodic timer runs. Defaults to the browser host, which stops
   * it while the window is in the background; the page-hide flush has saved
   * the buffer by then, and the host ring replays what arrives after it.
   */
  host?: AdaptiveHost | null;
  /** Quiet window in ms before periodic serialization runs (defaults to `SNAPSHOT_QUIET_MS`). */
  quietMs?: number;
  /** Max UTF-8 bytes per serialized snapshot (defaults to `MAX_SCROLLBACK_SNAPSHOT_BYTES`). */
  maxBytes?: number;
  /** Clock seam for tests. */
  now?: () => number;
}

export interface SnapshotPersister {
  /** Marks the tab dirty after output is painted and records burst timestamp. */
  markDirty(): void;
  /** Resets dirty/last-saved state (e.g. on restart or new session). */
  reset(): void;
  /** Immediately captures and persists if live, dirty, and offset-synced (for detach / unload). */
  flush(): boolean;
  /** Starts the bounded periodic timer if not already running. */
  start(): void;
  /** Stops the periodic timer and prevents further writes. */
  dispose(): void;
}

/**
 * Throttled, bounded snapshot persister for a live terminal tab.
 *
 * Periodic saves run at most once per `intervalMs` for dirty tabs and defer
 * during active output bursts (`quietMs`) so `SerializeAddon.serialize()`
 * never causes UI jank. `flush()` bypasses the burst gate for clean detach
 * and unload.
 */
export function createSnapshotPersister(
  options: SnapshotPersisterOptions,
): SnapshotPersister {
  const intervalMs = Math.max(1_000, options.intervalMs ?? PERIODIC_SNAPSHOT_INTERVAL_MS);
  const quietMs = Math.max(0, options.quietMs ?? SNAPSHOT_QUIET_MS);
  const maxBytes = options.maxBytes ?? MAX_SCROLLBACK_SNAPSHOT_BYTES;
  const now = options.now ?? (() => Date.now());

  let dirty = false;
  let lastOutputAt = -Infinity;
  let lastSavedKey: string | null = null;
  let stopTimer: (() => void) | null = null;
  let disposed = false;

  function persist(force: boolean): boolean {
    if (disposed) return false;
    if (!dirty && !force) return false;
    const sessionId = options.sessionId();
    if (!sessionId) return false;
    const offset = options.writtenOffset();
    if (offset === null) return false;
    const dims = options.dimensions();
    if (!dims || dims.rows < 1 || dims.cols < 1) return false;

    const saveKey = `${sessionId}:${offset}:${dims.rows}x${dims.cols}`;
    if (saveKey === lastSavedKey) {
      dirty = false;
      return false;
    }

    let raw: string | null;
    try {
      raw = options.serialize();
    } catch {
      return false;
    }
    if (!raw || !hasVisibleText(raw)) return false;
    const clipped = clipSnapshotBytes(raw, maxBytes);
    if (!clipped) return false;

    dirty = false;
    lastSavedKey = saveKey;
    try {
      const result = options.save({
        sessionId,
        data: clipped,
        writtenOffset: offset,
        rows: dims.rows,
        cols: dims.cols,
      });
      if (result && typeof (result as Promise<void>).catch === "function") {
        void (result as Promise<void>).catch(() => {});
      }
    } catch {
      return false;
    }
    return true;
  }

  function tick() {
    if (disposed || !dirty) return;
    if (now() - lastOutputAt < quietMs) return;
    persist(false);
  }

  return {
    markDirty() {
      if (disposed) return;
      dirty = true;
      lastOutputAt = now();
    },
    reset() {
      dirty = false;
      lastOutputAt = -Infinity;
      lastSavedKey = null;
    },
    flush() {
      return persist(false);
    },
    start() {
      if (disposed || stopTimer !== null) return;
      const host = options.host === undefined ? browserAdaptiveHost() : options.host;
      stopTimer = createAdaptiveTimer(tick, intervalMs, host);
    },
    dispose() {
      disposed = true;
      if (stopTimer !== null) {
        stopTimer();
        stopTimer = null;
      }
    },
  };
}

export interface ScrollbackSnapshotsOptions {
  maxBytesPerEntry?: number;
  maxEntries?: number;
}

export interface ScrollbackSnapshots {
  /** Calls `serialize()` safely, bounds the result, and stores it under `key`. */
  capture(key: string, serialize: () => string): boolean;
  /** Reads the stored snapshot without removing it. */
  peek(key: string): string | null;
  /** Reads and removes the stored snapshot. */
  take(key: string): string | null;
  /** Drops any snapshot stored under `key`. */
  forget(key: string): void;
}

function hasVisibleText(serialized: string): boolean {
  return serialized.replace(ANSI_ESCAPE, "").trim().length > 0;
}

function clipSnapshotBytes(serialized: string, maxBytes: number): string {
  const bytes = encoder.encode(serialized);
  if (bytes.byteLength <= maxBytes) return serialized;
  const resetBytes = encoder.encode(SGR_RESET_PREFIX);
  const budget = Math.max(0, maxBytes - resetBytes.byteLength);
  if (budget === 0) return "";
  let slice = bytes.subarray(bytes.byteLength - budget);
  // Skip UTF-8 continuation bytes (10xxxxxx) at the cut point.
  let start = 0;
  while (start < slice.length && (slice[start] & 0xc0) === 0x80) start += 1;
  slice = slice.subarray(start);
  let tail = decoder.decode(slice);
  const newline = tail.indexOf("\n");
  if (newline >= 0 && newline + 1 < tail.length) {
    tail = tail.slice(newline + 1);
  }
  return `${SGR_RESET_PREFIX}${tail}`;
}

export function createScrollbackSnapshots(
  options: ScrollbackSnapshotsOptions = {},
): ScrollbackSnapshots {
  const maxBytes = options.maxBytesPerEntry ?? MAX_SCROLLBACK_SNAPSHOT_BYTES;
  const maxEntries = Math.max(1, options.maxEntries ?? MAX_SCROLLBACK_SNAPSHOT_ENTRIES);
  const entries = new Map<string, string>();

  return {
    capture(key, serialize) {
      if (!key) return false;
      let raw: string;
      try {
        raw = serialize();
      } catch {
        return false;
      }
      if (!raw || !hasVisibleText(raw)) return false;
      const clipped = clipSnapshotBytes(raw, maxBytes);
      if (!clipped) return false;
      entries.delete(key);
      entries.set(key, clipped);
      while (entries.size > maxEntries) {
        const oldest = entries.keys().next().value;
        if (oldest === undefined) break;
        entries.delete(oldest);
      }
      return true;
    },
    peek(key) {
      return entries.get(key) ?? null;
    },
    take(key) {
      const value = entries.get(key) ?? null;
      if (value !== null) entries.delete(key);
      return value;
    },
    forget(key) {
      entries.delete(key);
    },
  };
}

export const scrollbackSnapshots = createScrollbackSnapshots();
