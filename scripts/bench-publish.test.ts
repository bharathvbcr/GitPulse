import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  checkBaselineContamination,
  extractPublishedMetrics,
  renderPerformanceMdBlock,
  renderWaylodeChartDataJs,
} from "./bench-publish.mjs";

const baselinePath = fileURLToPath(
  new URL("../src-tauri/benches/baselines/macos-dedicated-aarch64.json", import.meta.url),
);

describe("bench-publish", () => {
  const baseline = JSON.parse(readFileSync(baselinePath, "utf8"));

  it("accepts the committed quiet macos-dedicated-aarch64.json baseline", () => {
    const check = checkBaselineContamination(baseline);
    expect(check.contaminated).toBe(false);
    expect(check.reasons).toEqual([]);
  });

  it("refuses baselines marked contaminated or with load1_per_cpu >= 0.25", () => {
    const noisy = structuredClone(baseline);
    noisy.benches.graph_diff.load1_per_cpu = 0.31;
    const check = checkBaselineContamination(noisy);
    expect(check.contaminated).toBe(true);
    expect(check.reasons.join(" ")).toContain("load1_per_cpu=0.31");
  });

  it("does not double-count lane solve on top of graph assembly in published metrics", () => {
    const metrics = extractPublishedMetrics(baseline);
    expect(metrics.commitGraph.laneSolveInsideAssembleMs).toBeLessThan(metrics.commitGraph.assembleMs);
    const stageSum =
      metrics.commitGraph.gitWalkMs +
      metrics.commitGraph.assembleMs +
      metrics.commitGraph.serializeMs +
      metrics.commitGraph.decodeAndPaintMs;
    expect(stageSum).toBeCloseTo(metrics.commitGraph.endToEndColdMs, 0);
    expect(metrics.commitGraph.competitors.length).toBeGreaterThanOrEqual(2);
    expect(metrics.watchPool.checkpoints.map((c: any) => c.tabs)).toEqual([24, 100, 500, 1000]);
  });

  it("publishes true numbers transparently even when a falsification threshold is crossed", () => {
    const regressed = structuredClone(baseline);
    regressed.benches.e2e_graph_paint.rows["webview_open_to_paint cold_100k"].p50_ns = 1_850_000_000;
    const metrics = extractPublishedMetrics(regressed);
    expect(metrics.commitGraph.endToEndColdMs).toBe(1850);
    expect(metrics.falsificationAlerts.join(" ")).toContain("1850 ms > 1500 ms");
    const md = renderPerformanceMdBlock(metrics);
    expect(md).toContain("1850 ms");
    expect(md).toContain("Falsification alerts");
    const js = renderWaylodeChartDataJs(metrics);
    expect(js).toContain("1850");
  });
});
