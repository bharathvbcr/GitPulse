import { describe, expect, it } from "vitest";
import { validateReport } from "./bench-compare.mjs";
import { buildStartupReport, parseArgs, summarizeNs } from "./bench-startup.mjs";

describe("bench-startup", () => {
  it("computes min, p50, p95, max, and spread_ns accurately", () => {
    const s = summarizeNs([30_000_000, 10_000_000, 20_000_000, 40_000_000, 50_000_000]);
    expect(s.n).toBe(5);
    expect(s.min_ns).toBe(10_000_000);
    expect(s.p50_ns).toBe(30_000_000);
    expect(s.p95_ns).toBe(50_000_000);
    expect(s.max_ns).toBe(50_000_000);
    expect(s.spread_ns).toBe(40_000_000);
  });

  it("emits a valid schema-1 report with interleaved A/B, spread, and noise floor", () => {
    const report = buildStartupReport({
      mode: "smoke",
      smoke: true,
      coldNs: [25_000_000, 28_000_000, 31_000_000],
      warmNs: [15_000_000, 17_000_000, 19_000_000],
      nullANs: [5_000_000, 5_100_000, 5_200_000],
      nullBNs: [5_050_000, 5_150_000, 5_250_000],
      wallSeconds: 0.42,
      binary: "/tmp/waylode",
    });

    expect(() => validateReport(report, "startup_time.json")).not.toThrow();
    expect(report.schema).toBe(1);
    expect(report.methodology.interleaved_ab).toBe(true);
    expect(report.methodology.noise_floor_ns).toBe(50_000);
    expect(report.methodology.min_delta_ns).toBe(10_000_000);
    expect(report.methodology.warm_speedup_pct).toBe(40);
    expect(report.rows["startup cold"].spread_ns).toBe(6_000_000);
    expect(report.rows["startup warm"].metrics.noise_floor_ns).toBe(50_000);
    expect(report.rows["startup warm"].metrics.min_delta_ns).toBe(10_000_000);
    expect(report.rows["startup warm"].metrics.warm_speedup_pct).toBe(40);
  });

  it("parses --smoke and --mode flags", () => {
    const opts = parseArgs(["--smoke", "--mode", "smoke"]);
    expect(opts.smoke).toBe(true);
    expect(opts.rounds).toBe(3);
    expect(opts.mode).toBe("smoke");
  });
});
