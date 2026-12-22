// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { busyFrames, busyLoad, compare, longestStill } from "./terminal-engines-bench.mjs";

const control = (frameMs: number[]) => ({ kind: "control", round: 0, frameMs });
const typing = (renderer: string, round: number, delayMs: number[], stream = false) => ({ kind: "typing", renderer, round, delayMs, stream });

describe("the terminal engines' comparison", () => {
  it("refuses a loaded machine, by its cores", () => {
    expect(busyLoad(85, 18)).toMatch(/load is 85\.0 on 18 cores/);
    expect(busyLoad(9, 18)).toBeNull();
    expect(busyLoad(9, 8)).not.toBeNull();
  });

  it("refuses a run whose empty page lost frames, or that never looked", () => {
    const even = Array.from({ length: 100 }, () => 16.7);
    expect(busyFrames([control(even), control([...even.slice(1), 33.4])])).toBeNull();
    expect(busyFrames([control([...even, ...Array.from({ length: 10 }, () => 33.4)])])).toMatch(/10 of 110 frames/);
    expect(busyFrames([typing("rust", 0, [1])])).toMatch(/no control/);
  });

  it("finds the longest pause within a movement, not before it or after it", () => {
    const frameMs = Array.from({ length: 9 }, () => 10);
    expect(longestStill({ frameMs, shownPx: [0, 0, 0, 5, 9, 9, 9, 14, 14, 14] })).toBe(30);
    expect(longestStill({ frameMs, shownPx: [0, 0, 0, 0] })).toBe(0);
  });

  it("compares within a round, so a slow round does not pick the winner", () => {
    // The second round was slow for both: medians over all would say little, the pairs do.
    const rows = [typing("webgl", 0, [10]), typing("rust", 0, [8]), typing("rust", 1, [47]), typing("webgl", 1, [50]), typing("webgl", 2, [11]), typing("rust", 2, [12])];
    const [median] = compare(rows);
    expect(median).toMatchObject({ name: "echo median, quiet", unit: "ms", rounds: 3, better: 2, change: -2, low: -3, high: 1 });
    // A round only one engine finished says nothing about the other.
    expect(compare([typing("rust", 0, [1])])[0].rounds).toBe(0);
  });
});
