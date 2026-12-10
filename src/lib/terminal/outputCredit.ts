import { sessionIsGone } from "./inputQueue";

/**
 * Frontend half of the PTY output window.
 *
 * Rust `OutputFlow.reserve` counts every emitted chunk until
 * `cmd_terminal_ack` subtracts it. The reader blocks when that debt sits
 * for 30 seconds, then skips output (never the process) until it is repaid. Credit therefore has to be released
 * once for every chunk the view accepted, including a chunk the emulator
 * never paints: the view was already gone, or it was not open yet and the
 * hold reached the window. Releasing early, before an emulator exists, would
 * throw away the prompt. Releasing twice is rejected by the backend.
 *
 * The window size is the Rust constant. `outputCredit.test.ts` reads it.
 */
export const OUTPUT_CREDIT_WINDOW = 512 * 1024;

/**
 * One output message on a session's channel. The reader coalesces what a
 * program wrote in a burst into one message (up to this many bytes) because
 * every message costs the webview a script and a fetch. The credit Rust
 * reserved for a message is exactly its length, so no length travels beside
 * the bytes; one longer than this is not a message the host sends and is
 * repaid without being painted (`planTerminalOutput`). Pinned to Rust's
 * `OUTPUT_CHUNK_BYTES` by `outputCredit.test.ts`.
 */
export const MAX_TERMINAL_OUTPUT_CHUNK = 64 * 1024;

const OVERSIZE = "Terminal output chunk exceeded its limit";

export interface OutputView {
  /** An emulator exists and has not been disposed. */
  terminal: boolean;
  disposed: boolean;
}

export interface PaintToken {
  sessionId: string;
  bytes: Uint8Array;
  /** Bytes to acknowledge. Zero when this chunk was already released. */
  release: () => number;
}

export interface OutputAck {
  sessionId: string;
  bytes: number;
}

export type CreditDecision =
  | { action: "paint"; token: PaintToken }
  | { action: "ack"; sessionId: string; bytes: number }
  | { action: "held" }
  | { action: "overflow"; owed: OutputAck[] };

interface Held {
  sessionId: string;
  bytes: Uint8Array;
}

/**
 * One session view's outstanding output credit.
 *
 * Painted chunks stay outstanding until their release function runs. Held
 * chunks are bytes the emulator could not paint yet; they are not acknowledged
 * until it can, or until the view is given up. `releaseAll` covers both, once.
 */
export function createOutputCredit() {
  let generation = 0;
  let heldBytes = 0;
  const pending = new Map<string, number>();
  const held: Held[] = [];

  function addPending(sessionId: string, bytes: number) {
    pending.set(sessionId, (pending.get(sessionId) ?? 0) + bytes);
  }

  function track(sessionId: string, bytes: number): () => number {
    const gen = generation;
    addPending(sessionId, bytes);
    let done = false;
    return () => {
      if (done || gen !== generation) return 0;
      done = true;
      const left = (pending.get(sessionId) ?? 0) - bytes;
      if (left > 0) pending.set(sessionId, left);
      else pending.delete(sessionId);
      return bytes;
    };
  }

  function snapshot(): OutputAck[] {
    generation += 1;
    const totals = new Map<string, number>(pending);
    pending.clear();
    for (const item of held) {
      totals.set(item.sessionId, (totals.get(item.sessionId) ?? 0) + item.bytes.length);
    }
    held.length = 0;
    heldBytes = 0;
    const owed: OutputAck[] = [];
    for (const [sessionId, bytes] of totals) {
      if (bytes > 0) owed.push({ sessionId, bytes });
    }
    return owed;
  }

  return {
    /** Painted-but-unacked bytes plus bytes still held for a future emulator. */
    pending(): number {
      let total = heldBytes;
      for (const bytes of pending.values()) total += bytes;
      return total;
    },
    accept(bytes: Uint8Array, sessionId: string, view: OutputView): CreditDecision {
      if (bytes.length === 0) return { action: "ack", sessionId, bytes: 0 };
      if (view.disposed) return { action: "ack", sessionId, bytes: bytes.length };
      if (!view.terminal) {
        if (bytes.length > OUTPUT_CREDIT_WINDOW || heldBytes + bytes.length > OUTPUT_CREDIT_WINDOW) {
          const owed = snapshot();
          const row = owed.find((item) => item.sessionId === sessionId);
          if (row) row.bytes += bytes.length;
          else owed.push({ sessionId, bytes: bytes.length });
          return { action: "overflow", owed };
        }
        held.push({ sessionId, bytes });
        heldBytes += bytes.length;
        return { action: "held" };
      }
      return { action: "paint", token: { sessionId, bytes, release: track(sessionId, bytes.length) } };
    },
    /** Hand held bytes to the emulator. Empty when nothing was waiting. */
    flush(): PaintToken[] {
      const items = held.splice(0, held.length);
      heldBytes = 0;
      return items.map((item) => ({
        sessionId: item.sessionId,
        bytes: item.bytes,
        release: track(item.sessionId, item.bytes.length),
      }));
    },
    releaseAll(): OutputAck[] {
      return snapshot();
    },
  };
}

export type OutputPlan =
  | { action: "paint"; token: PaintToken }
  | { action: "ack"; bytes: number; failure: string | null }
  | { action: "held" }
  | { action: "overflow"; owed: OutputAck[]; failure: string };

/**
 * Decide what one output message does to the credit window.
 *
 * Rust reserved exactly `bytes.length` for this message, so that is what is
 * owed whatever becomes of it. A message longer than a read can make is not
 * painted: it is repaid in full and reported. Repaying is what keeps one bad
 * message from holding the reader's window shut until its stall timeout; it
 * was previously dropped with its credit still outstanding.
 */
export function planTerminalOutput(
  credit: ReturnType<typeof createOutputCredit>,
  bytes: Uint8Array,
  sessionId: string,
  view: OutputView,
): OutputPlan {
  if (bytes.length > MAX_TERMINAL_OUTPUT_CHUNK) {
    return { action: "ack", bytes: bytes.length, failure: OVERSIZE };
  }
  const decision = credit.accept(bytes, sessionId, view);
  if (decision.action === "paint") return { action: "paint", token: decision.token };
  if (decision.action === "ack") return { action: "ack", bytes: decision.bytes, failure: null };
  if (decision.action === "held") return { action: "held" };
  return { action: "overflow", owed: decision.owed, failure: "Terminal output was dropped: the view was not open" };
}

/**
 * Owed bytes at which acknowledgements are sent at once rather than at the
 * next frame. A quarter of the window: whatever is being coalesced is never
 * more than this, so the reader always has at least three quarters of
 * `OutputFlow`'s window free and never waits on a frame that has not come.
 */
export const ACK_FLUSH_THRESHOLD = OUTPUT_CREDIT_WINDOW / 4;

/**
 * Upper bound on how long owed credit waits when no frame comes: a hidden
 * window does not run animation frames, and a backgrounded terminal still
 * paints (xterm's write callbacks are not frame-driven).
 */
export const ACK_FLUSH_BACKSTOP_MS = 50;

/** Runs `flush` later; returns a cancel. */
export type AckScheduler = (flush: () => void) => () => void;

/** The next animation frame, or the backstop timer, whichever comes first. */
export const frameAckScheduler: AckScheduler = (flush) => {
  const raf = typeof globalThis.requestAnimationFrame === "function" ? globalThis.requestAnimationFrame : null;
  const frame = raf ? raf(flush) : null;
  const timer = setTimeout(flush, ACK_FLUSH_BACKSTOP_MS);
  return () => {
    if (frame !== null) globalThis.cancelAnimationFrame?.(frame);
    clearTimeout(timer);
  };
};

/** Maximum retry attempts after an initial transient ack failure. */
export const ACK_RETRY_MAX_ATTEMPTS = 4;

/** Initial backoff delay (ms) before retrying a transiently failed ack. */
export const ACK_RETRY_BASE_MS = 100;

/** Upper bound (ms) on exponential backoff between ack retry attempts. */
export const ACK_RETRY_MAX_MS = 1_000;

const INVALID_ACK_MARKER = "Invalid terminal output acknowledgement";

/** Runs `retry` after `delayMs`; returns a cancel. */
export type AckRetryScheduler = (retry: () => void, delayMs: number) => () => void;

/** Default retry scheduler backed by `setTimeout`. */
export const timerAckRetryScheduler: AckRetryScheduler = (retry, delayMs) => {
  const timer = setTimeout(retry, delayMs);
  return () => clearTimeout(timer);
};

export interface AckCoalescerOptions {
  /** Called when an ack fails permanently (non-retryable or retries exhausted). */
  onError?: (sessionId: string, error: unknown) => void;
  /** Whether a rejection is transient and worth retrying. */
  shouldRetry?: (error: unknown) => boolean;
  /** Maximum retry attempts after the first failure. Defaults to `ACK_RETRY_MAX_ATTEMPTS`. */
  maxRetries?: number;
  /** Initial retry backoff in ms. Defaults to `ACK_RETRY_BASE_MS`. */
  baseRetryDelayMs?: number;
  /** Maximum retry backoff in ms. Defaults to `ACK_RETRY_MAX_MS`. */
  maxRetryDelayMs?: number;
  /** Schedules a delayed retry; returns a cancel function. */
  scheduleRetry?: AckRetryScheduler;
}

function defaultShouldRetryAck(error: unknown): boolean {
  return !String(error).includes(INVALID_ACK_MARKER);
}

interface SessionRetryState {
  gen: number;
  inFlight: number;
  attempts: number;
  retryCancel: (() => void) | null;
}

/**
 * Coalesces `cmd_terminal_ack` calls.
 *
 * Every painted chunk (at most `MAX_TERMINAL_OUTPUT_CHUNK`) used to be
 * acknowledged with its own IPC call. `OutputFlow::acknowledge` accepts any total up to what it
 * has reserved, and the sum of released credit is by construction never more
 * than that, so one call per session per frame carries the same credit.
 * Owed credit is sent at once when any session reaches
 * `ACK_FLUSH_THRESHOLD`, and `flush()` sends everything synchronously — the
 * view's teardown calls it so no credit is left behind with the view.
 *
 * When `send` returns a Promise and rejects transiently, the owed bytes are
 * re-queued with bounded exponential backoff. `sessionIsGone` errors stay
 * silent, invalid-credit rejections are reported immediately via `onError`,
 * and `drop()` cancels pending retries when a session exits or detaches.
 */
export function createAckCoalescer(
  send: (sessionId: string, bytes: number) => void | Promise<unknown>,
  schedule: AckScheduler = frameAckScheduler,
  options: AckCoalescerOptions = {},
) {
  const maxRetries = Math.max(0, options.maxRetries ?? ACK_RETRY_MAX_ATTEMPTS);
  const baseRetryDelayMs = Math.max(1, options.baseRetryDelayMs ?? ACK_RETRY_BASE_MS);
  const maxRetryDelayMs = Math.max(baseRetryDelayMs, options.maxRetryDelayMs ?? ACK_RETRY_MAX_MS);
  const shouldRetry = options.shouldRetry ?? defaultShouldRetryAck;
  const scheduleRetry = options.scheduleRetry ?? timerAckRetryScheduler;
  const onError = options.onError;

  const owed = new Map<string, number>();
  const sessions = new Map<string, SessionRetryState>();
  let cancel: (() => void) | null = null;

  function getOrCreateState(sessionId: string): SessionRetryState {
    let state = sessions.get(sessionId);
    if (!state) {
      state = { gen: 0, inFlight: 0, attempts: 0, retryCancel: null };
      sessions.set(sessionId, state);
    }
    return state;
  }

  function cleanupIfIdle(sessionId: string, state: SessionRetryState) {
    if (state.inFlight === 0 && !state.retryCancel && state.attempts === 0) {
      sessions.delete(sessionId);
    }
  }

  function cancelFrame() {
    if (cancel) {
      const stop = cancel;
      cancel = null;
      stop();
    }
  }

  function hasReadyOwed(): boolean {
    for (const sessionId of owed.keys()) {
      if (!sessions.get(sessionId)?.retryCancel) return true;
    }
    return false;
  }

  function dispatch(sessionId: string, bytes: number) {
    const result = send(sessionId, bytes);
    if (!result || typeof (result as PromiseLike<unknown>).then !== "function") return;
    const state = getOrCreateState(sessionId);
    const gen = state.gen;
    state.inFlight += 1;
    void Promise.resolve(result).then(
      () => {
        state.inFlight -= 1;
        if (state.gen === gen) state.attempts = 0;
        cleanupIfIdle(sessionId, state);
      },
      (error: unknown) => {
        state.inFlight -= 1;
        if (state.gen !== gen) {
          cleanupIfIdle(sessionId, state);
          return;
        }
        if (sessionIsGone(error)) {
          drop(sessionId);
          return;
        }
        if (shouldRetry(error) && (state.retryCancel !== null || state.attempts < maxRetries)) {
          owed.set(sessionId, (owed.get(sessionId) ?? 0) + bytes);
          if (!state.retryCancel) {
            state.attempts += 1;
            const delay = Math.min(maxRetryDelayMs, baseRetryDelayMs * 2 ** (state.attempts - 1));
            state.retryCancel = scheduleRetry(() => {
              state.retryCancel = null;
              flushSession(sessionId);
            }, delay);
          }
          return;
        }
        state.attempts = 0;
        cleanupIfIdle(sessionId, state);
        onError?.(sessionId, error);
      },
    );
  }

  function flushSession(sessionId: string) {
    const bytes = owed.get(sessionId);
    if (bytes === undefined || !(bytes > 0)) {
      const state = sessions.get(sessionId);
      if (state) cleanupIfIdle(sessionId, state);
      return;
    }
    owed.delete(sessionId);
    if (!hasReadyOwed()) cancelFrame();
    dispatch(sessionId, bytes);
  }

  function flushReady() {
    cancelFrame();
    if (owed.size === 0) return;
    const rows: Array<[string, number]> = [];
    for (const [sessionId, bytes] of owed) {
      if (!sessions.get(sessionId)?.retryCancel) rows.push([sessionId, bytes]);
    }
    for (const [sessionId] of rows) owed.delete(sessionId);
    for (const [sessionId, bytes] of rows) dispatch(sessionId, bytes);
  }

  function flush() {
    cancelFrame();
    for (const state of sessions.values()) {
      if (state.retryCancel) {
        const stop = state.retryCancel;
        state.retryCancel = null;
        stop();
      }
    }
    if (owed.size === 0) return;
    const rows = [...owed];
    owed.clear();
    for (const [sessionId, bytes] of rows) dispatch(sessionId, bytes);
  }

  function drop(sessionId?: string) {
    if (sessionId !== undefined) {
      owed.delete(sessionId);
      const state = sessions.get(sessionId);
      if (state) {
        state.gen += 1;
        state.attempts = 0;
        if (state.retryCancel) {
          const stop = state.retryCancel;
          state.retryCancel = null;
          stop();
        }
        cleanupIfIdle(sessionId, state);
      }
      if (!hasReadyOwed()) cancelFrame();
      return;
    }
    cancelFrame();
    owed.clear();
    for (const [sid, state] of [...sessions]) {
      state.gen += 1;
      state.attempts = 0;
      if (state.retryCancel) {
        const stop = state.retryCancel;
        state.retryCancel = null;
        stop();
      }
      cleanupIfIdle(sid, state);
    }
  }

  return {
    /** Owe `bytes` to `sessionId`. Zero and negative counts are ignored. */
    add(sessionId: string, bytes: number) {
      if (!(bytes > 0)) return;
      const total = (owed.get(sessionId) ?? 0) + bytes;
      owed.set(sessionId, total);
      if (sessions.get(sessionId)?.retryCancel) return;
      if (total >= ACK_FLUSH_THRESHOLD) flushReady();
      else if (!cancel) cancel = schedule(flushReady);
    },
    /** Send everything owed now. */
    flush,
    /** Drop pending owed bytes and retry timers for `sessionId` (or all sessions). */
    drop,
    /** Bytes owed and not yet sent. */
    owed(): number {
      let total = 0;
      for (const bytes of owed.values()) total += bytes;
      return total;
    },
  };
}
