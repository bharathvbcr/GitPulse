import { describe, expect, it } from "vitest";
import {
  WATCH_POOL_CAP,
  buildThousandTabsReport,
  evaluateTabFalsification,
  summarizeSamplesNs,
} from "./bench-thousand-tabs.mjs";

describe("bench-thousand-tabs", () => {
  it("computes min, p50, p95, 95% CI, and paired noise-floor delta", () => {
    const samples = Array.from({ length: 25 }, (_, i) => 10_000_000 + (i % 5) * 200_000);
    const stats = summarizeSamplesNs(samples);
    expect(stats.n).toBe(25);
    expect(stats.min_ns).toBe(10_000_000);
    expect(stats.p50_ns).toBe(10_400_000);
    expect(stats.p95_ns).toBe(10_800_000);
    expect(stats.ci95_low_ns).toBeLessThanOrEqual(stats.p50_ns);
    expect(stats.ci95_high_ns).toBeGreaterThanOrEqual(stats.p50_ns);
    expect(stats.noise_floor_delta_ns).toBeGreaterThan(0);
  });

  it("passes bounded RSS and watch-pool cap <= 24, and flags violations transparently", () => {
    const clean = evaluateTabFalsification([
      { tabs: 24, activeWatchers: 24, rssMb: 148, tabSwitchP95Ms: 11.2 },
      { tabs: 100, activeWatchers: 24, rssMb: 164, tabSwitchP95Ms: 12.9 },
      { tabs: 500, activeWatchers: 24, rssMb: 212, tabSwitchP95Ms: 16.4 },
      { tabs: 1000, activeWatchers: 24, rssMb: 268, tabSwitchP95Ms: 21.4 },
    ]);
    expect(clean.passed).toBe(true);
    expect(clean.alerts).toEqual([]);

    const bad = evaluateTabFalsification([
      { tabs: 24, activeWatchers: 24, rssMb: 150, tabSwitchP95Ms: 12 },
      { tabs: 1000, activeWatchers: 30, rssMb: 2400, tabSwitchP95Ms: 320 },
    ]);
    expect(bad.passed).toBe(false);
    expect(bad.alerts.join("\n")).toContain(`activeWatchers=30 > ${WATCH_POOL_CAP}`);
    expect(bad.alerts.join("\n")).toContain("320.0 ms (> 250 ms threshold)");
    expect(bad.alerts.join("\n")).toContain("linear RSS growth detected");
  });

  it("emits a schema-1 report with quiet-host contamination metadata", () => {
    const report = buildThousandTabsReport({
      runnerClass: "macos-dedicated-aarch64",
      hostStart: {
        timestamp: "2026-12-14T00:00:00Z",
        platform: "darwin",
        arch: "arm64",
        osVersion: "27.0.1",
        osBuild: "27A340",
        cpuModel: "Apple Silicon",
        cpuCount: 18,
        totalMemBytes: 64 * 1024 ** 3,
        load1: 2.0,
        load5: 2.0,
        load15: 2.0,
        thermalThrottled: false,
        thermalDetail: "CPU_Speed_Limit=100",
        cpuSpeedLimit: 100,
      },
      hostEnd: {
        timestamp: "2026-12-14T00:05:00Z",
        platform: "darwin",
        arch: "arm64",
        osVersion: "27.0.1",
        osBuild: "27A340",
        cpuModel: "Apple Silicon",
        cpuCount: 18,
        totalMemBytes: 64 * 1024 ** 3,
        load1: 2.2,
        load5: 2.1,
        load15: 2.0,
        thermalThrottled: false,
        thermalDetail: "CPU_Speed_Limit=100",
        cpuSpeedLimit: 100,
      },
      startupHydrationNs: [620_000_000, 640_000_000, 660_000_000],
      checkpoints: [
        {
          tabs: 24,
          activeWatchers: 24,
          totalFds: 140,
          rssMb: 148,
          cpuWakeupsPerSec: 2.4,
          tabSwitchSamplesNs: Array.from({ length: 25 }, () => 8_000_000),
        },
        {
          tabs: 1000,
          activeWatchers: 24,
          totalFds: 154,
          rssMb: 268,
          cpuWakeupsPerSec: 2.8,
          tabSwitchSamplesNs: Array.from({ length: 25 }, () => 14_000_000),
        },
      ],
    });
    expect(report.schema).toBe(1);
    expect(report.bench).toBe("thousand_tabs");
    expect(report.contaminated).toBe(false);
    expect(report.rows["tab_switch 1000_tabs"].counters.active_watchers).toBe(24);
    expect(report.rows["tab_switch 1000_tabs"].metrics.rss_mb).toBe(268);
  });
});
