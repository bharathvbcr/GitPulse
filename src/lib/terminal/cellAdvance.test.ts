import type { Terminal } from "@xterm/xterm";
import { describe, expect, it } from "vitest";
import { pinCellAdvance, snapAdvance } from "./cellAdvance";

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
        expect(webglDeviceWidth(snapped, dpr), `advance ${advance} at ${dpr}`).toBe(Math.floor(advance * dpr + 1e-9));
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

  it("follows a change of pixel ratio on the next measure", () => {
    const { term, service } = fakeTerm(7.4178, 2);
    pinCellAdvance(term);
    (term as unknown as { _core: { _coreBrowserService: { dpr: number } } })._core._coreBrowserService.dpr = 1;
    service.measure();
    expect(webglDeviceWidth(service.width, 1)).toBe(7);
  });

  it("declines when xterm no longer has the seam", () => {
    expect(pinCellAdvance({} as Terminal)).toBe(false);
    expect(pinCellAdvance({ _core: { _charSizeService: { measure() {} } } } as unknown as Terminal)).toBe(false);
  });
});
