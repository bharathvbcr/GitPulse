// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Holds a new shell's first command until the shell reads its input.
 *
 * Before that the terminal line echoes what it is sent, and the shell shows it
 * again at its prompt: the command stands there twice. Shells turn that echo
 * off when their line editor starts. zsh, bash 5.1 and fish then switch
 * bracketed paste on, which says it for certain, with or without the shell
 * integration. bash 3.2 and sh do not: after the prompt mark (OSC 133;A) of
 * the integration they get a moment, without one the time limit.
 *
 * The command always goes, once: the person's own typing is never held and
 * sends it ahead of them, and so does a view or a page that goes away.
 */

/** From the prompt mark to a shell that does not say its line editor runs. */
export const EDITOR_WAIT_MS = 250;
/** From the start, for a shell that says nothing at all. */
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
  /** What is left of the wait. */
  let left = 0;
  let timer: unknown;
  let prompted = false;

  function drop(): string | null {
    const command = held;
    held = null;
    clearTimer(timer);
    return command;
  }
  /** Sends what is held, now. */
  function flush() {
    const command = drop();
    if (command !== null) send(command);
  }
  function look() {
    if (editing() || left <= 0) { flush(); return; }
    left -= LOOK_EVERY_MS;
    timer = setTimer(look, LOOK_EVERY_MS);
  }
  return {
    /** The shell was started; `command` is its first. */
    hold(command: string) {
      drop();
      held = command;
      left = prompted ? EDITOR_WAIT_MS : PROMPT_WAIT_MS;
      look();
    },
    /** The shell is about to draw its prompt. Its output can come before the word that it started. */
    prompt() {
      if (!prompted) left = Math.min(left, EDITOR_WAIT_MS);
      prompted = true;
    },
    flush,
    /** The shell is gone: the command goes to no other, and the next one is waited for anew. */
    cancel() { drop(); prompted = false; },
  };
}
