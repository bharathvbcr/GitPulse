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
export const WATCH_STEP_MS = 3000;
/** Checks in a row without a word before the worker is given up. */
export const WATCH_STEPS = 5;
/** A check this late says the page was not running either. */
const LATE_MS = 1500;

export interface AnswerWatchOptions {
  /** Sends a question that the worker answers from its message queue. */
  ask(): void;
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

  function check() {
    timer = null;
    if (!asked) {
      if (again) question();
      return;
    }
    if (!options.hidden() && now() - due < LATE_MS) silent += 1;
    if (silent >= WATCH_STEPS) { asked = false; options.stuck(silent * WATCH_STEP_MS); return; }
    arm();
  }

  return {
    /** Something was sent to the worker. */
    used() {
      if (asked || timer !== null) again = true;
      else question();
    },
    /** The worker said something: it is running, even if the answer is still behind other work. */
    heard() { silent = 0; },
    /** The answer. The next question waits for the check that is already set. */
    answered() { asked = false; silent = 0; },
    stop() {
      if (timer !== null) clearTimer(timer);
      timer = null;
      asked = again = false;
    },
  };
}
