/**
 * Contract tests for automatic Git hook installation (`scripts/setup-githooks.mjs`)
 * and staged-file check dispatch in `.githooks/pre-commit` / `.githooks/pre-merge-commit`.
 */
import { execFileSync, spawnSync } from "node:child_process";
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { isCiEnv, main as setupMain, setupGithooks } from "./setup-githooks.mjs";

const REPO_ROOT = fileURLToPath(new URL("..", import.meta.url));
const HOOKS_DIR = join(REPO_ROOT, ".githooks");
const SETUP_SCRIPT = join(REPO_ROOT, "scripts", "setup-githooks.mjs");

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

function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(join(tmpdir(), prefix));
  dirs.push(dir);
  return dir;
}

function cleanEnv(extra: Record<string, string | undefined> = {}): NodeJS.ProcessEnv {
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    GIT_CONFIG_GLOBAL: process.platform === "win32" ? "NUL" : "/dev/null",
    GIT_CONFIG_NOSYSTEM: "1",
  };
  for (const key of ["CI", "GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL"]) {
    delete env[key];
  }
  for (const [key, value] of Object.entries(extra)) {
    if (value === undefined) delete env[key];
    else env[key] = value;
  }
  return env;
}

function runCmd(
  cwd: string,
  program: string,
  args: string[],
  env: NodeJS.ProcessEnv = cleanEnv(),
): { status: number; stdout: string; stderr: string } {
  const result = spawnSync(program, args, {
    cwd,
    encoding: "utf8",
    env,
    stdio: ["ignore", "pipe", "pipe"],
  });
  return {
    status: result.status ?? -1,
    stdout: result.stdout ?? "",
    stderr: result.stderr ?? "",
  };
}

function git(cwd: string, args: string[], env: NodeJS.ProcessEnv = cleanEnv()): string {
  return execFileSync("git", args, { cwd, encoding: "utf8", env });
}

function writeFileEnsureDir(filePath: string, content: string): void {
  mkdirSync(dirname(filePath), { recursive: true });
  writeFileSync(filePath, content);
}

describe("wiring in package.json and .devcontainer/setup.sh", () => {
  it("wires scripts/setup-githooks.mjs into package.json prepare", () => {
    const pkg = JSON.parse(readFileSync(join(REPO_ROOT, "package.json"), "utf8")) as {
      scripts?: Record<string, string>;
    };
    expect(pkg.scripts?.prepare).toBe("node scripts/setup-githooks.mjs");
  });

  it("invokes scripts/setup-githooks.mjs during devcontainer setup", () => {
    const setupSh = readFileSync(join(REPO_ROOT, ".devcontainer", "setup.sh"), "utf8");
    expect(setupSh).toContain("scripts/setup-githooks.mjs");
  });
});

describe("scripts/setup-githooks.mjs", () => {
  it("recognizes truthy and falsy CI values", () => {
    expect(isCiEnv({ CI: "true" })).toBe(true);
    expect(isCiEnv({ CI: "1" })).toBe(true);
    expect(isCiEnv({ CI: "yes" })).toBe(true);
    expect(isCiEnv({ CI: "false" })).toBe(false);
    expect(isCiEnv({ CI: "0" })).toBe(false);
    expect(isCiEnv({ CI: "" })).toBe(false);
    expect(isCiEnv({})).toBe(false);
  });

  it("answers --help and -h with usage and exit 0, and rejects unknown flags", () => {
    const logs: string[] = [];
    const origLog = console.log;
    const origErr = console.error;
    console.log = (...args: unknown[]) => void logs.push(args.join(" "));
    console.error = () => {};
    try {
      expect(setupMain(["--help"])).toBe(0);
      expect(setupMain(["-h"])).toBe(0);
      expect(logs.join("\n")).toContain("Usage:");
      expect(setupMain(["--unknown"])).toBe(2);
    } finally {
      console.log = origLog;
      console.error = origErr;
    }
  });

  it.skipIf(!gitAvailable)("configures core.hooksPath to .githooks and is idempotent", () => {
    const repo = makeTempDir("gitpulse-setup-hooks-");
    git(repo, ["init", "-q", "-b", "main"]);
    mkdirSync(join(repo, ".githooks"));

    const first = runCmd(repo, process.execPath, [SETUP_SCRIPT]);
    expect(first.status, first.stderr).toBe(0);
    expect(first.stdout).toContain("configured core.hooksPath to .githooks");
    expect(git(repo, ["config", "--get", "core.hooksPath"]).trim()).toBe(".githooks");

    const second = runCmd(repo, process.execPath, [SETUP_SCRIPT]);
    expect(second.status, second.stderr).toBe(0);
    expect(second.stdout.trim()).toBe("");
    expect(second.stderr.trim()).toBe("");
    expect(git(repo, ["config", "--get", "core.hooksPath"]).trim()).toBe(".githooks");
  });

  it.skipIf(!gitAvailable)("skips without modifying git config when CI is set", () => {
    const repo = makeTempDir("gitpulse-setup-ci-");
    git(repo, ["init", "-q", "-b", "main"]);
    mkdirSync(join(repo, ".githooks"));

    const res = runCmd(repo, process.execPath, [SETUP_SCRIPT], cleanEnv({ CI: "true" }));
    expect(res.status, res.stderr).toBe(0);
    const getCfg = runCmd(repo, "git", ["config", "--get", "core.hooksPath"]);
    expect(getCfg.status).toBe(1);
    expect(getCfg.stdout.trim()).toBe("");
  });

  it("exits 0 without error outside a Git worktree", () => {
    const nonGit = makeTempDir("gitpulse-setup-nongit-");
    const result = setupGithooks({ cwd: nonGit, env: cleanEnv() });
    expect(result.code).toBe(0);
    expect(result.outcome).toBe("skipped-not-git");
  });

  it.skipIf(!gitAvailable)("warns and preserves an existing custom core.hooksPath", () => {
    const repo = makeTempDir("gitpulse-setup-custom-");
    git(repo, ["init", "-q", "-b", "main"]);
    mkdirSync(join(repo, ".githooks"));
    git(repo, ["config", "core.hooksPath", ".custom-hooks"]);

    const res = runCmd(repo, process.execPath, [SETUP_SCRIPT]);
    expect(res.status).toBe(0);
    expect(res.stderr).toContain("warning");
    expect(res.stderr).toContain(".custom-hooks");
    expect(git(repo, ["config", "--get", "core.hooksPath"]).trim()).toBe(".custom-hooks");
  });
});

interface StubRepo {
  dir: string;
  logFile: string;
  binDir: string;
}

function initWaylodeStubRepo(): StubRepo {
  const dir = makeTempDir("gitpulse-precommit-dispatch-");
  const binDir = join(dir, ".stub-bin");
  const logFile = join(dir, ".stub-invocations.log");
  mkdirSync(binDir, { recursive: true });
  mkdirSync(join(dir, "scripts"), { recursive: true });
  writeFileSync(join(dir, "package.json"), JSON.stringify({ name: "waylode", version: "0.2.0-beta.2" }, null, 2) + "\n");
  writeFileSync(join(dir, ".gitignore"), ".stub-bin/\n.stub-invocations.log\n");

  const stubScript = `#!/usr/bin/env bash
set -euo pipefail
cmd="$(basename "$0") $*"
printf '%s\\n' "$cmd" >> "${logFile}"
if [ -n "\${STUB_FAIL_PATTERN:-}" ] && printf '%s' "$cmd" | grep -Eq "\${STUB_FAIL_PATTERN}"; then
  echo "stub failure for: $cmd" >&2
  exit 1
fi
exit 0
`;

  for (const tool of ["cargo", "bun"]) {
    const toolPath = join(binDir, tool);
    writeFileSync(toolPath, stubScript);
    chmodSync(toolPath, 0o755);
  }

  git(dir, ["init", "-q", "-b", "main"]);
  git(dir, ["config", "core.hooksPath", HOOKS_DIR]);
  git(dir, ["config", "commit.gpgsign", "false"]);
  git(dir, ["config", "user.name", "Ada"]);
  git(dir, ["config", "user.email", "ada@gitpulse.dev"]);
  git(dir, ["add", "--", "package.json", ".gitignore"]);
  git(dir, ["commit", "--no-verify", "-q", "-m", "initial"]);

  return { dir, logFile, binDir };
}

function readInvocations(logFile: string): string[] {
  try {
    return readFileSync(logFile, "utf8")
      .split("\n")
      .map((line) => line.trim())
      .filter(Boolean);
  } catch {
    return [];
  }
}

describe.skipIf(!gitAvailable || !hasBash || process.platform === "win32")(
  "pre-commit staged-file dispatch",
  { timeout: 30_000 },
  () => {
    function commitEnv(repo: StubRepo, failPattern?: string): NodeJS.ProcessEnv {
      return cleanEnv({
        PATH: `${repo.binDir}:${process.env.PATH ?? ""}`,
        STUB_FAIL_PATTERN: failPattern,
      });
    }

    it("runs zero repo checks and finishes in under one second for an unrelated markdown file", () => {
      const repo = initWaylodeStubRepo();
      writeFileEnsureDir(join(repo.dir, "docs", "notes.md"), "# Notes\n");
      git(repo.dir, ["add", "--", "docs/notes.md"]);

      const started = performance.now();
      const res = runCmd(repo.dir, "git", ["commit", "-m", "docs: add notes"], commitEnv(repo));
      const elapsedMs = performance.now() - started;

      expect(res.status, res.stderr).toBe(0);
      expect(readInvocations(repo.logFile)).toEqual([]);
      expect(elapsedMs).toBeLessThan(1000);
    });

    it("dispatches cargo fmt only for Rust workspace manifests with staged .rs files", () => {
      const cases: Array<{ file: string; manifest: string; expectIpcTypes: boolean }> = [
        { file: "src-tauri/build.rs", manifest: "src-tauri/Cargo.toml", expectIpcTypes: false },
        { file: "src-tauri/src/lib.rs", manifest: "src-tauri/Cargo.toml", expectIpcTypes: true },
        { file: "crates/waylode-worktree/src/lib.rs", manifest: "crates/waylode-worktree/Cargo.toml", expectIpcTypes: false },
        { file: "crates/waylode-gate-proxy/src/main.rs", manifest: "crates/waylode-gate-proxy/Cargo.toml", expectIpcTypes: false },
        { file: "src-tauri/crates/waylode-vt/src/lib.rs", manifest: "src-tauri/crates/waylode-vt/Cargo.toml", expectIpcTypes: false },
      ];

      for (const tc of cases) {
        const repo = initWaylodeStubRepo();
        writeFileEnsureDir(join(repo.dir, tc.file), "fn main() {}\n");
        git(repo.dir, ["add", "--", tc.file]);

        const res = runCmd(repo.dir, "git", ["commit", "-m", `test: ${tc.file}`], commitEnv(repo));
        expect(res.status, `${tc.file}: ${res.stderr}`).toBe(0);

        const expected = [`cargo fmt --manifest-path ${tc.manifest} --all -- --check`];
        if (tc.expectIpcTypes) {
          expected.push("bun run check:ipc", "bun run check:types");
        }
        expect(readInvocations(repo.logFile), tc.file).toEqual(expected);
      }
    });

    it("dispatches design:gate, check:ipc, and check:types for staged frontend files", () => {
      for (const file of ["src/App.svelte", "src/lib/util.ts", "src/app.css"]) {
        const repo = initWaylodeStubRepo();
        writeFileEnsureDir(join(repo.dir, file), "/* ok */\n");
        git(repo.dir, ["add", "--", file]);

        const res = runCmd(repo.dir, "git", ["commit", "-m", `test: ${file}`], commitEnv(repo));
        expect(res.status, `${file}: ${res.stderr}`).toBe(0);
        expect(readInvocations(repo.logFile), file).toEqual([
          "bun run design:gate",
          "bun run check:ipc",
          "bun run check:types",
        ]);
      }
    });

    it("dispatches check:workflows when .github/workflows/ files are staged", () => {
      const repo = initWaylodeStubRepo();
      writeFileEnsureDir(join(repo.dir, ".github", "workflows", "ci.yml"), "name: CI\n");
      git(repo.dir, ["add", "--", ".github/workflows/ci.yml"]);

      const res = runCmd(repo.dir, "git", ["commit", "-m", "ci: update workflow"], commitEnv(repo));
      expect(res.status, res.stderr).toBe(0);
      expect(readInvocations(repo.logFile)).toEqual(["bun run check:workflows"]);
    });

    it("dispatches check:release when version manifests are staged", () => {
      for (const file of [
        "package.json",
        "src-tauri/tauri.conf.json",
        "src-tauri/Cargo.toml",
        "crates/waylode-worktree/Cargo.lock",
        "plugins/waylode/plugin.json",
        "plugins/waylode/.claude-plugin/plugin.json",
      ]) {
        const repo = initWaylodeStubRepo();
        if (file === "package.json") {
          writeFileEnsureDir(
            join(repo.dir, file),
            JSON.stringify({ name: "waylode", version: "0.2.0-beta.3" }, null, 2) + "\n",
          );
        } else {
          writeFileEnsureDir(join(repo.dir, file), "{}\n");
        }
        git(repo.dir, ["add", "--", file]);

        const res = runCmd(repo.dir, "git", ["commit", "-m", `chore: bump ${file}`], commitEnv(repo));
        expect(res.status, `${file}: ${res.stderr}`).toBe(0);
        expect(readInvocations(repo.logFile), file).toEqual(["bun run check:release"]);
      }
    });

    it("fails the commit strictly when a triggered check exits non-zero", () => {
      const failureCases = [
        { file: "src-tauri/src/lib.rs", failPattern: "cargo fmt", expectedLabel: "Rust format (src-tauri/Cargo.toml)" },
        { file: "src/App.svelte", failPattern: "design:gate", expectedLabel: "Design lint (bun run design:gate)" },
        { file: "src/lib/ipc.ts", failPattern: "check:ipc", expectedLabel: "IPC contract (bun run check:ipc)" },
        { file: ".github/workflows/ci.yml", failPattern: "check:workflows", expectedLabel: "Workflow lint (bun run check:workflows)" },
        { file: "src-tauri/tauri.conf.json", failPattern: "check:release", expectedLabel: "Release version gate (bun run check:release)" },
      ];

      for (const tc of failureCases) {
        const repo = initWaylodeStubRepo();
        writeFileEnsureDir(join(repo.dir, tc.file), "content\n");
        git(repo.dir, ["add", "--", tc.file]);

        const res = runCmd(repo.dir, "git", ["commit", "-m", "should fail"], commitEnv(repo, tc.failPattern));
        expect(res.status, `${tc.file} unexpectedly committed`).not.toBe(0);
        expect(res.stderr).toContain(tc.expectedLabel);
        expect(res.stderr).toContain("--no-verify");
      }
    });

    it("preserves pre-merge-commit as identity-only without running staged-file lint suites", () => {
      const repo = initWaylodeStubRepo();
      git(repo.dir, ["switch", "-q", "-c", "feature"]);
      writeFileEnsureDir(join(repo.dir, "src", "App.svelte"), "<div />\n");
      git(repo.dir, ["add", "--", "src/App.svelte"]);
      git(repo.dir, ["commit", "--no-verify", "-q", "-m", "feature change"]);

      git(repo.dir, ["switch", "-q", "main"]);
      writeFileEnsureDir(join(repo.dir, "README.md"), "# Main\n");
      git(repo.dir, ["add", "--", "README.md"]);
      git(repo.dir, ["commit", "--no-verify", "-q", "-m", "main change"]);

      // Even if stubs would fail on any lint call, merge commit must succeed cleanly
      // and invoke zero staged-file checks.
      const res = runCmd(repo.dir, "git", ["merge", "--no-ff", "-m", "merge feature", "feature"], commitEnv(repo, ".*"));
      expect(res.status, res.stderr).toBe(0);
      expect(readInvocations(repo.logFile)).toEqual([]);
    });
  },
);
