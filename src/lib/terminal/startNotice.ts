// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What a terminal says while it has nothing on screen.
 *
 * A pane used to be able to sit blank without a word in two states: while its
 * launch waited for the agent settings, before anything had started, and after
 * the process was running but no text had appeared. This watch follows one
 * launch from the mount to its first visible text and names both.
 *
 * The second is judged by the screen, not by whether output arrived: a shell
 * whose prompt reached the page and was never put on the grid is as blank to
 * the person looking at it as one that printed nothing. Once text has been
 * seen the watch is over, so a later `clear` is never called a problem.
 */

/** `settings`: nothing has started yet. `blank`: running, with an empty screen. */
export type StartNotice = "settings" | "blank";

/** How long the settings read may take before the pane says it is waiting for it. */
export const SETTINGS_NOTICE_MS = 1_000;
/** How long a running session may show nothing before the pane says so. */
export const BLANK_NOTICE_MS = 4_000;
/** How often a pane already called blank is looked at again. */
export const BLANK_RECHECK_MS = 500;

/** The parts of a terminal buffer the check reads; xterm's and the Rust engine's both have them. */
export interface ScreenLines {
  /** The first line of the screen; the lines before it are history. */
  readonly baseY: number;
  readonly length: number;
  getLine(index: number): { translateToString(trimRight?: boolean): string } | undefined;
}

/**
 * Whether no line of the screen holds visible text. Null when none was found
 * and a line could not be read (the Rust engine answers only for the rows it
 * was asked to load): an unread line is never counted as an empty one.
 */
export function screenIsBlank(buffer: ScreenLines): boolean | null {
  let unread = false;
  for (let index = buffer.baseY; index < buffer.length; index += 1) {
    const line = buffer.getLine(index);
    if (!line) unread = true;
    else if (line.translateToString(true).trim()) return false;
  }
  return unread ? null : true;
}

/**
 * `blank` speaks of the screen now, not of the session's past: a session taken
 * over after a reload, or cleared, may have shown plenty before.
 */
export function startNoticeText(notice: StartNotice, label: string): string {
  return notice === "settings"
    ? `Reading your agent settings before starting ${label}…`
    : `${label} is running, but its screen is empty.`;
}

export interface StartWatchOptions {
  /** Whether the screen is empty now, or null when there is no screen to read. */
  blank(): boolean | null;
  /** The notice to show, or null to take it down. Called only on a change. */
  onNotice(notice: StartNotice | null): void;
  /** Told once per launch that it was called blank, with the output bytes received by then. */
  onBlank?(received: number): void;
}

export interface StartWatch {
  /** The launch is waiting for the agent settings. */
  waiting(): void;
  /** The process is being started; the pane's own "Starting…" row speaks from here. */
  starting(): void;
  /** The process is running. */
  running(): void;
  /** Output arrived for the view. */
  output(bytes: number): void;
  /** The session ended or failed, or the view is going away: nothing more to say. */
  stop(): void;
}

export function createStartWatch(options: StartWatchOptions): StartWatch {
  let timer: ReturnType<typeof setTimeout> | null = null;
  let shown: StartNotice | null = null;
  let received = 0;

  function show(notice: StartNotice | null) {
    if (shown === notice) return;
    shown = notice;
    options.onNotice(notice);
  }

  function arm(run: () => void, ms: number) {
    if (timer !== null) clearTimeout(timer);
    timer = setTimeout(() => { timer = null; run(); }, ms);
  }

  function stop() {
    if (timer !== null) clearTimeout(timer);
    timer = null;
    show(null);
  }

  function look() {
    const blank = options.blank();
    if (blank === false) { stop(); return; }
    // No screen to read is not an empty one: look again, and say nothing new.
    if (blank && shown !== "blank") {
      show("blank");
      options.onBlank?.(received);
    }
    arm(look, BLANK_RECHECK_MS);
  }

  return {
    waiting() {
      stop();
      arm(() => show("settings"), SETTINGS_NOTICE_MS);
    },
    starting() {
      stop();
      received = 0;
    },
    running() {
      stop();
      arm(look, BLANK_NOTICE_MS);
    },
    output(bytes) { received += bytes; },
    stop,
  };
}
