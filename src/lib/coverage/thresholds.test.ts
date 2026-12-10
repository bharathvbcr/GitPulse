import { describe, expect, it } from "vitest";
import {
  FALLBACK_COVERAGE_THRESHOLDS,
  clampThresholdPercent,
  findRepoThresholdOverride,
  formatThresholdPercent,
  resolveCoverageReportThresholds,
  resolveFamilyThreshold,
  resolveFileThreshold,
  resolveOverallThreshold,
  sanitizeCoverageThresholds,
} from "./thresholds";
import type { CoverageFamilyStatus, CoverageReport } from "./types";

function family(overrides: Partial<CoverageFamilyStatus>): CoverageFamilyStatus {
  return {
    family: "javascript",
    languages: ["TypeScript", "JavaScript"],
    color_hex: "#3178c6",
    expected_formats: ["lcov"],
    expected_paths: ["coverage/lcov.info"],
    found: true,
    suggested_commands: [],
    setup_commands: [],
    tool_ready: true,
    tool_detail: "",
    duration_hint: "",
    ...overrides,
  };
}

function reportWithThresholds(): CoverageReport {
  return {
    families: [
      family({
        family: "javascript",
        languages: ["TypeScript", "JavaScript"],
        discovered_threshold: 90,
        discovered_threshold_source: "vitest.config.ts",
      }),
      family({
        family: "rust",
        languages: ["Rust"],
        color_hex: "#dea584",
        discovered_threshold: 80,
        discovered_threshold_source: "scripts/check-coverage-floor.mjs",
      }),
    ],
    languages: [],
    artifacts: [],
    files: [],
    overall: { lines_found: 100, lines_hit: 85, percentage: 85 },
    truncated: false,
    discovered_threshold: 90,
    discovered_threshold_source: "vitest.config.ts",
  };
}

describe("coverage thresholds", () => {
  it("clamps out-of-range values and falls back for invalid numbers", () => {
    expect(clampThresholdPercent(90)).toBe(90);
    expect(clampThresholdPercent(-5)).toBe(0);
    expect(clampThresholdPercent(150)).toBe(100);
    expect(clampThresholdPercent(Number.NaN)).toBeNull();
    expect(clampThresholdPercent(Number.POSITIVE_INFINITY)).toBeNull();
    expect(clampThresholdPercent("90")).toBeNull();

    expect(sanitizeCoverageThresholds({ pass: 120, warn: -10 })).toEqual({ pass: 100, warn: 0 });
    expect(sanitizeCoverageThresholds({ pass: 60, warn: 75 })).toEqual({ pass: 60, warn: 60 });
    expect(sanitizeCoverageThresholds(null)).toEqual(FALLBACK_COVERAGE_THRESHOLDS);
  });

  it("formats integer and fractional thresholds cleanly", () => {
    expect(formatThresholdPercent(90)).toBe("90%");
    expect(formatThresholdPercent(82.5)).toBe("82.5%");
    expect(formatThresholdPercent(120)).toBe("100%");
  });

  it("enforces strict precedence: repo override > discovered > workspace default > 80/50 fallback", () => {
    const report = reportWithThresholds();
    const repoPath = "/Users/dev/GitPulse";

    // 4. Fallback (no override, no discovered, default workspace)
    const bareReport: CoverageReport = {
      ...report,
      families: [family({ discovered_threshold: undefined, discovered_threshold_source: undefined })],
      discovered_threshold: undefined,
      discovered_threshold_source: undefined,
    };
    const fallback = resolveOverallThreshold(bareReport, repoPath, {
      coverageDefaultThresholds: { pass: 80, warn: 50 },
      coverageRepoThresholds: {},
    });
    expect(fallback).toMatchObject({ pass: 80, warn: 50, sourceKind: "fallback" });

    // 3. Workspace default (customized)
    const workspace = resolveOverallThreshold(bareReport, repoPath, {
      coverageDefaultThresholds: { pass: 85, warn: 60 },
      coverageRepoThresholds: {},
    });
    expect(workspace).toMatchObject({
      pass: 85,
      warn: 60,
      sourceKind: "workspace_default",
      sourceLabel: "Workspace default",
    });

    // 2. Discovered config beats workspace default
    const discoveredTs = resolveFamilyThreshold(report, "TypeScript", repoPath, {
      coverageDefaultThresholds: { pass: 85, warn: 60 },
      coverageRepoThresholds: {},
    });
    expect(discoveredTs).toMatchObject({
      pass: 90,
      warn: 60,
      sourceKind: "discovered",
      sourceLabel: "vitest.config.ts",
      configPath: "vitest.config.ts",
    });

    const discoveredRust = resolveFamilyThreshold(report, "Rust", repoPath, {
      coverageDefaultThresholds: { pass: 85, warn: 60 },
      coverageRepoThresholds: {},
    });
    expect(discoveredRust).toMatchObject({
      pass: 80,
      warn: 60,
      sourceKind: "discovered",
      sourceLabel: "scripts/check-coverage-floor.mjs",
      configPath: "scripts/check-coverage-floor.mjs",
    });

    // 1. Per-repo override beats discovered config
    const override = resolveFamilyThreshold(report, "TypeScript", repoPath, {
      coverageDefaultThresholds: { pass: 85, warn: 60 },
      coverageRepoThresholds: {
        "/Users/dev/GitPulse/": { pass: 95, warn: 70 },
      },
    });
    expect(override).toMatchObject({
      pass: 95,
      warn: 70,
      sourceKind: "repo_override",
      sourceLabel: "Repository override",
    });
  });

  it("matches repository overrides regardless of trailing slashes or path case", () => {
    const overrides = { "/Users/Dev/GitPulse/": { pass: 92, warn: 65 } };
    expect(findRepoThresholdOverride("/users/dev/gitpulse", overrides)).toEqual({ pass: 92, warn: 65 });
  });

  it("resolves per-file and full report thresholds consistently", () => {
    const report = reportWithThresholds();
    expect(resolveFileThreshold({ language: "TypeScript" }, report, "/repo")).toMatchObject({
      pass: 90,
      sourceLabel: "vitest.config.ts",
    });
    expect(resolveFileThreshold({ language: "Rust" }, report, "/repo")).toMatchObject({
      pass: 80,
      sourceLabel: "scripts/check-coverage-floor.mjs",
    });

    const bundle = resolveCoverageReportThresholds(report, "/repo");
    expect(bundle.overall.pass).toBe(90);
    expect(bundle.families?.javascript.pass).toBe(90);
    expect(bundle.families?.rust.pass).toBe(80);
  });
});
