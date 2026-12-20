// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Sends the frontend's warnings and errors to the durable log on disk, so a
 * UI failure is in the same seven-day record as the backend's own lines.
 *
 * The forwarder is deliberately one-way and lossy-but-honest:
 *  - one call is in flight at a time, at most {@link MAX_FORWARD_BATCH} entries
 *    per call, flushed every {@link FORWARD_FLUSH_MS} or at {@link FORWARD_FLUSH_AT};
 *  - the queue is bounded; what does not fit, and what a failed send loses, is
 *    counted and reported once in the next batch as a single info entry, so the
 *    log says it is incomplete rather than looking complete;
 *  - a failure is swallowed and counted, never recorded as a diagnostic: the
 *    diagnostic would be forwarded, fail, and be recorded again.
 */
import { isTauri } from "../platform";
import {
  redactDiagnosticText,
  type DiagnosticsStore,
  type RecordedOccurrence,
} from "./diagnostics";
import {
  forwardFrontendLogs,
  MAX_FORWARD_BATCH,
  type ForwardOutcome,
  type FrontendLogEntry,
} from "./logFiles";
import { flushOnPageHide } from "../async/deferredWrite";

/** A partial batch waits at most this long. */
export const FORWARD_FLUSH_MS = 2000;
/** A queue this long is sent at once. */
export const FORWARD_FLUSH_AT = 20;
/** Entries held while a send is in flight or the backend is slow. */
export const FORWARD_QUEUE_MAX = 200;
/** Longest source the backend keeps for the `frontend:<source>` target. */
export const MAX_SOURCE_CHARS = 32;
/** Source of the entry that reports lost entries. */
export const FORWARD_SUMMARY_SOURCE = "forwarder";

export interface LogForwarderDeps {
  send: (entries: FrontendLogEntry[]) => Promise<ForwardOutcome | void>;
  now?: () => number;
  flushMs?: number;
  flushAt?: number;
  queueMax?: number;
  maxBatch?: number;
  setTimer?: (run: () => void, ms: number) => unknown;
  clearTimer?: (handle: unknown) => void;
}

export interface LogForwarder {
  enqueue(entry: FrontendLogEntry): void;
  /** Sends what is queued now (one batch); resolves when that send ends. */
  flush(): Promise<void>;
  /** Entries lost and not yet reported to the log. */
  pendingDropped(): number;
  stop(): void;
}

export function createLogForwarder(deps: LogForwarderDeps): LogForwarder {
  const now = deps.now ?? (() => Date.now());
  const flushMs = deps.flushMs ?? FORWARD_FLUSH_MS;
  const flushAt = deps.flushAt ?? FORWARD_FLUSH_AT;
  const queueMax = deps.queueMax ?? FORWARD_QUEUE_MAX;
  const maxBatch = Math.max(1, Math.min(deps.maxBatch ?? MAX_FORWARD_BATCH, MAX_FORWARD_BATCH));
  const setTimer = deps.setTimer ?? ((run, ms) => setTimeout(run, ms));
  const clearTimer = deps.clearTimer ?? ((handle) => clearTimeout(handle as ReturnType<typeof setTimeout>));

  let queue: FrontendLogEntry[] = [];
  let dropped = 0;
  let timer: unknown = null;
  let inFlight: Promise<void> | null = null;
  let stopped = false;

  function cancelTimer() {
    if (timer !== null) {
      clearTimer(timer);
      timer = null;
    }
  }

  function schedule() {
    if (stopped || timer !== null || inFlight || queue.length === 0) return;
    timer = setTimer(() => {
      timer = null;
      void flush();
    }, flushMs);
  }

  function drain(): Promise<void> {
    cancelTimer();
    if (inFlight) return inFlight;
    if (queue.length === 0 && dropped === 0) return Promise.resolve();

    const reported = dropped;
    const batch: FrontendLogEntry[] = [];
    if (reported > 0) {
      batch.push({
        level: "info",
        source: FORWARD_SUMMARY_SOURCE,
        message: `${reported} frontend log ${reported === 1 ? "entry was" : "entries were"} not recorded here (queue full or the log couldn't be reached).`,
        at_ms: now(),
      });
      dropped = 0;
    }
    const taken = queue.slice(0, maxBatch - batch.length);
    queue = queue.slice(taken.length);
    batch.push(...taken);

    const run = (async () => {
      try {
        const outcome = await deps.send(batch);
        if (outcome && typeof outcome.dropped === "number" && outcome.dropped > 0) {
          dropped += outcome.dropped;
        }
      } catch {
        // Counted, not recorded: see the module note.
        dropped += taken.length + reported;
      }
    })();
    inFlight = run.finally(() => {
      inFlight = null;
      if (stopped) return;
      if (queue.length >= flushAt) void flush();
      else schedule();
    });
    return inFlight;
  }

  function flush(): Promise<void> {
    return drain();
  }

  return {
    enqueue(entry) {
      if (stopped) return;
      if (queue.length >= queueMax) {
        dropped += 1;
        return;
      }
      queue.push(entry);
      if (queue.length >= flushAt && !inFlight) void flush();
      else schedule();
    },
    flush,
    pendingDropped: () => dropped,
    stop() {
      stopped = true;
      cancelTimer();
      queue = [];
    },
  };
}

/** The forwarded shape of one recorded occurrence. Redacted again here: the log is a file. */
export function toLogEntry(occurrence: RecordedOccurrence): FrontendLogEntry {
  return {
    level: occurrence.severity === "error" ? "error" : "warn",
    source: redactDiagnosticText(occurrence.source).slice(0, MAX_SOURCE_CHARS),
    message: redactDiagnosticText(occurrence.message),
    at_ms: occurrence.at,
  };
}

export interface InstallLogForwardingDeps {
  /** Defaults to the real Tauri runtime; a browser page or a unit test has no backend to write to. */
  enabled?: boolean;
  send?: LogForwarderDeps["send"];
  forwarder?: Partial<Omit<LogForwarderDeps, "send">>;
}

/**
 * Forwards every warning and error the store records from now on. Entries the
 * store restored from the previous session were forwarded then (or predate
 * this) and are not sent again. Returns the uninstaller; where the forwarder
 * is disabled it installs nothing.
 */
export function installLogForwarding(
  store: Pick<DiagnosticsStore, "onRecord">,
  deps: InstallLogForwardingDeps = {},
): () => void {
  const enabled = deps.enabled ?? isTauri();
  if (!enabled) return () => {};
  const forwarder = createLogForwarder({
    send: deps.send ?? forwardFrontendLogs,
    ...deps.forwarder,
  });
  const unsubscribe = store.onRecord((occurrence) => forwarder.enqueue(toLogEntry(occurrence)));
  const unhook = flushOnPageHide(() => void forwarder.flush());
  return () => {
    unsubscribe();
    unhook?.();
    forwarder.stop();
  };
}
