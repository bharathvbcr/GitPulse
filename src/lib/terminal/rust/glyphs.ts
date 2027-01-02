// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The one thing Rust cannot do in a webview: ask the system for a glyph. Each
 * glyph is drawn once, in white, and its coverage goes to the atlas; colour is
 * applied when it is drawn on screen, so a word in forty colours costs one
 * rasterisation. (xterm's atlas keys on colour and draws it forty times.)
 */
import type { Metrics } from "./gl";

export const GLYPH_BOLD = 1;
export const GLYPH_ITALIC = 2;
export const GLYPH_WIDE = 4;

export interface FontSpec {
  family: string;
  /** CSS pixels. */
  size: number;
  lineHeight: number;
  weight: string;
  boldWeight: string;
  dpr: number;
}

/** The atlas page to start with, and the most it may grow to. Rust asks for the growth. */
export const ATLAS_PX = 1024;
export const MAX_ATLAS_PX = 4096;

type Context = OffscreenCanvasRenderingContext2D;

function context(width: number, height: number): Context {
  const made = new OffscreenCanvas(width, height).getContext("2d", { willReadFrequently: true });
  if (!made) throw new Error("no 2D canvas to draw glyphs with");
  return made;
}

const fontOf = (font: FontSpec, flags: number) =>
  `${flags & GLYPH_ITALIC ? "italic " : ""}${flags & GLYPH_BOLD ? font.boldWeight : font.weight} ${font.size * font.dpr}px ${font.family}`;

/**
 * Cell metrics in device pixels, cut as addon-webgl cuts them (advance floored,
 * height ceiled, line height floored), so a pane has the same grid whichever
 * engine draws it.
 */
export function measureCell(font: FontSpec, atlasPx = ATLAS_PX): { metrics: Metrics; baseline: number } {
  const ctx = context(8, 8);
  // Measured in CSS pixels, as xterm measures, then scaled: hinting differs between the two.
  ctx.font = `${font.weight} ${font.size}px ${font.family}`;
  const box = ctx.measureText("W");
  const ascent = box.fontBoundingBoxAscent;
  const charH = Math.ceil((ascent + box.fontBoundingBoxDescent) * font.dpr);
  const cellW = Math.max(1, Math.floor(box.width * font.dpr + 1e-9));
  const cellH = Math.max(charH, Math.floor(charH * font.lineHeight));
  const padX = Math.ceil(cellW / 2);
  const padY = 2;
  return {
    metrics: { cellW, cellH, slotW: 2 * cellW + 2 * padX, slotH: cellH + 2 * padY, padX, padY, atlasPx },
    baseline: Math.round((cellH - charH) / 2 + ascent * font.dpr),
  };
}

export type Raster = { kind: "mask"; bytes: Uint8Array } | { kind: "ink"; bytes: Uint8Array };

/** Draws glyphs and multi-cell runs of one font at one size. */
export function createRasteriser(font: FontSpec, metrics: Metrics, baseline: number) {
  const { slotW, slotH, padX, padY, cellW } = metrics;
  const canvas = new OffscreenCanvas(slotW, slotH);
  const ctx = canvas.getContext("2d", { willReadFrequently: true });
  if (!ctx) throw new Error("no 2D canvas to draw glyphs with");
  ctx.textBaseline = "alphabetic";
  let mask = new Uint8Array(slotW * slotH);
  let ink = new Uint8Array(slotW * slotH * 4);
  return (text: string, flags: number, span = flags & GLYPH_WIDE ? 2 : 1): Raster => {
    const cells = Math.max(1, span);
    const room = cells * cellW;
    const width = room + 2 * padX;
    if (width > canvas.width) {
      canvas.width = width;
      ctx.textBaseline = "alphabetic";
      mask = new Uint8Array(width * slotH);
      ink = new Uint8Array(width * slotH * 4);
    }
    ctx.clearRect(0, 0, width, slotH);
    ctx.font = fontOf(font, flags);
    ctx.fillStyle = "#fff";
    const advance = ctx.measureText(text).width;
    // A fallback face is seldom the cell's width: centre a wide glyph, and shrink one that would run past its rect.
    const scale = advance > room + padX ? (room + padX) / advance : 1;
    const x = padX + (flags & GLYPH_WIDE ? Math.max(0, Math.round((room - advance * scale) / 2)) : 0);
    ctx.save();
    ctx.beginPath();
    ctx.rect(0, 0, width, slotH);
    ctx.clip();
    ctx.translate(x, padY + baseline);
    ctx.scale(scale, 1);
    ctx.fillText(text, 0, 0);
    ctx.restore();
    const pixels = width * slotH;
    const { data } = ctx.getImageData(0, 0, width, slotH);
    let coloured = false;
    for (let i = 0, p = 0; p < pixels; i += 4, p += 1) {
      const a = data[i + 3];
      mask[p] = a;
      // White ink comes back white, give or take unpremultiply rounding at low alpha.
      if (a > 32 && (data[i] < 224 || data[i + 1] < 224 || data[i + 2] < 224)) coloured = true;
    }
    if (!coloured) return { kind: "mask", bytes: mask.subarray(0, pixels) };
    const inkBytes = pixels * 4;
    for (let i = 0; i < inkBytes; i += 4) {
      const a = data[i + 3];
      ink[i] = (data[i] * a + 127) / 255;
      ink[i + 1] = (data[i + 1] * a + 127) / 255;
      ink[i + 2] = (data[i + 2] * a + 127) / 255;
      ink[i + 3] = a;
    }
    return { kind: "ink", bytes: ink.subarray(0, inkBytes) };
  };
}
