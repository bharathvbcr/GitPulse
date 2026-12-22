// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The thread every Rust terminal lives on. It parses output as it arrives,
 * acknowledges it at once, and draws at most once per display frame, so a busy
 * page delays neither the program nor the picture.
 *
 * The frames are the page's: it sends a beat for each one asked for. A worker
 * has `requestAnimationFrame` too, but WebKit runs that on a timer of its own,
 * 20 ms apart where the display's frames are 17, so one frame in six showed
 * nothing new and the next moved twice as far.
 */
import { Engine, EVENT, loadEngine } from "./engine";
import { createGlRenderer, type GlRenderer, type Metrics } from "./gl";
import { ATLAS_PX, MAX_ATLAS_PX, createRasteriser, measureCell, type FontSpec } from "./glyphs";
import type { FromWorker, PaneState, ToWorker } from "./protocol";
import wasmUrl from "./waylode_term.wasm?url";

/** A pane hidden this long gives its GPU memory back; it is drawn again when shown. */
const PARK_AFTER_MS = 30_000;
/** Contexts lost within the window before the pane gives up and the page falls back. */
const LOSS_LIMIT = 3;
const LOSS_WINDOW_MS = 60_000;

/** A beat this late means the page is busy or hidden: draw without it. */
const BEAT_LATE_MS = 40;
/** What the reader's own hand moves is drawn at once, unless the pane was drawn this recently. */
const SAME_FRAME_MS = 6;

interface WorkerScope {
  postMessage(message: FromWorker, transfer?: Transferable[]): void;
  onmessage: ((event: MessageEvent<ToWorker>) => void) | null;
}
const scope = globalThis as unknown as WorkerScope;
const send = (message: FromWorker, transfer?: Transferable[]) => scope.postMessage(message, transfer);
const encoder = new TextEncoder();
const decoder = new TextDecoder();
const SELECT = { none: 0, all: 1, lines: 2 } as const;
const SCROLL = { bottom: 0, line: 1, by: 2 } as const;
const POINTER = { down: 0, move: 1, up: 2 } as const;

function binaryText(bytes: Uint8Array): string {
  let text = "";
  for (const byte of bytes) text += String.fromCharCode(byte);
  return text;
}

class Pane {
  private gl: GlRenderer | null = null;
  private metrics!: Metrics;
  private baseline = 0;
  private font!: FontSpec;
  private raster!: ReturnType<typeof createRasteriser>;
  private epoch = -1;
  private shown = true;
  private parked = false;
  private park: ReturnType<typeof setTimeout> | undefined;
  private wake: ReturnType<typeof setTimeout> | undefined;
  private losses: number[] = [];
  private sent = "";
  drawnAt = -Infinity;
  /** The find the next `found` event answers. */
  finding = 0;

  constructor(readonly id: number, private readonly engine: Engine, readonly at: number, private readonly canvas: OffscreenCanvas, font: FontSpec) {
    canvas.addEventListener("webglcontextlost", (event) => { event.preventDefault(); this.lost(); });
    canvas.addEventListener("webglcontextrestored", () => this.attach());
    this.setFont(font);
    this.attach();
  }

  setFont(font: FontSpec, atlasPx = ATLAS_PX) {
    this.font = font;
    const { metrics, baseline } = measureCell(font, atlasPx);
    this.metrics = metrics;
    this.baseline = baseline;
    this.raster = createRasteriser(font, metrics, baseline);
    if (!this.engine.x.pane_metrics(this.at, metrics.cellW, metrics.cellH, metrics.atlasPx)) {
      throw new Error(`terminal cell ${metrics.cellW}x${metrics.cellH} is not usable`);
    }
    this.gl?.setMetrics(metrics, baseline);
    this.epoch = -1;
    send({ t: "opened", id: this.id, cellW: metrics.cellW, cellH: metrics.cellH });
  }

  setBox(width: number, height: number) {
    this.canvas.width = Math.max(1, width);
    this.canvas.height = Math.max(1, height);
    this.engine.x.pane_invalidate(this.at);
    // Resizing clears the canvas: draw in this task, so an empty one is never shown.
    this.draw(performance.now());
  }

  setShown(shown: boolean) {
    this.shown = shown;
    clearTimeout(this.park);
    if (!shown) this.park = setTimeout(() => { this.parked = true; this.gl?.dispose(); }, PARK_AFTER_MS);
    else if (this.parked) { this.parked = false; this.gl?.restore(); }
    else schedule(this);
  }

  close() {
    clearTimeout(this.park);
    clearTimeout(this.wake);
    this.parked = true;
    this.gl?.dispose();
    this.gl = null;
    this.engine.x.pane_close(this.at);
  }

  /** Tells the page what changed; `state` at most once per frame while the pane is drawn. */
  report(withState: boolean) {
    for (const event of this.engine.events(this.at)) {
      const { id } = this;
      const { kind, a, b, range, bytes } = event;
      if (kind === EVENT.data) send({ t: "data", id, text: decoder.decode(bytes), binary: false });
      else if (kind === EVENT.binary) send({ t: "data", id, text: binaryText(bytes), binary: true });
      else if (kind === EVENT.osc) { this.reportState(); send({ t: "osc", id, code: a, payload: decoder.decode(bytes), anchor: b, row: range?.[0] ?? 0 }); }
      else if (kind === EVENT.title) send({ t: "title", id, title: decoder.decode(bytes) });
      else if (kind === EVENT.bell) send({ t: "bell", id });
      else if (kind === EVENT.anchor) send({ t: "anchors", id, moved: new Int32Array(bytes.buffer) });
      else if (kind === EVENT.selection) send({ t: "selection", id, text: decoder.decode(bytes), range });
      else if (kind === EVENT.found) send({ t: "found", id, request: this.finding, index: a, count: b, range });
    }
    if (withState) this.reportState();
  }

  private reportState() {
    const state: PaneState = this.engine.state(this.at);
    const key = Object.values(state).join();
    if (key === this.sent) return;
    this.sent = key;
    send({ t: "state", id: this.id, state });
  }

  draw(now: number) {
    clearTimeout(this.wake);
    this.drawnAt = now;
    const { x } = this.engine;
    if (this.shown && this.gl && x.pane_frame(this.at, now)) {
      const { epoch, crowded, glyphs } = this.engine.requests(this.at, this.metrics);
      if (epoch !== this.epoch) { this.epoch = epoch; this.gl.setMetrics(this.metrics, this.baseline); }
      for (const { slot, flags, bytes } of glyphs) {
        if (flags & 8) { this.gl.uploadMask(slot, bytes); continue; }
        const made = this.raster(decoder.decode(bytes), flags);
        if (made.kind === "mask") this.gl.uploadMask(slot, made.bytes);
        else { this.gl.uploadInk(slot, made.bytes); x.pane_glyph_is_colour(this.at, slot); }
      }
      this.gl.draw(this.engine.frame(this.at));
      // One screen needs more glyphs than the atlas has room for: draw it again with a larger one.
      if (crowded && this.metrics.atlasPx < MAX_ATLAS_PX) { this.setFont(this.font, this.metrics.atlasPx * 2); schedule(this); }
    }
    this.report(true);
    const next = x.pane_wake(this.at, now);
    if (next === 0) schedule(this);
    else if (next > 0) this.wake = setTimeout(() => schedule(this), next);
  }

  private attach() {
    try {
      this.gl = createGlRenderer(this.canvas);
      this.gl.setMetrics(this.metrics, this.baseline);
    } catch (error) {
      send({ t: "failed", id: this.id, reason: String(error), alive: true });
      return;
    }
    this.epoch = -1;
    this.engine.x.pane_invalidate(this.at);
    schedule(this);
  }

  private lost() {
    this.gl?.forget();
    if (this.parked) return;
    const now = performance.now();
    this.losses = this.losses.filter((at) => now - at < LOSS_WINDOW_MS);
    this.losses.push(now);
    if (this.losses.length >= LOSS_LIMIT) send({ t: "failed", id: this.id, reason: "the GPU keeps dropping this terminal", alive: true });
  }
}

const panes = new Map<number, Pane>();
const due = new Set<Pane>();
let late: ReturnType<typeof setTimeout> | undefined;

/** Draws `pane` in the next display frame, with every other pane that asked. */
function schedule(pane: Pane) {
  due.add(pane);
  if (late !== undefined) return;
  late = setTimeout(beat, BEAT_LATE_MS);
  send({ t: "beat" });
}

function beat() {
  clearTimeout(late);
  late = undefined;
  const now = performance.now();
  const batch = [...due];
  due.clear();
  for (const pane of batch) guard(pane.id, () => pane.draw(now));
}

/**
 * A pane that throws is reported and closed; the others go on. Not after a trap: the module's
 * stack is not unwound by one, so nothing it does for another pane can be trusted.
 */
function guard(id: number | null, run: () => void) {
  try { run(); } catch (error) {
    send({ t: "failed", id: error instanceof WebAssembly.RuntimeError ? null : id, reason: String(error), alive: false });
    if (id !== null) panes.delete(id);
  }
}

/** The page hands these over just before its frame is painted: waiting for a beat would show them a frame late. */
const BY_HAND: ReadonlySet<ToWorker["t"]> = new Set(["wheel", "pointer", "scroll"]);

function handle(engine: Engine, message: ToWorker) {
  if (message.t === "beat") { beat(); return; }
  if (message.t === "ping") { send({ t: "pong", id: null }); return; }
  const { x } = engine;
  const now = performance.now();
  if (message.t === "open") {
    const at = x.pane_open(message.cols, message.rows, message.history);
    const pane = new Pane(message.id, engine, at, message.canvas, message.font);
    panes.set(message.id, pane);
    x.pane_theme(at, engine.put(new Uint8Array(message.theme.buffer)));
    x.pane_options(at, message.options, message.history);
    pane.report(true);
    return;
  }
  const pane = panes.get(message.id);
  if (!pane) return;
  const { at, id } = pane;
  switch (message.t) {
    case "write":
      x.pane_feed(at, engine.put(message.bytes), now);
      send({ t: "ack", id, tokens: [message.token] });
      break;
    case "close": panes.delete(id); due.delete(pane); pane.close(); return;
    case "resize": x.pane_resize(at, message.cols, message.rows); break;
    case "box": pane.setBox(message.width, message.height); return;
    case "font": pane.setFont(message.font); break;
    case "theme": x.pane_theme(at, engine.put(new Uint8Array(message.theme.buffer))); break;
    case "options": x.pane_options(at, message.options, message.history); break;
    case "shown": pane.setShown(message.shown); return;
    case "focus": x.pane_focus(at, Number(message.focused), now); break;
    case "key": {
      const key = encoder.encode(message.key);
      const code = encoder.encode(message.code);
      const both = new Uint8Array(key.length + code.length);
      both.set(key);
      both.set(code, key.length);
      x.pane_key(at, engine.put(both), key.length, message.mods, now);
      break;
    }
    case "input": x.pane_input(at, engine.put(encoder.encode(message.text)), Number(message.typed), now); break;
    case "paste": x.pane_paste(at, engine.put(encoder.encode(message.text)), now); break;
    case "wheel": x.pane_wheel(at, message.dy, message.by, Number(message.notched), message.x, message.y, message.mods, now); break;
    case "scroll": x.pane_scroll(at, SCROLL[message.to], message.value, now); break;
    case "pointer": x.pane_pointer(at, POINTER[message.kind], message.button, message.x, message.y, message.mods, message.clicks, now); break;
    case "select": x.pane_select(at, SELECT[message.what], message.from, message.to); break;
    case "find":
      pane.finding = message.request;
      x.pane_find(at, engine.put(encoder.encode(message.query)), Number(message.caseSensitive) | Number(message.backwards) << 1 | Number(message.incremental) << 2, now);
      break;
    case "underline": x.pane_underline(at, message.line, message.from, message.endLine, message.to); break;
    case "rows": pane.report(true); send({ t: "rows", id, request: message.request, rows: engine.rows(at, message.from, message.to, message.normal) }); return;
    case "serialize": { const bytes = engine.serialize(at); send({ t: "serialized", id, request: message.request, bytes }, [bytes.buffer]); return; }
    case "clear": x.pane_clear(at); break;
    case "reset": x.pane_reset(at); break;
  }
  // Bytes for the program and the page's events go out now; the mirrored state with the frame.
  pane.report(false);
  if (BY_HAND.has(message.t) && now - pane.drawnAt > SAME_FRAME_MS) { due.delete(pane); pane.draw(now); }
  else schedule(pane);
}

/** Messages that arrive before the module has loaded wait here, in order. */
const early: ToWorker[] = [];
scope.onmessage = ({ data }) => { early.push(data); };
loadEngine(wasmUrl).then((engine) => {
  const run = (message: ToWorker) => guard(message.id, () => handle(engine, message));
  scope.onmessage = ({ data }) => run(data);
  send({ t: "ready" });
  for (const message of early.splice(0)) run(message);
}, (error: unknown) => send({ t: "failed", id: null, reason: String(error), alive: false }));
