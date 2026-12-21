import { describe, expect, it } from "vitest";
import { validateReport } from "./bench-compare.mjs";
import { attachFootprintMetrics, parseArgs } from "./bench-idle-soak.mjs";

const SAMPLE_FOOTPRINT_BEFORE = `
phys_footprint: 210.50 MB
phys_footprint_peak: 245.00 MB
  120.00 MB  10.00 MB  30.00 MB  42  WebKit Malloc
`;

const SAMPLE_FOOTPRINT_AFTER = `
phys_footprint: 140.25 MB
phys_footprint_peak: 245.00 MB
   45.00 MB  10.00 MB  15.00 MB  18  WebKit Malloc
`;

describe("bench-idle-soak", () => {
  it("attaches parsed footprint phys_footprint and WebKit Malloc metrics to schema-1 report", () => {
    const base = {
      schema: 1,
      bench: "idle_trim_soak",
      runner_class: "linux-x86_64",
      os: "linux",
      arch: "x86_64",
      cpu_count: 4,
      rows: {
        "noise_floor null A (idle window)": { n: 3, min_ns: 20_100_000, p50_ns: 20_200_000, p95_ns: 20_400_000, max_ns: 20_400_000, spread_ns: 300_000, counters: {}, metrics: {} },
        "noise_floor null B (idle window)": { n: 3, min_ns: 20_150_000, p50_ns: 20_250_000, p95_ns: 20_450_000, max_ns: 20_450_000, spread_ns: 300_000, counters: {}, metrics: {} },
        "pre_hibernation multi_tab_active": { n: 3, min_ns: 150_000_000, p50_ns: 151_000_000, p95_ns: 152_000_000, max_ns: 152_000_000, spread_ns: 2_000_000, counters: { tabs: 6 }, metrics: { rss_bytes: 100_000_000 } },
        "post_hibernation run_idle_trim": { n: 3, min_ns: 500_000, p50_ns: 600_000, p95_ns: 700_000, max_ns: 700_000, spread_ns: 200_000, counters: { tabs: 6, docs_vault_evicted: 6, os_allocator_trimmed: 1 }, metrics: { rss_after_bytes: 80_000_000 } },
      },
    };

    const merged = attachFootprintMetrics(base, SAMPLE_FOOTPRINT_BEFORE, SAMPLE_FOOTPRINT_AFTER);
    expect(() => validateReport(merged, "idle_soak.json")).not.toThrow();
    expect(merged.bench).toBe("idle_soak_hibernation");
    expect(merged.methodology.interleaved_ab).toBe(true);
    expect(merged.methodology.noise_floor_ns).toBe(50_000);
    expect(merged.methodology.footprint_parsed).toBe(true);
    expect(merged.rows["post_hibernation run_idle_trim"].metrics.phys_footprint_delta_bytes).toBeLessThan(0);
  });

  it("parses CLI flags including --live-footprint", () => {
    const opts = parseArgs(["--smoke", "--soak-ms", "200", "--live-footprint"]);
    expect(opts.smoke).toBe(true);
    expect(opts.soakMs).toBe(200);
    expect(opts.liveFootprint).toBe(true);
  });
});
