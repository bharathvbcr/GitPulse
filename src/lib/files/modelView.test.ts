// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { boundsOf, rotationOf, turned, zoomed } from "./modelView";

/** `rotation` applied to a point, as the shader does it. */
function apply(m: Float32Array, [x, y, z]: number[]): number[] {
  return [0, 1, 2].map((row) => m[row] * x + m[3 + row] * y + m[6 + row] * z);
}
const close = (got: number[], want: number[]) =>
  got.forEach((value, i) => expect(value).toBeCloseTo(want[i], 5));

describe("the model camera", () => {
  it("shows a Y-up model upright and a Z-up model standing the same way", () => {
    const front = { yaw: 0, pitch: 0, zoom: 1 };
    close(apply(rotationOf(front, false), [1, 2, 3]), [1, 2, 3]);
    // Z is up on the screen, and what was forward along Y points away.
    close(apply(rotationOf(front, true), [0, 0, 1]), [0, 1, 0]);
    close(apply(rotationOf(front, true), [0, 1, 0]), [0, 0, -1]);
  });

  it("rotates without mirroring or stretching", () => {
    for (const zUp of [false, true]) {
      const m = rotationOf({ yaw: 0.7, pitch: 0.4, zoom: 1 }, zUp);
      const [a, b, c] = [m.slice(0, 3), m.slice(3, 6), m.slice(6, 9)];
      const cross = [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
      close(cross, [...c]);
      expect(Math.hypot(...a)).toBeCloseTo(1, 5);
    }
  });

  it("looks down on the model when pitched up", () => {
    const [, y, z] = apply(rotationOf({ yaw: 0, pitch: Math.PI / 2, zoom: 1 }, false), [0, 1, 0]);
    expect(z).toBeCloseTo(1, 5);
    expect(y).toBeCloseTo(0, 5);
  });

  it("stops at the poles and at the zoom limits", () => {
    const start = { yaw: 0, pitch: 0, zoom: 1 };
    expect(turned(start, 0, 99).pitch).toBeCloseTo(Math.PI / 2);
    expect(turned(start, 0, -99).pitch).toBeCloseTo(-Math.PI / 2);
    expect(zoomed(start, 1e9).zoom).toBe(12);
    expect(zoomed(start, 1e-9).zoom).toBe(0.25);
  });
});

describe("boundsOf", () => {
  it("finds the middle and the size, and survives a model with none", () => {
    expect(boundsOf(new Float32Array([0, 0, 0, 4, 2, 4]))).toEqual({ center: [2, 1, 2], radius: 3 });
    expect(boundsOf(new Float32Array([5, 5, 5])).radius).toBe(1);
    expect(boundsOf(new Float32Array()).radius).toBe(1);
  });
});
