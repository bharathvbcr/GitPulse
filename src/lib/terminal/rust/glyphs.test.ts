// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { GlyphContext, installPage } from "./__tests__/fakes";
import { createRasteriser, GLYPH_BOLD, GLYPH_ITALIC, GLYPH_WIDE, measureCell, type FontSpec } from "./glyphs";

beforeEach(() => { installPage(); });
afterEach(() => { vi.unstubAllGlobals(); });
const font: FontSpec = { family: "monospace", size: 10, lineHeight: 1, weight: "normal", boldWeight: "bold", dpr: 2 };

describe("measureCell", () => {
  it("cuts cells in device pixels, the width down and the height up", () => {
    expect(measureCell(font, 512)).toEqual({ metrics: { cellW: 12, cellH: 24, slotW: 36, slotH: 28, padX: 6, padY: 2, atlasPx: 512 }, baseline: 18 });
    // 7.2 by 14.4 at ratio 1.5 is 10.8 by 21.6.
    expect(measureCell({ ...font, size: 12, dpr: 1.5 }).metrics).toMatchObject({ cellW: 10, cellH: 22 });
  });

  it("puts the room of a taller line half above the text, and never cuts the text for a flat one", () => {
    expect(measureCell({ ...font, lineHeight: 1.5 })).toMatchObject({ metrics: { cellH: 36 }, baseline: 24 });
    expect(measureCell({ ...font, lineHeight: 0.5 }).metrics.cellH).toBe(24);
  });

  it("says so where there is no canvas to measure with", () => {
    vi.stubGlobal("OffscreenCanvas", class { getContext() { return null; } });
    expect(() => measureCell(font)).toThrow("no 2D canvas");
  });
});

describe("createRasteriser", () => {
  function setup() {
    const { metrics, baseline } = measureCell(font);
    const raster = createRasteriser(font, metrics, baseline);
    return { raster, metrics, drawn: GlyphContext.made.at(-1)!.drawn };
  }

  it("draws each glyph in the face it was asked for, on the baseline, inside its cells and their margin", () => {
    const { raster, drawn } = setup();
    raster("a", 0);
    raster("b", GLYPH_BOLD | GLYPH_ITALIC);
    // Two characters are as wide here as the two cells.
    raster("終終", GLYPH_WIDE);
    expect(drawn).toEqual([
      { text: "a", font: "normal 20px monospace", x: 6, y: 20, scale: 1, clip: [0, 0, 24, 28] },
      { text: "b", font: "italic bold 20px monospace", x: 6, y: 20, scale: 1, clip: [0, 0, 24, 28] },
      { text: "終終", font: "normal 20px monospace", x: 6, y: 20, scale: 1, clip: [0, 0, 36, 28] },
    ]);
  });

  it("centres a wide glyph that is narrow, and shrinks one that would run out of its slot", () => {
    const { raster, drawn } = setup();
    raster("終", GLYPH_WIDE);
    raster("long", 0);
    expect(drawn[0]).toMatchObject({ x: 12, scale: 1 });
    // 48 px in a cell of 12 and its margin of 6.
    expect(drawn[1]).toMatchObject({ x: 6, scale: 18 / 48 });
  });

  it("gives coverage for text, of this glyph alone", () => {
    const { raster, metrics } = setup();
    GlyphContext.ink = (text) => (text === "a" ? [[255, 255, 255, 200], [230, 230, 230, 90]] : [[255, 255, 255, 10]]);
    const first = raster("a", 0);
    expect(first.kind).toBe("mask");
    expect(first.bytes).toHaveLength((metrics.cellW + 2 * metrics.padX) * metrics.slotH);
    expect([...first.bytes.subarray(0, 3)]).toEqual([200, 90, 0]);
    expect([...raster("b", 0).bytes.subarray(0, 3)]).toEqual([10, 0, 0]);
  });

  it("keeps an emoji's colours, premultiplied, and takes faint edges for no colour", () => {
    const { raster, metrics } = setup();
    GlyphContext.ink = () => [[255, 0, 100, 128]];
    const made = raster("🚀", GLYPH_WIDE);
    expect(made.kind).toBe("ink");
    expect(made.bytes).toHaveLength(metrics.slotW * metrics.slotH * 4);
    expect([...made.bytes.subarray(0, 5)]).toEqual([128, 0, 50, 128, 0]);
    GlyphContext.ink = () => [[128, 128, 128, 20]];
    expect(raster("a", 0).kind).toBe("mask");
  });

  it("rasterises variable-width multi-cell ligature runs with exact span width", () => {
    const { raster, metrics, drawn } = setup();
    const three = raster("!==", 0, 3);
    const eight = raster("========", 0, 8);
    expect(three.kind).toBe("mask");
    expect(three.bytes).toHaveLength((3 * metrics.cellW + 2 * metrics.padX) * metrics.slotH);
    expect(eight.kind).toBe("mask");
    expect(eight.bytes).toHaveLength((8 * metrics.cellW + 2 * metrics.padX) * metrics.slotH);
    expect(drawn[0]).toMatchObject({ text: "!==", x: metrics.padX, scale: 1, clip: [0, 0, 3 * metrics.cellW + 2 * metrics.padX, metrics.slotH] });
    expect(drawn[1]).toMatchObject({ text: "========", x: metrics.padX, scale: 1, clip: [0, 0, 8 * metrics.cellW + 2 * metrics.padX, metrics.slotH] });
  });
});
