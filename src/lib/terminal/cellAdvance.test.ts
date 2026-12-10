import type { Terminal } from "@xterm/xterm";
import { describe, expect, it } from "vitest";
import { dimensionsAreCurrent, fitCell, pinCellAdvance, snapAdvance } from "./cellAdvance";

/** The shape of xterm's measuring service that the pin relies on. */
function fakeTerm(advance: number, dpr: number) {
  const strategy = { measure: () => ({ width: advance, height: 16 }) };
  const service = {
    width: 0,
    height: 0,
    fired: 0,
    _measureStrategy: strategy,
    measure() {
      const result = this._measureStrategy.measure();
      if (result.width === this.width && result.height === this.height) return;
      this.width = result.width;
      this.height = result.height;
      this.fired += 1;
    },
  };
  const term = { _core: { _charSizeService: service, _coreBrowserService: { dpr } } };
  return { term: term as unknown as Terminal, service };
}

/** addon-webgl's own cut of the advance. */
const webglDeviceWidth = (cssWidth: number, dpr: number) => Math.floor(cssWidth * dpr);

describe("pinCellAdvance", () => {
  it("snaps the advance to the whole device pixels addon-webgl would use", () => {
    for (const dpr of [1, 1.25, 1.5, 2, 3]) {
      for (const advance of [7.2267, 7.8261, 8.4297, 9.0333, 9.6339, 7, 8.5]) {
        const snapped = snapAdvance(advance, dpr);
        expect(webglDeviceWidth(snapped, dpr), `advance ${advance} at ${dpr}`).toBe(
          Math.floor(advance * dpr + 1e-9),
        );
        expect(snapped * dpr - Math.floor(advance * dpr)).toBeLessThan(0.01);
      }
    }
  });

  it("leaves an unmeasurable advance alone", () => {
    expect(snapAdvance(0, 2)).toBe(0);
    expect(snapAdvance(7.5, 0)).toBe(7.5);
    expect(snapAdvance(0.3, 2)).toBe(0.3);
  });

  it("makes xterm's measured width the snapped one and re-measures once", () => {
    const { term, service } = fakeTerm(7.4178, 2);
    expect(pinCellAdvance(term)).toBe(true);
    expect(webglDeviceWidth(service.width, 2)).toBe(14);
    expect(service.width).toBeLessThan(7.01);
    const fired = service.fired;
    service.measure();
    expect(service.fired, "an unchanged measure is not a change").toBe(fired);
  });

  it("is idempotent", () => {
    const { term, service } = fakeTerm(8.43, 1);
    pinCellAdvance(term);
    pinCellAdvance(term);
    expect(service.width).toBeCloseTo(8.001, 3);
  });

  it("follows a change of pixel ratio on the next measure, both ways", () => {
    const { term, service } = fakeTerm(7.8266, 1);
    pinCellAdvance(term);
    expect(webglDeviceWidth(service.width, 1)).toBe(7);
    const browser = (term as unknown as { _core: { _coreBrowserService: { dpr: number } } })._core
      ._coreBrowserService;
    browser.dpr = 2;
    service.measure();
    expect(webglDeviceWidth(service.width, 2), "a pin that kept the old ratio would give 14").toBe(
      15,
    );
    browser.dpr = 1;
    service.measure();
    expect(webglDeviceWidth(service.width, 1)).toBe(7);
  });

  it("declines when xterm no longer has the seam", () => {
    expect(pinCellAdvance({} as Terminal)).toBe(false);
    expect(
      pinCellAdvance({ _core: { _charSizeService: { measure() {} } } } as unknown as Terminal),
    ).toBe(false);
  });
});

/** What xterm's two renderers report for the same pinned cell: WebGL's CSS cell is device/dpr, the DOM renderer's is rounded over the whole canvas. */
function dims(
  renderer: "webgl" | "dom",
  deviceWidth: number,
  deviceHeight: number,
  dpr: number,
  cols: number,
  rows: number,
) {
  const guard = renderer === "dom" ? 1e-3 : 0;
  const width =
    renderer === "dom"
      ? Math.round(((deviceWidth + guard) * cols) / dpr) / cols
      : deviceWidth / dpr;
  const height =
    renderer === "dom" ? Math.round((deviceHeight * rows) / dpr) / rows : deviceHeight / dpr;
  const device = { width: (deviceWidth + guard) * cols, height: deviceHeight * rows };
  const cssCanvas = { width: width * cols, height: height * rows };
  return {
    device: { cell: { width: deviceWidth + guard, height: deviceHeight }, canvas: device },
    css: { cell: { width, height }, canvas: cssCanvas },
  };
}

describe("dimensionsAreCurrent", () => {
  it("accepts dimensions cut at the live ratio, under either renderer and any grid", () => {
    for (const renderer of ["webgl", "dom"] as const) {
      for (const [cols, rows] of [
        [2, 1],
        [61, 13],
        [200, 60],
      ]) {
        expect(
          dimensionsAreCurrent(dims(renderer, 19, 33, 2, cols, rows), 2),
          `${renderer} ${cols}x${rows}`,
        ).toBe(true);
        expect(
          dimensionsAreCurrent(dims(renderer, 14, 30, 1, cols, rows), 1),
          `${renderer} ${cols}x${rows}`,
        ).toBe(true);
      }
    }
  });

  it("refuses dimensions from the old display after the ratio moved", () => {
    expect(dimensionsAreCurrent(dims("webgl", 15, 34, 2, 144, 35), 1)).toBe(false);
    expect(dimensionsAreCurrent(dims("dom", 7, 17, 1, 144, 35), 2)).toBe(false);
    expect(dimensionsAreCurrent(dims("webgl", 14, 30, 1, 80, 24), 1.25)).toBe(false);
  });

  it("cannot judge dimensions without a canvas, and takes them as current", () => {
    expect(dimensionsAreCurrent({ css: { cell: { width: 7, height: 15 } } }, 2)).toBe(true);
  });
});

describe("fitCell", () => {
  it("is the device cell over the pixel ratio, whatever grid the renderer holds", () => {
    // Font 16 at pixel ratio 2: a 19 device pixel cell. The DOM renderer's own CSS cell moves with the column
    // count (9.5082 at 61 columns), and so does the column count it fits.
    for (const cols of [58, 59, 60, 61, 62]) {
      for (const rows of [11, 12, 13]) {
        const dom = fitCell(dims("dom", 19, 33, 2, cols, rows), 2);
        const gl = fitCell(dims("webgl", 19, 33, 2, cols, rows), 2);
        expect(dom, `${cols}x${rows}`).toEqual(gl);
        expect(gl).toEqual({ width: 9.5, height: 16.5 });
      }
    }
  });

  it("cuts one grid from a whole-pixel box under both renderers, at ratios where the DOM rounding moves it (125% and 250% displays)", () => {
    // FitAddon floors the box to whole pixels, so a renderer swap under an unchanged box cannot tell the cells apart at
    // every ratio, but WIDENING a held DOM grid can: at ratio 2 and a 19 device pixel cell, 139 held columns give a CSS
    // cell of 9.5036, and a 1330 px box holds 139 by that cell and 140 by the device cell. The terminal harness reaches
    // that in WebKit (ratio 2, "a DOM terminal holding a grid and widened 1 px at a time"); at ratio 1 (Chrome) the two
    // cells are equal and it cannot. This test covers the fractional ratios: a 11 device pixel cell in a 343 px box holds
    // 38 columns by the device cell and 39 by the DOM renderer's CSS cell at 1.25 and 2.5. The grid is fitted from the grid
    // held, as a fit after a renderer swap or a widening does.
    const fitted = (
      renderer: "webgl" | "dom",
      cell: number,
      dpr: number,
      box: number,
      held: number,
      cssCell: boolean,
    ) => {
      const d = dims(renderer, cell, 33, dpr, held, 13);
      return Math.floor(box / (cssCell ? d.css.cell.width : fitCell(d, dpr).width));
    };
    expect(
      fitted("dom", 11, 1.25, 343, 38, true),
      "the CSS cell of the DOM renderer moves the grid",
    ).toBe(39);
    let checked = 0;
    for (const dpr of [1.25, 2.5]) {
      for (let cell = 8; cell <= 40; cell++) {
        for (let box = 300; box <= 1500; box += 7) {
          const held = Math.floor((box * dpr) / cell);
          const gl = fitted("webgl", cell, dpr, box, held, false);
          expect(
            fitted("dom", cell, dpr, box, held, false),
            `dpr ${dpr} cell ${cell} box ${box}`,
          ).toBe(gl);
          checked++;
        }
      }
    }
    expect(checked).toBeGreaterThan(1000);
  });

  it("shows why the CSS cell cannot be used: it differs between renderers at an odd device width", () => {
    expect(dims("dom", 19, 33, 2, 61, 13).css.cell.width).not.toBe(
      dims("webgl", 19, 33, 2, 61, 13).css.cell.width,
    );
  });

  it("keeps the CSS cell of an unpinned DOM renderer (a fractional device width)", () => {
    const unpinned = {
      device: { cell: { width: 15.65, height: 33 } },
      css: { cell: { width: 7.83, height: 16.5 } },
    };
    expect(fitCell(unpinned, 2)).toEqual({ width: 7.83, height: 16.5 });
  });

  it("falls back to the CSS cell with no device cell or no pixel ratio", () => {
    const css = { cell: { width: 7, height: 15 } };
    expect(fitCell({ css }, 2)).toEqual({ width: 7, height: 15 });
    expect(fitCell({ css, device: { cell: { width: 14, height: 30 } } }, 0)).toEqual({
      width: 7,
      height: 15,
    });
  });
});
