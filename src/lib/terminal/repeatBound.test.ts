// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readdirSync, readFileSync } from "node:fs";
import { sep } from "node:path";
import { Terminal } from "@xterm/xterm";
import { afterEach, describe, expect, it } from "vitest";
import { followPromptRepaints } from "./promptRepaint";
import { boundRepeats, MIN_REPEAT_LIMIT, repeatLimit, SCREENS_PER_WRITE } from "./repeatBound";

const terminals: Terminal[] = [];
afterEach(() => { for (const term of terminals.splice(0)) term.dispose(); });

/** The parts of xterm that work is counted at, and those `boundRepeats` stands on. */
interface Core {
  onA11yChar(heard: (char: string) => void): void;
  _inputHandler: Record<string, unknown> & { _parser: { precedingJoinState: number } };
  _bufferService: { buffer: { lines: { splice(...args: unknown[]): void }; nextStop(x?: number): number; prevStop(x?: number): number } };
}
const core = (term: Terminal) => (term as unknown as { _core: Core })._core;

function stock(cols = 80, rows = 24, scrollback = 5000): Terminal {
  const term = new Terminal({ cols, rows, scrollback, allowProposedApi: true, screenReaderMode: true });
  terminals.push(term);
  return term;
}
function bounded(cols?: number, rows?: number, scrollback?: number): Terminal {
  const term = stock(cols, rows, scrollback);
  expect(boundRepeats(term), "xterm lacks a part repeatBound.ts needs").toBe(true);
  return term;
}
const feed = (term: Terminal, data: string | Uint8Array) => new Promise<void>((done) => term.write(data, done));
/** Characters and marks printed, which is what a screen reader is told. */
function printed(term: Terminal): () => number {
  let count = 0;
  core(term).onA11yChar(() => { count += 1; });
  return () => count;
}
function lines(term: Terminal): string[] {
  const buffer = term.buffer.active;
  return Array.from({ length: buffer.length }, (_, y) => buffer.getLine(y)!.translateToString(true));
}
const text = (term: Terminal) => lines(term).join("");
/** All that a program can tell apart: every cell with its colour, the wraps, the cursor and the history. */
function state(term: Terminal) {
  const buffer = term.buffer.active;
  return {
    cursor: [buffer.cursorX, buffer.cursorY, buffer.baseY, buffer.length],
    rows: Array.from({ length: buffer.length }, (_, y) => {
      const line = buffer.getLine(y)!;
      return [line.isWrapped, ...Array.from({ length: term.cols }, (_, x) => {
        const cell = line.getCell(x)!;
        return `${cell.getChars()}/${cell.getWidth()}/${cell.getBgColorMode()}/${cell.getBgColor()}`;
      })].join(" ");
    }),
  };
}

const SCREEN = repeatLimit(80, 24);
const ACUTE = "\u0301";

describe("the work of a REP", () => {
  it("is all that was asked for in xterm itself", async () => {
    const term = stock(), count = printed(term);
    await feed(term, "漢\x1b[99999b");
    expect(count()).toBe(100_000);
  });
  it("is a screen at most", async () => {
    const term = bounded(), count = printed(term);
    await feed(term, "漢\x1b[99999b".repeat(3));
    expect(count()).toBe(3 * (1 + SCREEN));
  });
  it("takes nothing from the budget of the write for a repeat within a row", async () => {
    // More of them than the budget holds, so a charge for each would leave the last REP one row.
    const short = Math.ceil((SCREENS_PER_WRITE * SCREEN) / 79) + 1;
    const term = bounded(), count = printed(term);
    await feed(term, "a\x1b[79b".repeat(short) + "b\x1b[99999b");
    expect(count()).toBe(short * 80 + 1 + SCREEN);
  });
  it("does not grow with the number, however it is written", async () => {
    for (const number of ["2000", "99999", "2147483647", "9".repeat(400), `${"0".repeat(400)}2000`, "99999;5", "99999:5"]) {
      const term = bounded(), count = printed(term);
      await feed(term, `a\x1b[${number}b`);
      expect(count(), number).toBe(1 + SCREEN);
    }
  });
  // The input of the issue: 22.8 million characters.
  it("is some screens and then a row for each, in a write full of them", async () => {
    const term = bounded(), count = printed(term);
    await feed(term, "漢\x1b[99999b".repeat(228));
    expect(count()).toBe(228 + SCREENS_PER_WRITE * SCREEN + (228 - SCREENS_PER_WRITE) * 80);
  });
  it("is some screens again in the next write, whatever the last one left", async () => {
    const term = bounded(), count = printed(term), each = SCREENS_PER_WRITE - 5;
    for (let write = 0; write < 3; write += 1) await feed(term, "a\x1b[99999b".repeat(each));
    expect(count()).toBe(3 * each * (1 + SCREEN));
  });
  it("is none where there is nothing to repeat, and takes none from those after it", async () => {
    const term = bounded(), count = printed(term);
    await feed(term, `${"\x1b[m\x1b[99999b".repeat(20)}a\x1b[99999b`);
    expect(count()).toBe(1 + SCREEN);
  });
  it("counts the marks", async () => {
    // Few enough that a run without the bound ends: 1,005,000 characters.
    const term = bounded(), count = printed(term);
    await feed(term, `e${ACUTE.repeat(200)}\x1b[4999b`);
    expect(count()).toBe(201 * (1 + Math.floor(SCREEN / 201)));
  });
  it.each([12_000, 60_000])("is nothing for a cell of %i marks, more than a screen", async (marks) => {
    const term = bounded(), count = printed(term);
    await feed(term, `e${ACUTE.repeat(marks)}\x1b[99999b`);
    expect(count()).toBe(1 + marks);
  });
  it("counts marks that came in writes before", async () => {
    const term = bounded(), count = printed(term);
    await feed(term, "e");
    for (let write = 0; write < 4; write += 1) await feed(term, ACUTE.repeat(50));
    await feed(term, "\x1b[49");
    await feed(term, "99b");
    expect(count()).toBe(201 * (1 + Math.floor(SCREEN / 201)));
  });
  it("counts what the active Unicode version joins", async () => {
    const term = bounded(), count = printed(term);
    // As a version that goes by grapheme does. The value is xterm's: a kind, here 1 for a joiner, the width, and whether it joins.
    const joiner = (code: number) => code === 0x200d ? 1 : 0;
    term.unicode.register({
      version: "joins", wcwidth: () => 2,
      charProperties: (code, before) => (joiner(code) << 3) | (2 << 1) | (before && (joiner(code) || code === 0xfe0f || before >> 3) ? 1 : 0),
    });
    term.unicode.activeVersion = "joins";
    const family = "\u{1f469}\u200d\u{1f469}\u200d\u{1f467}\ufe0f";
    await feed(term, `${family}\x1b[4999b`);
    // 6 characters of 9 units; the first counts as one.
    expect(count()).toBe(6 * (1 + Math.floor(SCREEN / 8)));
    expect(term.buffer.active.getLine(term.buffer.active.baseY)!.getCell(0)!.getChars()).toBe(family);
  });
  // Without autowrap a wide character is not printed in the last column, and xterm then repeats the cell two before.
  it("counts the cell that xterm repeats and not the one before the cursor", async () => {
    const term = bounded(), count = printed(term);
    await feed(term, `\x1b[?7l\x1b[78Ge${ACUTE.repeat(200)}`);
    const again = "\x1b[80G漢\x1b[4999b";
    // It prints from the last column on, so the cell stays and can be repeated for a few bytes each.
    await feed(term, again.repeat(100));
    const each = 201, budget = SCREENS_PER_WRITE * SCREEN;
    expect(count()).toBeGreaterThan(budget / 2);
    expect(count()).toBeLessThanOrEqual(each + 100 + budget);
  });
  it("is as many turns of a loop where the cell is empty, and not billions", async () => {
    const term = stock(), input = core(term)._inputHandler, asked: number[] = [];
    input.repeatPrecedingCharacter = ({ params }: { params: Int32Array }) => { asked.push(params[0]); return true; };
    expect(boundRepeats(term)).toBe(true);
    await feed(term, "\x1b[?7l\x1b[80G漢\x1b[2147483647b");
    expect(asked).toEqual([SCREEN]);
  });
});

describe("what a REP prints", () => {
  it.each([["a", 100], ["漢", 50], ["\u{1f600}", 100], ["\u{1d400}", 100]])("still fills the screen with %s", async (char, perRow) => {
    const term = bounded(100, 30);
    await feed(term, `${char}\x1b[99999b`);
    const buffer = term.buffer.active;
    expect(text(term)).toBe(char.repeat(3001));
    for (let y = 0; y < 29; y += 1) expect(buffer.getLine(buffer.baseY + y)!.translateToString(true)).toBe(char.repeat(perRow));
  });
  it("is what xterm prints for every number within the bound, and for one that is 0 or missing", async () => {
    for (const number of ["", "0", "1", "79", "1919", "1920", "0001920", ";99999", "3;99999", "7:99999"]) {
      for (const char of ["漢", number === "79" ? `e${ACUTE}` : "a"]) {
        const [theirs, ours] = [stock(), bounded()], input = `x${char}\x1b[${number}b|`;
        await feed(theirs, input);
        await feed(ours, input);
        expect(state(ours), input).toEqual(state(theirs));
      }
    }
  });
  it("is nothing where no character goes before", async () => {
    const term = bounded();
    await feed(term, "\x1b[99999ba\r\n\x1b[99999bb\x1b[m\x1b[99999b");
    expect(text(term)).toBe("ab");
  });
  it("keeps the marks of a character", async () => {
    const term = bounded();
    await feed(term, `e${ACUTE}\x1b[99999b`);
    expect(text(term)).toBe(`e${ACUTE}`.repeat(1 + SCREEN / 2));
  });
  it("is at least 1024 characters on a small screen", async () => {
    const term = bounded(10, 5);
    await feed(term, "a\x1b[99999b");
    expect(text(term)).toBe("a".repeat(1 + MIN_REPEAT_LIMIT));
  });
  it("is whole for any number of repeats within a row", async () => {
    const input = "a\x1b[79bb\x1b[79b".repeat(500), [theirs, ours] = [stock(), bounded()];
    await feed(theirs, input);
    await feed(ours, input);
    expect(state(ours)).toEqual(state(theirs));
  });
  it("follows the size of the terminal", async () => {
    const term = bounded();
    await feed(term, "a\x1b[9");
    term.resize(120, 40);
    await feed(term, "9999b");
    expect(text(term)).toBe("a".repeat(1 + 4800));
  });
});

/** What a program puts before the sequence: rows that differ, with history above, and the cursor on row 5. */
const FILLED = `${Array.from({ length: 30 }, (_, row) => `row ${row}`).join("\r\n")}\x1b[41m\x1b[5;10H`;
const REGION = "\x1b[3;8r\x1b[5;10H";

describe("the rows that SU, SD, IL and DL move", () => {
  const CASES = [["S", 10, 6], ["T", 10, 6], ["^", 10, 6], ["L", 6, 4], ["M", 6, 4]] as const;
  async function moved(term: Terminal, input: string): Promise<number> {
    const list = core(term)._bufferService.buffer.lines, splice = list.splice;
    let calls = 0;
    list.splice = function (...args) { calls += 1; splice.apply(this, args); };
    await feed(term, input);
    list.splice = splice;
    // One takes a row out and the next puts one in.
    return calls / 2;
  }
  it.each(CASES)("are those of the screen for CSI %s, from the cursor on for the last two", async (final, screen, region) => {
    const term = bounded(80, 10);
    await feed(term, FILLED);
    expect(await moved(term, `\x1b[99999${final}`)).toBe(screen);
    await feed(term, REGION);
    expect(await moved(term, `\x1b[99999${final}`)).toBe(region);
  });
  it.each(CASES)("leave what xterm leaves for CSI %s, in the history too", async (final, screen, region) => {
    for (const [setup, most] of [[FILLED, screen], [FILLED + REGION, region], [`\x1b[?1049h${FILLED}`, screen], [`${FILLED}\x1b[3;8r\x1b[9;4H`, region]] as const) {
      for (const number of ["", 0, 1, most - 1, most, most + 1, 500]) {
        const [theirs, ours] = [stock(80, 10, 100), bounded(80, 10, 100)], input = `${setup}\x1b[${number}${final}`;
        await feed(theirs, input);
        await feed(ours, input);
        expect(state(ours), JSON.stringify(input.slice(FILLED.length))).toEqual(state(theirs));
      }
    }
  });
  // The decision for SU: xterm keeps nothing of the rows it takes off the screen, so there is no history to lose.
  it("do not go into the history, for one row or for all", async () => {
    for (const number of [1, 500]) {
      const term = stock(80, 10, 100);
      await feed(term, FILLED);
      const { length } = term.buffer.active;
      await feed(term, `\x1b[${number}S`);
      expect(term.buffer.active.length).toBe(length);
      expect(lines(term).slice(0, 20)).toEqual(Array.from({ length: 20 }, (_, row) => `row ${row}`));
    }
  });
  it("take the marks that stand on them along as in xterm", async () => {
    for (const [final] of CASES) {
      const left = await Promise.all([stock(80, 10, 100), bounded(80, 10, 100)].map(async (term) => {
        await feed(term, FILLED);
        const marks = Array.from({ length: 10 }, (_, row) => term.registerMarker(row - term.buffer.active.cursorY)!);
        await feed(term, `${REGION}\x1b[500${final}`);
        return marks.map((mark) => mark.line);
      }));
      expect(left[1], final).toEqual(left[0]);
    }
  });
});

describe("the tab stops that CHT and CBT go over", () => {
  it.each([["I", "nextStop", 79], ["Z", "prevStop", 0]] as const)("are the columns at most for CSI %s", async (final, stop, edge) => {
    const term = bounded(), { buffer } = core(term)._bufferService, step = buffer[stop];
    let steps = 0;
    buffer[stop] = function (x) { steps += 1; return step.call(this, x); };
    await feed(term, `\x1b[40G\x1b[99999${final}`);
    expect(steps).toBe(80);
    expect(term.buffer.active.cursorX).toBe(edge);
  });
  it("end where they end in xterm, with a stop in every column too", async () => {
    const everywhere = Array.from({ length: 80 }, (_, col) => `\x1b[${col + 1}G\x1bH`).join("");
    for (const stops of ["", "\x1b[3g", everywhere]) for (const col of [1, 40, 80]) for (const number of ["", 0, 1, 3, 79, 80, 81, 500]) for (const final of "IZ") {
      const [theirs, ours] = [stock(), bounded()], input = `${stops}\x1b[${col}G\x1b[${number}${final}|`;
      await feed(theirs, input);
      await feed(ours, input);
      expect(ours.buffer.active.cursorX, JSON.stringify(input.slice(stops.length))).toBe(theirs.buffer.active.cursorX);
    }
  });
});

describe("where it stands", () => {
  const FLOOD = "漢\x1b[99999b";
  it.each<[string, (term: Terminal, done: () => void) => void]>([
    ["text", (term, done) => term.write(FLOOD, done)],
    ["bytes", (term, done) => term.write(new TextEncoder().encode(FLOOD), done)],
    ["a line", (term, done) => term.writeln(FLOOD, done)],
    ["text after a reset", (term, done) => { term.reset(); term.write(FLOOD, done); }],
    ["text after RIS", (term, done) => term.write(`\x1bc${FLOOD}`, done)],
    ["text that a resize reads at once", (term, done) => { term.write(FLOOD, done); term.resize(80, 25); }],
  ])("bounds %s", async (_way, write) => {
    const term = bounded(), count = printed(term);
    await new Promise<void>((done) => write(term, done));
    expect(count()).toBeLessThanOrEqual(1 + repeatLimit(80, 25));
    expect(count()).toBeGreaterThan(SCREEN);
  });

  const root = new URL("../../", import.meta.url);
  const source = (path: string) => readFileSync(new URL(path, root), "utf8");
  // xterm's input handler is behind all of them: `write`, `writeln`, a replay, a screen handed over.
  it("on the way of all output into xterm", () => {
    const makes = readdirSync(root, { recursive: true, encoding: "utf8" })
      .map((path) => path.split(sep).join("/"))
      .filter((path) => /\.(ts|js|svelte)$/.test(path) && !/\.test\.ts$/.test(path))
      .filter((path) => /import (?!type)[^;]*from "@xterm\/xterm"|import\("@xterm\/xterm"\)/.test(source(path)));
    expect(makes).toEqual(["lib/components/TerminalSession.svelte"]);
    const session = source(makes[0]);
    expect(session.match(/new XTerm\(/g)).toHaveLength(1);
    const build = session.slice(session.indexOf("const created = new XTerm("));
    const bound = build.indexOf("\n    boundRepeats(created);");
    expect(bound).toBeGreaterThan(0);
    expect(bound).toBeLessThan(build.indexOf("return created;"));
    expect(build.slice(0, bound)).not.toMatch(/created\.|followPromptRepaints/);
  });

  it("leaves the parser alone: a number cut off by a reset is gone, as in xterm", async () => {
    for (const cut of ["work \x1b[12", "work \x1b["]) {
      const [theirs, ours] = await Promise.all([stock(), bounded()].map(async (term) => {
        await feed(term, cut);
        await new Promise<void>((done) => term.writeln("\r\n\x1b[2m[session closed — exit 0]\x1b[0m", done));
        const closed = lines(term);
        term.reset();
        await feed(term, "$ ls");
        return { closed, after: text(term) };
      }));
      expect(ours).toEqual(theirs);
      expect(ours.after).toBe("$ ls");
    }
  });

  it("with the handlers that promptRepaint.ts puts in their place for a while", async () => {
    const term = bounded(40, 10), count = printed(term);
    expect(followPromptRepaints(term)).not.toBeNull();
    const prompt = `\x1b]133;A\x07${"p".repeat(60)}`;
    await feed(term, prompt);
    for (const cols of [30, 35]) {
      term.resize(cols, 10);
      await feed(term, `\r\x1b[A\x1b[J${prompt}\x1b[99999b`);
      expect(text(term)).toBe("p".repeat(60 + MIN_REPEAT_LIMIT));
      await feed(term, `\x1b[2J\x1b[3J\x1b[H${prompt}`);
    }
    // The next sequence right after a resize is one of the bounded ones itself.
    const before = count();
    await feed(term, "p");
    term.resize(30, 10);
    await feed(term, "\x1b[99999b");
    expect(count() - before).toBe(1 + MIN_REPEAT_LIMIT);
  });

  it.each([
    "parse", "repeatPrecedingCharacter", "scrollUp", "scrollDown", "insertLines", "deleteLines", "cursorForwardTab", "cursorBackwardTab", "_parser",
  ])("nowhere, and says so, in an xterm without %s", async (part) => {
    const term = stock(), input = core(term)._inputHandler, had = input[part];
    input[part] = undefined;
    const names = Object.getOwnPropertyNames(input);
    expect(boundRepeats(term)).toBe(false);
    expect(Object.getOwnPropertyNames(input)).toEqual(names);
    input[part] = had;
    await feed(term, "a\x1b[3b");
    expect(text(term)).toBe("aaaa");
  });
  it("nowhere, and says so, in an xterm without an input handler or a buffer service", () => {
    for (const parts of [{}, { _core: {} }, { _core: { _inputHandler: core(stock())._inputHandler } }, { _core: { _bufferService: core(stock())._bufferService } }]) {
      expect(boundRepeats(parts as unknown as Terminal)).toBe(false);
    }
  });

  it("with the live region on one line, and not a line for each character", () => {
    // xterm makes it 1px wide, so a wrapping one is laid out as a line for each wide character.
    expect(source("../node_modules/@xterm/xterm/css/xterm.css")).toMatch(/\.xterm \.live-region \{[^}]*width: 1px;/);
    expect(source("lib/styles/terminal.css")).toMatch(/\.xterm \.live-region \{\s*white-space: pre;\s*\}/);
  });
});
