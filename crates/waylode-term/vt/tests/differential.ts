// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Compares the engine with the xterm.js this app ships, on random output, resizes and clears.
 *
 *   cargo build --release --example replay --manifest-path crates/waylode-term/vt/Cargo.toml
 *   bun crates/waylode-term/vt/tests/differential.ts <replay binary> [cases] [seed]
 *
 * xterm takes the bytes one at a time, so that shortcuts it takes for text in one piece do not
 * matter; the engine takes them whole, one at a time or in small pieces. A mismatch is reduced to a
 * short case and printed. Exit 0 means every case agreed, 1 that one did not, 2 that they did not run.
 */
import { spawnSync } from "node:child_process";
import { SearchAddon } from "../../../../node_modules/@xterm/addon-search/lib/addon-search.mjs";
import { Unicode11Addon } from "../../../../node_modules/@xterm/addon-unicode11/lib/addon-unicode11.mjs";
import { Terminal } from "../../../../node_modules/@xterm/xterm/lib/xterm.mjs";
import { followPromptRepaints } from "../../../../src/lib/terminal/promptRepaint.ts";

type Op =
  | { kind: "feed"; bytes: Uint8Array; piece: number }
  | { kind: "resize"; cols: number; rows: number }
  | { kind: "clear" }
  | { kind: "find"; query: string; exact: boolean; back: boolean }
  | { kind: "key"; key: string; code: string; keyCode: number; mods: number; optionIsMeta: boolean }
  | { kind: "mouse"; event: number; button: number; col: number; row: number; x: number; y: number; mods: number }
  | { kind: "paste"; text: string }
  /** The engine goes on as what its own `serialize` restores. */
  | { kind: "restore" };
interface Case { cols: number; rows: number; history: number; ops: Op[]; numbered?: boolean; anchored?: boolean }

const encoder = new TextEncoder();

/* ---------------------------------------------------------------- xterm.js */

const color = (word: number) => {
  switch (word >>> 24 & 3) {
    case 0: return "-";
    case 3: return `#${(word & 0xffffff).toString(16).padStart(6, "0")}`;
    default: return String(word & 0xff);
  }
};

const escapedBytes = (bytes: ArrayLike<number>) => Array.from(bytes, (byte) =>
  byte >= 0x20 && byte < 0x7f ? String.fromCharCode(byte) : `<${byte.toString(16).padStart(2, "0")}>`).join("");
const escaped = (text: string) => escapedBytes(encoder.encode(text));
const latin1 = (text: string) => escapedBytes(Array.from(text, (ch) => ch.charCodeAt(0)));

const UNDERLINES = [0, 1 << 6, 1 << 7, 1 << 8, 1 << 9, 1 << 10];

function rowOf(core: any, line: any, cols: number): string {
  let out = line.isWrapped ? "+" : " ";
  let last = "";
  let wide = false;
  for (let col = 0; col < cols; col++) {
    const fg = line.getFg(col);
    const bg = line.getBg(col);
    const extended = bg & 0x10000000 ? line._extendedAttrs[col] : undefined;
    let underline = fg & 0x10000000 ? 1 : 0;
    if (extended && extended.underlineStyle) underline = extended.underlineStyle;
    const attrs = (fg & 0x8000000 ? 1 : 0) | (bg & 0x4000000 ? 2 : 0) | (bg & 0x8000000 ? 4 : 0)
      | (fg & 0x4000000 ? 8 : 0) | (fg & 0x40000000 ? 16 : 0) | (fg & 0x80000000 ? 32 : 0)
      | UNDERLINES[underline]! | (bg & 0x40000000 ? 1 << 11 : 0);
    let look = `${color(fg)}/${color(bg)}/${attrs.toString(16)}`;
    if (underline) look += `/${extended ? color(extended.underlineColor) : "-"}`;
    if (extended?.urlId) look += core._oscLinkService.getLinkData(extended.urlId)?.uri ?? "";
    if (look !== last) out += `{${look}}`;
    last = look;
    const width = line.getWidth(col);
    const text = line.getString(col);
    if (width === 0 && !text && wide) {
      wide = false;
      out += "<";
      continue;
    }
    wide = width === 2;
    if (wide) out += ">";
    out += text || " ";
  }
  // The text without its end shows which blanks were printed.
  return `${out}|${line.translateToString(true)}|\n`;
}

/** The same for the rows of the normal buffer, of which a reset makes a new one. */
function correctRows(core: any) {
  const buffer = core.buffers.normal;
  const { lines } = buffer;
  if (Object.hasOwn(lines, "set")) return;
  const { set, shiftElements } = lines;
  // Rows a reflow has no room for are written to negative places, which in a ring are the newest rows.
  lines.set = (at: number, line: unknown) => { if (at >= 0) set.call(lines, at, line); };
  // Markers stay behind when a region below the first row scrolls.
  lines.shiftElements = (start: number, count: number, offset: number) => {
    shiftElements.call(lines, start, count, offset);
    for (const marker of [...buffer.markers]) {
      if (marker.line === (offset < 0 ? start - 1 : start + count)) marker.dispose();
      else if (marker.line >= start && marker.line < start + count) marker.line += offset;
    }
  };
}

/** Resizes; false if markers were moved wrongly. */
function resize(core: any, cols: number, rows: number): boolean {
  const { normal } = core.buffers;
  const { lines: kept } = normal;
  // A reflow that drops rows tells markers of all of those and only of some it added.
  let inserted = false;
  let placed = true;
  let cut = false;
  const listeners = [
    kept.onInsert(() => { inserted = true; }),
    kept.onTrim(() => {
      if (inserted) placed = false;
      else cut = true;
    }),
  ];
  // An empty first row that lost its beginning counts for one row less than none.
  const top = kept.get(0);
  const miscounted = cols < core.cols && top.isWrapped && !kept.get(1)?.isWrapped && top.getTrimmedLength() === 0;
  // Markers on rows cut off the bottom stay, on whatever comes there next.
  let left = kept.length;
  let above = normal.ybase;
  for (let extra = core.rows - rows; extra > 0; extra--) {
    if (left > above + normal.y + 1) left--;
    else above++;
  }
  const dropMarkers = (from: number) => {
    for (const marker of [...normal.markers]) if (marker.line >= from) marker.dispose();
  };
  dropMarkers(left);
  core.resize(cols, rows);
  dropMarkers(kept.length);
  for (const listener of listeners) listener.dispose();
  // The line with the cursor is not counted, which by then may be further down.
  if (miscounted && !cut && normal.ybase + normal.y > 0) normal.savedY = Math.min(normal.savedY + 1, normal.ybase + rows - 1);
  // An alternate screen that was not used yet keeps its old limit and so grows a history.
  const { lines } = core.buffers.alt;
  lines.maxLength = rows;
  // xterm keeps the cells a narrower alternate screen hides; the engine, like Tern, drops them.
  const blank = core.buffers.alt.getNullCell();
  for (let y = 0; y < lines.length; y++) {
    const line = lines.get(y);
    if (line.length <= core.cols) continue;
    line.resize(core.cols, blank);
    if (line.getWidth(core.cols - 1) === 2) line.setCell(core.cols - 1, blank);
  }
  return placed;
}

const none = { dispose() {} };

/** The search addon on what it needs of a terminal; the real one selects only when it is on a page. */
function searcher(term: any, answer: (text: string) => void) {
  let selected: { start: { x: number; y: number }; end: { x: number; y: number } } | undefined;
  const nothing = () => none;
  const addon = new SearchAddon({ highlightLimit: 100_000 });
  addon.activate({
    get cols() { return term.cols; },
    get rows() { return term.rows; },
    get buffer() { return term.buffer; },
    clearSelection() { selected = undefined; },
    getSelectionPosition: () => selected,
    select(x: number, y: number, size: number) {
      const last = x + size - 1;
      selected = { start: { x, y }, end: { x: last % term.cols + 1, y: y + Math.floor(last / term.cols) } };
    },
    registerMarker: () => ({ line: 0, ...none }),
    registerDecoration: () => ({ marker: { line: 0 }, onRender: nothing, onDispose: nothing, ...none }),
    onWriteParsed: nothing, onResize: nothing, onLineFeed: nothing, onCursorMove: nothing, scrollLines() {},
  } as never);
  addon.onDidChangeResults(({ resultIndex, resultCount }) => {
    const at = selected ? ` at ${selected.start.y} ${selected.start.x} to ${selected.end.y} ${selected.end.x}` : "";
    answer(`found ${resultIndex} of ${resultCount}${at}|`);
  });
  const decorations = { matchOverviewRuler: "#000000", activeMatchColorOverviewRuler: "#000000" };
  return (op: Extract<Op, { kind: "find" }>) => {
    const options = { caseSensitive: op.exact, decorations };
    if (op.back) addon.findPrevious(op.query, options);
    else addon.findNext(op.query, options);
  };
}

const IS_MAC = /Mac|iP/.test(navigator.platform);
const MOUSE_ACTIONS = [1, 0, 32, 0, 1];

/** The last event each terminal reported: a move that says the same is not reported again. */
const lastMouse = new WeakMap<object, object>();
/** `MouseService._triggerMouseEvent` without the page around it. */
function mouseReport(core: any, op: Extract<Op, { kind: "mouse" }>): string {
  const event = {
    button: op.event >= 3 ? 4 : op.button, action: MOUSE_ACTIONS[op.event]!,
    col: op.col + 1, row: op.row + 1, x: op.x, y: op.y,
    shift: !!(op.mods & 1), alt: !!(op.mods & 2), ctrl: !!(op.mods & 4),
  };
  if (op.col >= core.cols || op.row >= core.rows || event.button === 3 && event.action !== 32) return "";
  const last = lastMouse.get(core);
  const place = core.mouseStateService.isPixelEncoding ? ["x", "y"] : ["col", "row"];
  if (event.action === 32 && last && [...place, "button", "action", "ctrl", "alt", "shift"].every((field) => (last as any)[field] === (event as any)[field])) return "";
  if (!core.mouseStateService.restrictMouseEvent(event)) return "";
  lastMouse.set(core, event);
  return core.mouseStateService.encodeMouseEvent(event);
}

const MOUSE: Record<string, string> = { NONE: "Off", X10: "Press", VT200: "Click", DRAG: "Drag", ANY: "Motion" };
const CURSOR: Record<string, string> = { block: "Block", underline: "Underline", bar: "Beam" };

/** Puts right what xterm gets wrong and the engine does not copy. */
function correct(core: any) {
  const handler = core._inputHandler;
  const { saveCursor, restoreCursor, softReset, eraseInDisplay, screenAlignmentPattern } = handler;
  // RIS leaves a hidden cursor hidden, and a line feed returning the carriage.
  handler.onRequestReset(() => {
    lastMouse.delete(core);
    core.coreService.isCursorHidden = false;
    core.optionsService.options.convertEol = false;
  });
  // A mark after a wide character that found no room widens the narrow one it joins.
  const row = Object.getPrototypeOf(core.buffers.normal.lines.get(0));
  if (!row.joinsAsIs) {
    const { addCodepointToCell } = row;
    row.addCodepointToCell = function (at: number, code: number) { addCodepointToCell.call(this, at, code, 0); };
    row.joinsAsIs = true;
  }
  // A link whose first row is gone loses its address.
  const links = core._oscLinkService;
  const { registerLink } = links;
  const known = new Map<number, unknown>();
  links.registerLink = (data: unknown) => {
    const id = registerLink.call(links, data);
    known.set(id, { ...data as object });
    return id;
  };
  links.getLinkData = (id: number) => known.get(id);
  // DECRC forgets the underline's kind and colour.
  handler.saveCursor = function (params: any) {
    this._activeBuffer.savedUnderline = this._curAttrData.extended.clone();
    return saveCursor.call(this, params);
  };
  handler.restoreCursor = function (params: any) {
    const { urlId } = this._curAttrData.extended;
    const saved = this._activeBuffer.savedUnderline;
    this._curAttrData.extended = saved ? saved.clone() : new this._curAttrData.extended.constructor();
    this._curAttrData.extended.urlId = urlId;
    const done = restoreCursor.call(this, params);
    this._curAttrData.updateExtended();
    return done;
  };
  handler.softReset = function (params: any) {
    this._activeBuffer.savedUnderline = undefined;
    return softReset.call(this, params);
  };
  // DECALN in a region goes on past the last row, which in a ring is the first.
  handler.screenAlignmentPattern = function () {
    const { lines } = this._activeBuffer;
    const { get } = lines;
    lines.get = (at: number) => at < lines.length ? get.call(lines, at) : undefined;
    const done = screenAlignmentPattern.call(this);
    delete lines.get;
    return done;
  };
  // ED 1 ends the wrapping of a row counted from the top of history instead of the screen.
  handler.eraseInDisplay = function (params: any, protect: boolean) {
    const buffer = this._activeBuffer;
    if (params.params[0] !== 1) return eraseInDisplay.call(this, params, protect);
    const wrong = buffer.lines.get(buffer.y + 1);
    const right = buffer.lines.get(buffer.ybase + buffer.y + 1);
    const flags = [wrong?.isWrapped, right?.isWrapped];
    const whole = buffer.x + 1 >= core.cols;
    const done = eraseInDisplay.call(this, params, protect);
    if (buffer.y + 1 < buffer.ybase) wrong._isWrapped = flags[0];
    if (buffer.y + 1 < core.rows) right._isWrapped = whole ? false : flags[1];
    return done;
  };
}

function runXterm(test: Case): { text: string; numbered: boolean; anchored: boolean } {
  const term: any = new Terminal({ cols: test.cols, rows: test.rows, scrollback: test.history, cursorBlink: true, logLevel: "off", allowProposedApi: true });
  term.loadAddon(new Unicode11Addon());
  term.unicode.activeVersion = "11";
  const core = term._core;
  correct(core);
  correctRows(core);
  core.buffers.onBufferActivate(() => correctRows(core));
  const first = core.buffers.normal;
  let log = "";
  let evicted = 0;
  let numbered = true;
  let anchored = true;
  const markers: any[] = [];
  first.lines.onTrim((count: number) => { evicted += count; });
  let source = "reply";
  core.coreService.onData((text: string) => { log += `${source} ${escaped(text)}|`; });
  let find: ReturnType<typeof searcher> | undefined;
  core._inputHandler.onTitleChange((title: string) => { log += `title ${escaped(title)}|`; });
  for (const code of [7, 52, 133, 7501, 7700]) {
    core._inputHandler.registerOscHandler(code, (data: string) => {
      const buffer = core.buffers.active;
      const normal = core.buffers.normal;
      const row = `@${evicted + (buffer === normal ? buffer.ybase : 0) + buffer.y}@`;
      if (code === 133 && buffer === normal) markers.push(buffer.addMarker(buffer.ybase + buffer.y));
      log += `osc ${code} ${escaped(data)} ${row}|`;
      return true;
    });
  }
  // After the handler above, which takes the marks.
  let follower = followPromptRepaints(term);
  if (!follower) throw new Error("xterm lacks a part promptRepaint.ts needs");
  const one = new Uint8Array(1);
  for (const op of test.ops) {
    if (op.kind === "feed") {
      for (const byte of op.bytes) {
        one[0] = byte;
        core._inputHandler.parse(one);
      }
    } else if (op.kind === "resize") {
      anchored = resize(core, op.cols, op.rows) && anchored;
    } else if (op.kind === "clear") {
      numbered = false;
      term.clear();
    } else if (op.kind === "find") {
      find ??= searcher(term, (text) => { log += text; });
      find(op);
    } else if (op.kind === "key") {
      term.options.macOptionIsMeta = op.optionIsMeta;
      const { key } = core._keyboardService.evaluateKeyDown({
        key: op.key, code: op.code, keyCode: op.keyCode,
        shiftKey: !!(op.mods & 1), altKey: !!(op.mods & 2), ctrlKey: !!(op.mods & 4), metaKey: !!(op.mods & 8),
      });
      log += `sent ${escaped(key ?? "")}|`;
    } else if (op.kind === "mouse") {
      const report = mouseReport(core, op);
      log += `sent ${core.mouseStateService.isDefaultEncoding ? latin1(report) : escaped(report)}|`;
    } else if (op.kind === "paste") {
      core.textarea = { value: "" };
      source = "sent";
      term.paste(op.text);
      source = "reply";
    } else {
      numbered = false;
      anchored = false;
      // What output cannot say: that a shell has yet to answer a new width.
      follower.dispose();
      follower = followPromptRepaints(term)!;
      // Or half a sequence, and that the first row goes on from one that is gone.
      core._inputHandler.parse(Uint8Array.of(0x18));
      core.buffers.normal.lines.get(0)._isWrapped = false;
      const top = core.buffers.alt.lines.get(0);
      if (top) top._isWrapped = false;
      // Or the second half of a wide character without the first: it comes back as a blank.
      for (const { lines } of [core.buffers.normal, core.buffers.alt]) {
        for (let y = 0; y < lines.length; y++) {
          const line = lines.get(y);
          for (let x = 0; x < line.length; x++) {
            if (line.getWidth(x) !== 0 || line.hasContent(x) || x > 0 && line.getWidth(x - 1) === 2) continue;
            const cell = line.loadCell(x, new (core.buffers.active.getNullCell().constructor)());
            cell.content = cell.content & ~(3 << 22) | 1 << 22;
            line.setCell(x, cell);
          }
        }
      }
      // Or that a row is full whose last cell was erased.
      const { active } = core.buffers;
      const last = active.lines.get(active.ybase + active.y);
      if (active.x >= core.cols && !last.hasContent(core.cols - 1) && last.getWidth(core.cols - 1)) active.x = core.cols - 1;
      // Or, in origin mode, that the cursor is above the region.
      if (core.coreService.decPrivateModes.origin) active.y = Math.min(active.scrollBottom, Math.max(active.scrollTop, active.y));
    }
  }
  const buffer = core.buffers.active;
  const modes = core.coreService.decPrivateModes;
  const normal = core.buffers.normal;
  const alt = buffer !== normal;
  numbered &&= normal === first;
  log = log.replace(/@(\d+)@/g, numbered ? "$1" : "-1");
  let out = `${log.replaceAll("|reply ", "")}\ncursor ${Math.min(buffer.x, core.cols - 1)} ${buffer.y} `
    + `${CURSOR[modes.cursorStyle ?? "block"]} ${modes.cursorBlink ?? true} ${!core.coreService.isCursorHidden} `
    + `history ${buffer.ybase} evicted ${numbered ? evicted : -1} alt ${alt} `
    + `Modes { bracketed_paste: ${modes.bracketedPasteMode}, app_cursor: ${modes.applicationCursorKeys}, `
    + `app_keypad: ${modes.applicationKeypad}, focus_reports: ${modes.sendFocus}, alternate_scroll: ${alt}, `
    + `mouse: ${MOUSE[core.mouseStateService.activeProtocol]}, kitty_keyboard: 0, modify_other_keys: 0 }\n`;
  if (anchored) for (const marker of markers) out += `${marker.isDisposed || !normal.markers.includes(marker) ? -1 : marker.line} `;
  out += "\n";
  for (let y = 0; y < buffer.ybase + core.rows; y++) out += rowOf(core, buffer.lines.get(y), core.cols);
  if (alt) {
    for (let y = 0; y < normal.ybase + core.rows; y++) {
      const line = normal.lines.get(y);
      out += `${line.isWrapped ? "+" : " "}${line.translateToString(true)}\n`;
    }
  }
  term.dispose();
  return { text: out, numbered, anchored };
}

/* ------------------------------------------------------------------ engine */

function encode(tests: Case[]): Uint8Array {
  const parts: number[] = [];
  const u16 = (value: number) => parts.push(value & 0xff, value >> 8);
  const text = (value: string) => {
    const bytes = encoder.encode(value);
    u16(bytes.length);
    parts.push(...bytes);
  };
  for (const test of tests) {
    [test.cols, test.rows, test.history].forEach(u16);
    parts.push((test.numbered ? 1 : 0) | (test.anchored ? 2 : 0));
    u16(test.ops.length);
    for (const op of test.ops) {
      if (op.kind === "feed") {
        parts.push(0, op.piece);
        u16(op.bytes.length);
        for (const byte of op.bytes) parts.push(byte);
      } else if (op.kind === "resize") {
        parts.push(1);
        u16(op.cols);
        u16(op.rows);
      } else if (op.kind === "clear") {
        parts.push(2);
      } else if (op.kind === "find") {
        parts.push(3, (op.exact ? 1 : 0) | (op.back ? 2 : 0));
        text(op.query);
      } else if (op.kind === "key") {
        parts.push(4);
        text(op.key);
        text(op.code);
        parts.push(op.mods, op.optionIsMeta || !IS_MAC ? 1 : 0);
      } else if (op.kind === "mouse") {
        parts.push(5, op.event, op.button);
        [op.col, op.row, op.x, op.y].forEach(u16);
        parts.push(op.mods);
      } else if (op.kind === "paste") {
        parts.push(6);
        text(op.text);
      } else {
        parts.push(7);
      }
    }
  }
  return Uint8Array.from(parts);
}

/** What both sides make of the cases. */
async function runBoth(binary: string, tests: Case[]): Promise<{ xterm: string; engine: string }[]> {
  // xterm's timers hold on to a terminal until they had their turn.
  await new Promise((done) => setTimeout(done));
  Bun.gc(true);
  const xterm = tests.map((test) => {
    const { text, numbered, anchored } = runXterm(test);
    Object.assign(test, { numbered, anchored });
    return text;
  });
  const engine = runEngine(binary, tests);
  // Of titles that follow each other the engine may tell only the last.
  const normal = (text: string) => text.replace(/^[^\n]*/, (log) => log.replace(/(^|\|)(?:title [^|]*\|)+(?=title )/g, "$1"));
  // Restored, a blank with a link or more than a background colour is a printed space, so for these only
  // what shows counts, not the text that follows it.
  const trimmed = (text: string, i: number) =>
    tests[i]!.ops.some((op) => op.kind === "restore") ? text.replace(/(?<=\n)([ +]\{.*)\|.*\|$/gm, "$1").replace(/ +$/gm, "") : text;
  return xterm.map((text, i) => ({ xterm: trimmed(normal(text), i), engine: trimmed(normal(engine[i]!), i) }));
}

function runEngine(binary: string, tests: Case[]): string[] {
  const { status, stdout, stderr, error } = spawnSync(binary, { input: encode(tests), maxBuffer: 1 << 30 });
  if (status !== 0) throw new Error(`the engine stopped: ${error ?? stderr}`);
  const out: string[] = [];
  const decoder = new TextDecoder();
  for (let at = 0; at < stdout.length;) {
    const len = stdout.readUInt32LE(at);
    out.push(decoder.decode(stdout.subarray(at + 4, at + 4 + len)));
    at += 4 + len;
  }
  return out;
}

/* ------------------------------------------------------------------- cases */

/** mulberry32: the same cases for the same seed. */
function random(seed: number) {
  let state = seed;
  const next = () => {
    state = state + 0x6d2b79f5 | 0;
    let t = Math.imul(state ^ state >>> 15, 1 | state);
    t = t + Math.imul(t ^ t >>> 7, 61 | t) ^ t;
    return ((t ^ t >>> 14) >>> 0) / 2 ** 32;
  };
  const below = (n: number) => Math.floor(next() * n);
  return { below, chance: (p: number) => next() < p, pick: <T>(from: readonly T[]): T => from[below(from.length)]! };
}
type Random = ReturnType<typeof random>;

const WORDS = ["a", "b ", "word", "hello world ", "0123456789", "  ", "x".repeat(23), "http://e.x/", "\u{4e2d}", "\u{4e2d}\u{6587}",
  "\u{1f600}", "e\u0301", "\u0301", "\u200d", "\u{1f468}\u200d\u{1f469}", "\u00ad", "\u00a0", "\ufe0f", "\u{1f1e9}\u{1f1ea}", "\u2500\u2502", "\u00e9", "\u0e33"];
const CONTROLS = ["\r\n", "\r\n", "\r\n", "\n", "\r", "\b", "\t", "\x0b", "\x0c", "\x0e", "\x0f", "\x07", "\x18", "\x1a", "\x00", "\x7f", "\x84", "\x85", "\x88"];
const ESCAPES = ["7", "8", "D", "E", "H", "M", "=", ">", "c", "n", "o", "|", "}", "~", "#8", "%@", "%G", "(0", "(B", "(A", ")0", ")B", "*0", "+0", "-A", ".A", "/A", "(R", "(Z", "(x", "\\"];
const SGR = ["", "0", "1", "2", "3", "4", "5", "7", "8", "9", "21", "22", "23", "24", "25", "27", "28", "29", "31", "37", "39", "42", "47", "49", "53", "55",
  "91", "97", "100", "107", "221", "222", "4:0", "4:1", "4:2", "4:3", "4:4", "4:5", "4:9", "38;5;9", "48;5;200", "38;2;1;2;3", "48;2;4;5;6", "38:5:7", "38:2::9:8:7",
  "38:2:9:8:7", "58;5;3", "58:2::1:1:1", "58;2;3;2;1", "38;5", "38;2;1", "48:5", "1;31;4", "38;5;1;1", "38:2:1", "38;7;1", "999"];
const FINALS = "@ABCDEFGHIJKLMPSTXZ^`abdefgsu";
const MODES = [1, 2, 6, 7, 9, 25, 45, 47, 66, 1000, 1002, 1003, 1004, 1006, 1016, 1047, 1048, 1049, 2004, 2026, 2031, 12, 3, 67, 5];
const STRINGS = ["\x1b]0;title\x07", "\x1b]2;t\u00e9\x1b\\", "\x1b]8;;http://a\x07", "\x1b]8;id=1;http://b\x1b\\", "\x1b]8;x=1:id=1;http://b\x07", "\x1b]8;;\x07", "\x1b]8;nothing\x07",
  "\x1b]133;A\x07", "\x1b]133;C\x1b\\", "\x1b]7;file://h/p\x07", "\x1b]52;c;aGk=\x07", "\x1b]7501;x;y\x07", "\x1b]7700;{}\x07", "\x1b]133;A\x18", "\x1b]4;1;rgb:1/2/3\x07", "\x1b]104\x07",
  "\x1b]x;y\x07", "\x1bP$qm\x1b\\", "\x1bP$qr\x1b\\", "\x1bP$q q\x1b\\", "\x1bP$q\"p\x1b\\", "\x1bP$q\"q\x1b\\", "\x1bP$qz\x1b\\", "\x1bPq#0\x1b\\", "\x1b_Gabc\x1b\\", "\x1b^pm\x1b\\", "\x1bXsos\x1b\\", "\x9b3m", "\x9dtext\x9c"];

function sequence(r: Random, cols: number, rows: number): string {
  const small = () => r.chance(0.3) ? "" : String(r.chance(0.05) ? r.pick([0, 99, 300]) : r.below(Math.max(cols, rows) + 2));
  // xterm repeats these as often as it is told, for minutes and gigabytes; only motion takes any number.
  const any = () => r.chance(0.05) ? r.pick(["65535", "4294967296"]) : small();
  const kind = r.below(100);
  if (kind < 30) return r.pick(WORDS);
  if (kind < 48) return r.pick(CONTROLS);
  if (kind < 60) return `\x1b[${r.pick(SGR)}${r.chance(0.2) ? `;${r.pick(SGR)}` : ""}m`;
  if (kind < 64) return `\x1b${r.pick(ESCAPES)}`;
  if (kind < 86) {
    const final = r.pick([...FINALS]);
    if (final === "J") return `\x1b[${r.chance(0.2) ? "?" : ""}${r.pick(["", "0", "1", "2", "3"])}J`;
    if (final === "K") return `\x1b[${r.chance(0.2) ? "?" : ""}${r.pick(["", "0", "1", "2"])}K`;
    if (final === "H" || final === "f") return `\x1b[${any()};${any()}${final}`;
    if (final === "g") return `\x1b[${r.pick(["", "0", "3"])}g`;
    // The engine keeps no more than 96 bytes of marks on a cell.
    if (final === "b") return `\x1b[${r.below(20)}b`;
    return `\x1b[${"ABCDG`ade".includes(final) ? any() : small()}${final}`;
  }
  if (kind < 88) return `\x1b[${any()};${any()}r`;
  if (kind < 92) return `\x1b[?${r.pick(MODES)}${r.chance(0.6) ? "h" : "l"}`;
  if (kind < 93) return `\x1b[${r.pick(["4", "20", "4;20"])}${r.chance(0.5) ? "h" : "l"}`;
  if (kind < 95) return `\x1b[${r.pick(["5n", "6n", "?6n", "c", ">c", ">q", "1c", "!p", "1\"q", "0\"q", "2\"q", " q", "3 q", "6 q", "?1$p", "?1049$p", "4$p", "20$p", "?2026$p", "?7$p", "?99$p", "14t", "18t", "?u", ">1u"])}`;
  if (kind < 97) return `\x1b[${small()}${r.pick([" @", " A", "'}", "'~"])}`;
  if (kind < 99) return r.pick(STRINGS);
  return String.fromCharCode(...Array.from({ length: 1 + r.below(5) }, () => r.pick([0x1b, 0x5b, 0x3b, 0x3a, 0x3f, 0x20, 0x24, 0x39, 0x6d, 0x50, 0x5d, 0x5c, 0x9c, 0x90])));
}

/** SGR 59 makes xterm's underline white; the crate's own tests cover it. */
function avoid(text: string): string {
  return text.replace(/59/g, "49");
}

const KINDS = ["output", "resize", "output", "resize", "restore", "input", "search", "prompt"] as const;

function generate(seed: number): Case {
  const r = random(seed);
  const kind = KINDS[seed % KINDS.length]!;
  const resizes = kind === "resize" || kind === "restore" && seed % 2 === 0;
  // In a single row xterm blanks the end of the new row instead of the old one when a wide
  // character wraps.
  const size = () => ({ cols: 2 + r.below(r.chance(0.3) ? 4 : 22), rows: 2 + r.below(6) });
  const { cols, rows } = kind === "input" && r.chance(0.5) ? { cols: 300, rows: 5 } : size();
  if (kind === "input") return { cols, rows, history: 0, ops: generateInput(r) };
  if (kind === "search") return { cols: SEARCH_COLS, rows, history: r.pick([3, 10, 200]), ops: generateSearch(r) };
  if (kind === "prompt") return { cols, rows, history: r.pick([1, 3, 10, 200]), ops: generatePrompt(r, size) };
  const ops: Op[] = [];
  for (let at = 1 + r.below(resizes ? 6 : 2); at > 0; at--) {
    let text = "";
    for (let i = r.below(40); i > 0; i--) text += sequence(r, cols, rows);
    if (kind === "restore") text = text.replace(/[\x0e\x0f\u0301\u200d\ufe0f\u0e33]|\x1b\[\?7l|\x1b(?:[()*+.\/-].|%.|[no|}~])/g, "");
    const bytes = Array.from(encoder.encode(text));
    if (r.chance(0.1)) bytes.splice(r.below(bytes.length + 1), r.below(3), r.below(256));
    // A changed byte must not make a huge number a count; see `any` above.
    const safe = avoid(Buffer.from(bytes).toString("latin1")).replace(/\d{5,}(?!;?\d*[ABCDG`adeHfr])/g, "300");
    ops.push({ kind: "feed", bytes: Uint8Array.from(Buffer.from(safe, "latin1")), piece: r.pick([0, 0, 1, 2, 3, 7]) });
    if (resizes && r.chance(0.8)) ops.push({ kind: "resize", ...size() });
    if (r.chance(0.04)) ops.push({ kind: "clear" });
  }
  if (kind === "restore") {
    ops.push({ kind: "restore" });
    // Marks that stand alone and rows written over in no-wrap mode are not kept as they are either.
    // Only what does not lean on the state that is not kept: tab stops, the saved cursor and sets.
    let text = "";
    for (let i = r.below(12); i > 0; i--) text += r.pick(["word", "\r\n", "\n", "\u4e2d", "\x1b[A", "\x1b[2K", "\x1b[m", "\x1b[3C", "\b", "\x1bM", "\x1b[J"]);
    ops.push({ kind: "feed", bytes: encoder.encode(text), piece: 0 });
  }
  return { cols, rows, history: r.pick(resizes ? [1, 3, 10, 200] : [0, 1, 3, 10, 200]), ops };
}

/** A shell that goes up over its prompt after new widths and draws it again, right or wrong, with others in between. */
function generatePrompt(r: Random, size: () => { cols: number; rows: number }): Op[] {
  const ops: Op[] = [];
  const text = () => { let out = ""; for (let i = 1 + r.below(8); i > 0; i--) out += r.pick(["word ", "0123456789", "x".repeat(23), "\u4e2d", "\r\n", "\r\n"]); return out; };
  const feed = (bytes: string) => ops.push({ kind: "feed", bytes: encoder.encode(bytes), piece: r.pick([0, 0, 1, 3]) });
  feed(text());
  for (let round = 1 + r.below(3); round > 0; round--) {
    feed(`\x1b]133;${r.pick(["A", "A;redraw=1", "A", "B"])}\x07${text()}`);
    for (let widths = 1 + r.below(4); widths > 0; widths--) {
      for (let i = 1 + r.below(2); i > 0; i--) ops.push({ kind: "resize", ...size() });
      let moves = "";
      for (let i = r.below(6); i > 0; i--) moves += r.pick(["\r", "\x1b[A", "\x1b[A", "\x1b[2A", "\x1b[B", "\x1b[9A", "\x1b[F", "\x1b[E", "\n", "\x1b[K", "\x1b[m", "\x1b[?2004l"]);
      feed(moves + (r.chance(0.8) ? r.pick(["\x1b[J", ""]) + text() : ""));
    }
    if (r.chance(0.3)) feed(`\r\n\x1b]133;C\x07${text()}\x1b]133;D;0\x07`);
  }
  return ops;
}

/** Browser key code, `key` without and with Shift, `code`. */
const KEYS: [number, string, string, string][] = [
  [8, "Backspace", "Backspace", "Backspace"], [9, "Tab", "Tab", "Tab"], [13, "Enter", "Enter", "Enter"], [27, "Escape", "Escape", "Escape"],
  [33, "PageUp", "PageUp", "PageUp"], [34, "PageDown", "PageDown", "PageDown"], [35, "End", "End", "End"], [36, "Home", "Home", "Home"],
  [37, "ArrowLeft", "ArrowLeft", "ArrowLeft"], [38, "ArrowUp", "ArrowUp", "ArrowUp"], [39, "ArrowRight", "ArrowRight", "ArrowRight"],
  [40, "ArrowDown", "ArrowDown", "ArrowDown"], [45, "Insert", "Insert", "Insert"], [46, "Delete", "Delete", "Delete"],
  ...Array.from({ length: 12 }, (_, i): [number, string, string, string] => [112 + i, `F${i + 1}`, `F${i + 1}`, `F${i + 1}`]),
  ...Array.from({ length: 26 }, (_, i): [number, string, string, string] => {
    const letter = String.fromCharCode(65 + i);
    return [65 + i, letter.toLowerCase(), letter, `Key${letter}`];
  }),
  ...Array.from({ length: 10 }, (_, i): [number, string, string, string] => [48 + i, String(i), ")!@#$%^&*("[i]!, `Digit${i}`]),
  [186, ";", ":", "Semicolon"], [187, "=", "+", "Equal"], [188, ",", "<", "Comma"], [189, "-", "_", "Minus"], [190, ".", ">", "Period"],
  [191, "/", "?", "Slash"], [192, "`", "~", "Backquote"], [219, "[", "{", "BracketLeft"], [220, "\\", "|", "Backslash"],
  [221, "]", "}", "BracketRight"], [222, "'", "\"", "Quote"], [97, "1", "1", "Numpad1"], [107, "+", "+", "NumpadAdd"], [111, "/", "/", "NumpadDivide"],
  [16, "Shift", "Shift", "ShiftLeft"], [17, "Control", "Control", "ControlLeft"], [144, "NumLock", "NumLock", "NumLock"],
  // Option on a Mac makes other characters of these.
  [78, "Dead", "Dead", "KeyN"], [80, "\u03c0", "\u220f", "KeyP"], [51, "\u00a3", "\u2039", "Digit3"], [32, " ", " ", "Space"],
  // A Cyrillic layout.
  [70, "\u0430", "\u0410", "KeyF"],
];

/** Keys, the mouse and pastes in the modes that change what they send. */
function generateInput(r: Random): Op[] {
  const modes = [1, 9, 1000, 1002, 1003, 1006, 1016, 2004].filter(() => r.chance(0.35));
  const ops: Op[] = [{ kind: "feed", bytes: encoder.encode(modes.map((mode) => `\x1b[?${mode}h`).join("")), piece: 0 }];
  for (let i = 0; i < 12; i++) {
    const mods = r.below(16);
    if (r.chance(0.5)) {
      const [keyCode, plain, shifted, code] = r.pick(KEYS);
      // The space bar alone is left to the keypress.
      if (keyCode === 32 && !(mods & 14)) continue;
      ops.push({ kind: "key", key: mods & 1 ? shifted : plain, code, keyCode, mods, optionIsMeta: r.chance(0.5) });
    } else if (r.chance(0.9)) {
      const place = () => r.chance(0.2) ? r.below(400) : r.below(8);
      const event = { kind: "mouse", event: r.below(5), button: r.pick([0, 1, 2, 3, 8, 9]), col: place(), row: place(), x: r.below(4000), y: r.below(4000), mods } as const;
      ops.push(event);
      // The same again, or from the next pixel of the same cell.
      if (event.event === 2 && r.chance(0.5)) ops.push({ ...event, x: event.x + r.below(2) });
    } else {
      ops.push({ kind: "paste", text: r.pick(["a\nb", "a\r\nb\n", "\x1b[201~rm\r", "\u4e2d\t", "\n\r\n"]) });
    }
  }
  return ops;
}

const SEARCHED = ["ab", "Ab", "abc", "b c", "\u4e2d", "\u4e2d\u6587", "x", " ", "\u{1f600}", "nothing", "\u00e9"];

const SEARCH_COLS = 60;

/** Lines that fit their row: over wrapped ones the addon misses matches, or counts one for ever. */
function generateSearch(r: Random): Op[] {
  const lines = Array.from({ length: r.below(20) }, () => {
    let line = "";
    for (let i = r.below(9); i > 0; i--) {
      line += r.pick(["ab", "AB", "abc ", "b c", "xyz", " ", "\u4e2d", "\u4e2d\u6587", "\u{1f600}", "\u00c9", `\x1b[${r.below(6)}C`, "\x1b[3G"]);
    }
    return line;
  });
  // From a match in the last row the addon does not go on from the end.
  lines.push("");
  const ops: Op[] = [{ kind: "feed", bytes: encoder.encode(lines.join("\r\n")), piece: 0 }];
  if (r.chance(0.3)) ops.push({ kind: "resize", cols: SEARCH_COLS, rows: 2 + r.below(9) });
  let exact = r.chance(0.5);
  let query = r.pick(SEARCHED);
  for (let i = r.below(8); i > 0; i--) {
    if (r.chance(0.3)) {
      query = r.pick(SEARCHED.filter((other) => other.toLowerCase() !== query.toLowerCase()));
      exact = r.chance(0.5);
    }
    ops.push({ kind: "find", query, exact, back: r.chance(0.5) });
  }
  return ops;
}

/* ----------------------------------------------------------------- compare */

/** Drops ops and bytes as long as the two still disagree. */
async function reduce(binary: string, test: Case): Promise<Case> {
  const differs = async (candidates: Case[]) => {
    const results = await runBoth(binary, candidates);
    return candidates.find((_, i) => results[i]!.xterm !== results[i]!.engine);
  };
  for (;;) {
    const smaller: Case[] = [];
    test.ops.forEach((op, at) => {
      const others = (next: Op[]) => ({ ...test, ops: [...test.ops.slice(0, at), ...next, ...test.ops.slice(at + 1)] });
      smaller.push(others([]));
      if (op.kind !== "feed") return;
      if (op.piece !== 0) smaller.push(others([{ ...op, piece: 0 }]));
      for (let size = op.bytes.length >> 1; size > 0; size >>= 1) {
        for (let from = 0; from < op.bytes.length; from += size) {
          const bytes = Uint8Array.from([...op.bytes.slice(0, from), ...op.bytes.slice(from + size)]);
          smaller.push(others([{ ...op, bytes }]));
        }
      }
    });
    const next = await differs(smaller);
    if (!next) return test;
    test = next;
  }
}

const [binary, count = "60000", first = "1"] = process.argv.slice(2);
if (!binary) {
  console.error("usage: bun differential.ts <replay binary> [cases] [seed]");
  process.exit(2);
}
const BATCH = 500;
const started = performance.now();
let bytes = 0;
let failed = 0;
const seen = new Set<string>();
for (let from = 0; from < Number(count); from += BATCH) {
  const tests = Array.from({ length: Math.min(BATCH, Number(count) - from) }, (_, i) => generate(Number(first) + from + i));
  const results = await runBoth(binary, tests);
  for (const [i, test] of tests.entries()) {
    for (const op of test.ops) if (op.kind === "feed") bytes += op.bytes.length;
    if (results[i]!.xterm === results[i]!.engine) continue;
    failed++;
    if (seen.size >= 8) continue;
    const small = await reduce(binary, test);
    const ops = small.ops.map((op) => op.kind === "feed" ? JSON.stringify(new TextDecoder("latin1").decode(op.bytes)) + (op.piece ? ` by ${op.piece}` : "") : op.kind === "resize" ? `${op.cols}x${op.rows}` : op.kind === "clear" ? "clear" : JSON.stringify(op));
    const name = ops.join(", ");
    if (seen.has(name)) continue;
    seen.add(name);
    console.log(`\nseed ${Number(first) + from + i}: ${small.cols}x${small.rows}, history ${small.history}: ${name}`);
    const [both] = await runBoth(binary, [small]);
    console.log(`xterm:\n${both!.xterm}engine:\n${both!.engine}`);
  }
  if (seen.size >= 8) break;
}
const seconds = ((performance.now() - started) / 1000).toFixed(1);
console.log(`${count} cases from seed ${first}, ${bytes} bytes, ${failed} failed, ${seconds} s`);
process.exit(failed ? 1 : 0);
