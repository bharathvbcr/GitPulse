import { describe, expect, it } from "vitest";
import {
  describeGateSource,
  familyGateForLanguage,
  fileGateForPath,
  formatCoverageDelta,
  formatThresholdPercent,
  resolveEffectiveGateEvaluation,
} from "./gates";
import type { CoverageGateEvaluation, CoverageReport } from "./types";

function makeReport(overrides: Partial<CoverageReport> = {}): CoverageReport {
  return {
    families: [],
    languages: [
      { language: "TypeScript", color_hex: "#3178c6", files: 1, lines_found: 100, lines_hit: 88, percentage: 88.0 },
      { language: "Rust", color_hex: "#dea584", files: 1, lines_found: 100, lines_hit: 81, percentage: 81.0 },
    ],
    artifacts: [],
    files: [
      { path: "src/app.ts", language: "TypeScript", color_hex: "#3178c6", lines_found: 100, lines_hit: 88, percentage: 88.0 },
      { path: "src-tauri/src/lib.rs", language: "Rust", color_hex: "#dea584", lines_found: 100, lines_hit: 81, percentage: 81.0 },
    ],
    overall: { lines_found: 200, lines_hit: 169, percentage: 84.5 },
    truncated: false,
    ...overrides,
  };
}

describe("coverage gate resolution helpers", () => {
  it("uses repository policy evaluation directly and ignores workspace fallback", () => {
    const backendEval: CoverageGateEvaluation = {
      source_kind: "policy",
      sources: [".waylode/coverage-policy.json"],
      notice: null,
      overall_required: null,
      overall_delta: null,
      overall_passed: null,
      passed: false,
      failing_family_count: 1,
      failing_file_count: 1,
      rules: [
        { scope: "family", target: "javascript", min_lines: 90, source: ".waylode/coverage-policy.json" },
        { scope: "family", target: "rust", min_lines: 80, source: ".waylode/coverage-policy.json" },
      ],
      families: [
        {
          family: "javascript",
          label: "TypeScript",
          actual: 88.0,
          required: 90.0,
          delta: -2.0,
          passed: false,
          measured: true,
          lines_found: 100,
          lines_hit: 88,
          failing_files: 1,
          source: ".waylode/coverage-policy.json",
        },
        {
          family: "rust",
          label: "Rust",
          actual: 81.0,
          required: 80.0,
          delta: 1.0,
          passed: true,
          measured: true,
          lines_found: 100,
          lines_hit: 81,
          failing_files: 0,
          source: ".waylode/coverage-policy.json",
        },
      ],
      files: [
        {
          path: "src/app.ts",
          family: "javascript",
          actual: 88.0,
          required: 90.0,
          delta: -2.0,
          passed: false,
          rule_scope: "family",
          rule_target: "javascript",
        },
      ],
    };

    const resolved = resolveEffectiveGateEvaluation(makeReport({ gate_evaluation: backendEval }), 50);
    expect(resolved).toBe(backendEval);
    expect(describeGateSource(resolved, 50)).toBe(".waylode/coverage-policy.json");
    expect(familyGateForLanguage(resolved, "TypeScript")?.required).toBe(90);
    expect(familyGateForLanguage(resolved, "Rust")?.passed).toBe(true);
    expect(fileGateForPath(resolved, "src/app.ts")?.passed).toBe(false);
  });

  it("synthesizes workspace fallback evaluation only when no repo policy or config exists, preserving notices", () => {
    const malformedFallback: CoverageGateEvaluation = {
      source_kind: "none",
      sources: [],
      notice: "Invalid .waylode/coverage-policy.json: malformed JSON; falling back to workspace defaults.",
      overall_required: null,
      overall_delta: null,
      overall_passed: null,
      passed: true,
      failing_family_count: 0,
      failing_file_count: 0,
      rules: [],
      families: [],
      files: [],
    };
    const resolved = resolveEffectiveGateEvaluation(makeReport({ gate_evaluation: malformedFallback }), 85);
    expect(resolved?.source_kind).toBe("default");
    expect(resolved?.notice).toContain("malformed JSON");
    expect(resolved?.overall_required).toBe(85);
    expect(resolved?.overall_passed).toBe(false);
    expect(resolved?.failing_family_count).toBe(1);
    expect(resolved?.failing_file_count).toBe(1);
    expect(describeGateSource(resolved, 85)).toBe("Workspace defaults (85%)");
  });

  it("formats signed deltas and thresholds cleanly", () => {
    expect(formatCoverageDelta(1.3)).toBe("+1.3%");
    expect(formatCoverageDelta(-1.8)).toBe("-1.8%");
    expect(formatCoverageDelta(-0)).toBe("+0.0%");
    expect(formatThresholdPercent(90)).toBe("90%");
    expect(formatThresholdPercent(87.5)).toBe("87.5%");
  });
});
