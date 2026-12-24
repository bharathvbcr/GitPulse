// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Two-tier scrollback restoration for ended terminal tabs returning on screen.
 *
 * Off-screen ended tabs trim their xterm scrollback rows to bound renderer
 * memory (`endedBuffer.ts`), keeping only the last viewport screen. Returning
 * to an ended tab restores the full scrollback without duplicating that screen:
 *
 * 1. Synchronous in-memory ANSI snapshot (`scrollbackSnapshots`): immediate
 *    reset-and-replay with full SGR formatting and no IPC latency.
 * 2. Asynchronous host transcript (`readSavedTranscript`): when the bounded
 *    32-entry in-memory cache has evicted the tab's snapshot, ask the terminal
 *    host for the saved disk transcript, reset xterm, write the ANSI output,
 *    and append the session closed banner if absent.
 * 3. Fallback: when the host read returns `missing`, `unreadable`, `reused`,
 *    `unavailable`, or `failed`, or a transcript that cannot be trusted to be
 *    this session's whole output (still marked live, not fully written,
 *    recording stopped short, output dropped by the host, or cut with no
 *    whole line near its start), or
 *    when no `nativeSessionId` exists, fall
 *    back to `endedTail(id)` if present, or leave the kept viewport untouched.
 *
 * The snapshot and the tail are taken when the tab goes off screen, and xterm
 * reads what it is given later, on a timer. `afterPendingWrites` is how the
 * caller waits for that: a capture made before the last output and the
 * session-closed line were read would replay without them. The line is also
 * appended on every path when the replayed text does not hold it.
 *
 * Every asynchronous hydration carries a monotonic generation token so rapid
 * tab switches, unmounts, restarts, or resumes never write stale bytes into a
 * hidden or restarted session.
 *
 * Every replay is old output, and the terminal cannot tell. The caller is
 * told when one begins and ends (`onReplay`) so that what the output asked
 * for back then (an OSC 52 clipboard write, a frame probe, a cursor report)
 * is not done again now. A replay also resets the terminal, which disposes
 * every marker in it; the caller is told first (`onReset`) so that nothing it
 * holds is left pointing at one. A snapshot or a tail carries no OSC 133
 * marks, so command blocks and their decorations come back only from a host
 * transcript, which carries the marks the shell printed.
 */

import { endedTail, forgetEndedTail } from "./endedBuffer";
import { readSavedTranscript, type FoundTranscript, type SavedTranscript, type TranscriptReadOptions } from "./savedTranscript";
import { scrollbackSnapshots, type ScrollbackSnapshots } from "./scrollbackSnapshot";

/** The xterm surface needed to reset and replay restored scrollback. */
export interface HydrationTerminal {
  reset(): void;
  /** `parsed` runs once `data` has been read, in the order the writes were made. */
  write(data: string, parsed?: () => void): void;
  writeln(data: string): void;
}

export interface EndedHydratorDeps {
  readonly readTranscript?: (
    sessionId: string,
    options: TranscriptReadOptions,
  ) => Promise<SavedTranscript>;
  readonly snapshots?: Pick<ScrollbackSnapshots, "take" | "forget">;
  readonly getEndedTail?: (id: string) => string | undefined;
  readonly forgetEndedTail?: (id: string) => void;
}

export interface EndedHydrationRequest {
  readonly tabId: string;
  readonly term: HydrationTerminal;
  readonly sessionId: string;
  readonly runId: string | null;
  readonly exitBanner: string | null;
  /**
   * Live guard evaluated immediately before applying an asynchronous result.
   * Must return false if the session was disposed, restarted/resumed (`!exited`),
   * hidden (`!onscreen`), or rebound to a different terminal/session.
   */
  readonly isActive: () => boolean;
  /**
   * Runs immediately before the terminal is reset for a replay. The reset
   * disposes the terminal's markers, so whatever the caller keeps against
   * them (command blocks, decorations, a search) is cleared here.
   */
  readonly onReset?: () => void;
  /**
   * `true` once the terminal starts reading replayed output and `false` once
   * it has read all of it. Between the two, side effects the output asks for
   * are stale and must be ignored.
   */
  readonly onReplay?: (replaying: boolean) => void;
}

export type EndedHydrationResult =
  | { readonly kind: "snapshot" }
  | { readonly kind: "transcript" }
  | { readonly kind: "tail" }
  | { readonly kind: "kept" }
  | { readonly kind: "aborted" };

export interface EndedHydrator {
  /** True while an asynchronous host transcript read is still pending. */
  isHydrating(): boolean;
  /** Cancels any in-flight asynchronous hydration without touching caches. */
  invalidate(): void;
  /**
   * Cancels any in-flight hydration and clears both in-memory caches for `tabId`
   * when a session restarts or resumes so stale output cannot bleed into the new run.
   */
  clearForRestart(tabId: string): void;
  /**
   * Restores ended scrollback using the synchronous visual snapshot if cached,
   * otherwise asynchronously from `readSavedTranscript` with `endedTail` fallback.
   */
  restore(request: EndedHydrationRequest): Promise<EndedHydrationResult>;
}

/** Formats the dim session-closed line written to xterm when a process exits. */
export function formatSessionClosedBanner(why: string): string {
  return `[session closed — ${why}]`;
}

const ESCAPE_SEQUENCE = /\u001b\[[0-9;:?]*[ -/]*[@-~]|\u001b\][^\u0007\u001b]*(?:\u0007|\u001b\\)/g;

/** Escape sequences and whitespace out, so a banner that wrapped or was restyled still matches. */
function flattened(text: string): string {
  return text.replace(ESCAPE_SEQUENCE, "").replace(/\s+/g, "");
}

function hasExitBanner(text: string, banner: string): boolean {
  return text.includes(banner) || flattened(text).includes(flattened(banner));
}

/**
 * Runs `run` once the terminal has read everything written to it so far.
 * xterm queues its writes and reads them on a timer, so the buffer read in
 * the same task as a write does not hold that write yet.
 */
export function afterPendingWrites(term: Pick<HydrationTerminal, "write">, run: () => void): void {
  term.write("", run);
}

/** How far into a cut transcript its first whole line may start. */
export const MAX_PARTIAL_LINE_CHARS = 4096;

/**
 * The saved bytes as they can be replayed. A read cut to its byte bound, or a
 * transcript rotated on disk, can start in the middle of a line or of an
 * escape sequence, which xterm would print as stray characters; the replay
 * starts at the first whole line instead. Output that moves the cursor rather
 * than feeding lines can have its first newline far in, and starting there
 * would throw most of it away: that is `null`, and the caller keeps what it has.
 */
function replayable(saved: FoundTranscript): string | null {
  if (!saved.truncated && !saved.clipped && !saved.rotated) return saved.text;
  const newline = saved.text.indexOf("\n");
  if (newline < 0 || newline >= MAX_PARTIAL_LINE_CHARS) return null;
  return saved.text.slice(newline + 1);
}

/**
 * True when the saved output can stand in for the screen. Not when the
 * session is marked running (an ended tab's is not, so a later session holds
 * the terminal id), when the host had not written everything yet, when the
 * recording stopped short, or when the host dropped output it could not keep
 * up with (a gap marked in the text, or bytes no marker accounts for): each
 * can be less than the screen already kept. A gap falls anywhere, the last
 * screen included, and a recording that failed is not the only one with
 * holes in it: an overflowing queue records a gap and carries on.
 */
function trusted(saved: FoundTranscript): boolean {
  return (
    !saved.live
    && saved.settled
    && saved.recordingError === null
    && saved.gapMarkers === 0
    && saved.unrecordedBytes === 0
  );
}

/**
 * Creates a per-tab ended-scrollback hydrator with monotonic generation
 * cancellation so late IPC responses never corrupt a hidden or restarted tab.
 */
export function createEndedHydrator(deps: EndedHydratorDeps = {}): EndedHydrator {
  const readTranscript = deps.readTranscript ?? ((sessionId, options) => readSavedTranscript(sessionId, options));
  const snapshots = deps.snapshots ?? scrollbackSnapshots;
  const getTail = deps.getEndedTail ?? endedTail;
  const forgetTail = deps.forgetEndedTail ?? forgetEndedTail;

  let generation = 0;
  let inFlight = false;

  /**
   * Replaces the screen with `text`, then `banner` when there is one. The
   * two empty writes bracket the replay: xterm reads its writes in order, so
   * the first callback runs before any replayed byte is parsed and the last
   * after all of them.
   */
  function replay(request: EndedHydrationRequest, text: string, banner: string | null = null): void {
    const { term } = request;
    request.onReset?.();
    term.reset();
    term.write("", () => request.onReplay?.(true));
    try {
      if (text) term.write(text);
      if (banner) term.writeln(`\r\n\u001b[2m${banner}\u001b[0m`);
    } finally {
      term.write("", () => request.onReplay?.(false));
    }
  }

  function missingBanner(request: EndedHydrationRequest, text: string): string | null {
    return request.exitBanner && !hasExitBanner(text, request.exitBanner) ? request.exitBanner : null;
  }

  function applyTailFallback(request: EndedHydrationRequest): EndedHydrationResult {
    const tail = getTail(request.tabId);
    if (tail) {
      // convertEol is off, and retainedOutput joins lines with a bare \n.
      replay(request, tail.replace(/\r?\n/g, "\r\n"), missingBanner(request, tail));
      return { kind: "tail" };
    }
    return { kind: "kept" };
  }

  return {
    isHydrating(): boolean {
      return inFlight;
    },

    invalidate(): void {
      generation += 1;
      inFlight = false;
    },

    clearForRestart(tabId: string): void {
      generation += 1;
      inFlight = false;
      snapshots.forget(tabId);
      forgetTail(tabId);
    },

    restore(request: EndedHydrationRequest): Promise<EndedHydrationResult> {
      const gen = ++generation;
      inFlight = false;

      const visual = snapshots.take(request.tabId);
      if (visual) {
        replay(request, visual, missingBanner(request, visual));
        return Promise.resolve({ kind: "snapshot" });
      }

      if (!request.sessionId) {
        return Promise.resolve(applyTailFallback(request));
      }

      inFlight = true;
      const options: TranscriptReadOptions = request.runId ? { runId: request.runId } : {};
      return readTranscript(request.sessionId, options).then(
        (saved): EndedHydrationResult => {
          if (gen === generation) inFlight = false;
          if (gen !== generation || !request.isActive()) {
            return { kind: "aborted" };
          }
          const text = saved.kind === "found" && trusted(saved) ? replayable(saved) : null;
          if (text !== null) {
            replay(request, text, missingBanner(request, text));
            return { kind: "transcript" };
          }
          return applyTailFallback(request);
        },
        (): EndedHydrationResult => {
          if (gen === generation) inFlight = false;
          if (gen !== generation || !request.isActive()) {
            return { kind: "aborted" };
          }
          return applyTailFallback(request);
        },
      );
    },
  };
}
