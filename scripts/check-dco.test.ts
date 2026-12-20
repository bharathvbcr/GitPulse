// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { execFileSync, spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { checkDcoRange, hasValidDcoSignoff, main } from "./check-dco.mjs";
import { checkoutsPersistingCredentials, unpinnedActions } from "./check-workflows.mjs";

const SCRIPT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "check-dco.sh");
const tempDirs: string[] = [];

function git(cwd: string, args: string[]): string {
  return execFileSync("git", args, {
    cwd,
    encoding: "utf8",
    env: {
      ...process.env,
      GIT_AUTHOR_NAME: "Ada Lovelace",
      GIT_AUTHOR_EMAIL: "ada@example.org",
      GIT_COMMITTER_NAME: "Ada Lovelace",
      GIT_COMMITTER_EMAIL: "ada@example.org",
    },
  }).trim();
}

function runGit(cwd: string, args: string[]) {
  const res = spawnSync("git", args, {
    cwd,
    encoding: "utf8",
    env: {
      ...process.env,
      GIT_AUTHOR_NAME: "Test Contributor",
      GIT_AUTHOR_EMAIL: "contributor@example.com",
      GIT_COMMITTER_NAME: "Test Contributor",
      GIT_COMMITTER_EMAIL: "contributor@example.com",
    },
  });
  if (res.status !== 0) {
    throw new Error(`git ${args.join(" ")} failed: ${res.stderr}`);
  }
  return res.stdout.trim();
}

function makeTempRepo(): { dir: string; baseSha: string } {
  const dir = mkdtempSync(path.join(tmpdir(), "dco-check-"));
  tempDirs.push(dir);
  git(dir, ["init", "-b", "main"]);
  writeFileSync(path.join(dir, "README.md"), "# base\n", "utf8");
  git(dir, ["add", "README.md"]);
  git(dir, ["commit", "-m", "chore: initial commit"]);
  const baseSha = git(dir, ["rev-parse", "HEAD"]);
  return { dir, baseSha };
}

afterEach(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop()!;
    rmSync(dir, { recursive: true, force: true });
  }
});

describe("check-dco", () => {
  it("validates Signed-off-by trailers strictly", () => {
    expect(hasValidDcoSignoff("feat: add check\n\nSigned-off-by: Ada Lovelace <ada@example.org>\n")).toBe(true);
    expect(hasValidDcoSignoff("feat: add check\r\n\r\nSigned-off-by: Ada Lovelace <ada@example.org>\r\n")).toBe(true);
    expect(hasValidDcoSignoff("feat: missing signoff\n")).toBe(false);
    expect(hasValidDcoSignoff("feat: bad email\n\nSigned-off-by: Ada Lovelace <not-an-email>\n")).toBe(false);
    expect(hasValidDcoSignoff("feat: missing name\n\nSigned-off-by: <ada@example.org>\n")).toBe(false);
  });

  it("passes when every non-merge commit in BASE..TIP is signed off", () => {
    const { dir, baseSha } = makeTempRepo();
    writeFileSync(path.join(dir, "a.txt"), "one\n", "utf8");
    git(dir, ["add", "a.txt"]);
    git(dir, ["commit", "-s", "-m", "feat: signed commit one"]);

    writeFileSync(path.join(dir, "b.txt"), "two\n", "utf8");
    git(dir, ["add", "b.txt"]);
    git(dir, ["commit", "-s", "-m", "feat: signed commit two"]);

    const tipSha = git(dir, ["rev-parse", "HEAD"]);
    const result = checkDcoRange({ tip: tipSha, base: baseSha, cwd: dir });
    expect(result.ok).toBe(true);
    expect(result.exitCode).toBe(0);
    expect(result.checkedCount).toBe(2);
    expect(result.unsigned).toEqual([]);
  });

  it("ignores merge commits without signoff when non-merge commits are signed", () => {
    const { dir, baseSha } = makeTempRepo();
    git(dir, ["checkout", "-b", "feature"]);
    writeFileSync(path.join(dir, "feat.txt"), "feature\n", "utf8");
    git(dir, ["add", "feat.txt"]);
    git(dir, ["commit", "-s", "-m", "feat: signed feature"]);

    git(dir, ["checkout", "main"]);
    writeFileSync(path.join(dir, "main.txt"), "main\n", "utf8");
    git(dir, ["add", "main.txt"]);
    git(dir, ["commit", "-s", "-m", "chore: signed main update"]);

    git(dir, ["merge", "--no-ff", "feature", "-m", "Merge branch 'feature'"]);
    const tipSha = git(dir, ["rev-parse", "HEAD"]);

    const result = checkDcoRange({ tip: tipSha, base: baseSha, cwd: dir });
    expect(result.ok).toBe(true);
    expect(result.exitCode).toBe(0);
    expect(result.checkedCount).toBe(2);
  });

  it("fails with remediation commands when an unsigned commit is present", () => {
    const { dir, baseSha } = makeTempRepo();
    writeFileSync(path.join(dir, "unsigned.txt"), "oops\n", "utf8");
    git(dir, ["add", "unsigned.txt"]);
    git(dir, ["commit", "-m", "fix: forgot signoff"]);

    const tipSha = git(dir, ["rev-parse", "HEAD"]);
    const out: string[] = [];
    const err: string[] = [];
    const code = main([tipSha, baseSha], {
      cwd: dir,
      stdout: (line) => out.push(line),
      stderr: (line) => err.push(line),
    });

    expect(code).toBe(1);
    const stderrText = err.join("\n");
    expect(stderrText).toContain("fix: forgot signoff");
    expect(stderrText).toContain("git commit --amend -s --no-edit");
    expect(stderrText).toContain("git rebase --signoff main");
  });

  it("wires dco-check into GitPulse .github/workflows/ci.yml with pinned actions and persist-credentials: false", () => {
    const ci = readFileSync(fileURLToPath(new URL("../.github/workflows/ci.yml", import.meta.url)), "utf8");
    const dcoStart = ci.indexOf("\n  dco-check:\n");
    expect(dcoStart).toBeGreaterThan(-1);
    const dcoJob = ci.slice(dcoStart);
    expect(dcoJob).toContain("name: DCO 1.1 Signoff Check");
    expect(dcoJob).toContain("fetch-depth: 0");
    expect(dcoJob).toContain("persist-credentials: false");
    expect(dcoJob).toContain('bun run check:dco "$TIP" "$BASE"');
    expect(unpinnedActions(dcoJob)).toEqual([]);
    expect(checkoutsPersistingCredentials(dcoJob)).toEqual([]);
  });
});

describe("check-dco.sh", () => {
  it("accepts commits that carry a valid Signed-off-by trailer", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "waylode-dco-pass-"));
    try {
      runGit(dir, ["init", "-b", "main"]);
      writeFileSync(path.join(dir, "a.txt"), "base\n");
      runGit(dir, ["add", "a.txt"]);
      runGit(dir, ["commit", "-m", "chore: base"]);
      const base = runGit(dir, ["rev-parse", "HEAD"]);

      writeFileSync(path.join(dir, "b.txt"), "signed\n");
      runGit(dir, ["add", "b.txt"]);
      runGit(dir, ["commit", "-s", "-m", "feat: signed change"]);
      const tip = runGit(dir, ["rev-parse", "HEAD"]);

      const res = spawnSync("bash", [SCRIPT, tip, base], { cwd: dir, encoding: "utf8" });
      expect(res.status).toBe(0);
      expect(res.stdout).toContain("all 1 non-merge commit(s) carry a valid DCO 1.1 Signed-off-by trailer");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });

  it("rejects commits missing a Signed-off-by trailer and prints fix instructions", () => {
    const dir = mkdtempSync(path.join(tmpdir(), "waylode-dco-fail-"));
    try {
      runGit(dir, ["init", "-b", "main"]);
      writeFileSync(path.join(dir, "a.txt"), "base\n");
      runGit(dir, ["add", "a.txt"]);
      runGit(dir, ["commit", "-m", "chore: base"]);
      const base = runGit(dir, ["rev-parse", "HEAD"]);

      writeFileSync(path.join(dir, "b.txt"), "unsigned\n");
      runGit(dir, ["add", "b.txt"]);
      runGit(dir, ["commit", "-m", "feat: unsigned change"]);
      const tip = runGit(dir, ["rev-parse", "HEAD"]);

      const res = spawnSync("bash", [SCRIPT, tip, base], { cwd: dir, encoding: "utf8" });
      expect(res.status).toBe(1);
      expect(res.stderr).toContain("MISSING Signed-off-by:");
      expect(res.stderr).toContain("git commit --amend -s --no-edit");
      expect(res.stderr).toContain("git rebase --signoff main");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
