// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  buildInterleavedSchedule,
  formatMarkdown,
  runBenchmark,
  summarize,
} from "./bench-watcher-idle-ab.mjs";
import { wallClockBudget } from "../src/lib/testing/wallClock";

describe("bench-watcher-idle-ab", () => {
  it("builds a counterbalanced AB / BA interleaved schedule", () => {
    const schedule = buildInterleavedSchedule(4);
    expect(schedule).toEqual([
      { pair: 1, order: ["baseline", "treatment"] },
      { pair: 2, order: ["treatment", "baseline"] },
      { pair: 3, order: ["baseline", "treatment"] },
      { pair: 4, order: ["treatment", "baseline"] },
    ]);
  });

  it("computes min, median, IQR spread, p95, and max", () => {
    const stats = summarize([10, 2, 8, 4, 6]);
    expect(stats.n).toBe(5);
    expect(stats.min).toBe(2);
    expect(stats.median).toBe(6);
    expect(stats.iqr).toBe(4);
    expect(stats.max).toBe(10);
  });

  it("reports reduced idle wakeups, 1 multiplexed stream, and 0 Linux descriptor leak", async () => {
    const report = await runBenchmark({ runs: 3, windowMs: 120, runRustProbes: false });
    expect(report.noiseFloor.absPairDeltaMs.n).toBe(3);
    expect(report.idleWakeupsPerMin.reliefWatchdog.treatment.max).toBe(0);
    expect(report.idleWakeupsPerMin.reliefWatchdog.baseline.min).toBeGreaterThan(0);
    expect(report.idleWakeupsPerMin.sysloadVisibleIdle.treatment.median).toBeLessThan(
      report.idleWakeupsPerMin.sysloadVisibleIdle.baseline.median,
    );
    expect(report.idleWakeupsPerMin.hiddenTerminalPeersPerPanel.treatment.max).toBe(0);
    expect(report.watcherFleet50Worktrees32Tabs.baseline.totalNativeStreams).toBe(32);
    expect(report.watcherFleet50Worktrees32Tabs.baseline.scanStreamCap).toBe(0);
    expect(report.watcherFleet50Worktrees32Tabs.baseline.inotifyDegraded).toBe(true);
    expect(report.watcherFleet50Worktrees32Tabs.treatment.totalNativeStreams).toBe(1);
    expect(report.watcherFleet50Worktrees32Tabs.treatment.scanStreamCap).toBe(31);
    expect(report.watcherFleet50Worktrees32Tabs.treatment.vouchedScanWorktrees).toBe(50);
    expect(report.watcherFleet50Worktrees32Tabs.treatment.linuxDescriptorsUsedAfterChurn).toBe(0);
    expect(report.watcherFleet50Worktrees32Tabs.treatment.inotifyDegraded).toBe(false);

    const md = formatMarkdown(report);
    expect(md).toContain("Noise floor");
    expect(md).toContain("50-Worktree + 32-Tab");
  }, wallClockBudget(30_000));
});
