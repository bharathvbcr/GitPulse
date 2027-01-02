import { existsSync, readFileSync, readdirSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

/**
 * Product docs cite commit-graph lane-solve timings and manual observations.
 * Those numbers drifted to a superseded loaded-host `41 ms` figure while
 * omitting git walk, serialize, and decode costs.
 *
 * This contract reads the committed macOS baseline JSON directly and checks
 * that tracked product docs match it within tolerance, disclose separate
 * walk/serialize/decode costs, qualify single manual observations, and leave
 * the archived pre-fix section in docs/PERFORMANCE.md intact.
 */
const PERF_CLAIM_DOCS = [
  "docs/FEATURES.md",
  "docs/WHY_WAYLODE.md",
  "docs/VIEW_REFERENCE.md",
] as const;

/** The README links to the docs above and cites no timing, but a stale figure must not return to it. */
const STALE_FIGURE_DOCS = ["README.md", ...PERF_CLAIM_DOCS] as const;

/** Docs that carry the one-off APFS copy-on-write measurement. */
const COW_OBSERVATION_DOCS = ["docs/FEATURES.md", "docs/WHY_WAYLODE.md"] as const;

const BASELINE_PATH = "src-tauri/benches/baselines/local-macos-aarch64.json";
const TOLERANCE_MS = 0.5;

function repoUrl(relative: string): URL {
  return new URL(`../${relative}`, import.meta.url);
}

function read(relative: string): string {
  return readFileSync(repoUrl(relative), "utf8");
}

interface BaselineRow {
  min_ns: number;
}

interface BaselineFile {
  benches: Record<string, { rows: Record<string, BaselineRow> }>;
}

function baselineMs(bench: string, row: string): number {
  const baseline = JSON.parse(read(BASELINE_PATH)) as BaselineFile;
  const entry = baseline.benches[bench]?.rows[row];
  expect(entry, `${BASELINE_PATH} missing ${bench} / ${row}`).toBeDefined();
  return entry.min_ns / 1e6;
}

/** Strip generated perf-table blocks (verified separately by perf-docs-contract.test.ts across all host classes). */
function stripGeneratedPerfTables(text: string): string {
  return text.replace(
    /<!--\s*perf-table:start\s+[a-z0-9-]+\s*-->[\s\S]*?<!--\s*perf-table:end\s*-->/g,
    "",
  );
}

/** Extract numeric ms values paired with "linear" or "merge-heavy" near 100k lane-solve claims. */
function extractLaneSolveClaims(text: string, kind: "linear" | "merge-heavy"): number[] {
  const prose = stripGeneratedPerfTables(text);
  const pattern = new RegExp(
    String.raw`(?:~|about\s+)?\`?(\d+(?:\.\d+)?)\s*ms\`?\s*\(?${kind}\)?|\(?${kind}\)?[^.\n]{0,40}?(?:~|about\s+)?\`?(\d+(?:\.\d+)?)\s*ms\`?`,
    "gi",
  );
  const values: number[] = [];
  for (const match of prose.matchAll(pattern)) {
    const raw = match[1] ?? match[2];
    if (!raw) continue;
    const value = Number(raw);
    if (Number.isFinite(value)) values.push(value);
  }
  return values;
}

describe("published performance claims match committed baselines", () => {
  it("reads every tracked product doc and the committed baseline JSON", () => {
    expect(existsSync(fileURLToPath(repoUrl(BASELINE_PATH)))).toBe(true);
    for (const doc of PERF_CLAIM_DOCS) {
      expect(existsSync(fileURLToPath(repoUrl(doc))), `${doc} is missing`).toBe(true);
    }
  });

  it.each(STALE_FIGURE_DOCS)("%s never cites the superseded 41 ms lane-solve figure", (doc) => {
    const text = read(doc);
    const stale = [...text.matchAll(/(?:~|about\s+)?\b41(?:\.07)?\s*ms\b/gi)].map((m) => m[0]);
    expect(stale, `${doc} still cites superseded 41 ms figure: ${stale.join(", ")}`).toEqual([]);
  });

  it.each(PERF_CLAIM_DOCS)(
    "%s cites linear and merge-heavy 100k lane-solve timings matching local-macos-aarch64.json",
    (doc) => {
      const text = read(doc);
      const expectedLinear = baselineMs("graph_diff", "lane_solver linear 100k");
      const expectedMergeHeavy = baselineMs("graph_diff", "lane_solver merge-heavy 100k");

      const linearClaims = extractLaneSolveClaims(text, "linear");
      expect(
        linearClaims.length,
        `${doc} must cite the 100k linear lane-solve baseline (~${expectedLinear.toFixed(2)} ms)`,
      ).toBeGreaterThan(0);
      for (const value of linearClaims) {
        expect(
          Math.abs(value - expectedLinear),
          `${doc} cites ${value} ms linear; baseline is ${expectedLinear.toFixed(2)} ms`,
        ).toBeLessThanOrEqual(TOLERANCE_MS);
      }

      const mergeClaims = extractLaneSolveClaims(text, "merge-heavy");
      expect(
        mergeClaims.length,
        `${doc} must cite the 100k merge-heavy lane-solve baseline (~${expectedMergeHeavy.toFixed(2)} ms)`,
      ).toBeGreaterThan(0);
      for (const value of mergeClaims) {
        expect(
          Math.abs(value - expectedMergeHeavy),
          `${doc} cites ${value} ms merge-heavy; baseline is ${expectedMergeHeavy.toFixed(2)} ms`,
        ).toBeLessThanOrEqual(TOLERANCE_MS);
      }
    },
  );

/** Extract numeric ms values paired with a pipeline stage (assemble/assembly, serialize, decode). */
function extractStageClaims(text: string, stage: "assemble" | "serialize" | "decode"): number[] {
  const prose = stripGeneratedPerfTables(text);
  const stagePattern = stage === "assemble" ? "(?:to\\s+assemble|window\\s+assembly|assembly|assemble)" : stage;
  const pattern = new RegExp(
    String.raw`(?:~|about\s+)?\`?(\d+(?:\.\d+)?)\s*ms\`?\s+${stagePattern}\b`,
    "gi",
  );
  const values: number[] = [];
  for (const match of prose.matchAll(pattern)) {
    const value = Number(match[1]);
    if (Number.isFinite(value)) values.push(value);
  }
  return values;
}

  it.each(PERF_CLAIM_DOCS)(
    "%s discloses separate git walk, assemble, serialize, and decode costs matching local-macos-aarch64.json",
    (doc) => {
      const text = read(doc);
      expect(text, `${doc} must disclose separate git walk cost`).toMatch(/git\s+walk/i);

      const expectedAssemble = baselineMs("graph_window", "assemble 100k");
      const expectedSerialize = baselineMs("graph_window", "serialize 100k");
      const expectedDecode = baselineMs("graph_window", "decode 100k");

      const stages: Array<["assemble" | "serialize" | "decode", number]> = [
        ["assemble", expectedAssemble],
        ["serialize", expectedSerialize],
        ["decode", expectedDecode],
      ];
      for (const [stage, expected] of stages) {
        const claims = extractStageClaims(text, stage);
        expect(
          claims.length,
          `${doc} must cite the 100k ${stage} baseline (~${expected.toFixed(2)} ms)`,
        ).toBeGreaterThan(0);
        for (const value of claims) {
          expect(
            Math.abs(value - expected),
            `${doc} cites ${value} ms ${stage}; baseline is ${expected.toFixed(2)} ms`,
          ).toBeLessThanOrEqual(TOLERANCE_MS);
        }
      }
    },
  );

  it("distinguishes single manual observations from automated baselines in product docs and ARCHITECTURE", () => {
    for (const doc of COW_OBSERVATION_DOCS) {
      const cowLines = read(doc)
        .split("\n")
        .filter((line) => line.includes("1.8 MB"));
      expect(cowLines.length, `${doc} no longer cites the 1.8 MB observation`).toBeGreaterThan(0);
      for (const line of cowLines) {
        expect(
          line,
          `${doc} 1.8 MB APFS CoW observation must be qualified as a single manual observation`,
        ).toMatch(/single manual observation/i);
      }
    }

    const arch = read("docs/ARCHITECTURE.md");
    const fleetLine = arch.split("\n").find((line) => line.includes("90 ms") && line.includes("20,000"));
    expect(fleetLine, "docs/ARCHITECTURE.md missing fleet commit-rhythm note").toBeDefined();
    expect(
      fleetLine!,
      "docs/ARCHITECTURE.md 90 ms fleet rhythm figure must be qualified as a single manual observation",
    ).toMatch(/single manual observation/i);
  });

  it("keeps the archived pre-fix baseline section in docs/PERFORMANCE.md intact", () => {
    const perf = read("docs/PERFORMANCE.md");
    expect(perf).toContain("### Pre-fix baseline (`a92e40fb`, loaded host), superseded");
    expect(perf).toContain("| lane_solver linear 100k | 41.07 ms |");
  });

  it("covers all shared-harness benches in .github/workflows/benches.yml via Cargo.toml manifest discovery", async () => {
    const benchesDir = fileURLToPath(repoUrl("src-tauri/benches"));
    const sharedBenches = readdirSync(benchesDir)
      .filter((name) => name.endsWith(".rs"))
      .filter((name) => read(`src-tauri/benches/${name}`).includes("mod common;"))
      .map((name) => name.replace(/\.rs$/, ""))
      .sort();
    expect(sharedBenches.length).toBeGreaterThanOrEqual(33);

    const workflow = read(".github/workflows/benches.yml");
    expect(workflow).toContain("node scripts/bench-manifest.mjs");
    expect(workflow).not.toMatch(/^\s+BENCHES:/m);

    const { discoverBenches } = await import("./bench-manifest.mjs");
    // The waylode-term benches are not under src-tauri/benches; terminal-benchmarks-contract covers them.
    const discovered = discoverBenches({ group: "all", platform: "all" })
      .filter((b) => b.runner === "cargo")
      .map((b) => b.name)
      .sort();
    expect(discovered).toEqual(sharedBenches);
  });
});
