import { execFileSync, spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import {
  evaluatePrCollisions,
  findOverlappingRanges,
  parsePeerRefs,
  parseUnifiedZeroBaseRanges,
  renderMarkdownSummary,
} from "./pr-symbol-gate.mjs";

const SCRIPT_PATH = fileURLToPath(new URL("./pr-symbol-gate.mjs", import.meta.url));
const tempDirs: string[] = [];

function makeTempRepo() {
  const dir = mkdtempSync(path.join(tmpdir(), "pr-symbol-gate-"));
  tempDirs.push(dir);
  const git = (...args: string[]) =>
    execFileSync("git", args, { cwd: dir, encoding: "utf8" }).trim();

  git("init", "-b", "main");
  git("config", "user.name", "Test User");
  git("config", "user.email", "test@example.com");

  writeFileSync(
    path.join(dir, "shared.ts"),
    [
      "export function alpha() { return 1; }",
      "export function beta() { return 2; }",
      "export function gamma() { return 3; }",
      "export function delta() { return 4; }",
      "export function epsilon() { return 5; }",
      "",
    ].join("\n"),
  );
  writeFileSync(path.join(dir, "other.ts"), "export const other = 1;\n");
  git("add", ".");
  git("commit", "-m", "base");
  const baseSha = git("rev-parse", "HEAD");
  return { dir, git, baseSha };
}

afterEach(() => {
  while (tempDirs.length > 0) {
    rmSync(tempDirs.pop()!, { recursive: true, force: true });
  }
});

describe("pr-symbol-gate", () => {
  it("parses unified=0 base line ranges including pure insertions", () => {
    const diff = [
      "@@ -2,0 +3,2 @@",
      "+inserted line 1",
      "+inserted line 2",
      "@@ -10,3 +12,1 @@",
      "-old 10",
      "-old 11",
      "-old 12",
      "+replacement",
    ].join("\n");

    expect(parseUnifiedZeroBaseRanges(diff)).toEqual([
      { start: 2, end: 2 },
      { start: 10, end: 12 },
    ]);
    expect(findOverlappingRanges([{ start: 10, end: 12 }], [{ start: 12, end: 15 }])).toEqual([
      { start: 12, end: 12 },
    ]);
    expect(parsePeerRefs(" refs/peers/pr-1 , refs/peers/pr-2,refs/peers/pr-1 ,, ")).toEqual([
      "refs/peers/pr-1",
      "refs/peers/pr-2",
    ]);
  });

  it("detects overlapping hunks across peer PRs (exit 0 in advisory, exit 1 in enforce)", () => {
    const { dir, git, baseSha } = makeTempRepo();

    // Peer PR modifies line 1 of shared.ts
    git("checkout", "-b", "peer-pr", baseSha);
    writeFileSync(
      path.join(dir, "shared.ts"),
      readFileSync(path.join(dir, "shared.ts"), "utf8").replace("return 1;", "return 100;"),
    );
    git("commit", "-am", "peer edits alpha");
    git("update-ref", "refs/peers/pr-42", "HEAD");

    // Current PR also modifies line 1 of shared.ts
    git("checkout", "-b", "head-pr", baseSha);
    writeFileSync(
      path.join(dir, "shared.ts"),
      readFileSync(path.join(dir, "shared.ts"), "utf8").replace("return 1;", "return 200;"),
    );
    git("commit", "-am", "head edits alpha");
    const headSha = git("rev-parse", "HEAD");

    const advisory = evaluatePrCollisions({
      repo: dir,
      base: baseSha,
      head: headSha,
      peerRefs: ["refs/peers/pr-42"],
      maxPeers: 20,
      mode: "advisory",
    });
    expect(advisory.exitCode).toBe(0);
    expect(advisory.outcome).toBe("advisory");
    expect(advisory.collisions).toEqual([{ path: "shared.ts", startLine: 1, endLine: 1, peerCount: 1 }]);

    const enforce = evaluatePrCollisions({
      repo: dir,
      base: baseSha,
      head: headSha,
      peerRefs: ["refs/peers/pr-42"],
      maxPeers: 20,
      mode: "enforce",
    });
    expect(enforce.exitCode).toBe(1);
    expect(enforce.outcome).toBe("failure");
    expect(enforce.collisions).toEqual([{ path: "shared.ts", startLine: 1, endLine: 1, peerCount: 1 }]);
  });

  it("treats disjoint edits in the same file as a non-blocking file overlap", () => {
    const { dir, git, baseSha } = makeTempRepo();

    git("checkout", "-b", "peer-pr", baseSha);
    writeFileSync(
      path.join(dir, "shared.ts"),
      readFileSync(path.join(dir, "shared.ts"), "utf8").replace("return 5;", "return 500;"),
    );
    git("commit", "-am", "peer edits epsilon");
    git("update-ref", "refs/peers/pr-77", "HEAD");

    git("checkout", "-b", "head-pr", baseSha);
    writeFileSync(
      path.join(dir, "shared.ts"),
      readFileSync(path.join(dir, "shared.ts"), "utf8").replace("return 1;", "return 100;"),
    );
    git("commit", "-am", "head edits alpha");
    const headSha = git("rev-parse", "HEAD");

    const enforce = evaluatePrCollisions({
      repo: dir,
      base: baseSha,
      head: headSha,
      peerRefs: ["refs/peers/pr-77"],
      maxPeers: 20,
      mode: "enforce",
    });
    expect(enforce.exitCode).toBe(0);
    expect(enforce.outcome).toBe("success");
    expect(enforce.collisions).toEqual([]);
    expect(enforce.fileOverlaps).toEqual(["shared.ts"]);
  });

  it("fails closed with exit 2 in enforce mode when peer collection is incomplete", () => {
    const { dir, git, baseSha } = makeTempRepo();
    git("checkout", "-b", "head-pr", baseSha);
    writeFileSync(path.join(dir, "other.ts"), "export const other = 2;\n");
    git("commit", "-am", "head edits other");
    const headSha = git("rev-parse", "HEAD");

    const enforce = evaluatePrCollisions({
      repo: dir,
      base: baseSha,
      head: headSha,
      peerRefs: [],
      maxPeers: 20,
      mode: "enforce",
      incomplete: true,
      incompleteReasons: ["failed to fetch peer PR #99"],
    });
    expect(enforce.exitCode).toBe(2);
    expect(enforce.outcome).toBe("error");
    expect(enforce.incomplete).toBe(true);

    const advisory = evaluatePrCollisions({
      repo: dir,
      base: baseSha,
      head: headSha,
      peerRefs: [],
      maxPeers: 20,
      mode: "advisory",
      incomplete: true,
      incompleteReasons: ["failed to fetch peer PR #99"],
    });
    expect(advisory.exitCode).toBe(0);
    expect(advisory.outcome).toBe("advisory");
  });

  it("runs cleanly as a CLI and writes a Markdown summary", () => {
    const { dir, git, baseSha } = makeTempRepo();
    git("checkout", "-b", "head-pr", baseSha);
    writeFileSync(path.join(dir, "other.ts"), "export const other = 2;\n");
    git("commit", "-am", "head edits other");
    const headSha = git("rev-parse", "HEAD");
    const summaryPath = path.join(dir, "summary.md");

    const res = spawnSync(
      process.execPath,
      [
        SCRIPT_PATH,
        "--repo",
        dir,
        "--base",
        baseSha,
        "--head",
        headSha,
        "--mode",
        "advisory",
        "--summary-out",
        summaryPath,
      ],
      { encoding: "utf8" },
    );

    expect(res.status).toBe(0);
    const md = readFileSync(summaryPath, "utf8");
    expect(md).toContain("## PR Symbol Collision Gate");
    expect(md).toContain("| Outcome | `success` |");
    expect(renderMarkdownSummary({
      mode: "advisory",
      outcome: "success",
      exitCode: 0,
      peersChecked: 0,
      prChangedFiles: ["other.ts"],
      collisions: [],
      fileOverlaps: [],
      incomplete: false,
      incompleteReasons: [],
    })).toContain("| Scan complete | yes |");
  });
});
