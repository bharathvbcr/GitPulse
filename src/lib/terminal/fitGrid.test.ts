import { FitAddon } from "@xterm/addon-fit";
import type { IRenderDimensions, Terminal } from "@xterm/xterm";
import { describe, expect, it } from "vitest";
import { createGridFit, measuredCharWidth, uniformDimensions } from "./fitGrid";

const DPR = 2;

/** What each renderer reports for the same measured advance (xterm's DomRenderer and WebglRenderer formulas). */
function reported(renderer: "dom" | "webgl", charCss: number, cols: number, lineHeight = 1.15): IRenderDimensions {
  const charH = Math.ceil(16 * DPR);
  const cellH = Math.floor(charH * lineHeight);
  const charW = renderer === "webgl" ? Math.floor(charCss * DPR) : charCss * DPR;
  const canvasW = Math.round((charW * cols) / DPR);
  const cssCellW = renderer === "webgl" ? charW / DPR : canvasW / cols;
  return {
    css: { canvas: { width: canvasW, height: 0 }, cell: { width: cssCellW, height: cellH / DPR } },
    device: { canvas: { width: charW * cols, height: 0 }, cell: { width: charW, height: cellH }, char: { width: charW, height: charH, left: 0, top: 0 } },
  } as IRenderDimensions;
}

/** Just enough DOM for the addon's padding and box reads: a parent of the given size, an element with no padding. */
function fakeTerm(renderer: "dom" | "webgl", charCss: number, boxWidth: number, boxHeight = 600, charSize = true): Terminal {
  const styles = new Map<object, Record<string, string>>();
  const view = { getComputedStyle: (node: object) => ({ getPropertyValue: (name: string) => styles.get(node)?.[name] ?? "" }) };
  const ownerDocument = { defaultView: view };
  const parentElement = { ownerDocument };
  const element = { ownerDocument, parentElement };
  styles.set(parentElement, { width: `${boxWidth}px`, height: `${boxHeight}px` });
  styles.set(element, { "padding-top": "0px", "padding-bottom": "0px", "padding-left": "0px", "padding-right": "0px" });
  const term = {
    element,
    options: { letterSpacing: 0, scrollback: 1000, scrollbar: { showScrollbar: false } },
    cols: 100,
    rows: 30,
    dimensions: reported(renderer, charCss, 100),
    _core: charSize ? { _charSizeService: { width: charCss } } : {},
    resize(cols: number, rows: number) { this.cols = cols; this.rows = rows; },
  };
  return term as unknown as Terminal;
}

describe("renderer-independent column fit", () => {
  Object.defineProperty(globalThis, "devicePixelRatio", { value: DPR, configurable: true });

  // dpr 2, box 1100 px: the advances of 12..16 px monospace are fractional device pixels.
  const advances = [7.22, 7.82, 8.43, 9.01, 9.62];

  it("premise: the stock addon fits the renderers to different columns at most sizes", () => {
    const differing = advances.filter((width) => {
      const dom = new FitAddon(); dom.activate(fakeTerm("dom", width, 1100));
      const gl = new FitAddon(); gl.activate(fakeTerm("webgl", width, 1100));
      return dom.proposeDimensions()!.cols !== gl.proposeDimensions()!.cols;
    });
    expect(differing.length).toBeGreaterThanOrEqual(3);
  });

  it("fits the same grid whichever renderer drew the dimensions", () => {
    for (const width of advances) {
      const dom = createGridFit(fakeTerm("dom", width, 1100)).proposeDimensions();
      const gl = createGridFit(fakeTerm("webgl", width, 1100)).proposeDimensions();
      expect(gl, `advance ${width}`).toEqual(dom);
    }
  });

  it("fits the DOM renderer's cell: the grid never overflows the box", () => {
    for (const width of advances) {
      const grid = createGridFit(fakeTerm("webgl", width, 1100)).proposeDimensions()!;
      expect(grid.cols * width).toBeLessThanOrEqual(1100);
      expect((grid.cols + 1) * width).toBeGreaterThan(1100);
    }
  });

  it("applies the letter spacing in whole device pixels, as both renderers do", () => {
    const rebuilt = uniformDimensions(reported("dom", 8, 100), 8, 1.4, DPR)!;
    expect(rebuilt.css.cell.width).toBeCloseTo(8 + 1 / DPR, 9);
  });

  it("keeps the renderer's own dimensions when xterm does not expose the advance", () => {
    const term = fakeTerm("webgl", 8.43, 1100, 600, false);
    expect(measuredCharWidth(term)).toBeUndefined();
    const stock = new FitAddon(); stock.activate(term);
    expect(createGridFit(term).proposeDimensions()).toEqual(stock.proposeDimensions());
  });

  it("resizes the terminal it was made for", () => {
    const term = fakeTerm("dom", 8.43, 1100);
    createGridFit(term).fit();
    expect(term.cols).toBe(Math.floor(1100 / 8.43));
  });
});
