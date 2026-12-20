// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * A pane that was following its output keeps following it through its show.
 *
 * xterm's DOM viewport lags the buffer by a few rows while a pane is hidden:
 * its scroll position is set from a frame that has since moved on. When the
 * pane is shown while output is still being written (a restored tab whose
 * replay ring is still draining is the case that was measured), the viewport
 * reports that stale position as a scroll, the buffer counts it as the reader
 * scrolling back (`BufferService.scrollLines`, `isUserScrolling`), and from
 * then on output no longer moves the view: the screen shows the replay a line
 * or two short and never follows the program.
 *
 * A scroll that leaves the tail inside a short window after a show, with no
 * wheel, pointer, touch or key from the reader since, is not the reader's.
 * This decides that; the owner puts the view back.
 */

/** How long after a show an unprompted scroll away from the tail is still the viewport settling. */
export const REVEAL_PIN_MS = 800;

export interface RevealPin {
  /** A pane is being shown: pin it when it was following its output. */
  arm(followingTail: boolean): void;
  /** The reader did something with the view: nothing after this is the viewport's doing. */
  gesture(): void;
  /**
   * Stands the pin down while the app moves the view itself (a find). The returned function puts the
   * window back, unless a gesture came in between: a view that did not move was not the app's scroll.
   */
  suspend(): () => void;
  /** True when the scroll just seen (view now scrolled back or not) is the viewport settling, not the reader. */
  shouldRepin(scrolledBack: boolean): boolean;
}

export function createRevealPin(now: () => number = () => performance.now()): RevealPin {
  let until = Number.NEGATIVE_INFINITY;
  let gestures = 0;
  return {
    arm(followingTail) {
      until = followingTail ? now() + REVEAL_PIN_MS : Number.NEGATIVE_INFINITY;
    },
    gesture() {
      gestures += 1;
      until = Number.NEGATIVE_INFINITY;
    },
    suspend() {
      const saved = until, seen = gestures;
      until = Number.NEGATIVE_INFINITY;
      return () => { if (gestures === seen && until === Number.NEGATIVE_INFINITY) until = saved; };
    },
    shouldRepin(scrolledBack) {
      return scrolledBack && now() < until;
    },
  };
}
