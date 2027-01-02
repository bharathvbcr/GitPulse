// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * What the page and a terminal worker say to each other. One worker draws
 * several terminals, so each message names its pane.
 *
 * Everything that ends as bytes for the program (keys, paste, text, mouse,
 * replies) goes through the worker's one queue and comes back as `data`, in
 * order: a paste can never overtake the keystroke before it.
 */
import type { FontSpec } from "./glyphs";

/**
 * What the engine needs of a WebGL2 context. Where there is no graphics card a browser can let the
 * processor draw, which is far slower and holds up every terminal of the worker. Asked like this,
 * Chromium says no instead, and the terminal is an xterm; WebKit takes the option without acting on it.
 */
export const CONTEXT_NEEDS = { failIfMajorPerformanceCaveat: true } as const satisfies WebGLContextAttributes;

/** RGBA8 words, red in the low byte: 16 ANSI colours, then fg, bg, cursor, cursor text, selection, match, active match. */
export type ThemeWords = Uint32Array<ArrayBuffer>;
export const THEME_WORDS = 23;

/** Bits of `Key.mods` and the pointer messages. */
export const MOD_SHIFT = 1;
export const MOD_ALT = 2;
export const MOD_CTRL = 4;
export const MOD_META = 8;

/** Bits of `options`. */
export const OPTION_META_IS_ALT = 1;
export const OPTION_SMOOTH = 2;
export const OPTION_MAC = 4;

export type ToWorker =
  /** A display frame of the page, sent when asked for. */
  | { t: "beat"; id: null }
  /** Answered with `pong` when its turn comes: the worker is alive (`answerWatch.ts`). */
  | { t: "ping"; id: null }
  | { t: "open"; id: number; canvas: OffscreenCanvas; cols: number; rows: number; history: number; font: FontSpec; theme: ThemeWords; options: number }
  | { t: "close"; id: number }
  | { t: "write"; id: number; bytes: Uint8Array; token: number }
  | { t: "resize"; id: number; cols: number; rows: number }
  /** The canvas's box in device pixels. */
  | { t: "box"; id: number; width: number; height: number }
  | { t: "font"; id: number; font: FontSpec }
  | { t: "theme"; id: number; theme: ThemeWords }
  | { t: "options"; id: number; options: number; history: number }
  | { t: "shown"; id: number; shown: boolean }
  | { t: "focus"; id: number; focused: boolean }
  /** `seq` numbers what the person sent the program; answered with `took` once that is on its way to it. 0: no answer. */
  | { t: "key"; id: number; key: string; code: string; mods: number; seq: number }
  /** Text as typed (`typed`: it also returns the view to the tail and ends a selection). */
  | { t: "input"; id: number; text: string; typed: boolean; seq: number }
  /** `bracketed`: how the page thinks the program takes pastes. Pasted only if it still does. */
  | { t: "paste"; id: number; text: string; bracketed: boolean; seq: number }
  /** `dy` in device pixels, positive towards newer output. */
  | { t: "wheel"; id: number; dy: number; by: number; notched: boolean; x: number; y: number; mods: number }
  | { t: "scroll"; id: number; to: "bottom" | "line" | "by"; value: number }
  | { t: "pointer"; id: number; kind: "down" | "move" | "up"; button: number; x: number; y: number; mods: number; clicks: number }
  | { t: "select"; id: number; what: "all" | "none" | "lines"; from: number; to: number }
  | { t: "find"; id: number; query: string; caseSensitive: boolean; backwards: boolean; incremental: boolean; regex: boolean; wholeWord: boolean; request: number }
  | { t: "underline"; id: number; line: number; from: number; endLine: number; to: number }
  | { t: "rows"; id: number; from: number; to: number; normal: boolean; links: boolean; request: number }
  | { t: "serialize"; id: number; request: number }
  | { t: "clear"; id: number }
  | { t: "reset"; id: number };

/** What the page mirrors, so it can answer without asking. */
export interface PaneState {
  cols: number;
  rows: number;
  /** Rows of history above the screen, and the first row shown. */
  baseY: number;
  viewportY: number;
  cursorX: number;
  cursorY: number;
  alternate: boolean;
  bracketedPaste: boolean;
  applicationCursor: boolean;
  mouse: number;
  /** Moves whenever a row's number may name another row: a cached row is then stale. */
  lines: number;
  /** Rows history has dropped since the start: a row's own number less this is its line. */
  evicted: number;
  /** Device pixels the rows are shifted by while scrolling between two of them. */
  offset: number;
}

export interface RowText {
  line: number;
  wrapped: boolean;
  text: string;
  /** Cells each UTF-16 unit of `text` starts at and spans; null when every one is a single cell in order. */
  columns: number[] | null;
  widths: number[] | null;
  /** Links the program marked itself (OSC 8): cells from 0, the end excluded. */
  links: { from: number; to: number; uri: string }[];
}

export type FromWorker =
  | { t: "ready" }
  /** The worker wants the page's next display frame. */
  | { t: "beat" }
  | { t: "pong"; id: null }
  /** Said by the page's side of the connection: the worker is silent, or no longer. */
  | { t: "slow"; id: number; slow: boolean }
  | { t: "opened"; id: number; cellW: number; cellH: number }
  /** `alive`: only the drawing is gone, so the screen and history can still be asked for. */
  | { t: "failed"; id: number | null; reason: string; alive: boolean }
  | { t: "ack"; id: number; tokens: number[] }
  /** Input `seq` was dealt with. `refused`: a paste for the other mode, which is `bracketed` now. */
  | { t: "took"; id: number; seq: number; refused: boolean; bracketed: boolean }
  | { t: "state"; id: number; state: PaneState }
  | { t: "data"; id: number; text: string; binary: boolean }
  /** An OSC the page handles, the row it was printed on (its own number, see `evicted`), and for 133 an anchor that follows that row. */
  | { t: "osc"; id: number; code: number; payload: string; anchor: number; row: number }
  /** Pairs of an anchor and its row's own number, -1 once the row is gone. */
  | { t: "anchors"; id: number; moved: Int32Array }
  | { t: "title"; id: number; title: string }
  | { t: "bell"; id: number }
  | { t: "selection"; id: number; text: string; range: [number, number, number, number] | null }
  | { t: "found"; id: number; request: number; index: number; count: number; range: [number, number, number, number] | null; invalid: boolean }
  /** `more`: the answer was full before the rows asked for were in it. */
  | { t: "rows"; id: number; request: number; rows: RowText[]; more: boolean }
  | { t: "serialized"; id: number; request: number; bytes: Uint8Array };
