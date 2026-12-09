/** Maximum interval (ms) between two Escape keydowns to exit terminal focus. */
export const DOUBLE_ESCAPE_WINDOW_MS = 400;

export interface FocusExitKeyEvent {
  key: string;
  shiftKey: boolean;
  ctrlKey: boolean;
  metaKey: boolean;
  altKey: boolean;
  repeat?: boolean;
  isComposing?: boolean;
}

export interface TerminalFocusExitTracker {
  /**
   * Returns `true` when the keydown should exit focus from xterm to the dock
   * toolbar instead of being forwarded to the PTY.
   *
   * - `Shift+Tab` (without Ctrl/Meta/Alt) exits immediately.
   * - Two unmodified `Escape` keydowns within `windowMs` exit on the second press;
   *   the first `Escape` returns `false` so single-Escape still reaches the PTY.
   * - Unmodified `Tab`, modified chords, IME composition, and key repeats never exit.
   */
  shouldExit(event: FocusExitKeyEvent, nowMs: number): boolean;
  /** Clears any pending single-Escape timestamp (e.g. when focus leaves the terminal). */
  reset(): void;
}

export function createTerminalFocusExitTracker(
  windowMs: number = DOUBLE_ESCAPE_WINDOW_MS,
): TerminalFocusExitTracker {
  let lastEscapeAt = -Infinity;

  return {
    shouldExit(event: FocusExitKeyEvent, nowMs: number): boolean {
      if (event.isComposing) {
        lastEscapeAt = -Infinity;
        return false;
      }

      const hasOtherModifiers = event.ctrlKey || event.metaKey || event.altKey;

      if (event.key === "Tab" && event.shiftKey && !hasOtherModifiers) {
        lastEscapeAt = -Infinity;
        return true;
      }

      if (event.key === "Escape" && !event.shiftKey && !hasOtherModifiers) {
        if (event.repeat) return false;
        if (nowMs - lastEscapeAt <= windowMs) {
          lastEscapeAt = -Infinity;
          return true;
        }
        lastEscapeAt = nowMs;
        return false;
      }

      lastEscapeAt = -Infinity;
      return false;
    },

    reset(): void {
      lastEscapeAt = -Infinity;
    },
  };
}
