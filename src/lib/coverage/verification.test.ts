import { describe, expect, it } from "vitest";
import {
  computeCoverageVerificationDelta,
  computeMetricDelta,
  formatBeforeAfterRange,
  formatDeltaCompact,
  formatSignedLineDelta,
  formatSignedPercentDelta,
} from "./verification";
import type { CoverageReport, FileCoverageSummary } from "./types";

function makeFile(overrides: Partial<FileCoverageSummary> = {}): FileCoverageSummary {
  return {
    path: "src/example.ts",
    language: "TypeScript",
    color_hex: "#3178c6",
    lines_found: 10,
    lines_hit: 7,
    percentage: 70,
    ...overrides,
  };
}

function makeReport(
  overall: { lines_found: number; lines_hit: number; percentage: number },
  files: FileCoverageSummary[] = [],
): CoverageReport {
  return {
    families: [],
    languages: [],
    artifacts: [],
    files,
    overall,
    truncated: false,
  };
}

describe("computeMetricDelta", () => {
  it("computes positive deltas from a measured baseline", () => {
    const delta = computeMetricDelta(
      { lines_found: 100, lines_hit: 60, percentage: 60 },
      { lines_found: 100, lines_hit: 75, percentage: 75 },
    );
    expect(delta.unchanged).toBe(false);
    expect(delta.percentageDelta).toBeCloseTo(15, 5);
    expect(delta.linesHitDelta).toBe(15);
    expect(formatDeltaCompact(delta)).toBe("+15.0% (+15 lines)");
    expect(formatBeforeAfterRange(delta)).toBe("60.0% → 75.0%");
  });

  it("handles unmeasured baseline to measured report", () => {
    const delta = computeMetricDelta(null, { lines_found: 16, lines_hit: 10, percentage: 62.5 });
    expect(delta.beforeMeasured).toBe(false);
    expect(delta.afterMeasured).toBe(true);
    expect(delta.unchanged).toBe(false);
    expect(formatDeltaCompact(delta)).toBe("+62.5% (+10 lines)");
    expect(formatBeforeAfterRange(delta)).toBe("Unmeasured → 62.5%");
  });

  it("marks identical totals as unchanged", () => {
    const delta = computeMetricDelta(
      { lines_found: 16, lines_hit: 10, percentage: 62.5 },
      { lines_found: 16, lines_hit: 10, percentage: 62.5 },
    );
    expect(delta.unchanged).toBe(true);
    expect(formatDeltaCompact(delta)).toBe("unchanged");
    expect(formatBeforeAfterRange(delta)).toBe("62.5%");
  });

  it("formats negative deltas and singular line counts cleanly", () => {
    expect(formatSignedPercentDelta(-3.24)).toBe("-3.2%");
    expect(formatSignedPercentDelta(-0.01)).toBe("0.0%");
    expect(formatSignedLineDelta(1)).toBe("+1 line");
    expect(formatSignedLineDelta(-1)).toBe("-1 line");
    expect(formatSignedLineDelta(0)).toBe("0 lines");
  });

  it("sanitizes hostile NaN and negative counts", () => {
    const delta = computeMetricDelta(
      { lines_found: -5, lines_hit: Number.NaN, percentage: Number.POSITIVE_INFINITY },
      { lines_found: 10, lines_hit: 20, percentage: 150 },
    );
    expect(delta.beforeMeasured).toBe(false);
    expect(delta.afterLinesHit).toBe(10);
    expect(delta.afterPercentage).toBe(100);
    expect(formatDeltaCompact(delta)).toBe("+100.0% (+10 lines)");
  });
});

describe("computeCoverageVerificationDelta", () => {
  it("computes overall and case-insensitive focused-file deltas", () => {
    const baseline = makeReport(
      { lines_found: 16, lines_hit: 10, percentage: 62.5 },
      [makeFile({ path: "src/Example.ts", lines_found: 10, lines_hit: 7, percentage: 70 })],
    );
    const current = makeReport(
      { lines_found: 16, lines_hit: 12, percentage: 75 },
      [makeFile({ path: "src/example.ts", lines_found: 10, lines_hit: 9, percentage: 90 })],
    );

    const delta = computeCoverageVerificationDelta(baseline, current, "SRC/EXAMPLE.TS");
    expect(delta.unchanged).toBe(false);
    expect(formatDeltaCompact(delta.overall)).toBe("+12.5% (+2 lines)");
    expect(delta.focusedFile).not.toBeNull();
    expect(delta.focusedFile?.path).toBe("src/example.ts");
    expect(formatDeltaCompact(delta.focusedFile!)).toBe("+20.0% (+2 lines)");
  });

  it("returns focusedFile null when no focused path is active or matched", () => {
    const baseline = makeReport({ lines_found: 10, lines_hit: 5, percentage: 50 });
    const current = makeReport({ lines_found: 10, lines_hit: 5, percentage: 50 });
    const delta = computeCoverageVerificationDelta(baseline, current, "src/missing.ts");
    expect(delta.focusedFile).toBeNull();
    expect(delta.unchanged).toBe(true);
  });
});
