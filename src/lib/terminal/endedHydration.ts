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
 *    `unavailable`, or `failed` (or when no `nativeSessionId` exists), fall
 *    back to `endedTail(id)` if present, or leave the kept viewport untouched.
 *
 * Every asynchronous hydration carries a monotonic generation token so rapid
 * tab switches, unmounts, restarts, or resumes never write stale bytes into a
 * hidden or restarted session.
 */

import { endedTail, forgetEndedTail } from "./endedBuffer";
import {
  readSavedTranscript,
  transcriptNotices,
  type FoundTranscript,
  type SavedTranscript,
  type TranscriptReadOptions,
} from "./savedTranscript";
import { scrollbackSnapshots, type ScrollbackSnapshots } from "./scrollbackSnapshot";

/** The xterm surface needed to reset and replay restored scrollback. */
export interface HydrationTerminal {
  reset(): void;
  write(data: string, callback?: () => void): void;
  writeln(data: string, callback?: () => void): void;
}

export interface EndedHydratorDeps {
  readonly readTranscript?: (
    sessionId: string,
    options: TranscriptReadOptions,
  ) => Promise<SavedTranscript>;
  readonly snapshots?: Pick<ScrollbackSnapshots, "take" | "forget">;
  readonly getEndedTail?: (id: string) => string | undefined;
  readonly forgetEndedTail?: (id: string) => void;
  readonly onWarning?: (message: string) => void;
}

export interface EndedHydrationRequest {
  readonly tabId: string;
  readonly term: HydrationTerminal;
  readonly sessionId: string;
  readonly runId: string | null;
  readonly exitBanner: string | null;
  /** Optional pre-taken visual ANSI snapshot; when omitted, `snapshots.take(tabId)` is checked. */
  readonly visualSnapshot?: string | null;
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
  /** True while an asynchronous host transcript read or queued replay write is still pending. */
  isHydrating(): boolean;
  /**
   * True while historical scrollback bytes are queued in xterm's parser.
   * Side-effectful OSC handlers (clipboard OSC 52, status OSC 7501, etc.)
   * must ignore sequences while this returns true.
   */
  isReplaying(): boolean;
  /**
   * True when xterm holds complete scrollback (the initial ended buffer, a
   * restored snapshot, or a restored host transcript) and is safe to capture
   * into `scrollbackSnapshots` / `endedBuffer` on hide. False after a fallback
   * (`tail` or `kept`) so transient failures do not permanently cache partial
   * scrollback over the host transcript.
   */
  hasCompleteScrollback(): boolean;
  /** Cancels any in-flight asynchronous hydration without touching caches. */
  invalidate(): void;
  /**
   * Cancels any in-flight hydration, resets replay/completeness state, and
   * clears both in-memory caches for `tabId` when a session restarts or resumes
   * so stale output cannot bleed into the new run.
   */
  clearForRestart(tabId: string): void;
  /**
   * Restores ended scrollback using the synchronous visual snapshot if cached,
   * otherwise asynchronously from `readSavedTranscript` with `endedTail` fallback.
   */
  restore(request: EndedHydrationRequest): Promise<EndedHydrationResult>;
}

interface ReplayChunk {
  readonly kind: "write" | "writeln";
  readonly data: string;
}

/** Formats the dim session-closed line written to xterm when a process exits. */
export function formatSessionClosedBanner(why: string): string {
  return `[session closed — ${why}]`;
}

function hasExitBanner(text: string, banner: string): boolean {
  return text.includes(banner);
}

function isUsableTranscript(
  saved: FoundTranscript,
  expectedRunId: string | null,
  onWarning: (message: string) => void,
): boolean {
  // An ended tab cannot match a still-live session on the host (terminal ID was reused).
  if (saved.live) return false;
  // An unlinked tab must not display a transcript recorded for a task-owned run.
  if (expectedRunId === null && saved.runId !== null) return false;
  // Never wipe the kept viewport with an empty transcript.
  if (!saved.text) return false;
  // A recording error or unsettled write means the end of the transcript may be
  // missing; preserve the kept viewport / tail rather than replacing newer output.
  if (saved.recordingError !== null) {
    onWarning(`[terminal] ended scrollback transcript incomplete: ${saved.recordingError}`);
    return false;
  }
  if (!saved.settled) return false;
  return true;
}

function buildTranscriptNotices(saved: FoundTranscript): string[] {
  const notices = transcriptNotices(saved);
  if (saved.truncated && notices.length === 0) {
    notices.push("Earlier output is not shown in the saved transcript.");
  }
  return notices;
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
  const onWarning = deps.onWarning ?? ((message: string) => { console.warn(message); });

  let generation = 0;
  let inFlight = false;
  let pendingReplayWrites = 0;
  let complete = true;

  function writeReplay(
    term: HydrationTerminal,
    chunks: readonly ReplayChunk[],
    gen: number,
    markCompleteOnFinish: boolean,
  ): Promise<void> {
    term.reset();
    if (chunks.length === 0) {
      if (gen === generation) {
        inFlight = false;
        if (markCompleteOnFinish) complete = true;
      }
      return Promise.resolve();
    }
    inFlight = true;
    pendingReplayWrites += 1;
    return new Promise<void>((resolve) => {
      let settled = false;
      const finish = () => {
        if (settled) return;
        settled = true;
        pendingReplayWrites = Math.max(0, pendingReplayWrites - 1);
        if (gen === generation) {
          inFlight = false;
          if (markCompleteOnFinish) complete = true;
        }
        resolve();
      };
      for (let i = 0; i < chunks.length; i += 1) {
        const chunk = chunks[i];
        const cb = i === chunks.length - 1 ? finish : undefined;
        if (chunk.kind === "writeln") term.writeln(chunk.data, cb);
        else term.write(chunk.data, cb);
      }
    });
  }

  function applyTailFallback(
    tabId: string,
    term: HydrationTerminal,
    gen: number,
  ): Promise<EndedHydrationResult> {
    const tail = getTail(tabId);
    if (tail) {
      // convertEol is off, and retainedOutput joins lines with a bare \n.
      return writeReplay(
        term,
        [{ kind: "write", data: tail.replace(/\r?\n/g, "\r\n") }],
        gen,
        false,
      ).then(() => ({ kind: "tail" }));
    }
    if (gen === generation) inFlight = false;
    return Promise.resolve({ kind: "kept" });
  }

  return {
    isHydrating(): boolean {
      return inFlight;
    },

    isReplaying(): boolean {
      return pendingReplayWrites > 0;
    },

    hasCompleteScrollback(): boolean {
      return complete;
    },

    invalidate(): void {
      generation += 1;
      inFlight = false;
    },

    clearForRestart(tabId: string): void {
      generation += 1;
      inFlight = false;
      pendingReplayWrites = 0;
      complete = true;
      snapshots.forget(tabId);
      forgetTail(tabId);
    },

    restore(request: EndedHydrationRequest): Promise<EndedHydrationResult> {
      const gen = ++generation;
      inFlight = false;
      complete = false;

      const visual = request.visualSnapshot !== undefined ? request.visualSnapshot : snapshots.take(request.tabId);
      if (visual) {
        return writeReplay(request.term, [{ kind: "write", data: visual }], gen, true).then(
          () => ({ kind: "snapshot" }),
        );
      }

      if (!request.sessionId) {
        return applyTailFallback(request.tabId, request.term, gen);
      }

      inFlight = true;
      const options: TranscriptReadOptions = request.runId ? { runId: request.runId } : {};
      return readTranscript(request.sessionId, options).then(
        (saved): Promise<EndedHydrationResult> | EndedHydrationResult => {
          if (gen !== generation || !request.isActive()) {
            if (gen === generation) inFlight = false;
            return { kind: "aborted" };
          }
          if (saved.kind === "found") {
            if (!isUsableTranscript(saved, request.runId, onWarning)) {
              return applyTailFallback(request.tabId, request.term, gen);
            }
            const chunks: ReplayChunk[] = [];
            for (const notice of buildTranscriptNotices(saved)) {
              chunks.push({ kind: "writeln", data: `\u001b[2m[${notice}]\u001b[0m` });
            }
            chunks.push({ kind: "write", data: saved.text });
            if (request.exitBanner && !hasExitBanner(saved.text, request.exitBanner)) {
              chunks.push({ kind: "writeln", data: `\r\n\u001b[2m${request.exitBanner}\u001b[0m` });
            }
            return writeReplay(request.term, chunks, gen, true).then(() => ({ kind: "transcript" }));
          }
          if (saved.kind === "failed" || saved.kind === "unreadable") {
            onWarning(`[terminal] ended scrollback hydration ${saved.kind}: ${saved.reason}`);
          }
          return applyTailFallback(request.tabId, request.term, gen);
        },
        (error: unknown): Promise<EndedHydrationResult> | EndedHydrationResult => {
          if (gen !== generation || !request.isActive()) {
            if (gen === generation) inFlight = false;
            return { kind: "aborted" };
          }
          const detail = error instanceof Error ? error.message : String(error);
          onWarning(`[terminal] ended scrollback hydration failed: ${detail}`);
          return applyTailFallback(request.tabId, request.term, gen);
        },
      );
    },
  };
}
