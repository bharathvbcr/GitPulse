// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The page's half of a Rust terminal, with the worker's messages scripted. `rustTerminal.engine.test.ts` has the real worker behind it. */
import type { ILink, ITheme } from "@xterm/xterm";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { FakeElement, installPage, type FakeTarget } from "./__tests__/fakes";
import type { FromWorker, PaneState, RowText, ToWorker } from "./protocol";
import { OPTION_LIGATURES, OPTION_MAC, OPTION_META_IS_ALT, OPTION_SMOOTH, THEME_WORDS } from "./protocol";
import { colourWord, RustTerminal, themeWords, type RustTerminalOptions } from "./rustTerminal";

const STATE: PaneState = { cols: 80, rows: 24, baseY: 0, viewportY: 0, cursorX: 0, cursorY: 0, alternate: false, bracketedPaste: false, applicationCursor: false, kittyKeyboard: 0, modifyOtherKeys: 0, mouse: 0, lines: 1, evicted: 0, offset: 0 };
const row = (line: number, text: string, part: Partial<RowText> = {}): RowText => ({ line, wrapped: false, text, columns: null, widths: null, links: [], ...part });
/** Lets every promise that can go on do so. */
const settle = () => new Promise((resolve) => setImmediate(resolve));
const LEFT = 10, TOP = 20;

let page: FakeTarget;
beforeEach(() => { page = installPage(2); });
afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

/** At 10 px and ratio 2 a cell is 12 by 24 device pixels, 6 by 12 CSS ones. */
function setup({ open = true, ...options }: Partial<RustTerminalOptions> & { open?: boolean } = {}) {
  const sent: ToWorker[] = [];
  const transfers: (Transferable[] | undefined)[] = [];
  let receive: ((message: FromWorker) => void) | null = null;
  const openLink = vi.fn(), hoverLink = vi.fn();
  const term = new RustTerminal(
    { post: (message, transfer) => { sent.push(message); transfers.push(transfer); }, listen: (_id, run) => { receive = run; return () => { receive = null; }; } },
    { fontFamily: "monospace", fontSize: 10, lineHeight: 1, scrollback: 1000, theme: {}, macOptionIsMeta: false, smooth: true, mac: true, openLink, hoverLink, ...options },
  );
  const host = new FakeElement("div");
  host.parent = page;
  const element = term.element as unknown as FakeElement;
  const screen = element.find("xterm-screen");
  screen.rect = { left: LEFT, top: TOP };
  if (open) term.open(host as unknown as HTMLElement);
  const say = (message: FromWorker) => receive?.(message);
  const of = <T extends ToWorker["t"]>(t: T) => sent.filter((m): m is Extract<ToWorker, { t: T }> => m.t === t);
  return {
    term, sent, transfers, host, element, screen, openLink, hoverLink, say, of,
    textarea: term.textarea as unknown as FakeElement,
    canvas: element.find("gp-rust-terminal__canvas"),
    listened: () => receive !== null,
    state: (part: Partial<PaneState>) => say({ t: "state", id: term.id, state: { ...STATE, ...part } }),
    /** Answers the last question about rows with those of `all` it asked for. */
    answerRows: async (all: RowText[], more = false) => {
      const asked = of("rows").at(-1)!;
      say({ t: "rows", id: term.id, request: asked.request, rows: all.filter((one) => one.line >= asked.from && one.line < asked.to), more });
      await settle();
    },
  };
}
type Page = ReturnType<typeof setup>;
/** A mouse event's fields in the middle of a cell, both from 0. */
const cell = (col: number, line: number) => ({ button: 0, detail: 1, movementX: 0, movementY: 0, clientX: LEFT + col * 6 + 3, clientY: TOP + line * 12 + 6 });
const kinds = (sent: ToWorker[]) => sent.map((m) => m.t);

describe("colours for the worker", () => {
  it("become words with red lowest, and an unknown one is the fallback", () => {
    expect(colourWord("#11223344", "#000000")).toBe(0x44332211);
    expect(colourWord("#0000ff", "#000000")).toBe(0xffff0000);
    expect(colourWord("no such colour", "#010203")).toBe(0xff030201);
    expect(colourWord(undefined, "#010203")).toBe(0xff030201);
  });

  it("go over in the order the module reads them, with xterm's own for what a theme leaves out", () => {
    const names = ["black", "red", "green", "yellow", "blue", "magenta", "cyan", "white", "brightBlack", "brightRed", "brightGreen", "brightYellow", "brightBlue", "brightMagenta", "brightCyan", "brightWhite",
      "foreground", "background", "cursor", "cursorAccent", "selectionBackground"] as const;
    const theme: ITheme = Object.fromEntries(names.map((name, i) => [name, `#0000${(i + 1).toString(16).padStart(2, "0")}`]));
    const words = themeWords(theme);
    expect(words).toHaveLength(THEME_WORDS);
    expect([...words.subarray(0, names.length)].map((word) => (word >>> 16) & 255)).toEqual(names.map((_, i) => i + 1));
    const bare = themeWords({ red: "#010203" });
    expect([bare[0], bare[1], bare[16], bare[17], bare[20]]).toEqual([0xff36342e, 0xff030201, 0xffffffff, 0xff000000, 0x4dffffff]);
  });

  it("are white where there is no canvas to ask", async () => {
    vi.resetModules();
    vi.stubGlobal("document", { createElement: () => ({ getContext: () => null }) });
    const { colourWord: blind } = await import("./rustTerminal");
    expect(blind("#112233", "#000000")).toBe(0xffffffff);
  });
});

describe("opening", () => {
  it("hands over the canvas first, then its size, then what was asked before", () => {
    const t = setup({ open: false });
    t.term.write("early");
    t.term.resize(100, 30);
    t.term.scrollToBottom();
    expect(t.sent).toEqual([]);
    t.term.open(t.host as unknown as HTMLElement);
    expect(kinds(t.sent)).toEqual(["open", "box", "write", "resize", "box", "scroll"]);
    expect(t.of("open")[0]).toMatchObject({ id: t.term.id, cols: 100, rows: 30, history: 1000, font: { family: "monospace", size: 10, lineHeight: 1, dpr: 2 }, options: OPTION_SMOOTH | OPTION_MAC });
    expect(t.of("open")[0].canvas).toBe(t.canvas.offscreen);
    expect(t.transfers[0]).toEqual([t.canvas.offscreen]);
    expect(t.host.children).toEqual([t.element]);
  });

  it("gives every terminal its own number", () => {
    expect(setup().term.id).not.toBe(setup().term.id);
  });

  it("takes Alt for Meta off the Mac, whatever the setting", () => {
    expect(setup({ mac: false, smooth: false }).of("open")[0].options).toBe(OPTION_META_IS_ALT);
    expect(setup({ macOptionIsMeta: true, smooth: false }).of("open")[0].options).toBe(OPTION_META_IS_ALT | OPTION_MAC);
  });

  it("names its input for a screen reader, and lets Tab reach it", () => {
    const { textarea } = setup();
    expect(textarea.attributes.get("aria-label")).toBe("Terminal input");
    expect(textarea.tabIndex).toBe(0);
  });
});

describe("output", () => {
  it("releases each write's credit once, when that write was taken", () => {
    const t = setup();
    expect(t.term.used).toBe(false);
    const done: string[] = [];
    for (const name of ["a", "b", "c"]) t.term.write(name, () => done.push(name));
    expect(t.term.used).toBe(true);
    expect(t.of("write").map((m) => new TextDecoder().decode(m.bytes))).toEqual(["a", "b", "c"]);
    const [a, b, c] = t.of("write").map((m) => m.token);
    t.say({ t: "ack", id: t.term.id, tokens: [a, b] });
    expect(done).toEqual(["a", "b"]);
    t.say({ t: "ack", id: t.term.id, tokens: [b, c] });
    expect(done).toEqual(["a", "b", "c"]);
  });

  it("hands over a buffer it is given whole, and copies a part of one", () => {
    const t = setup();
    const whole = Uint8Array.of(1, 2, 3, 4);
    t.term.write(whole);
    t.term.write(whole.subarray(1, 3));
    const [first, second] = t.of("write");
    expect(first.bytes.buffer).toBe(whole.buffer);
    expect([...second.bytes]).toEqual([2, 3]);
    expect(second.bytes.buffer).not.toBe(whole.buffer);
    expect(t.transfers.slice(-2)).toEqual([[first.bytes.buffer], [second.bytes.buffer]]);
  });

  it("ends a line as a terminal wants it", () => {
    const t = setup();
    t.term.writeln("done");
    expect(new TextDecoder().decode(t.of("write")[0].bytes)).toBe("done\r\n");
  });
});

describe("what the person sends", () => {
  it("counts as unsent until the worker took it, a letter outside the BMP as one", () => {
    const t = setup();
    t.term.input("a🚀");
    void t.term.paste("text");
    t.term.input("");
    t.term.input("from the app", false);
    expect(t.term.unsentInput).toEqual({ typed: 2, pastes: 1 });
    expect(t.of("input").map((m) => m.seq > 0)).toEqual([true, false]);
    t.say({ t: "took", id: t.term.id, seq: t.of("input")[0].seq, refused: false, bracketed: false });
    expect(t.term.unsentInput).toEqual({ typed: 0, pastes: 1 });
  });

  it("is waited for until the last of it was taken", async () => {
    const t = setup();
    t.term.input("a");
    let sent = false;
    const waiting = t.term.inputSent(60_000).then(() => { sent = true; });
    t.term.input("b");
    const [a, b] = t.of("input").map((m) => m.seq);
    t.say({ t: "took", id: t.term.id, seq: a, refused: false, bracketed: false });
    await settle();
    expect(sent).toBe(false);
    t.say({ t: "took", id: t.term.id, seq: b, refused: false, bracketed: false });
    await waiting;
    expect(t.term.unsentInput.typed).toBe(0);
  });

  it("is waited for no longer than asked, and not at all when there is nothing", async () => {
    vi.useFakeTimers();
    const t = setup();
    await t.term.inputSent(1_000);
    expect(vi.getTimerCount()).toBe(0);
    t.term.input("a");
    let over = false;
    void t.term.inputSent(1_000).then(() => { over = true; });
    await vi.advanceTimersByTimeAsync(999);
    expect(over).toBe(false);
    await vi.advanceTimersByTimeAsync(1);
    expect(over).toBe(true);
    expect(t.term.unsentInput.typed).toBe(1);
  });

  it("is pasted the way the program takes pastes, and says when that had changed", async () => {
    const t = setup();
    t.state({ bracketedPaste: true });
    expect(t.term.modes.bracketedPasteMode).toBe(true);
    const first = t.term.paste("one");
    expect(t.of("paste")[0]).toMatchObject({ text: "one", bracketed: true });
    t.say({ t: "took", id: t.term.id, seq: t.of("paste")[0].seq, refused: true, bracketed: false });
    expect(await first).toBe("refused");
    // Known at once, for whoever asks the person again; not only with the next picture.
    expect(t.term.modes.bracketedPasteMode).toBe(false);
    const second = t.term.paste("one");
    expect(t.of("paste")[1].bracketed).toBe(false);
    t.say({ t: "took", id: t.term.id, seq: t.of("paste")[1].seq, refused: false, bracketed: false });
    expect(await second).toBe("taken");
  });

  it("goes to the program and to nobody else, text and bytes apart", () => {
    const t = setup();
    const [text, bytes]: string[][] = [[], []];
    t.term.onData((data) => text.push(data));
    const binary = t.term.onBinary((data) => bytes.push(data));
    t.say({ t: "data", id: t.term.id, text: "ls\r", binary: false });
    t.say({ t: "data", id: t.term.id, text: "\x1b[M\xff", binary: true });
    binary.dispose();
    t.say({ t: "data", id: t.term.id, text: "late", binary: true });
    expect([text, bytes]).toEqual([["ls\r"], ["\x1b[M\xff"]]);
  });
});

describe("the keyboard", () => {
  const down = (key: string, code: string, keyCode: number, held = {}) => ({ key, code, keyCode, shiftKey: false, altKey: false, ctrlKey: false, metaKey: false, ...held });

  it("sends a key with what is held, unless the app wants it", () => {
    const t = setup();
    const event = t.textarea.fire("keydown", down("ArrowUp", "ArrowUp", 38, { shiftKey: true, ctrlKey: true }));
    expect(t.of("key")).toMatchObject([{ key: "ArrowUp", code: "ArrowUp", mods: 5 }]);
    expect(event.defaultPrevented).toBe(true);
    expect(t.term.unsentInput.typed).toBe(1);
    t.term.attachCustomKeyEventHandler((one) => one.key !== "t");
    t.textarea.fire("keydown", down("t", "KeyT", 84, { ctrlKey: true }));
    expect(t.of("key")).toHaveLength(1);
  });

  it("types a character, selects all and turns pages", () => {
    const t = setup();
    t.textarea.fire("keypress", { ...down("A", "KeyA", 65, { shiftKey: true }), charCode: 65 });
    t.textarea.fire("keydown", down("a", "KeyA", 65, { metaKey: true }));
    t.textarea.fire("keydown", down("PageUp", "PageUp", 33, { shiftKey: true }));
    expect(t.of("input")).toMatchObject([{ text: "A", typed: true }]);
    expect(t.of("select")).toMatchObject([{ what: "all" }]);
    expect(t.of("scroll")).toMatchObject([{ to: "by", value: -23 }]);
  });

  it("asks for Option as it is set now", () => {
    const t = setup();
    const option = down("∂", "KeyD", 68, { altKey: true });
    expect(t.textarea.fire("keydown", option).defaultPrevented).toBe(false);
    t.term.options.macOptionIsMeta = true;
    expect(t.textarea.fire("keydown", option).defaultPrevented).toBe(true);
    expect(t.of("key")).toMatchObject([{ key: "∂", mods: 2 }]);
  });

  it("tells the program about focus, and forgets the helper's text with it", () => {
    const t = setup();
    t.term.focus();
    expect(t.textarea.focusedWith).toEqual({ preventScroll: true });
    expect(t.element.classes).toContain("focus");
    t.textarea.value = "half a word";
    t.textarea.fire("blur");
    expect(t.textarea.value).toBe("");
    expect(t.element.classes).not.toContain("focus");
    expect(t.of("focus").map((m) => m.focused)).toEqual([true, false]);
  });
});

describe("size and font", () => {
  it("resizes once per change, the picture's box with it", () => {
    const t = setup();
    const heard = vi.fn();
    t.term.onResize(heard);
    t.sent.length = 0;
    t.term.resize(80, 24);
    expect(t.sent).toEqual([]);
    t.term.resize(100, 30);
    expect(t.sent).toEqual([
      { t: "resize", id: t.term.id, cols: 100, rows: 30 },
      { t: "box", id: t.term.id, width: 1200, height: 720 },
    ]);
    expect(t.canvas.style).toMatchObject({ width: "600px", height: "360px" });
    expect(heard).toHaveBeenCalledExactlyOnceWith({ cols: 100, rows: 30 });
    expect(t.term.dimensions).toEqual({
      device: { cell: { width: 12, height: 24 }, canvas: { width: 1200, height: 720 } },
      css: { cell: { width: 6, height: 12 }, canvas: { width: 600, height: 360 } },
    });
  });

  it("measures again for another font, and only for another", () => {
    const t = setup();
    t.sent.length = 0;
    t.term.options.fontSize = 10;
    t.term.options.fontFamily = "monospace";
    expect(t.sent).toEqual([]);
    t.term.options.fontSize = 20;
    t.term.options.fontFamily = "serif";
    expect(kinds(t.sent)).toEqual(["font", "box", "font", "box"]);
    expect(t.of("font").at(-1)?.font).toMatchObject({ family: "serif", size: 20 });
    expect(t.of("box").at(-1)).toMatchObject({ width: 80 * 24, height: 24 * 48 });
    expect([t.term.options.fontFamily, t.term.options.fontSize]).toEqual(["serif", 20]);
  });

  it("measures again when the window moved to a screen with another pixel ratio", () => {
    const t = setup();
    vi.stubGlobal("devicePixelRatio", 1);
    t.term.clearTextureAtlas();
    expect(t.of("font").at(-1)?.font.dpr).toBe(1);
    expect(t.of("box").at(-1)).toMatchObject({ width: 480, height: 288 });
    expect(t.canvas.style.width).toBe("480px");
  });

  it("sends each option that changes a live terminal", () => {
    const t = setup();
    const { options } = t.term;
    options.scrollback = 50;
    options.smooth = false;
    options.macOptionIsMeta = true;
    options.ligatures = true;
    options.ligatures = true; // no-op when unchanged
    options.ligatures = false;
    expect(t.of("options").map((m) => [m.options, m.history])).toEqual([
      [OPTION_SMOOTH | OPTION_MAC, 50],
      [OPTION_MAC, 50],
      [OPTION_MAC | OPTION_META_IS_ALT, 50],
      [OPTION_MAC | OPTION_META_IS_ALT | OPTION_LIGATURES, 50],
      [OPTION_MAC | OPTION_META_IS_ALT, 50],
    ]);
    const theme = { background: "#102030" };
    options.theme = theme;
    expect(t.of("theme")[0].theme[17]).toBe(0xff302010);
    expect([options.scrollback, options.smooth, options.macOptionIsMeta, options.ligatures, options.theme]).toEqual([50, false, true, false, theme]);
  });
});

describe("what a session reads", () => {
  it("is the worker's last word on the cursor, the history and the modes", () => {
    const t = setup();
    const scrolled = vi.fn(), drawn = vi.fn();
    t.term.onScroll(scrolled);
    t.term.onRender(drawn);
    t.state({ baseY: 40, viewportY: 30, cursorX: 5, cursorY: 7, offset: -6, applicationCursor: true, mouse: 1 });
    const { active, normal } = t.term.buffer;
    expect([active.baseY, active.viewportY, active.cursorX, active.cursorY, active.length, active.type]).toEqual([40, 30, 5, 7, 64, "normal"]);
    expect(t.term.modes).toEqual({ bracketedPasteMode: false, applicationCursorKeysMode: true, mouseTrackingMode: "any" });
    // 30 rows of 24 px, and a quarter of one more, at ratio 2.
    expect(t.term.shownTop()).toBe(363);
    t.state({ baseY: 40, viewportY: 30, cursorX: 6 });
    expect([scrolled.mock.calls.length, drawn.mock.calls.length]).toEqual([1, 2]);
    expect(t.term.modes.mouseTrackingMode).toBe("none");
    t.state({ alternate: true });
    expect([active.type, normal.type]).toEqual(["alternate", "normal"]);
  });

  it("puts the input method's window at the cursor, inside the last column", () => {
    const t = setup();
    t.state({ baseY: 10, viewportY: 8, cursorX: 80, cursorY: 3 });
    expect(t.textarea.style).toMatchObject({ left: `${79 * 6}px`, top: `${5 * 12}px`, height: "12px", lineHeight: "12px" });
    expect(t.element.find("composition-view").style).toMatchObject({ left: `${79 * 6}px`, top: `${5 * 12}px` });
  });

  it("is a row only once it was loaded, padded as xterm pads it", async () => {
    const t = setup();
    expect(t.term.buffer.active.getLine(0)).toBeUndefined();
    const loading = t.term.load(-3, 2);
    expect(t.of("rows")[0]).toMatchObject({ from: 0, to: 2, normal: false, links: false });
    // Three cells: a wide character and a letter.
    await t.answerRows([row(0, "one  "), row(1, "終x", { wrapped: true, columns: [1, 3], widths: [2, 1] })]);
    await loading;
    const [first, second] = [0, 1].map((n) => t.term.buffer.active.getLine(n)!);
    expect(first.translateToString(true)).toBe("one  ");
    expect(first.translateToString()).toBe("one".padEnd(80));
    expect([first.isWrapped, second.isWrapped]).toEqual([false, true]);
    expect(second.translateToString()).toBe(`終x${" ".repeat(77)}`);
    expect(first.length).toBe(80);
  });

  it("asks on while an answer was full, and stops where the rows end", async () => {
    const t = setup();
    const loading = t.term.load(0);
    const all = Array.from({ length: 10 }, (_, i) => row(i, `row ${i}`));
    await t.answerRows(all.slice(0, 6), true);
    expect(t.of("rows").map((m) => m.from)).toEqual([0, 6]);
    await t.answerRows(all);
    await loading;
    expect(t.of("rows")).toHaveLength(2);
    expect(t.term.buffer.active.getLine(9)?.translateToString(true)).toBe("row 9");
  });

  describe("around a place", () => {
    const at = (t: Page, line: number | null) => (line === null ? null : t.term.linkBuffer().row(line + 1)?.text);

    it("are asked for, also when output let go of those loaded before", async () => {
      const t = setup();
      for (const lines of [1, 2]) {
        t.state({ lines });
        expect(at(t, 20)).toBeUndefined();
        const loading = t.term.loadAround(20, 1_000);
        expect(t.of("rows").at(-1)).toMatchObject({ from: 12, to: 29, normal: false, links: true });
        await t.answerRows([row(20, `badge.svg ${lines}`)]);
        expect(at(t, await loading)).toBe(`badge.svg ${lines}`);
      }
    });

    it("are those of the row meant, when history dropped rows before the answer", async () => {
      const t = setup();
      t.state({ evicted: 100, lines: 1 });
      const loading = t.term.loadAround(20, 1_000);
      t.state({ evicted: 103, lines: 2 });
      await t.answerRows([row(17, "the one"), row(20, "another")]);
      await expect(loading).resolves.toBe(17);
      expect(at(t, 17)).toBe("the one");
    });

    it("are asked for again when the answer left out the row meant, and not for ever", async () => {
      const t = setup();
      t.state({ evicted: 100, lines: 1 });
      const loading = t.term.loadAround(60, 1_000);
      for (const [evicted, from] of [[120, 52], [140, 32], [160, 12]]) {
        expect(t.of("rows").at(-1)).toMatchObject({ from });
        t.state({ evicted, lines: evicted });
        await t.answerRows([row(from + 8, "another")]);
      }
      await expect(loading).resolves.toBeNull();
      expect(t.of("rows")).toHaveLength(3);
    });

    it("are nobody's once the row is gone, or the other screen is shown", async () => {
      const t = setup();
      const gone = t.term.loadAround(2, 1_000);
      t.state({ evicted: 3, lines: 1 });
      await t.answerRows([row(2, "another")]);
      await expect(gone).resolves.toBeNull();
      const switched = t.term.loadAround(2, 1_000);
      t.state({ evicted: 3, lines: 2, alternate: true });
      await t.answerRows([row(2, "another")]);
      await expect(switched).resolves.toBeNull();
    });

    it("are not waited for longer than told, nor once the engine is lost", async () => {
      vi.useFakeTimers();
      try {
        const t = setup();
        const done = vi.fn();
        void t.term.loadAround(20, 500).then(done);
        await vi.advanceTimersByTimeAsync(499);
        expect(done).not.toHaveBeenCalled();
        await vi.advanceTimersByTimeAsync(1);
        expect(done).toHaveBeenCalledExactlyOnceWith(null);
        // A late answer asks nothing more.
        const late = t.answerRows([]);
        await vi.advanceTimersByTimeAsync(10);
        await late;
        expect(t.of("rows")).toHaveLength(1);
        const lost = t.term.loadAround(20, 500);
        t.say({ t: "failed", id: t.term.id, reason: "lost", alive: false });
        await expect(lost).resolves.toBeNull();
        expect(vi.getTimerCount()).toBe(0);
      } finally { vi.useRealTimers(); }
    });
  });

  it("asks for a long history in parts", async () => {
    const t = setup();
    const loading = t.term.load(0, 5_000);
    await t.answerRows(Array.from({ length: 5_000 }, (_, i) => row(i, "")));
    await t.answerRows(Array.from({ length: 5_000 }, (_, i) => row(i, "")));
    await loading;
    expect(t.of("rows").map((m) => [m.from, m.to])).toEqual([[0, 4_096], [4_096, 5_000]]);
  });

  it("keeps the two screens apart, and forgets rows whose numbers moved", async () => {
    const t = setup();
    t.state({ alternate: true });
    const main = t.term.load(0, 1, "normal");
    expect(t.of("rows")[0].normal).toBe(true);
    await t.answerRows([row(0, "shell")]);
    await main;
    expect(t.term.buffer.active.getLine(0)).toBeUndefined();
    const active = t.term.load(0, 1);
    await t.answerRows([row(0, "editor")]);
    await active;
    const read = () => [t.term.buffer.active, t.term.buffer.normal].map((one) => one.getLine(0)?.translateToString(true));
    expect(read()).toEqual(["editor", "shell"]);
    t.state({ alternate: true, lines: 2 });
    expect(read()).toEqual([undefined, undefined]);
  });

  it("gives the link finder columns for a plain row too, by its own numbers from 1", async () => {
    const t = setup();
    const loading = t.term.load(0, 2);
    await t.answerRows([row(0, "ab"), row(1, "終", { wrapped: true, columns: [1], widths: [2] })]);
    await loading;
    const buffer = t.term.linkBuffer();
    expect(buffer.row(1)).toEqual({ isWrapped: false, text: "ab", columns: [1, 2], widths: [1, 1] });
    expect(buffer.row(2)).toEqual({ isWrapped: true, text: "終", columns: [1], widths: [2] });
    expect(buffer.row(3)).toBeNull();
  });

  it("is the selection and what a search found", async () => {
    const t = setup();
    const changed = vi.fn();
    t.term.onSelectionChange(changed);
    expect([t.term.hasSelection(), t.term.getSelectionPosition()]).toEqual([false, undefined]);
    t.say({ t: "selection", id: t.term.id, text: "word", range: [3, 4, 5, 6] });
    expect([t.term.hasSelection(), t.term.getSelection()]).toEqual([true, "word"]);
    // Rows and columns come as row, column; xterm has x and y.
    expect(t.term.getSelectionPosition()).toEqual({ start: { x: 4, y: 3 }, end: { x: 6, y: 5 } });
    expect(changed).toHaveBeenCalledTimes(1);
    const finding = t.term.find("needle", { caseSensitive: true, backwards: false, incremental: true, regex: true, wholeWord: true });
    const [asked] = t.of("find");
    expect(asked).toMatchObject({ query: "needle", caseSensitive: true, backwards: false, incremental: true, regex: true, wholeWord: true });
    t.say({ t: "found", id: t.term.id, request: asked.request, index: 1, count: 2, range: [9, 0, 9, 6], invalid: false });
    expect(await finding).toMatchObject({ index: 1, count: 2, invalid: false });
    expect(t.term.getSelectionPosition()?.start).toEqual({ x: 0, y: 9 });
  });

  it("matches each answer to its question, in whatever order they come", async () => {
    const t = setup();
    const [first, second] = [t.term.serialize(), t.term.serialize()];
    const [a, b] = t.of("serialize").map((m) => m.request);
    t.say({ t: "serialized", id: t.term.id, request: b, bytes: Uint8Array.of(2) });
    t.say({ t: "serialized", id: t.term.id, request: a, bytes: Uint8Array.of(1) });
    expect([await first, await second]).toEqual([Uint8Array.of(1), Uint8Array.of(2)]);
  });

  it("is the title and the programs' own messages, while someone handles them", () => {
    const t = setup();
    const titles: string[] = [], payloads: string[] = [];
    t.term.onTitleChange((title) => titles.push(title));
    const handler = t.term.parser.registerOscHandler(7, (payload) => { payloads.push(payload); return true; });
    const osc = (code: number, payload: string) => t.say({ t: "osc", id: t.term.id, code, payload, anchor: 0, row: 0 });
    t.say({ t: "title", id: t.term.id, title: "vim" });
    osc(7, "file:///repo");
    osc(133, "A");
    handler.dispose();
    osc(7, "file:///other");
    expect([titles, payloads]).toEqual([["vim"], ["file:///repo"]]);
  });
});

describe("markers and chips", () => {
  /** A prompt mark on row 5, and the marker its handler made. */
  function marked(t: Page) {
    let marker: ReturnType<RustTerminal["registerMarker"]>;
    t.term.parser.registerOscHandler(133, () => { marker = t.term.registerMarker(0); return true; });
    t.state({ baseY: 3, cursorY: 9 });
    t.say({ t: "osc", id: t.term.id, code: 133, payload: "A", anchor: 7, row: 5 });
    return marker!;
  }

  it("follow the row the mark was printed on, not the cursor", () => {
    const t = setup();
    const marker = marked(t);
    expect(marker.line).toBe(5);
    t.state({ baseY: 3, evicted: 2 });
    expect(marker.line).toBe(3);
    t.say({ t: "anchors", id: t.term.id, moved: Int32Array.of(7, 12, 99, 4) });
    expect(marker.line).toBe(10);
    expect(marker.isDisposed).toBe(false);
    t.say({ t: "anchors", id: t.term.id, moved: Int32Array.of(7, -1) });
    expect([marker.line, marker.isDisposed]).toEqual([-1, true]);
  });

  it("can be found again by their row outside a mark, and nowhere else", () => {
    const t = setup();
    marked(t);
    t.state({ baseY: 3, cursorY: 4 });
    expect(t.term.registerMarker(-2)?.line).toBe(5);
    expect(t.term.registerMarker(0)).toBeUndefined();
    const own = t.term.registerMarker(-2)!;
    own.dispose();
    expect([own.isDisposed, t.term.registerMarker(-2)?.isDisposed]).toEqual([true, false]);
  });

  it("place a chip on the row, hide it off screen, and remove it with the row", () => {
    const t = setup();
    const chip = t.term.registerDecoration({ marker: marked(t) });
    const draw = vi.fn();
    chip.onRender(draw);
    const [element] = t.element.find("gp-rust-terminal__chips").children;
    expect(draw).toHaveBeenCalledExactlyOnceWith(element);
    t.state({ baseY: 3, viewportY: 2, offset: -6 });
    expect(element.style).toMatchObject({ display: "flex", height: "12px", transform: "translateY(33px)" });
    for (const part of [{ viewportY: 6 }, { alternate: true }]) { t.state({ baseY: 9, ...part }); expect(element.style.display).toBe("none"); }
    t.state({ baseY: 3, viewportY: 2 });
    expect(element.style.display).toBe("flex");
    expect(draw).toHaveBeenCalledTimes(1);
    t.say({ t: "anchors", id: t.term.id, moved: Int32Array.of(7, -1) });
    t.state({ baseY: 3 });
    expect(chip.isDisposed).toBe(true);
    expect(t.element.find("gp-rust-terminal__chips").children).toEqual([]);
  });
});

describe("the pointer", () => {
  it("is followed from a press to its release, also outside, in device pixels", () => {
    const t = setup();
    page.fire("mousemove", { ...cell(1, 1), movementX: 5 });
    page.fire("mouseup", cell(1, 1));
    const press = t.screen.fire("mousedown", { ...cell(2, 1), button: 0, detail: 2, altKey: true });
    page.fire("mousemove", { clientX: LEFT - 5, clientY: TOP, button: 0, detail: 0, movementX: -1, movementY: 0 });
    page.fire("mouseup", { ...cell(3, 1), button: 0, detail: 2 });
    page.fire("mouseup", { ...cell(3, 1), button: 0, detail: 2 });
    expect(press.defaultPrevented).toBe(true);
    expect(t.of("focus")).toMatchObject([{ focused: true }]);
    expect(t.of("pointer")).toMatchObject([
      { kind: "down", x: 30, y: 36, clicks: 2, mods: 2 }, { kind: "move", x: -10, y: 0 }, { kind: "up", x: 42, y: 36 },
    ]);
  });

  it("is left to a chip that was pressed", () => {
    const t = setup();
    const chip = new FakeElement("button");
    chip.className = "gp-block-chip";
    t.screen.append(chip);
    expect(chip.fire("mousedown", cell(0, 0)).defaultPrevented).toBe(false);
    expect(t.of("pointer")).toEqual([]);
  });

  it("moving over the screen is told only to a program that follows the mouse", () => {
    const t = setup();
    t.screen.fire("mousemove", cell(4, 2));
    expect(t.of("pointer")).toEqual([]);
    t.state({ mouse: 1 });
    t.screen.fire("mousemove", cell(4, 2));
    page.fire("mousemove", cell(4, 2));
    expect(t.of("pointer")).toMatchObject([{ kind: "move", x: 54, y: 60 }]);
  });

  it("wheel turns move as far as in xterm, whatever unit the browser counts in", () => {
    const t = setup();
    const wheel = (init: object) => t.screen.fire("wheel", { ...cell(0, 0), deltaMode: 0, ...init });
    expect(wheel({ deltaY: 100, wheelDeltaY: -120 }).defaultPrevented).toBe(true);
    wheel({ deltaY: 3, wheelDeltaY: -9 });
    wheel({ deltaY: 3, deltaMode: 1, altKey: true });
    wheel({ deltaY: 1, deltaMode: 2 });
    expect(t.of("wheel").map((m) => [m.dy, m.by, m.notched])).toEqual([
      // 50 CSS px a notch; five times that with Alt; at ratio 2.
      [200, 100, true], [6, 7.5, false], [72, 1500, true], [576, 2.5, true],
    ]);
    expect(wheel({ deltaY: 10, ctrlKey: true }).defaultPrevented).toBe(false);
    wheel({ deltaY: 0 });
    expect(t.of("wheel")).toHaveLength(4);
  });
});

describe("links", () => {
  const uri = "https://example.org/a";
  const marked = row(1, "see here now", { links: [{ from: 4, to: 8, uri }] });
  const lit = (t: Page) => t.of("underline").map((m) => (m.line < 0 ? "off" : [m.line, m.from, m.endLine, m.to]));
  const provider = (text: string, line: number, from: number, to: number) => {
    const link = { text, range: { start: { x: from, y: line }, end: { x: to, y: line } }, activate: vi.fn(), hover: vi.fn(), leave: vi.fn() } satisfies ILink;
    return { link, provideLinks: vi.fn((at: number, give: (links: ILink[] | undefined) => void) => give(at === line ? [link] : undefined)) };
  };

  it("a program marked are shown, named, opened by a click, and let go", async () => {
    const t = setup();
    t.term.registerLinkProvider(provider("other", 2, 1, 20));
    t.screen.fire("mousemove", cell(4, 1));
    // What wraps into the row decides where a link ends: its neighbours are asked for too.
    expect(t.of("rows")[0]).toMatchObject({ from: 0, to: 10, links: true });
    await t.answerRows([marked]);
    expect(lit(t)).toEqual([[1, 4, 1, 8]]);
    expect(t.screen.classes).toContain("xterm-cursor-pointer");
    expect(t.hoverLink).toHaveBeenLastCalledWith({ uri, range: { start: { x: 5, y: 2 }, end: { x: 8, y: 2 } } });
    t.screen.fire("mousedown", cell(5, 1));
    const release = page.fire("mouseup", cell(5, 1));
    expect(t.openLink).toHaveBeenCalledExactlyOnceWith(release, uri);
    t.screen.fire("mouseleave", {}, false);
    expect(lit(t)).toEqual([[1, 4, 1, 8], "off"]);
    expect(t.hoverLink).toHaveBeenLastCalledWith(null);
    expect(t.screen.classes).not.toContain("xterm-cursor-pointer");
  });

  it("are not opened by a drag or by another button", async () => {
    const t = setup();
    t.term.registerLinkProvider(provider("other", 9, 1, 2));
    t.screen.fire("mousemove", cell(4, 1));
    await t.answerRows([marked]);
    t.screen.fire("mousedown", cell(5, 1));
    page.fire("mousemove", { ...cell(6, 1), movementX: 6, movementY: 0 });
    page.fire("mouseup", cell(6, 1));
    t.screen.fire("mousedown", { ...cell(5, 1), button: 2 });
    page.fire("mouseup", { ...cell(5, 1), button: 2 });
    expect(t.openLink).not.toHaveBeenCalled();
  });

  it("that name no web page are not links", async () => {
    const t = setup();
    t.term.registerLinkProvider(provider("other", 9, 1, 2));
    t.screen.fire("mousemove", cell(4, 1));
    await t.answerRows([row(1, "see here now", { links: [{ from: 4, to: 8, uri: "file:///etc/hosts" }] })]);
    expect([lit(t), t.hoverLink.mock.calls]).toEqual([[], []]);
  });

  it("the app finds in the text are used where the program marked none", async () => {
    const t = setup();
    const { link, provideLinks } = provider("src/a.ts", 2, 3, 10);
    const registered = t.term.registerLinkProvider({ provideLinks });
    t.screen.fire("mousemove", cell(2, 1));
    await t.answerRows([row(1, "  src/a.ts")]);
    expect(provideLinks).toHaveBeenCalledExactlyOnceWith(2, expect.any(Function));
    expect(link.hover).toHaveBeenCalledTimes(1);
    // Still on it: nothing is asked again.
    t.screen.fire("mousemove", cell(9, 1));
    expect(t.of("rows")).toHaveLength(1);
    // The first cell past its end.
    t.screen.fire("mousemove", cell(10, 1));
    expect(link.leave).toHaveBeenCalledTimes(1);
    await t.answerRows([row(1, "  src/a.ts")]);
    expect(lit(t)).toEqual([[1, 2, 1, 10], "off"]);
    t.screen.fire("mousemove", cell(2, 1));
    await t.answerRows([row(1, "  src/a.ts")]);
    registered.dispose();
    expect(link.leave).toHaveBeenCalledTimes(2);
  });

  it("are looked up one at a time, for the pointer's latest place", async () => {
    const t = setup();
    const { link, provideLinks } = provider("x", 6, 1, 80);
    t.term.registerLinkProvider({ provideLinks });
    for (const line of [1, 3, 5]) t.screen.fire("mousemove", cell(0, line));
    expect(t.of("rows")).toHaveLength(1);
    await t.answerRows([]);
    expect(provideLinks).not.toHaveBeenCalled();
    await t.answerRows([]);
    expect(provideLinks.mock.calls.map(([line]) => line)).toEqual([6]);
    expect(link.hover).toHaveBeenCalledTimes(1);
  });

  it("stay under a still pointer when output moves on, until the rows say otherwise", async () => {
    const t = setup();
    t.term.registerLinkProvider(provider("other", 9, 1, 2));
    t.screen.fire("mousemove", cell(4, 1));
    await t.answerRows([marked]);
    t.state({ lines: 2 });
    await t.answerRows([marked]);
    expect(lit(t)).toHaveLength(1);
    // One row further down the history, the pointer is over another row.
    t.state({ lines: 2, baseY: 1, viewportY: 1 });
    await t.answerRows([marked]);
    expect(lit(t)).toEqual([[1, 4, 1, 8], "off"]);
  });
});

describe("the end of a terminal", () => {
  it("losing the worker answers every question, returns every credit, and says what was lost", async () => {
    const t = setup();
    const reasons: string[] = [], credit = vi.fn();
    t.term.onFailure((reason) => reasons.push(reason));
    t.term.write("x", credit);
    t.term.input("abc");
    const pasting = t.term.paste("text"), saved = t.term.serialize(), sent = t.term.inputSent(60_000);
    t.say({ t: "failed", id: t.term.id, reason: "gone", alive: false });
    expect([await pasting, await saved]).toEqual(["lost", null]);
    await sent;
    expect(credit).toHaveBeenCalledTimes(1);
    expect([reasons, t.term.failed, t.term.ran]).toEqual([["gone"], "gone", false]);
    expect(t.term.unsentInput).toEqual({ typed: 3, pastes: 1 });
    // And nothing asked later waits either.
    expect(await t.term.paste("more")).toBe("lost");
    expect(await t.term.find("x", { caseSensitive: false, backwards: false, incremental: false })).toBeNull();
    await t.term.inputSent(60_000);
  });

  it("losing only the GPU leaves the screen readable, for the engine that takes over", async () => {
    const t = setup();
    const reasons: string[] = [];
    t.term.onFailure((reason) => reasons.push(reason));
    t.say({ t: "failed", id: t.term.id, reason: "no GPU", alive: true });
    expect([reasons, t.term.failed]).toEqual([["no GPU"], null]);
    const saved = t.term.serialize();
    t.say({ t: "serialized", id: t.term.id, request: t.of("serialize")[0].request, bytes: Uint8Array.of(7) });
    expect(await saved).toEqual(Uint8Array.of(7));
  });

  it("knows a worker that is slow from one that never ran", () => {
    const t = setup();
    const slow: boolean[] = [];
    t.term.onSlow((is) => slow.push(is));
    t.say({ t: "slow", id: t.term.id, slow: true });
    expect(t.term.ran).toBe(false);
    t.say({ t: "slow", id: t.term.id, slow: false });
    t.state({});
    expect([slow, t.term.ran]).toEqual([[true, false], true]);
  });

  it("disposing takes back every listener and the element, and releases what waited", async () => {
    const t = setup();
    const credit = vi.fn(), heard = vi.fn();
    t.term.onData(heard);
    t.term.write("x", credit);
    const loading = t.term.load(0, 5);
    const all = [page, t.element, t.screen, t.textarea];
    expect(all.every((one) => one.listening > 0)).toBe(true);
    const { say } = t;
    t.term.dispose();
    await loading;
    expect(all.map((one) => one.listening)).toEqual([0, 0, 0, 0]);
    expect([t.sent.at(-1)?.t, t.listened(), t.host.children]).toEqual(["close", false, []]);
    expect(credit).toHaveBeenCalledTimes(1);
    say({ t: "data", id: t.term.id, text: "late", binary: false });
    expect(heard).not.toHaveBeenCalled();
  });

  it("disposing while a link is looked up names no link afterwards", async () => {
    const t = setup();
    const provideLinks = vi.fn();
    t.term.registerLinkProvider({ provideLinks });
    // Its row is known already, so nothing but the end of the terminal keeps the link from being named.
    const loading = t.term.load(1, 2);
    await t.answerRows([row(1, "see here now", { links: [{ from: 4, to: 8, uri: "https://example.org/a" }] })]);
    await loading;
    t.screen.fire("mousemove", cell(4, 1));
    t.term.dispose();
    await settle();
    expect([provideLinks.mock.calls, t.hoverLink.mock.calls]).toEqual([[], []]);
  });

  it("one that was never opened closes nothing in the worker", () => {
    const t = setup({ open: false });
    t.term.dispose();
    expect(t.sent).toEqual([]);
  });
});
