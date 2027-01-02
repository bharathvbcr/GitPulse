// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Typed access to `crates/waylode-term/wasm`. No terminal logic: it moves bytes
 * into the module's scratch buffer and reads the tables it fills. The exports
 * and the word layouts are documented there (`src/lib.rs`), and nowhere else.
 */
import type { CursorShape, Frame, Metrics } from "./gl";
import type { PaneState, RowText } from "./protocol";

type Pane = number;
/** Pointers are numbers, `now` is milliseconds. */
export interface EngineExports {
  memory: WebAssembly.Memory;
  scratch(len: number): number;
  out_ptr(): number;
  out_len(): number;
  pane_open(cols: number, rows: number, history: number): Pane;
  pane_close(p: Pane): void;
  pane_feed(p: Pane, len: number, now: number): void;
  /** 1 while output that was fed waits for `pane_go_on`: taking it is long work, done in steps. */
  pane_busy(p: Pane): number;
  pane_go_on(p: Pane): void;
  /** Lets go of an update that is held back; `pane_busy` afterwards says whether all of it is taken. */
  pane_settle(p: Pane): void;
  pane_resize(p: Pane, cols: number, rows: number): void;
  pane_metrics(p: Pane, cellW: number, cellH: number, atlasPx: number): number;
  pane_theme(p: Pane, len: number): void;
  /** Bits: 1 Option/Alt is Meta, 2 smooth wheel, 4 a Mac, 8 programming font ligatures. */
  pane_options(p: Pane, flags: number, history: number): void;
  pane_focus(p: Pane, focused: number, now: number): void;
  pane_key(p: Pane, len: number, keyLen: number, codeLen: number, mods: number, shiftedKey: number, baseLayoutKey: number, now: number): number;
  pane_input(p: Pane, len: number, typed: number, now: number): void;
  /** 0 when the program takes pastes the other way than `bracketed` says; then nothing was pasted. */
  pane_paste(p: Pane, len: number, bracketed: number, now: number): number;
  /** `dy` is what a program is told by, `by` how far the history moves; device px, down is positive. */
  pane_wheel(p: Pane, dy: number, by: number, notched: number, x: number, y: number, mods: number, now: number): void;
  pane_scroll(p: Pane, to: number, value: number, now: number): void;
  pane_pointer(p: Pane, kind: number, button: number, x: number, y: number, mods: number, clicks: number, now: number): void;
  pane_select(p: Pane, what: number, from: number, to: number): void;
  pane_find(p: Pane, len: number, flags: number, now: number): void;
  pane_underline(p: Pane, line: number, from: number, endLine: number, to: number): void;
  pane_rows(p: Pane, from: number, to: number, flags: number): void;
  pane_serialize(p: Pane): void;
  pane_clear(p: Pane): void;
  pane_reset(p: Pane): void;
  /** 1 when there is something new to draw. Glyph requests must be served before the instances are uploaded. */
  pane_frame(p: Pane, now: number): number;
  /** Milliseconds until the pane wants another frame though nothing arrives: 0 the next one, negative never. */
  pane_wake(p: Pane, now: number): number;
  /** Time passes for a pane that is not drawn; answers as `pane_wake` does. */
  pane_idle(p: Pane, now: number): number;
  pane_glyph_is_colour(p: Pane, slot: number): void;
  /** Every row is drawn again: the drawing layer lost what it held. */
  pane_invalidate(p: Pane): void;
  pane_table(p: Pane): number;
  pane_state(p: Pane): number;
  /** Fills `out` with the events since the last call. */
  pane_events(p: Pane): number;
  pane_history_bytes(p: Pane): number;
}

const T = { instances: 0, slots: 1, cols: 2, slotRow: 3, dirty: 4, dirtyCount: 5, offset: 6, cursorShape: 7, cursorCol: 8, cursorRow: 9, cursorWidth: 10, cursorRgba: 11, requests: 12, requestCount: 13, arena: 14, epoch: 15, thumbTop: 16, thumbHeight: 17, thumbRgba: 18, crowded: 19, words: 20 } as const;
/** `CursorDraw` in `frame.rs`; a block is already in its cell. */
const CURSORS: readonly (CursorShape | null)[] = [null, null, "underline", "bar", "hollow"];

export const EVENT = { data: 1, binary: 2, osc: 3, title: 4, bell: 5, anchor: 6, selection: 7, found: 8 } as const;

export interface EngineEvent { kind: number; a: number; b: number; range: [number, number, number, number] | null; bytes: Uint8Array }
export interface GlyphRequest { slot: number; flags: number; x: number; y: number; w: number; h: number; span: number; bytes: Uint8Array }

/** Bytes per `GlyphRequest` in `crates/waylode-term/core/src/atlas.rs`. */
const REQUEST_BYTES = 24;

export class Engine {
  constructor(readonly x: EngineExports) {}

  /** Copies `bytes` where the next call reads them. */
  put(bytes: Uint8Array): number {
    const at = this.x.scratch(bytes.length);
    new Uint8Array(this.x.memory.buffer, at, bytes.length).set(bytes);
    return bytes.length;
  }

  /** A view on wasm memory, good until the module runs again. */
  frame(p: Pane): Frame {
    const { buffer } = this.x.memory;
    const at = this.x.pane_table(p);
    const w = new Uint32Array(buffer, at, T.words);
    const f = new Float32Array(buffer, at, T.words);
    const shape = CURSORS[w[T.cursorShape]] ?? null;
    return {
      cols: w[T.cols],
      slots: w[T.slots],
      instances: new Uint8Array(buffer, w[T.instances], w[T.slots] * w[T.cols] * 16),
      dirty: new Uint32Array(buffer, w[T.dirty], w[T.dirtyCount] * 2),
      slotRow: new Int32Array(buffer, w[T.slotRow], w[T.slots]),
      offsetPx: f[T.offset],
      cursor: shape && { shape, col: w[T.cursorCol], row: w[T.cursorRow], width: w[T.cursorWidth], rgba: w[T.cursorRgba] },
      thumb: f[T.thumbHeight] > 0 ? { top: f[T.thumbTop], height: f[T.thumbHeight], rgba: w[T.thumbRgba] } : null,
    };
  }

  /** The glyphs this frame needs drawn. Copies: serving them calls back into the module. */
  requests(p: Pane, _metrics?: Metrics): { epoch: number; crowded: boolean; glyphs: GlyphRequest[] } {
    const { buffer } = this.x.memory;
    const w = new Uint32Array(buffer, this.x.pane_table(p), T.words);
    const glyphs: GlyphRequest[] = [];
    const list = new DataView(buffer, w[T.requests], w[T.requestCount] * REQUEST_BYTES);
    for (let i = 0; i < w[T.requestCount]; i += 1) {
      const off = i * REQUEST_BYTES;
      const slot = list.getUint16(off, true);
      const flags = list.getUint16(off + 2, true);
      const x = list.getUint16(off + 4, true);
      const y = list.getUint16(off + 6, true);
      const gw = list.getUint16(off + 8, true);
      const gh = list.getUint16(off + 10, true);
      const span = list.getUint16(off + 12, true);
      const textOff = list.getUint32(off + 16, true);
      const textLen = list.getUint32(off + 20, true);
      const len = flags & 8 ? gw * gh : textLen;
      glyphs.push({
        slot, flags, x, y, w: gw, h: gh, span,
        bytes: new Uint8Array(buffer, w[T.arena] + textOff, len).slice(),
      });
    }
    return { epoch: w[T.epoch], crowded: w[T.crowded] !== 0, glyphs };
  }

  state(p: Pane): PaneState {
    const w = new Int32Array(this.x.memory.buffer, this.x.pane_state(p), 11);
    return {
      cols: w[0], rows: w[1], baseY: w[2], viewportY: w[3], cursorX: w[4], cursorY: w[5],
      alternate: (w[6] & 1) !== 0, bracketedPaste: (w[6] & 2) !== 0, applicationCursor: (w[6] & 4) !== 0,
      kittyKeyboard: (w[6] >> 3) & 0x1f, modifyOtherKeys: (w[6] >> 8) & 0x03,
      mouse: w[7], lines: w[8], evicted: w[9], offset: w[10],
    };
  }

  /** Records of `[kind, a, b, hasRange, r0, r1, r2, r3, byteLength]` words, each followed by its bytes, padded to a word. */
  events(p: Pane): EngineEvent[] {
    const count = this.x.pane_events(p);
    const { buffer } = this.x.memory;
    const out: EngineEvent[] = [];
    let at = this.x.out_ptr();
    for (let i = 0; i < count; i += 1) {
      const w = new Int32Array(buffer, at, 9);
      out.push({ kind: w[0], a: w[1], b: w[2], range: w[3] ? [w[4], w[5], w[6], w[7]] : null, bytes: new Uint8Array(buffer, at + 36, w[8]).slice() });
      at += 36 + Math.ceil(w[8] / 4) * 4;
    }
    return out;
  }

  /** See `pane_rows`. */
  rows(p: Pane, from: number, to: number, normal: boolean, links: boolean): { rows: RowText[]; more: boolean } {
    this.x.pane_rows(p, from, to, (normal ? 1 : 0) | (links ? 2 : 0));
    const bytes = this.output();
    const view = new DataView(bytes.buffer);
    const text = new TextDecoder();
    const out: RowText[] = [];
    const [rows, addresses, more] = [0, 4, 8].map((o) => view.getInt32(o, true));
    const numbered: { link: RowText["links"][number]; address: number }[] = [];
    let at = 12;
    while (out.length < rows) {
      const [line, wrapped, length, cells, links] = [0, 4, 8, 12, 16].map((o) => view.getInt32(at + o, true));
      at += 20;
      const row = text.decode(bytes.subarray(at, at + length));
      at += Math.ceil(length / 4) * 4;
      const placed = columnsOf(row, bytes.subarray(at, at + cells));
      at += Math.ceil(cells / 4) * 4;
      const marked: RowText["links"] = [];
      for (let i = 0; i < links; i += 1) {
        const [from, to, address] = [0, 4, 8].map((o) => view.getInt32(at + o, true));
        at += 12;
        const link = { from, to, uri: "" };
        marked.push(link);
        numbered.push({ link, address });
      }
      out.push({ line, wrapped: wrapped !== 0, text: row, ...placed, links: marked });
    }
    // Every place a link stands in shares the one string.
    const uris: string[] = [];
    while (uris.length < addresses) {
      const size = view.getInt32(at, true);
      at += 4;
      uris.push(text.decode(bytes.subarray(at, at + size)));
      at += Math.ceil(size / 4) * 4;
    }
    for (const { link, address } of numbered) link.uri = uris[address];
    return { rows: out, more: more !== 0 };
  }

  serialize(p: Pane): Uint8Array<ArrayBuffer> {
    this.x.pane_serialize(p);
    return this.output();
  }

  private output(): Uint8Array<ArrayBuffer> {
    return new Uint8Array(this.x.memory.buffer, this.x.out_ptr(), this.x.out_len()).slice();
  }
}

/** The column and width of each UTF-16 unit, from the width of each cell's text; null for a plain row. */
export function columnsOf(text: string, cells: Uint8Array): Pick<RowText, "columns" | "widths"> {
  if (cells.length === 0) return { columns: null, widths: null };
  const columns: number[] = [];
  const widths: number[] = [];
  let column = 1;
  let cell = 0;
  for (const ch of text) {
    // 0 is a combining mark: it sits on the cell before it.
    const width = cells[cell++] ?? 1;
    const start = width === 0 ? (columns[columns.length - 1] ?? 1) : column;
    const span = width === 0 ? (widths[widths.length - 1] ?? 1) : width;
    for (let i = 0; i < ch.length; i += 1) { columns.push(start); widths.push(span); }
    column += width;
  }
  return { columns, widths };
}

export async function loadEngine(url: string | URL): Promise<Engine> {
  const response = await fetch(url);
  if (!response.ok) throw new Error(`terminal engine: ${response.status}`);
  // Not `instantiateStreaming`: a custom URL scheme may not name the wasm type.
  const { instance } = await WebAssembly.instantiate(await response.arrayBuffer(), {});
  return new Engine(instance.exports as unknown as EngineExports);
}
