// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * A real xterm shifted by part of a row (`src/lib/terminal/scrollFeel.ts`),
 * under both renderers: what is clicked, selected, searched, reported and
 * drawn there must be what the eye sees there.
 *
 * A row is found where it is on screen. The DOM renderer has an element for
 * each, so its rectangle and text are the picture itself, not this page's idea
 * of it; for WebGL the same arithmetic is used once the DOM arm has proved it.
 */
import { Terminal, type ILink } from "@xterm/xterm";
import { SearchAddon } from "@xterm/addon-search";
import { WebglAddon } from "@xterm/addon-webgl";
import "@xterm/xterm/css/xterm.css";
import "../src/lib/styles/terminal.css";
import { SUBROW_SETTLE_MS, createScrollFeel } from "../src/lib/terminal/scrollFeel";
import { wheelEvent } from "./scrollBench";

type Check = (name: string, assertion: () => unknown, detail?: () => unknown) => void;
type Renderer = "webgl" | "dom";

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

/**
 * The timer that brings a shift to rest, held until a check lets it go: on a
 * slow machine two frames can take longer than its 140 ms, and a check that
 * looks at a shift would find it gone. `live` leaves it to the clock.
 */
const rest = (() => {
  const set = globalThis.setTimeout;
  const clear = globalThis.clearTimeout;
  const waiting = new Map<number, () => void>();
  let ids = -1;
  let live = false;
  return {
    install() {
      globalThis.setTimeout = ((run: () => void, ms?: number, ...more: unknown[]) => {
        if (live || ms !== SUBROW_SETTLE_MS) return set(run, ms, ...more);
        waiting.set(ids, run);
        ids -= 1;
        return ids + 1;
      }) as typeof setTimeout;
      globalThis.clearTimeout = ((id?: number) => { if (id === undefined || !waiting.delete(id)) clear(id); }) as typeof clearTimeout;
    },
    remove() { globalThis.setTimeout = set; globalThis.clearTimeout = clear; },
    release() { const due = [...waiting.values()]; waiting.clear(); for (const run of due) run(); },
    async whileLive<T>(work: () => Promise<T>): Promise<T> { live = true; try { return await work(); } finally { live = false; } },
  };
})();
const frames = async (n: number) => { for (let i = 0; i < n; i += 1) await new Promise(requestAnimationFrame); };
const label = (n: number) => `row-${String(n).padStart(4, "0")}`;

async function open(host: HTMLElement, renderer: Renderer, { scrollback = 2_000, fontSize = 13, enabled = true } = {}) {
  const term = new Terminal({
    cols: 60, rows: 20, scrollback, fontFamily: "Menlo, monospace", fontSize, lineHeight: 1.15,
    allowProposedApi: true, smoothScrollDuration: 150,
  });
  const search = new SearchAddon();
  term.loadAddon(search);
  term.open(host);
  if (renderer === "webgl") term.loadAddon(new WebglAddon());
  // What is on screen is what the draws put there, each into its own rows. The
  // buffer is ahead of it, and its rows change number when old lines are dropped.
  const drawnText: string[] = [];
  term.onRender(({ start, end }) => {
    const { active } = term.buffer;
    for (let i = start; i <= end; i += 1) drawnText[i] = active.getLine(active.viewportY + i)?.translateToString(true) ?? "";
  });
  const feel = createScrollFeel(term, { enabled: () => enabled });
  const write = (text: string) => new Promise<void>((resolve) => term.write(text, resolve));
  await write(Array.from({ length: 300 }, (_, i) => `${label(i)} text https://example.test/${i}`).join("\r\n"));
  await frames(3);
  const screen = term.element!.querySelector<HTMLElement>(".xterm-screen")!;
  const cell = () => screen.getBoundingClientRect().height / term.rows;
  const shift = () => new DOMMatrixReadOnly(getComputedStyle(screen).transform).m42;
  /** The row at the middle of the pane as it is on screen: its text and its box. */
  const seen = (index = 10) => {
    if (renderer === "dom") {
      const row = screen.querySelectorAll<HTMLElement>(".xterm-rows > div")[index];
      const box = row.getBoundingClientRect();
      return { text: (row.textContent ?? "").trimEnd(), top: box.top, height: box.height };
    }
    const top = screen.getBoundingClientRect().top + index * cell();
    return { text: drawnText[index] ?? "", top, height: cell() };
  };
  /** xterm's own scroll position, px. It moves about 1.25 px for each of a wheel event's. */
  const scrollable = (Reflect.get(term, "_core") as { _viewport: { _scrollableElement: { getScrollPosition(): { scrollTop: number }; setScrollPosition(to: { scrollTop: number }): void } } })._viewport._scrollableElement;
  const position = () => scrollable.getScrollPosition().scrollTop;
  const moveTo = (scrollTop: number) => { scrollable.setScrollPosition({ scrollTop }); };
  /** How far down the page the text itself is, whatever its rows are numbered now. */
  const place = () => { const row = seen(); return row.top - Number(row.text.slice(4, 8)) * cell(); };
  const trackpad = (deltaY: number) => { screen.dispatchEvent(wheelEvent(deltaY, 3)); };
  /** Scrolls back until the rows on screen rest on no row boundary; the shift eases away 140 ms later. */
  const between = async () => {
    for (let tries = 0; tries < 20; tries += 1) {
      trackpad(-20.3);
      await frames(2);
      if (Math.abs(shift()) > 2) return true;
    }
    return false;
  };
  /** The shift is over, its easing included; a check after this fails if it never is. */
  const settled = async () => {
    await frames(1);
    rest.release();
    await frames(2);
    const end = performance.now() + 2_000;
    while (shift() !== 0 && performance.now() < end) await frames(1);
    await frames(2);
  };
  const point = (type: string, x: number, y: number, more: MouseEventInit = {}) => {
    const event = type.startsWith("pointer") ? PointerEvent : MouseEvent;
    (document.elementFromPoint(x, y) ?? screen).dispatchEvent(new event(type, { bubbles: true, cancelable: true, composed: true, view: window, clientX: x, clientY: y, ...more }));
  };
  const cellWidth = () => screen.getBoundingClientRect().width / term.cols;
  return { term, search, feel, write, screen, cell, cellWidth, shift, seen, place, position, moveTo, trackpad, between, settled, point, close() { feel.detach(); term.dispose(); host.replaceChildren(); } };
}

export async function shiftChecks(host: HTMLElement, check: Check) {
  // This page checks the shift itself, whatever the machine it runs on prefers.
  const systemMatchMedia = globalThis.matchMedia;
  const preferReducedMotion = (matches: boolean) => {
    globalThis.matchMedia = (query) => Object.defineProperty(systemMatchMedia.call(globalThis, query), "matches", { value: query.includes("prefers-reduced-motion") && matches });
  };
  preferReducedMotion(false);
  rest.install();
  const webgl = document.createElement("canvas").getContext("webgl2");
  check("this browser can create a WebGL2 context (half of the checks below need one)", () => !!webgl);
  for (const renderer of webgl ? ["dom", "webgl"] as const : ["dom"] as const) {
    const named: Check = (name, assertion, detail) => check(`${renderer}: ${name}`, assertion, detail && (() => JSON.stringify(detail())));
    const t = await open(host, renderer);
    const { term } = t;
    const left = () => t.screen.getBoundingClientRect().left;

    // ---- Moving
    {
      term.scrollLines(-50);
      await t.settled();
      const before = t.seen();
      let from = t.position();
      t.trackpad(-5);
      await frames(2);
      const after = t.seen();
      const asked = from - t.position();
      const moved = (after.top - before.top) + (Number(before.text.slice(4, 8)) - Number(after.text.slice(4, 8))) * t.cell();
      named("a trackpad event moves the rows as far as xterm scrolled, a part of a row", () => asked > 0 && asked < t.cell() && Math.abs(moved - asked) < 0.6, () => ({ moved, asked, before, after }));
      t.trackpad(-4);
      await t.settled();
      const rest = t.seen();
      from = t.position();
      named("at rest the rows are on whole rows", () => t.shift() === 0);
      t.trackpad(-2);
      await frames(2);
      const next = t.seen();
      const step = (next.top - rest.top) + (Number(rest.text.slice(4, 8)) - Number(next.text.slice(4, 8))) * t.cell();
      named("the next scroll starts from where the rows rest, with no jump", () => step > 0 && Math.abs(step - (from - t.position())) < 0.6, () => ({ step, asked: from - t.position() }));
    }

    {
      // On again before the easing ended: from where the rows are, not from where they were going.
      let worst = 0;
      let caught = 0;
      const lefts: number[] = [];
      for (let i = 0; i < 40 && caught < 5; i += 1) {
        t.trackpad(-3);
        await frames(2);
        rest.release();
        // The easing begins with the draw of the next row, most of a row away on the other
        // side. More than half a row must be left, or the row drawn stays the same one. A slow
        // machine may be past that by its next frame, and tries again.
        for (let k = 0; k < 4 && t.shift() >= 0; k += 1) await frames(1);
        const left = -t.shift();
        const under = left > t.cell() * 0.55;
        const at = t.place();
        // Two events in one frame: what is left of the easing counts once. xterm
        // makes 2.5 px of each and rounds that up.
        t.trackpad(-2);
        t.trackpad(-2);
        await frames(2);
        if (under) { caught += 1; lefts.push(Math.round(left)); worst = Math.max(worst, Math.abs(t.place() - at - 6)); }
        await t.settled();
      }
      named("scrolling on while the rows ease to rest skips nothing", () => caught > 0 && worst < 0.7, () => ({ worst, caught, lefts }));
    }
    for (const [way, delta] of [["up", -1], ["down", 1]] as const) await rest.whileLive(async () => {
      const { place } = t;
      let back = 0;
      for (let i = 0; i < 6; i += 1) {
        for (let k = 0; k < 4; k += 1) { t.trackpad(delta * (2.7 + i * 0.9)); await frames(1); }
        let last = place();
        const end = performance.now() + 450;
        while (performance.now() < end) {
          await frames(1);
          const now = place();
          back = Math.max(back, (now - last) * delta);
          last = now;
        }
      }
      named(`a scroll ${way} comes to rest without drifting back`, () => back < 0.6 && t.shift() === 0, () => ({ back, shift: t.shift() }));
    });
    for (const [where, up] of [["at the bottom", 0], ["further up", -60]] as const) await rest.whileLive(async () => {
      term.scrollLines(up === 0 ? 10_000 : up);
      await t.settled();
      const lines = term.buffer.active.baseY;
      t.trackpad(-3);
      await t.write("\r\nprinting");
      // One line a frame, never 140 ms apart: the shift has to end by itself.
      const began = performance.now();
      let printed = 0;
      while ((printed < 30 || performance.now() < began + 900) && performance.now() < began + 15_000) { void t.write(`\r\nprinting ${printed++}`); await frames(1); }
      const shift = t.shift();
      const { viewportY, baseY } = term.buffer.active;
      named(`${where}, a nudge comes to rest while a program keeps printing`, () => baseY > lines + 10 && shift === 0 && (up !== 0 || viewportY === baseY), () => ({ shift, printed, viewportY, baseY }));
    });
    term.scrollToLine(240);
    await t.settled();

    {
      // Lines written as one synchronized update are there before xterm has measured them, and
      // it does so in the middle of the next scroll that crosses a row.
      let worst = 0;
      for (let i = 0; i < 4; i += 1) {
        await t.write("\x1b[?2026h\r\nat\r\nonce\x1b[?2026l");
        const from = t.position();
        const at = t.place();
        t.trackpad(-11.2);
        const asked = from - t.position();
        await frames(2);
        worst = Math.max(worst, Math.abs(t.place() - at - asked));
        await t.settled();
      }
      named("a scroll right after a synchronized update moves as far as it was asked", () => worst < 0.7, () => ({ worst }));
    }

    // ---- Selecting, clicking
    for (const [where, fraction] of [["upper", 0.12], ["lower", 0.88]] as const) {
      const shifted = await t.between();
      const row = t.seen();
      const y = row.top + row.height * fraction;
      const x = left() + 1;
      t.point("pointerdown", x, y, { button: 0, buttons: 1, detail: 1 });
      t.point("mousedown", x, y, { button: 0, buttons: 1, detail: 1 });
      const end = left() + t.cellWidth() * 8;
      t.point("mousemove", end, y, { button: 0, buttons: 1 });
      t.point("mouseup", end, y, { button: 0 });
      const got = term.getSelection();
      named(`a drag over the ${where} edge of a row between two positions selects that row's text`, () => shifted && got === row.text.slice(0, 8), () => ({ shifted, got, row }));
      term.clearSelection();
      await t.settled();
    }
    {
      let opened = "";
      const provider = term.registerLinkProvider({
        provideLinks(y, give) {
          const text = term.buffer.active.getLine(y - 1)?.translateToString(true) ?? "";
          const at = text.indexOf("https://");
          const link: ILink = { text: text.slice(at), range: { start: { x: at + 1, y }, end: { x: text.length, y } }, activate: (_event, uri) => { opened = uri; } };
          give(at < 0 ? undefined : [link]);
        },
      });
      const shifted = await t.between();
      const row = t.seen();
      const [x, y] = [left() + t.cellWidth() * 20, row.top + row.height * 0.88];
      t.point("mousemove", x, y);
      await frames(1);
      t.point("mousedown", x, y, { button: 0, buttons: 1, detail: 1 });
      t.point("mouseup", x, y, { button: 0, detail: 1 });
      named("a click opens the link that is under the pointer", () => shifted && opened !== "" && row.text.endsWith(opened), () => ({ shifted, opened, row }));
      provider.dispose();
      term.clearSelection();
      await t.settled();
    }

    // ---- Search
    {
      const target = term.buffer.active.viewportY + 8;
      const wanted = term.buffer.active.getLine(target)!.translateToString(true).slice(0, 8);
      t.search.findNext(wanted, { decorations: { matchOverviewRuler: "#888", activeMatchColorOverviewRuler: "#fff", matchBackground: "#554400", activeMatchBackground: "#aa8800" } });
      await t.settled();
      t.trackpad(-5);
      await frames(2);
      const mark = t.screen.querySelector(".xterm-decoration-container .xterm-decoration")?.getBoundingClientRect();
      const row = t.seen(target - term.buffer.active.viewportY);
      named("a search highlight stays on its match", () => t.shift() !== 0 && row.text.startsWith(wanted) && mark && Math.abs(mark.top - row.top) < 1, () => ({ shift: t.shift(), mark: mark?.top, row, wanted }));
      t.search.clearDecorations();
      term.clearSelection();
      await t.settled();
    }

    // ---- Output
    {
      const shifted = await t.between();
      const before = t.seen();
      await t.write("\r\nmore output\r\nand more");
      await frames(2);
      const after = t.seen();
      named("output does not move rows that are scrolled back between two positions", () => shifted && after.text === before.text && Math.abs(after.top - before.top) < 1, () => ({ shifted, before, after }));
      t.trackpad(100_000);
      await t.settled();
      const { viewportY, baseY } = term.buffer.active;
      const pane = term.element!.querySelector(".xterm-scrollable-element")!.getBoundingClientRect();
      const last = t.seen(term.rows - 1);
      named("the very bottom shows the last row whole", () => viewportY === baseY && t.shift() === 0 && last.text === "and more" && last.top + last.height <= pane.bottom + 0.5, () => ({ viewportY, baseY, last, bottom: pane.bottom }));
      let restyled = 0;
      const watch = new MutationObserver((changes) => { restyled += changes.length; });
      watch.observe(t.screen, { attributes: true, attributeFilter: ["style"] });
      for (let i = 0; i < 30; i += 1) { await t.write(`\r\nnew ${i}`); await frames(1); }
      named("a view at the bottom follows new output, and is never shifted by it", () => term.buffer.active.viewportY === term.buffer.active.baseY && restyled === 0 && t.seen(term.rows - 1).text === "new 29", () => ({ restyled, last: t.seen(term.rows - 1) }));
      watch.disconnect();
      if (renderer === "dom") {
        const cursor = t.screen.querySelector(".xterm-cursor")?.getBoundingClientRect();
        named("the cursor is on the last row", () => cursor && Math.abs(cursor.top - t.seen(term.rows - 1).top) < 2, () => cursor?.top);
      }
    }

    // ---- Programs
    {
      const shifted = await t.between();
      await t.write("\x1b[?1049h\x1b[Hfull screen");
      await frames(2);
      named("the alternate screen is drawn unshifted at once", () => shifted && t.shift() === 0 && t.seen(0).text === "full screen", () => ({ shifted, shift: t.shift(), text: t.seen(0).text }));
      const sent: string[] = [];
      const stop = term.onData((data) => sent.push(data));
      await t.write("\x1b[?1000h\x1b[?1006h");
      const row = t.seen(6);
      const [x, y] = [left() + t.cellWidth() * 4.5, row.top + row.height / 2];
      t.point("mousedown", x, y, { button: 0, buttons: 1, detail: 1 });
      t.point("mouseup", x, y, { button: 0, detail: 1 });
      t.screen.dispatchEvent(new WheelEvent("wheel", { deltaY: -120, bubbles: true, cancelable: true, clientX: x, clientY: y }));
      await frames(2);
      named("a program that reads the mouse is told the cell under it, wheel included, and is not shifted", () => sent.join("").startsWith("\x1b[<0;5;7M\x1b[<0;5;7m\x1b[<64;5;7M") && t.shift() === 0, () => ({ sent: JSON.stringify(sent), shift: t.shift() }));
      stop.dispose();
      await t.write("\x1b[?1000l\x1b[?1006l\x1b[?1049l");
      await t.settled();
      await t.between();
      await t.write("\x1b[?1000h\x1b[?1006h");
      await t.settled();
      const back: string[] = [];
      const stopBack = term.onData((data) => back.push(data));
      const at = t.seen(6);
      t.point("mousedown", left() + t.cellWidth() * 4.5, at.top + at.height / 2, { button: 0, buttons: 1, detail: 1 });
      t.point("mouseup", left() + t.cellWidth() * 4.5, at.top + at.height / 2, { button: 0, detail: 1 });
      named("nor when it starts reading the mouse in the middle of a scroll", () => t.shift() === 0 && back.join("") === "\x1b[<0;5;7M\x1b[<0;5;7m", () => ({ shift: t.shift(), back: JSON.stringify(back) }));
      stopBack.dispose();
      await t.write("\x1b[?1000l\x1b[?1006l");
    }

    // ---- Size
    for (const [name, change] of [
      ["a larger font", () => { term.options.fontSize = 17; }],
      ["a smaller font", () => { term.options.fontSize = 12; }],
      ["a resize", () => { term.resize(50, 14); }],
    ] as const) {
      const shifted = await t.between();
      const top = t.seen(0).text;
      change();
      await t.settled();
      const pane = term.element!.querySelector(".xterm-scrollable-element")!.getBoundingClientRect();
      named(`${name} in the middle of a scroll ends on whole rows`, () => shifted && t.shift() === 0 && Math.abs(t.seen(0).top - pane.top) < 1, () => ({ shifted, shift: t.shift(), top: t.seen(0).top, pane: pane.top }));
      if (!name.includes("resize")) named(`${name} keeps the row at the top`, () => t.seen(0).text === top, () => ({ top, now: t.seen(0).text }));
      const from = t.position();
      t.trackpad(-3);
      await frames(2);
      named(`and the next scroll after ${name} starts from there`, () => t.shift() > 0 && Math.abs(t.shift() - (from - t.position())) < 0.6, () => ({ shift: t.shift(), asked: from - t.position() }));
      await t.settled();
    }

    // ---- Rest
    {
      let drawn = 0;
      let restyled = 0;
      const stop = term.onRender(() => { drawn += 1; });
      const watch = new MutationObserver((changes) => { restyled += changes.length; });
      watch.observe(t.screen, { attributes: true, attributeFilter: ["style"] });
      await sleep(600);
      named("nothing is drawn or restyled while it rests", () => drawn === 0 && restyled === 0, () => ({ drawn, restyled }));
      stop.dispose();
      watch.disconnect();
    }
    t.close();
  }

  // A full history drops a line for every new one, and xterm answers each with
  // a whole-row position: a slow scroll and a glide were lost to it.
  const travelled = async (scrollback: number, input: "trackpad" | "wheel", enabled = true) => {
    const t = await open(host, "dom", { scrollback, enabled });
    const { place } = t;
    t.term.scrollLines(-60);
    await t.settled();
    const start = place();
    let last = start;
    let largest = 0;
    let shifted = 0;
    for (let i = 0; i < 40; i += 1) {
      void t.write(`\r\n${label(300 + i * 2)}\r\n${label(301 + i * 2)}`);
      if (input === "trackpad") t.trackpad(-4);
      else if (i === 0) t.screen.dispatchEvent(wheelEvent(-100, 1.2));
      await frames(1);
      largest = Math.max(largest, Math.abs(place() - last));
      last = place();
      shifted = Math.max(shifted, Math.abs(t.shift()));
    }
    await t.settled();
    const result = { moved: place() - start, largest, shifted, cell: t.cell() };
    t.close();
    return result;
  };
  for (const input of ["trackpad", "wheel"] as const) {
    const roomy = await travelled(2_000, input);
    const full = await travelled(200, input);
    check(`${input}: scrolls as far while output streams into a full history as into one with room`, () => roomy.moved > 2 * roomy.cell && Math.abs(full.moved - roomy.moved) <= roomy.cell + 0.6, () => JSON.stringify({ roomy, full }));
    if (input === "trackpad") check("trackpad: and in even steps, not whole rows, in both", () => full.largest < full.cell * 0.5 && roomy.largest < roomy.cell * 0.5, () => JSON.stringify({ roomy, full }));
  }
  {
    const off = await travelled(200, "trackpad", false);
    check("with the setting off nothing is shifted, and a full history still scrolls", () => off.shifted === 0 && off.moved > 5 * off.cell, () => JSON.stringify(off));
  }

  // Reading further up while old lines are dropped: the text under the eye stays
  // where it is, at rest on a row and after a scroll came to rest again.
  // 15 px text has rows of half a pixel's height on a display of ratio 2.
  for (const renderer of webgl ? ["dom", "webgl"] as const : ["dom"] as const) for (const fontSize of [13, 15]) {
    const t = await open(host, renderer, { scrollback: 200, fontSize });
    const { place } = t;
    t.term.scrollLines(-40);
    await t.settled();
    let next = 300;
    /** Prints `lines` lines, some every frame, and says how far the text strayed from where it began and where it ended. */
    const strays = async (lines: number) => {
      const began = place();
      const from = t.term.buffer.active.viewportY;
      let most = 0;
      for (const end = next + lines; next < end;) {
        void t.write(`\r\n${label(next++)}\r\n${label(next++)}\r\n${label(next++)}`);
        await frames(1);
        most = Math.max(most, Math.abs(place() - began));
      }
      await frames(3);
      return { most, left: Math.abs(place() - began), dropped: from - t.term.buffer.active.viewportY };
    };
    const resting = await strays(60);
    check(`${renderer}, ${fontSize} px: text being read stays put while a full history drops lines`, () => resting.dropped === 60 && resting.most < 0.6 && resting.left < 0.6, () => JSON.stringify(resting));
    // At places between two rows, held there; just off the middle is where a
    // rounding error turns into another row.
    const worst = { most: 0, left: 0, dropped: 0, places: 0 };
    for (const part of [-0.49, -0.3, -0.1, 0.1, 0.3, 0.49]) {
      t.moveTo((t.term.buffer.active.viewportY + part) * t.cell());
      await frames(2);
      if (t.shift() === 0) continue;
      const here = await strays(6);
      worst.most = Math.max(worst.most, here.most);
      worst.left = Math.max(worst.left, here.left);
      worst.dropped += here.dropped;
      worst.places += 1;
    }
    check(`${renderer}, ${fontSize} px: and between two rows`, () => worst.places === 6 && worst.dropped === worst.places * 6 && worst.most < 0.6 && worst.left < 0.6, () => JSON.stringify(worst));
    t.close();
  }
  {
    const t = await open(host, "dom", { scrollback: 200 });
    t.trackpad(-3);
    await t.settled();
    const { viewportY, baseY } = t.term.buffer.active;
    await t.write("\r\nlast line");
    await frames(2);
    check("a nudge at the very bottom goes back there and keeps following output", () => viewportY === baseY && t.seen(19).text === "last line", () => JSON.stringify({ viewportY, baseY, last: t.seen(19) }));
    t.close();
  }

  // The system asks for less motion: whole rows, as before.
  preferReducedMotion(true);
  try {
    const t = await open(host, "dom");
    let shifts = 0;
    for (let i = 0; i < 12; i += 1) { t.trackpad(-7.3); await frames(1); if (t.shift() !== 0) shifts += 1; }
    check("reduced motion: the view scrolls by whole rows and is never shifted", () => shifts === 0 && t.term.buffer.active.viewportY < t.term.buffer.active.baseY, () => ({ shifts }));
    t.close();
  } finally { globalThis.matchMedia = systemMatchMedia; rest.remove(); }
}
