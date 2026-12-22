// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Measures how a terminal scrolls through its history: per-frame times and how
 * far the viewport moves each frame, while scripted wheel input runs over a
 * 5,000-row scrollback.
 *
 * One trial is a fresh `Terminal` (WebGL through the real `createGpuRenderer`
 * with the attach `TerminalSession` uses, or the DOM renderer), filled with
 * 5,000 rows, then one scripted gesture, with output streaming in or not. The
 * arms (renderer x input x streaming x scroll options) run interleaved within
 * each round, in an order that rotates per round, so no arm always runs first.
 *
 * Input is dispatched as `WheelEvent`s on xterm's screen element, once per
 * animation frame, as a browser coalesces them: every event whose scripted
 * time has come is summed into one event. Three inputs:
 *
 *  - `wheel`:     discrete notches, `deltaY` 100 pixels, one every 70 ms.
 *  - `pixel`:     trackpad-like, fractional pixel deltas at 120 Hz: a finger
 *                 phase that rises and falls, then momentum decaying by 4% per
 *                 event.
 *  - `pixel-int`: the same, rounded to whole pixels. xterm's wheel classifier
 *                 (`scrollableElement.ts`, `MouseWheelClassifier`) calls a
 *                 stream of whole-number deltas a physical wheel, so this arm
 *                 is what shows whether smoothing would animate a trackpad.
 */
import { Terminal } from "@xterm/xterm";
import { WebglAddon } from "@xterm/addon-webgl";
import { Unicode11Addon } from "@xterm/addon-unicode11";
import "@xterm/xterm/css/xterm.css";
import {
  armsFor, COLS, FILL_ROWS, gesture, line, rng, roundOrder, ROWS, SCROLLBACK, SETTLE_MS, STREAM_CHUNK, STREAM_INTERVAL_MS, STREAM_LINES,
  type Arm, type Input, type Renderer,
} from "./scrollScript";
import { RustTerminal } from "../src/lib/terminal/rust/rustTerminal";
import { terminalPort } from "../src/lib/terminal/rust/connection";
import { attachScrollGuard } from "../src/lib/terminal/scrollFeel";
import { createGpuRenderer, createGpuSlots, GPU_HIDE_GRACE_MS, gpuPolicy } from "../src/lib/terminal/gpuRenderer";

export type { Arm, Input, Renderer };
export { armsFor };

export interface Trial extends Arm {
  kind: "trial";
  round: number;
  /** Time between consecutive animation frames over the gesture and the settle, ms. */
  frameMs: number[];
  /** Time `dispatchEvent` took at each frame that dispatched wheel input: xterm's handler and the guard, synchronously. */
  dispatchMs: number[];
  /** Rows the viewport moved at each of those frames (absolute). */
  steps: number[];
  /**
   * Where the rows on screen were at each frame, in CSS px from the top of the
   * scrollback: the row last DRAWN at the top (`onRender`, not `viewportY`,
   * which moves up to a frame earlier) times the cell height, less the shift
   * applied to the row layer. This is what an eye sees; `steps` is not.
   */
  shownPx: number[];
  /** Where the scroll position asked for the rows to be at the same moment. */
  wantedPx: number[];
  /** Height of the strip at the pane's edge that no row covers, px. */
  gapPx: number[];
  cellPx: number;
  startY: number;
  finalY: number;
  /** `buffer.active.baseY` at the end: the bottom of the scrollback. */
  endBaseY: number;
  /** `onScroll` events the terminal fired, and the time the component's handler body took in all of them. */
  scrollEvents: number;
  handlerMs: number;
  linesStreamed: number;
  /** What the engine reports for a plain constructed 100 px event (before `wheelEvent` sets `wheelDeltaY`). */
  wheelSample: { deltaY: number; wheelDeltaY: number | null };
  /** The renderer state through the trial. */
  state: string;
}

/** The duration the option-cost probe toggles from and back to. */
const SMOOTH_PROBE_MS = 150;
const OPTION_COST_PAIRS = 30;
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));
const frame = () => new Promise<number>((resolve) => requestAnimationFrame(resolve));

/**
 * A wheel event as the browsers' platform path builds it. A constructed
 * `WheelEvent` reports `wheelDeltaY` equal to `deltaY` (Chrome 100 for 100,
 * measured here, see `wheelSample`), but xterm reads `wheelDeltaY` before
 * `deltaY` (`mouseEvent.ts`, `StandardWheelEvent`) and a real event carries the
 * opposite sign. Set it so the constructed event takes the path a real one
 * does. `unitsPerPixel` is the relation between the two, and it is the
 * platform's, not the page's: 1.2 pairs `deltaY` 100 with `wheelDeltaY` 120,
 * a wheel notch as Chromium reports it on Windows; 3 is the 40-pixels-a-tick
 * relation (120 units per 40 px) xterm's own `-deltaY / 40` fallback assumes,
 * used for the trackpad inputs. Both are inferred, not read from a device.
 */
export function wheelEvent(deltaY: number, unitsPerPixel: number): WheelEvent {
  const event = new WheelEvent("wheel", { deltaY, deltaMode: WheelEvent.DOM_DELTA_PIXEL, bubbles: true, cancelable: true, clientX: 400, clientY: 300 });
  Object.defineProperty(event, "wheelDeltaY", { value: -Math.round(deltaY * unitsPerPixel * 100) / 100 });
  Object.defineProperty(event, "wheelDeltaX", { value: 0 });
  return event;
}

function sampleWheel(): Trial["wheelSample"] {
  const event = new WheelEvent("wheel", { deltaY: 100, deltaMode: WheelEvent.DOM_DELTA_PIXEL });
  const legacy = Reflect.get(event, "wheelDeltaY");
  return { deltaY: event.deltaY, wheelDeltaY: typeof legacy === "number" ? legacy : null };
}

interface Opened {
  term: Terminal;
  gpu: ReturnType<typeof createGpuRenderer>;
  close(): void;
}

function openTerminal(host: HTMLElement, options: { smooth: number; sens: number }, scrollback = SCROLLBACK): Opened {
  const term = new Terminal({
    cols: COLS,
    rows: ROWS,
    fontFamily: "ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, 'Liberation Mono', monospace",
    fontSize: 13,
    lineHeight: 1.15,
    allowProposedApi: true,
    allowTransparency: true,
    scrollback,
    smoothScrollDuration: options.smooth,
    scrollSensitivity: options.sens,
    theme: { background: "#141a29", foreground: "#e9edf8" },
  });
  term.loadAddon(new Unicode11Addon());
  term.unicode.activeVersion = "11";
  term.open(host);
  const gpu = createGpuRenderer({
    attach: () => {
      const created = new WebglAddon();
      term.loadAddon(created);
      const canvas = [...(term.element?.querySelectorAll("canvas") ?? [])].find(
        (node) => ![...node.classList].some((name) => name.endsWith("-layer")),
      );
      return {
        canvas,
        dispose: () => created.dispose(),
        onContextLoss: (listener) => created.onContextLoss(listener),
        clearTextureAtlas: () => created.clearTextureAtlas(),
      };
    },
    slots: createGpuSlots(8),
    // The shared policy's grace follows the resource profile; a bench names the grace it means.
    policy: { ...gpuPolicy, hideGraceMs: GPU_HIDE_GRACE_MS },
    refresh: () => term.refresh(0, term.rows - 1),
  });
  return { term, gpu, close: () => { gpu.dispose(); term.dispose(); host.replaceChildren(); } };
}

/** The terminal without its internals: `scrollFeel.ts` then guards and glides but cannot shift by a fraction, as before it could. */
function withoutCore(term: Terminal): Parameters<typeof attachScrollGuard>[0] {
  return {
    element: term.element,
    options: term.options,
    buffer: term.buffer,
    modes: term.modes,
    scrollLines: (amount) => term.scrollLines(amount),
  };
}

interface ScrollCore {
  _viewport?: { _scrollableElement?: { getScrollPosition(): { scrollTop: number } } };
  _renderService?: { dimensions: { css: { cell: { height: number } } } };
}

/** Reads where the rows are on screen, from what was drawn and how the layer is shifted. */
function shownPosition(term: Terminal) {
  const core = Reflect.get(term, "_core") as ScrollCore;
  const cellPx = () => core._renderService?.dimensions.css.cell.height ?? 0;
  const scrollTop = () => core._viewport?._scrollableElement?.getScrollPosition().scrollTop;
  // A field xterm renamed must stop the run: read as 0 it once made the shift look measured when it never ran.
  if (scrollTop() === undefined || cellPx() <= 0) throw new Error("xterm's scroll position is not where scrollBench reads it");
  const screen = term.element?.querySelector<HTMLElement>(".xterm-screen") ?? null;
  // A renderer that draws the fraction itself says where its last frame put row 0.
  const native = () => {
    const value: unknown = Reflect.get(term, "__shownScrollTop");
    return typeof value === "number" ? value : null;
  };
  let drawnRow = term.buffer.active.viewportY;
  const sub = term.onRender(() => { drawnRow = term.buffer.active.viewportY; });
  return {
    cellPx,
    read() {
      const drawn = native();
      const shift = screen ? new DOMMatrixReadOnly(getComputedStyle(screen).transform).m42 : 0;
      return {
        shown: drawn ?? drawnRow * cellPx() - shift,
        wanted: scrollTop() ?? Number.NaN,
        gap: drawn === null ? Math.abs(shift) : 0,
      };
    },
    dispose: () => sub.dispose(),
  };
}

/** What a trial needs of either engine. */
interface Subject {
  write(data: string, parsed?: () => void): void;
  onScroll(run: () => void): unknown;
  position(): { viewportY: number; baseY: number };
  /** Where wheel events land. */
  target: Element;
  cellPx(): number;
  read(): { shown: number; wanted: number; gap: number };
  /** Drawn on another thread: what a frame drew is known by the end of it, not at its start. */
  elsewhere: boolean;
  state(): string;
  close(): void;
}

function openXterm(host: HTMLElement, arm: Arm, scrollback: number): Subject {
  const { term, gpu, close } = openTerminal(host, arm, scrollback);
  try {
    if (arm.renderer === "webgl" && gpu.sync(true) !== "webgl") throw new Error(`no WebGL context (${gpu.state()})`);
    const target = term.element?.querySelector(".xterm-screen");
    if (!target) throw new Error("no .xterm-screen to dispatch wheel input on");
    const detachGuard = arm.guard ? attachScrollGuard(arm.subrow === "off" ? withoutCore(term) : term) : () => {};
    const shown = shownPosition(term);
    return {
      write: (data, parsed) => term.write(data, parsed),
      onScroll: (run) => term.onScroll(run),
      position: () => term.buffer.active,
      target, cellPx: shown.cellPx, read: shown.read, elsewhere: false, state: () => gpu.state(),
      close() { shown.dispose(); detachGuard(); close(); },
    };
  } catch (error) { close(); throw error; }
}

/**
 * The position is the one the worker sends with each frame it drew, so a value
 * read here is at most one message older than the picture.
 */
async function openRust(host: HTMLElement, scrollback: number): Promise<Subject> {
  const term = new RustTerminal(terminalPort, {
    fontFamily: "ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, 'Liberation Mono', monospace",
    fontSize: 13, lineHeight: 1.15, scrollback, theme: { background: "#141a29", foreground: "#e9edf8" },
    macOptionIsMeta: false, smooth: true, mac: true, openLink: () => {},
  }, { cols: COLS, rows: ROWS });
  let failure = "";
  term.onFailure((reason) => { failure = reason; });
  term.open(host);
  await new Promise<void>((resolve) => term.write("", resolve));
  if (failure) { term.dispose(); throw new Error(`the Rust engine did not start: ${failure}`); }
  return {
    write: (data, parsed) => term.write(data, parsed),
    onScroll: (run) => term.onScroll(run),
    position: () => term.buffer.active,
    target: term.element, cellPx: () => term.dimensions.css.cell.height,
    read() { const top = term.shownTop(); return { shown: top, wanted: top, gap: 0 }; },
    elsewhere: true,
    state: () => failure || "rust",
    close() { term.dispose(); host.replaceChildren(); },
  };
}

/** Fills the terminal with `FILL_ROWS` rows and lets it draw. */
async function fill(term: Pick<Subject, "write">): Promise<void> {
  const next = rng(11);
  for (let from = 0; from < FILL_ROWS; from += 500) {
    let chunk = "";
    for (let i = from; i < from + 500; i += 1) chunk += line(next, i);
    await new Promise<void>((resolve) => term.write(chunk, () => resolve()));
  }
  await frame(); await frame();
  await sleep(100);
}

export interface OptionCost {
  kind: "optcost";
  renderer: Renderer;
  /** Setting `smoothScrollDuration` to 0 and back (what the guard does), synchronously, ms per pair. */
  syncMs: number[];
  /** The frame after such a pair, rAF to rAF, ms. */
  toggledFrameMs: number[];
  /** The same frame with no write: the control. */
  controlFrameMs: number[];
}

/** What two `smoothScrollDuration` writes cost on a full terminal: each fires `onOptionChange`, which refreshes every row. */
export async function measureOptionCost(host: HTMLElement, renderer: Renderer, pairs: number): Promise<OptionCost> {
  const { term, gpu, close } = openTerminal(host, { smooth: SMOOTH_PROBE_MS, sens: 1 });
  try {
    if (renderer === "webgl" && gpu.sync(true) !== "webgl") throw new Error(`no WebGL context (${gpu.state()})`);
    await fill(term);
    const row: OptionCost = { kind: "optcost", renderer, syncMs: [], toggledFrameMs: [], controlFrameMs: [] };
    const nextFrameMs = async () => { const first = await frame(); return (await frame()) - first; };
    for (let i = 0; i < pairs; i += 1) {
      await sleep(30);
      await frame();
      row.controlFrameMs.push(await nextFrameMs());
      await sleep(30);
      await frame();
      const start = performance.now();
      term.options.smoothScrollDuration = 0;
      term.options.smoothScrollDuration = SMOOTH_PROBE_MS;
      row.syncMs.push(performance.now() - start);
      row.toggledFrameMs.push(await nextFrameMs());
    }
    return row;
  } finally {
    close();
  }
}

/** `streamLines`: rows written every `STREAM_INTERVAL_MS` in a streaming arm. */
export async function runTrial(host: HTMLElement, arm: Arm, round: number, streamLines = STREAM_LINES): Promise<Trial> {
  // Room for the whole stream, so that it never trims the buffer.
  const scrollback = SCROLLBACK + streamLines * 1_000;
  const term = arm.renderer === "rust" ? await openRust(host, scrollback) : openXterm(host, arm, scrollback);
  let streamTimer: ReturnType<typeof setInterval> | undefined;
  try {
    // The bench is the same terminal the app builds, with the same handler on the scroll event.
    let scrollEvents = 0;
    let handlerMs = 0;
    term.onScroll(() => {
      const start = performance.now();
      void (term.position().viewportY < term.position().baseY);
      handlerMs += performance.now() - start;
      scrollEvents += 1;
    });

    await fill(term);
    const startY = term.position().viewportY;
    scrollEvents = 0; handlerMs = 0;

    let linesStreamed = 0;
    if (arm.stream) {
      const streamNext = rng(23);
      streamTimer = setInterval(() => {
        term.write(STREAM_CHUNK(streamNext, FILL_ROWS + linesStreamed, streamLines));
        linesStreamed += streamLines;
      }, STREAM_INTERVAL_MS);
    }

    const script = gesture(arm.input);
    const shownPx: number[] = [];
    const wantedPx: number[] = [];
    const gapPx: number[] = [];
    const sample = () => {
      const at = term.read();
      shownPx.push(at.shown); wantedPx.push(at.wanted); gapPx.push(at.gap);
    };
    const between = new MessageChannel();
    const frameMs: number[] = [];
    const dispatchMs: number[] = [];
    const steps: number[] = [];
    const lastAt = script[script.length - 1][0];
    let begin = 0;
    let previousTs = 0;
    let previousY = startY;
    let cursor = 0;
    await new Promise<void>((resolve) => {
      const tick = (ts: number) => {
        if (begin === 0) begin = ts;
        else {
          frameMs.push(ts - previousTs);
          const y = term.position().viewportY;
          steps.push(Math.abs(y - previousY));
          previousY = y;
          if (term.elsewhere) sample();
        }
        previousTs = ts;
        const elapsed = ts - begin;
        let due = 0;
        let any = false;
        while (cursor < script.length && script[cursor][0] <= elapsed) { due += script[cursor][1]; cursor += 1; any = true; }
        // A platform wheel event is its own task, between frames, never inside
        // an animation-frame callback: dispatched here it would put xterm's
        // redraw one frame later than a real event does.
        between.port1.onmessage = () => {
          // This frame has been painted and nothing has moved since: what is on
          // screen. Read in the frame's own callback, a shift made between
          // frames showed one frame earlier than the draw it goes with.
          if (!term.elsewhere) sample();
          if (any) {
            const began = performance.now();
            term.target.dispatchEvent(wheelEvent(due, arm.input.startsWith("wheel") ? 1.2 : 3));
            dispatchMs.push(performance.now() - began);
          }
        };
        between.port2.postMessage(0);
        if (elapsed > lastAt + SETTLE_MS) resolve(); else requestAnimationFrame(tick);
      };
      requestAnimationFrame(tick);
    });
    between.port1.close();
    return {
      kind: "trial", ...arm, round, frameMs, dispatchMs, steps, shownPx, wantedPx, gapPx, cellPx: term.cellPx(), startY,
      finalY: term.position().viewportY, endBaseY: term.position().baseY,
      scrollEvents, handlerMs, linesStreamed, state: term.state(),
      wheelSample: sampleWheel(),
    };
  } finally {
    if (streamTimer !== undefined) clearInterval(streamTimer);
    term.close();
  }
}

/** `from` is the first round's number: a run split over pages keeps rotating the order. */
export async function run(host: HTMLElement, arms: Arm[], rounds: number, streamLines = STREAM_LINES, from = 0): Promise<Array<Trial | OptionCost>> {
  const rows: Array<Trial | OptionCost> = [];
  for (let round = from; round < from + rounds; round += 1) {
    for (const arm of roundOrder(arms, round)) {
      rows.push(await runTrial(host, arm, round, streamLines));
      await sleep(50);
    }
  }
  // `smoothScrollDuration` is an xterm option.
  for (const renderer of new Set(arms.map((arm) => arm.renderer).filter((one) => one !== "rust"))) rows.push(await measureOptionCost(host, renderer, OPTION_COST_PAIRS));
  return rows;
}
