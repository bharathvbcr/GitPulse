// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterAll, describe, expect, it } from "vitest";
import {
  findStaleClaims,
  fmtNs,
  renderCommitGraphSummary,
  renderCommittedBaselinesTable,
  renderCompetitorParityTable,
  runGenerator,
  updatePerfBlocks,
} from "./generate-perf-docs.mjs";

const tempDirs: string[] = [];

afterAll(() => {
  for (const dir of tempDirs) rmSync(dir, { recursive: true, force: true });
});

function sampleAttestedSnapshots() {
  return [
    {
      file: "dedicated-macos-aarch64.json",
      data: {
        schema: 2,
        runner_class: "dedicated-macos-aarch64",
        os: "macos",
        arch: "aarch64",
        status: "attested",
        attestation: {
          github_run_id: "1234567890",
          github_sha: "43f54d7fe82964f23ce45ac8e63e8cbf0770b240",
          runner_class: "dedicated-macos-aarch64",
          runner_name: "mac-studio-dedicated-01",
          host_load1: 1.25,
          measured_rows: 2,
          stub_rows: 0,
          workflow: ".github/workflows/benches.yml",
          generated_at: "2026-12-30T00:00:00Z",
        },
        benches: {
          graph_diff: {
            commit: "43f54d7fe82964f23ce45ac8e63e8cbf0770b240",
            smoke: false,
            cpu_count: 18,
            load1: 1.25,
            noise_floor_ns: 1_500,
            rows: {
              "lane_solver linear 100k": {
                n: 7,
                time_gated: true,
                min_ns: 34_510_041,
                p50_ns: 35_000_000,
                p95_ns: 36_000_000,
                max_ns: 36_200_000,
                spread_ns: 1_489_959,
                noise_floor_ns: 1_500,
                counters: { rows: 100000, connections: 99999 },
              },
              "lane_solver merge-heavy 100k": {
                n: 7,
                time_gated: true,
                min_ns: 22_943_500,
                p50_ns: 23_100_000,
                p95_ns: 24_000_000,
                max_ns: 24_200_000,
                spread_ns: 1_056_500,
                noise_floor_ns: 1_500,
                counters: { rows: 99601, merges: 16600 },
              },
            },
          },
        },
        parity: {
          commit: "43f54d7fe82964f23ce45ac8e63e8cbf0770b240",
          runner_class: "dedicated-macos-aarch64",
          os: "macos",
          arch: "aarch64",
          cpu_count: 18,
          repo: "GitPulse",
          interleaved_ab: true,
          noise_floor_ns: 220_000,
          paid_accounts_required: 0,
          tools_detected: [],
          rows: {
            "waylode status --json": {
              n: 7,
              min_ns: 14_000_000,
              p50_ns: 14_500_000,
              p95_ns: 15_500_000,
              max_ns: 16_000_000,
              spread_ns: 1_500_000,
              noise_floor_ns: 220_000,
              counters: { output_bytes: 512 },
            },
            "waylode commit-graph --limit 2000 --json": {
              n: 7,
              min_ns: 45_000_000,
              p50_ns: 46_000_000,
              p95_ns: 48_000_000,
              max_ns: 49_000_000,
              spread_ns: 3_000_000,
              noise_floor_ns: 220_000,
              counters: { output_bytes: 256 },
            },
            "git status --porcelain=v2": {
              n: 7,
              min_ns: 21_000_000,
              p50_ns: 22_000_000,
              p95_ns: 24_000_000,
              max_ns: 25_000_000,
              spread_ns: 3_000_000,
              noise_floor_ns: 220_000,
              counters: { output_bytes: 1200 },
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

  it("renders CI-attested commit-graph, overview, and competitor-parity tables with full dispersion and stub disclosure", () => {
    const snapshots = [
      ...sampleAttestedSnapshots(),
      {
        file: "linux-x86_64.json",
        data: {
          schema: 2,
          runner_class: "linux-x86_64",
          os: "linux",
          arch: "x86_64",
          status: "pending_attestation",
          pending_reason: "Awaiting fresh Tier 1 CI run",
          attestation: null,
          benches: {},
          parity: null,
        },
      },
    ];

    const summary = renderCommitGraphSummary(snapshots);
    expect(summary).toContain(
      "| Host class | Mode | CI Run | Commit | Load1 | Bench | Row | min-of-N | p50 | p95 | spread | noise floor | Counters |",
    );
    expect(summary).toContain("| `dedicated-macos-aarch64` | full (N=7) | `#1234567890` | `43f54d7f` | 1.25 |");
    expect(summary).toContain("34.51 ms | 35.00 ms | 36.00 ms | 1.49 ms | 1.5 us");
    expect(summary).toContain("| `linux-x86_64` | pending attestation |");

    const full = renderCommittedBaselinesTable(snapshots);
    expect(full).toContain(
      "| Runner class | Status | OS / Arch | CI Run | Runner | Load1 | Benches | Measured rows | Stub rows | Commit | Mode |",
    );
    expect(full).toContain(
      "| `dedicated-macos-aarch64` | attested | `macos/aarch64` | `#1234567890` | `mac-studio-dedicated-01` | 1.25 | 1 | 2 | 0 | `43f54d7f` | full |",
    );
    expect(full).toContain("| `linux-x86_64` | pending attestation | `linux/x86_64` | — | — | — | 0 | 0 | 0 | — | pending attestation |");

    const parity = renderCompetitorParityTable(snapshots);
    expect(parity).toContain("`waylode status --json`");
    expect(parity).toContain("`waylode commit-graph --limit 2000 --json`");
    expect(parity).toContain("`#1234567890`");
    expect(parity).toContain("220.0 us");
  });

  it("fails closed (code 2) when a snapshot lacks CI attestation or Waylode parity rows", () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "perf-docs-gate-"));
    tempDirs.push(dir);
    const snapshotsDir = path.join(dir, "docs", "perf-snapshots");
    mkdirSync(snapshotsDir, { recursive: true });

    const broken = structuredClone(sampleAttestedSnapshots()[0].data);
    broken.attestation.github_run_id = "";
    writeFileSync(path.join(snapshotsDir, "dedicated-macos-aarch64.json"), JSON.stringify(broken, null, 2));
    writeFileSync(path.join(dir, "README.md"), "<!-- perf-table:start commit-graph-summary -->\n<!-- perf-table:end -->\n");

    const res = runGenerator({ check: true, repoRoot: dir, snapshotsDir });
    expect(res.code).toBe(2);
    expect(res.message).toMatch(/github_run_id/);
  });

  it("fails --check on stale blocks and passes after regeneration across all four docs", () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "perf-docs-test-"));
    tempDirs.push(dir);
    const snapshotsDir = path.join(dir, "docs", "perf-snapshots");
    mkdirSync(snapshotsDir, { recursive: true });

    writeFileSync(
      path.join(snapshotsDir, "dedicated-macos-aarch64.json"),
      JSON.stringify(sampleAttestedSnapshots()[0].data, null, 2),
    );
    writeFileSync(
      path.join(dir, "README.md"),
      "Header\n<!-- perf-table:start commit-graph-summary -->\nstale 41 ms table\n<!-- perf-table:end -->\n",
    );
    writeFileSync(
      path.join(dir, "docs", "FEATURES.md"),
      "<!-- perf-table:start commit-graph-summary -->\nold\n<!-- perf-table:end -->\n",
    );
    writeFileSync(
      path.join(dir, "docs", "PERFORMANCE.md"),
      "<!-- perf-table:start committed-baselines -->\nold\n<!-- perf-table:end -->\n",
    );
    writeFileSync(
      path.join(dir, "docs", "WHY_WAYLODE.md"),
      "<!-- perf-table:start competitor-parity -->\nold\n<!-- perf-table:end -->\n",
    );

    const beforeCheck = runGenerator({ check: true, repoRoot: dir, snapshotsDir });
    expect(beforeCheck.code).toBe(1);
    expect(beforeCheck.changed).toEqual([
      "README.md",
      "docs/FEATURES.md",
      "docs/PERFORMANCE.md",
      "docs/WHY_WAYLODE.md",
    ]);
    expect(beforeCheck.staleClaims.length).toBeGreaterThan(0);

    const regen = runGenerator({ check: false, repoRoot: dir, snapshotsDir });
    expect(regen.code).toBe(0);

    const afterCheck = runGenerator({ check: true, repoRoot: dir, snapshotsDir });
    expect(afterCheck.code).toBe(0);
    expect(readFileSync(path.join(dir, "README.md"), "utf8")).toContain("34.51 ms");
    expect(readFileSync(path.join(dir, "docs", "WHY_WAYLODE.md"), "utf8")).toContain(
      "waylode commit-graph --limit 2000 --json",
    );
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
    const snapshots = sampleAttestedSnapshots();
    expect(renderCommitGraphSummary(snapshots, "README.md")).toContain(
      "[docs/PERFORMANCE.md](docs/PERFORMANCE.md)",
    );
    expect(renderCommitGraphSummary(snapshots, "docs/FEATURES.md")).toContain(
      "[docs/PERFORMANCE.md](PERFORMANCE.md)",
    );
    expect(renderCommittedBaselinesTable(snapshots, "docs/PERFORMANCE.md")).toContain(
      "[docs/PERFORMANCE.md](PERFORMANCE.md)",
    );
    expect(renderCompetitorParityTable(snapshots, "docs/WHY_WAYLODE.md")).toContain(
      "[docs/PERFORMANCE.md](PERFORMANCE.md)",
    );
  });

  it("throws on unknown perf-table block id", () => {
    expect(() =>
      updatePerfBlocks(
        "<!-- perf-table:start unknown-id -->\nx\n<!-- perf-table:end -->",
        sampleAttestedSnapshots(),
      ),
    ).toThrow(/unknown perf-table block id/);
  });
});
