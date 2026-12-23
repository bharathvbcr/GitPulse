// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Holds a new shell's first command until the shell reads its input.
 *
 * Before that the terminal line echoes what it is sent, and the shell shows it
 * again at its prompt: the command stands there twice. Shells turn that echo
 * off when their line editor starts, just after the prompt mark (OSC 133;A) the
 * shell integration prints. zsh, bash 5.1 and fish then switch bracketed paste
 * on, which says it for certain; bash 3.2 says nothing, so it gets a moment.
 *
 * The command always goes: a shell without the marks gets it after a time limit,
 * and the person's own typing is never held, so theirs sends it ahead of them.
 */

/** From the prompt mark to a shell that does not say its line editor runs. */
export const EDITOR_WAIT_MS = 250;
/** From the start, for a shell that never prints a prompt mark. */
export const PROMPT_WAIT_MS = 4000;
const LOOK_EVERY_MS = 15;

export interface FirstCommandOptions {
  send(command: string): void;
  /** Whether the program takes pastes in brackets now. */
  editing(): boolean;
  setTimer?: (run: () => void, ms: number) => unknown;
  clearTimer?: (handle: unknown) => void;
}

export function createFirstCommand({
  send, editing,
  setTimer = (run, ms) => setTimeout(run, ms),
  clearTimer = (handle) => clearTimeout(handle as ReturnType<typeof setTimeout>),
}: FirstCommandOptions) {
  let held: string | null = null;
  let limit: unknown;
  let look: unknown;
  let prompted = false;

  function drop(): string | null {
    const command = held;
    held = null;
    clearTimer(limit);
    clearTimer(look);
    return command;
  }
  /** Sends what is held, now. */
  function flush() {
    const command = drop();
    if (command !== null) send(command);
  }
  function lookAgain(left: number) {
    if (editing() || left <= 0) { flush(); return; }
    look = setTimer(() => lookAgain(left - LOOK_EVERY_MS), LOOK_EVERY_MS);
  }
  return {
    /** The shell was started; `command` is its first. */
    hold(command: string) {
      drop();
      held = command;
      limit = setTimer(flush, PROMPT_WAIT_MS);
      if (prompted) lookAgain(EDITOR_WAIT_MS);
    },
    /** The shell is about to draw its prompt. Its output can come before the word that it started. */
    prompt() {
      if (prompted) return;
      prompted = true;
      if (held !== null) lookAgain(EDITOR_WAIT_MS);
    },
    flush,
    /** The shell is gone: the command goes to no other, and the next one is waited for anew. */
    cancel() { drop(); prompted = false; },
  };
}
