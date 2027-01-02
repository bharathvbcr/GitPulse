// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The terminal worker, told what the page tells it, with the module the app ships. */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { FakeCanvas, GlyphContext, installPage } from "./__tests__/fakes";
import { screen, shippedModule, startWorker, until, type RunningWorker } from "./__tests__/workerHarness";
import type { FontSpec } from "./glyphs";
import { OPTION_LIGATURES, OPTION_MAC, THEME_WORDS } from "./protocol";

const FONT: FontSpec = { family: "monospace", size: 10, lineHeight: 1, weight: "normal", boldWeight: "bold", dpr: 2 };
const bytes = (text: string) => new TextEncoder().encode(text);

let running: RunningWorker | null = null;
beforeEach(() => { installPage(2); });
afterEach(() => { running?.stop(); running = null; vi.useRealTimers(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });

async function start(options?: Parameters<typeof startWorker>[0]) {
  const worker = (running = await startWorker(options));
  await worker.ready();
  let token = 0;
  return {
    ...worker,
    open(id = 1, { cols = 20, rows = 4, font = FONT } = {}) {
      const canvas = new FakeCanvas(cols * 12, rows * 24);
      worker.tell({ t: "open", id, canvas: canvas as unknown as OffscreenCanvas, cols, rows, history: 100, font, theme: new Uint32Array(THEME_WORDS).fill(0xffffffff), options: OPTION_MAC });
      return canvas;
    },
    write(text: string, id = 1) { worker.tell({ t: "write", id, bytes: bytes(text), token: ++token }); return token; },
    acked: () => worker.of("ack").flatMap((m) => m.tokens),
    /** What reached the program. */
    data: () => worker.of("data").map((m) => m.text).join(""),
    async rows(id = 1) {
      worker.tell({ t: "rows", id, from: 0, to: 1000, normal: false, links: false, request: 77 });
      await until(() => worker.of("rows").some((m) => m.id === id));
      return worker.of("rows").findLast((m) => m.id === id)!.rows.map((row) => row.text);
    },
  };
}
/** The clock stands still from here on; a test moves it. */
const holdTime = () => vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
const live = (canvas: FakeCanvas) => canvas.gl!.textures.filter((one) => !one.deleted);
/** The words of each cell of the last frame that has something in it: glyph, colour, background, lines. */
function inked(canvas: FakeCanvas): number[][] {
  const words = [...new Uint32Array(canvas.gl!.draws.at(-1)?.instances.slice().buffer ?? new ArrayBuffer(0))];
  return Array.from({ length: words.length / 4 }, (_, i) => words.slice(i * 4, i * 4 + 4)).filter(([glyph]) => (glyph & 0xffff) !== 0);
}
const passes = (canvas: FakeCanvas) => canvas.gl!.draws.filter((one) => one.instanced).length / 3;

describe("starting", () => {
  it("takes what came before the module was loaded, in order", async () => {
    let load = (_: Response) => {};
    const worker = (running = await startWorker({ fetched: () => new Promise((resolve) => { load = resolve; }) }));
    const canvas = new FakeCanvas(240, 96);
    worker.tell({ t: "ping", id: null });
    worker.tell({ t: "open", id: 1, canvas: canvas as unknown as OffscreenCanvas, cols: 20, rows: 4, history: 100, font: FONT, theme: new Uint32Array(THEME_WORDS), options: 0 });
    worker.tell({ t: "write", id: 1, bytes: bytes("a"), token: 5 });
    await until(() => load.length === 1);
    expect(worker.said).toEqual([]);
    load(shippedModule());
    await until(() => worker.of("ack").length > 0);
    expect(worker.said.filter((m) => ["ready", "pong", "opened", "ack"].includes(m.t)).map((m) => m.t)).toEqual(["ready", "pong", "opened", "ack"]);
  });

  it("says that the module could not be had, for every terminal", async () => {
    const worker = (running = await startWorker({ fetched: () => new Response(null, { status: 404 }) }));
    await until(() => worker.said.length > 0);
    expect(worker.said).toEqual([{ t: "failed", id: null, reason: "Error: terminal engine: 404", alive: false }]);
  });
});

describe("the picture", () => {
  it("shows the text it was given, where the program put it", async () => {
    const t = await start();
    const canvas = t.open();
    t.write("one\r\ntwo\x1b[4;6Hlast");
    await until(() => screen(canvas.gl!)[0] === "one");
    expect(screen(canvas.gl!)).toEqual(["one", "two", "", "     last"]);
  });

  it("is drawn once per frame of the page, however much arrives", async () => {
    const t = await start({ beats: false });
    holdTime();
    const canvas = t.open();
    for (const text of ["a", "b", "c"]) t.write(text);
    expect(t.of("beat")).toHaveLength(1);
    expect(passes(canvas)).toBe(0);
    t.tell({ t: "beat", id: null });
    expect([passes(canvas), screen(canvas.gl!)[0]]).toEqual([1, "abc"]);
    t.tell({ t: "beat", id: null });
    expect(passes(canvas)).toBe(1);
  });

  it("is drawn without the page's frame when that is late", async () => {
    const t = await start({ beats: false });
    holdTime();
    const canvas = t.open();
    t.write("late");
    vi.advanceTimersByTime(39);
    expect(passes(canvas)).toBe(0);
    vi.advanceTimersByTime(1);
    expect(screen(canvas.gl!)[0]).toBe("late");
  });

  it("shows an update the program never ended, after a while and with nothing more arriving", async () => {
    const t = await start({ beats: false });
    holdTime();
    const canvas = t.open();
    t.write("before\r\n");
    t.tell({ t: "beat", id: null });
    t.write("\x1b[?2026hheld");
    t.tell({ t: "beat", id: null });
    expect(screen(canvas.gl!)).toEqual(["before", "", "", ""]);
    vi.advanceTimersByTime(10_000);
    expect(screen(canvas.gl!)[1]).toBe("held");
  });

  it("follows the reader's own hand at once, but not twice in one frame", async () => {
    const t = await start({ beats: false });
    holdTime();
    const canvas = t.open();
    t.write("1\r\n2\r\n3\r\n4\r\n5\r\n6");
    t.tell({ t: "beat", id: null });
    expect(screen(canvas.gl!)).toEqual(["3", "4", "5", "6"]);
    vi.advanceTimersByTime(7);
    t.tell({ t: "scroll", id: 1, to: "line", value: 0 });
    expect(screen(canvas.gl!)).toEqual(["1", "2", "3", "4"]);
    expect(t.of("state").at(-1)?.state.viewportY).toBe(0);
    t.tell({ t: "scroll", id: 1, to: "by", value: 1 });
    expect(screen(canvas.gl!)[0]).toBe("1");
    t.tell({ t: "beat", id: null });
    expect(screen(canvas.gl!)[0]).toBe("2");
  });

  /** One terminal that has drawn its first picture, and a page that gives no frame unless told to. */
  async function drawn() {
    const t = await start({ beats: false });
    holdTime();
    const canvas = t.open();
    t.write("$ ");
    t.tell({ t: "beat", id: null });
    vi.advanceTimersByTime(1000);
    return { ...t, canvas, key: () => t.tell({ t: "key", id: 1, key: "a", code: "KeyA", mods: 0, seq: 0 }), first: passes(canvas) };
  }

  it("shows the echo of a key without waiting for the page's frame", async () => {
    const t = await drawn();
    t.key();
    vi.advanceTimersByTime(5);
    t.write("a");
    expect([passes(t.canvas) - t.first, screen(t.canvas.gl!)[0]]).toEqual([1, "$ a"]);
  });

  it("leaves output that no key asked for to the page's frame", async () => {
    const t = await drawn();
    t.write("a");
    expect(passes(t.canvas)).toBe(t.first);
    t.tell({ t: "beat", id: null });
    expect(screen(t.canvas.gl!)[0]).toBe("$ a");
  });

  it("takes only the first short output soon after a key for its echo", async () => {
    const t = await drawn();
    t.key();
    for (const text of ["1", "2", "3"]) { vi.advanceTimersByTime(7); t.write(text); }
    expect([passes(t.canvas) - t.first, screen(t.canvas.gl!)[0]]).toEqual([1, "$ 1"]);
    t.tell({ t: "beat", id: null });
    expect(screen(t.canvas.gl!)[0]).toBe("$ 123");
    vi.advanceTimersByTime(1000);
    const before = passes(t.canvas);
    t.key();
    t.write("x".repeat(1025));
    expect(passes(t.canvas)).toBe(before);
    t.tell({ t: "beat", id: null });
    vi.advanceTimersByTime(1000);
    const after = passes(t.canvas);
    t.key();
    vi.advanceTimersByTime(80);
    const waited = passes(t.canvas);
    t.write("late");
    expect([waited, passes(t.canvas)]).toEqual([after, after]);
  });

  it("takes typed text for a key, but draws no echo in the frame of the last picture", async () => {
    const t = await drawn();
    const type = () => t.tell({ t: "input", id: 1, text: "a", typed: true, seq: 0 });
    type();
    vi.advanceTimersByTime(5);
    t.write("a");
    expect([passes(t.canvas) - t.first, screen(t.canvas.gl!)[0]]).toEqual([1, "$ a"]);
    vi.advanceTimersByTime(5);
    type();
    t.write("b");
    expect(passes(t.canvas) - t.first).toBe(1);
    t.tell({ t: "beat", id: null });
    expect([passes(t.canvas) - t.first, screen(t.canvas.gl!)[0]]).toEqual([2, "$ ab"]);
  });

  it("is never empty after the box changed: it is drawn in the same task", async () => {
    const t = await start({ beats: false });
    holdTime();
    const canvas = t.open();
    t.write("text");
    t.tell({ t: "beat", id: null });
    t.tell({ t: "box", id: 1, width: 300, height: 0 });
    expect([canvas.width, canvas.height, passes(canvas)]).toEqual([300, 1, 2]);
    expect(canvas.gl!.draws.at(-1)!.uniforms.view).toEqual([300, 1]);
  });

  it("asks the system for each glyph once, and draws lines and boxes itself", async () => {
    const t = await start();
    const canvas = t.open();
    t.write("abab│");
    await until(() => passes(canvas) > 0);
    t.write("ba");
    await until(() => screen(canvas.gl!)[0].endsWith("ba"));
    expect(GlyphContext.made.flatMap((one) => one.drawn.map((glyph) => glyph.text)).sort()).toEqual(["a", "b"]);
    const [atlas] = live(canvas);
    expect(atlas.uploads).toHaveLength(3);
    // The line runs down the whole cell.
    expect(atlas.uploads.filter((one) => one.bytes.filter((a) => a === 255).length >= 24)).toHaveLength(1);
  });

  it("keeps an emoji's own colours: its cell is marked not to be tinted", async () => {
    const t = await start();
    const canvas = t.open();
    GlyphContext.ink = (text) => [[255, text === "a" ? 255 : 0, 255, 255]];
    t.write("a🚀");
    await until(() => inked(canvas).length > 0);
    expect(live(canvas).map((one) => [one.format, one.uploads.length])).toEqual([["R8", 1], ["RG16UI", 2], ["RGBA8", 1]]);
    const [[letter], [emoji]] = inked(canvas).sort(([a], [b]) => (a & 0x10000) - (b & 0x10000));
    expect(inked(canvas)).toHaveLength(2);
    expect([letter & 0x10000, emoji & 0x10000]).toEqual([0, 0x10000]);
  });

  it("gets a larger atlas when one screen has more glyphs than fit", async () => {
    const t = await start();
    // Slots of 180 by 124 px: 40 to a page of 1024.
    const canvas = t.open(1, { cols: 40, rows: 4, font: { ...FONT, size: 50 } });
    const text = Array.from({ length: 80 }, (_, i) => String.fromCharCode(0x21 + i));
    t.write(`${text.slice(0, 40).join("")}${text.slice(40).join("")}`);
    await until(() => canvas.gl!.textures.some((one) => one.size === 2048) && screen(canvas.gl!)[1]?.length === 40);
    expect(screen(canvas.gl!).slice(0, 2)).toEqual([text.slice(0, 40).join(""), text.slice(40).join("")]);
    expect(live(canvas)).toHaveLength(2);
  });

  it("toggles multi-cell ligature runs live on an open pane", async () => {
    const t = await start();
    const canvas = t.open(1, { cols: 20, rows: 2 });
    t.write("-> !== ========");
    await until(() => screen(canvas.gl!)[0] === "-> !== ========");
    // With ligatures off, every non-space cell has span 1 (bits 18..21 == 0).
    expect(inked(canvas).every(([glyph]) => ((glyph >>> 18) & 0xf) === 0)).toBe(true);
    const beforePasses = passes(canvas);
    // Turn ligatures on live: "->" (2), "!==" (3), "========" (8).
    t.tell({ t: "options", id: 1, options: OPTION_MAC | OPTION_LIGATURES, history: 100 });
    await until(() => passes(canvas) > beforePasses);
    const spansOn = inked(canvas).map(([glyph]) => ((glyph >>> 18) & 0xf) + 1);
    expect(spansOn).toContain(2);
    expect(spansOn).toContain(3);
    expect(spansOn).toContain(8);
    // Turn ligatures back off live: reverts to single-cell glyphs.
    const onPasses = passes(canvas);
    t.tell({ t: "options", id: 1, options: OPTION_MAC, history: 100 });
    await until(() => passes(canvas) > onPasses);
    expect(inked(canvas).every(([glyph]) => ((glyph >>> 18) & 0xf) === 0)).toBe(true);
    expect(screen(canvas.gl!)[0]).toBe("-> !== ========");
  });

  it("is drawn anew in another font, at the size it says the cells have now", async () => {
    const t = await start();
    const canvas = t.open();
    t.write("text");
    await until(() => passes(canvas) > 0);
    t.tell({ t: "font", id: 1, font: { ...FONT, family: "serif", size: 20 } });
    expect(t.of("opened").map((m) => [m.cellW, m.cellH])).toEqual([[12, 24], [24, 48]]);
    await until(() => canvas.gl!.draws.findLast((one) => one.instanced)!.uniforms.cellPx[0] === 24);
    expect(screen(canvas.gl!)[0]).toBe("text");
    expect(GlyphContext.made.flatMap((one) => one.drawn).at(-1)!.font).toBe("normal 40px serif");
  });
});

describe("a graphics card that does not keep up", () => {
  it("gets three frames ahead and no more; output goes on, and the picture is whole once it can be drawn", async () => {
    const t = await start({ beats: false });
    holdTime();
    const canvas = t.open();
    t.tell({ t: "beat", id: null });
    canvas.gl!.slow = true;
    const before = passes(canvas);
    for (let i = 0; i < 10; i += 1) { t.write(`${i}`); vi.advanceTimersByTime(20); t.tell({ t: "beat", id: null }); }
    expect([passes(canvas) - before, t.acked().length]).toEqual([3, 10]);
    expect(t.of("state").at(-1)?.state.cursorX).toBe(10);
    canvas.gl!.slow = false;
    vi.advanceTimersByTime(20);
    t.tell({ t: "beat", id: null });
    expect(screen(canvas.gl!)[0]).toBe("0123456789");
  });

  it("does not leave the terminal standing still where the browser never says that a frame is finished", async () => {
    const t = await start({ beats: false });
    holdTime();
    const canvas = t.open();
    canvas.gl!.slow = true;
    const beats = (count: number, text = "") => { for (let i = 0; i < count; i += 1) { if (text) t.write(text); vi.advanceTimersByTime(20); t.tell({ t: "beat", id: null }); } };
    beats(10, "a");
    const held = passes(canvas);
    beats(10, "b");
    expect(passes(canvas)).toBe(held);
    beats(500);
    expect(screen(canvas.gl!)[0]).toBe("a".repeat(10) + "b".repeat(10));
    const before = passes(canvas);
    beats(10, "c");
    expect(passes(canvas) - before).toBe(10);
  });

  it("keeps the picture it shows until there is one of the new size", async () => {
    const t = await start({ beats: false });
    holdTime();
    const canvas = t.open();
    t.write("text");
    t.tell({ t: "beat", id: null });
    canvas.gl!.slow = true;
    for (let i = 0; i < 4; i += 1) { t.write("."); vi.advanceTimersByTime(20); t.tell({ t: "beat", id: null }); }
    const size = [canvas.width, canvas.height];
    t.tell({ t: "box", id: 1, width: 300, height: 120 });
    expect([canvas.width, canvas.height]).toEqual(size);
    canvas.gl!.slow = false;
    vi.advanceTimersByTime(20);
    const drawn = passes(canvas);
    t.tell({ t: "beat", id: null });
    expect([canvas.width, canvas.height, passes(canvas)]).toEqual([300, 120, drawn + 1]);
  });
});

describe("losing the drawing", () => {
  it("a context the browser takes back is drawn again when it returns, without a word", async () => {
    const t = await start();
    const canvas = t.open();
    t.write("text");
    await until(() => passes(canvas) > 0);
    canvas.gl!.lose();
    await until(() => canvas.gl!.lost);
    t.write(" more");
    await until(() => t.acked().length === 2);
    const before = passes(canvas);
    canvas.gl!.restore();
    await until(() => passes(canvas) > before);
    expect(screen(canvas.gl!)[0]).toBe("text more");
    expect(t.of("failed")).toEqual([]);
  });

  it("three times within a minute is reported, the screen being still there", async () => {
    const t = await start();
    holdTime();
    const canvas = t.open();
    t.write("text");
    const lose = async (after: number) => {
      vi.advanceTimersByTime(after);
      canvas.gl!.lose();
      await Promise.resolve();
      canvas.gl!.restore();
      await Promise.resolve();
    };
    for (const after of [0, 1_000, 60_000, 1_000]) await lose(after);
    expect(t.of("failed")).toEqual([]);
    await lose(1_000);
    expect(t.of("failed")).toMatchObject([{ id: 1, alive: true, reason: expect.stringMatching(/GPU keeps dropping/) }]);
    expect((await t.rows())[0]).toBe("text");
  });

  it("where there is no WebGL2 is reported once, and everything but the picture goes on", async () => {
    FakeCanvas.webgl = "no";
    const t = await start();
    t.open();
    t.write("text\x1b[6n");
    await until(() => t.of("state").length > 1);
    expect(t.of("failed")).toMatchObject([{ id: 1, alive: true, reason: expect.stringMatching(/WebGL2 is not available/) }]);
    expect([t.acked(), t.data()]).toEqual([[1], "\x1b[1;5R"]);
    expect((await t.rows())[0]).toBe("text");
  });
});

describe("a context that does not come back", () => {
  const second = () => vi.advanceTimersByTime(1_000);
  const given = [{ id: 1, alive: true, reason: expect.stringMatching(/did not give it back/) }];

  it("is given up after five seconds, once, with the screen still there to be handed over", async () => {
    const t = await start();
    holdTime();
    const canvas = t.open();
    t.write("text");
    canvas.gl!.lose();
    await Promise.resolve();
    for (let i = 0; i < 4; i += 1) second();
    vi.advanceTimersByTime(999);
    expect(t.of("failed")).toEqual([]);
    vi.advanceTimersByTime(1);
    expect(t.of("failed")).toMatchObject(given);
    for (let i = 0; i < 20; i += 1) second();
    expect(t.of("failed")).toHaveLength(1);
    expect((await t.rows())[0]).toBe("text");
  });

  it("is the first one's when a worker is given a fifth terminal: that one says so instead of standing still", async () => {
    const t = await start();
    holdTime();
    const canvases = [1, 2, 3, 4, 5].map((id) => t.open(id));
    await Promise.resolve();
    expect(canvases.map((one) => one.gl!.lost)).toEqual([true, false, false, false, false]);
    for (let i = 0; i < 5; i += 1) second();
    expect(t.of("failed")).toMatchObject(given);
  });

  it("is waited for only while the terminal is shown", async () => {
    const t = await start();
    holdTime();
    const canvas = t.open();
    canvas.gl!.lose();
    await Promise.resolve();
    t.tell({ t: "shown", id: 1, shown: false });
    vi.advanceTimersByTime(20_000);
    expect(t.of("failed")).toEqual([]);
    t.tell({ t: "shown", id: 1, shown: true });
    for (let i = 0; i < 5; i += 1) second();
    expect(t.of("failed")).toMatchObject(given);
  });

  it("when a terminal is shown again after it gave it away is given up as well", async () => {
    const t = await start();
    holdTime();
    const canvas = t.open();
    t.tell({ t: "shown", id: 1, shown: false });
    vi.advanceTimersByTime(30_000);
    await Promise.resolve();
    canvas.gl!.returns = false;
    t.tell({ t: "shown", id: 1, shown: true });
    for (let i = 0; i < 5; i += 1) second();
    expect(t.of("failed")).toMatchObject(given);
  });

  it("because it was asked for too early is asked for again: shown in the moment it was given away", async () => {
    const t = await start();
    holdTime();
    const canvas = t.open();
    t.write("text");
    t.tell({ t: "shown", id: 1, shown: false });
    vi.advanceTimersByTime(30_000);
    // The browser has not said yet that it is lost.
    t.tell({ t: "shown", id: 1, shown: true });
    await Promise.resolve();
    vi.advanceTimersByTime(0);
    await Promise.resolve();
    expect([canvas.gl!.lost, canvas.gl!.refused]).toEqual([false, 0]);
    t.tell({ t: "beat", id: null });
    expect(screen(canvas.gl!)[0]).toBe("text");
    for (let i = 0; i < 10; i += 1) second();
    expect(t.of("failed")).toEqual([]);
  });

  it("is not waited for once the terminal is closed", async () => {
    const t = await start();
    holdTime();
    const canvas = t.open();
    canvas.gl!.lose();
    await Promise.resolve();
    t.tell({ t: "close", id: 1 });
    for (let i = 0; i < 10; i += 1) second();
    expect(t.of("failed")).toEqual([]);
  });

  it("is given up also where the browser cannot take one back that a hidden terminal gives away", async () => {
    FakeCanvas.webgl = "no extension";
    const t = await start();
    holdTime();
    const canvas = t.open();
    t.tell({ t: "shown", id: 1, shown: false });
    vi.advanceTimersByTime(30_000);
    t.tell({ t: "shown", id: 1, shown: true });
    canvas.gl!.lose();
    await Promise.resolve();
    for (let i = 0; i < 5; i += 1) second();
    expect(t.of("failed")).toMatchObject(given);
  });

  it("before the terminal is closed is given away again when it does, and the closed terminal is left alone", async () => {
    const used: number[] = [];
    let closedAt = 0;
    const t = await start({ replaced: (real) => ({
      pane_close: (pane) => { closedAt = pane; real.pane_close(pane); },
      pane_invalidate: (pane) => { if (pane === closedAt) used.push(pane); real.pane_invalidate(pane); },
    }) });
    holdTime();
    const canvas = t.open();
    t.tell({ t: "shown", id: 1, shown: false });
    vi.advanceTimersByTime(30_000);
    await Promise.resolve();
    t.tell({ t: "shown", id: 1, shown: true });
    t.tell({ t: "close", id: 1 });
    const drawn = canvas.gl!.draws.length;
    await Promise.resolve();
    expect(closedAt).toBeGreaterThan(0);
    expect(used).toEqual([]);
    expect([canvas.gl!.lost, canvas.gl!.draws.length]).toEqual([true, drawn]);
  });
});

describe("a hidden terminal", () => {
  it("gives its context back after half a minute, reads on, and is whole when it is shown again", async () => {
    const t = await start();
    holdTime();
    const canvas = t.open();
    t.tell({ t: "beat", id: null });
    t.tell({ t: "shown", id: 1, shown: false });
    vi.advanceTimersByTime(29_999);
    expect(canvas.gl!.lost).toBe(false);
    vi.advanceTimersByTime(1);
    expect(canvas.gl!.lost).toBe(true);
    await Promise.resolve();
    const drawn = passes(canvas);
    t.write("meanwhile");
    t.tell({ t: "beat", id: null });
    expect([t.acked(), t.of("state").at(-1)?.state.cursorX, passes(canvas)]).toEqual([[1], 9, drawn]);
    t.tell({ t: "shown", id: 1, shown: true });
    await Promise.resolve();
    t.tell({ t: "beat", id: null });
    expect(screen(canvas.gl!)[0]).toBe("meanwhile");
    expect(t.of("failed")).toEqual([]);
  });

  it("that gave its context back is not blamed on the GPU", async () => {
    const t = await start();
    holdTime();
    const canvas = t.open();
    for (let i = 0; i < 2; i += 1) {
      t.tell({ t: "shown", id: 1, shown: false });
      vi.advanceTimersByTime(30_000);
      await Promise.resolve();
      t.tell({ t: "shown", id: 1, shown: true });
      await Promise.resolve();
      expect(canvas.gl!.lost).toBe(false);
    }
    // The third within a minute, but the first that nobody asked for.
    canvas.gl!.lose();
    await Promise.resolve();
    expect(t.of("failed")).toEqual([]);
  });

  it("that is shown again soon keeps its context", async () => {
    const t = await start();
    holdTime();
    const canvas = t.open();
    t.tell({ t: "shown", id: 1, shown: false });
    vi.advanceTimersByTime(20_000);
    t.tell({ t: "shown", id: 1, shown: true });
    vi.advanceTimersByTime(60_000);
    expect(canvas.gl!.lost).toBe(false);
  });
});

describe("a failure", () => {
  it("of one terminal is that one's: it is told, and the others go on", async () => {
    const t = await start();
    t.open(1);
    t.open(2, { font: { ...FONT, size: 0 } });
    expect(t.of("failed")).toMatchObject([{ id: 2, alive: false, reason: expect.stringMatching(/cell 1x0 is not usable/) }]);
    t.write("lost", 2);
    t.write("on", 1);
    expect((await t.rows(1))[0]).toBe("on");
    expect(t.of("ack").map((m) => m.id)).toEqual([1]);
  });

  it("closes the terminal: it gives its context back, and is neither drawn nor heard of again", async () => {
    const t = await start({ beats: false });
    holdTime();
    const [canvas, other] = [t.open(1), t.open(2)];
    t.write("\x1b[?2026hheld", 1);
    t.tell({ t: "font", id: 1, font: { ...FONT, size: 0 } });
    expect(t.of("failed")).toMatchObject([{ id: 1, alive: false }]);
    expect(canvas.gl!.lost).toBe(true);
    const drawn = passes(canvas);
    t.said.length = 0;
    // It was waiting to be drawn when it failed, and had output left to take.
    for (let i = 0; i < 5; i += 1) { t.tell({ t: "beat", id: null }); vi.advanceTimersByTime(1_000); }
    t.tell({ t: "close", id: 1 });
    expect(passes(canvas)).toBe(drawn);
    expect(t.said.filter((m) => "id" in m && m.id === 1)).toEqual([]);
    expect(passes(other)).toBeGreaterThan(0);
  });

  it("of the module is everybody's", async () => {
    // Reading a terminal at the end of memory is an access out of bounds.
    let invalidated = 0;
    const t = await start({ replaced: (real) => ({ pane_frame: (_pane, now) => real.pane_frame(-64, now), pane_invalidate: (pane) => { invalidated += 1; real.pane_invalidate(pane); } }) });
    const canvas = t.open(1);
    await until(() => t.of("failed").length > 0);
    expect(t.of("failed")).toMatchObject([{ id: null, alive: false, reason: expect.stringMatching(/^RuntimeError/) }]);
    // Until the page ends the worker nothing more is done in that memory, not for a context that comes back either.
    t.write("more");
    t.tell({ t: "close", id: 1 });
    const before = invalidated;
    canvas.gl!.lose();
    await Promise.resolve();
    canvas.gl!.restore();
    await Promise.resolve();
    expect([t.acked(), t.of("failed").length, invalidated - before]).toEqual([[], 1, 0]);
  });
});

describe("what the program and the page are told", () => {
  it("is the program's answer ahead of the word that its question was read", async () => {
    const t = await start();
    t.open();
    t.write("ab\x1b[6n");
    const order = t.said.filter((m) => m.t === "data" || m.t === "ack");
    expect(order).toEqual([{ t: "data", id: 1, text: "\x1b[1;3R", binary: false }, { t: "ack", id: 1, tokens: [1] }]);
  });

  it("is each input's bytes, then that it was taken, unless nobody asked", async () => {
    const t = await start();
    t.open();
    t.said.length = 0;
    t.tell({ t: "key", id: 1, key: "ArrowUp", code: "ArrowUp", mods: 0, seq: 4 });
    t.tell({ t: "input", id: 1, text: "é", typed: true, seq: 5 });
    t.tell({ t: "input", id: 1, text: "!", typed: false, seq: 0 });
    expect(t.said.filter((m) => m.t === "data" || m.t === "took").map((m) => (m.t === "data" ? m.text : m.seq))).toEqual(["\x1b[A", 4, "é", 5, "!"]);
  });

  it("is that a paste was planned for the other mode, and nothing is pasted then", async () => {
    const t = await start();
    t.open();
    t.write("\x1b[?2004h");
    t.tell({ t: "paste", id: 1, text: "a\nb", bracketed: false, seq: 1 });
    expect(t.of("took")).toEqual([{ t: "took", id: 1, seq: 1, refused: true, bracketed: true }]);
    expect(t.data()).toBe("");
    t.tell({ t: "paste", id: 1, text: "a\nb", bracketed: true, seq: 2 });
    expect(t.of("took").at(-1)).toMatchObject({ seq: 2, refused: false });
    expect(t.data()).toBe("\x1b[200~a\rb\x1b[201~");
  });

  it("is a title, a bell, and a shell's mark with the state it was made in", async () => {
    const t = await start();
    t.open();
    t.said.length = 0;
    t.write("\x1b]2;vim – ü\x07\x07line\r\n\x1b]133;A\x07$ ");
    const told = t.said.filter((m) => m.t !== "beat");
    expect(told.map((m) => m.t)).toEqual(["title", "bell", "state", "osc", "ack"]);
    expect(told[0]).toMatchObject({ title: "vim – ü" });
    expect(told[2]).toMatchObject({ state: { cursorY: 1 } });
    expect(told[3]).toMatchObject({ code: 133, payload: "A", row: 1, anchor: expect.any(Number) });
  });

  it("is where a mark's row went", async () => {
    const t = await start();
    t.open();
    t.write("\x1b]133;A\x07$ ");
    const { anchor } = t.of("osc")[0];
    t.write(`${"\r\n".repeat(200)}`);
    t.tell({ t: "beat", id: null });
    // The history holds 100 rows: that one is gone.
    expect(t.of("anchors").flatMap((m) => [...m.moved])).toEqual([anchor, -1]);
  });

  it("is a click as bytes, where the old mouse protocol has no text for it", async () => {
    const t = await start();
    t.open(1, { cols: 200 });
    t.write("\x1b[?1000h");
    t.tell({ t: "pointer", id: 1, kind: "down", button: 0, x: 150 * 12 + 1, y: 1, mods: 0, clicks: 1 });
    expect(t.of("data")).toEqual([{ t: "data", id: 1, binary: true, text: `\x1b[M ${String.fromCharCode(33 + 150)}!` }]);
  });

  it("is the selection's text and a search's place, for the search that was asked last", async () => {
    const t = await start();
    t.open();
    t.write("needle one\r\nneedle two");
    t.tell({ t: "select", id: 1, what: "lines", from: 1, to: 1 });
    expect(t.of("selection").at(-1)).toMatchObject({ text: expect.stringMatching(/^needle two/) });
    t.tell({ t: "find", id: 1, query: "NEEDLE", caseSensitive: false, backwards: false, incremental: false, regex: false, wholeWord: false, request: 8 });
    expect(t.of("found")).toMatchObject([{ request: 8, count: 2, range: [expect.any(Number), 0, expect.any(Number), 6], invalid: false }]);
    t.tell({ t: "find", id: 1, query: "NEEDLE", caseSensitive: true, backwards: false, incremental: false, regex: false, wholeWord: false, request: 9 });
    expect(t.of("found").at(-1)).toMatchObject({ request: 9, count: 0, range: null, invalid: false });
    t.tell({ t: "find", id: 1, query: "needle (one|two)", caseSensitive: true, backwards: false, incremental: false, regex: true, wholeWord: true, request: 10 });
    expect(t.of("found").at(-1)).toMatchObject({ request: 10, count: 2, invalid: false });
    t.tell({ t: "find", id: 1, query: "need", caseSensitive: true, backwards: false, incremental: false, regex: false, wholeWord: true, request: 11 });
    expect(t.of("found").at(-1)).toMatchObject({ request: 11, count: 0, range: null, invalid: false });
    t.tell({ t: "find", id: 1, query: "[unclosed", caseSensitive: false, backwards: false, incremental: false, regex: true, wholeWord: false, request: 12 });
    expect(t.of("found").at(-1)).toMatchObject({ request: 12, index: -1, count: 0, range: null, invalid: true });
  });

  it("is how a key is encoded, by the options as they are now", async () => {
    const t = await start();
    t.open();
    const option = { t: "key", id: 1, key: "f", code: "KeyF", mods: 2, seq: 0 } as const;
    t.tell({ t: "options", id: 1, options: OPTION_MAC | 1, history: 100 });
    t.tell(option);
    expect(t.data()).toBe("\x1bf");
  });

  it("is focus, once a program asked for it", async () => {
    const t = await start();
    t.open();
    t.tell({ t: "focus", id: 1, focused: true });
    t.write("\x1b[?1004h");
    t.tell({ t: "focus", id: 1, focused: false });
    expect(t.data().endsWith("\x1b[O")).toBe(true);
  });
});

describe("work that takes long", () => {
  /** 12 bytes that ask for 30,000 wide characters, many times over. */
  const LONG = "漢\x1b[99999b".repeat(60);

  it("lets the person's own hand through, and keeps everything else in its order", async () => {
    const t = await start();
    t.open(1, { cols: 300, rows: 100 });
    t.write(LONG);
    expect(t.acked()).toEqual([]);
    t.write("\r\nthe end");
    t.tell({ t: "rows", id: 1, from: 0, to: 1000, normal: false, links: false, request: 3 });
    t.tell({ t: "input", id: 1, text: "\x03", typed: true, seq: 1 });
    expect([t.data(), t.acked(), t.of("rows")]).toEqual(["\x03", [], []]);
    await until(() => t.of("rows").length > 0);
    expect(t.said.filter((m) => m.t === "ack" || m.t === "rows").map((m) => (m.t === "ack" ? m.tokens[0] : m.t))).toEqual([1, 2, "rows"]);
    expect(t.of("rows")[0].rows.at(-1)!.text).toBe("the end");
  });

  it("does not hold up another terminal", async () => {
    const t = await start();
    t.open(1, { cols: 300, rows: 100 });
    t.open(2);
    t.write(LONG, 1);
    t.write("quick", 2);
    expect(t.of("ack").map((m) => m.id)).toEqual([2]);
    await until(() => t.of("ack").some((m) => m.id === 1));
  });

  it("ends with the terminal it was for", async () => {
    const t = await start();
    t.open(1, { cols: 300, rows: 100 });
    t.open(2, { cols: 300, rows: 100 });
    t.write(LONG, 1);
    t.write(LONG, 2);
    t.tell({ t: "close", id: 1 });
    await until(() => t.of("ack").some((m) => m.id === 2));
    expect([t.of("ack").map((m) => m.id), t.of("failed")]).toEqual([[2], []]);
  });
});

describe("handing the screen over", () => {
  it("takes what is held back first, and answers what that asked", async () => {
    const t = await start();
    t.open();
    t.write("\x1b[31mred\x1b[?2026h held\x1b[6n");
    expect(t.data()).toBe("");
    t.tell({ t: "serialize", id: 1, request: 6 });
    await until(() => t.of("serialized").length > 0);
    expect(t.said.filter((m) => m.t === "data" || m.t === "serialized").map((m) => m.t)).toEqual(["data", "serialized"]);
    const [{ request, bytes: saved }] = t.of("serialized");
    expect(request).toBe(6);
    // Whole and coloured: another terminal shows the same from it.
    const canvas = t.open(2);
    t.tell({ t: "write", id: 2, bytes: saved, token: 50 });
    await until(() => screen(canvas.gl!)[0] === "red held");
    expect(new TextDecoder().decode(t.of("serialized")[0].bytes)).toMatch(/\x1b\[0;38;5;1mred held/);
  });

  it.each([["that is still being taken", ""], ["held back in an update that never ended", "\x1b[?2026h"]])("waits for output %s", async (_name, held) => {
    const t = await start();
    t.open(1, { cols: 300, rows: 100 });
    t.write(`${held}${"漢\x1b[99999b".repeat(60)}\r\nthe end`);
    t.tell({ t: "serialize", id: 1, request: 6 });
    expect(t.of("serialized")).toEqual([]);
    await until(() => t.of("serialized").length > 0);
    expect(new TextDecoder().decode(t.of("serialized")[0].bytes)).toContain("the end");
  });
});

it("clearing keeps the prompt's row alone; a reset keeps nothing", async () => {
  const t = await start();
  t.open();
  t.write("1\r\n2\r\n3\r\n4\r\n5\r\n$ ls");
  t.tell({ t: "clear", id: 1 });
  expect((await t.rows()).filter(Boolean)).toEqual(["$ ls"]);
  t.tell({ t: "reset", id: 1 });
  t.said.length = 0;
  expect((await t.rows()).filter(Boolean)).toEqual([]);
});

it("a resize is told back with the grid as it is now", async () => {
  const t = await start();
  t.open();
  t.write("a long line of text\r\n");
  t.tell({ t: "resize", id: 1, cols: 7, rows: 5 });
  expect((await t.rows()).filter(Boolean)).toEqual(["a long ", "line of", " text"]);
  expect(t.of("state").at(-1)?.state).toMatchObject({ cols: 7, rows: 5 });
});

it("new colours are drawn with the next frame", async () => {
  const t = await start();
  const canvas = t.open();
  t.write("a");
  await until(() => screen(canvas.gl!)[0] === "a");
  expect(inked(canvas)[0][1]).toBe(0xffffffff);
  const theme = new Uint32Array(THEME_WORDS).fill(0xff332211);
  t.tell({ t: "theme", id: 1, theme });
  await until(() => inked(canvas)[0]?.[1] === 0xff332211);
});

it("a closed terminal gives its context back, and is not heard of again", async () => {
  const t = await start();
  holdTime();
  const canvas = t.open();
  t.write("text");
  t.tell({ t: "close", id: 1 });
  expect(canvas.gl!.lost).toBe(true);
  t.said.length = 0;
  t.write("more");
  t.tell({ t: "beat", id: null });
  vi.advanceTimersByTime(60_000);
  await Promise.resolve();
  expect(t.said).toEqual([]);
});
