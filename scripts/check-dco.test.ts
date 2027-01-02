// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { checkDcoRange, hasValidDcoSignoff, main } from "./check-dco.mjs";
import { checkoutsPersistingCredentials, unpinnedActions } from "./check-workflows.mjs";

const tempDirs: string[] = [];

/** Each of these runs up to sixteen git commands in turn; on Windows that alone took six seconds. */
const GIT_TEST_LIMIT_MS = 30_000;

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
  }, GIT_TEST_LIMIT_MS);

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
  }, GIT_TEST_LIMIT_MS);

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
  }, GIT_TEST_LIMIT_MS);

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
