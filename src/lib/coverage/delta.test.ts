import { describe, expect, it } from "vitest";
import {
  computeCoverageDelta,
  formatLinesDelta,
  formatPercentDelta,
  reportsHaveDifferentCoverage,
} from "./delta";
import type { CoverageReport, FileCoverageSummary } from "./types";

function makeFile(overrides: Partial<FileCoverageSummary> = {}): FileCoverageSummary {
  return {
    path: "src/app.ts",
    language: "TypeScript",
    color_hex: "#3178c6",
    lines_found: 100,
    lines_hit: 60,
    percentage: 60.0,
    ...overrides,
  };
}

function makeReport(overrides: Partial<CoverageReport> = {}): CoverageReport {
  return {
    families: [],
    languages: [],
    artifacts: [],
    files: [makeFile()],
    overall: { lines_found: 100, lines_hit: 60, percentage: 60.0 },
    truncated: false,
    limit_notices: [],
    go_modules: [],
    go_modules_partial: false,
    ...overrides,
  };
}

describe("computeCoverageDelta", () => {
  it("returns null when baseline or current report is missing", () => {
    const report = makeReport();
    expect(computeCoverageDelta(null, report)).toBeNull();
    expect(computeCoverageDelta(report, null)).toBeNull();
  });

  it("computes overall percentage and hit-line deltas and per-file deltas case-insensitively", () => {
    const baseline = makeReport({
      overall: { lines_found: 200, lines_hit: 120, percentage: 60.0 },
      files: [
        makeFile({ path: "src/A.ts", lines_found: 100, lines_hit: 50, percentage: 50.0 }),
        makeFile({ path: "src/B.ts", lines_found: 100, lines_hit: 70, percentage: 70.0 }),
      ],
    });
    const current = makeReport({
      overall: { lines_found: 210, lines_hit: 168, percentage: 80.0 },
      files: [
        makeFile({ path: "src/a.ts", lines_found: 100, lines_hit: 82, percentage: 82.0 }),
        makeFile({ path: "src/B.ts", lines_found: 100, lines_hit: 70, percentage: 70.0 }),
        makeFile({ path: "src/C.ts", lines_found: 10, lines_hit: 16, percentage: 100.0 }),
      ],
    });

    const delta = computeCoverageDelta(baseline, current);
    expect(delta).not.toBeNull();
    expect(delta?.overall.changed).toBe(true);
    expect(delta?.overall.percentageDelta).toBe(20.0);
    expect(delta?.overall.linesHitDelta).toBe(48);
    expect(delta?.overall.linesFoundDelta).toBe(10);
    expect(delta?.hasAnyChange).toBe(true);
    expect(delta?.changedFileCount).toBe(2);

    const fileA = delta?.files.get("src/a.ts");
    expect(fileA?.changed).toBe(true);
    expect(fileA?.percentageDelta).toBe(32.0);
    expect(fileA?.linesHitDelta).toBe(32);

    const fileB = delta?.files.get("src/b.ts");
    expect(fileB?.changed).toBe(false);
    expect(fileB?.percentageDelta).toBe(0);

    const fileC = delta?.files.get("src/c.ts");
    expect(fileC?.isNew).toBe(true);
    expect(fileC?.changed).toBe(true);
    expect(fileC?.percentageDelta).toBeNull();
  });

  it("reports no change when baseline and current reports have identical numbers", () => {
    const report = makeReport();
    const delta = computeCoverageDelta(report, makeReport());
    expect(delta?.overall.changed).toBe(false);
    expect(delta?.hasAnyChange).toBe(false);
    expect(reportsHaveDifferentCoverage(report, makeReport())).toBe(false);
  });

  it("returns null when the current report has no measured lines (unmeasured is not 0%)", () => {
    const baseline = makeReport({ overall: { lines_found: 100, lines_hit: 62, percentage: 62.0 } });
    const unmeasured = makeReport({ files: [], overall: { lines_found: 0, lines_hit: 0, percentage: 0 } });
    expect(computeCoverageDelta(baseline, unmeasured)).toBeNull();
  });

  it("formats percentage and line deltas with explicit signs", () => {
    expect(formatPercentDelta(3.24)).toBe("+3.2%");
    expect(formatPercentDelta(-1.5)).toBe("-1.5%");
    expect(formatPercentDelta(0)).toBe("0.0%");
    expect(formatLinesDelta(48)).toBe("+48 lines");
    expect(formatLinesDelta(1)).toBe("+1 line");
    expect(formatLinesDelta(-1)).toBe("-1 line");
    expect(formatLinesDelta(0)).toBe("0 lines");
  });
});
