// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { changedSamples, MIN_CHANGED, parseArgs, schedule, startupTimes } from "./bench-head-to-head.mjs";

describe("bench-head-to-head", () => {
  it("runs every app once a round and gives each a turn at going first", () => {
    const rounds = schedule(["a", "b", "c"], 3);
    for (const round of rounds) expect([...round].sort()).toEqual(["a", "b", "c"]);
    expect(rounds.map((r) => r[0])).toEqual(["a", "b", "c"]);
  });

  it("times startup from the first and last real change, ignoring a blinking caret", () => {
    const times = startupTimes([
      { at: 5, changed: MIN_CHANGED - 1 },
      { at: 40, changed: 5000 },
      { at: 300, changed: MIN_CHANGED },
      { at: 900, changed: 2 },
    ]);
    expect(times).toEqual({ firstWindowMs: 40, settledMs: 300 });
  });

  it("reports an app that drew nothing as no result, not as instant", () => {
    expect(startupTimes([])).toBeNull();
    expect(startupTimes([{ at: 5, changed: 1 }])).toBeNull();
  });

  it("counts samples that differ", () => {
    expect(changedSamples(Uint32Array.of(1, 2, 3), Uint32Array.of(1, 5, 6))).toBe(2);
  });

  it("refuses bad arguments", () => {
    const base = ["--config", "c", "--json", "j"];
    expect(parseArgs(base).rounds).toBe(5);
    expect(() => parseArgs(["--json", "j"])).toThrow("required");
    expect(() => parseArgs([...base, "--rounds", "0"])).toThrow("above 0");
    expect(() => parseArgs([...base, "--round", "3"])).toThrow("unknown argument");
    expect(() => parseArgs([...base, "--shots"])).toThrow("requires a value");
  });
});
