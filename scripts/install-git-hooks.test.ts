import { execFileSync, spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { HOOKS_DIR, installGitHooks, isCiEnvironment } from "./install-git-hooks.mjs";

const REPO_ROOT = fileURLToPath(new URL("..", import.meta.url));
const INSTALLER_SCRIPT = join(REPO_ROOT, "scripts", "install-git-hooks.mjs");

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

function makeTempDir(prefix = "gitpulse-hooks-install-"): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  dirs.push(dir);
  return dir;
}

function git(cwd: string, args: string[]): string {
  return execFileSync("git", args, { cwd, encoding: "utf8" }).trim();
}

function getLocalHooksPath(cwd: string): string | null {
  const result = spawnSync("git", ["config", "--local", "--get", "core.hooksPath"], {
    cwd,
    encoding: "utf8",
  });
  if (result.status !== 0) return null;
  return result.stdout.trim();
}

function initTempCheckout(): string {
  const dir = makeTempDir();
  git(dir, ["init", "-q", "-b", "main"]);
  mkdirSync(join(dir, HOOKS_DIR), { recursive: true });
  return dir;
}

describe("isCiEnvironment", () => {
  it("treats unset, empty, 0, and false as non-CI and true/1 as CI", () => {
    expect(isCiEnvironment({})).toBe(false);
    expect(isCiEnvironment({ CI: "" })).toBe(false);
    expect(isCiEnvironment({ CI: "0" })).toBe(false);
    expect(isCiEnvironment({ CI: "false" })).toBe(false);
    expect(isCiEnvironment({ CI: "FALSE" })).toBe(false);
    expect(isCiEnvironment({ CI: "true" })).toBe(true);
    expect(isCiEnvironment({ CI: "1" })).toBe(true);
  });
});

describe.skipIf(!gitAvailable)("scripts/install-git-hooks.mjs", { timeout: 30_000 }, () => {
  it("sets local core.hooksPath to .githooks on a fresh checkout and is idempotent", () => {
    const dir = initTempCheckout();
    expect(getLocalHooksPath(dir)).toBeNull();

    const first = installGitHooks({ cwd: dir, env: { ...process.env, CI: undefined } });
    expect(first.status).toBe("installed");
    expect(getLocalHooksPath(dir)).toBe(HOOKS_DIR);

    const second = installGitHooks({ cwd: dir, env: { ...process.env, CI: undefined } });
    expect(second.status).toBe("already-configured");
    expect(getLocalHooksPath(dir)).toBe(HOOKS_DIR);
  });

  it("does not overwrite a custom non-default core.hooksPath", () => {
    const dir = initTempCheckout();
    git(dir, ["config", "--local", "core.hooksPath", ".custom-hooks"]);

    const result = installGitHooks({ cwd: dir, env: { ...process.env, CI: undefined } });
    expect(result.status).toBe("skipped");
    expect(result.reason).toContain("preserving custom core.hooksPath");
    expect(getLocalHooksPath(dir)).toBe(".custom-hooks");
  });

  it("exits 0 without modifying git config when CI=true", () => {
    const dir = initTempCheckout();
    const run = spawnSync(process.execPath, [INSTALLER_SCRIPT], {
      cwd: dir,
      env: { ...process.env, CI: "true" },
      encoding: "utf8",
    });
    expect(run.status).toBe(0);
    expect(getLocalHooksPath(dir)).toBeNull();
  });

  it("exits 0 in a tarball directory without .git", () => {
    const dir = makeTempDir("gitpulse-tarball-");
    mkdirSync(join(dir, HOOKS_DIR), { recursive: true });
    const run = spawnSync(process.execPath, [INSTALLER_SCRIPT], {
      cwd: dir,
      env: { ...process.env, CI: undefined },
      encoding: "utf8",
    });
    expect(run.status).toBe(0);
  });

  it("exits 0 without throwing when git is unavailable", () => {
    const dir = initTempCheckout();
    const result = installGitHooks({
      cwd: dir,
      env: { ...process.env, CI: undefined },
      spawn: (() => ({
        pid: 0,
        output: [],
        stdout: "",
        stderr: "",
        status: null,
        signal: null,
        error: Object.assign(new Error("spawnSync git ENOENT"), { code: "ENOENT" }),
      })) as unknown as typeof spawnSync,
    });
    expect(result.status).toBe("skipped");
    expect(result.reason).toContain("git unavailable");
  });

  it("is wired into package.json (prepare and hooks:install) and .devcontainer/setup.sh", () => {
    const pkg = JSON.parse(readFileSync(join(REPO_ROOT, "package.json"), "utf8")) as {
      scripts?: Record<string, string>;
    };
    expect(pkg.scripts?.prepare).toBe("node scripts/install-git-hooks.mjs");
    expect(pkg.scripts?.["hooks:install"]).toBe("node scripts/install-git-hooks.mjs");

    const setupSh = readFileSync(join(REPO_ROOT, ".devcontainer", "setup.sh"), "utf8");
    expect(setupSh).toContain("scripts/install-git-hooks.mjs");
    expect(setupSh).toContain("core.hooksPath");
  });
});
