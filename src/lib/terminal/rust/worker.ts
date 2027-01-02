// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The thread every Rust terminal lives on. It parses output as it arrives,
 * acknowledges it at once, and draws at most once per display frame, so a busy
 * page delays neither the program nor the picture. Output that asks for much
 * work is taken in steps, and what else has arrived has its turn between them.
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
/**
 * How long a context may take to come back before the pane gives up. After a crash of the graphics process
 * it takes about a second; one that was taken for another may never come. In steps, so that a machine that
 * slept meanwhile does not wake up to the end of it.
 */
const BACK_STEPS = 5;
const BACK_STEP_MS = 1_000;

/** A beat this late means the page is busy or hidden: draw without it. */
const BEAT_LATE_MS = 40;
/** What the reader's own hand moves is drawn at once, unless the pane was drawn this recently. */
const SAME_FRAME_MS = 6;
/** The first output this soon after a key, if it is this short, is taken for its echo: it is drawn at once too. */
const ECHO_WITHIN_MS = 80;
const ECHO_MAX_BYTES = 1024;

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
  /** Whether its context is lost and the browser has said so: only then can it be asked for again. */
  private gone = false;
  /** Whether the loss that comes next is the pane's own doing. */
  private gaveBack = false;
  private waitingForContext: ReturnType<typeof setTimeout> | undefined;
  private closed = false;
  private sent = "";
  /** The size the canvas gets with the next picture. */
  private box: { width: number; height: number } | null = null;
  drawnAt = -Infinity;
  /** When a key last went to the program whose echo is still to come. */
  typedAt = -Infinity;
  /** The write whose output is not all taken yet, and what has to wait for it. */
  taking: number | null = null;
  readonly waiting: ToWorker[] = [];
  /** The find the next `found` event answers. */
  finding = 0;

  constructor(readonly id: number, readonly engine: Engine, readonly at: number, private readonly canvas: OffscreenCanvas, font: FontSpec) {
    // Without `preventDefault` a context is gone for good, as a closed pane's should be.
    canvas.addEventListener("webglcontextlost", (event) => { if (!this.closed) { event.preventDefault(); this.lost(); } });
    canvas.addEventListener("webglcontextrestored", () => this.back());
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
    this.box = { width: Math.max(1, width), height: Math.max(1, height) };
    this.draw(performance.now());
  }

  /** Resizing clears the canvas. Only what draws in the same task does it, so that an empty one is never shown. */
  private takeBox() {
    if (!this.box) return;
    Object.assign(this.canvas, this.box);
    this.box = null;
    this.engine.x.pane_invalidate(this.at);
  }

  setShown(shown: boolean) {
    this.shown = shown;
    clearTimeout(this.park);
    if (!shown) {
      // Nobody misses its picture: the time a context may take is counted from when it is shown again.
      clearTimeout(this.waitingForContext);
      this.park = setTimeout(() => {
        this.parked = true;
        const had = this.gl !== null && !this.gl.isLost();
        this.gl?.dispose();
        // Not where the browser cannot take one back: then the next loss is not the pane's own.
        this.gaveBack = had && this.gl!.isLost();
      }, PARK_AFTER_MS);
      return;
    }
    const parked = this.parked;
    this.parked = false;
    if (!this.gl?.isLost()) { schedule(this); return; }
    // Asked for before the browser has said that it is lost, it is refused: then `lost` asks.
    if (parked && this.gone) this.gl.restore();
    this.waitForContext();
  }

  /** Ends the pane, also one that failed. Nothing may use its memory in the module after this. */
  close() {
    if (this.closed) return;
    this.closed = true;
    for (const timer of [this.park, this.wake, this.waitingForContext]) clearTimeout(timer);
    due.delete(this);
    working.delete(this);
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
      else if (kind === EVENT.found) send({ t: "found", id, request: this.finding, index: a, count: b, range, invalid: bytes.length > 0 });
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

  /** Brings the picture up to date, unless earlier ones are still being drawn: then the next beat asks again. */
  draw(now: number) {
    clearTimeout(this.wake);
    const { x } = this.engine;
    const drawable = this.shown && this.gl !== null;
    const behind = drawable && this.gl!.behind();
    const seen = drawable && !behind;
    if (seen) this.takeBox();
    if (this.gl && seen && x.pane_frame(this.at, now)) {
      this.drawnAt = now;
      const { epoch, crowded, glyphs } = this.engine.requests(this.at, this.metrics);
      if (epoch !== this.epoch) { this.epoch = epoch; this.gl.setMetrics(this.metrics, this.baseline); }
      for (const { slot, flags, x: gx, y: gy, w: gw, h: gh, span, bytes } of glyphs) {
        const rect = { x: gx, y: gy, w: gw, h: gh };
        if (flags & 8) { this.gl.uploadMask(slot, bytes, rect); continue; }
        const made = this.raster(decoder.decode(bytes), flags, span);
        if (made.kind === "mask") this.gl.uploadMask(slot, made.bytes, rect);
        else { this.gl.uploadInk(slot, made.bytes, rect); x.pane_glyph_is_colour(this.at, slot); }
      }
      this.gl.draw(this.engine.frame(this.at));
      // One screen needs more glyphs than the atlas has room for: draw it again with a larger one.
      if (crowded && this.metrics.atlasPx < MAX_ATLAS_PX) { this.setFont(this.font, this.metrics.atlasPx * 2); schedule(this); }
    }
    const next = seen ? x.pane_wake(this.at, now) : x.pane_idle(this.at, now);
    this.report(true);
    if (x.pane_busy(this.at)) goOn(this);
    if (next === 0 || behind) schedule(this);
    else if (next > 0) this.wake = setTimeout(() => schedule(this), next);
  }

  /** The context is there again. One that a closed pane had asked for goes back at once: it counts towards the worker's few. */
  private back() {
    if (trapped) return;
    if (this.closed) { this.canvas.getContext("webgl2")?.getExtension("WEBGL_lose_context")?.loseContext(); return; }
    this.gone = false;
    clearTimeout(this.waitingForContext);
    this.attach();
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

  /** Gives up when the context stays away. The screen and the history are still here to be handed over. */
  private waitForContext(steps = BACK_STEPS) {
    clearTimeout(this.waitingForContext);
    this.waitingForContext = setTimeout(() => {
      if (steps > 1) this.waitForContext(steps - 1);
      else send({ t: "failed", id: this.id, reason: "the GPU took this terminal's drawing away and did not give it back", alive: true });
    }, BACK_STEP_MS);
  }

  private lost() {
    this.gl?.forget();
    this.gone = true;
    const ours = this.gaveBack;
    this.gaveBack = false;
    if (this.parked) return;
    // Shown again before this came. It can be asked for once the event is over.
    if (ours) { setTimeout(() => { if (!this.closed && !this.parked && this.gone) this.gl?.restore(); }); return; }
    if (this.shown) this.waitForContext();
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
  // One that failed or was closed meanwhile is no longer there to be drawn.
  for (const pane of batch) if (panes.get(pane.id) === pane) guard(pane.id, () => pane.draw(now));
}

/** The module trapped. Its stack is not unwound by that, so nothing it does for any pane can be trusted. */
let trapped = false;

/** A pane that throws is reported and closed; the others go on. Not after a trap: the page ends the worker. */
function guard(id: number | null, run: () => void) {
  if (trapped) return;
  try { run(); } catch (error) {
    trapped = error instanceof WebAssembly.RuntimeError;
    send({ t: "failed", id: trapped ? null : id, reason: String(error), alive: false });
    const pane = id === null || trapped ? undefined : panes.get(id);
    if (!pane) return;
    panes.delete(pane.id);
    guard(null, () => pane.close());
  }
}

/** Panes with work left, in turns, and the way back here after what has arrived meanwhile. */
const working = new Set<Pane>();
const turns = new MessageChannel();
let turnAsked = false;
turns.port1.onmessage = () => {
  turnAsked = false;
  const [pane] = working;
  if (!pane) return;
  working.delete(pane);
  guard(pane.id, () => step(pane));
  askTurn();
};

function goOn(pane: Pane) {
  working.add(pane);
  askTurn();
}

function askTurn() {
  if (turnAsked || working.size === 0) return;
  turnAsked = true;
  turns.port2.postMessage(null);
}

/** One step of a pane's work, or the messages that waited for the last one. */
function step(pane: Pane) {
  if (panes.get(pane.id) !== pane) return;
  const { x } = pane.engine;
  if (x.pane_busy(pane.at)) { x.pane_go_on(pane.at); pane.report(false); schedule(pane); }
  if (settled(pane)) while (pane.waiting.length && settled(pane)) handle(pane.engine, pane.waiting.shift()!, true);
}

/** Whether all output so far is taken. If so its write is acknowledged, else the rest has its turn. */
function settled(pane: Pane): boolean {
  if (pane.engine.x.pane_busy(pane.at)) { goOn(pane); return false; }
  if (pane.taking !== null) { send({ t: "ack", id: pane.id, tokens: [pane.taking] }); pane.taking = null; }
  return true;
}

/** Done at once, also ahead of output that is still being taken: the person's own hand, and what is only about the picture. */
const AT_ONCE: ReadonlySet<ToWorker["t"]> = new Set(["key", "input", "paste", "wheel", "scroll", "pointer", "focus", "box", "shown", "underline", "close"]);

/** The page hands these over just before its frame is painted: waiting for a beat would show them a frame late. */
const BY_HAND: ReadonlySet<ToWorker["t"]> = new Set(["wheel", "pointer", "scroll"]);

function handle(engine: Engine, message: ToWorker, itsTurn = false) {
  if (message.t === "beat") { beat(); return; }
  if (message.t === "ping") { send({ t: "pong", id: null }); return; }
  const { x } = engine;
  const now = performance.now();
  if (message.t === "open") {
    const at = x.pane_open(message.cols, message.rows, message.history);
    let pane: Pane;
    try { pane = new Pane(message.id, engine, at, message.canvas, message.font); } catch (error) {
      if (!(error instanceof WebAssembly.RuntimeError)) x.pane_close(at);
      throw error;
    }
    panes.set(message.id, pane);
    x.pane_theme(at, engine.put(new Uint8Array(message.theme.buffer)));
    x.pane_options(at, message.options, message.history);
    pane.report(true);
    return;
  }
  const pane = panes.get(message.id);
  if (!pane) return;
  const { at, id } = pane;
  if (!itsTurn && !AT_ONCE.has(message.t) && (pane.waiting.length > 0 || x.pane_busy(at))) { pane.waiting.push(message); return; }
  const took = (seq: number, refused = false) => {
    if (seq) send({ t: "took", id, seq, refused, bracketed: engine.state(at).bracketedPaste });
  };
  switch (message.t) {
    case "write":
      x.pane_feed(at, engine.put(message.bytes), now);
      pane.taking = message.token;
      // What the output says goes out ahead of the word that it was read.
      pane.report(false);
      if (settled(pane) && message.bytes.length <= ECHO_MAX_BYTES && now - pane.typedAt < ECHO_WITHIN_MS && now - pane.drawnAt > SAME_FRAME_MS) {
        pane.typedAt = -Infinity;
        due.delete(pane);
        pane.draw(now);
      } else schedule(pane);
      return;
    case "close": panes.delete(id); pane.close(); return;
    case "resize": x.pane_resize(at, message.cols, message.rows); break;
    case "box": pane.setBox(message.width, message.height); return;
    case "font": pane.setFont(message.font); break;
    case "theme": x.pane_theme(at, engine.put(new Uint8Array(message.theme.buffer))); break;
    case "options": x.pane_options(at, message.options, message.history); break;
    case "shown": pane.setShown(message.shown); return;
    case "focus": x.pane_focus(at, Number(message.focused), now); break;
    case "key": {
      const eventType = message.eventType ?? 1;
      if (eventType !== 3) pane.typedAt = now;
      const key = encoder.encode(message.key);
      const code = encoder.encode(message.code);
      const text = message.text ? encoder.encode(message.text) : new Uint8Array(0);
      const packed = new Uint8Array(key.length + code.length + text.length);
      packed.set(key);
      packed.set(code, key.length);
      if (text.length > 0) packed.set(text, key.length + code.length);
      const packedMods = (message.mods & 0x0f) | ((eventType & 0x03) << 4);
      x.pane_key(at, engine.put(packed), key.length, code.length, packedMods, message.shiftedKey ?? 0, message.baseLayoutKey ?? 0, now);
      pane.report(false);
      took(message.seq);
      break;
    }
    case "input": if (message.typed) pane.typedAt = now; x.pane_input(at, engine.put(encoder.encode(message.text)), Number(message.typed), now); pane.report(false); took(message.seq); break;
    case "paste": {
      const pasted = x.pane_paste(at, engine.put(encoder.encode(message.text)), Number(message.bracketed), now);
      pane.report(false);
      took(message.seq, !pasted);
      break;
    }
    case "wheel": x.pane_wheel(at, message.dy, message.by, Number(message.notched), message.x, message.y, message.mods, now); break;
    case "scroll": x.pane_scroll(at, SCROLL[message.to], message.value, now); break;
    case "pointer": x.pane_pointer(at, POINTER[message.kind], message.button, message.x, message.y, message.mods, message.clicks, now); break;
    case "select": x.pane_select(at, SELECT[message.what], message.from, message.to); break;
    case "find":
      pane.finding = message.request;
      x.pane_find(
        at,
        engine.put(encoder.encode(message.query)),
        Number(message.caseSensitive)
          | (Number(message.backwards) << 1)
          | (Number(message.incremental) << 2)
          | (Number(message.regex) << 3)
          | (Number(message.wholeWord) << 4),
        now,
      );
      break;
    case "underline": x.pane_underline(at, message.line, message.from, message.endLine, message.to); break;
    case "rows": pane.report(true); send({ t: "rows", id, request: message.request, ...engine.rows(at, message.from, message.to, message.normal, message.links) }); return;
    case "serialize": case "clear": {
      // Both want all output taken, also what is held back.
      x.pane_settle(at);
      if (!settled(pane)) { pane.waiting.unshift(message); return; }
      if (message.t === "clear") { x.pane_clear(at); break; }
      // What was held back may ask something: once the screen is handed over, nobody passes the answer on.
      pane.report(false);
      const bytes = engine.serialize(at);
      send({ t: "serialized", id, request: message.request, bytes }, [bytes.buffer]);
      return;
    }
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
