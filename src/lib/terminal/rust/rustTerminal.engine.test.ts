// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The page's half and the worker's together, with the module the app ships: what a session asks for is what happens. */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { FakeElement, installPage, type FakeTarget } from "./__tests__/fakes";
import { screen, startWorker, until, type RunningWorker } from "./__tests__/workerHarness";
import { RustTerminal } from "./rustTerminal";

let page: FakeTarget;
let running: RunningWorker | null = null;
beforeEach(() => { page = installPage(1); });
afterEach(() => { running?.stop(); running = null; vi.unstubAllGlobals(); });

/** Cells of 6 by 12 px. */
async function open(output = "") {
  running = await startWorker();
  const sent: string[] = [], hoverLink = vi.fn(), openLink = vi.fn();
  const term = new RustTerminal(running.port, { fontFamily: "monospace", fontSize: 10, lineHeight: 1, scrollback: 200, theme: {}, macOptionIsMeta: false, smooth: false, mac: true, openLink, hoverLink }, { cols: 30, rows: 5 });
  term.onData((text) => sent.push(text));
  const host = new FakeElement("div");
  host.parent = page;
  term.open(host as unknown as HTMLElement);
  const element = term.element as unknown as FakeElement;
  const gl = () => element.find("gp-rust-terminal__canvas").offscreen!.gl!;
  const write = (text: string) => new Promise<void>((resolve) => term.write(text, resolve));
  await write(output);
  const { active } = term.buffer;
  return {
    term, sent, active, write, gl, element, openLink, hoverLink, textarea: term.textarea as unknown as FakeElement,
    shows: (first: string) => until(() => screen(gl())[0] === first),
    async text() { await term.load(); return Array.from({ length: active.length }, (_, i) => active.getLine(i)!.translateToString(true)); },
  };
}
const lines = (count: number) => Array.from({ length: count }, (_, i) => `line ${i}`).join("\r\n");

describe("a session's Rust terminal", () => {
  it("scrolls where it is told, and the picture with it", async () => {
    const t = await open(lines(50));
    await until(() => t.active.baseY === 45);
    t.term.scrollToLine(10);
    await t.shows("line 10");
    await until(() => t.active.viewportY === 10);
    t.term.scrollLines(-3);
    await t.shows("line 7");
    t.term.scrollToBottom();
    await t.shows("line 45");
    await until(() => t.term.shownTop() === 45 * 12);
  });

  it("selects lines or everything, and copies the text", async () => {
    const t = await open("one\r\ntwo\r\nthree");
    t.term.selectLines(0, 1);
    await until(() => t.term.hasSelection());
    expect(t.term.getSelection().trim()).toBe("one\ntwo");
    t.term.selectAll();
    await until(() => t.term.getSelection().includes("three"));
    expect(t.term.getSelection().trim()).toBe("one\ntwo\nthree");
  });

  it("selects the word a double click is on", async () => {
    const t = await open("some words here");
    const at = { clientX: 6 * 6 + 3, clientY: 6, button: 0, detail: 2, movementX: 0, movementY: 0 };
    t.element.find("xterm-screen").fire("mousedown", at);
    page.fire("mouseup", at);
    await until(() => t.term.hasSelection());
    expect(t.term.getSelection()).toBe("words");
  });

  it("finds text in the history, and shows it", async () => {
    const t = await open(lines(50));
    await until(() => t.active.baseY === 45);
    const found = await t.term.find("line 12", { caseSensitive: false, backwards: false, incremental: false });
    expect(found?.count).toBe(1);
    expect(found?.invalid).toBe(false);
    expect(t.term.getSelectionPosition()?.start.y).toBe(12);
    await until(() => screen(t.gl()).includes("line 12"));

    const wholeWord = await t.term.find("line 1", { caseSensitive: false, backwards: false, incremental: false, wholeWord: true });
    expect(wholeWord?.count).toBe(1);
    expect(wholeWord?.invalid).toBe(false);

    const regexFound = await t.term.find("line 1[0-4]", { caseSensitive: false, backwards: false, incremental: false, regex: true, wholeWord: true });
    expect(regexFound?.count).toBe(5);
    expect(regexFound?.invalid).toBe(false);

    const invalid = await t.term.find("[unclosed", { caseSensitive: false, backwards: false, incremental: false, regex: true });
    expect(invalid).toMatchObject({ index: -1, count: 0, range: null, invalid: true });
  });

  it("reads back what was printed, across a resize and a clear", async () => {
    const t = await open(`${"abcdefghij".repeat(3)}\r\n$ `);
    expect((await t.text()).slice(0, 2)).toEqual(["abcdefghij".repeat(3), "$ "]);
    t.term.resize(20, 5);
    expect((await t.text()).slice(0, 3)).toEqual(["abcdefghijabcdefghij", "abcdefghij", "$ "]);
    expect(t.active.getLine(1)?.isWrapped).toBe(true);
    t.term.clear();
    expect((await t.text()).filter(Boolean)).toEqual(["$ "]);
    t.term.reset();
    expect((await t.text()).filter(Boolean)).toEqual([]);
  });

  it("sends keys, text and a paste to the program in the order they were given", async () => {
    const t = await open("\x1b[?1h");
    await until(() => t.term.modes.applicationCursorKeysMode);
    const held = { shiftKey: false, altKey: false, ctrlKey: false, metaKey: false };
    t.textarea.fire("keydown", { key: "ArrowUp", code: "ArrowUp", keyCode: 38, ...held });
    t.term.input("ls");
    const pasted = t.term.paste("a\nb");
    t.textarea.fire("keydown", { key: "Enter", code: "Enter", keyCode: 13, ...held });
    expect(t.term.unsentInput).toEqual({ typed: 4, pastes: 1 });
    await t.term.inputSent(60_000);
    expect(t.sent.join("")).toBe("\x1bOAlsa\rb\r");
    expect(await pasted).toBe("taken");
    expect(t.term.unsentInput).toEqual({ typed: 0, pastes: 0 });
  });

  it("wheels through the history, and gives the wheel to a program that wants it", async () => {
    const t = await open(lines(50));
    await until(() => t.active.baseY === 45);
    const wheel = () => t.element.find("xterm-screen").fire("wheel", { deltaY: -120, wheelDeltaY: 120, deltaMode: 0, clientX: 3, clientY: 6 });
    wheel();
    await until(() => t.active.viewportY < 45);
    // 50 px a notch, in rows of 12.
    expect(t.term.shownTop()).toBeGreaterThan(45 * 12 - 60);
    expect(t.term.shownTop()).toBeLessThan(45 * 12 - 40);
    await t.write("\x1b[?1000h\x1b[?1006h");
    wheel();
    await until(() => t.sent.length > 0);
    expect(t.sent[0]).toBe("\x1b[<64;1;1M");
  });

  it("opens a link the program marked", async () => {
    const uri = "https://example.org/a";
    const t = await open(`see \x1b]8;;${uri}\x07here\x1b]8;;\x07`);
    t.term.registerLinkProvider({ provideLinks: (_line, give) => give(undefined) });
    const over = { clientX: 5 * 6 + 3, clientY: 6, button: 0, detail: 1, movementX: 0, movementY: 0 };
    const area = t.element.find("xterm-screen");
    area.fire("mousemove", over);
    await until(() => t.hoverLink.mock.calls.length > 0);
    expect(t.hoverLink.mock.calls[0][0]).toEqual({ uri, range: { start: { x: 5, y: 1 }, end: { x: 8, y: 1 } } });
    // The four cells of the link, and no other, get a line under them.
    const underlined = () => [...new Uint32Array(t.gl().draws.findLast((one) => one.instanced)!.instances.slice().buffer)].flatMap((word, i) => (i % 4 === 3 && word & 7 ? [((i - 3) / 4) % 30] : []));
    await until(() => underlined().join() === "4,5,6,7");
    area.fire("mousedown", over);
    const release = page.fire("mouseup", over);
    expect(t.openLink).toHaveBeenCalledExactlyOnceWith(release, uri);
  });

  it("takes output while it is hidden, draws none of it, and shows it when it is back", async () => {
    const t = await open("one");
    await t.shows("one");
    t.term.setShown(false);
    const before = t.gl().draws.length;
    await t.write("\rtwo\r\n");
    await until(() => t.active.cursorY === 1);
    expect(t.gl().draws).toHaveLength(before);
    t.term.setShown(true);
    await t.shows("two");
  });

  it("keeps a mark on its row while the history grows, until the row is dropped", async () => {
    const t = await open("first\r\n");
    let marker: ReturnType<RustTerminal["registerMarker"]>;
    t.term.parser.registerOscHandler(133, () => { marker = t.term.registerMarker(0); return true; });
    await t.write("\x1b]133;A\x07$ ls");
    await until(() => marker !== undefined);
    await t.write(`\r\n${lines(50)}`);
    await until(() => t.active.baseY > 40);
    expect(marker!.line).toBe(1);
    await t.write(`\r\n${lines(300)}`);
    await until(() => marker!.isDisposed);
  });

  it("goes over whole to a terminal that takes its place", async () => {
    const t = await open(`${lines(12)}\r\n\x1b[1mbold\x1b[0m 終`);
    const [saved, before] = [await t.term.serialize(), await t.text()];
    t.term.reset();
    await t.write(new TextDecoder().decode(saved!));
    expect(await t.text()).toEqual(before);
    expect(before).toContain("bold 終");
  });

  it("negotiates Kitty progressive flags, forwards repeat/release only when flag 2 is active, and falls back cleanly", async () => {
    const t = await open("\x1b[?u");
    await until(() => t.sent.join("").includes("\x1b[?0u"));
    t.sent.length = 0;

    // Push all 5 flags (31).
    await t.write("\x1b[>31u\x1b[?u");
    await until(() => t.sent.join("").includes("\x1b[?31u") && t.term.kittyKeyboardFlags === 31);
    t.sent.length = 0;

    const base = { shiftKey: false, altKey: false, ctrlKey: false, metaKey: false, repeat: false, isComposing: false };
    t.textarea.fire("keydown", { key: "Enter", code: "Enter", keyCode: 13, ...base, shiftKey: true });
    t.textarea.fire("keydown", { key: "i", code: "KeyI", keyCode: 73, ...base, ctrlKey: true });
    t.textarea.fire("keydown", { key: "a", code: "KeyA", keyCode: 65, ...base, repeat: true });
    t.textarea.fire("keyup", { key: "a", code: "KeyA", keyCode: 65, ...base });
    await t.term.inputSent(60_000);
    expect(t.sent.join("")).toBe("\x1b[13;2u\x1b[105;5u\x1b[97;1:2;97u\x1b[97;1:3u");

    // Pop back to legacy mode (0): Shift+Enter returns to legacy \r and keyup sends nothing.
    t.sent.length = 0;
    await t.write("\x1b[<1u\x1b[?u");
    await until(() => t.sent.join("").includes("\x1b[?0u") && t.term.kittyKeyboardFlags === 0);
    t.sent.length = 0;

    t.textarea.fire("keydown", { key: "Enter", code: "Enter", keyCode: 13, ...base, shiftKey: true });
    t.textarea.fire("keyup", { key: "a", code: "KeyA", keyCode: 65, ...base });
    await t.term.inputSent(60_000);
    expect(t.sent.join("")).toBe("\r");
  });

  it("negotiates modifyOtherKeys mode 2 and yields when Kitty flags are pushed", async () => {
    const t = await open("\x1b[>4;2m\x1b[?4m");
    await until(() => t.sent.join("").includes("\x1b[>4;2m") && t.term.modifyOtherKeysMode === 2);
    t.sent.length = 0;

    const base = { shiftKey: false, altKey: false, ctrlKey: false, metaKey: false, repeat: false, isComposing: false };
    t.textarea.fire("keydown", { key: "Enter", code: "Enter", keyCode: 13, ...base, shiftKey: true });
    t.textarea.fire("keydown", { key: "i", code: "KeyI", keyCode: 73, ...base, ctrlKey: true });
    await t.term.inputSent(60_000);
    expect(t.sent.join("")).toBe("\x1b[27;2;13~\x1b[27;5;105~");
  });
});
