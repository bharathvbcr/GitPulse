// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import type { IDisposable, Terminal } from "@xterm/xterm";

/**
 * A shell that draws its prompt again when the width changes, in xterm.js.
 *
 * It goes up from the cursor as many rows as its prompt and the typed text took
 * at the *old* width, and draws from there. xterm has laid those rows out anew
 * meanwhile, so the shell would come to a stop too low and leave its first copy
 * standing above the second. How far it goes differs: zsh and fish draw all of
 * their prompt, bash its last line, and each all rows of a text of several lines.
 *
 * None of that has to be known here. At the resize each row of the screen is
 * remembered, and until the shell prints, its moves up and down count the rows there
 * were: it arrives where that row is now. Nothing is cut or held back for it.
 *
 * `crates/waylode-term/vt/src/prompt.rs` does the same for the Rust engine.
 *
 * xterm offers no public way to change what a cursor move does, so this works on
 * its input handler, and only between a resize and the shell's answer: at any
 * other time the handler is xterm's own. Where a part it needs is missing it does
 * nothing and says so, and `promptRepaint.test.ts` fails on such an xterm.
 */

interface Params { readonly params: ArrayLike<number> }
type Handler = (...args: never[]) => unknown;

/** Everything that draws, scrolls or places the cursor: from there on rows are those of the new width. */
const DRAWS = [
  "print", "repeatPrecedingCharacter", "eraseInDisplay", "eraseChars",
  "insertChars", "deleteChars", "insertLines", "deleteLines", "insertColumns", "deleteColumns",
  "scrollUp", "scrollDown", "scrollLeft", "scrollRight", "index", "nextLine", "reverseIndex",
  "cursorPosition", "linePosAbsolute", "vPositionRelative", "restoreCursor", "setScrollRegion",
  "softReset", "fullReset", "screenAlignmentPattern",
] as const;
const MOVES = ["cursorUp", "cursorDown", "lineFeed"] as const;

type InputHandler = Record<(typeof DRAWS)[number] | (typeof MOVES)[number] | "_moveCursor", Handler>;
interface Rows { readonly length: number; get(at: number): object | undefined }
interface BufferService { resize(cols: number, rows: number): void; readonly buffer: { readonly lines: Rows } }

function parts(term: Terminal): { input: InputHandler; buffers: BufferService } | null {
  const core = (term as unknown as { _core?: { _inputHandler?: Partial<InputHandler>; _bufferService?: Partial<BufferService> } })._core;
  const input = core?._inputHandler, buffers = core?._bufferService;
  if (!input || !buffers || typeof buffers.resize !== "function" || typeof buffers.buffer?.lines?.get !== "function") return null;
  for (const name of [...DRAWS, ...MOVES, "_moveCursor"] as const) if (typeof input[name] !== "function") return null;
  return { input: input as InputHandler, buffers: buffers as BufferService };
}

/**
 * Follows `term`'s prompt from here on, or returns null where xterm lacks a part this needs.
 * Call it after any other handler of `OSC 133` is registered: xterm asks the newest first and
 * stops at one that takes the sequence, which this never does.
 */
export function followPromptRepaints(term: Terminal): IDisposable | null {
  const found = parts(term);
  if (!found) return null;
  const { input, buffers } = found;
  const own = input as unknown as Record<string, unknown>;

  /** Where a shell reads a line: `A` or `B` came there, and no `C` or `D` since. A reset makes a new buffer, without one. */
  let prompt: object | null = null;
  /**
   * The rows of the screen at the resize the shell has yet to answer; empty when there is none. The rows themselves,
   * which a reflow keeps and moves: markers it misplaces when the history is full.
   */
  let before: (object | undefined)[] = [];
  /** Where the shell takes the cursor to be, as an index into `before`. */
  let at = 0;
  /** What stood on the handler itself and not on its class, to be put back. */
  let displaced = new Map<string, unknown>();

  function end(): void {
    if (before.length === 0) return;
    for (const name of [...DRAWS, ...MOVES]) {
      if (displaced.has(name)) own[name] = displaced.get(name); else delete own[name];
    }
    displaced = new Map();
    before = [];
  }

  /** Moves by rows of the old width. False when that leaves the rows there were. */
  function move(rows: number): boolean {
    // As the top of the screen ends any move up.
    const to = Math.max(0, at + rows);
    if (to >= before.length) { end(); return false; }
    at = to;
    // A row that a wider screen joined to the one above has none of its own, and neither has one that history dropped.
    const { lines } = buffers.buffer, first = lines.length - term.rows;
    let line = 0;
    for (let row = to; row >= 0 && line === 0; row -= 1) {
      for (let y = lines.length - 1; y >= first && line === 0; y -= 1) if (lines.get(y) === before[row]) line = y;
    }
    const buffer = term.buffer.normal;
    const y = Math.min(term.rows - 1, Math.max(0, line - buffer.baseY));
    (input._moveCursor as (x: number, y: number) => void).call(input, 0, y - buffer.cursorY);
    return true;
  }

  function begin(): void {
    const buffer = term.buffer.normal;
    at = buffer.cursorY;
    // Empty rows below the text are nobody's: a reflow may drop them or add some.
    let last = term.rows - 1;
    while (last > at && !buffer.getLine(buffer.baseY + last)?.translateToString(true)) last -= 1;
    before = Array.from({ length: last + 1 }, (_, row) => buffers.buffer.lines.get(buffer.baseY + row));
    for (const name of [...DRAWS, ...MOVES]) if (Object.hasOwn(own, name)) displaced.set(name, own[name]);
    for (const name of DRAWS) {
      own[name] = (...args: never[]) => { end(); return input[name](...args); };
    }
    const count = (params: Params) => params.params[0] || 1;
    own.cursorUp = (params: Params) => move(-count(params)) || input.cursorUp(params as never);
    own.cursorDown = (params: Params) => move(count(params)) || input.cursorDown(params as never);
    own.lineFeed = () => {
      if (!move(1)) return input.lineFeed();
      if (term.options.convertEol) (input._moveCursor as (x: number, y: number) => void).call(input, -term.cols, 0);
      return true;
    };
  }

  const resize = buffers.resize;
  // Here and not around `term.resize`: that first writes what is still waiting, which belongs to the old width.
  const watched = function (this: BufferService, cols: number, rows: number): void {
    // Rows and handlers outlast a further resize; the shell still counts from the first.
    if (cols !== term.cols && before.length === 0 && buffers.buffer === prompt) begin();
    resize.call(this, cols, rows);
  };
  buffers.resize = watched;

  const marks = term.parser.registerOscHandler(133, (payload) => {
    const kind = payload.split(";", 1)[0];
    if (kind === "A" || kind === "B" || kind === "C" || kind === "D") {
      end();
      prompt = (kind === "A" || kind === "B") && term.buffer.active.type === "normal" ? buffers.buffer : null;
    }
    return false;
  });
  const switched = term.buffer.onBufferChange(end);
  return {
    dispose() {
      end();
      prompt = null;
      marks.dispose();
      switched.dispose();
      if (buffers.resize === watched) buffers.resize = resize;
    },
  };
}
