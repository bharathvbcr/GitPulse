import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterAll, describe, expect, it } from "vitest";
import {
  findStaleClaims,
  fmtNs,
  renderCommitGraphSummary,
  renderCommittedBaselinesTable,
  runGenerator,
  updatePerfBlocks,
} from "./generate-perf-docs.mjs";

const tempDirs: string[] = [];

afterAll(() => {
  for (const dir of tempDirs) rmSync(dir, { recursive: true, force: true });
});

function sampleBaselines() {
  return [
    {
      file: "local-macos-aarch64.json",
      data: {
        schema: 1,
        runner_class: "local-macos-aarch64",
        os: "macos",
        arch: "aarch64",
        benches: {
          graph_diff: {
            commit: "43f54d7fe82964f23ce45ac8e63e8cbf0770b240",
            smoke: false,
            cpu_count: 18,
            load1: 7.8,
            rows: {
              "lane_solver linear 100k": {
                n: 7,
                time_gated: true,
                min_ns: 34_510_041,
                counters: { rows: 100000, connections: 99999 },
              },
              "lane_solver merge-heavy 100k": {
                n: 7,
                time_gated: true,
                min_ns: 22_943_500,
                counters: { rows: 99601, merges: 16600 },
              },
            },
          },
        },
      },
    },
  ];
}

describe("generate-perf-docs", () => {
  it("formats nanoseconds cleanly across units", () => {
    expect(fmtNs(500)).toBe("500 ns");
    expect(fmtNs(12_500)).toBe("12.5 us");
    expect(fmtNs(34_510_041)).toBe("34.51 ms");
    expect(fmtNs(1_250_000_000)).toBe("1.25 s");
  });

  it("renders deterministic commit-graph and committed-baseline tables from JSON", () => {
    const baselines = [
      ...sampleBaselines(),
      {
        file: "linux-x86_64.json",
        data: {
          schema: 1,
          runner_class: "linux-x86_64",
          os: "linux",
          arch: "x86_64",
          benches: {
            graph_diff: {
              commit: "20ffb14836eba08b2986c86a355992afbdccdcfb",
              smoke: true,
              cpu_count: 4,
              load1: 0.9,
              rows: {
                "lane_solver linear 100k": {
                  n: 3,
                  time_gated: true,
                  min_ns: 203_550_000,
                  counters: { rows: 100000, connections: 99999 },
                },
              },
            },
          },
        },
      },
      {
        file: "macos-latest.json",
        data: {
          schema: 1,
          runner_class: "macos-latest",
          os: "macos",
          arch: "aarch64",
          counter_only: true,
          benches: {
            graph_diff: {
              commit: "20ffb14836eba08b2986c86a355992afbdccdcfb",
              smoke: true,
              cpu_count: 4,
              load1: null,
              rows: {
                "lane_solver linear 100k": {
                  n: 3,
                  time_gated: false,
                  min_ns: 1,
                  counters: { rows: 100000, connections: 99999 },
                },
              },
            },
          },
        },
      },
    ];
    const summary = renderCommitGraphSummary(baselines);
    expect(summary).toContain("| Host class | Mode | Commit | Bench | Row | min-of-N | Counters |");
    expect(summary).toContain("| `local-macos-aarch64` | full (N=7) | `43f54d7f` |");
    expect(summary).toContain("| `linux-x86_64` | smoke (N=3) | `20ffb148` |");
    expect(summary).not.toContain("`macos-latest`");
    expect(summary).toContain("34.51 ms");
    expect(summary).toContain("22.94 ms");

    const full = renderCommittedBaselinesTable(baselines);
    expect(full).toContain("| `local-macos-aarch64` | `macos/aarch64` | 1 | 2 |");
    expect(full).toContain("| `macos-latest` | `macos/aarch64` | 1 | 1 | `20ffb148` | smoke (N=3), counter-only |");
  });

  it("fails --check on stale blocks and passes after regeneration", () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "perf-docs-test-"));
    tempDirs.push(dir);
    const baselinesDir = path.join(dir, "src-tauri", "benches", "baselines");
    mkdirSync(baselinesDir, { recursive: true });
    mkdirSync(path.join(dir, "docs"), { recursive: true });

    writeFileSync(
      path.join(baselinesDir, "local-macos-aarch64.json"),
      JSON.stringify(sampleBaselines()[0].data, null, 2),
    );
    writeFileSync(
      path.join(dir, "README.md"),
      "Header\n<!-- perf-table:start commit-graph-summary -->\nstale 41 ms table\n<!-- perf-table:end -->\n",
    );
    writeFileSync(path.join(dir, "docs", "FEATURES.md"), "Clean features\n");
    writeFileSync(
      path.join(dir, "docs", "PERFORMANCE.md"),
      "<!-- perf-table:start committed-baselines -->\nold\n<!-- perf-table:end -->\n",
    );

    const beforeCheck = runGenerator({ check: true, repoRoot: dir, baselinesDir });
    expect(beforeCheck.code).toBe(1);
    expect(beforeCheck.changed).toContain("README.md");
    expect(beforeCheck.staleClaims.length).toBeGreaterThan(0);

    const regen = runGenerator({ check: false, repoRoot: dir, baselinesDir });
    expect(regen.code).toBe(0);

    const afterCheck = runGenerator({ check: true, repoRoot: dir, baselinesDir });
    expect(afterCheck.code).toBe(0);
    expect(readFileSync(path.join(dir, "README.md"), "utf8")).toContain("34.51 ms");
  });

  it("detects stale 41 ms claims in prose docs", () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "perf-stale-test-"));
    tempDirs.push(dir);
    writeFileSync(path.join(dir, "README.md"), "The lane solver takes ~41 ms on 100k rows.\n");
    const hits = findStaleClaims(dir, ["README.md"]);
    expect(hits).toHaveLength(1);
    expect(hits[0].doc).toBe("README.md");
  });

  it("computes relative links to docs/PERFORMANCE.md for root and nested docs", () => {
    const baselines = sampleBaselines();
    expect(renderCommitGraphSummary(baselines, "README.md")).toContain(
      "[docs/PERFORMANCE.md](docs/PERFORMANCE.md)",
    );
    expect(renderCommitGraphSummary(baselines, "docs/FEATURES.md")).toContain(
      "[docs/PERFORMANCE.md](PERFORMANCE.md)",
    );
    expect(renderCommittedBaselinesTable(baselines, "docs/PERFORMANCE.md")).toContain(
      "[docs/PERFORMANCE.md](PERFORMANCE.md)",
    );
  });

  it("throws on unknown perf-table block id", () => {
    expect(() =>
      updatePerfBlocks("<!-- perf-table:start unknown-id -->\nx\n<!-- perf-table:end -->", sampleBaselines()),
    ).toThrow(/unknown perf-table block id/);
  });
});
