import { describe, expect, it } from "vitest";
import { filterCoverageFiles, missedLineBlocks, moveMissedBlock, coverageScanReasons, coverageScanStatus } from "./explorer";
import type { CoverageArtifact, CoverageFamilyStatus, FileCoverageSummary, CoverageReport } from "./types";

const artifact = (skipped: boolean): CoverageArtifact =>
  ({ path: "coverage/lcov.info", format: "lcov", family: "javascript", skipped, totals: { lines_found: 0, lines_hit: 0, percentage: 0 } });

const family = (name: string, found: boolean): CoverageFamilyStatus =>
  ({ family: name, languages: [name], color_hex: "#000", expected_formats: [], expected_paths: [], found, suggested_commands: [], setup_commands: [], tool_ready: true, tool_detail: "", duration_hint: "" });

const file = (path: string, hit: number, found: number, language = "TypeScript"): FileCoverageSummary =>
  ({ path, language, lines_hit: hit, lines_found: found, percentage: found ? hit / found * 100 : 0, color_hex: "#000" });
const files = [file("src/Good.ts", 10, 10), file("src/empty.ts", 0, 0), file("lib/a.rs", 1, 10, "Rust"), file("src/b.ts", 0, 2)];

describe("coverage exploration", () => {
  it("combines case-insensitive path, language and missed filters without mutating the report", () => {
    expect(filterCoverageFiles(files, " SRC/ ", "TypeScript", "missed", "missed").map(f => f.path)).toEqual(["src/b.ts"]);
    expect(files[0].path).toBe("src/Good.ts");
    expect(filterCoverageFiles(files, "", "", "below80", "coverage").map(f => f.path)).toEqual(["src/b.ts", "lib/a.rs"]);
  });
  it("sorts missed counts descending, keeps unmeasured last, and has stable path ties", () => {
    expect(filterCoverageFiles(files, "", "", "all", "missed").map(f => f.path)).toEqual(["lib/a.rs", "src/b.ts", "src/Good.ts", "src/empty.ts"]);
    expect(filterCoverageFiles(files, "nomatch", "", "all", "path")).toEqual([]);
    expect(filterCoverageFiles([file("b", 0, 1), file("a", 0, 1)], "", "", "all", "coverage").map(f => f.path)).toEqual(["a", "b"]);
  });
  it("groups only explicit zero-hit source lines and bounds navigation to real source", () => {
    const blocks = missedLineBlocks(new Map([[9, 0], [3, 0], [2, 0], [4, 1], [0, 0], [12, 0], [5, -1]]), 10);
    expect(blocks).toEqual([{ start: 2, end: 3 }, { start: 9, end: 9 }]);
    expect(moveMissedBlock(blocks, null, 1)).toBe(2);
    expect(moveMissedBlock(blocks, 2, 1)).toBe(9);
    expect(moveMissedBlock(blocks, 9, 1)).toBe(2);
    expect(moveMissedBlock(blocks, null, -1)).toBe(9);
    expect(moveMissedBlock(blocks, 2, -1)).toBe(9);
    expect(moveMissedBlock([], null, 1)).toBeNull();
  });
  it("distinguishes unmeasured, measured zero, partial and failed scans", () => {
    const report: CoverageReport = { files: [], families: [], languages: [], artifacts: [], overall: { lines_found: 1, lines_hit: 0, percentage: 0 }, truncated: false };
    expect(coverageScanStatus(null, false, false, false)).toBe("Not scanned");
    expect(coverageScanStatus(report, false, false, false)).toBe("Measured");
    expect(coverageScanStatus({ ...report, truncated: true }, false, false, false)).toBe("Partial coverage");
    expect(coverageScanStatus(report, false, true, false)).toBe("Stale · scan failed");
    expect(coverageScanStatus(null, false, true, false)).toBe("Scan failed");
    expect(coverageScanStatus(report, true, false, false)).toBe("Scanning…");
    expect(coverageScanStatus(report, false, false, true)).toBe("Partial coverage");
    expect(coverageScanStatus({ ...report, overall: { lines_found: 0, lines_hit: 0, percentage: 0 } }, false, false, false)).toBe("Unmeasured");
  });

  it("names every reason a scan is partial, so the header word has a recoverable cause", () => {
    const report: CoverageReport = { files: [], families: [], languages: [], artifacts: [], overall: { lines_found: 1, lines_hit: 0, percentage: 0 }, truncated: false };
    expect(coverageScanReasons(null, false)).toEqual([]);
    expect(coverageScanReasons(report, false)).toEqual([]);
    expect(coverageScanReasons({ ...report, truncated: true }, false)).toEqual(["the scan did not read every artifact"]);
    expect(coverageScanReasons({ ...report, limit_notices: [{ resource: "covered files", kept: 4000, total: 12873 }] }, false))
      .toEqual(["only 4000 of 12873 covered files were kept"]);
    expect(coverageScanReasons({ ...report, go_modules_partial: true }, false)).toEqual(["the Go module search was cut short"]);
    expect(coverageScanReasons({ ...report, artifacts: [artifact(true), artifact(false)] }, false)).toEqual(["1 coverage artifact was skipped"]);
    expect(coverageScanReasons({ ...report, artifacts: [artifact(true), artifact(true)] }, false)).toEqual(["2 coverage artifacts were skipped"]);
    expect(coverageScanReasons({ ...report, families: [family("go", false), family("rust", true), family("python", false)] }, false))
      .toEqual(["no report found for go, python"]);
    expect(coverageScanReasons(report, true)).toEqual(["a command only passed with files excluded from measurement"]);
    // Every cause is reported, not just the first one the old predicate chain hit.
    expect(coverageScanReasons({ ...report, truncated: true, go_modules_partial: true }, true)).toHaveLength(3);
  });

  it("does not call a scan partial for a limit notice that dropped nothing", () => {
    // `limit_notices?.length` alone made a cap that kept everything read as
    // partial, while the detail chip — which filters on total > kept — printed
    // nothing, leaving a warning with no recoverable cause.
    const report: CoverageReport = {
      files: [], families: [], languages: [], artifacts: [], truncated: false,
      overall: { lines_found: 1, lines_hit: 0, percentage: 0 },
      limit_notices: [{ resource: "covered files", kept: 12, total: 12 }],
    };
    expect(coverageScanReasons(report, false)).toEqual([]);
    expect(coverageScanStatus(report, false, false, false)).toBe("Measured");
  });

  it("counts reported files that matched nothing in the repository as a reason, not a Measured scan", () => {
    const report: CoverageReport = { files: [], families: [], languages: [], artifacts: [], truncated: false, overall: { lines_found: 1, lines_hit: 0, percentage: 0 } };
    const withUnresolved = (n?: number): CoverageArtifact => ({ ...artifact(false), unresolved_files: n });
    expect(coverageScanReasons({ ...report, artifacts: [withUnresolved(0), withUnresolved(undefined)] }, false)).toEqual([]);
    expect(coverageScanReasons({ ...report, artifacts: [withUnresolved(1)] }, false))
      .toEqual(["1 reported file matched no file in this repository"]);
    expect(coverageScanReasons({ ...report, artifacts: [withUnresolved(3), withUnresolved(4)] }, false))
      .toEqual(["7 reported files matched no file in this repository"]);
    expect(coverageScanStatus({ ...report, artifacts: [withUnresolved(2)] }, false, false, false)).toBe("Partial coverage");
  });

  it("counts only real positive unresolved counts, so a malformed one cannot cancel or hide a real one", () => {
    const report: CoverageReport = { files: [], families: [], languages: [], artifacts: [], truncated: false, overall: { lines_found: 1, lines_hit: 0, percentage: 0 } };
    const withUnresolved = (n: unknown): CoverageArtifact => ({ ...artifact(false), unresolved_files: n as number });
    const reasons = (...counts: unknown[]) => coverageScanReasons({ ...report, artifacts: counts.map(withUnresolved) }, false);
    expect(reasons(-5, 3)).toEqual(["3 reported files matched no file in this repository"]);
    expect(reasons(null, 2, Number.NaN)).toEqual(["2 reported files matched no file in this repository"]);
    expect(reasons(Number.NaN, -1, 0, null)).toEqual([]);
    expect(reasons("4", 1)).toEqual(["1 reported file matched no file in this repository"]);
    expect(reasons(Number.MAX_SAFE_INTEGER, 1)).toHaveLength(1);
  });

  it("is never Measured when the existence-probe cap or the scan deadline cut the scan", () => {
    const base: CoverageReport = { files: [], families: [], languages: [], artifacts: [], truncated: false, overall: { lines_found: 5, lines_hit: 5, percentage: 100 } };
    const probes = { resource: "path existence checks", kept: 200000, total: 200431 };
    const deadline = { resource: "coverage artifacts read before the scan deadline", kept: 2, total: 5 };
    const cases: Array<[Partial<CoverageReport>, string, string[]]> = [
      [{}, "Measured", []],
      [{ truncated: true }, "Partial coverage", ["the scan did not read every artifact"]],
      [{ limit_notices: [probes] }, "Partial coverage", ["only 200000 of 200431 path existence checks were kept"]],
      [{ truncated: true, limit_notices: [probes, deadline] }, "Partial coverage", ["the scan did not read every artifact", "only 200000 of 200431 path existence checks were kept", "only 2 of 5 coverage artifacts read before the scan deadline were kept"]],
      [{ limit_notices: [{ ...probes, total: 200000 }] }, "Measured", []],
    ];
    for (const [patch, status, reasons] of cases) {
      const report = { ...base, ...patch };
      expect(coverageScanStatus(report, false, false, false)).toBe(status);
      expect(coverageScanReasons(report, false)).toEqual(reasons);
    }
    const unmeasured = { ...base, truncated: true, overall: { lines_found: 0, lines_hit: 0, percentage: 0 } };
    expect(coverageScanStatus(unmeasured, false, false, false)).toBe("Unmeasured · partial scan");
  });

  it("filters to files failing their per-family or path-scoped coverage gate", () => {
    const sample = [
      file("src/app.ts", 88, 100, "TypeScript"), // 88% < 90% TS gate -> FAIL
      file("src/security/auth.ts", 91, 100, "TypeScript"), // 91% < 95% path gate -> FAIL
      file("src/good.ts", 95, 100, "TypeScript"), // 95% >= 90% -> PASS
      file("src-tauri/src/lib.rs", 81, 100, "Rust"), // 81% >= 80% Rust gate -> PASS
      file("src/empty.ts", 0, 0, "TypeScript"), // unmeasured -> excluded
    ];
    const evaluation = {
      source_kind: "policy",
      sources: [".waylode/coverage-policy.json"],
      notice: null,
      overall_required: null,
      overall_delta: null,
      overall_passed: null,
      passed: false,
      failing_family_count: 1,
      failing_file_count: 2,
      rules: [],
      families: [],
      files: [
        { path: "src/app.ts", family: "javascript", actual: 88, required: 90, delta: -2, passed: false, rule_scope: "family", rule_target: "javascript" },
        { path: "src/security/auth.ts", family: "javascript", actual: 91, required: 95, delta: -4, passed: false, rule_scope: "path", rule_target: "src/security/**" },
        { path: "src/good.ts", family: "javascript", actual: 95, required: 90, delta: 5, passed: true, rule_scope: "family", rule_target: "javascript" },
        { path: "src-tauri/src/lib.rs", family: "rust", actual: 81, required: 80, delta: 1, passed: true, rule_scope: "family", rule_target: "rust" },
      ],
    };
    expect(
      filterCoverageFiles(sample, "", "", "failing_gate", "coverage", evaluation).map((f) => f.path),
    ).toEqual(["src/app.ts", "src/security/auth.ts"]);
    // Without a gate evaluation, failing_gate uses the workspace fallback threshold.
    expect(
      filterCoverageFiles(sample, "", "", "failing_gate", "coverage", null, 85).map((f) => f.path),
    ).toEqual(["src-tauri/src/lib.rs"]);
  });

  it("includes stale_files and lines_past_eof in scan reasons and marks the scan Partial coverage", () => {
    const base: CoverageReport = {
      files: [],
      families: [],
      languages: [],
      artifacts: [],
      truncated: false,
      overall: { lines_found: 10, lines_hit: 8, percentage: 80 },
    };
    const withCounts = (stale_files?: number, lines_past_eof?: number): CoverageArtifact => ({
      ...artifact(false),
      stale_files,
      lines_past_eof,
    });

    expect(coverageScanReasons({ ...base, artifacts: [withCounts(0, 0)] }, false)).toEqual([]);
    expect(coverageScanReasons({ ...base, artifacts: [withCounts(1, 0)] }, false)).toEqual([
      "1 stale file was excluded from totals",
    ]);
    expect(coverageScanReasons({ ...base, artifacts: [withCounts(2, 1), withCounts(1, 4)] }, false)).toEqual([
      "3 stale files were excluded from totals",
      "5 lines past end of file were dropped",
    ]);
    expect(coverageScanStatus({ ...base, artifacts: [withCounts(1, 0)] }, false, false, false)).toBe("Partial coverage");
    expect(coverageScanStatus({ ...base, artifacts: [withCounts(0, 2)] }, false, false, false)).toBe("Partial coverage");

    // Malformed / negative / NaN counts must not cancel valid positive counts.
    const malformed = [
      { ...artifact(false), stale_files: -3 as number, lines_past_eof: Number.NaN },
      { ...artifact(false), stale_files: 2, lines_past_eof: 1 },
    ];
    expect(coverageScanReasons({ ...base, artifacts: malformed }, false)).toEqual([
      "2 stale files were excluded from totals",
      "1 line past end of file was dropped",
    ]);
  });
});
