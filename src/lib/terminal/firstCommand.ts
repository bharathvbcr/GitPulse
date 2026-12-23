// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Holds what a new shell is given first until the shell reads it at its prompt.
 *
 * Sent earlier, the terminal line echoes it and the prompt shows it again, or
 * something in the shell's start files takes it: a question, a password. So it
 * waits for a sign from the shell itself, and without one it is not sent at all.
 *
 * With the shell integration that sign is the prompt mark (OSC 133;A). Then the
 * line editor starts: zsh, bash 5.1 and fish switch bracketed paste on, bash 3.2
 * says nothing and gets a moment. Bracketed paste alone is no sign there: a
 * start file can use the line editor for a question of its own (`vared`). It has
 * to do for a shell without the integration.
 */

/** From the prompt mark to a shell that does not say its line editor runs. */
export const EDITOR_WAIT_MS = 250;
/** From the start until the shell is taken for one that will not show a prompt. */
export const PROMPT_WAIT_MS = 30_000;
const LOOK_EVERY_MS = 15;

/** Shells the integration is set up for (`src-tauri/src/terminal/shell_integration.rs`); on Windows, where it is not, they end in `.exe`. */
export function marksItsPrompt(shell: string): boolean {
  return /(^|\/)(zsh|bash|fish)$/.test(shell);
}

export interface FirstCommandOptions {
  /** False when it could not be sent. */
  send(text: string): boolean;
  /** Whether the program takes pastes in brackets now. */
  editing(): boolean;
  /** `text` was not sent and will not be. */
  lost(text: string, why: string): void;
}

export function createFirstCommand({ send, editing, lost }: FirstCommandOptions) {
  let held: string | null = null;
  /** The shell prints prompt marks. */
  let marks = false;
  let since = 0;
  let prompted = false;
  /** Something typed before the prompt is not finished with Enter: the prompt will show it. */
  let typedAhead = false;
  let timer: ReturnType<typeof setTimeout> | undefined;

  function drop(): string | null {
    const text = held;
    held = null;
    clearTimeout(timer);
    return text;
  }
  function giveUp(why: string) {
    const text = drop();
    if (text !== null) lost(text, why);
  }
  function release() {
    if (typedAhead) { giveUp("you were typing before the shell was ready"); return; }
    const text = drop();
    if (text !== null && !send(text)) lost(text, "the terminal took no input");
  }
  function look() {
    if (editing() && (prompted || !marks) || prompted && since >= EDITOR_WAIT_MS) { release(); return; }
    if (since >= PROMPT_WAIT_MS) { giveUp("the shell did not show its prompt"); return; }
    since += LOOK_EVERY_MS;
    timer = setTimeout(look, LOOK_EVERY_MS);
  }
  return {
    /** `shell` was started; `text` is the first it is given. */
    hold(text: string, shell: string) {
      drop();
      held = text;
      marks = marksItsPrompt(shell);
      since = 0;
      typedAhead = false;
      look();
    },
    /** The shell is about to draw its prompt. Its output can come before the word that it started. */
    prompt() {
      if (!prompted) since = 0;
      prompted = true;
    },
    /**
     * The person types `data` themselves. At the prompt what is held goes ahead of it. Before that it
     * stays held: what they answer may be a question of a start file, or a password.
     */
    typed(data: string) {
      if (held === null) return;
      if (prompted) release();
      else typedAhead = !/[\r\n\x03]$/.test(data);
    },
    /** The shell or its view is gone: nothing goes to another one. */
    cancel() { drop(); prompted = false; },
  };
}
