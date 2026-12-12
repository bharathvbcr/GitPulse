import { describe, expect, it } from "vitest";
import {
  hasPrDiffStats,
  PR_PREVIEW_MAX_LABELS,
  prCheckRollupCounts,
  reviewDecisionDisplay,
  slicePreviewLabels,
} from "./prPreview";

describe("hasPrDiffStats", () => {
  it("returns false when all diff stats are absent", () => {
    expect(hasPrDiffStats({})).toBe(false);
  });

  it("treats explicit zero values as present", () => {
    expect(hasPrDiffStats({ additions: 0, deletions: 0, changed_files: 0 })).toBe(true);
    expect(hasPrDiffStats({ changed_files: 1 })).toBe(true);
  });
});

describe("reviewDecisionDisplay", () => {
  it("maps GitHub review decisions to readable labels and tones", () => {
    expect(reviewDecisionDisplay("APPROVED")).toEqual({ label: "Approved", tone: "ok" });
    expect(reviewDecisionDisplay("CHANGES_REQUESTED")).toEqual({
      label: "Changes requested",
      tone: "danger",
    });
    expect(reviewDecisionDisplay("REVIEW_REQUIRED")).toEqual({
      label: "Review required",
      tone: "warn",
    });
    expect(reviewDecisionDisplay("")).toBeNull();
    expect(reviewDecisionDisplay(undefined)).toBeNull();
  });
});

describe("slicePreviewLabels", () => {
  it("caps visible labels at 4 and reports overflow", () => {
    expect(PR_PREVIEW_MAX_LABELS).toBe(4);
    expect(slicePreviewLabels(["a", "b", "c", "d", "e", "f"])).toEqual({
      visible: ["a", "b", "c", "d"],
      overflow: 2,
    });
    expect(slicePreviewLabels(["", "  ", "bug"])).toEqual({
      visible: ["bug"],
      overflow: 0,
    });
    expect(slicePreviewLabels(undefined)).toEqual({ visible: [], overflow: 0 });
  });
});

describe("prCheckRollupCounts", () => {
  it("returns null when no rollup counts were provided", () => {
    expect(prCheckRollupCounts({})).toBeNull();
  });

  it("summarizes passed, failed, pending and total counts", () => {
    expect(
      prCheckRollupCounts({ checks_passed: 4, checks_failed: 1, checks_pending: 2 }),
    ).toEqual({
      passed: 4,
      failed: 1,
      pending: 2,
      total: 7,
    });
    expect(
      prCheckRollupCounts({ checks_passed: 0, checks_failed: 0, checks_pending: 0 }),
    ).toEqual({
      passed: 0,
      failed: 0,
      pending: 0,
      total: 0,
    });
  });
});
