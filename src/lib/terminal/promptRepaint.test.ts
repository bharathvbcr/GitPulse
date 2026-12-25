// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { Terminal } from "@xterm/xterm";
import { afterEach, describe, expect, it } from "vitest";
import { followPromptRepaints } from "./promptRepaint";

const terminals: Terminal[] = [];
afterEach(() => { for (const term of terminals.splice(0)) term.dispose(); });

function terminal(cols: number, rows: number, follow = true): Terminal {
  const term = new Terminal({ cols, rows, scrollback: 200, allowProposedApi: true });
  terminals.push(term);
  if (follow) expect(followPromptRepaints(term), "xterm lacks a part promptRepaint.ts needs").not.toBeNull();
  return term;
}
const feed = (term: Terminal, text: string) => new Promise<void>((done) => term.write(text, done));
/** All text, one line for each that wraps. */
function lines(term: Terminal): string[] {
  const out: string[] = [], buffer = term.buffer.active;
  for (let y = 0; y < buffer.length; y += 1) {
    const line = buffer.getLine(y)!, text = line.translateToString(!buffer.getLine(y + 1)?.isWrapped);
    if (line.isWrapped) out[out.length - 1] += text; else out.push(text);
  }
  while (out.at(-1) === "") out.pop();
  return out;
}

const A = "\x1b]133;A\x07";
const INFO = "PROMPT ~/some/long/path/of/a/project/folder on branch feature/terminal-engine";
const up = (rows: number) => "\x1b[A".repeat(rows);
const taken = (text: string, cols: number) => Math.max(1, Math.ceil(text.length / cols));

/**
 * What each shell prints for a prompt with `typed` after it, and in answer to a new size, recorded from
 * bash 3.2 and 5.3, zsh 5.9 and fish 4.10. `rows` is what its text took at the size before.
 */
const FIRST = `echo TYPED ${"abcdefghi ".repeat(9)}`, SECOND = "second row ".repeat(8), PASTED = [FIRST, SECOND, "TAIL"];
const sum = (texts: string[], cols: number) => texts.reduce((rows, text) => rows + taken(text, cols), 0);
const bash = {
  shown: ["before", INFO, `% ${FIRST}`, SECOND, "TAIL"],
  start: `${INFO}\r\n% ${PASTED.join("\r\n")}`,
  again: (was: number) => `\r\x1b[K${"\r\x1b[A\x1b[K".repeat(sum([`% ${FIRST}`, SECOND, "TAIL"], was) - 1)}\r% ${PASTED.join("\r\n\r")}`,
};
const zsh = {
  shown: bash.shown,
  start: `\r\r\x1b[0m\x1b[27m\x1b[24m\x1b[J${bash.start}`,
  again: (was: number) => `${up(sum([`% ${FIRST}`, SECOND, "TAIL"], was) - 1)}\r\r${up(taken(INFO, was))}\x1b[0m\x1b[27m\x1b[24m\x1b[J${bash.start}`,
};
const fishDraw = `\x1b[K\x1b]133;A;click_events=1\x1b\\${INFO}\r\n% \x1b]133;B\x1b\\${PASTED.join("\x1b[K\r\n")}\x1b[J`;
const fish = {
  shown: bash.shown,
  start: fishDraw,
  again: (was: number) => `\x1b[?2004l\x1b[>4;0m\x1b>\x1b[m\x1b[?2004h\x1b[>4;1m\x1b=\r\r${up(sum([INFO, `% ${FIRST}`, SECOND, "TAIL"], was) - 1)}${fishDraw}`,
};

describe.each(Object.entries({ bash, zsh, fish }))("%s draws its prompt again", (_name, shell) => {
  async function drag(follow: boolean, rows: number, before = "before\r\n") {
    const term = terminal(120, rows, follow);
    await feed(term, `${before}${A}${shell.start}`);
    let was = 120, most = 0;
    for (const cols of [59, 40, 100, 120]) {
      term.resize(cols, rows);
      await feed(term, shell.again(was));
      was = cols;
      // Counted at every width: going back to a wide one may cover a copy again.
      most = Math.max(most, ...["PROMPT", "TYPED", "TAIL"].map((word) => lines(term).join("\n").split(word).length - 1));
    }
    return { shown: lines(term), most };
  }
  it("and it stands there once, with what was above it", async () => {
    const { shown, most } = await drag(true, 40);
    expect(most).toBe(1);
    expect(shown.map((line) => line.trimEnd())).toEqual(shell.shown.map((line) => line.trimEnd()));
  });
  it("which is not so without this", async () => {
    expect((await drag(false, 40)).most).toBeGreaterThan(1);
  });
  it("also at the bottom of a full window", async () => {
    const above = Array.from({ length: 60 }, (_, n) => `line ${n}`);
    const { shown, most } = await drag(true, 16, `${above.join("\r\n")}\r\nbefore\r\n`);
    expect(most).toBe(1);
    expect(shown.map((line) => line.trimEnd())).toEqual([...above, ...shell.shown].map((line) => line.trimEnd()));
  });
});

describe("a full history", () => {
  // xterm moves its markers wrongly when a reflow has to drop rows.
  it.each([59, 40, 25])("does not lead the shell astray at %i columns", async (cols) => {
    const term = terminal(120, 16);
    term.options.scrollback = 40;
    const above = Array.from({ length: 80 }, (_, n) => `line ${n} ${"0123456789".repeat(9)}`);
    await feed(term, `${above.join("\r\n")}\r\n${A}${zsh.start}`);
    term.resize(cols, 16);
    await feed(term, zsh.again(120));
    const shown = lines(term).map((line) => line.trimEnd());
    expect(shown.slice(-4)).toEqual(zsh.shown.slice(1).map((line) => line.trimEnd()));
    expect(shown.at(-5)).toBe(above.at(-1));
  });
});

describe("a resize that the shell has not answered", () => {
  const WIDE = "abcdefghij".repeat(7);
  it("counts from the first of several", async () => {
    const term = terminal(100, 20);
    await feed(term, `${A}${INFO}\r\n% `);
    for (const cols of [60, 40, 30]) term.resize(cols, 20);
    await feed(term, `\r${up(1)}\x1b[J${INFO}\r\n% `);
    expect(lines(term).map((line) => line.trimEnd())).toEqual([INFO, "%"]);
  });
  it("leaves output that comes meanwhile where it is", async () => {
    const term = terminal(100, 20);
    await feed(term, `${WIDE}\r\n${A}% `);
    term.resize(30, 20);
    await feed(term, "\r\nBG done\r\n% ");
    expect(lines(term).map((line) => line.trimEnd())).toEqual([WIDE, "%", "BG done", "%"]);
  });
  it.each([
    ["the shell has drawn", A, "x"],
    ["the command started", A, "\x1b]133;C\x07"],
    ["a program placed the cursor", A, "\x1b[4;1H"],
    ["no prompt was open", "", ""],
    ["a command runs", `${A}\x1b]133;C\x07`, ""],
  ])("moves by the rows there are once %s", async (_when, start, then) => {
    const term = terminal(80, 10);
    await feed(term, `${start}${WIDE}\r\n% `);
    term.resize(30, 10);
    await feed(term, `${then}\r\x1b[A@`);
    expect(term.buffer.active.getLine(2)!.translateToString(true)).toBe("@bcdefghij");
  });
  it("does nothing to a program on the other screen", async () => {
    const term = terminal(80, 10);
    await feed(term, `${A}${WIDE}\r\n% `);
    term.resize(30, 10);
    await feed(term, "\x1b[?1049h\x1b[A@\x1b[?1049l");
    await feed(term, `${A}\x1b[?1049h\x1b[5;1H`);
    term.resize(60, 10);
    await feed(term, "\x1b[A@");
    expect(term.buffer.active.getLine(3)!.translateToString(true)).toBe("@");
  });
  it.each(["ESC c", "term.reset()"])("knows no prompt after %s", async (how) => {
    const term = terminal(8, 5);
    await feed(term, A);
    if (how === "ESC c") await feed(term, "\x1bc"); else term.reset();
    await feed(term, "\x1b[5;1Habcdefgh\x1b[H");
    term.resize(2, 5);
    const { cursorY } = term.buffer.active;
    await feed(term, "\x1b[B");
    expect(term.buffer.active.cursorY).toBe(Math.min(4, cursorY + 1));
  });
  it("knows a prompt that the Rust engine handed over with its screen", async () => {
    const term = terminal(100, 20);
    await feed(term, `${INFO}\r\n% \x1b]133;B\x07`);
    term.resize(40, 20);
    await feed(term, `\r${up(1)}\x1b[J${INFO}\r\n% `);
    expect(lines(term).map((line) => line.trimEnd())).toEqual([INFO, "%"]);
  });
  it("scrolls at a line feed below the rows there were", async () => {
    const term = terminal(80, 3);
    await feed(term, `${A}${WIDE}\r\n% `);
    term.resize(30, 3);
    await feed(term, "\x1b[99B\n\n\n\n@");
    expect(lines(term).join("").split("@").length).toBe(2);
    expect(lines(term)[0]).toBe(WIDE);
  });
});

describe("xterm's own handler", () => {
  type Core = { _core: { _inputHandler: object; _bufferService: { resize: unknown } } };
  const own = (term: Terminal) => Object.keys((term as unknown as Core)._core._inputHandler).filter((name) => /^(cursorUp|lineFeed|print)$/.test(name));
  it("is replaced only between a resize and the answer", async () => {
    const term = terminal(80, 10);
    await feed(term, `${A}% `);
    expect(own(term)).toEqual([]);
    term.resize(40, 10);
    expect(own(term).sort()).toEqual(["cursorUp", "lineFeed", "print"]);
    await feed(term, "\r% ");
    expect(own(term)).toEqual([]);
    term.resize(40, 12);
    expect(own(term), "the height alone moves no prompt").toEqual([]);
  });
  it("is given back when the follower goes", async () => {
    const term = terminal(80, 10, false), service = (term as unknown as Core)._core._bufferService, resize = service.resize;
    const follower = followPromptRepaints(term)!;
    await feed(term, `${A}% `);
    term.resize(40, 10);
    follower.dispose();
    expect(own(term)).toEqual([]);
    expect(service.resize).toBe(resize);
  });
  it("keeps what somebody else had put on it", async () => {
    const term = terminal(80, 10), input = (term as unknown as { _core: { _inputHandler: { print: unknown; cursorUp: unknown } } })._core._inputHandler;
    const print = function (this: unknown, ...args: unknown[]) { return Object.getPrototypeOf(input).print.apply(this, args); };
    input.print = print;
    await feed(term, `${A}% `);
    term.resize(40, 10);
    expect(input.print).not.toBe(print);
    await feed(term, "\r% ls");
    expect(input.print).toBe(print);
    expect(lines(term)).toEqual(["% ls"]);
  });
  it("is left alone where a part is missing", () => {
    expect(followPromptRepaints({} as Terminal)).toBeNull();
    expect(followPromptRepaints({ _core: { _inputHandler: {}, _bufferService: { resize() {} } } } as unknown as Terminal)).toBeNull();
  });
});
