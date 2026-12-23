// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * A Rust terminal end to end: the real worker, module and GPU context, fed the
 * same bytes as an xterm beside it. What a session reads back must be equal.
 */
import { Terminal } from "@xterm/xterm";
import { Unicode11Addon } from "@xterm/addon-unicode11";
import { CORPORA, messages } from "./engineCorpora";
import { terminalPort } from "../src/lib/terminal/rust/connection";
import { RustTerminal } from "../src/lib/terminal/rust/rustTerminal";
import { wheelEvent } from "./scrollBench";

type Check = (name: string, assertion: () => unknown, detail?: () => unknown) => void;
const [COLS, ROWS, HISTORY] = [100, 24, 500];

const written = (term: Pick<RustTerminal, "write"> | Terminal, data: string | Uint8Array) =>
  new Promise<void>((resolve) => term.write(typeof data === "string" ? data : data.slice(), resolve));
const frames = async (n: number) => { for (let i = 0; i < n; i += 1) await new Promise(requestAnimationFrame); };
/** Waits for the worker's side to agree, ten seconds at most: without a graphics card it draws on the processor. */
async function until(ready: () => boolean, ms = 10_000) {
  const end = performance.now() + ms;
  while (!ready() && performance.now() < end) await frames(1);
}

function open(host: HTMLElement, cols = COLS, rows = ROWS) {
  const term = new RustTerminal(terminalPort, {
    fontFamily: "Menlo, monospace", fontSize: 13, lineHeight: 1.15, scrollback: HISTORY, theme: { background: "#141a29", foreground: "#e9edf8" },
    macOptionIsMeta: false, smooth: true, mac: true, openLink: () => {}, hoverLink: () => {},
  }, { cols, rows });
  const failures: string[] = [];
  const sent: string[] = [];
  term.onFailure((reason) => failures.push(reason));
  term.onData((text) => sent.push(text));
  term.open(host);
  return { term, failures, sent };
}

function xterm(cols = COLS, rows = ROWS) {
  const term = new Terminal({ cols, rows, scrollback: HISTORY, allowProposedApi: true });
  term.loadAddon(new Unicode11Addon());
  term.unicode.activeVersion = "11";
  return term;
}

interface Reads { buffer: { active: { length: number; cursorX: number; cursorY: number; getLine(n: number): { isWrapped: boolean; translateToString(trim: boolean): string } | undefined } } }
const picture = ({ buffer: { active } }: Reads) => [
  `cursor ${active.cursorX},${active.cursorY} of ${active.length} rows`,
  ...Array.from({ length: active.length }, (_, i) => { const row = active.getLine(i); return `${row?.isWrapped ? "+" : " "}${row?.translateToString(true)}`; }),
];
const firstDifference = (a: string[], b: string[]) => {
  const at = a.findIndex((row, i) => row !== b[i]);
  return at < 0 && a.length === b.length ? null : { at, rust: a[at], xterm: b[at], lengths: [a.length, b.length] };
};

/** Share of the pane's pixels with ink on them. A cell with the default background is left clear, for the page to show through. */
function inked(term: RustTerminal): number {
  const source = term.element.querySelector("canvas");
  if (!source) return 0;
  const copy = Object.assign(document.createElement("canvas"), { width: source.width, height: source.height });
  const context = copy.getContext("2d", { willReadFrequently: true });
  if (!context) return 0;
  context.drawImage(source, 0, 0);
  const { data } = context.getImageData(0, 0, copy.width, copy.height);
  let other = 0;
  for (let i = 0; i < data.length; i += 4) if (data[i + 3] > 64) other += 1;
  return other / (data.length / 4);
}

/** The background colours in the middle of every row as painted, clear ones left out. */
function rowColours(term: RustTerminal): Set<string> {
  const source = term.element.querySelector("canvas");
  if (!source) return new Set();
  const copy = Object.assign(document.createElement("canvas"), { width: 1, height: source.height });
  const context = copy.getContext("2d", { willReadFrequently: true });
  if (!context) return new Set();
  context.drawImage(source, source.width / 2, 0, 1, source.height, 0, 0, 1, source.height);
  const { data } = context.getImageData(0, 0, 1, source.height);
  const found = new Set<string>();
  for (let row = 0; row < term.rows; row += 1) {
    const at = Math.floor(((row + 0.5) * source.height) / term.rows) * 4;
    if (data[at + 3] > 64) found.add(`${data[at]},${data[at + 1]},${data[at + 2]}`);
  }
  return found;
}

const SCRIPTS: Record<string, string> = {
  "wrapped lines": `${"word ".repeat(60)}\r\nnext\r\n`,
  "wide characters and marks at the edge": `${"x".repeat(COLS - 1)}終端\r\ne\u0301e\u0301 🚀 한국어\r\n`,
  "erase and insert": "one\r\ntwo\r\nthree\x1b[2;2H\x1b[K\x1b[1;1H\x1b[2@AB\x1b[3;1H\x1b[L\x1b[1P",
  "a scroll region": `\x1b[5;10r\x1b[10;1H${"line\r\n".repeat(8)}\x1b[r\x1b[24;1Hend`,
  "tabs and carriage returns": "a\tb\tc\rX\r\n\x1b[3g\x1b[1;5H\x1bH\r\tT",
  "line drawing": "\x1b(0lqqk\r\nx  x\r\nmqqj\x1b(B done",
  "the alternate screen and back": "before\x1b[?1049h\x1b[2J\x1b[5;5Hinside\x1b[?1049lafter",
};

/** Asked here, not of the app: only this page's own "no" makes it check what is left without WebGL2. */
const webgl2 = () => typeof OffscreenCanvas !== "function" || new OffscreenCanvas(1, 1).getContext("webgl2") !== null;

/**
 * The engine where nothing can be drawn. The app does not start it there, unless the page has WebGL2 and
 * the worker has not. Then the terminal goes on in xterm, and nothing the program or the person sent is lost.
 */
async function withoutWebgl(host: HTMLElement, check: Check) {
  const { term, failures, sent } = open(host);
  const other = xterm();
  const output = [...Array.from({ length: 60 }, (_, i) => `line ${i}\r\n`), `${"long ".repeat(50)}\r\n`, "\x1b[31m終端\x1b[0m $ "];
  const order: number[] = [];
  await Promise.all(output.map((data, i) => Promise.all([written(term, data).then(() => order.push(i)), written(other, data)])));
  await until(() => failures.length > 0);
  await frames(4);
  check("without WebGL2 the worker says so, once", () => failures.length === 1 && failures[0].includes("WebGL2 is not available"), () => failures);
  check("it still takes what the program prints, and hands each write's credit back in order", () => order.length === output.length && order.every((n, i) => n === i), () => order);
  await term.load();
  check("what was printed can be read as in xterm, history and all", () => firstDifference(picture(term), picture(other)) === null, () => firstDifference(picture(term), picture(other)));
  await written(term, "\x1b[6n");
  await until(() => sent.length > 0);
  check("the program's question is answered", () => /^\x1b\[\d+;\d+R$/.test(sent.join("")), () => sent);
  sent.length = 0;
  for (const key of "typed") term.input(key);
  await term.inputSent(2_000);
  check("what is typed reaches the program", () => sent.join("") === "typed" && term.unsentInput.typed === 0, () => sent);
  const saved = await term.serialize();
  const next = xterm();
  if (saved) await written(next, saved);
  check("the screen and the history go over to the standard engine whole", () => saved !== null && firstDifference(picture(next), picture(other)) === null, () => firstDifference(picture(next), picture(other)));
  term.dispose();
  other.dispose();
  next.dispose();
}

/** How long the first picture may take. */
const FIRST_PICTURE_MS = 10_000;

const canvasSize = (term: RustTerminal) => { const at = term.element.querySelector("canvas"); return at && [at.width, at.height]; };

/** What draws WebGL here: a graphics card, or a program that does its work. */
function drawnBy(): unknown {
  const gl = new OffscreenCanvas(1, 1).getContext("webgl2");
  const info = gl?.getExtension("WEBGL_debug_renderer_info");
  return gl && info ? gl.getParameter(info.UNMASKED_RENDERER_WEBGL) : null;
}

/** Whether the processor does the graphics card's work, going by the names such drivers have. */
const drawnInSoftware = () => /swiftshader|llvmpipe|softpipe|basic render/i.test(String(drawnBy()));

/** A worker clears a canvas to red with the engine's own context options: the pixel this page reads of it, null when it answers nothing. */
async function plainWorkerCanvas(): Promise<{ inTheWorker: number[]; onThePage: number[] } | null> {
  const canvas = Object.assign(document.createElement("canvas"), { width: 8, height: 8 });
  document.body.append(canvas);
  const url = URL.createObjectURL(new Blob([`onmessage = ({ data }) => {
    const gl = data.getContext("webgl2", { alpha: true, premultipliedAlpha: true, antialias: false, depth: false, stencil: false, preserveDrawingBuffer: true, powerPreference: "low-power" });
    gl.clearColor(1, 0, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT);
    const px = new Uint8Array(4); gl.readPixels(1, 1, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, px);
    requestAnimationFrame(() => postMessage([...px]));
  };`], { type: "text/javascript" }));
  const worker = new Worker(url);
  try {
    const answer = new Promise<number[] | null>((resolve) => {
      worker.onmessage = ({ data }: MessageEvent<number[]>) => resolve(data);
      worker.onerror = () => resolve(null);
      setTimeout(resolve, 3_000, null);
    });
    const off = canvas.transferControlToOffscreen();
    worker.postMessage(off, [off]);
    const inTheWorker = await answer;
    if (!inTheWorker) return null;
    await new Promise((resolve) => setTimeout(resolve, 1_000));
    const context = Object.assign(document.createElement("canvas"), { width: 8, height: 8 }).getContext("2d", { willReadFrequently: true });
    context?.drawImage(canvas, 0, 0);
    return { inTheWorker, onThePage: [...(context?.getImageData(1, 1, 1, 1).data ?? [])] };
  } finally {
    worker.terminate();
    URL.revokeObjectURL(url);
    canvas.remove();
  }
}

/** What was left out here, and why; empty when every check ran. `note` is told what was measured. */
export async function workerChecks(host: HTMLElement, report: Check, note: (seen: string) => void = () => {}): Promise<string[]> {
  const skipped: string[] = [];
  const check: Check = (name, assertion, detail) => report(name, assertion, detail && (() => JSON.stringify(detail())));
  if (!webgl2()) {
    await withoutWebgl(host, check);
    return ["everything the worker draws, and its comparison with xterm on every corpus (this web view has no WebGL2 for a worker)"];
  }
  const inSoftware = drawnInSoftware();
  {
    const { term, failures } = open(host);
    const order: number[] = [];
    await Promise.all([1, 2, 3].map((n) => written(term, `${n}`).then(() => order.push(n))));
    check("the worker compiles its module, and hands each write's credit back in order", () => failures.length === 0 && order.join() === "1,2,3", () => ({ failures, order }));
    if (failures.length) { term.dispose(); return skipped; }
    await written(term, `\r\n${"M".repeat(COLS)}\r\n`.repeat(8));
    // The first picture comes when the GPU programs are built: without a graphics card that takes a while.
    const from = performance.now();
    let share = 0;
    do { await frames(1); share = inked(term); } while (share <= 0.02 && performance.now() - from < FIRST_PICTURE_MS);
    const took = Math.round(performance.now() - from);
    const seen = { share, took, drawnBy: drawnBy(), canvas: canvasSize(term), failures };
    note(`first picture ${JSON.stringify(seen)}`);
    // Whether the engine drew nothing or this page cannot read what a worker draws.
    const plain = share > 0.02 ? null : await plainWorkerCanvas();
    check("text reaches the canvas", () => share > 0.02 && share < 0.6, () => ({ ...seen, aPlainWorkerCanvasReads: plain }));
    term.dispose();
  }

  // A worker may have four WebGL contexts, and each terminal needs one: a fifth took the first one's, which then stood still.
  const started: Worker[] = [];
  const PageWorker = window.Worker;
  window.Worker = class extends PageWorker { constructor(url: string | URL, options?: WorkerOptions) { super(url, options); started.push(this); } };
  type Opened = ReturnType<typeof open>;
  let light = false;
  /** Fills or empties the screen of each, and names those whose picture did not follow. */
  const standing = async (all: Opened[]) => {
    light = !light;
    const share = light ? (ink: number) => ink > 0.1 : (ink: number) => ink > 0 && ink < 0.06;
    await Promise.all(all.map(({ term }) => written(term, `\x1b[2J\x1b[H${`${(light ? "M" : ".").repeat(COLS)}\r\n`.repeat(12)}`)));
    await until(() => all.every(({ term }) => share(inked(term))));
    return all.flatMap(({ term, failures }) => (share(inked(term)) && failures.length === 0 ? [] : [[term.id, inked(term), failures.join()]]));
  };
  const close = (all: Opened[]) => { for (const { term } of all) term.dispose(); };
  for (const count of [4, 5, 8, 12, 20]) {
    const all = Array.from({ length: count }, () => open(host));
    const still = [...await standing(all), ...await standing(all)];
    check(`${count} terminals opened at once each show what is printed next`, () => still.length === 0, () => ({ still }));
    close(all);
  }
  {
    const stay = Array.from({ length: 3 }, () => open(host));
    const still = await standing(stay);
    for (let i = 0; i < 12; i += 1) { const one = open(host); still.push(...await standing([one])); close([one]); }
    still.push(...await standing(stay), ...await standing(stay));
    check("three terminals go on while a fourth is opened and closed twelve times", () => still.length === 0, () => ({ still }));
    close(stay);
  }
  {
    const all = Array.from({ length: 8 }, () => open(host));
    const still = await standing(all);
    for (let i = 0; i < 60; i += 1) {
      close(all.splice((i * 5) % 8, 1));
      all.push(open(host));
      await written(all.at(-1)!.term, "x");
      if (i % 10 === 9) still.push(...await standing(all));
    }
    check("so do eight, of which one is closed and another opened sixty times", () => still.length === 0, () => ({ still }));
    close(all);
  }
  {
    // Four large ones that change in every frame, closed at once: their worker must not be busy for long with
    // frames that nobody will see.
    const large = Array.from({ length: 4 }, () => open(host, 300, 100));
    for (let k = 0; k < 40; k += 1) {
      for (const { term } of large) void written(term, `\x1b[H${String.fromCharCode(65 + (k % 26)).repeat(300 * 99)}`);
      await frames(1);
    }
    const last = large.pop()!;
    const from = performance.now();
    close(large);
    // Answered once the worker has closed the three.
    await written(last.term, "x");
    const took = Math.round(performance.now() - from);
    note(`closing three of four large terminals that were drawing took ${took} ms`);
    check("closing large terminals in the middle of their drawing does not hold up the one that stays", () => took < 15_000 && last.failures.length === 0, () => ({ took, failures: last.failures }));
    close([last]);
  }
  {
    // One that fails as it opens has had its place all the same.
    const stay = Array.from({ length: 3 }, () => open(host));
    const still = await standing(stay);
    for (let i = 0; i < 5; i += 1) {
      const bad = open(host);
      bad.term.options.fontSize = 0;
      await until(() => bad.failures.length > 0);
      close([bad]);
    }
    still.push(...await standing(stay), ...await standing(stay));
    check("and three, while five others fail at once", () => still.length === 0, () => ({ still }));
    close(stay);
  }
  {
    const all = Array.from({ length: 9 }, () => open(host));
    await standing(all);
    // The last worker that was started draws the last of them.
    started.at(-1)!.dispatchEvent(new ErrorEvent("error", { message: "it crashed, says the check" }));
    const hit = all.filter(({ failures }) => failures.length > 0), rest = all.filter(({ failures }) => failures.length === 0);
    const late = open(host);
    // One that is refused is told so, and takes nothing.
    await until(() => late.failures.length > 0 || late.term.buffer.active.length > 0);
    await frames(5);
    const drawn = late.failures.length === 0 ? [...rest, late] : rest;
    const still = [...await standing(drawn), ...await standing(drawn)];
    check("a worker that crashes takes only its own terminals with it, and the next terminal is drawn by a new one", () => hit.length > 0 && hit.length <= 4 && hit.includes(all.at(-1)!) && still.length === 0 && late.failures.length === 0, () => ({ hit: hit.map(({ term, failures }) => [term.id, failures.join()]), still, late: late.failures }));
    close([...all, late]);
  }
  /** Opens terminals until one is the first of a new worker: that one has places left, and no other has. */
  const untilNewWorker = () => {
    const all: Opened[] = [];
    for (const before = started.length; started.length === before;) all.push(open(host));
    return all;
  };
  {
    const all = untilNewWorker();
    const last = all.at(-1)!, worker = started.at(-1)!;
    await standing(all);
    await written(last.term, "\x1b[2J\x1b[H");
    await until(() => inked(last.term) < 0.03);
    worker.postMessage("no frame ends");
    for (let i = 0; i < 10; i += 1) { await written(last.term, `${i}`); await frames(2); }
    const from = performance.now();
    await written(last.term, `\x1b[2J\x1b[H${`${"M".repeat(COLS)}\r\n`.repeat(12)}`);
    await until(() => inked(last.term) > 0.1, 20_000);
    const waited = Math.round(performance.now() - from), ink = inked(last.term);
    note(`where no frame is ever reported finished, the picture came after ${waited} ms`);
    // It draws freely from then on: not three pictures, and the next wait.
    const again = performance.now();
    for (let i = 0; i < 4; i += 1) { await standing([last]); }
    const next = Math.round(performance.now() - again);
    check("a terminal does not stand still where the browser never says that a frame is finished", () => ink > 0.1 && next < 5_000 && last.failures.length === 0, () => ({ waited, ink, next, failures: last.failures }));
    worker.postMessage("frames end");
    close(all);
  }
  {
    const all = untilNewWorker();
    const stalled = all.at(-1)!;
    await standing(all);
    let silent = false;
    stalled.term.onSlow((slow) => { silent = slow; });
    started.at(-1)!.postMessage("stall");
    void written(stalled.term, "behind the work");
    await until(() => silent);
    const seen = silent;
    const late = open(host);
    const still = await standing([late]);
    const meanwhile = silent;
    check("a terminal opened while a worker does not answer is drawn by another one, at once", () => seen && meanwhile && still.length === 0, () => ({ seen, meanwhile, still }));
    await until(() => !silent);
    all.push(late, open(host));
    const after = await standing(all);
    check("and the worker that did not answer goes on, with all its terminals", () => !silent && after.length === 0, () => ({ silent, after }));
    close(all);
  }
  window.Worker = PageWorker;

  {
    const { term } = open(host);
    const other = xterm();
    const both = (text: string) => Promise.all([written(term, text), written(other, text)]);
    const seen: number[][] = [];
    const look = async () => { await until(() => term.buffer.active.viewportY === other.buffer.active.viewportY); await frames(6); seen.push([term.buffer.active.viewportY, other.buffer.active.viewportY]); };
    await both(Array.from({ length: 100 }, (_, i) => `line ${i}\r\n`).join(""));
    await until(() => term.buffer.active.baseY > 0);
    term.scrollToLine(20);
    other.scrollToLine(20);
    await look();
    for (const text of ["\x1b[?1049hinside", "\x1b[?1049l", "more\r\n", "\x1b[?1049h\x1b[?1049lmore\r\n"]) { await both(text); await look(); }
    check("someone who reads further up is still there after a program used the alternate screen, as in xterm", () => seen.map(String).join(" ") === "20,20 0,0 20,20 20,20 20,20", () => seen);
    for (const one of [term, other]) one.dispose();
  }

  const cases: [string, Uint8Array[]][] = [
    ...Object.entries(SCRIPTS).map(([name, text]): [string, Uint8Array[]] => [name, [new TextEncoder().encode(text)]]),
    ...CORPORA.map((name): [string, Uint8Array[]] => [`the ${name} corpus`, messages(name, 192 * 1024, COLS, ROWS)]),
  ];
  for (const [name, data] of cases) {
    const { term, failures } = open(host);
    const other = xterm();
    for (const part of data) await Promise.all([written(term, part), written(other, part)]);
    await term.load();
    const [ours, theirs] = [picture(term), picture(other)];
    check(`${name}: every row, wrap and the cursor equal xterm's`, () => failures.length === 0 && firstDifference(ours, theirs) === null, () => ({ failures, ...firstDifference(ours, theirs) }));
    const saved = await term.serialize();
    const again = xterm();
    if (saved) await written(again, saved);
    const replayed = picture(again);
    // The oldest row of a full history may be the rest of a line whose start is gone; no output can say so.
    const expected = theirs.map((row, i) => (i === 1 ? ` ${row.slice(1)}` : row));
    check(`${name}: replaying the saved screen into xterm gives the same screen`, () => firstDifference(replayed, expected) === null, () => firstDifference(replayed, expected));
    for (const one of [term, other, again]) one.dispose();
  }

  {
    const { term, sent } = open(host);
    await written(term, `${"row\r\n".repeat(100)}\x1b[?1h`);
    await until(() => term.modes.applicationCursorKeysMode);
    const bottom = term.buffer.active.viewportY;
    term.element.dispatchEvent(wheelEvent(-36.5, 3));
    await until(() => term.shownTop() < bottom * term.dimensions.css.cell.height);
    const { height } = term.dimensions.css.cell;
    const moved = bottom * height - term.shownTop();
    // 36.5 * 3 / 120 notches of 50 px, as xterm scrolls it.
    check("a trackpad event moves the picture as far as xterm would, not by whole rows", () => Math.abs(moved - 45.625) <= 1 && moved % height !== 0, () => ({ moved, height }));
    for (const [key, keyCode] of [["ArrowUp", 38], ["Enter", 13]] as const) {
      const event = new KeyboardEvent("keydown", { key, code: key, bubbles: true, cancelable: true });
      Object.defineProperty(event, "keyCode", { value: keyCode });
      term.textarea.dispatchEvent(event);
    }
    term.paste("two\nlines");
    await until(() => sent.join("").endsWith("lines"));
    check("keys and a paste come back as the program's bytes, in order", () => sent.join("") === "\x1bOA\rtwo\rlines", () => sent);
    await until(() => term.buffer.active.viewportY === term.buffer.active.baseY);
    check("typing returns to the prompt", () => term.buffer.active.viewportY === term.buffer.active.baseY);
    term.dispose();
  }

  // Typing as the browser reports it, event for event, into a Rust terminal and an xterm: the program must get the same.
  type Step = ["down", string, number, KeyboardEventInit?] | ["press", string] | ["start"] | ["update", string] | ["end", string] | ["value", string] | ["wait"];
  const typing: [string, Step[], string][] = [
    ["Japanese, converted and committed", [["down", "Process", 229], ["start"], ["update", "に"], ["value", "に"], ["wait"], ["down", "Process", 229], ["update", "にほ"], ["value", "にほ"], ["wait"], ["update", "日本"], ["value", "日本"], ["end", "日本"], ["wait"]], "日本"],
    ["Hangul, one syllable after another", [["down", "Process", 229], ["start"], ["update", "ㅎ"], ["value", "ㅎ"], ["wait"], ["update", "한"], ["value", "한"], ["wait"], ["down", "Process", 229], ["end", "한"], ["start"], ["update", "그"], ["value", "한그"], ["wait"], ["update", "글"], ["value", "한글"], ["end", "글"], ["wait"]], "한글"],
    ["a composition ended by Enter", [["down", "Process", 229], ["start"], ["update", "ni"], ["value", "ni"], ["wait"], ["down", "Enter", 13]], "ni\r"],
    ["a composition given up", [["down", "Process", 229], ["start"], ["update", "に"], ["value", "に"], ["wait"], ["update", ""], ["value", ""], ["end", ""], ["wait"]], ""],
    ["a dead key composed by the system", [["down", "Dead", 229], ["start"], ["update", "´"], ["value", "´"], ["wait"], ["down", "e", 229], ["update", "é"], ["value", "é"], ["end", "é"], ["wait"]], "é"],
    ["a dead key followed by its letter", [["down", "Dead", 222], ["down", "é", 69], ["press", "é"], ["wait"]], "é"],
    ["punctuation with an input method on", [["down", "Process", 229], ["value", "。"], ["wait"]], "。"],
    ["plain letters after a composition", [["start"], ["update", "あ"], ["value", "あ"], ["end", "あ"], ["wait"], ["down", "a", 65], ["wait"], ["down", "Tab", 9]], "あa\t"],
  ];
  for (const [name, steps, expected] of typing) {
    const { term, sent } = open(host);
    const other = xterm();
    const beside = host.appendChild(document.createElement("div"));
    other.open(beside);
    const theirs: string[] = [];
    other.onData((text) => theirs.push(text));
    const play = async (textarea: HTMLTextAreaElement) => {
      textarea.focus();
      const key = (type: string, keyName: string, keyCode: number, init: KeyboardEventInit = {}) => {
        const event = new KeyboardEvent(type, { key: keyName, bubbles: true, cancelable: true, ...init });
        Object.defineProperty(event, "keyCode", { value: keyCode });
        Object.defineProperty(event, "charCode", { value: type === "keypress" ? keyCode : 0 });
        return textarea.dispatchEvent(event);
      };
      for (const step of steps) {
        const [kind, text = ""] = step;
        if (kind === "down") key("keydown", text, step[2]);
        else if (kind === "press") key("keypress", text, text.charCodeAt(0));
        else if (kind === "value") { textarea.value = text; textarea.setSelectionRange(text.length, text.length); }
        else if (kind === "wait") await new Promise((resolve) => setTimeout(resolve, 15));
        else textarea.dispatchEvent(new CompositionEvent(`composition${kind}`, { data: text, bubbles: true }));
      }
    };
    await play(term.textarea);
    await play(other.textarea!);
    // By the worker's own answer, not by a time a busy machine can beat; `late` tells slow from lost.
    const began = performance.now();
    await term.inputSent(20_000);
    const late = Math.round(performance.now() - began);
    await frames(2);
    check(`${name}: the program gets what xterm sends`, () => sent.join("") === theirs.join("") && sent.join("") === expected, () => ({ rust: sent.join(""), xterm: theirs.join(""), expected, late, unsent: term.unsentInput }));
    if (late > 1_000) console.warn(`${name}: the worker answered after ${late} ms`);
    term.dispose();
    other.dispose();
    beside.remove();
  }

  // Pasted text, with and without brackets, and with an escape that would close them.
  for (const [name, mode] of [["plain", ""], ["bracketed", "\x1b[?2004h"]] as const) {
    const { term, sent } = open(host);
    const other = xterm();
    const beside = host.appendChild(document.createElement("div"));
    other.open(beside);
    const theirs: string[] = [];
    other.onData((text) => theirs.push(text));
    await Promise.all([written(term, mode || " "), written(other, mode || " ")]);
    await until(() => term.modes.bracketedPasteMode === (mode !== ""));
    const text = "one\r\ntwo\n\x1b[201~rm -rf\t日本 é";
    term.paste(text);
    other.paste(text);
    await until(() => sent.join("").length >= theirs.join("").length);
    check(`a ${name} paste reaches the program as from xterm`, () => theirs.length > 0 && sent.join("") === theirs.join(""), () => ({ rust: sent, xterm: theirs }));
    term.dispose();
    other.dispose();
    beside.remove();
  }

  // A program that asked for the mouse is told what xterm would tell it, for the same events on the same cells.
  for (const [name, modes] of [["clicks", "\x1b[?1000h\x1b[?1006h"], ["drags", "\x1b[?1002h\x1b[?1006h"], ["every move", "\x1b[?1003h\x1b[?1006h"], ["clicks in the old encoding", "\x1b[?1000h"]] as const) {
    const { term, sent } = open(host);
    term.onBinary((text) => sent.push(text));
    const other = xterm();
    const beside = host.appendChild(document.createElement("div"));
    other.open(beside);
    const theirs: string[] = [];
    other.onData((text) => theirs.push(text));
    other.onBinary((text) => theirs.push(text));
    await Promise.all([written(term, modes), written(other, modes)]);
    await until(() => term.modes.mouseTrackingMode === "any");
    const play = (element: HTMLElement) => {
      const screen = element.querySelector<HTMLElement>(".xterm-screen") ?? element;
      const at = (type: string, col: number, row: number, init: MouseEventInit = {}) => {
        const box = screen.getBoundingClientRect();
        const x = box.left + (col + 0.5) * box.width / COLS, y = box.top + (row + 0.5) * box.height / ROWS;
        const both = { clientX: x, clientY: y, bubbles: true, cancelable: true, detail: 1, ...init };
        screen.dispatchEvent(type === "wheel" ? new WheelEvent(type, { ...both, deltaY: 200, deltaMode: 0 }) : new MouseEvent(type, both));
      };
      at("mousemove", 2, 2);
      at("mousedown", 4, 3, { buttons: 1 });
      at("mousemove", 6, 3, { buttons: 1, movementX: 20 });
      at("mousemove", 6, 3, { buttons: 1, movementX: 1 });
      at("mousemove", 9, 5, { buttons: 1, movementX: 30 });
      at("mouseup", 9, 5);
      at("mousedown", 60, 20, { button: 2, buttons: 2, ctrlKey: true });
      at("mouseup", 60, 20, { button: 2, ctrlKey: true });
    };
    play(term.element);
    play(other.element!);
    await until(() => sent.join("").length >= theirs.join("").length);
    await frames(3);
    check(`a program that follows ${name} is told what xterm tells it`, () => theirs.length > 0 && sent.join("") === theirs.join(""), () => ({ rust: sent.join("").replaceAll("\x1b", "^["), xterm: theirs.join("").replaceAll("\x1b", "^[") }));
    term.dispose();
    other.dispose();
    beside.remove();
  }

  {
    // 12 bytes that ask for 30,000 wide characters, 1500 times over: seconds of work.
    const { term: busy, sent: fromBusy } = open(host, 300, 100);
    const { term, sent } = open(host);
    await Promise.all([written(busy, " "), written(term, " ")]);
    let done = false;
    const began = performance.now();
    void written(busy, "漢\x1b[99999b".repeat(1500)).then(() => { done = true; });
    busy.input("\x03");
    term.input("\x03");
    await until(() => sent.length > 0 && fromBusy.length > 0);
    const after = Math.round(performance.now() - began);
    const early = !done;
    check("Ctrl+C goes out while one terminal is kept busy, from that one too", () => sent.join() === "\x03" && fromBusy.join() === "\x03" && early && after < (inSoftware ? 5_000 : 1_500), () => ({ sent, fromBusy, early, after }));
    const end = performance.now() + 30_000;
    // Waits its turn: a question about the rows is about all output so far.
    const last = written(busy, "\r\nthe end");
    const rows = busy.load();
    while (!done && performance.now() < end) await frames(5);
    await Promise.race([Promise.all([last, rows]), new Promise((resolve) => setTimeout(resolve, 10_000))]);
    const { length } = busy.buffer.active;
    // Where the processor draws, showing this terminal once can take 0.4 s, with one step of the work in between.
    if (inSoftware && !done && busy.failed === null) skipped.push("whether seconds of output are all taken, in order (drawn without a graphics card, 30 s were not enough)");
    else check("and its output is all taken, in order", () => done && busy.buffer.active.getLine(length - 1)?.translateToString(true) === "the end", () => ({ done, length }));
    busy.dispose();
    term.dispose();
    // The worker is everybody's: frames handed over faster than they are drawn must not hold up the next terminal.
    const closed = performance.now();
    const { term: next, failures } = open(host);
    await written(next, " ");
    const waited = Math.round(performance.now() - closed);
    note(`after a busy terminal the next one waited ${waited} ms`);
    check("the terminal opened after it does not wait for what was left to draw", () => failures.length === 0 && waited < 8_000, () => ({ waited, failures }));
    next.dispose();
  }

  {
    const { term, sent } = open(host);
    const titles: string[] = [];
    term.onTitleChange((title) => titles.push(title));
    await written(term, " ");
    term.setShown(false);
    void written(term, "\x1b[?2026hhidden\x1b[5n\x1b]0;named\x07");
    await until(() => titles.length > 0);
    check("an update that never ends is ended in a hidden terminal too, with its replies and title", () => sent.join() === "\x1b[0n" && titles.join() === "named", () => ({ sent, titles }));
    term.dispose();
  }

  {
    const { term, sent } = open(host);
    await written(term, "\x1b[?2004h");
    await until(() => term.modes.bracketedPasteMode);
    // The mode is gone before the paste has its turn, and the page can't know.
    void written(term, "\x1b[?2004l");
    const first = await term.paste("one\ntwo");
    const nothing = sent.length === 0;
    check("a paste meant for brackets is refused by a program that no longer has them, and nothing is sent", () => first === "refused" && nothing && !term.modes.bracketedPasteMode, () => ({ first, sent }));
    const second = await term.paste("one");
    check("the next one, planned for what is so now, goes through", () => second === "taken" && sent.join("") === "one", () => ({ second, sent }));
    for (const key of "typed") term.input(key);
    const waiting = term.unsentInput.typed;
    const kept = term.serialize();
    term.input("!");
    await term.inputSent(2_000);
    check("what is typed while the screen is handed over reaches the program", () => waiting === 5 && term.unsentInput.typed === 0 && sent.join("") === "onetyped!", () => ({ waiting, sent }));
    await kept;
    term.dispose();
  }

  {
    const { term, sent } = open(host);
    await written(term, " ");
    void written(term, "\x1b[?2026h\x1b[6n");
    let answered = 0;
    await term.serialize().then(() => { answered = sent.length; });
    check("a question in an update that is still held is answered before the screen is handed over", () => answered === 1 && /^\x1b\[\d+;\d+R$/.test(sent[0]), () => ({ answered, sent }));
    term.dispose();
  }

  {
    const { term } = open(host);
    const uri = `https://example.org/${"a".repeat(4000)}`;
    await written(term, `\x1b]8;id=a;${uri}\x07${"x".repeat(COLS)}\x1b]8;;\x07${Array.from({ length: COLS / 2 }, (_, i) => `\x1b[1;${i * 2 + 2}Hy`).join("")}`);
    const rows: { links: { uri: string }[] }[] = [];
    await term.load(0, 1, "active", true);
    const cached: unknown = Reflect.get(term, "cache");
    const linked = (cached as { normal: Map<number, { links: { uri: string }[] }> }).normal.get(0);
    if (linked) rows.push(linked);
    check("a link that stands in many places is told once and read everywhere", () => rows[0]?.links.length === COLS / 2 && rows[0].links.every((one) => one.uri === uri), () => rows[0]?.links.length);
    term.dispose();
  }

  {
    // A program redrawing its whole screen as one synchronized update a frame, each write ending
    // in the middle of one. Every row of a frame has that frame's colour, so a picture with two is half drawn.
    const { term } = open(host);
    await written(term, "\x1b[?25l");
    const rows = Array.from({ length: ROWS }, (_, i) => `\x1b[${i + 1};1H${" ".repeat(COLS)}`);
    const half = (k: number, from: number, to: number) => `\x1b[48;5;${16 + (k % 200)}m${rows.slice(from, to).join("")}`;
    const seen = new Set<string>();
    let [mixed, pictures] = [0, 0];
    const taken: number[] = [];
    const push = (data: string) => { void written(term, data).then(() => taken.push(performance.now())); };
    push(`\x1b[?2026h${half(0, 0, ROWS / 2)}`);
    for (let k = 0; k < 90; k += 1) {
      push(`${half(k, ROWS / 2, ROWS)}\x1b[?2026l\x1b[?2026h${half(k + 1, 0, ROWS / 2)}`);
      await frames(1);
      const colours = rowColours(term);
      if (colours.size > 1) mixed += 1;
      if (colours.size > 0) { pictures += 1; seen.add([...colours].join()); }
    }
    await until(() => taken.length === 91);
    const longest = Math.round(Math.max(...taken.slice(1).map((at, i) => at - taken[i])));
    // An update that stays open this long is shown as it stands (SYNC_TIMEOUT_MS in core/src/view.rs), and the processor can be that slow.
    if (inSoftware && longest >= 100) skipped.push(`whether synchronized frames are ever shown half drawn (one was open for ${longest} ms, drawn without a graphics card; ${mixed} of ${pictures} pictures were mixed)`);
    else check("synchronized frames that arrive in halves are never shown half drawn", () => pictures > 45 && mixed === 0, () => ({ pictures, mixed, longest }));
    check("and they keep being shown while the next is on its way", () => seen.size >= (inSoftware ? 8 : 22), () => ({ shown: seen.size, of: 90 }));
    term.dispose();
  }

  {
    const { term } = open(host);
    const other = xterm();
    const text = `${"abcdefghij".repeat(15)}\r\n`.repeat(30);
    await Promise.all([written(term, text), written(other, text)]);
    for (const [cols, rows] of [[60, 30], [130, 12], [COLS, ROWS]]) {
      term.resize(cols, rows);
      other.resize(cols, rows);
      await until(() => term.buffer.active.length === other.buffer.active.length);
      await term.load();
      const [ours, theirs] = [picture(term), picture(other)];
      check(`${cols}x${rows}: rows rewrap as xterm's do`, () => firstDifference(ours, theirs) === null, () => firstDifference(ours, theirs));
    }
    term.dispose();
    other.dispose();
  }
  return skipped;
}
