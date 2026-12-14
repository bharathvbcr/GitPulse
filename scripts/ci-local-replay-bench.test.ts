import { describe, expect, it } from "vitest";
import {
  DEFAULT_THRESHOLDS,
  evaluateReplayCalibration,
} from "./ci-local-replay-bench.mjs";

describe("ci-local git-replay calibration benchmark", () => {
  it("passes when escape <= 5%, fallback <= 30%, and wall-time savings >= 20%", () => {
    const report = evaluateReplayCalibration(
      [
        {
          name: "cobra",
          language: "go",
          replayed_commits: 20,
          fallback_count: 4,
          full_suite_failures: 20,
          escaped_defects: 1,
          scoped_wall_ms: 6000,
          full_wall_ms: 10000,
        },
      ],
      DEFAULT_THRESHOLDS,
    );
    expect(report.summary.passed).toBe(true);
    expect(report.summary.escape_rate).toBe(0.05);
    expect(report.summary.fallback_rate).toBe(0.2);
    expect(report.summary.wall_time_savings).toBe(0.4);
    expect(report.summary.failures).toEqual([]);
  });

  it("fails when defect escape exceeds 5%", () => {
    const report = evaluateReplayCalibration(
      [
        {
          name: "cobra",
          language: "go",
          replayed_commits: 10,
          fallback_count: 1,
          full_suite_failures: 10,
          escaped_defects: 1,
          scoped_wall_ms: 5000,
          full_wall_ms: 10000,
        },
      ],
      DEFAULT_THRESHOLDS,
    );
    expect(report.summary.passed).toBe(false);
    expect(report.summary.failures.some((f) => f.includes("defect escape rate"))).toBe(true);
  });

  it("fails when fallback rate exceeds 30%", () => {
    const report = evaluateReplayCalibration(
      [
        {
          name: "ripgrep",
          language: "rust",
          replayed_commits: 10,
          fallback_count: 4,
          full_suite_failures: 0,
          escaped_defects: 0,
          scoped_wall_ms: 5000,
          full_wall_ms: 10000,
        },
      ],
      DEFAULT_THRESHOLDS,
    );
    expect(report.summary.passed).toBe(false);
    expect(report.summary.failures.some((f) => f.includes("fallback rate"))).toBe(true);
  });

  it("fails when wall-time savings fall below 20%", () => {
    const report = evaluateReplayCalibration(
      [
        {
          name: "zod",
          language: "typescript",
          replayed_commits: 10,
          fallback_count: 1,
          full_suite_failures: 0,
          escaped_defects: 0,
          scoped_wall_ms: 8500,
          full_wall_ms: 10000,
        },
      ],
      DEFAULT_THRESHOLDS,
    );
    expect(report.summary.passed).toBe(false);
    expect(report.summary.failures.some((f) => f.includes("wall-time savings"))).toBe(true);
  });
});
