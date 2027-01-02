// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** What the Rust terminal asks of a browser, by hand: events, elements, a glyph canvas and a WebGL2 context that keeps what it is given. */
import { vi } from "vitest";

type Run = (event: FakeEvent) => void;

export class FakeEvent {
  target: unknown = null;
  defaultPrevented = false;
  stopped = false;
  constructor(readonly type: string, init: object = {}) { Object.assign(this, init); }
  preventDefault() { this.defaultPrevented = true; }
  stopPropagation() { this.stopped = true; }
}
class FakeMouseEvent extends FakeEvent {}
class FakeWheelEvent extends FakeEvent { static readonly DOM_DELTA_LINE = 1; }

/** Listeners match on type, function and capture, as the DOM's do. */
export class FakeTarget {
  parent: FakeTarget | null = null;
  private listeners: { type: string; run: Run; capture: boolean }[] = [];
  private static captures(options?: boolean | AddEventListenerOptions) { return typeof options === "boolean" ? options : options?.capture ?? false; }
  addEventListener(type: string, run: Run, options?: boolean | AddEventListenerOptions) {
    const capture = FakeTarget.captures(options);
    if (!this.listeners.some((one) => one.type === type && one.run === run && one.capture === capture)) this.listeners.push({ type, run, capture });
  }
  removeEventListener(type: string, run: Run, options?: boolean | EventListenerOptions) {
    const capture = FakeTarget.captures(options);
    this.listeners = this.listeners.filter((one) => one.type !== type || one.run !== run || one.capture !== capture);
  }
  get listening() { return this.listeners.length; }
  /** Down through the parents' capture listeners, then up again. */
  fire(type: string, init: object = {}, bubbles = true): FakeEvent {
    const event = new FakeEvent(type, init);
    event.target = this;
    const path: FakeTarget[] = [];
    for (let at: FakeTarget | null = this; at; at = at.parent) path.push(at);
    const steps = [...path.map((at) => ({ at, capture: true })).reverse(), ...(bubbles ? path : [this]).map((at) => ({ at, capture: false }))];
    for (const { at, capture } of steps) {
      if (event.stopped) break;
      for (const one of [...at.listeners]) if (one.type === type && one.capture === capture) one.run(event);
    }
    return event;
  }
}

const HEX = /^#([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})?$/i;
/** One pixel. Knows `#rrggbb` and `#rrggbbaa`; anything else is an invalid colour, which a canvas ignores. */
function colourProbe() {
  let style = [0, 0, 0, 255];
  let pixel = [0, 0, 0, 0];
  return {
    clearRect: () => { pixel = [0, 0, 0, 0]; },
    set fillStyle(css: string) { const hex = HEX.exec(css); if (hex) style = hex.slice(1).map((two: string | undefined) => (two === undefined ? 255 : parseInt(two, 16))); },
    fillRect: () => { pixel = style; },
    getImageData: () => ({ data: Uint8ClampedArray.from(pixel) }),
  };
}

export class FakeElement extends FakeTarget {
  readonly style: Record<string, string> = {};
  readonly attributes = new Map<string, string>();
  children: FakeElement[] = [];
  className = "";
  textContent = "";
  tabIndex = -1;
  width = 300;
  height = 150;
  rect = { left: 0, top: 0 };
  selectionStart = 0;
  selectionEnd = 0;
  focusedWith: unknown = null;
  offscreen: FakeCanvas | null = null;
  private text = "";
  constructor(readonly tag: string) { super(); }
  get value() { return this.text; }
  /** As the DOM does it, the caret goes to the end. */
  set value(text: string) { this.text = text; this.selectionStart = this.selectionEnd = text.length; }
  get classes() { return this.className.split(" ").filter(Boolean); }
  readonly classList = {
    add: (name: string) => { if (!this.classes.includes(name)) this.className = [...this.classes, name].join(" "); },
    remove: (name: string) => { this.className = this.classes.filter((one) => one !== name).join(" "); },
    contains: (name: string) => this.classes.includes(name),
  };
  setAttribute(name: string, value: string) { this.attributes.set(name, value); }
  append(...nodes: FakeElement[]) { for (const node of nodes) { node.remove(); node.parent = this; this.children.push(node); } }
  remove() {
    if (this.parent instanceof FakeElement) this.parent.children = this.parent.children.filter((one) => one !== this);
    this.parent = null;
  }
  contains(node: FakeTarget | null) { for (let at = node; at; at = at.parent) if (at === this) return true; return false; }
  closest(selector: string) { for (let at: FakeTarget | null = this; at instanceof FakeElement; at = at.parent) if (at.classes.includes(selector.slice(1))) return at; return null; }
  getBoundingClientRect() { return this.rect; }
  focus(options: unknown) { this.focusedWith = options; this.fire("focus", {}, false); }
  getContext() { return colourProbe(); }
  transferControlToOffscreen() { return (this.offscreen = new FakeCanvas(this.width, this.height)); }
  /** The first element below this one with that class. */
  find(name: string): FakeElement {
    const all = (at: FakeElement): FakeElement[] => at.children.flatMap((one) => [one, ...all(one)]);
    const found = all(this).find((one) => one.classes.includes(name));
    if (!found) throw new Error(`no .${name} here`);
    return found;
  }
}

export interface Drawn { text: string; font: string; x: number; y: number; scale: number; clip: number[] }
/** 0.6 em wide, 0.9 em above the baseline and 0.3 below: 10 px at ratio 2 is a cell of 12 by 24. */
export class GlyphContext {
  static readonly made: GlyphContext[] = [];
  font = "10px sans-serif";
  fillStyle = "";
  textBaseline = "";
  /** RGBA the next drawn text leaves in the first pixels, the rest is clear. */
  static ink: (text: string) => number[][] = () => [[255, 255, 255, 255]];
  readonly drawn: Drawn[] = [];
  private at = { x: 0, y: 0, scale: 1, clip: [] as number[], rect: [] as number[] };
  private saved: GlyphContext["at"][] = [];
  private pixels: number[][] = [];
  constructor() { GlyphContext.made.push(this); }
  measureText(text: string) {
    const size = Number(/([\d.]+)px/.exec(this.font)?.[1]);
    return { width: size * 0.6 * [...text].length, fontBoundingBoxAscent: size * 0.9, fontBoundingBoxDescent: size * 0.3 };
  }
  clearRect() { this.pixels = []; }
  save() { this.saved.push({ ...this.at }); }
  restore() { this.at = this.saved.pop() ?? this.at; }
  beginPath() { this.at.rect = []; }
  rect(...box: number[]) { this.at.rect = box; }
  clip() { this.at.clip = this.at.rect; }
  translate(x: number, y: number) { this.at.x += x; this.at.y += y; }
  scale(x: number) { this.at.scale *= x; }
  fillText(text: string) {
    const { x, y, scale, clip } = this.at;
    this.drawn.push({ text, font: this.font, x, y, scale, clip });
    // Drawn over what is there, which only `clearRect` takes away.
    const ink = GlyphContext.ink(text);
    this.pixels = [...ink, ...this.pixels.slice(ink.length)];
  }
  getImageData(_x: number, _y: number, width: number, height: number) {
    const data = new Uint8ClampedArray(width * height * 4);
    data.set(this.pixels.flat());
    return { data };
  }
}

export interface FakeTexture { size: number; format: string; deleted: boolean; uploads: { x: number; y: number; w: number; h: number; bytes: Uint8Array | Uint16Array }[] }
interface FakeProgram { sources: string[]; uniforms: Record<string, unknown[]> }
export interface DrawCall { uniforms: Record<string, unknown[]>; count: number; instanced: boolean; instances: Uint8Array; scissor: number[] | null }

/** Enough of WebGL2 to say what each draw call would have read. Names it does not know do nothing. */
export class FakeGl {
  readonly textures: FakeTexture[] = [];
  readonly draws: DrawCall[] = [];
  /** `bufferData` and `bufferSubData`, by the bytes each took. */
  readonly buffered: { whole: boolean; at: number; bytes: number }[] = [];
  viewport: number[] = [];
  lost = false;
  linkError: string | null = null;
  /** Frames handed over that are not drawn yet stay unfinished while this is so. */
  slow = false;
  /** How many frames it was asked to say the end of, and did not finish. */
  unfinished = 0;
  private readonly bound = new Map<number, FakeTexture>();
  private unit = 0;
  private program: FakeProgram = { sources: [], uniforms: {} };
  private memory = new Uint8Array();
  private scissor: number[] | null = null;
  private scissorBox: number[] = [];
  private restorable = false;
  private returning = false;
  /** Whether the browser gives a context back that it is asked for. */
  returns = true;
  /** Asked for when it could not be had: a browser refuses that, and forgets it. */
  refused = 0;
  /** The contexts that are not lost, oldest first. A browser lets a worker have four. */
  static readonly living: FakeGl[] = [];
  readonly context: WebGL2RenderingContext;
  constructor(private readonly canvas: FakeCanvas, extension: boolean) {
    this.live();
    const calls: Record<string, unknown> = {
      isContextLost: () => this.lost,
      getExtension: () => (extension ? { loseContext: () => this.lose(), restoreContext: () => this.restore() } : null),
      createProgram: (): FakeProgram => ({ sources: [], uniforms: {} }),
      createShader: () => (this.lost ? null : { source: "" }),
      shaderSource: (shader: { source: string }, source: string) => { shader.source = source; },
      attachShader: (program: FakeProgram, shader: { source: string }) => { program.sources.push(shader.source); },
      getProgramParameter: () => !this.lost && this.linkError === null,
      getProgramInfoLog: () => this.linkError,
      useProgram: (program: FakeProgram) => { this.program = program; },
      getUniformLocation: (program: FakeProgram, name: string) => ({ program, name }),
      createTexture: () => { const made: FakeTexture = { size: 0, format: "", deleted: false, uploads: [] }; this.textures.push(made); return made; },
      deleteTexture: (texture: FakeTexture) => { texture.deleted = true; },
      TEXTURE0: 0, TEXTURE1: 1, TEXTURE2: 2,
      activeTexture: (unit: number) => { this.unit = unit; },
      bindTexture: (_: string, texture: FakeTexture) => { this.bound.set(this.unit, texture); },
      texStorage2D: (_: string, _levels: number, format: string, size: number) => { Object.assign(this.bound.get(this.unit)!, { format, size }); },
      texSubImage2D: (_: string, _level: number, x: number, y: number, w: number, h: number, _format: string, _type: string, bytes: Uint8Array | Uint16Array) => { this.bound.get(this.unit)!.uploads.push({ x, y, w, h, bytes: bytes.slice() }); },
      bufferData: (_: string, bytes: Uint8Array, _usage: string, from: number, length: number) => { this.memory = bytes.slice(from, from + length); this.buffered.push({ whole: true, at: 0, bytes: length }); },
      bufferSubData: (_: string, at: number, bytes: Uint8Array, from: number, length: number) => { this.memory.set(bytes.subarray(from, from + length), at); this.buffered.push({ whole: false, at, bytes: length }); },
      viewport: (...box: number[]) => { this.viewport = box; },
      enable: (what: string) => { if (what === "SCISSOR_TEST") this.scissor = this.scissorBox; },
      disable: (what: string) => { if (what === "SCISSOR_TEST") this.scissor = null; },
      scissor: (...box: number[]) => { this.scissorBox = box; if (this.scissor) this.scissor = box; },
      drawArraysInstanced: (_: string, _first: number, _count: number, count: number) => this.drew(count, true),
      drawArrays: () => this.drew(1, false),
      fenceSync: () => { if (this.slow) this.unfinished += 1; return { slow: this.slow }; },
      getSyncParameter: (fence: { slow: boolean }) => (fence.slow && this.slow ? "UNSIGNALED" : "SIGNALED"),
    };
    this.context = new Proxy(calls, {
      get: (known, name) => {
        if (typeof name !== "string") return undefined;
        if (name in known) return known[name];
        if (name.startsWith("uniform")) return (at: { program: FakeProgram; name: string }, ...values: unknown[]) => { at.program.uniforms[at.name] = values.map((value) => (value instanceof Int32Array ? value.slice() : value)); };
        return /^[A-Z][A-Z0-9_]*$/.test(name) ? name : () => ({});
      },
    }) as unknown as WebGL2RenderingContext;
  }
  private drew(count: number, instanced: boolean) {
    if (!this.lost) this.draws.push({ uniforms: { ...this.program.uniforms }, count, instanced, instances: this.memory.slice(), scissor: this.scissor });
  }
  /** The event comes later, as a browser sends it, and only one that is held (`preventDefault`) can be restored. */
  lose() {
    if (this.lost) return;
    this.lost = true;
    FakeGl.living.splice(FakeGl.living.indexOf(this), 1);
    // Nothing it held comes back with the context.
    this.textures.length = 0;
    this.memory = new Uint8Array();
    queueMicrotask(() => { this.restorable = this.canvas.fire("webglcontextlost").defaultPrevented; });
  }
  /** It is lost until just before the event that says it is back. */
  restore() {
    if (!this.lost || !this.restorable) { this.refused += 1; return; }
    if (this.returning || !this.returns) return;
    this.returning = true;
    queueMicrotask(() => {
      this.lost = this.restorable = this.returning = false;
      // What the renderer it belonged to did meanwhile is not in it.
      this.textures.length = 0;
      this.live();
      this.canvas.fire("webglcontextrestored");
    });
  }
  /** One too many takes the oldest one's away. */
  private live() {
    FakeGl.living.push(this);
    if (FakeGl.living.length > 4) FakeGl.living[0].lose();
  }
}

/** An `OffscreenCanvas`. A context is made once and stays the same, also after it was lost. */
export class FakeCanvas extends FakeTarget {
  static webgl: "yes" | "no" | "no extension" = "yes";
  gl: FakeGl | null = null;
  constructor(public width: number, public height: number) { super(); }
  getContext(kind: string) {
    if (kind === "2d") return new GlyphContext();
    if (FakeCanvas.webgl === "no") return null;
    this.gl ??= new FakeGl(this, FakeCanvas.webgl === "yes");
    return this.gl.context;
  }
}

/** The page's globals, until `vi.unstubAllGlobals`. Returns the window. */
export function installPage(devicePixelRatio = 1): FakeTarget {
  const window = new FakeTarget();
  GlyphContext.made.length = 0;
  GlyphContext.ink = () => [[255, 255, 255, 255]];
  FakeCanvas.webgl = "yes";
  FakeGl.living.length = 0;
  for (const [name, value] of Object.entries({
    window, devicePixelRatio, document: { createElement: (tag: string) => new FakeElement(tag) },
    Element: FakeElement, Node: FakeElement, MouseEvent: FakeMouseEvent, WheelEvent: FakeWheelEvent, OffscreenCanvas: FakeCanvas,
  })) vi.stubGlobal(name, value);
  return window;
}
