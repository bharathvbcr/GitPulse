// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The order of what goes into one pane while a paste waits for output that
 * xterm has not read yet: the modes it answers with are from before that
 * output, so the paste is decided after it, and whatever comes in meanwhile
 * goes in after the paste.
 */

/** xterm's `write`: `read` runs once everything written before it has been parsed. */
export interface Reader {
  write(data: string, read: () => void): void;
}

export interface PasteWait {
  /** While a paste waits, keeps `later` to run behind it and says so. */
  hold(later: () => void): boolean;
  /**
   * Runs `step` in its turn: behind the paste that waits, or, when `current` is
   * given and has output to read, after that output. Otherwise at once.
   */
  inTurn<T>(current: Reader | null, step: () => T): T | Promise<T>;
}

/**
 * `unread` counts the output not parsed yet; `drain` hands all of it to the terminal. A step that
 * throws after waiting is reported to `failed`: thrown on into xterm's write queue, it would stop
 * that queue, and the terminal's output, for good.
 */
export function createPasteWait(unread: () => number, drain: () => void, failed: (error: unknown) => void): PasteWait {
  let behind: (() => void)[] | null = null;

  function hold(later: () => void): boolean {
    behind?.push(later);
    return behind !== null;
  }

  function guarded(run: () => void, reject?: (error: unknown) => void) {
    try {
      run();
    } catch (error) {
      reject?.(error);
      failed(error);
    }
  }

  function inTurn<T>(current: Reader | null, step: () => T): T | Promise<T> {
    if (behind) {
      return new Promise((resolve, reject) => hold(() => guarded(() => resolve(inTurn(current, step)), reject)));
    }
    if (!current || unread() === 0) return step();
    behind = [];
    guarded(drain);
    return new Promise((resolve, reject) => current.write("", () => {
      const waited = behind ?? [];
      behind = null;
      // Before what waited, so that a step which plans its paste anew keeps its place.
      guarded(() => resolve(step()), reject);
      for (const run of waited) guarded(run);
    }));
  }

  return { hold, inTurn };
}
