import { describe, expect, it } from "vitest";
import {
  formatHumanSummary,
  parseJsonl,
  summarizeTelemetryRecords,
} from "./ci-local-telemetry-summary.mjs";

describe("ci-local telemetry summary aggregator", () => {
  it("computes fallback percentages, median duration ratios, and wall-time savings", () => {
    const jsonl = [
      JSON.stringify({
        schema_version: 1,
        mode: "affected",
        fail_closed: false,
        fallback_reason: null,
        affected_test_count: 3,
        total_duration_ms: 1000,
        steps: [{ category: "frontend_tests", status: "passed", duration_ms: 1000 }],
      }),
      JSON.stringify({
        schema_version: 1,
        mode: "affected",
        fail_closed: false,
        fallback_reason: null,
        affected_test_count: 5,
        total_duration_ms: 2000,
        steps: [{ category: "frontend_tests", status: "passed", duration_ms: 2000 }],
      }),
      JSON.stringify({
        schema_version: 1,
        mode: "affected",
        fail_closed: false,
        fallback_reason: null,
        affected_test_count: 4,
        total_duration_ms: 3000,
        steps: [{ category: "rust_tests", status: "passed", duration_ms: 3000 }],
      }),
      JSON.stringify({
        schema_version: 1,
        mode: "full_suite",
        fail_closed: true,
        fallback_reason: "rust_scope_unsupported",
        affected_test_count: 0,
        total_duration_ms: 10000,
        steps: [{ category: "rust_tests", status: "passed", duration_ms: 10000 }],
      }),
    ].join("\n");

    const { records, malformedLines } = parseJsonl(jsonl);
    expect(malformedLines).toBe(0);

    const summary = summarizeTelemetryRecords(records, malformedLines);
    expect(summary.total_runs).toBe(4);
    expect(summary.affected_runs).toBe(3);
    expect(summary.full_suite_runs).toBe(1);
    expect(summary.fallback_pct).toBe(25);
    expect(summary.median_affected_duration_ms).toBe(2000);
    expect(summary.median_full_suite_duration_ms).toBe(10000);
    expect(summary.median_duration_ratio).toBe(0.2);
    expect(summary.estimated_wall_time_savings_pct).toBe(80);
    expect(summary.fallback_reasons).toEqual({
      rust_scope_unsupported: { count: 1, pct_of_runs: 25 },
    });
    expect(summary.step_median_durations_ms).toEqual({
      frontend_tests: 1500,
      rust_tests: 6500,
    });

    const rendered = formatHumanSummary(summary);
    expect(rendered).toContain("Fallback rate     : 25%");
    expect(rendered).toContain("rust_scope_unsupported: 1 (25%)");
  });

  it("never exports repository paths, file names, or symbol names even if injected", () => {
    const hostile = [
      JSON.stringify({
        schema_version: 1,
        mode: "full_suite",
        fail_closed: true,
        fallback_reason: "/Users/alice/secret-repo/src/auth.rs::verifyToken",
        repo_path: "/Users/alice/secret-repo",
        symbol: "verifyToken",
        total_duration_ms: 5000,
        steps: [
          {
            category: "/Users/alice/secret-repo/Cargo.toml",
            status: "passed",
            duration_ms: 5000,
          },
        ],
      }),
    ].join("\n");

    const { records } = parseJsonl(hostile);
    const summary = summarizeTelemetryRecords(records);
    const serialized = JSON.stringify(summary);
    expect(serialized).not.toContain("/Users/alice");
    expect(serialized).not.toContain("secret-repo");
    expect(serialized).not.toContain("verifyToken");
    expect(serialized).not.toContain("Cargo.toml");
    expect(summary.fallback_reasons).toEqual({ other: { count: 1, pct_of_runs: 100 } });
    expect(summary.step_median_durations_ms).toEqual({ other: 5000 });
  });
});
