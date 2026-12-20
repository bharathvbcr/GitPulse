// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { OUTPUT_CREDIT_WINDOW } from "./outputCredit";

/**
 * Maximum bytes coalesced into a single animation-frame `term.write(...)` call.
 *
 * Sized to `OUTPUT_CREDIT_WINDOW / 4` (128 KiB), matching `SYNC_HOLD_MAX_BYTES`
 * and `ACK_FLUSH_THRESHOLD` so the sum of held sync bytes, queued frame bytes,
 * coalesced acks, and an in-flight chunk stays inside the 512 KiB PTY credit
 * window without stalling the reader.
 */
export const FRAME_WRITE_BUDGET_BYTES = OUTPUT_CREDIT_WINDOW / 4;

/**
 * Backstop delay (ms) when `requestAnimationFrame` is paused (hidden or
 * minimized window). Ensures `written` callbacks still run promptly so PTY
 * output credit is returned to the backend.
 */
export const FRAME_WRITE_BACKSTOP_MS = 16;

/**
 * Largest chunk written straight through when nothing is queued (echo of a
 * keystroke, a prompt redraw). Anything bigger, and anything arriving while a
 * frame is pending, is coalesced as before.
 */
export const LEADING_WRITE_MAX_BYTES = 4096;

/**
 * Slow lane for a pane nobody is looking at: output accumulates and is handed
 * to the emulator at this interval instead of once per animation frame.
 */
export const SLOW_LANE_INTERVAL_MS = 200;

/**
 * A session's first output is never held, whether or not its pane is on
 * screen yet: the title, working directory and prompt marks it sets there are
 * what its tab shows, and a tab that relabels itself a moment after it was
 * scrolled into view slips out of view again.
 */
export const SLOW_LANE_GRACE_MS = 5_000;

/**
 * Accumulated bytes that end a slow-lane wait early. Half the PTY credit
 * window: the host stops sending when 512 KiB are unacknowledged, so waiting
 * longer than this would throttle a chatty hidden program to the timer rate.
 */
export const SLOW_LANE_FLUSH_BYTES = OUTPUT_CREDIT_WINDOW / 2;

/** How long after a keystroke output counts as its echo (leading-edge eligible). */
export const ECHO_WINDOW_MS = 150;

export interface RafWriteQueueOptions {
  /**
   * Leading-edge write: when the queue is empty and no frame is pending, a
   * chunk of at most this many bytes goes to `write` at once instead of
   * waiting for the next frame (which cost an echo about one frame, 14-17 ms
   * at 60 Hz, measured). It then opens a cooldown frame so a burst is still
   * coalesced and `write` runs at most once per frame. 0 (default) keeps the
   * frame-only behaviour.
   */
  leadingBytes?: number;
  /**
   * Asked before each leading-edge write; false keeps the chunk for the frame.
   * The pane answers true only just after the reader typed: an echo is what
   * the frame wait costs, while a program's own redraw, which may arrive as
   * several writes, is exactly what coalescing in one frame keeps whole.
   */
  leadingWhen?: () => boolean;
  /**
   * True while the pane is not on screen. Output is then held and written at
   * `slowIntervalMs`, or at once when `slowFlushBytes` have piled up, and
   * credit is returned when the write lands, as always. The owner calls
   * `flushSync()` when the pane comes back so it shows current output.
   */
  slow?: () => boolean;
  slowIntervalMs?: number;
  slowFlushBytes?: number;
  write: (bytes: Uint8Array, written: () => void) => void;
  onError?: (error: unknown) => void;
  budgetBytes?: number;
  backstopMs?: number;
  raf?: (callback: FrameRequestCallback) => number;
  caf?: (handle: number) => void;
  setTimer?: (run: () => void, ms: number) => unknown;
  clearTimer?: (handle: unknown) => void;
}

export interface RafWriteQueue {
  /** Queue a chunk already framed outside DEC ?2026 blocks. */
  enqueue(bytes: Uint8Array, written: () => void): void;
  /** Synchronously hand all queued bytes to `write` in order (used before reset/exit). */
  flushSync(): void;
  /** Cancel pending timers and settle all queued callbacks without writing (teardown). */
  discard(): void;
}

interface QueuedChunk {
  bytes: Uint8Array;
  written: () => void;
  settled: boolean;
}

function settleChunk(chunk: QueuedChunk) {
  if (chunk.settled) return;
  chunk.settled = true;
  chunk.written();
}

function concatChunks(chunks: readonly QueuedChunk[]): Uint8Array {
  if (chunks.length === 1) return chunks[0].bytes;
  let total = 0;
  for (const chunk of chunks) total += chunk.bytes.length;
  const merged = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    merged.set(chunk.bytes, offset);
    offset += chunk.bytes.length;
  }
  return merged;
}

/**
 * Frame-budgeted write coalescer sitting between `syncFrames` and `term.write`.
 *
 * `syncFrames` guarantees every chunk handed here ends *outside* a DEC `?2026`
 * synchronized-output block. Coalescing **whole** chunks per animation frame
 * collapses 20+ IPC bursts during heavy agent output into a single `term.write`
 * without ever splitting a chunk back open inside `?2026`.
 */
export function createRafWriteQueue(options: RafWriteQueueOptions): RafWriteQueue {
  const budgetBytes = options.budgetBytes ?? FRAME_WRITE_BUDGET_BYTES;
  const backstopMs = options.backstopMs ?? FRAME_WRITE_BACKSTOP_MS;
  const leadingBytes = options.leadingBytes ?? 0;
  const leadingWhen = options.leadingWhen ?? (() => true);
  const isSlow = options.slow ?? (() => false);
  const slowIntervalMs = options.slowIntervalMs ?? SLOW_LANE_INTERVAL_MS;
  const slowFlushBytes = options.slowFlushBytes ?? SLOW_LANE_FLUSH_BYTES;
  const raf =
    options.raf ??
    (typeof globalThis.requestAnimationFrame === "function"
      ? (cb: FrameRequestCallback) => globalThis.requestAnimationFrame(cb)
      : null);
  const caf =
    options.caf ??
    (typeof globalThis.cancelAnimationFrame === "function"
      ? (handle: number) => globalThis.cancelAnimationFrame(handle)
      : null);
  const setTimer = options.setTimer ?? ((fn: () => void, ms: number) => setTimeout(fn, ms));
  const clearTimer =
    options.clearTimer ?? ((handle: unknown) => clearTimeout(handle as ReturnType<typeof setTimeout>));

  const pending: QueuedChunk[] = [];
  let totalBytes = 0;
  let frameHandle: number | null = null;
  let timerHandle: unknown = null;
  let discarded = false;
  /** A write just went out; the next frame is held open so writes stay one per frame. */
  let cooling = false;

  function cancelScheduled() {
    if (frameHandle !== null) {
      caf?.(frameHandle);
      frameHandle = null;
    }
    if (timerHandle !== null) {
      clearTimer(timerHandle);
      timerHandle = null;
    }
    cooling = false;
  }

  function writeBatch(batch: QueuedChunk[]) {
    if (batch.length === 0) return;
    const merged = concatChunks(batch);
    try {
      options.write(merged, () => {
        for (const item of batch) settleChunk(item);
      });
    } catch (error) {
      for (const item of batch) settleChunk(item);
      options.onError?.(error);
    }
  }

  function schedule() {
    if (discarded || (pending.length === 0 && !cooling)) return;
    if (frameHandle !== null || timerHandle !== null) return;
    if (isSlow()) {
      cooling = false;
      if (pending.length === 0) return;
      timerHandle = setTimer(() => {
        timerHandle = null;
        flushAll();
      }, slowIntervalMs);
      return;
    }
    if (raf) {
      frameHandle = raf(() => {
        frameHandle = null;
        if (timerHandle !== null) {
          clearTimer(timerHandle);
          timerHandle = null;
        }
        drainOneFrame();
      });
    }
    timerHandle = setTimer(() => {
      timerHandle = null;
      if (frameHandle !== null) {
        caf?.(frameHandle);
        frameHandle = null;
      }
      drainOneFrame();
    }, backstopMs);
  }

  /** Hand everything queued to `write` as one batch. */
  function flushAll() {
    if (discarded || pending.length === 0) return;
    const batch = pending.splice(0, pending.length);
    totalBytes = 0;
    writeBatch(batch);
  }

  function drainOneFrame() {
    if (discarded) return;
    if (pending.length === 0) {
      cooling = false;
      return;
    }
    const batch: QueuedChunk[] = [];
    let batchBytes = 0;
    while (pending.length > 0) {
      const head = pending[0];
      if (batch.length > 0 && batchBytes + head.bytes.length > budgetBytes) break;
      pending.shift();
      totalBytes -= head.bytes.length;
      batch.push(head);
      batchBytes += head.bytes.length;
    }
    writeBatch(batch);
    cooling = leadingBytes > 0;
    schedule();
  }

  return {
    enqueue(bytes, written) {
      if (discarded || bytes.length === 0) {
        written();
        return;
      }
      const chunk: QueuedChunk = { bytes, written, settled: false };
      if (
        leadingBytes > 0 &&
        bytes.length <= leadingBytes &&
        pending.length === 0 &&
        frameHandle === null &&
        timerHandle === null &&
        !isSlow() &&
        leadingWhen()
      ) {
        writeBatch([chunk]);
        cooling = true;
        schedule();
        return;
      }
      pending.push(chunk);
      totalBytes += bytes.length;
      if (isSlow() && totalBytes >= slowFlushBytes) {
        cancelScheduled();
        flushAll();
        return;
      }
      schedule();
    },
    flushSync() {
      cancelScheduled();
      flushAll();
    },
    discard() {
      discarded = true;
      cancelScheduled();
      const rest = pending.splice(0, pending.length);
      totalBytes = 0;
      for (const item of rest) settleChunk(item);
    },
  };
}
