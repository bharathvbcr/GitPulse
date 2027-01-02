// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  DEFAULT_SNAPSHOTS_DIR,
  MANAGED_DOCS,
  findStaleClaims,
  loadSnapshots,
  runGenerator,
} from "./generate-perf-docs.mjs";
import { REQUIRED_PARITY_WAYLODE_CASES, validateSnapshot } from "./perf-snapshot.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

describe("performance docs contract (schema-2 CI-attested telemetry gate)", () => {
  it("contains zero stale 41 ms claims across published docs", () => {
    const hits = findStaleClaims(REPO_ROOT);
    expect(hits, `stale 41 ms claims remain: ${JSON.stringify(hits)}`).toEqual([]);
  });

  it("validates every committed schema-2 snapshot in docs/perf-snapshots/*.json", () => {
    const snapshots = loadSnapshots(DEFAULT_SNAPSHOTS_DIR);
    expect(snapshots.length, "docs/perf-snapshots must contain at least one schema-2 manifest").toBeGreaterThan(0);
    for (const { file, data } of snapshots) {
      const verdict = validateSnapshot(data, { where: file });
      expect(verdict.ok, `${file} failed schema-2 validation: ${verdict.errors.join("; ")}`).toBe(true);
      if (data.status === "attested") {
        expect(data.runner_class.startsWith("local-")).toBe(false);
      }
    }
  });

  it("keeps all generated perf-table blocks in sync across README, FEATURES, PERFORMANCE, and WHY_WAYLODE", () => {
    const result = runGenerator({ check: true, repoRoot: REPO_ROOT });
    expect(result.code, result.message).toBe(0);
    expect(MANAGED_DOCS).toEqual([
      "README.md",
      "docs/FEATURES.md",
      "docs/PERFORMANCE.md",
      "docs/WHY_WAYLODE.md",
    ]);
  });

  it("renders dispersion columns, noise floor, CI run provenance, and stub disclosure across published tables", () => {
    const commitGraphDocs = ["README.md", "docs/FEATURES.md", "docs/PERFORMANCE.md"];
    for (const rel of commitGraphDocs) {
      const content = readFileSync(path.join(REPO_ROOT, rel), "utf8");
      const blockMatch =
        /<!--\s*perf-table:start\s+(?:commit-graph-summary|committed-baselines)\s*-->\r?\n([\s\S]*?)<!--\s*perf-table:end\s*-->/.exec(
          content,
        );
      expect(blockMatch, `${rel} missing generated perf-table block`).toBeTruthy();
      const block = blockMatch![1];
      expect(block, `${rel} missing dispersion & noise-floor columns`).toContain(
        "| Host class | Mode | CI Run | Commit | Load1 | Bench | Row | min-of-N | p50 | p95 | spread | noise floor | Counters |",
      );
      // Must never publish local-laptop timings under dedicated-macos-aarch64.
      expect(block).not.toContain("`local-macos-aarch64`");
    }

    const perfDoc = readFileSync(path.join(REPO_ROOT, "docs", "PERFORMANCE.md"), "utf8");
    const overviewMatch =
      /<!--\s*perf-table:start\s+committed-baselines\s*-->\r?\n([\s\S]*?)<!--\s*perf-table:end\s*-->/.exec(
        perfDoc,
      );
    expect(overviewMatch).toBeTruthy();
    expect(overviewMatch![1]).toContain(
      "| Runner class | Status | OS / Arch | CI Run | Runner | Load1 | Benches | Measured rows | Stub rows | Commit | Mode |",
    );
  });

  it("enforces generated competitor-parity block completeness in docs/WHY_WAYLODE.md", () => {
    const whyDoc = readFileSync(path.join(REPO_ROOT, "docs", "WHY_WAYLODE.md"), "utf8");
    const parityMatch =
      /<!--\s*perf-table:start\s+competitor-parity\s*-->\r?\n([\s\S]*?)<!--\s*perf-table:end\s*-->/.exec(
        whyDoc,
      );
    expect(parityMatch, "docs/WHY_WAYLODE.md missing generated competitor-parity block").toBeTruthy();
    const block = parityMatch![1];
    expect(block).toContain(
      "| Host class | CI Run | Commit | Load1 | Row | n | min-of-N | p50 | p95 | spread | noise floor | output bytes |",
    );
    // Either attested with mandatory Waylode rows or explicitly marked pending attestation.
    if (block.includes("pending attestation")) {
      for (const reqCase of REQUIRED_PARITY_WAYLODE_CASES) {
        expect(block).toContain(`\`${reqCase}\``);
      }
    } else {
      for (const reqCase of REQUIRED_PARITY_WAYLODE_CASES) {
        expect(block).toContain(`| \`${reqCase}\` |`);
      }
    }
    // Must not contradict manual Tier 2 dispatch wording.
    expect(whyDoc).not.toMatch(/harnesses run automatically via `scripts\/bench-competitor-parity\.mjs`/);
  });

  it("preserves the superseded pre-fix historical record in docs/PERFORMANCE.md", () => {
    const perf = readFileSync(path.join(REPO_ROOT, "docs", "PERFORMANCE.md"), "utf8");
    expect(perf).toContain("### Pre-fix baseline (`a92e40fb`, loaded host), superseded");
    expect(perf).toContain("| lane_solver linear 100k | 41.07 ms | 43.12 ms | 45.32 ms |");
  });
});
