import { describe, it, expect } from "vitest";
import {
  coverageBarColor,
  coverageHitClass,
  formatArtifactAge,
  formatCoveragePercent,
  summarizeReportAge,
} from "./format";
import type { CoverageArtifact } from "./types";

describe("coverage format helpers", () => {
  it("maps percentages onto traffic-light colors", () => {
    expect(coverageBarColor(80)).toBe("#34d399");
    expect(coverageBarColor(50)).toBe("#fbbf24");
    expect(coverageBarColor(49.9)).toBe("#f87171");
  });

  it("classifies line hits for the blame gutter", () => {
    expect(coverageHitClass(undefined)).toBe("");
    expect(coverageHitClass(3)).toBe("bg-ok/15");
    expect(coverageHitClass(0)).toBe("bg-danger/20");
  });

  it("formats finite percentages and treats NaN as zero", () => {
    expect(formatCoveragePercent(66.66)).toBe("66.7%");
    expect(formatCoveragePercent(Number.NaN)).toBe("0.0%");
  });

  it("treats non-finite and negative percentages as zero for bar colors", () => {
    expect(coverageBarColor(Number.NaN)).toBe("#f87171");
    expect(coverageBarColor(Number.POSITIVE_INFINITY)).toBe("#f87171");
    expect(coverageBarColor(Number.NEGATIVE_INFINITY)).toBe("#f87171");
    expect(coverageBarColor(-12)).toBe("#f87171");
  });

  it("still colors finite out-of-range high percentages green", () => {
    expect(coverageBarColor(120)).toBe("#34d399");
  });

  it("classifies non-finite and negative hit counts as unknown", () => {
    expect(coverageHitClass(Number.NaN)).toBe("");
    expect(coverageHitClass(Number.POSITIVE_INFINITY)).toBe("");
    expect(coverageHitClass(Number.NEGATIVE_INFINITY)).toBe("");
    expect(coverageHitClass(-1)).toBe("");
  });

  it("never formats negative percentages", () => {
    expect(formatCoveragePercent(-5)).toBe("0.0%");
    expect(formatCoveragePercent(-0.01)).toBe("0.0%");
  });

  it("formats non-finite percentages as zero", () => {
    expect(formatCoveragePercent(Number.POSITIVE_INFINITY)).toBe("0.0%");
    expect(formatCoveragePercent(Number.NEGATIVE_INFINITY)).toBe("0.0%");
  });

  it("renders finite above-hundred percentages as-is", () => {
    expect(formatCoveragePercent(105.42)).toBe("105.4%");
  });

  it("evaluates coverageBarColor against custom pass and warn gate thresholds", () => {
    // Numeric pass threshold (90% -> warn at 60%)
    expect(coverageBarColor(90, 90)).toBe("#34d399");
    expect(coverageBarColor(88.2, 90)).toBe("#fbbf24");
    expect(coverageBarColor(59.9, 90)).toBe("#f87171");
    // Explicit pass + warn object
    expect(coverageBarColor(81.3, { pass: 80, warn: 60 })).toBe("#34d399");
    expect(coverageBarColor(65, { pass: 80, warn: 60 })).toBe("#fbbf24");
    expect(coverageBarColor(55, { pass: 80, warn: 60 })).toBe("#f87171");
  });

  it("renders muted dashed-border classes for stale gutter rows", () => {
    expect(coverageHitClass(2, true)).toBe("bg-ok/8 border-l-2 border-dashed border-warn/60");
    expect(coverageHitClass(0, true)).toBe("bg-danger/10 border-l-2 border-dashed border-warn/60");
    expect(coverageHitClass(undefined, true)).toBe("");
  });

  it("formats artifact modification timestamps and summarizes report ages", () => {
    const now = 1_700_003_600_000;
    expect(formatArtifactAge(now - 5 * 60_000, now)).toBe("5m ago");
    expect(formatArtifactAge(now - 10_000, now)).toBe("just now");
    expect(formatArtifactAge(null, now)).toBeNull();
    expect(formatArtifactAge(0, now)).toBeNull();
    expect(formatArtifactAge(Number.NaN, now)).toBeNull();

    const makeArtifact = (
      skipped: boolean,
      modified_at_ms?: number | null,
    ): CoverageArtifact => ({
      path: "coverage/lcov.info",
      format: "lcov",
      family: "javascript",
      skipped,
      totals: { lines_found: 10, lines_hit: 8, percentage: 80 },
      modified_at_ms,
    });

    // Empty or all-skipped returns null.
    expect(summarizeReportAge([], now)).toBeNull();
    expect(summarizeReportAge([makeArtifact(true, now - 60_000)], now)).toBeNull();

    // Parsed artifact without timestamp falls back gracefully.
    expect(summarizeReportAge([makeArtifact(false, null)], now)?.label).toBe(
      "Report age unavailable",
    );

    // Single parsed artifact shows relative age.
    expect(summarizeReportAge([makeArtifact(false, now - 5 * 60_000)], now)?.label).toBe(
      "Report 5m ago",
    );

    // Multiple parsed artifacts with distinct ages show newest – oldest range.
    expect(
      summarizeReportAge(
        [makeArtifact(false, now - 5 * 60_000), makeArtifact(false, now - 2 * 3_600_000)],
        now,
      )?.label,
    ).toBe("Reports 5m ago – 2h ago");
  });
});
