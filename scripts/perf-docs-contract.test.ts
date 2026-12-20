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

  it("labels every commit-graph-summary row with explicit smoke (N=3) or full mode across tracked docs", () => {
    const docs = ["README.md", "docs/FEATURES.md", "docs/PERFORMANCE.md"];
    for (const rel of docs) {
      const content = readFileSync(path.join(REPO_ROOT, rel), "utf8");
      const blockMatch =
        /<!--\s*perf-table:start\s+(?:commit-graph-summary|committed-baselines)\s*-->\r?\n([\s\S]*?)<!--\s*perf-table:end\s*-->/.exec(
          content,
        );
      expect(blockMatch, `${rel} missing generated perf-table block`).toBeTruthy();
      const block = blockMatch![1];
      expect(block, `${rel} commit-graph-summary header missing Mode column`).toContain(
        "| Host class | Mode | Commit | Bench | Row | min-of-N | Counters |",
      );
      const summaryLines = block
        .split("\n")
        .filter((line) => line.startsWith("| `") && line.includes("`graph_") || (line.startsWith("| `") && line.includes("`commit_graph_history`")));
      expect(summaryLines.length, `${rel} has no commit-graph-summary rows`).toBeGreaterThan(0);
      for (const row of summaryLines) {
        const cols = row.split("|").map((c) => c.trim()).filter(Boolean);
        expect(cols[1], `${rel} row missing smoke/full mode label: ${row}`).toMatch(
          /^(?:smoke \(N=\d+\)|full \(N=\d+\))$/,
        );
      }
    }
  });

  it("preserves the superseded pre-fix historical record in docs/PERFORMANCE.md", () => {
    const perf = readFileSync(path.join(REPO_ROOT, "docs", "PERFORMANCE.md"), "utf8");
    expect(perf).toContain("### Pre-fix baseline (`a92e40fb`, loaded host), superseded");
    expect(perf).toContain("| lane_solver linear 100k | 41.07 ms | 43.12 ms | 45.32 ms |");
  });
});
