// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const SCRIPT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "check-dco.sh");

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
