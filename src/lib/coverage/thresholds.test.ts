import { describe, expect, it } from "vitest";
import {
  DEFAULT_COVERAGE_PASS_THRESHOLD,
  DEFAULT_COVERAGE_WARN_THRESHOLD,
  clampCoverageThreshold,
  normalizeCoverageThresholds,
  resolveCoverageThresholds,
} from "./thresholds";

describe("coverage thresholds helpers", () => {
  it("clamps numeric values to [0, 100] and falls back for non-finite inputs", () => {
    expect(clampCoverageThreshold(85, 80)).toBe(85);
    expect(clampCoverageThreshold(-10, 80)).toBe(0);
    expect(clampCoverageThreshold(125, 80)).toBe(100);
    expect(clampCoverageThreshold(Number.NaN, 80)).toBe(80);
    expect(clampCoverageThreshold(Number.POSITIVE_INFINITY, 50)).toBe(50);
    expect(clampCoverageThreshold("90", 80)).toBe(80);
    expect(clampCoverageThreshold(undefined, 80)).toBe(80);
  });

  it("normalizes pass/warn pairs so warn never exceeds pass", () => {
    expect(normalizeCoverageThresholds()).toEqual({
      pass: DEFAULT_COVERAGE_PASS_THRESHOLD,
      warn: DEFAULT_COVERAGE_WARN_THRESHOLD,
    });
    expect(normalizeCoverageThresholds({ pass: 90, warn: 60 })).toEqual({ pass: 90, warn: 60 });
    expect(normalizeCoverageThresholds({ pass: 40, warn: 75 })).toEqual({ pass: 40, warn: 40 });
    expect(normalizeCoverageThresholds({ pass: 140, warn: -5 })).toEqual({ pass: 100, warn: 0 });
  });

  it("resolves per-repository overrides by normalized path and falls back to workspace defaults", () => {
    const prefs = {
      coveragePassThreshold: 85,
      coverageWarnThreshold: 60,
      coverageRepoThresholds: {
        "/repos/strict": { pass: 95, warn: 80 },
      },
    };

    expect(resolveCoverageThresholds(prefs, "/repos/strict/")).toEqual({
      thresholds: { pass: 95, warn: 80 },
      isOverride: true,
    });
    expect(resolveCoverageThresholds(prefs, "/repos/other")).toEqual({
      thresholds: { pass: 85, warn: 60 },
      isOverride: false,
    });
    expect(resolveCoverageThresholds(prefs, null)).toEqual({
      thresholds: { pass: 85, warn: 60 },
      isOverride: false,
    });
  });
});
