// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The page's end of a Rust terminal: a canvas the worker draws, a textarea for
 * the keyboard, and the part of xterm's `Terminal` a session uses, answered
 * from state the worker mirrors here. No terminal logic lives in this file.
 *
 * Reading text is the one difference in kind. Rows live in the worker, so a
 * caller asks for them first (`load`) and then reads them as it would xterm's;
 * what it got stays readable until the rows' numbers change.
 */
import type { ILink, ILinkProvider, ITheme } from "@xterm/xterm";
import type { BufferMarker } from "../commandBlocks";
import type { LinkBuffer, LinkRange } from "../links";
import { isWheelNotch } from "../scrollFeel";
import { ATLAS_PX, measureCell, type FontSpec } from "./glyphs";
import type { Metrics } from "./gl";
import {
  MOD_ALT, MOD_CTRL, MOD_META, MOD_SHIFT, OPTION_LIGATURES, OPTION_MAC, OPTION_META_IS_ALT, OPTION_SMOOTH, THEME_WORDS,
  type FromWorker, type PaneState, type RowText, type ThemeWords, type ToWorker,
} from "./protocol";
import { associatedKeyText, baseLayoutCodepoint, shiftedCodepoint } from "../kittyKeyboard";
import { attachTextInput } from "./textInput";

export interface RustTerminalOptions {
  fontFamily: string;
  fontSize: number;
  lineHeight: number;
  scrollback: number;
  theme: ITheme;
  macOptionIsMeta: boolean;
  smooth: boolean;
  mac: boolean;
  ligatures?: boolean;
  /** A link the program marked itself (OSC 8) is under the pointer, or no more. Its text can say anything. */
  hoverLink: (link: { uri: string; range: LinkRange } | null) => void;
  /** Such a link was clicked. Only web addresses get here. */
  openLink(event: MouseEvent, uri: string): void;
}

export interface TerminalPort {
  post(message: ToWorker, transfer?: Transferable[]): void;
  /** Hands `id`'s messages to `receive` until the returned function is called. */
  listen(id: number, receive: (message: FromWorker) => void): () => void;
}

type Listener<T> = (value: T) => void;
class Emitter<T> {
  private readonly all = new Set<Listener<T>>();
  readonly on = (run: Listener<T>) => { this.all.add(run); return { dispose: () => { this.all.delete(run); } }; };
  emit(value: T) { for (const run of [...this.all]) run(value); }
  clear() { this.all.clear(); }
}

/** Rows read per request, at most: "copy all" of a full history arrives in parts and never blocks drawing for long. */
const ROWS_PER_REQUEST = 4_096;
const ANSI = ["black", "red", "green", "yellow", "blue", "magenta", "cyan", "white", "brightBlack", "brightRed", "brightGreen", "brightYellow", "brightBlue", "brightMagenta", "brightCyan", "brightWhite"] as const;
/** xterm's own, for the names a theme leaves out. */
const ANSI_DEFAULTS = ["#2e3436", "#cc0000", "#4e9a06", "#c4a000", "#3465a4", "#75507b", "#06989a", "#d3d7cf", "#555753", "#ef2929", "#8ae234", "#fce94f", "#729fcf", "#ad7fa8", "#34e2e2", "#eeeeec"];

let probe: CanvasRenderingContext2D | null = null;
/** Any CSS colour as an RGBA8 word, red lowest. */
export function colourWord(css: string | undefined, fallback: string): number {
  probe ??= Object.assign(document.createElement("canvas"), { width: 1, height: 1 }).getContext("2d", { willReadFrequently: true });
  if (!probe) return 0xffffffff;
  probe.clearRect(0, 0, 1, 1);
  probe.fillStyle = fallback;
  // An invalid value leaves the fallback in place.
  if (css) probe.fillStyle = css;
  probe.fillRect(0, 0, 1, 1);
  const [r, g, b, a] = probe.getImageData(0, 0, 1, 1).data;
  return (r | g << 8 | b << 16 | a << 24) >>> 0;
}

export function themeWords(theme: ITheme): ThemeWords {
  const words = new Uint32Array(THEME_WORDS);
  ANSI.forEach((name, i) => { words[i] = colourWord(theme[name], ANSI_DEFAULTS[i]); });
  const rest: [string | undefined, string][] = [
    [theme.foreground, "#ffffff"], [theme.background, "#000000"], [theme.cursor, "#ffffff"], [theme.cursorAccent, "#000000"],
    [theme.selectionBackground, "#ffffff4d"], ["#b7953866", "#b7953866"], ["#809effaa", "#809effaa"],
  ];
  rest.forEach(([css, fallback], i) => { words[ANSI.length + i] = colourWord(css, fallback); });
  return words;
}

const modsOf = (e: MouseEvent | KeyboardEvent) =>
  (e.shiftKey ? MOD_SHIFT : 0) | (e.altKey ? MOD_ALT : 0) | (e.ctrlKey ? MOD_CTRL : 0) | (e.metaKey ? MOD_META : 0);

const EMPTY: PaneState = { cols: 0, rows: 0, baseY: 0, viewportY: 0, cursorX: 0, cursorY: 0, alternate: false, bracketedPaste: false, applicationCursor: false, kittyKeyboard: 0, modifyOtherKeys: 0, mouse: 0, lines: 0, evicted: 0, offset: 0 };

export type PasteEnd = "taken" | "refused" | "lost";

interface Anchor { row: number; dead: boolean }

let nextId = 1;

export class RustTerminal {
  readonly id = nextId++;
  readonly element: HTMLDivElement;
  readonly textarea: HTMLTextAreaElement;
  cols: number;
  rows: number;
  /** Set once the worker gives up on this pane: nothing more can be asked of it. */
  failed: string | null = null;
  /** The worker has said something about this terminal: it did run. */
  ran = false;

  private readonly screen: HTMLDivElement;
  private readonly canvas: HTMLCanvasElement;
  private readonly preedit: HTMLDivElement;
  private readonly chips: HTMLDivElement;
  private state: PaneState = EMPTY;
  private metrics!: Metrics;
  private dpr = 1;
  private opened = false;
  private readonly unsent: { message: ToWorker; transfer?: Transferable[] }[] = [];
  private readonly settings: RustTerminalOptions;
  private readonly stops: (() => void)[] = [];

  private readonly writes = new Map<number, () => void>();
  private token = 0;
  private seq = 0;
  /** What the person sent and the worker has not dealt with: characters or keys, or a paste. */
  private readonly sending = new Map<number, { typed: number; paste: ((end: PasteEnd) => void) | null }>();
  private readonly sent = new Set<() => void>();
  private request = 0;
  private readonly answers = new Map<number, (message: FromWorker | null) => void>();
  private readonly cache = { normal: new Map<number, RowText>(), alternate: new Map<number, RowText>() };
  private cachedLines = -1;
  private readonly anchors = new Map<number, Anchor>();
  private markAnchor = 0;
  private selected = { text: "", range: null as [number, number, number, number] | null };
  private links: ILinkProvider | null = null;
  private hover: ILink | null = null;
  private hoverSeq = 0;
  private hoverBusy = false;
  private hoverEvent: MouseEvent | null = null;
  private hoverNext: { line: number; col: number; event: MouseEvent } | null = null;
  private keyHandler: (event: KeyboardEvent) => boolean = () => true;
  private readonly osc = new Map<number, (payload: string) => boolean>();
  private readonly events = {
    data: new Emitter<string>(), binary: new Emitter<string>(), scroll: new Emitter<void>(), resize: new Emitter<{ cols: number; rows: number }>(),
    title: new Emitter<string>(), selection: new Emitter<void>(), render: new Emitter<void>(), slow: new Emitter<boolean>(), failure: new Emitter<string>(),
  };

  readonly onData = this.events.data.on;
  readonly onBinary = this.events.binary.on;
  readonly onScroll = this.events.scroll.on;
  /** A frame that changed what the page mirrors (the cursor, the view, the size of the history) was drawn. */
  readonly onRender = this.events.render.on;
  readonly onResize = this.events.resize.on;
  readonly onTitleChange = this.events.title.on;
  readonly onSelectionChange = this.events.selection.on;
  /** The worker has not answered for a few seconds; false when it does again. */
  readonly onSlow = this.events.slow.on;
  /** The worker cannot go on. `serialize` still answers if only the GPU is gone. */
  readonly onFailure = this.events.failure.on;

  readonly parser = {
    registerOscHandler: (code: number, run: (payload: string) => boolean) => {
      this.osc.set(code, run);
      return { dispose: () => { this.osc.delete(code); } };
    },
  };

  constructor(private readonly port: TerminalPort, options: RustTerminalOptions, grid = { cols: 80, rows: 24 }) {
    this.settings = { ...options };
    this.cols = grid.cols;
    this.rows = grid.rows;
    const make = <K extends "div" | "canvas" | "textarea">(tag: K, className: string) =>
      Object.assign(document.createElement(tag), { className }) as HTMLElementTagNameMap[K];
    // The class names `terminalFocus.ts`, the erase guard and xterm.css know a terminal by.
    this.element = make("div", "terminal xterm gp-rust-terminal");
    this.screen = make("div", "xterm-screen");
    this.canvas = make("canvas", "gp-rust-terminal__canvas");
    this.chips = make("div", "gp-rust-terminal__chips");
    this.preedit = make("div", "composition-view");
    this.textarea = make("textarea", "xterm-helper-textarea");
    this.textarea.setAttribute("aria-label", "Terminal input");
    this.textarea.setAttribute("aria-multiline", "false");
    this.textarea.tabIndex = 0;
    this.screen.append(this.canvas, this.chips, this.preedit, this.textarea);
    this.element.append(this.screen);
    this.measure();
  }

  /** Input that is not known to have reached the program. */
  get unsentInput(): { typed: number; pastes: number } {
    const all = [...this.sending.values()];
    return { typed: all.reduce((sum, one) => sum + one.typed, 0), pastes: all.filter((one) => one.paste).length };
  }

  /** Resolves once everything the person sent so far, or meanwhile, is on its way to the program, or will never be; at the latest after `ms`. */
  async inputSent(ms: number): Promise<void> {
    if (this.sending.size === 0 || this.failed !== null) return;
    let done = () => {};
    const timer = await new Promise<ReturnType<typeof setTimeout>>((resolve) => {
      const timer = setTimeout(() => resolve(timer), ms);
      done = () => resolve(timer);
      this.sent.add(done);
    });
    clearTimeout(timer);
    this.sent.delete(done);
  }

  /** Whether it was ever given output. */
  get used(): boolean { return this.token > 0; }

  // ---- What a session reads -------------------------------------------------

  readonly buffer = {
    active: this.reader("active"),
    normal: this.reader("normal"),
  };

  private reader(which: "active" | "normal") {
    const term = this;
    return {
      get type(): "normal" | "alternate" { return which === "active" && term.state.alternate ? "alternate" : "normal"; },
      get viewportY() { return term.state.viewportY; },
      get baseY() { return term.state.baseY; },
      get cursorX() { return term.state.cursorX; },
      get cursorY() { return term.state.cursorY; },
      get length() { return term.state.baseY + term.state.rows; },
      /** A row `load` fetched; undefined for any other. */
      getLine(line: number) {
        const row = term.rowOf(which, line);
        return row && {
          isWrapped: row.wrapped,
          length: term.cols,
          // Cells never written to are not in `text`; printed spaces are, and xterm keeps those too.
          translateToString: (trimRight = false) => (trimRight ? row.text : row.text + " ".repeat(Math.max(0, term.cols - cellsUsed(row)))),
        };
      },
    };
  }

  get modes() {
    return {
      bracketedPasteMode: this.state.bracketedPaste,
      applicationCursorKeysMode: this.state.applicationCursor,
      mouseTrackingMode: this.state.mouse ? "any" as const : "none" as const,
    };
  }

  /** Active Kitty keyboard protocol progressive flags (bits 0..5). */
  get kittyKeyboardFlags(): number { return this.state.kittyKeyboard; }

  /** Active xterm `modifyOtherKeys` mode (0, 1, or 2). */
  get modifyOtherKeysMode(): number { return this.state.modifyOtherKeys; }

  /** True when either Kitty keyboard protocol or `modifyOtherKeys` is active. */
  get enhancedKeyboardProtocol(): boolean {
    return this.state.kittyKeyboard !== 0 || this.state.modifyOtherKeys !== 0;
  }

  get dimensions() {
    const { cellW, cellH } = this.metrics;
    const canvas = { width: this.cols * cellW, height: this.rows * cellH };
    const css = (n: number) => n / this.dpr;
    return {
      device: { cell: { width: cellW, height: cellH }, canvas },
      css: { cell: { width: css(cellW), height: css(cellH) }, canvas: { width: css(canvas.width), height: css(canvas.height) } },
    };
  }

  /** How far down the history the drawn picture starts, in CSS px, the part of a row included. */
  shownTop(): number {
    return (this.state.viewportY * this.metrics.cellH - this.state.offset) / this.dpr;
  }

  /** The options a session changes on a live terminal. */
  readonly options = ((term: RustTerminal) => ({
    get fontFamily() { return term.settings.fontFamily; },
    set fontFamily(value: string) { if (value !== term.settings.fontFamily) { term.settings.fontFamily = value; term.refont(); } },
    get fontSize() { return term.settings.fontSize; },
    set fontSize(value: number) { if (value !== term.settings.fontSize) { term.settings.fontSize = value; term.refont(); } },
    get theme() { return term.settings.theme; },
    set theme(value: ITheme) { term.settings.theme = value; term.post({ t: "theme", id: term.id, theme: themeWords(value) }); },
    get scrollback() { return term.settings.scrollback; },
    set scrollback(value: number) { term.settings.scrollback = value; term.sendOptions(); },
    get macOptionIsMeta() { return term.settings.macOptionIsMeta; },
    set macOptionIsMeta(value: boolean) { term.settings.macOptionIsMeta = value; term.sendOptions(); },
    get smooth() { return term.settings.smooth; },
    set smooth(value: boolean) { term.settings.smooth = value; term.sendOptions(); },
    get ligatures() { return Boolean(term.settings.ligatures); },
    set ligatures(value: boolean) { if (Boolean(term.settings.ligatures) !== value) { term.settings.ligatures = value; term.sendOptions(); } },
    /** Always off: a session that needs a screen reader is given xterm. */
    screenReaderMode: false,
  }))(this);

  /**
   * Rows `from..to`, with the links programs marked if `links` says so, by the numbers `buffer` uses. Resolves once `getLine`
   * answers for them. The engine says where the rows end: the length mirrored
   * here is up to a frame old, and would leave out what was just printed.
   */
  async load(from = 0, to = Number.MAX_SAFE_INTEGER, which: "active" | "normal" = "active", links = false): Promise<void> {
    for (let at = Math.max(0, from); at < to;) {
      const start = at;
      const until = Math.min(to, at + ROWS_PER_REQUEST);
      const answer = await this.ask((request) => ({ t: "rows", id: this.id, from: start, to: until, normal: which === "normal", links, request }));
      if (answer?.t !== "rows") return;
      this.freshen();
      for (const row of answer.rows) this.cache[this.shown(which)].set(row.line, row);
      at += answer.rows.length;
      if (at < until && !answer.more) return;
    }
  }

  /**
   * Loads the rows a link on `line` may span, for a question asked now, as by a right-click: new output lets go of what was
   * loaded, so nothing may be left. Resolves to the number that row has then, as history that is full drops rows meanwhile.
   * Null if it is gone or was wrapped anew, another screen is shown, or the engine did not answer in time.
   */
  async loadAround(line: number, withinMs: number): Promise<number | null> {
    const own = line + this.state.evicted, { cols } = this, screen = this.shown("active");
    let timer: ReturnType<typeof setTimeout> | undefined;
    let over = false;
    const late = new Promise<null>((resolve) => { timer = setTimeout(() => { over = true; resolve(null); }, withinMs); });
    const find = async (): Promise<number | null> => {
      // Rows dropped before the engine read the question make it answer for others: then it is asked again.
      for (let tries = 0; tries < LOAD_AROUND_TRIES && !over; tries += 1) {
        const at = own - this.state.evicted;
        if (at < 0) return null;
        await this.load(at - LINK_CONTEXT_ROWS, at + LINK_CONTEXT_ROWS + 1, "active", true);
        if (this.cols !== cols || this.shown("active") !== screen) return null;
        const now = own - this.state.evicted;
        if (now >= 0 && this.rowOf("active", now)) return now;
      }
      return null;
    };
    try { return await Promise.race([find(), late]); } finally { clearTimeout(timer); }
  }

  async serialize(): Promise<Uint8Array | null> {
    const answer = await this.ask((request) => ({ t: "serialize", id: this.id, request }));
    return answer?.t === "serialized" ? answer.bytes : null;
  }

  /** `links.ts`' view of the loaded rows. */
  linkBuffer(): LinkBuffer {
    return {
      row: (index) => {
        const row = this.rowOf("active", index - 1);
        if (!row) return null;
        const columns = row.columns ?? Array.from(row.text, (_, i) => i + 1);
        return { isWrapped: row.wrapped, text: row.text, columns, widths: row.widths ?? columns.map(() => 1) };
      },
    };
  }

  hasSelection = () => this.selected.text !== "";
  getSelection = () => this.selected.text;
  getSelectionPosition() {
    const { range } = this.selected;
    return range ? { start: { x: range[1], y: range[0] }, end: { x: range[3], y: range[2] } } : undefined;
  }

  // ---- What a session does --------------------------------------------------

  open(host: HTMLElement) {
    host.append(this.element);
    this.measure();
    const canvas = this.canvas.transferControlToOffscreen();
    this.stops.push(this.port.listen(this.id, (message) => this.receive(message)));
    this.opened = true;
    this.port.post({
      t: "open", id: this.id, canvas, cols: this.cols, rows: this.rows, history: this.settings.scrollback,
      font: this.font(), theme: themeWords(this.settings.theme), options: this.optionBits(),
    }, [canvas]);
    this.box();
    for (const { message, transfer } of this.unsent.splice(0)) this.port.post(message, transfer);
    this.listenToPointer();
    this.stops.push(attachTextInput({
      textarea: this.textarea, preedit: this.preedit, mac: this.settings.mac,
      text: (text) => this.input(text, true),
      key: (e, eventType = 1) => {
        const metaIsAlt = this.settings.macOptionIsMeta;
        this.post({
          t: "key",
          id: this.id,
          key: e.key,
          code: e.code,
          mods: modsOf(e),
          seq: this.number(1),
          eventType,
          shiftedKey: shiftedCodepoint(e.key, e.code, e.shiftKey),
          baseLayoutKey: baseLayoutCodepoint(e.code),
          text: eventType === 3 ? "" : associatedKeyText(e, metaIsAlt),
        });
      },
      allow: (event) => this.keyHandler(event),
      page: (direction) => this.scrollLines(direction * (this.rows - 1)),
      selectAll: () => this.selectAll(),
      metaIsAlt: () => this.settings.macOptionIsMeta,
      kittyFlags: () => this.state.kittyKeyboard,
      modifyOtherKeys: () => this.state.modifyOtherKeys,
    }));
    this.on(this.textarea, "focus", () => { this.element.classList.add("focus"); this.post({ t: "focus", id: this.id, focused: true }); });
    this.on(this.textarea, "blur", () => { this.textarea.value = ""; this.element.classList.remove("focus"); this.post({ t: "focus", id: this.id, focused: false }); });
  }

  /** `parsed` runs once Rust holds the bytes, which is when their credit is owed back. */
  write(data: string | Uint8Array, parsed?: () => void) {
    const token = ++this.token;
    if (parsed) this.writes.set(token, parsed);
    // Handed over, not copied, when this view owns its whole buffer.
    const bytes = typeof data === "string" ? new TextEncoder().encode(data)
      : data.byteLength === data.buffer.byteLength && data.buffer instanceof ArrayBuffer ? data : data.slice();
    this.post({ t: "write", id: this.id, bytes, token }, [bytes.buffer as ArrayBuffer]);
  }

  writeln(text: string) { this.write(`${text}\r\n`); }
  input(text: string, typed = true) { if (text) this.post({ t: "input", id: this.id, text, typed, seq: typed ? this.number([...text].length) : 0 }); }
  /**
   * Pastes for a program that takes pastes in brackets, or not, as `bracketed` says. By the time
   * it is this paste's turn the program may have changed that. Then nothing is sent and the end is
   * `refused`: what the person was asked, or not asked, was about the other way.
   */
  paste(text: string, bracketed = this.state.bracketedPaste): Promise<PasteEnd> {
    if (this.failed) return Promise.resolve("lost");
    return new Promise((resolve) => this.post({ t: "paste", id: this.id, text, bracketed, seq: this.number(0, resolve) }));
  }
  focus() { this.textarea.focus({ preventScroll: true }); }
  clear() { this.post({ t: "clear", id: this.id }); }
  reset() { this.post({ t: "reset", id: this.id }); }
  selectAll() { this.post({ t: "select", id: this.id, what: "all", from: 0, to: 0 }); }
  selectLines(from: number, to: number) { this.post({ t: "select", id: this.id, what: "lines", from, to }); }
  scrollLines(by: number) { this.post({ t: "scroll", id: this.id, to: "by", value: by }); }
  scrollToLine(line: number) { this.post({ t: "scroll", id: this.id, to: "line", value: line }); }
  scrollToBottom() { this.post({ t: "scroll", id: this.id, to: "bottom", value: 0 }); }
  setShown(shown: boolean) { this.post({ t: "shown", id: this.id, shown }); }
  attachCustomKeyEventHandler(run: (event: KeyboardEvent) => boolean) { this.keyHandler = run; }

  resize(cols: number, rows: number) {
    if (cols === this.cols && rows === this.rows) return;
    this.cols = cols;
    this.rows = rows;
    this.post({ t: "resize", id: this.id, cols, rows });
    this.box();
    this.events.resize.emit({ cols, rows });
  }

  /** The pixel ratio may have changed: cells are cut again, and glyphs drawn again. */
  clearTextureAtlas() { this.refont(); }

  async find(query: string, options: { caseSensitive: boolean; backwards: boolean; incremental: boolean; regex?: boolean; wholeWord?: boolean }) {
    const answer = await this.ask((request) => ({
      t: "find",
      id: this.id,
      query,
      caseSensitive: options.caseSensitive,
      backwards: options.backwards,
      incremental: options.incremental,
      regex: options.regex ?? false,
      wholeWord: options.wholeWord ?? false,
      request,
    }));
    return answer?.t === "found" ? answer : null;
  }

  registerLinkProvider(provider: ILinkProvider) {
    this.links = provider;
    return { dispose: () => { this.links = null; this.unhover(); } };
  }

  /** Inside an OSC 133 handler: the row the mark was printed on. Elsewhere: the anchor already on that row, if there is one. */
  registerMarker(offset: number): (BufferMarker & { readonly isDisposed: boolean }) | undefined {
    const line = this.state.baseY + this.state.cursorY + offset;
    const id = offset === 0 && this.markAnchor ? this.markAnchor : [...this.anchors].find(([, a]) => !a.dead && a.row - this.state.evicted === line)?.[0];
    const anchor = id === undefined ? undefined : this.anchors.get(id);
    if (!anchor) return undefined;
    let disposed = false;
    const lineNow = () => (disposed || anchor.dead ? -1 : anchor.row - this.state.evicted);
    return {
      get isDisposed() { return lineNow() < 0; },
      get line() { return Math.max(-1, lineNow()); },
      dispose() { disposed = true; },
    };
  }

  /** A chip at the right edge of `marker`'s row, that follows it. */
  registerDecoration({ marker }: { marker: BufferMarker & { readonly isDisposed: boolean } }) {
    const element = Object.assign(document.createElement("div"), { className: "xterm-decoration" });
    let draw: ((element: HTMLElement) => void) | null = null;
    let drawn = false;
    let gone = false;
    const dispose = () => { gone = true; element.remove(); stop.dispose(); };
    const place = () => {
      if (marker.isDisposed) { dispose(); return; }
      const { cell } = this.dimensions.css;
      const top = marker.line - this.state.viewportY;
      const visible = !this.state.alternate && top >= 0 && top < this.rows;
      element.style.display = visible ? "flex" : "none";
      if (!visible) return;
      element.style.height = `${cell.height}px`;
      element.style.transform = `translateY(${top * cell.height + this.state.offset / this.dpr}px)`;
      if (!drawn && draw) { drawn = true; draw(element); }
    };
    const stop = this.events.render.on(place);
    this.chips.append(element);
    return { get isDisposed() { return gone; }, dispose, onRender: (run: (element: HTMLElement) => void) => { draw = run; place(); } };
  }

  dispose() {
    for (const stop of this.stops.splice(0)) stop();
    if (this.opened) this.port.post({ t: "close", id: this.id });
    for (const emitter of Object.values(this.events)) emitter.clear();
    // A look at the link under the pointer that is still under way finds nothing.
    this.links = null;
    this.hoverSeq += 1;
    this.settleAll();
    this.element.remove();
  }

  // ---- Messages -------------------------------------------------------------

  private post(message: ToWorker, transfer?: Transferable[]) {
    if (this.opened) this.port.post(message, transfer);
    else this.unsent.push({ message, transfer });
  }

  private ask(message: (request: number) => ToWorker): Promise<FromWorker | null> {
    if (this.failed) return Promise.resolve(null);
    const request = ++this.request;
    return new Promise((resolve) => {
      this.answers.set(request, resolve);
      this.post(message(request));
    });
  }

  private number(typed: number, paste: ((end: PasteEnd) => void) | null = null): number {
    this.sending.set(++this.seq, { typed, paste });
    return this.seq;
  }

  /** Nothing more is coming: every write's credit is released and every question answered with nothing. */
  private settleAll() {
    for (const parsed of this.writes.values()) parsed();
    this.writes.clear();
    for (const answer of this.answers.values()) answer(null);
    this.answers.clear();
    // What is in `sending` stays there: it is what was lost.
    for (const { paste } of this.sending.values()) paste?.("lost");
    for (const done of this.sent) done();
  }

  private receive(message: FromWorker) {
    this.ran ||= message.t !== "failed" && message.t !== "slow";
    switch (message.t) {
      case "ack":
        for (const token of message.tokens) { const parsed = this.writes.get(token); this.writes.delete(token); parsed?.(); }
        break;
      case "state": this.mirror(message.state); break;
      case "took": {
        const done = this.sending.get(message.seq);
        this.sending.delete(message.seq);
        // The answer to a refused paste depends on it, and the next picture may be a while.
        this.state = { ...this.state, bracketedPaste: message.bracketed };
        done?.paste?.(message.refused ? "refused" : "taken");
        if (this.sending.size === 0) for (const settle of this.sent) settle();
        break;
      }
      case "data": (message.binary ? this.events.binary : this.events.data).emit(message.text); break;
      case "title": this.events.title.emit(message.title); break;
      case "osc":
        this.markAnchor = message.anchor;
        if (message.anchor) this.anchors.set(message.anchor, { row: message.row, dead: false });
        try { this.osc.get(message.code)?.(message.payload); } finally { this.markAnchor = 0; }
        break;
      case "anchors":
        for (let i = 0; i < message.moved.length; i += 2) {
          const row = message.moved[i + 1];
          const known = this.anchors.get(message.moved[i]);
          if (row < 0) { if (known) known.dead = true; this.anchors.delete(message.moved[i]); } else if (known) known.row = row;
        }
        break;
      case "selection": this.selected = { text: message.text, range: message.range }; this.events.selection.emit(); break;
      case "found":
        if (message.range) this.selected.range = message.range;
        this.answer(message.request, message);
        break;
      case "rows": case "serialized": this.answer(message.request, message); break;
      case "slow": this.events.slow.emit(message.slow); break;
      case "failed":
        if (!message.alive) { this.failed = message.reason; this.settleAll(); }
        this.events.failure.emit(message.reason);
        break;
    }
  }

  private answer(request: number, message: FromWorker) {
    const answer = this.answers.get(request);
    this.answers.delete(request);
    answer?.(message);
  }

  private mirror(state: PaneState) {
    const before = this.state;
    this.state = state;
    if (state.viewportY !== before.viewportY || state.baseY !== before.baseY) this.events.scroll.emit();
    const { cell } = this.dimensions.css;
    // The IME opens at the textarea, so it follows the cursor.
    for (const at of [this.textarea, this.preedit]) {
      at.style.left = `${Math.min(state.cursorX, this.cols - 1) * cell.width}px`;
      at.style.top = `${(state.baseY - state.viewportY + state.cursorY) * cell.height}px`;
      at.style.height = at.style.lineHeight = `${cell.height}px`;
    }
    if (this.hover && (state.lines !== before.lines || state.viewportY !== before.viewportY)) this.relook();
    this.events.render.emit();
  }

  private freshen() {
    if (this.cachedLines === this.state.lines) return;
    this.cachedLines = this.state.lines;
    this.cache.alternate.clear();
    this.cache.normal.clear();
  }

  private rowOf(which: "active" | "normal", line: number): RowText | undefined {
    this.freshen();
    return this.cache[this.shown(which)].get(line);
  }

  /** The screen `which` names now: the active one is the main one unless a program switched. */
  private shown(which: "active" | "normal"): "alternate" | "normal" {
    return which === "active" && this.state.alternate ? "alternate" : "normal";
  }

  // ---- Size, font -----------------------------------------------------------

  private font(): FontSpec {
    const { fontFamily, fontSize, lineHeight } = this.settings;
    return { family: fontFamily, size: fontSize, lineHeight, weight: "normal", boldWeight: "bold", dpr: this.dpr };
  }

  private measure() {
    this.dpr = globalThis.devicePixelRatio || 1;
    this.metrics = measureCell(this.font(), ATLAS_PX).metrics;
  }

  private refont() {
    this.measure();
    this.post({ t: "font", id: this.id, font: this.font() });
    this.box();
  }

  private box() {
    const { device, css } = this.dimensions;
    this.canvas.style.width = this.screen.style.width = `${css.canvas.width}px`;
    this.canvas.style.height = this.screen.style.height = `${css.canvas.height}px`;
    this.post({ t: "box", id: this.id, width: device.canvas.width, height: device.canvas.height });
  }

  private sendOptions() {
    this.post({ t: "options", id: this.id, options: this.optionBits(), history: this.settings.scrollback });
  }

  private optionBits() {
    const { macOptionIsMeta, smooth, mac, ligatures } = this.settings;
    // Alt is always Meta off the Mac, as xterm has it.
    return (macOptionIsMeta || !mac ? OPTION_META_IS_ALT : 0) | (smooth ? OPTION_SMOOTH : 0) | (mac ? OPTION_MAC : 0) | (ligatures ? OPTION_LIGATURES : 0);
  }

  // ---- Pointer --------------------------------------------------------------

  private on<K extends keyof HTMLElementEventMap>(target: HTMLElement | Window, type: K, run: (event: HTMLElementEventMap[K]) => void, options?: AddEventListenerOptions) {
    target.addEventListener(type, run as EventListener, options);
    this.stops.push(() => target.removeEventListener(type, run as EventListener, options));
  }

  /** Device pixels from the grid's corner. */
  private point(event: MouseEvent) {
    const box = this.screen.getBoundingClientRect();
    return { x: (event.clientX - box.left) * this.dpr, y: (event.clientY - box.top) * this.dpr };
  }

  private listenToPointer() {
    let held = false;
    let pressedOn: ILink | null = null;
    let moved = false;
    const send = (kind: "down" | "move" | "up", event: MouseEvent) =>
      this.post({ t: "pointer", id: this.id, kind, button: event.button, ...this.point(event), mods: modsOf(event), clicks: event.detail });
    this.on(this.screen, "mousedown", (event) => {
      if (event.target instanceof Element && event.target.closest(".gp-block-chip")) return;
      // The browser would move focus off the textarea.
      event.preventDefault();
      this.focus();
      held = true;
      moved = false;
      pressedOn = event.button === 0 ? this.hover : null;
      send("down", event);
    });
    this.on(window, "mousemove", (event) => {
      if (held) { moved ||= event.movementX !== 0 || event.movementY !== 0; send("move", event); return; }
      if (!(event.target instanceof Node) || !this.screen.contains(event.target)) return;
      if (this.state.mouse) send("move", event);
      this.hoverAt(event);
    });
    this.on(window, "mouseup", (event) => {
      if (!held) return;
      held = false;
      send("up", event);
      // The link that was pressed, whatever has been printed since: pressing alone redraws the terminal.
      if (pressedOn && !moved) pressedOn.activate(event, pressedOn.text);
    });
    this.on(this.screen, "mouseleave", () => this.unhover());
    this.on(this.element, "wheel", (event) => {
      if (event.ctrlKey || event.deltaY === 0) return;
      event.preventDefault();
      const unit = event.deltaMode === 1 ? this.metrics.cellH : event.deltaMode === 2 ? this.metrics.cellH * this.rows : this.dpr;
      this.post({ t: "wheel", id: this.id, dy: event.deltaY * unit, by: historyDistance(event) * this.dpr, notched: isWheelNotch(event), ...this.point(event), mods: modsOf(event) });
    }, { passive: false });
  }

  private cellAt(event: MouseEvent) {
    const { x, y } = this.point(event);
    return {
      line: this.state.viewportY + Math.floor((y - this.state.offset) / this.metrics.cellH),
      col: Math.floor(x / this.metrics.cellW) + 1,
    };
  }

  private hoverAt(event: MouseEvent) {
    this.hoverEvent = event;
    const { line, col } = this.cellAt(event);
    if (this.hover && inRange(this.hover.range, line + 1, col)) return;
    this.unhover();
    this.hoverNext = { line, col, event };
    if (!this.hoverBusy) void this.lookForLink();
  }

  /** The terminal changed under a hovered link: it stays until the rows say what is there now. */
  private relook() {
    if (!this.hoverEvent) return;
    this.hoverNext = { ...this.cellAt(this.hoverEvent), event: this.hoverEvent };
    if (!this.hoverBusy) void this.lookForLink();
  }

  /** One lookup at a time, always for the pointer's latest place. */
  private async lookForLink() {
    this.hoverBusy = true;
    try {
      while (this.hoverNext && this.links) {
        const { line, col, event } = this.hoverNext;
        this.hoverNext = null;
        const seq = this.hoverSeq;
        // A wrapped line's neighbours decide where a link starts and ends.
        await this.load(line - LINK_CONTEXT_ROWS, line + LINK_CONTEXT_ROWS + 1, "active", true);
        if (seq !== this.hoverSeq || this.hoverNext) continue;
        const take = (link: ILink | undefined) => {
          if (link && this.hover && sameLink(link, this.hover)) return;
          this.unhover();
          if (!link) return;
          this.hover = link;
          this.screen.classList.add("xterm-cursor-pointer");
          this.underline(link.range);
          link.hover?.(event, link.text);
        };
        const marked = this.rowOf("active", line)?.links.find((one) => col > one.from && col <= one.to && /^https?:/i.test(one.uri));
        if (marked) {
          const { uri } = marked;
          const place = { start: { x: marked.from + 1, y: line + 1 }, end: { x: marked.to, y: line + 1 } };
          const { openLink, hoverLink } = this.settings;
          take({ range: place, text: uri, activate: (clicked) => openLink(clicked, uri), hover: () => hoverLink({ uri, range: place }), leave: () => hoverLink(null) });
          continue;
        }
        this.links?.provideLinks(line + 1, (links) => take(links?.find((one) => inRange(one.range, line + 1, col))));
      }
    } finally { this.hoverBusy = false; }
  }

  private unhover() {
    this.hoverSeq += 1;
    this.hoverNext = null;
    if (!this.hover) return;
    const link = this.hover;
    this.hover = null;
    this.screen.classList.remove("xterm-cursor-pointer");
    this.post({ t: "underline", id: this.id, line: -1, from: 0, to: 0, endLine: -1 });
    link.leave?.(new MouseEvent("mouseleave"), link.text);
  }

  private underline({ start, end }: LinkRange) {
    this.post({ t: "underline", id: this.id, line: start.y - 1, from: start.x - 1, endLine: end.y - 1, to: end.x });
  }
}

const LINK_CONTEXT_ROWS = 8;
const LOAD_AROUND_TRIES = 3;

function sameLink(a: ILink, b: ILink): boolean {
  return a.text === b.text && a.range.start.x === b.range.start.x && a.range.start.y === b.range.start.y
    && a.range.end.x === b.range.end.x && a.range.end.y === b.range.end.y;
}

/**
 * CSS px of history a wheel event scrolls, as xterm has it (`mouseEvent.ts`,
 * `scrollableElement.ts`): 50 px a notch, five times that with Alt. A session
 * must not scroll differently because of the engine it runs on.
 */
function historyDistance(event: WheelEvent): number {
  const legacy: unknown = Reflect.get(event, "wheelDeltaY");
  const notches = typeof legacy === "number" ? -legacy / 120 : event.deltaMode === WheelEvent.DOM_DELTA_LINE ? event.deltaY : event.deltaY / 40;
  return notches * 50 * (event.altKey ? 5 : 1);
}

/** Cells a row's text covers. */
function cellsUsed({ text, columns, widths }: RowText): number {
  const last = text.length - 1;
  return columns && widths && last >= 0 ? columns[last] + widths[last] - 1 : text.length;
}

/** `row` and `col` from 1, the ends included, as xterm's link ranges are. */
function inRange({ start, end }: LinkRange, row: number, col: number): boolean {
  return (row > start.y || (row === start.y && col >= start.x)) && (row < end.y || (row === end.y && col <= end.x));
}
