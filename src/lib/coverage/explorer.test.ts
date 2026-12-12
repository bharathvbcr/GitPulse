import { describe, expect, it } from "vitest";
import { wallClockBudget } from "../testing/wallClock";
import {
  filterCoverageFiles,
  missedLineBlocks,
  moveMissedBlock,
  coverageScanReasons,
  coverageScanStatus,
  metricCounts,
  summarizeCoverageDirectories,
  flattenCoverageTree,
  filterDiffCoverageFiles,
  isLineInRanges,
} from "./explorer";
import type {
  CoverageArtifact,
  CoverageFamilyStatus,
  DiffFileCoverage,
  FileCoverageSummary,
  CoverageReport,
} from "./types";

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

  it("extracts metric counts for lines, branches, and functions while keeping unmeasured distinct from 0%", () => {
    const rich: FileCoverageSummary = {
      ...file("src/rich.ts", 8, 10),
      branches_hit: 0,
      branches_found: 4,
      branch_percentage: 0,
      functions_hit: 3,
      functions_found: 4,
      function_percentage: 75,
    };
    const lineOnly = file("src/go.go", 5, 10, "Go");

    expect(metricCounts(rich, "lines")).toEqual({ hit: 8, found: 10, missed: 2, percentage: 80 });
    expect(metricCounts(rich, "branches")).toEqual({ hit: 0, found: 4, missed: 4, percentage: 0 });
    expect(metricCounts(rich, "functions")).toEqual({ hit: 3, found: 4, missed: 1, percentage: 75 });
    expect(metricCounts(lineOnly, "branches")).toEqual({ hit: 0, found: 0, missed: 0, percentage: null });
    expect(metricCounts(lineOnly, "functions")).toEqual({ hit: 0, found: 0, missed: 0, percentage: null });
  });

  it("filters and sorts by branch or function metric while placing unmeasured files last", () => {
    const f1: FileCoverageSummary = {
      ...file("src/a.ts", 9, 10),
      branches_hit: 1,
      branches_found: 4,
      branch_percentage: 25,
      functions_hit: 2,
      functions_found: 2,
      function_percentage: 100,
    };
    const f2: FileCoverageSummary = {
      ...file("src/b.ts", 5, 10),
      branches_hit: 3,
      branches_found: 4,
      branch_percentage: 75,
      functions_hit: 0,
      functions_found: 3,
      function_percentage: 0,
    };
    const f3 = file("src/c.go", 2, 10, "Go");

    expect(filterCoverageFiles([f1, f2, f3], "", "", "all", "coverage", null, 80, "branches").map((f) => f.path)).toEqual([
      "src/a.ts",
      "src/b.ts",
      "src/c.go",
    ]);
    expect(filterCoverageFiles([f1, f2, f3], "", "", "missed", "missed", null, 80, "branches").map((f) => f.path)).toEqual([
      "src/a.ts",
      "src/b.ts",
    ]);
    expect(filterCoverageFiles([f1, f2, f3], "", "", "below80", "coverage", null, 80, "functions").map((f) => f.path)).toEqual([
      "src/b.ts",
    ]);
  });

  it("aggregates line, branch, and function totals for every folder prefix", () => {
    const sample: FileCoverageSummary[] = [
      {
        ...file("src/lib/a.ts", 8, 10),
        branches_hit: 2,
        branches_found: 4,
        branch_percentage: 50,
        functions_hit: 1,
        functions_found: 2,
        function_percentage: 50,
      },
      {
        ...file("src/lib/b.ts", 2, 10),
        branches_hit: 4,
        branches_found: 4,
        branch_percentage: 100,
        functions_hit: 2,
        functions_found: 2,
        function_percentage: 100,
      },
      file("src/go/main.go", 10, 10, "Go"),
      file("README.md", 1, 1, "Markdown"),
    ];

    const dirs = summarizeCoverageDirectories(sample, "path", "lines");
    expect(dirs.map((d) => d.path)).toEqual(["src", "src/go", "src/lib"]);

    const srcLib = dirs.find((d) => d.path === "src/lib")!;
    expect(srcLib.fileCount).toBe(2);
    expect(srcLib.lines_hit).toBe(10);
    expect(srcLib.lines_found).toBe(20);
    expect(srcLib.percentage).toBe(50);
    expect(srcLib.branches_hit).toBe(6);
    expect(srcLib.branches_found).toBe(8);
    expect(srcLib.branch_percentage).toBe(75);
    expect(srcLib.functions_hit).toBe(3);
    expect(srcLib.functions_found).toBe(4);
    expect(srcLib.function_percentage).toBe(75);

    const srcGo = dirs.find((d) => d.path === "src/go")!;
    expect(srcGo.branches_found).toBe(0);
    expect(srcGo.branch_percentage).toBeNull();
    expect(srcGo.functions_found).toBe(0);
    expect(srcGo.function_percentage).toBeNull();
  });

  it("flattens visible folder and file rows with expand/collapse and search auto-expand", () => {
    const sample: FileCoverageSummary[] = [
      file("src/api/auth.ts", 1, 10),
      file("src/api/users.ts", 5, 10),
      file("src/ui/App.svelte", 9, 10),
      file("root.ts", 10, 10),
    ];

    const collapsed = flattenCoverageTree(sample, "coverage", "lines", new Set());
    expect(collapsed.map((r) => `${r.key}:${r.depth}`)).toEqual([
      "dir:src:0",
      "file:root.ts:0",
    ]);

    const expandSrc = flattenCoverageTree(sample, "coverage", "lines", new Set(["src"]));
    expect(expandSrc.map((r) => `${r.key}:${r.depth}`)).toEqual([
      "dir:src:0",
      "dir:src/api:1",
      "dir:src/ui:1",
      "file:root.ts:0",
    ]);

    const expandApi = flattenCoverageTree(sample, "coverage", "lines", new Set(["src", "src/api"]));
    expect(expandApi.map((r) => `${r.key}:${r.depth}`)).toEqual([
      "dir:src:0",
      "dir:src/api:1",
      "file:src/api/auth.ts:2",
      "file:src/api/users.ts:2",
      "dir:src/ui:1",
      "file:root.ts:0",
    ]);

    const autoExpanded = flattenCoverageTree(sample, "path", "lines", new Set(), true);
    expect(autoExpanded.filter((r) => r.kind === "file")).toHaveLength(4);
    expect(autoExpanded.every((r) => r.kind !== "dir" || r.expanded)).toBe(true);
  });

  it("builds and flattens a 4,000-file directory tree synchronously within a tight budget", () => {
    const many: FileCoverageSummary[] = [];
    for (let i = 0; i < 4000; i++) {
      const pkg = `pkg-${i % 20}`;
      const mod = `mod-${Math.floor(i / 20) % 10}`;
      many.push({
        ...file(`packages/${pkg}/src/${mod}/file_${i}.ts`, i % 10, 10),
        branches_hit: i % 4,
        branches_found: 4,
        branch_percentage: ((i % 4) / 4) * 100,
        functions_hit: i % 2,
        functions_found: 2,
        function_percentage: ((i % 2) / 2) * 100,
      });
    }
    const start = performance.now();
    const rows = flattenCoverageTree(many, "coverage", "branches", new Set(["packages", "packages/pkg-0"]));
    const elapsed = performance.now() - start;
    expect(rows.length).toBeGreaterThan(20);
    expect(elapsed).toBeLessThan(wallClockBudget(250));
  });

  it("filters and sorts diff coverage files while keeping unmeasured changed files visible", () => {
    const diffFile = (
      path: string,
      hit: number,
      found: number,
      instrumented = true,
      language = "TypeScript",
      status = "M",
    ): DiffFileCoverage => ({
      path,
      status,
      language,
      color_hex: "#000",
      instrumented,
      changed_lines_total: Math.max(found, 5),
      changed_lines_found: found,
      changed_lines_hit: hit,
      percentage: found ? (hit / found) * 100 : 0,
      changed_ranges: [{ start: 1, end: 5 }],
      changed_lines: [],
      uncovered_blocks: [],
    });

    const diffFiles = [
      diffFile("src/covered.ts", 4, 4, true),
      diffFile("src/unmeasured.ts", 0, 0, false, "TypeScript", "A"),
      diffFile("src/partial.ts", 1, 5, true),
      diffFile("lib/core.rs", 2, 10, true, "Rust"),
    ];

    expect(filterDiffCoverageFiles(diffFiles, "", "", "missed", "missed").map((f) => f.path)).toEqual([
      "lib/core.rs",
      "src/partial.ts",
      "src/unmeasured.ts",
    ]);
    expect(filterDiffCoverageFiles(diffFiles, "src/", "TypeScript", "below80", "coverage").map((f) => f.path)).toEqual([
      "src/unmeasured.ts",
      "src/partial.ts",
    ]);
    expect(filterDiffCoverageFiles(diffFiles, "", "", "all", "path").map((f) => f.path)).toEqual([
      "lib/core.rs",
      "src/covered.ts",
      "src/partial.ts",
      "src/unmeasured.ts",
    ]);
  });

  it("checks whether a source line falls inside sorted changed diff ranges", () => {
    const ranges = [
      { start: 3, end: 5 },
      { start: 12, end: 12 },
    ];
    expect(isLineInRanges(2, ranges)).toBe(false);
    expect(isLineInRanges(3, ranges)).toBe(true);
    expect(isLineInRanges(5, ranges)).toBe(true);
    expect(isLineInRanges(6, ranges)).toBe(false);
    expect(isLineInRanges(12, ranges)).toBe(true);
    expect(isLineInRanges(12, [])).toBe(false);
  });
});
