// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { changedSamples, parseArgs, SAME_STATE, schedule, startupTimes, statusDelayMs, tiles, tilesIn } from "./bench-head-to-head.mjs";

describe("bench-head-to-head", () => {
  it("meets a ten-second poll at a different point in each of five rounds", () => {
    const delays = [0, 1, 2, 3, 4].map(statusDelayMs).sort((a, b) => a - b);
    const gaps = delays.map((d, i) => (delays[i + 1] ?? delays[0] + 10_000) - d);
    expect(Math.min(...gaps)).toBeGreaterThanOrEqual(500);
    expect(Math.max(...gaps)).toBeLessThanOrEqual(2_500);
  });

  it("runs every app once a round and gives each a turn at going first", () => {
    const rounds = schedule(["a", "b", "c"], 3);
    for (const round of rounds) expect([...round].sort()).toEqual(["a", "b", "c"]);
    expect(rounds.map((r) => r[0])).toEqual(["a", "b", "c"]);
  });

  const picture = (fill: number, ticks = 0) => Uint32Array.from({ length: 1000 }, (_, i) => (i < ticks ? 9999 : fill));

  it("does not take a still splash screen for a loaded window", () => {
    const states = [
      { at: 300, tiles: picture(1) }, // the splash, unchanged for eight seconds
      { at: 8300, tiles: picture(2) },
      { at: 9000, tiles: picture(3) },
    ];
    expect(startupTimes(states)).toEqual({ firstWindowMs: 300, readyMs: 9000 });
  });

  it("lets a gauge tick after the window is ready", () => {
    const states = [
      { at: 300, tiles: picture(1) },
      { at: 900, tiles: picture(3) },
      { at: 5000, tiles: picture(3, 1000 * SAME_STATE) },
    ];
    expect(startupTimes(states)?.readyMs).toBe(900);
  });

  it("reports an app that drew nothing as no result, not as instant", () => {
    expect(startupTimes([])).toBeNull();
  });

  it("sees one changed sample as one changed tile", () => {
    const a = new Uint32Array(480 * 300).fill(7);
    const b = a.slice();
    b[480 * 100 + 200] = 8;
    expect(changedSamples(tiles(a, 480), tiles(b, 480))).toBe(1);
    expect(tiles(a, 480)).toHaveLength(60 * 38);
  });

  it("picks only the tiles wholly inside a part of the window", () => {
    expect(tilesIn([0, 0, 48, 24])).toEqual([0, 1]);
    expect(tilesIn([10, 24, 62, 24])).toEqual([61, 62]);
    expect(tilesIn([0, 0, 23, 23])).toEqual([]);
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
