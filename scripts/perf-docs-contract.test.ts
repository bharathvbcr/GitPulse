import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { findStaleClaims, runGenerator } from "./generate-perf-docs.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

describe("performance docs contract", () => {
  it("contains zero stale 41 ms claims across published docs", () => {
    const hits = findStaleClaims(REPO_ROOT);
    expect(hits, `stale 41 ms claims remain: ${JSON.stringify(hits)}`).toEqual([]);
  });

  it("keeps all generated perf-table blocks in sync with committed baselines", () => {
    const result = runGenerator({ check: true, repoRoot: REPO_ROOT });
    expect(result.code, result.message).toBe(0);
  });

  it("preserves the superseded pre-fix historical record in docs/PERFORMANCE.md", () => {
    const perf = readFileSync(path.join(REPO_ROOT, "docs", "PERFORMANCE.md"), "utf8");
    expect(perf).toContain("### Pre-fix baseline (`a92e40fb`, loaded host), superseded");
    expect(perf).toContain("| lane_solver linear 100k | 41.07 ms | 43.12 ms | 45.32 ms |");
  });
});
