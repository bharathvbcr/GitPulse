// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Notices a worker that has stopped answering. A worker that throws says so; one that loops or
 * is stuck says nothing, and every terminal of the window would stand still for good.
 *
 * It asks only while it is being used, and one question at a time. Giving up costs every
 * terminal its engine, so only silence counts that the page itself was awake for: a check that
 * comes late (the machine slept, the page was suspended or starved) or while the window is hidden
 * is not held against the worker.
 */

/** Between checks. */
export const WATCH_STEP_MS = 1000;
/** Checks in a row without a word before the reader is told, and offered the other engine. */
export const SLOW_STEPS = 3;
/** Before a worker that has worked is given up: what its terminals hold is lost with it. */
export const STUCK_STEPS = 15;
/** Before one that has never said a word is: nothing can be lost yet, and its terminals are blank. */
export const START_STEPS = 4;
/** A check this late says the page was not running either. */
const LATE_MS = 500;

export interface AnswerWatchOptions {
  /** Sends a question that the worker answers from its message queue. */
  ask(): void;
  /** True when a started worker has been silent for a while, false once it speaks again. */
  slow(slow: boolean): void;
  stuck(silentMs: number): void;
  hidden(): boolean;
  now?: () => number;
  setTimer?: (run: () => void, ms: number) => unknown;
  clearTimer?: (handle: unknown) => void;
}

export function createAnswerWatch(options: AnswerWatchOptions) {
  const now = options.now ?? (() => performance.now());
  const setTimer = options.setTimer ?? ((run: () => void, ms: number) => setTimeout(run, ms));
  const clearTimer = options.clearTimer ?? ((handle: unknown) => clearTimeout(handle as ReturnType<typeof setTimeout>));
  let timer: unknown = null;
  let asked = false;
  /** Used since the last question, which the pause after its answer kept from asking another. */
  let again = false;
  let started = false;
  let slow = false;
  let silent = 0;
  let due = 0;

  function arm() {
    due = now() + WATCH_STEP_MS;
    timer = setTimer(check, WATCH_STEP_MS);
  }

  function question() {
    asked = true;
    again = false;
    silent = 0;
    options.ask();
    arm();
  }

  function setSlow(next: boolean) {
    if (slow === next) return;
    slow = next;
    options.slow(next);
  }

  function check() {
    timer = null;
    if (!asked) {
      if (again) question();
      return;
    }
    if (!options.hidden() && now() - due < LATE_MS) silent += 1;
    if (silent >= (started ? STUCK_STEPS : START_STEPS)) { asked = false; options.stuck(silent * WATCH_STEP_MS); return; }
    if (started && silent >= SLOW_STEPS) setSlow(true);
    arm();
  }

  return {
    /** Something was sent to the worker. */
    used() {
      if (asked || timer !== null) again = true;
      else question();
    },
    /** The worker said something: it is running, even if the answer is still behind other work. */
    heard() { started = true; silent = 0; setSlow(false); },
    /** The answer. The next question waits for the check that is already set. */
    answered() { this.heard(); asked = false; },
    stop() {
      if (timer !== null) clearTimer(timer);
      timer = null;
      asked = again = false;
    },
  };
}
