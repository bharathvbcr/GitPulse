import { spawnSync } from "node:child_process";
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import {
  PARITY_DATA_REL_PATH,
  REPO_ROOT,
  syncParityDocs,
  validateParityMatrix,
} from "./generate-parity-docs.mjs";

const SCRIPT_PATH = fileURLToPath(new URL("./generate-parity-docs.mjs", import.meta.url));
const TARGET_DOCS = [
  "docs/WHY_WAYLODE.md",
  "docs/MAVI.md",
  "docs/launch/WHALE_FIELD_GUIDE.md",
] as const;

describe("generate-parity-docs.mjs", () => {
  const tempDirs: string[] = [];

  afterEach(() => {
    for (const dir of tempDirs.splice(0)) {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  function makeTempRepo(): string {
    const dir = mkdtempSync(path.join(tmpdir(), "parity-docs-test-"));
    tempDirs.push(dir);
    for (const rel of [PARITY_DATA_REL_PATH, "docs/PERFORMANCE.md", ...TARGET_DOCS]) {
      const dest = path.join(dir, rel);
      mkdirSync(path.dirname(dest), { recursive: true });
      copyFileSync(path.join(REPO_ROOT, rel), dest);
    }
    return dir;
  }

  it("exits 0 in --check mode on the clean repository tree", () => {
    const res = spawnSync(process.execPath, [SCRIPT_PATH, "--check"], {
      cwd: REPO_ROOT,
      encoding: "utf8",
      timeout: 15_000,
    });
    expect(res.stderr).toBe("");
    expect(res.status).toBe(0);
  });

  it("detects manual drift in a generated table and repairs it in write mode", () => {
    const dir = makeTempRepo();
    const whyPath = path.join(dir, "docs/WHY_WAYLODE.md");
    const original = readFileSync(whyPath, "utf8");
    const drifted = original.replace("| **Staging** |", "| **Staging (hand-edited)** |");
    expect(drifted).not.toBe(original);
    writeFileSync(whyPath, drifted, "utf8");

    const checkBefore = syncParityDocs({ repoRoot: dir, checkOnly: true, checkStaleness: false });
    expect(checkBefore.ok).toBe(false);
    expect(checkBefore.staleFiles).toEqual(["docs/WHY_WAYLODE.md"]);

    const repaired = syncParityDocs({ repoRoot: dir, checkOnly: false, checkStaleness: false });
    expect(repaired.ok).toBe(true);
    expect(repaired.updatedFiles).toEqual(["docs/WHY_WAYLODE.md"]);

    const checkAfter = syncParityDocs({ repoRoot: dir, checkOnly: true, checkStaleness: false });
    expect(checkAfter.ok).toBe(true);
    expect(checkAfter.staleFiles).toEqual([]);
  });

  it("fails staleness validation when waylode_commit is behind HEAD beyond max_staleness_commits", () => {
    const matrix = JSON.parse(readFileSync(path.join(REPO_ROOT, PARITY_DATA_REL_PATH), "utf8"));
    // Use an old ancestor commit from the repo history (03c546fdc is >1000 commits behind HEAD)
    matrix.waylode_commit = "03c546fdc";
    matrix.max_staleness_commits = 10;
    const result = validateParityMatrix(matrix, { repoRoot: REPO_ROOT, checkStaleness: true });
    expect(result.valid).toBe(false);
    expect(result.errors.some((e: string) => e.includes("commits behind HEAD") || e.includes("not an ancestor"))).toBe(
      true,
    );
  });
});
