import { execFileSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { isCiEnvironment, main, setupGithooks } from "./setup-githooks.mjs";

const REPO_ROOT = fileURLToPath(new URL("..", import.meta.url));
const SETUP_SCRIPT = join(REPO_ROOT, "scripts", "setup-githooks.mjs");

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

function git(cwd: string, args: string[]): string {
  return execFileSync("git", args, { cwd, encoding: "utf8" });
}

function getLocalHooksPath(cwd: string): string | null {
  try {
    return git(cwd, ["config", "--local", "--get", "core.hooksPath"]).trim();
  } catch {
    return null;
  }
}

function envWithoutCi(extra: Record<string, string> = {}): NodeJS.ProcessEnv {
  const env: NodeJS.ProcessEnv = { ...process.env, ...extra };
  if (!("CI" in extra)) delete env.CI;
  return env;
}

describe("package.json prepare hook", () => {
  it("wires prepare to node scripts/setup-githooks.mjs", () => {
    const pkg = JSON.parse(readFileSync(join(REPO_ROOT, "package.json"), "utf8")) as {
      scripts?: Record<string, string>;
    };
    expect(pkg.scripts?.prepare).toBe("node scripts/setup-githooks.mjs");
  });

  it("answers --help with usage and exit 0", () => {
    const logged: string[] = [];
    const original = console.log;
    console.log = (...args: unknown[]) => void logged.push(args.join(" "));
    try {
      expect(main(["--help"])).toBe(0);
      expect(logged.join("\n")).toContain("Usage:");
    } finally {
      console.log = original;
    }
  });
});

describe("isCiEnvironment", () => {
  it("treats CI=1 and CI=true as CI, and unset/0/false/empty as local", () => {
    expect(isCiEnvironment({ CI: "1" })).toBe(true);
    expect(isCiEnvironment({ CI: "true" })).toBe(true);
    expect(isCiEnvironment({ CI: "TRUE" })).toBe(true);
    expect(isCiEnvironment({})).toBe(false);
    expect(isCiEnvironment({ CI: "" })).toBe(false);
    expect(isCiEnvironment({ CI: "0" })).toBe(false);
    expect(isCiEnvironment({ CI: "false" })).toBe(false);
  });
});

describe.skipIf(!gitAvailable)("setup-githooks", { timeout: 30_000 }, () => {
  it("sets local core.hooksPath to .githooks in a fresh clone", () => {
    const repo = makeTempDir("gitpulse-setup-fresh-");
    git(repo, ["init", "-q", "-b", "main"]);
    expect(getLocalHooksPath(repo)).toBeNull();

    const logs: string[] = [];
    const warnings: string[] = [];
    const result = setupGithooks({
      cwd: repo,
      env: envWithoutCi(),
      log: (msg) => logs.push(msg),
      warn: (msg) => warnings.push(msg),
    });

    expect(result).toEqual({ code: 0, action: "configured" });
    expect(getLocalHooksPath(repo)).toBe(".githooks");
    expect(warnings).toEqual([]);
    expect(logs.join("\n")).toContain(".githooks");
  });

  it("exits 0 silently when core.hooksPath is already .githooks", () => {
    const repo = makeTempDir("gitpulse-setup-already-");
    git(repo, ["init", "-q", "-b", "main"]);
    git(repo, ["config", "--local", "core.hooksPath", ".githooks"]);

    const logs: string[] = [];
    const warnings: string[] = [];
    const result = setupGithooks({
      cwd: repo,
      env: envWithoutCi(),
      log: (msg) => logs.push(msg),
      warn: (msg) => warnings.push(msg),
    });

    expect(result).toEqual({ code: 0, action: "already-configured" });
    expect(logs).toEqual([]);
    expect(warnings).toEqual([]);
    expect(getLocalHooksPath(repo)).toBe(".githooks");
  });

  it("configures core.hooksPath from inside a linked Git worktree", () => {
    const mainRepo = makeTempDir("gitpulse-setup-wt-main-");
    const linkedWt = join(makeTempDir("gitpulse-setup-wt-linked-"), "wt");
    git(mainRepo, ["init", "-q", "-b", "main"]);
    git(mainRepo, ["config", "user.name", "Ada"]);
    git(mainRepo, ["config", "user.email", "ada@gitpulse.dev"]);
    git(mainRepo, ["config", "commit.gpgsign", "false"]);
    writeFileSync(join(mainRepo, "README.md"), "hello\n");
    git(mainRepo, ["add", "README.md"]);
    git(mainRepo, ["commit", "-q", "-m", "init"]);
    git(mainRepo, ["worktree", "add", "-q", "-b", "feature", linkedWt]);

    expect(getLocalHooksPath(linkedWt)).toBeNull();
    const result = setupGithooks({
      cwd: linkedWt,
      env: envWithoutCi(),
      log: () => {},
      warn: () => {},
    });

    expect(result).toEqual({ code: 0, action: "configured" });
    expect(getLocalHooksPath(linkedWt)).toBe(".githooks");
    expect(getLocalHooksPath(mainRepo)).toBe(".githooks");
  });

  it("exits 0 without modifying Git config when CI=1 is set", () => {
    const repo = makeTempDir("gitpulse-setup-ci-");
    git(repo, ["init", "-q", "-b", "main"]);

    const output = execFileSync(process.execPath, [SETUP_SCRIPT], {
      cwd: repo,
      env: envWithoutCi({ CI: "1" }),
      encoding: "utf8",
    });

    expect(output).toBe("");
    expect(getLocalHooksPath(repo)).toBeNull();
  });

  it("preserves an existing custom core.hooksPath and prints a warning", () => {
    const repo = makeTempDir("gitpulse-setup-custom-");
    git(repo, ["init", "-q", "-b", "main"]);
    git(repo, ["config", "--local", "core.hooksPath", ".custom-hooks"]);

    const warnings: string[] = [];
    const result = setupGithooks({
      cwd: repo,
      env: envWithoutCi(),
      log: () => {},
      warn: (msg) => warnings.push(msg),
    });

    expect(result).toEqual({ code: 0, action: "preserved-custom" });
    expect(getLocalHooksPath(repo)).toBe(".custom-hooks");
    expect(warnings.join("\n")).toContain(".custom-hooks");
    expect(warnings.join("\n")).toContain(".githooks");
  });

  it("exits 0 cleanly outside a Git repository", () => {
    const nonGit = makeTempDir("gitpulse-setup-nongit-");
    const warnings: string[] = [];
    const result = setupGithooks({
      cwd: nonGit,
      env: envWithoutCi(),
      log: () => {},
      warn: (msg) => warnings.push(msg),
    });

    expect(result).toEqual({ code: 0, action: "skipped-not-worktree" });
    expect(warnings).toEqual([]);
  });

  it("exits 0 cleanly when git is unavailable", () => {
    const err = Object.assign(new Error("spawn git ENOENT"), { code: "ENOENT" });
    const result = setupGithooks({
      cwd: REPO_ROOT,
      env: envWithoutCi(),
      runGit: () => ({ status: null, stdout: "", stderr: "", error: err }),
      log: () => {},
      warn: () => {},
    });

    expect(result).toEqual({ code: 0, action: "skipped-no-git" });
  });
});
