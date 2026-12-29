// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { Terminal } from "@xterm/xterm";

/**
 * A bound on the sequences that xterm.js carries out as often as their number says.
 *
 * It takes any number up to 2^31 - 1 and does not return before the last round, so a line of output
 * can hold the window for good. These are REP (`CSI Ps b`, print the last character again), SU and SD
 * (`S`, `T`, `^`), IL and DL (`L`, `M`), CHT and CBT (`I`, `Z`). Every other one it cuts to the grid
 * itself.
 *
 * REP prints the whole cell again, and xterm puts no limit on the marks in one: an `e` with 12,000
 * accents and `CSI 99999 b`, 24 KB, is a thousand million characters. In screen reader mode it also
 * adds each to its live region. So the work of a REP is counted in characters and marks, and is at
 * most a screen of them, or 1024 where the screen has fewer cells. The screen ends up full of a
 * character without marks either way, and what is not printed would have been more rows of the same
 * in the history. The Rust engine has the same bound (`Screen::repeat` in
 * `crates/waylode-term/vt/src/print.rs`). Three things differ, as they do between the engines:
 *
 * - Rust counts the marks. Here it is the UTF-16 units after the first character, which the text of
 *   the cell knows without being read: a mark above U+FFFF counts twice.
 * - Rust keeps 96 bytes of marks in a cell and so can always print one more. Here a cell can hold
 *   more marks than a screen has cells, and is then not repeated at all.
 * - Rust stops for others between two sequences when it has worked for long. xterm reads a write to
 *   its end. So the repeats in one write share `SCREENS_PER_WRITE` screens, and after those each has
 *   the work of a row. A program that repeats to save bytes does so within a row, and no such repeat
 *   of a character without marks is ever cut.
 *
 * The others are cut to the rows of the scroll region, those from the cursor down, or the columns,
 * again as in Rust. After so many rounds each further one changes nothing: the rows are blank, and
 * the cursor is at the edge. That holds for the history too, as neither engine puts there what SU
 * takes off the screen.
 *
 * A handler registered with `term.parser` gets a copy of the numbers and can only take a sequence or
 * leave it, and the bytes do not say what the cell holds. So this stands on xterm's input handler, as
 * `promptRepaint.ts` does, where everything written to the terminal arrives. Where a part it needs is
 * missing it does nothing and says so, and `repeatBound.test.ts` fails on such an xterm.
 */

/** Least work one REP may always be, whatever the size of the screen. */
export const MIN_REPEAT_LIMIT = 1024;
/** Screens that the repeats of one write may fill, before each is cut to a row. */
export const SCREENS_PER_WRITE = 16;

/** Most characters and marks that one REP prints. */
export const repeatLimit = (cols: number, rows: number): number => Math.max(MIN_REPEAT_LIMIT, cols * rows);

const COUNTED = [
  "repeatPrecedingCharacter", "scrollUp", "scrollDown", "insertLines", "deleteLines", "cursorForwardTab", "cursorBackwardTab",
] as const;
type Counted = (typeof COUNTED)[number];
/** xterm's parser fills the same one for every sequence. */
interface Params { readonly params: { [at: number]: number } }
type InputHandler = Record<Counted, (params: Params) => boolean> & {
  parse(data: string | Uint8Array, promised?: boolean): void | Promise<boolean>;
  readonly _parser: { readonly precedingJoinState: number };
};
interface BufferService { readonly buffer: { readonly y: number; readonly scrollTop: number; readonly scrollBottom: number } }

function parts(term: Terminal): { input: InputHandler; buffers: BufferService } | null {
  const core = (term as unknown as { _core?: { _inputHandler?: Partial<InputHandler>; _bufferService?: Partial<BufferService> } })._core;
  const input = core?._inputHandler, buffer = core?._bufferService?.buffer;
  if (!input || typeof input.parse !== "function" || typeof input._parser?.precedingJoinState !== "number") return null;
  for (const name of COUNTED) if (typeof input[name] !== "function") return null;
  for (const row of [buffer?.y, buffer?.scrollTop, buffer?.scrollBottom]) if (typeof row !== "number") return null;
  return { input: input as InputHandler, buffers: core!._bufferService as BufferService };
}

/**
 * Bounds everything written to `term` from here on, by whatever way, or returns false where xterm
 * lacks a part this needs. Call it before `followPromptRepaints`, which puts back what it found.
 */
export function boundRepeats(term: Terminal): boolean {
  const found = parts(term);
  if (!found) return false;
  const { input, buffers } = found;

  /** Work left for the repeats of this write. */
  let left = 0;
  const parse = input.parse;
  input.parse = (data, promised) => {
    left = SCREENS_PER_WRITE * repeatLimit(term.cols, term.rows);
    return parse.call(input, data, promised);
  };

  /** Has `name` go on with at most `most()` rounds, or not at all where that is 0. */
  function bound(name: Counted, most: (asked: number) => number): void {
    const handler = input[name];
    input[name] = (params) => {
      const asked = params.params[0] || 1, count = Math.min(asked, most(asked));
      if (count < 1) return true;
      if (count < asked) params.params[0] = count;
      return handler.call(input, params);
    };
  }

  bound("repeatPrecedingCharacter", (asked) => {
    const before = input._parser.precedingJoinState;
    // No character goes before: xterm repeats nothing.
    if (!before) return asked;
    // The cell xterm will repeat: it steps back by the width in this state, which is not always that of the last cell.
    const width = (before >> 1) & 3, buffer = term.buffer.active;
    const text = buffer.getLine(buffer.baseY + buffer.cursorY)?.getCell(buffer.cursorX - width)?.getChars() ?? "";
    // Not by reading it: to go through thousands of marks for each REP is the work to be avoided.
    const each = Math.max(1, text.length - ((text.codePointAt(0) ?? 0) > 0xffff ? 1 : 0));
    const most = Math.floor(Math.max(term.cols, Math.min(repeatLimit(term.cols, term.rows), left)) / each);
    const work = Math.min(asked, most) * each;
    if (work > term.cols) left -= work;
    return most;
  });

  const rows = () => buffers.buffer.scrollBottom - buffers.buffer.scrollTop + 1;
  const below = () => Math.max(1, buffers.buffer.scrollBottom - buffers.buffer.y + 1);
  bound("scrollUp", rows);
  bound("scrollDown", rows);
  bound("insertLines", below);
  bound("deleteLines", below);
  bound("cursorForwardTab", () => term.cols);
  bound("cursorBackwardTab", () => term.cols);
  return true;
}
