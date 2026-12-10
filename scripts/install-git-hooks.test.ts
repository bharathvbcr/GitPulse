import { execFileSync } from "node:child_process";
import { copyFileSync, existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { installGitHooks, isCiEnv, resolveLefthookBin } from "./install-git-hooks.mjs";

const REPO_ROOT = fileURLToPath(new URL("..", import.meta.url));
const LEFTHOOK_YML = join(REPO_ROOT, "lefthook.yml");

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

function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  dirs.push(dir);
  return dir;
}

function cleanGitEnv(dir: string, extra: Record<string, string | undefined> = {}): NodeJS.ProcessEnv {
  const emptyConfig = join(dir, ".empty-gitconfig");
  writeFileSync(emptyConfig, "");
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    GIT_CONFIG_GLOBAL: emptyConfig,
    GIT_CONFIG_NOSYSTEM: "1",
  };
  delete env.CI;
  for (const [k, v] of Object.entries(extra)) {
    if (v === undefined) delete env[k];
    else env[k] = v;
  }
  return env;
}

describe("install-git-hooks", () => {
  it("detects CI environment values accurately", () => {
    expect(isCiEnv({})).toBe(false);
    expect(isCiEnv({ CI: "" })).toBe(false);
    expect(isCiEnv({ CI: "0" })).toBe(false);
    expect(isCiEnv({ CI: "false" })).toBe(false);
    expect(isCiEnv({ CI: "FALSE" })).toBe(false);
    expect(isCiEnv({ CI: "true" })).toBe(true);
    expect(isCiEnv({ CI: "1" })).toBe(true);
  });

  it("skips cleanly with exit 0 when CI=true", () => {
    const dir = makeTempDir("gitpulse-hooks-ci-");
    const result = installGitHooks({ cwd: dir, env: cleanGitEnv(dir, { CI: "true" }) });
    expect(result.status).toBe(0);
    expect(result.skipped).toBe("CI");
  });

  it.skipIf(!gitAvailable)("skips cleanly with exit 0 outside a Git repository", () => {
    const dir = makeTempDir("gitpulse-hooks-nogit-");
    const result = installGitHooks({ cwd: dir, env: cleanGitEnv(dir) });
    expect(result.status).toBe(0);
    expect(result.skipped).toBe("not-a-git-repo");
  });

  it.skipIf(!gitAvailable)("skips cleanly with exit 0 when core.hooksPath is configured", () => {
    const dir = makeTempDir("gitpulse-hooks-custom-");
    const env = cleanGitEnv(dir);
    execFileSync("git", ["init", "-q", "-b", "main"], { cwd: dir, env });
    execFileSync("git", ["config", "core.hooksPath", ".custom-hooks"], { cwd: dir, env });
    const result = installGitHooks({ cwd: dir, env });
    expect(result.status).toBe(0);
    expect(result.skipped).toBe("custom-hooks-path:.custom-hooks");
    expect(existsSync(join(dir, ".git", "hooks", "pre-commit"))).toBe(false);
  });

  it.skipIf(!gitAvailable)("installs Lefthook hooks in a fresh Git repository and exits 0", () => {
    const lefthookBin = resolveLefthookBin(REPO_ROOT);
    expect(lefthookBin, "lefthook binary should be installed in node_modules/.bin").not.toBeNull();

    const dir = makeTempDir("gitpulse-hooks-fresh-");
    const env = cleanGitEnv(dir);
    execFileSync("git", ["init", "-q", "-b", "main"], { cwd: dir, env });
    copyFileSync(LEFTHOOK_YML, join(dir, "lefthook.yml"));

    const result = installGitHooks({ cwd: dir, env, lefthookBin: lefthookBin ?? undefined });
    expect(result.status, result.stderr).toBe(0);
    expect(result.skipped).toBeUndefined();
    for (const hook of ["pre-commit", "pre-merge-commit", "pre-push"]) {
      expect(existsSync(join(dir, ".git", "hooks", hook)), `${hook} hook was not installed`).toBe(true);
    }
  });
});
