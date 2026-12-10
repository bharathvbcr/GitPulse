import { describe, expect, it } from "vitest";
import {
  DEFAULT_RATES,
  DEFAULT_SIZES,
  computeStats,
  parseArg,
  recommendCrossover,
  renderReport,
} from "./j2-channel-bench.mjs";

describe("j2-channel-bench", () => {
  it("covers the required frame sizes and interactive/burst rates", () => {
    expect(DEFAULT_SIZES).toEqual([64, 256, 512, 1024, 4096]);
    expect(DEFAULT_RATES.map((r) => r.name)).toEqual(["interactive", "burst"]);
  });

  it("computes min, p50, p99, max, and mean", () => {
    const stats = computeStats([10, 50, 20, 40, 30]);
    expect(stats.n).toBe(5);
    expect(stats.min).toBe(10);
    expect(stats.p50).toBe(30);
    expect(stats.max).toBe(50);
    expect(stats.mean).toBe(30);
  });

  it("recommends the crossover threshold where fetch beats or ties eval", () => {
    expect(
      recommendCrossover([
        { size: 64, evalP50: 12, fetchP50: 25 },
        { size: 256, evalP50: 18, fetchP50: 26 },
        { size: 512, evalP50: 32, fetchP50: 28 },
        { size: 1024, evalP50: 60, fetchP50: 30 },
      ]),
    ).toBe(512);

    expect(
      recommendCrossover([
        { size: 64, evalP50: 30, fetchP50: 20 },
        { size: 256, evalP50: 40, fetchP50: 22 },
      ]),
    ).toBe(64);
  });

  it("parses CLI flags and renders a structured benchmark report", () => {
    expect(parseArg(["node", "s", "--engine", "chrome"], "engine", "wkwebview")).toBe("chrome");
    expect(parseArg(["node", "s"], "engine", "wkwebview")).toBe("wkwebview");

    const report = renderReport({
      engine: "wkwebview",
      platform: "darwin 24.0.0 (arm64)",
      cpu: "Apple M-series",
      loadavg: [1.0, 1.1, 1.2],
      frames: 10,
      sets: 1,
      command: "node scripts/j2-channel-bench.mjs",
      blocks: [
        {
          size: 64,
          rate: "interactive",
          fps: 60,
          set: 0,
          arm: "eval",
          frames: 10,
          wallUsPerFrame: 20,
          jsUs: [15, 16, 17],
        },
        {
          size: 64,
          rate: "interactive",
          fps: 60,
          set: 0,
          arm: "fetch",
          frames: 10,
          wallUsPerFrame: 35,
          jsUs: [30, 31, 32],
        },
      ],
    });
    expect(report).toContain("engine: wkwebview");
    expect(report).toContain("## Rate: interactive (60 fps)");
    expect(report).toContain("| 64 | 16.0 | 17.0 | 31.0 | 32.0 | eval |");
    expect(report).toContain("recommended_crossover_interactive_bytes: 64");
  });
});
