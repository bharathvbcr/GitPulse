// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * End-to-end contract tests for `.githooks/pre-commit` and `.githooks/pre-merge-commit`.
 *
 * Verifies that:
 * - Staged `.rs` files run `rustfmt` checks and fail on formatting errors or missing `rustfmt`.
 * - Staged frontend/TypeScript files run `bun run check` and fail on errors or missing `bun`.
 * - Staged `.github/workflows/` files run `bun run check:workflows` and fail on lint errors (exit 1)
 *   or missing `actionlint` (exit 2) or missing `bun`.
 * - `.githooks/pre-merge-commit` stays focused on fast fixture identity checks without running
 *   staged-file linters on merge commits.
 * - `git commit --no-verify` bypasses staged-file check failures when explicitly requested.
 */
import { execFileSync } from "node:child_process";
import { chmodSync, mkdirSync, mkdtempSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";

const REPO_ROOT = fileURLToPath(new URL("..", import.meta.url));
const HOOKS = join(REPO_ROOT, ".githooks");

const hasBash = (() => {
  try {
    execFileSync("bash", ["-c", "exit 0"], { stdio: "ignore" });
    return true;
  } catch {
    return false;
  }
})();

const gitAvailable = (() => {
  try {
    execFileSync("git", ["--version"], { stdio: "ignore" });
    return true;
  } catch {
    return false;
  }
})();

const rustfmtAvailable = (() => {
  try {
    execFileSync("rustfmt", ["--version"], { stdio: "ignore" });
    return true;
  } catch {
    return false;
  }
})();

const dirs: string[] = [];

afterEach(() => {
  for (const dir of dirs.splice(0)) {
    rmSync(dir, { recursive: true, force: true });
  }
});

function git(cwd: string, args: string[], env: NodeJS.ProcessEnv = process.env): string {
  return execFileSync("git", args, { cwd, encoding: "utf8", env });
}

function initRepo(): string {
  const dir = mkdtempSync(join(tmpdir(), "gitpulse-pre-commit-"));
  dirs.push(dir);
  git(dir, ["init", "-q", "-b", "main"]);
  git(dir, ["config", "core.hooksPath", HOOKS]);
  git(dir, ["config", "commit.gpgsign", "false"]);
  git(dir, ["config", "user.name", "Ada"]);
  git(dir, ["config", "user.email", "ada@gitpulse.dev"]);
  return dir;
}

function writeRepoFile(dir: string, relPath: string, content: string): void {
  const fullPath = join(dir, relPath);
  mkdirSync(dirname(fullPath), { recursive: true });
  writeFileSync(fullPath, content);
}

function envWithCleanIdentity(extra: Record<string, string> = {}): NodeJS.ProcessEnv {
  const env: NodeJS.ProcessEnv = { ...process.env, ...extra };
  for (const key of ["GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL"]) {
    if (!(key in extra)) delete env[key];
  }
  return env;
}

function tryGit(
  dir: string,
  args: string[],
  env: NodeJS.ProcessEnv = envWithCleanIdentity(),
): { ok: boolean; status: number; stdout: string; stderr: string } {
  try {
    const stdout = git(dir, args, env);
    return { ok: true, status: 0, stdout, stderr: "" };
  } catch (error) {
    const e = error as { status?: number; stdout?: unknown; stderr?: unknown };
    return {
      ok: false,
      status: e.status ?? 1,
      stdout: String(e.stdout ?? ""),
      stderr: String(e.stderr ?? ""),
    };
  }
}

/**
 * Builds a minimal PATH directory containing symlinks to essential POSIX/git
 * binaries plus optional fake stubs, excluding tools we want to simulate as missing.
 */
function makeBinDir(stubs: Record<string, string>, includeTools: string[] = []): string {
  const binDir = mkdtempSync(join(tmpdir(), "gitpulse-hook-bin-"));
  dirs.push(binDir);
  const baseTools = ["bash", "git", "dirname", "sed", "tr", "head", "mktemp", "rm", "env", ...includeTools];
  for (const tool of baseTools) {
    if (tool in stubs) continue;
    try {
      const resolved = execFileSync("which", [tool], { encoding: "utf8" }).trim();
      if (resolved) {
        symlinkSync(resolved, join(binDir, tool));
      }
    } catch {
      // Optional tool not installed on host.
    }
  }
  for (const [name, script] of Object.entries(stubs)) {
    const target = join(binDir, name);
    writeFileSync(target, script);
    chmodSync(target, 0o755);
  }
  return binDir;
}

describe.skipIf(!gitAvailable || !hasBash)("pre-commit staged-file checks", { timeout: 30_000 }, () => {
  it.skipIf(!rustfmtAvailable)("fails when a staged .rs file has a rustfmt error and passes once formatted", () => {
    const dir = initRepo();
    writeRepoFile(dir, "src-tauri/Cargo.toml", '[package]\nname = "demo"\nversion = "0.1.0"\nedition = "2021"\n');
    writeRepoFile(dir, "src-tauri/src/lib.rs", "pub fn   badly_formatted(  x:i32)->i32{x+1}\n");
    git(dir, ["add", "--", "src-tauri/Cargo.toml", "src-tauri/src/lib.rs"]);

    const failed = tryGit(dir, ["commit", "-m", "unformatted rust"]);
    expect(failed.ok).toBe(false);
    expect(failed.status).not.toBe(0);
    expect(failed.stderr).toContain("Rust formatting check failed for src-tauri/src/lib.rs");
    expect(failed.stderr).toContain("cargo fmt --manifest-path src-tauri/Cargo.toml");
    expect(failed.stderr).toContain("git commit --no-verify");

    writeRepoFile(dir, "src-tauri/src/lib.rs", "pub fn badly_formatted(x: i32) -> i32 {\n    x + 1\n}\n");
    git(dir, ["add", "--", "src-tauri/src/lib.rs"]);

    const passed = tryGit(dir, ["commit", "-m", "formatted rust"]);
    expect(passed.ok, passed.stderr).toBe(true);
  });

  it("allows bypassing a staged formatting failure with git commit --no-verify", () => {
    const dir = initRepo();
    writeRepoFile(dir, "bad.rs", "pub fn   unformatted(){}\n");
    git(dir, ["add", "--", "bad.rs"]);

    const bypassed = tryGit(dir, ["commit", "--no-verify", "-m", "deliberate bypass"]);
    expect(bypassed.ok, bypassed.stderr).toBe(true);
  });

  it("reports clearly and fails when rustfmt is missing for a staged .rs file", () => {
    const dir = initRepo();
    writeRepoFile(dir, "lib.rs", "pub fn ok() {}\n");
    git(dir, ["add", "--", "lib.rs"]);

    const binDir = makeBinDir({});
    const result = tryGit(dir, ["commit", "-m", "rust without rustfmt"], envWithCleanIdentity({ PATH: binDir }));
    expect(result.ok).toBe(false);
    expect(result.stderr).toContain("rustfmt is not installed");
    expect(result.stderr).toContain("git commit --no-verify");
  });

  it("runs bun run check for staged frontend/TypeScript files and fails on error", () => {
    const dir = initRepo();
    writeRepoFile(dir, "src/App.svelte", "<script lang=\"ts\">const x: number = 'bad';</script>\n");
    git(dir, ["add", "--", "src/App.svelte"]);

    const failBin = makeBinDir({
      bun: '#!/usr/bin/env bash\necho "svelte-check error: Type string is not assignable to number" >&2\nexit 1\n',
    });
    const failed = tryGit(dir, ["commit", "-m", "bad svelte"], envWithCleanIdentity({ PATH: failBin }));
    expect(failed.ok).toBe(false);
    expect(failed.stderr).toContain("bun run check");
    expect(failed.stderr).toContain("git commit --no-verify");

    const passBin = makeBinDir({
      bun: '#!/usr/bin/env bash\n[ "$1" = "run" ] && [ "$2" = "check" ] && exit 0\nexit 99\n',
    });
    const passed = tryGit(dir, ["commit", "-m", "good svelte"], envWithCleanIdentity({ PATH: passBin }));
    expect(passed.ok, passed.stderr).toBe(true);
  });

  it("reports clearly and fails when bun is missing for a staged TypeScript file", () => {
    const dir = initRepo();
    writeRepoFile(dir, "src/index.ts", "export const ok = 1;\n");
    git(dir, ["add", "--", "src/index.ts"]);

    const binDir = makeBinDir({});
    const result = tryGit(dir, ["commit", "-m", "ts without bun"], envWithCleanIdentity({ PATH: binDir }));
    expect(result.ok).toBe(false);
    expect(result.stderr).toContain("bun is not installed");
    expect(result.stderr).toContain("git commit --no-verify");
  });

  it("runs bun run check:workflows for staged workflow files and fails on lint error or missing actionlint", () => {
    const dir = initRepo();
    writeRepoFile(dir, ".github/workflows/ci.yml", "name: CI\non: push\njobs: {}\n");
    git(dir, ["add", "--", ".github/workflows/ci.yml"]);

    const lintFailBin = makeBinDir({
      bun: '#!/usr/bin/env bash\necho "actionlint: syntax error" >&2\nexit 1\n',
    });
    const lintFailed = tryGit(dir, ["commit", "-m", "bad workflow"], envWithCleanIdentity({ PATH: lintFailBin }));
    expect(lintFailed.ok).toBe(false);
    expect(lintFailed.stderr).toContain("bun run check:workflows");
    expect(lintFailed.stderr).toContain("git commit --no-verify");

    const missingActionlintBin = makeBinDir({
      bun: '#!/usr/bin/env bash\necho "actionlint is not installed" >&2\nexit 2\n',
    });
    const missingTool = tryGit(
      dir,
      ["commit", "-m", "workflow without actionlint"],
      envWithCleanIdentity({ PATH: missingActionlintBin }),
    );
    expect(missingTool.ok).toBe(false);
    expect(missingTool.stderr).toContain("actionlint");
    expect(missingTool.stderr).toContain("bun run check:workflows");
    expect(missingTool.stderr).toContain("git commit --no-verify");

    const passBin = makeBinDir({
      bun: '#!/usr/bin/env bash\n[ "$1" = "run" ] && [ "$2" = "check:workflows" ] && exit 0\nexit 99\n',
    });
    const passed = tryGit(dir, ["commit", "-m", "good workflow"], envWithCleanIdentity({ PATH: passBin }));
    expect(passed.ok, passed.stderr).toBe(true);
  });

  it("keeps pre-merge-commit focused on fast identity checks without running staged-file linters", () => {
    const dir = initRepo();
    writeRepoFile(dir, "base.txt", "base\n");
    git(dir, ["add", "--", "base.txt"]);
    git(dir, ["commit", "-q", "-m", "base"], envWithCleanIdentity());

    git(dir, ["switch", "-q", "-c", "side"]);
    writeRepoFile(dir, "side.rs", "pub fn   unformatted_on_branch(){}\n");
    git(dir, ["add", "--", "side.rs"]);
    git(dir, ["commit", "--no-verify", "-q", "-m", "side rust"], envWithCleanIdentity());

    git(dir, ["switch", "-q", "main"]);
    writeRepoFile(dir, "main.ts", "export const x = 1;\n");
    git(dir, ["add", "--", "main.ts"]);
    git(dir, ["commit", "--no-verify", "-q", "-m", "main ts"], envWithCleanIdentity());

    // Even with neither bun nor rustfmt on PATH, a merge commit with a valid
    // identity must succeed cleanly because pre-merge-commit only checks identity.
    const binWithoutLinters = makeBinDir({});
    const mergeResult = tryGit(
      dir,
      ["merge", "--no-ff", "-m", "merge side", "side"],
      envWithCleanIdentity({ PATH: binWithoutLinters }),
    );
    expect(mergeResult.ok, mergeResult.stderr).toBe(true);
  });
});
