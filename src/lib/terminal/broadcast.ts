/**
 * User-intent broadcast routing, zoom pause/resume state derivation, and
 * loop-safe target payload delivery for split terminal groups.
 *
 * Broadcast must never tap raw terminal protocol streams blindly: xterm's
 * `onData` carries both user typing and parser-generated terminal replies
 * (DSR, DA, XTVERSION, OSC color queries, kitty keyboard probes, focus/mouse
 * reports), and `onBinary` carries raw binary mouse reports. This module
 * separates:
 *
 * 1. **State derivation (`deriveBroadcastState`)**: distinguishes user intent
 *    (`requested`) from effective active broadcast (`active`), pausing
 *    automatically when a pane is zoomed and resuming cleanly on unzoom.
 * 2. **Source correlation (`createBroadcastInputGate`)**: correlates `onData`
 *    emissions with synchronous user input hooks (keyboard, IME composition,
 *    and programmatic prompt/text insertion) while suppressing target paste
 *    delivery and parser-generated replies so zero automated replies or
 *    recursive loops can cross panes.
 * 3. **Typed target delivery (`deliverBroadcastPayload`)**: routes typed
 *    `keys` vs `paste` payloads so every target pane strips injected paste
 *    markers and applies its own `bracketedPasteMode` rules.
 */
import { stripPasteMarkers } from "./pasteGuard";
import { leafPaneIds, visiblePaneIds, type SplitNode } from "./splitTree";

export type BroadcastPayload =
  | { kind: "keys"; data: string }
  | { kind: "paste"; text: string };

export interface BroadcastStateInput {
  /** User's requested broadcast preference (persists across zoom/unzoom). */
  requested: boolean;
  splitRoot: SplitNode | null;
  activeId: string | null;
  zoomedPaneId: string | null;
  /** Returns true when `paneId` is an eligible terminal pane (not file/browser). */
  isEligibleTerminal: (paneId: string) => boolean;
}

export interface BroadcastState {
  /** All eligible terminal panes in the split group (ignoring zoom). */
  eligibleIds: string[];
  /** Currently visible eligible terminal panes via `visiblePaneIds`. */
  visibleEligibleIds: string[];
  /** Whether the split group has enough eligible terminal panes to request broadcast. */
  canRequest: boolean;
  /** True when broadcast is requested but paused because a pane is zoomed. */
  pausedByZoom: boolean;
  /** True when keystrokes and pastes actively fan out to sibling panes. */
  active: boolean;
  /** Active target pane IDs (empty whenever broadcast is inactive or paused). */
  targets: string[];
}

/**
 * Derives effective broadcast state from user intent and split/zoom geometry.
 * Active broadcast requires an open split group, no zoomed pane, and at least
 * two visible eligible terminal panes.
 */
export function deriveBroadcastState(input: BroadcastStateInput): BroadcastState {
  const { requested, splitRoot, activeId, zoomedPaneId, isEligibleTerminal } = input;
  const eligibleIds = splitRoot
    ? leafPaneIds(splitRoot).filter(isEligibleTerminal)
    : [];
  const visibleEligibleIds = splitRoot
    ? visiblePaneIds(splitRoot, activeId, zoomedPaneId).filter(isEligibleTerminal)
    : [];
  const canRequest = splitRoot !== null && eligibleIds.length >= 2;
  const pausedByZoom = requested && canRequest && zoomedPaneId !== null;
  const active =
    requested &&
    splitRoot !== null &&
    zoomedPaneId === null &&
    visibleEligibleIds.length >= 2;
  return {
    eligibleIds,
    visibleEligibleIds,
    canRequest,
    pausedByZoom,
    active,
    targets: active ? visibleEligibleIds : [],
  };
}

export interface BroadcastInputGate {
  /**
   * Arms a synchronous user-input window for the current DOM event dispatch
   * (`keydown`, `keypress`, `beforeinput`, `input`), auto-disarming on the
   * microtask boundary so asynchronous parser replies can never match it.
   */
  armSync(): void;
  /** Immediately disarms the synchronous window (e.g. when a chord is consumed). */
  disarmSync(): void;
  /**
   * Arms a one-shot macrotask window for xterm's deferred IME/dead-key
   * `setTimeout(..., 0)` delivery (`compositionend` and `keyCode === 229`).
   * Expires strictly after xterm's own `setTimeout(..., 0)` via
   * `queueMicrotask(() => setTimeout(..., 0))`.
   */
  armAsyncComposition(): void;
  /**
   * Runs a synchronous programmatic user-input write (such as `term.input`
   * from `insertChecked`, `submitPrompt`, or `eraseGuard`) with broadcast
   * correlation enabled.
   */
  withUserInput<T>(fn: () => T): T;
  /**
   * Runs a synchronous operation whose `onData` emissions must never be
   * broadcast (e.g. source `term.paste`, target broadcast paste delivery, or
   * parser-driven `created.input(reply, false)`).
   */
  runSuppressed<T>(fn: () => T): T;
  /**
   * Called from `created.onData(data)`. Returns true only when `data` is
   * correlated with an active user-input hook and not suppressed.
   */
  consumeForData(data: string): boolean;
  /** Clears pending timers when the terminal session unmounts. */
  dispose(): void;
}

/**
 * Creates a per-session gate that distinguishes user-initiated `onData`
 * emissions from automated terminal replies and suppressed paste writes.
 */
export function createBroadcastInputGate(): BroadcastInputGate {
  let syncArmed = false;
  let syncGen = 0;
  let asyncCompositionArmed = false;
  let asyncCompositionGen = 0;
  let directUserDepth = 0;
  let suppressedDepth = 0;
  let disposed = false;
  const timers = new Set<ReturnType<typeof setTimeout>>();

  const disarmSync = () => {
    syncGen += 1;
    syncArmed = false;
  };

  return {
    armSync() {
      if (disposed) return;
      syncGen += 1;
      const gen = syncGen;
      syncArmed = true;
      queueMicrotask(() => {
        if (syncGen === gen) syncArmed = false;
      });
    },

    disarmSync,

    armAsyncComposition() {
      if (disposed) return;
      asyncCompositionGen += 1;
      const gen = asyncCompositionGen;
      asyncCompositionArmed = true;
      // Scheduled from a microtask so our expiry macrotask is queued strictly
      // after xterm's own `setTimeout(..., 0)` registered during the DOM event.
      queueMicrotask(() => {
        if (disposed || asyncCompositionGen !== gen) return;
        const timer = setTimeout(() => {
          timers.delete(timer);
          if (asyncCompositionGen === gen) asyncCompositionArmed = false;
        }, 0);
        timers.add(timer);
      });
    },

    withUserInput<T>(fn: () => T): T {
      directUserDepth += 1;
      try {
        return fn();
      } finally {
        directUserDepth -= 1;
      }
    },

    runSuppressed<T>(fn: () => T): T {
      suppressedDepth += 1;
      try {
        return fn();
      } finally {
        suppressedDepth -= 1;
      }
    },

    consumeForData(data: string): boolean {
      if (disposed || !data || suppressedDepth > 0) return false;
      if (directUserDepth > 0 || syncArmed) return true;
      if (asyncCompositionArmed) {
        // IME / dead-key composition never emits ESC control replies; reject
        // ESC sequences during the brief macrotask window so a coincidental
        // parser reply cannot slip through.
        if (data.includes("\x1b")) return false;
        asyncCompositionArmed = false;
        return true;
      }
      return false;
    },

    dispose() {
      disposed = true;
      syncArmed = false;
      asyncCompositionArmed = false;
      for (const timer of timers) clearTimeout(timer);
      timers.clear();
    },
  };
}

export interface BroadcastDeliveryTarget {
  /** Whether the target xterm currently has bracketed paste mode enabled. */
  bracketedPasteMode: boolean;
  /** Writes raw bytes directly to the target PTY (`lifecycle.write`). */
  writeRaw: (data: string) => void;
  /**
   * Delivers cleaned paste text through the target's `term.paste` (must be
   * wrapped in `runSuppressed` by the caller so `onData` never re-broadcasts).
   */
  pasteBracketed: (text: string) => void;
}

/**
 * Delivers a typed `BroadcastPayload` to a target terminal session:
 * - `{ kind: "keys", data }` writes raw bytes directly to the PTY.
 * - `{ kind: "paste", text }` strips any embedded bracketed-paste markers and
 *   uses `pasteBracketed` when the target is in bracketed-paste mode, or
 *   `writeRaw` when unbracketed.
 */
export function deliverBroadcastPayload(
  payload: BroadcastPayload,
  target: BroadcastDeliveryTarget,
): boolean {
  if (payload.kind === "keys") {
    if (!payload.data) return false;
    target.writeRaw(payload.data);
    return true;
  }
  const clean = stripPasteMarkers(payload.text);
  if (!clean) return false;
  if (target.bracketedPasteMode) {
    target.pasteBracketed(clean);
  } else {
    target.writeRaw(clean);
  }
  return true;
}
