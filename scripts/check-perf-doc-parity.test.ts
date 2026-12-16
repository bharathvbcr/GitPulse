import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterAll, describe, expect, it } from "vitest";
import { checkPerfDocParity } from "./check-perf-doc-parity.mjs";

const repoRoot = fileURLToPath(new URL("..", import.meta.url));
const tempDirs: string[] = [];

afterAll(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) rmSync(dir, { recursive: true, force: true });
  }
});

function makeFixtureRepo() {
  const dir = mkdtempSync(path.join(tmpdir(), "perf-doc-parity-"));
  tempDirs.push(dir);
  cpSync(path.join(repoRoot, "README.md"), path.join(dir, "README.md"));
  cpSync(path.join(repoRoot, "docs", "WHY_WAYLODE.md"), path.join(dir, "docs", "WHY_WAYLODE.md"));
  cpSync(
    path.join(repoRoot, "docs", "RELEASE_NOTES_v0.2.0.md"),
    path.join(dir, "docs", "RELEASE_NOTES_v0.2.0.md"),
  );
  cpSync(
    path.join(repoRoot, "docs", "benchmarks", "perf-receipts.json"),
    path.join(dir, "docs", "benchmarks", "perf-receipts.json"),
  );
  cpSync(
    path.join(repoRoot, "src-tauri", "benches", "baselines"),
    path.join(dir, "src-tauri", "benches", "baselines"),
    { recursive: true },
  );
  cpSync(
    path.join(repoRoot, ".github", "workflows", "benches.yml"),
    path.join(dir, ".github", "workflows", "benches.yml"),
  );
  return dir;
}

describe("check-perf-doc-parity", () => {
  it("passes on the committed Waylode docs and docs/benchmarks/perf-receipts.json", () => {
    const result = checkPerfDocParity({ repoRoot });
    expect(result.errors).toEqual([]);
    expect(result.ok).toBe(true);
  });

  it("fails when README.md reintroduces stale ~41 ms claims", () => {
    const dir = makeFixtureRepo();
    const readmePath = path.join(dir, "README.md");
    const text = readFileSync(readmePath, "utf8");
    writeFileSync(readmePath, `${text}\nStale claim: ~41 ms lane solve.\n`);
    const result = checkPerfDocParity({ repoRoot: dir });
    expect(result.ok).toBe(false);
    expect(result.errors.join("\n")).toMatch(/stale ~41 ms/);
  });

  it("fails when a doc references a missing workflow or bench target", () => {
    const dir = makeFixtureRepo();
    const whyPath = path.join(dir, "docs", "WHY_WAYLODE.md");
    const text = readFileSync(whyPath, "utf8");
    writeFileSync(whyPath, `${text}\nSee .github/workflows/cow-benchmarks.yml and cargo bench --bench merge_train.\n`);
    const result = checkPerfDocParity({ repoRoot: dir });
    expect(result.ok).toBe(false);
    expect(result.errors.join("\n")).toMatch(/cow-benchmarks\.yml/);
    expect(result.errors.join("\n")).toMatch(/non-existent bench target/);
  });
});
