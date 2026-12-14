import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterAll, describe, expect, it } from "vitest";
import { verifyFixtureRepo } from "./bench-fixture-repo.mjs";

const tempDirs: string[] = [];

afterAll(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) rmSync(dir, { recursive: true, force: true });
  }
});

describe("bench-fixture-repo", () => {
  it("verifies commit count and pinned HEAD SHA on a real temporary git repo", () => {
    const dir = mkdtempSync(path.join(os.tmpdir(), "bench-fixture-test-"));
    tempDirs.push(dir);
    const env = {
      ...process.env,
      GIT_CONFIG_NOSYSTEM: "1",
      GIT_AUTHOR_NAME: "Test",
      GIT_AUTHOR_EMAIL: "test@example.com",
      GIT_COMMITTER_NAME: "Test",
      GIT_COMMITTER_EMAIL: "test@example.com",
    };
    execFileSync("git", ["init", "-b", "main"], { cwd: dir, env });
    for (let i = 0; i < 3; i += 1) {
      writeFileSync(path.join(dir, `f${i}.txt`), `content ${i}\n`);
      execFileSync("git", ["add", "."], { cwd: dir, env });
      execFileSync("git", ["commit", "-m", `commit ${i}`], { cwd: dir, env });
    }
    const sha = execFileSync("git", ["rev-parse", "HEAD"], { cwd: dir, env, encoding: "utf8" }).trim();

    const verified = verifyFixtureRepo(dir, { expectedSha: sha, minCommits: 3 });
    expect(verified.commitCount).toBe(3);
    expect(verified.headSha).toBe(sha);

    expect(() => verifyFixtureRepo(dir, { expectedSha: sha, minCommits: 5 })).toThrow(/below required floor 5/);
    expect(() => verifyFixtureRepo(dir, { expectedSha: "0".repeat(40), minCommits: 3 })).toThrow(/expected pinned SHA/);
  });
});
