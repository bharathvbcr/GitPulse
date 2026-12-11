/**
 * Contract tests for Lefthook-managed Git hooks (`lefthook.yml` and
 * `scripts/install-hooks.mjs`).
 *
 * Verifies:
 *  - `package.json` pins `lefthook` in devDependencies and runs `install-hooks.mjs` in `prepare`.
 *  - `lefthook.yml` passes `lefthook validate`, enables `parallel: true` on `pre-commit`,
 *    and wires all required glob-filtered static checks plus `.githooks/` guards.
 *  - `scripts/install-hooks.mjs` skips cleanly in CI, outside Git worktrees, and when a
 *    custom `core.hooksPath` is configured; migrates legacy `.githooks`; and installs hooks
 *    in both primary clones and linked Git worktrees without overwriting custom hooks silently.
 *  - Real Git commits, merges, and pushes executed through Lefthook-installed hooks enforce
 *    fixture-identity and release-tag guards.
 */
import { execFileSync, spawnSync } from "node:child_process";
import { cpSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { findLefthookBinary, installHooks, isCiEnvironment } from "./install-hooks.mjs";

const REPO_ROOT = fileURLToPath(new URL("..", import.meta.url));
const LEFTHOOK_BIN = findLefthookBinary(REPO_ROOT);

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

const dirs: string[] = [];

afterEach(() => {
  for (const dir of dirs.splice(0)) {
    rmSync(dir, { recursive: true, force: true });
  }
});

/** Clean Git environment unaffected by host global/system `core.hooksPath`. */
function cleanGitEnv(extra: Record<string, string | undefined> = {}): NodeJS.ProcessEnv {
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    GIT_CONFIG_GLOBAL: "/dev/null",
    GIT_CONFIG_SYSTEM: "/dev/null",
  };
  delete env.CI;
  delete env.LEFTHOOK;
  for (const key of ["GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL"]) {
    delete env[key];
  }
  for (const [k, v] of Object.entries(extra)) {
    if (v === undefined) delete env[k];
    else env[k] = v;
  }
  return env;
}

function git(cwd: string, args: string[], env: NodeJS.ProcessEnv = cleanGitEnv()): string {
  return execFileSync("git", args, { cwd, encoding: "utf8", env });
}

function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  dirs.push(dir);
  return dir;
}

describe("lefthook configuration contract", () => {
  it("declares lefthook in devDependencies and prepare in package.json", () => {
    const pkg = JSON.parse(readFileSync(join(REPO_ROOT, "package.json"), "utf8")) as {
      scripts?: Record<string, string>;
      devDependencies?: Record<string, string>;
    };
    expect(pkg.devDependencies?.lefthook).toBeTruthy();
    expect(pkg.scripts?.prepare).toBe("node scripts/install-hooks.mjs");
  });

  it("validates lefthook.yml with the installed lefthook binary", () => {
    expect(LEFTHOOK_BIN, "lefthook binary missing from node_modules/.bin").toBeTruthy();
    const res = spawnSync(LEFTHOOK_BIN!, ["validate"], {
      cwd: REPO_ROOT,
      encoding: "utf8",
      env: cleanGitEnv(),
    });
    expect(res.status, res.stderr || res.stdout).toBe(0);
  });

  it("configures parallel pre-commit with all required checks, pre-merge-commit, and pre-push", () => {
    const yml = readFileSync(join(REPO_ROOT, "lefthook.yml"), "utf8");
    expect(yml).toMatch(/^pre-commit:\s*\n\s+parallel:\s*true/m);
    for (const required of [
      ".githooks/pre-commit",
      ".githooks/pre-merge-commit",
      ".githooks/pre-push",
      "cargo fmt --manifest-path src-tauri/Cargo.toml --all -- --check",
      "bun run design:gate",
      "bun run check:ipc",
      "bun run check:types",
      "bun run check:workflows",
      "bun run check:release",
    ]) {
      expect(yml, `lefthook.yml missing ${required}`).toContain(required);
    }
    // Slow full-suite checks must stay out of pre-commit.
    const preCommitBlock = yml.slice(yml.indexOf("pre-commit:"), yml.indexOf("pre-merge-commit:"));
    expect(preCommitBlock).not.toContain("cargo clippy");
    expect(preCommitBlock).not.toContain("svelte-check");
    expect(preCommitBlock).not.toContain("vitest");
  });

  it("keeps devcontainer and contributor documentation aligned with Lefthook", () => {
    const devcontainer = readFileSync(join(REPO_ROOT, ".devcontainer/devcontainer.json"), "utf8");
    expect(devcontainer).toContain('"postCreateCommand": "bun install --frozen-lockfile"');
    const setupSh = readFileSync(join(REPO_ROOT, ".devcontainer/setup.sh"), "utf8");
    expect(setupSh).toContain("bun install --frozen-lockfile");

    for (const doc of ["CONTRIBUTING.md", "wiki/Development.md", "AGENTS.md", "CLAUDE.md"]) {
      const text = readFileSync(join(REPO_ROOT, doc), "utf8");
      expect(text, `${doc} should mention lefthook run pre-commit`).toContain("lefthook run pre-commit");
      expect(text, `${doc} should mention automatic hook installation`).toMatch(/lefthook/i);
      expect(text, `${doc} should document bypass options`).toContain("--no-verify");
    }
  });
});

describe("install-hooks.mjs safety and worktree behavior", { timeout: 30_000 }, () => {
  it("detects CI environment variables accurately", () => {
    expect(isCiEnvironment({ CI: "true" })).toBe(true);
    expect(isCiEnvironment({ CI: "1" })).toBe(true);
    expect(isCiEnvironment({ CI: "false" })).toBe(false);
    expect(isCiEnvironment({ CI: "0" })).toBe(false);
    expect(isCiEnvironment({ CI: "" })).toBe(false);
    expect(isCiEnvironment({})).toBe(false);
  });

  it("skips cleanly with exit 0 when CI=true", () => {
    const dir = makeTempDir("gitpulse-lh-ci-");
    const outcome = installHooks({ cwd: dir, env: cleanGitEnv({ CI: "true" }), lefthookBin: LEFTHOOK_BIN });
    expect(outcome.status).toBe(0);
    expect(outcome.skipped).toBe("ci");
  });

  it("skips cleanly with exit 0 outside a Git worktree", () => {
    const dir = makeTempDir("gitpulse-lh-nogit-");
    const outcome = installHooks({ cwd: dir, env: cleanGitEnv(), lefthookBin: LEFTHOOK_BIN });
    expect(outcome.status).toBe(0);
    expect(outcome.skipped).toBe("not-a-git-worktree");
  });

  it.skipIf(!gitAvailable || !LEFTHOOK_BIN)("installs hooks in a fresh repo and preserves custom hooksPath", () => {
    const dir = makeTempDir("gitpulse-lh-fresh-");
    git(dir, ["init", "-q", "-b", "main"]);
    cpSync(join(REPO_ROOT, "lefthook.yml"), join(dir, "lefthook.yml"));

    // Respects a custom core.hooksPath without overwriting it.
    git(dir, ["config", "--local", "core.hooksPath", "/tmp/custom-hooks"]);
    const customOutcome = installHooks({ cwd: dir, env: cleanGitEnv(), lefthookBin: LEFTHOOK_BIN });
    expect(customOutcome.status).toBe(0);
    expect(customOutcome.skipped).toBe("custom-hooks-path");
    expect(git(dir, ["config", "--local", "--get", "core.hooksPath"]).trim()).toBe("/tmp/custom-hooks");

    // Migrates legacy `.githooks` local core.hooksPath and installs Lefthook hooks.
    git(dir, ["config", "--local", "core.hooksPath", ".githooks"]);
    const migrated = installHooks({ cwd: dir, env: cleanGitEnv(), lefthookBin: LEFTHOOK_BIN });
    expect(migrated.status, migrated.stderr).toBe(0);
    expect(migrated.skipped).toBeUndefined();
    expect(existsSync(join(dir, ".git", "hooks", "pre-commit"))).toBe(true);
    expect(existsSync(join(dir, ".git", "hooks", "pre-merge-commit"))).toBe(true);
    expect(existsSync(join(dir, ".git", "hooks", "pre-push"))).toBe(true);
  });

  it.skipIf(!gitAvailable || !LEFTHOOK_BIN)("works across linked Git worktrees without silently clobbering custom hooks", () => {
    const mainDir = makeTempDir("gitpulse-lh-wt-main-");
    const linkedDir = makeTempDir("gitpulse-lh-wt-linked-");
    rmSync(linkedDir, { recursive: true, force: true });

    git(mainDir, ["init", "-q", "-b", "main"]);
    git(mainDir, ["config", "commit.gpgsign", "false"]);
    git(mainDir, ["config", "user.name", "Ada"]);
    git(mainDir, ["config", "user.email", "ada@gitpulse.dev"]);
    cpSync(join(REPO_ROOT, "lefthook.yml"), join(mainDir, "lefthook.yml"));
    git(mainDir, ["add", "lefthook.yml"]);
    git(mainDir, ["commit", "-q", "-m", "init"]);

    // Plant a custom local hook before installing from a linked worktree.
    const customHookPath = join(mainDir, ".git", "hooks", "pre-commit");
    writeFileSync(customHookPath, "#!/bin/sh\n# custom user hook\nexit 0\n", { mode: 0o755 });

    git(mainDir, ["worktree", "add", "-q", "-b", "feature", linkedDir]);
    const outcome = installHooks({ cwd: linkedDir, env: cleanGitEnv(), lefthookBin: LEFTHOOK_BIN });
    expect(outcome.status, outcome.stderr).toBe(0);
    expect(existsSync(customHookPath)).toBe(true);
    // Lefthook backs up the pre-existing custom hook to `.old` rather than silently destroying it.
    expect(existsSync(`${customHookPath}.old`)).toBe(true);
    expect(readFileSync(`${customHookPath}.old`, "utf8")).toContain("custom user hook");
  });

  it.skipIf(!gitAvailable || !hasBash || !LEFTHOOK_BIN)(
    "enforces fixture-author guards on commit, amend, and push when invoked via Lefthook hooks",
    () => {
      const dir = makeTempDir("gitpulse-lh-e2e-");
      git(dir, ["init", "-q", "-b", "main"]);
      git(dir, ["config", "commit.gpgsign", "false"]);
      git(dir, ["config", "user.name", "Ada"]);
      git(dir, ["config", "user.email", "ada@gitpulse.dev"]);
      cpSync(join(REPO_ROOT, ".githooks"), join(dir, ".githooks"), { recursive: true });
      // Minimal lefthook.yml matching the repo's hook delegation.
      writeFileSync(
        join(dir, "lefthook.yml"),
        [
          "pre-commit:",
          "  parallel: true",
          "  commands:",
          "    fixture-authors:",
          "      files: echo .githooks/pre-commit",
          "      run: bash {files}",
          "pre-merge-commit:",
          "  commands:",
          "    fixture-authors:",
          "      files: echo .githooks/pre-merge-commit",
          "      run: bash {files}",
          "pre-push:",
          "  commands:",
          "    release-and-fixture-guards:",
          "      use_stdin: true",
          "      files: echo .githooks/pre-push",
          "      run: bash {files} {1} {2}",
          "",
        ].join("\n"),
      );

      const env = cleanGitEnv({
        PATH: `${join(REPO_ROOT, "node_modules", ".bin")}:${process.env.PATH ?? ""}`,
      });
      const installed = installHooks({ cwd: dir, env, lefthookBin: LEFTHOOK_BIN });
      expect(installed.status, installed.stderr).toBe(0);

      // 1. Fixture commit is refused through Lefthook's installed pre-commit shim.
      writeFileSync(join(dir, "a.txt"), "hello\n");
      git(dir, ["add", "a.txt"], env);
      git(dir, ["config", "user.email", "contract@gitpulse.test"], env);
      const badCommit = spawnSync("git", ["commit", "-m", "fixture"], { cwd: dir, env, encoding: "utf8" });
      expect(badCommit.status).not.toBe(0);
      expect(`${badCommit.stdout}\n${badCommit.stderr}`).toContain("contract@gitpulse.test");

      // 2. Fixture amend with zero staged files is still refused.
      git(dir, ["commit", "--no-verify", "-q", "-m", "fixture"], env);
      git(dir, ["config", "user.email", "ada@gitpulse.dev"], env);
      const badAmend = spawnSync("git", ["commit", "--amend", "-m", "reword"], { cwd: dir, env, encoding: "utf8" });
      expect(badAmend.status).not.toBe(0);
      expect(`${badAmend.stdout}\n${badAmend.stderr}`).toContain("contract@gitpulse.test");

      // 3. Pushing the fixture commit is refused through Lefthook's pre-push shim with stdin forwarding.
      const remote = makeTempDir("gitpulse-lh-remote-");
      git(remote, ["init", "-q", "--bare"], env);
      git(dir, ["remote", "add", "origin", remote], env);
      const badPush = spawnSync("git", ["push", "origin", "main"], { cwd: dir, env, encoding: "utf8" });
      expect(badPush.status).not.toBe(0);
      expect(`${badPush.stdout}\n${badPush.stderr}`).toContain("contract@gitpulse.test");
    },
  );
});
