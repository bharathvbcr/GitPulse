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
 *    `unavailable`, or `failed`, or a transcript still marked live (or when
 *    no `nativeSessionId` exists), fall
 *    back to `endedTail(id)` if present, or leave the kept viewport untouched.
 *
 * Every asynchronous hydration carries a monotonic generation token so rapid
 * tab switches, unmounts, restarts, or resumes never write stale bytes into a
 * hidden or restarted session.
 */

import { endedTail, forgetEndedTail } from "./endedBuffer";
import { readSavedTranscript, type FoundTranscript, type SavedTranscript, type TranscriptReadOptions } from "./savedTranscript";
import { scrollbackSnapshots, type ScrollbackSnapshots } from "./scrollbackSnapshot";

/** The xterm surface needed to reset and replay restored scrollback. */
export interface HydrationTerminal {
  reset(): void;
  write(data: string): void;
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

function hasExitBanner(text: string, banner: string): boolean {
  return text.includes(banner);
}

/**
 * The saved bytes as they can be replayed. A read cut to its byte bound, or a
 * transcript rotated on disk, can start in the middle of a line or of an
 * escape sequence, which xterm would print as stray characters; the replay
 * starts at the first whole line instead.
 */
function replayable(saved: FoundTranscript): string {
  if (!saved.truncated && !saved.clipped && !saved.rotated) return saved.text;
  const newline = saved.text.indexOf("\n");
  return newline >= 0 ? saved.text.slice(newline + 1) : saved.text;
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

  function applyTailFallback(tabId: string, term: HydrationTerminal): EndedHydrationResult {
    const tail = getTail(tabId);
    if (tail) {
      term.reset();
      // convertEol is off, and retainedOutput joins lines with a bare \n.
      term.write(tail.replace(/\r?\n/g, "\r\n"));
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
        request.term.reset();
        request.term.write(visual);
        return Promise.resolve({ kind: "snapshot" });
      }

      if (!request.sessionId) {
        return Promise.resolve(applyTailFallback(request.tabId, request.term));
      }

      inFlight = true;
      const options: TranscriptReadOptions = request.runId ? { runId: request.runId } : {};
      return readTranscript(request.sessionId, options).then(
        (saved): EndedHydrationResult => {
          if (gen === generation) inFlight = false;
          if (gen !== generation || !request.isActive()) {
            return { kind: "aborted" };
          }
          // An ended tab's session is not running. A transcript that says it
          // is belongs to a later session holding the same terminal id.
          if (saved.kind === "found" && !saved.live) {
            const text = replayable(saved);
            request.term.reset();
            if (text) request.term.write(text);
            if (request.exitBanner && !hasExitBanner(saved.text, request.exitBanner)) {
              request.term.writeln(`\r\n\u001b[2m${request.exitBanner}\u001b[0m`);
            }
            return { kind: "transcript" };
          }
          return applyTailFallback(request.tabId, request.term);
        },
        (): EndedHydrationResult => {
          if (gen === generation) inFlight = false;
          if (gen !== generation || !request.isActive()) {
            return { kind: "aborted" };
          }
          return applyTailFallback(request.tabId, request.term);
        },
      );
    },
  };
}
