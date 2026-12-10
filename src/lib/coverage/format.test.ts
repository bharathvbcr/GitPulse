import { describe, it, expect } from "vitest";
import {
  coverageBarColor,
  coverageHitClass,
  formatArtifactAge,
  formatArtifactDroppedCounts,
  formatCoveragePercent,
  oldestArtifactModifiedAtMs,
} from "./format";
import type { CoverageArtifact } from "./types";

const makeArtifact = (over: Partial<CoverageArtifact> = {}): CoverageArtifact => ({
  path: "coverage/lcov.info",
  format: "lcov",
  family: "javascript",
  skipped: false,
  totals: { lines_found: 10, lines_hit: 8, percentage: 80 },
  ...over,
});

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

  it("picks the oldest non-skipped artifact timestamp and ignores skipped or invalid values", () => {
    const now = 1_700_000_000_000;
    expect(oldestArtifactModifiedAtMs(undefined)).toBeNull();
    expect(oldestArtifactModifiedAtMs([])).toBeNull();
    expect(oldestArtifactModifiedAtMs([makeArtifact({ skipped: true, modified_at_ms: now - 60_000 })])).toBeNull();
    expect(oldestArtifactModifiedAtMs([makeArtifact({ modified_at_ms: 0 }), makeArtifact({ modified_at_ms: -5 }), makeArtifact({ modified_at_ms: Number.NaN })])).toBeNull();
    expect(
      oldestArtifactModifiedAtMs([
        makeArtifact({ skipped: true, modified_at_ms: now - 900_000 }),
        makeArtifact({ modified_at_ms: now - 120_000 }),
        makeArtifact({ modified_at_ms: now - 300_000 }),
      ]),
    ).toBe(now - 300_000);
  });

  it("formats relative disk age from the oldest active artifact and falls back to unknown", () => {
    const now = 1_700_000_000_000;
    expect(formatArtifactAge([makeArtifact({ modified_at_ms: undefined })], now).label).toBe("Artifact age unknown");
    expect(formatArtifactAge([makeArtifact({ skipped: true, modified_at_ms: now - 240_000 })], now).label).toBe("Artifact age unknown");
    const age = formatArtifactAge(
      [
        makeArtifact({ modified_at_ms: now - 60_000 }),
        makeArtifact({ modified_at_ms: now - 240_000 }),
      ],
      now,
    );
    expect(age.label).toBe("Report updated 4m ago");
    expect(age.title).toContain("Oldest coverage artifact modified");
  });

  it("formats artifact dropped counts with proper singular and plural nouns", () => {
    expect(formatArtifactDroppedCounts(makeArtifact())).toEqual([]);
    expect(
      formatArtifactDroppedCounts(
        makeArtifact({ stale_files: 1, unresolved_files: 2, lines_past_eof: 1 }),
      ),
    ).toEqual(["1 stale file", "2 unresolved files", "1 line past end of file"]);
    expect(
      formatArtifactDroppedCounts(
        makeArtifact({ stale_files: 3, unresolved_files: 0, lines_past_eof: 4 }),
      ),
    ).toEqual(["3 stale files", "4 lines past end of file"]);
  });
});
