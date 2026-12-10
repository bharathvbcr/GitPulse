import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { isRepoHooksPath, isTruthyCi, main, setupGitHooks } from "./setup-git-hooks.mjs";

const REPO_ROOT = fileURLToPath(new URL("..", import.meta.url));
const SCRIPT_PATH = path.join(REPO_ROOT, "scripts", "setup-git-hooks.mjs");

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
  const dir = mkdtempSync(path.join(tmpdir(), prefix));
  dirs.push(dir);
  return dir;
}

function cleanEnv(extra: Record<string, string | undefined> = {}): NodeJS.ProcessEnv {
  const env: NodeJS.ProcessEnv = { ...process.env };
  delete env.CI;
  // Isolate from any global git config on the host (e.g. a user's own core.hooksPath).
  env.GIT_CONFIG_GLOBAL = "/dev/null";
  env.GIT_CONFIG_NOSYSTEM = "1";
  for (const [k, v] of Object.entries(extra)) {
    if (v === undefined) delete env[k];
    else env[k] = v;
  }
  return env;
}

function initRepo(withHooksDir = true): string {
  const dir = makeTempDir("gitpulse-setup-hooks-");
  execFileSync("git", ["init", "-q", "-b", "main"], { cwd: dir, env: cleanEnv() });
  if (withHooksDir) {
    mkdirSync(path.join(dir, ".githooks"), { recursive: true });
  }
  return dir;
}

function readHooksPath(dir: string, env: NodeJS.ProcessEnv = cleanEnv()): string | null {
  try {
    return execFileSync("git", ["config", "--get", "core.hooksPath"], {
      cwd: dir,
      env,
      encoding: "utf8",
    }).trim();
  } catch {
    return null;
  }
}

describe("setup-git-hooks helpers", () => {
  it("recognizes truthy CI values and ignores empty/false/0", () => {
    expect(isTruthyCi("true")).toBe(true);
    expect(isTruthyCi("1")).toBe(true);
    expect(isTruthyCi("TRUE")).toBe(true);
    expect(isTruthyCi(undefined)).toBe(false);
    expect(isTruthyCi("")).toBe(false);
    expect(isTruthyCi("0")).toBe(false);
    expect(isTruthyCi("false")).toBe(false);
    expect(isTruthyCi("FALSE")).toBe(false);
  });

  it("recognizes .githooks spellings", () => {
    expect(isRepoHooksPath(".githooks")).toBe(true);
    expect(isRepoHooksPath("./.githooks")).toBe(true);
    expect(isRepoHooksPath(".githooks/")).toBe(true);
    expect(isRepoHooksPath(".custom-hooks")).toBe(false);
  });

  it("answers --help with usage and exit 0, and rejects unknown args with exit 2", () => {
    const out: string[] = [];
    const err: string[] = [];
    expect(main(["--help"], { log: (m) => out.push(m), warn: (m) => err.push(m) })).toBe(0);
    expect(out.join("\n")).toContain("Usage:");
    expect(err).toEqual([]);

    expect(main(["--unknown"], { log: (m) => out.push(m), warn: (m) => err.push(m) })).toBe(2);
    expect(err.join("\n")).toContain("unknown argument");
  });
});

describe("repository hook wiring", () => {
  it("wires scripts/setup-git-hooks.mjs to package.json prepare without adding dependencies", () => {
    const pkg = JSON.parse(readFileSync(path.join(REPO_ROOT, "package.json"), "utf8")) as {
      scripts: Record<string, string>;
      dependencies?: Record<string, string>;
      devDependencies?: Record<string, string>;
    };
    expect(pkg.scripts.prepare).toBe("node scripts/setup-git-hooks.mjs");
    for (const manager of ["husky", "lefthook", "simple-git-hooks", "lint-staged"]) {
      expect(pkg.dependencies?.[manager]).toBeUndefined();
      expect(pkg.devDependencies?.[manager]).toBeUndefined();
    }
  });

  it("calls scripts/setup-git-hooks.mjs from .devcontainer/setup.sh", () => {
    const setupSh = readFileSync(path.join(REPO_ROOT, ".devcontainer/setup.sh"), "utf8");
    expect(setupSh).toContain("scripts/setup-git-hooks.mjs");
  });
});

describe.skipIf(!gitAvailable)("setup-git-hooks runtime behavior", { timeout: 30_000 }, () => {
  it("configures core.hooksPath to .githooks in a fresh clone and is idempotent", () => {
    const dir = initRepo(true);
    const logs: string[] = [];
    const first = setupGitHooks({ cwd: dir, env: cleanEnv(), log: (m) => logs.push(m) });
    expect(first).toEqual({ status: "configured", hooksPath: ".githooks" });
    expect(readHooksPath(dir)).toBe(".githooks");
    expect(logs).toEqual([]);

    const second = setupGitHooks({ cwd: dir, env: cleanEnv(), log: (m) => logs.push(m) });
    expect(second).toEqual({ status: "already-configured", hooksPath: ".githooks" });
    expect(readHooksPath(dir)).toBe(".githooks");
    expect(logs).toEqual([]);
  });

  it("skips silently and leaves git config untouched when CI=true", () => {
    const dir = initRepo(true);
    const logs: string[] = [];
    const res = setupGitHooks({ cwd: dir, env: cleanEnv({ CI: "true" }), log: (m) => logs.push(m) });
    expect(res).toEqual({ status: "skipped-ci" });
    expect(readHooksPath(dir)).toBeNull();
    expect(logs).toEqual([]);
  });

  it("skips silently when git is unavailable", () => {
    const dir = initRepo(true);
    const res = setupGitHooks({ cwd: dir, env: cleanEnv(), gitBin: "nonexistent-git-binary-xyz" });
    expect(res).toEqual({ status: "skipped-no-git" });
    expect(readHooksPath(dir)).toBeNull();
  });

  it("skips silently outside a Git worktree", () => {
    const dir = makeTempDir("gitpulse-no-git-");
    const logs: string[] = [];
    const res = setupGitHooks({ cwd: dir, env: cleanEnv(), log: (m) => logs.push(m) });
    expect(res).toEqual({ status: "skipped-not-worktree" });
    expect(logs).toEqual([]);
  });

  it("preserves an existing custom core.hooksPath and prints an informational notice", () => {
    const dir = initRepo(true);
    execFileSync("git", ["config", "core.hooksPath", ".my-custom-hooks"], { cwd: dir, env: cleanEnv() });
    const logs: string[] = [];
    const res = setupGitHooks({ cwd: dir, env: cleanEnv(), log: (m) => logs.push(m) });
    expect(res).toEqual({ status: "preserved-custom", hooksPath: ".my-custom-hooks" });
    expect(readHooksPath(dir)).toBe(".my-custom-hooks");
    expect(logs.join("\n")).toContain(".my-custom-hooks");
    expect(logs.join("\n")).toContain("git config core.hooksPath .githooks");
  });

  it("exits 0 when invoked as a CLI subprocess in a fresh repo", () => {
    const dir = initRepo(true);
    execFileSync(process.execPath, [SCRIPT_PATH], { cwd: dir, env: cleanEnv(), encoding: "utf8" });
    expect(readHooksPath(dir)).toBe(".githooks");
  });
});
