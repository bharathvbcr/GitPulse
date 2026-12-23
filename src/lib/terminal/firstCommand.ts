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

/** From the prompt mark to a bash that does not say its line editor runs. */
export const EDITOR_WAIT_MS = 250;
/** The same for zsh and fish, which do say it unless told not to: a busy machine can take a while. */
export const SAYING_EDITOR_WAIT_MS = 2000;
/** From the start until the shell is taken for one that will not show a prompt. */
export const PROMPT_WAIT_MS = 30_000;
const LOOK_EVERY_MS = 15;

/** Shells the integration is set up for (`src-tauri/src/terminal/shell_integration.rs`); on Windows, where it is not, they end in `.exe`. */
export function marksItsPrompt(shell: string): boolean {
  return /(^|\/)(zsh|bash|fish)$/.test(shell);
}

export interface FirstText {
  text: string;
  /** Read from a screen: only put on the command line, and only if nothing was typed before it is there. */
  insert: boolean;
}

export interface FirstCommandOptions {
  /** Why it could not be sent, or null. */
  send(first: FirstText): string | null;
  /** Whether the program takes pastes in brackets now. */
  editing(): boolean;
  /** It was not sent and will not be. */
  lost(first: FirstText, why: string): void;
}

export function createFirstCommand({ send, editing, lost }: FirstCommandOptions) {
  let held: FirstText | null = null;
  /** The shell prints prompt marks. */
  let marks = false;
  let editorWait = EDITOR_WAIT_MS;
  let since = 0;
  let prompted = false;
  /** Something typed before the prompt is not finished with Enter: the prompt will show it. */
  let typedAhead = false;
  let timer: ReturnType<typeof setTimeout> | undefined;

  function drop(): FirstText | null {
    const first = held;
    held = null;
    clearTimeout(timer);
    return first;
  }
  function giveUp(why: string) {
    const first = drop();
    if (first) lost(first, why);
  }
  function release() {
    if (typedAhead) { giveUp("you were typing before the shell was ready"); return; }
    const first = drop();
    const refused = first && send(first);
    if (first && refused) lost(first, refused);
  }
  function look() {
    if (editing() && (prompted || !marks) || prompted && since >= editorWait) { release(); return; }
    if (since >= PROMPT_WAIT_MS) { giveUp("the shell did not show its prompt"); return; }
    since += LOOK_EVERY_MS;
    timer = setTimeout(look, LOOK_EVERY_MS);
  }
  return {
    /** `shell` was started; `first` is what it is given first. */
    hold(first: FirstText, shell: string) {
      drop();
      held = first;
      marks = marksItsPrompt(shell);
      editorWait = /(zsh|fish)$/.test(shell) ? SAYING_EDITOR_WAIT_MS : EDITOR_WAIT_MS;
      since = 0;
      typedAhead = false;
      look();
    },
    /** The shell is about to draw its prompt. Its output can come before the word that it started. */
    prompt() {
      if (!prompted) since = 0;
      prompted = true;
    },
    /** The shell runs something typed ahead: what is held waits for the prompt after it. */
    busy() { prompted = false; },
    /**
     * The person types `data` themselves. A command goes ahead of it at the prompt; before that it stays
     * held, for what they answer may be a question of a start file, or a password. Text read from a screen
     * is given up at any key: an Enter meant for something else would run it unread.
     */
    typed(data: string) {
      if (held === null) return;
      if (held.insert) giveUp("you typed before it was there");
      else if (prompted) release();
      else typedAhead = !/[\r\n\x03]$/.test(data);
    },
    /** The shell or its view is gone: nothing goes to another one. */
    cancel() { drop(); prompted = false; },
  };
}
