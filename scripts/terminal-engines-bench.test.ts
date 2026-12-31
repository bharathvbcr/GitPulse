// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  buildJsonReport,
  busyFrames,
  busyLoad,
  compare,
  controlFrameNoiseFloor,
  longestStill,
  parseArgs,
} from "./terminal-engines-bench.mjs";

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

  it("parses --json CLI arguments and computes control-frame noise floor metrics", () => {
    expect(parseArgs(["both", "5", "--json", "/tmp/parity.json"])).toEqual({
      which: "both",
      rounds: 5,
      jsonPath: "/tmp/parity.json",
    });
    expect(parseArgs(["webkit", "3"])).toEqual({ which: "webkit", rounds: 3, jsonPath: null });
    expect(() => parseArgs(["invalid", "3"])).toThrow(/usage:/);

    const even = Array.from({ length: 100 }, () => 16.7);
    expect(controlFrameNoiseFloor([control([...even.slice(1), 33.4])])).toEqual({
      frames: 100,
      usual_ms: 16.7,
      late_frames: 1,
      late_ratio: 0.01,
    });
    expect(controlFrameNoiseFloor([typing("rust", 0, [1])])).toBeNull();

    const report = buildJsonReport({
      rounds: 3,
      load1Before: 0.5,
      load1After: 0.6,
      cpuModel: "Test CPU",
      cpuCount: 8,
      runnerClass: "dedicated-macos-aarch64",
      osName: "macos",
      archName: "aarch64",
      tables: [
        {
          engine: "chrome",
          table: compare([typing("webgl", 0, [10]), typing("rust", 0, [8])]),
          noiseFloor: { frames: 100, usual_ms: 16.7, late_frames: 0, late_ratio: 0 },
        },
      ],
    });
    expect(report.schema).toBe(1);
    expect(report.engines.chrome.noise_floor.usual_ms).toBe(16.7);
    expect(report.engines.chrome.rows[0].name).toBe("echo median, quiet");
  });
});
