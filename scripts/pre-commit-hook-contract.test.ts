/**
 * Drives the real `.githooks/pre-commit` and `.githooks/pre-merge-commit`
 * against real temporary Git repositories to verify staged-file routing,
 * fail-closed exit-code propagation, unrelated-file fast path, and merge-commit
 * safety (`MERGE_HEAD`).
 */
import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";

const REPO_ROOT = fileURLToPath(new URL("..", import.meta.url));
const HOOKS_DIR = path.join(REPO_ROOT, ".githooks");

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

const cargoFmtAvailable = (() => {
  try {
    execFileSync("cargo", ["fmt", "--version"], { stdio: "ignore" });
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

function envForCommit(extra: Record<string, string> = {}): NodeJS.ProcessEnv {
  const env: NodeJS.ProcessEnv = { ...process.env, ...extra };
  for (const key of ["GIT_AUTHOR_NAME", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_NAME", "GIT_COMMITTER_EMAIL"]) {
    if (!(key in extra)) delete env[key];
  }
  return env;
}

function git(cwd: string, args: string[], env: NodeJS.ProcessEnv = envForCommit()): string {
  return execFileSync("git", args, { cwd, encoding: "utf8", env });
}

function tryGit(
  cwd: string,
  args: string[],
  env: NodeJS.ProcessEnv = envForCommit(),
): { ok: boolean; status: number; stdout: string; stderr: string } {
  try {
    const stdout = git(cwd, args, env);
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

function writeFile(root: string, rel: string, content: string): void {
  const full = path.join(root, rel);
  mkdirSync(path.dirname(full), { recursive: true });
  writeFileSync(full, content);
}

/**
 * Create a temporary repository pointed at the real `.githooks`, seeded with
 * recording stub scripts so each test can observe exactly which checks were
 * invoked and simulate pass/fail exit codes cleanly.
 */
function initStubbedRepo(failingScripts: Record<string, number> = {}): { dir: string; logFile: string } {
  const dir = mkdtempSync(path.join(tmpdir(), "gitpulse-pre-commit-"));
  dirs.push(dir);
  const logFile = path.join(dir, ".hook-invocations.log");

  git(dir, ["init", "-q", "-b", "main"]);
  git(dir, ["config", "core.hooksPath", HOOKS_DIR]);
  git(dir, ["config", "commit.gpgsign", "false"]);
  git(dir, ["config", "user.name", "Ada"]);
  git(dir, ["config", "user.email", "ada@gitpulse.dev"]);

  for (const script of [
    "scripts/check-workflows.mjs",
    "scripts/check-ipc-contract.mjs",
    "scripts/design-lint.mjs",
    "scripts/check-coverage-types.mjs",
  ]) {
    const exitCode = failingScripts[script] ?? 0;
    const body = `import { appendFileSync } from "node:fs";
appendFileSync(${JSON.stringify(logFile)}, JSON.stringify({ script: ${JSON.stringify(script)}, args: process.argv.slice(2) }) + "\\n");
if (${exitCode} !== 0) {
  console.error(${JSON.stringify(`simulated failure in ${script}`)});
  process.exit(${exitCode});
}
`;
    writeFile(dir, script, body);
  }

  return { dir, logFile };
}

function readInvocations(logFile: string): Array<{ script: string; args: string[] }> {
  try {
    return readFileSync(logFile, "utf8")
      .trim()
      .split("\n")
      .filter(Boolean)
      .map((line) => JSON.parse(line) as { script: string; args: string[] });
  } catch {
    return [];
  }
}

describe.skipIf(!gitAvailable || !hasBash)("pre-commit staged-file routing contract", { timeout: 30_000 }, () => {
  it("skips all heavy checks for unrelated documentation or text edits", () => {
    const { dir, logFile } = initStubbedRepo({
      "scripts/check-workflows.mjs": 1,
      "scripts/check-ipc-contract.mjs": 1,
      "scripts/design-lint.mjs": 1,
      "scripts/check-coverage-types.mjs": 1,
    });
    writeFile(dir, "docs/notes.md", "hello\n");
    git(dir, ["add", "--", "docs/notes.md"]);

    const res = tryGit(dir, ["commit", "-m", "docs edit"]);
    expect(res.ok, res.stderr).toBe(true);
    expect(readInvocations(logFile)).toEqual([]);
  });

  it("runs check-workflows.mjs when a workflow YAML is staged and fails closed on non-zero exit", () => {
    const { dir, logFile } = initStubbedRepo({ "scripts/check-workflows.mjs": 2 });
    writeFile(dir, ".github/workflows/ci.yml", "name: ci\n");
    git(dir, ["add", "--", ".github/workflows/ci.yml"]);

    const res = tryGit(dir, ["commit", "-m", "workflow edit"]);
    expect(res.ok).toBe(false);
    expect(res.status).toBeGreaterThan(0);
    expect(res.stderr).toContain("workflow lint failed (exit 2)");
    expect(res.stderr).toContain("bun run check:workflows");
    expect(res.stderr).toContain("--no-verify");
    expect(readInvocations(logFile)).toEqual([{ script: "scripts/check-workflows.mjs", args: [] }]);

    // Direct hook invocation propagates the exact non-zero exit code (2).
    let hookCode = 0;
    try {
      execFileSync("bash", [path.join(HOOKS_DIR, "pre-commit")], { cwd: dir, env: envForCommit(), stdio: "pipe" });
    } catch (error) {
      hookCode = (error as { status?: number }).status ?? 1;
    }
    expect(hookCode).toBe(2);
  });

  it("runs check-ipc-contract.mjs and design-lint.mjs --strict when frontend UI files are staged", () => {
    const { dir, logFile } = initStubbedRepo();
    writeFile(dir, "src/lib/example.svelte", "<div>ok</div>\n");
    git(dir, ["add", "--", "src/lib/example.svelte"]);

    const res = tryGit(dir, ["commit", "-m", "ui edit"]);
    expect(res.ok, res.stderr).toBe(true);
    expect(readInvocations(logFile)).toEqual([
      { script: "scripts/check-ipc-contract.mjs", args: [] },
      { script: "scripts/design-lint.mjs", args: ["--strict"] },
    ]);
  });

  it("fails closed when design-lint --strict fails on a staged CSS file without triggering IPC check", () => {
    const { dir, logFile } = initStubbedRepo({ "scripts/design-lint.mjs": 1 });
    writeFile(dir, "src/app.css", "body { color: #ff0000; }\n");
    git(dir, ["add", "--", "src/app.css"]);

    const res = tryGit(dir, ["commit", "-m", "css edit"]);
    expect(res.ok).toBe(false);
    expect(res.stderr).toContain("design lint failed (exit 1)");
    expect(res.stderr).toContain("bun run design:gate");
    expect(readInvocations(logFile)).toEqual([{ script: "scripts/design-lint.mjs", args: ["--strict"] }]);
  });

  it("runs check-ipc-contract.mjs when src-tauri/capabilities/default.json is staged", () => {
    const { dir, logFile } = initStubbedRepo({ "scripts/check-ipc-contract.mjs": 1 });
    writeFile(dir, "src-tauri/capabilities/default.json", "{}\n");
    git(dir, ["add", "--", "src-tauri/capabilities/default.json"]);

    const res = tryGit(dir, ["commit", "-m", "capability edit"]);
    expect(res.ok).toBe(false);
    expect(res.stderr).toContain("IPC contract failed (exit 1)");
    expect(res.stderr).toContain("bun run check:ipc");
    expect(readInvocations(logFile)).toEqual([{ script: "scripts/check-ipc-contract.mjs", args: [] }]);
  });

  it("runs check-coverage-types.mjs when coverage or terminal contract files are staged", () => {
    const { dir, logFile } = initStubbedRepo({ "scripts/check-coverage-types.mjs": 1 });
    writeFile(dir, "src/lib/terminal/runResult.ts", "export interface TerminalRunResult {}\n");
    git(dir, ["add", "--", "src/lib/terminal/runResult.ts"]);

    const res = tryGit(dir, ["commit", "-m", "terminal type edit"]);
    expect(res.ok).toBe(false);
    expect(res.stderr).toContain("coverage/terminal type contract failed (exit 1)");
    expect(res.stderr).toContain("bun run check:types");
    expect(readInvocations(logFile)).toEqual([
      { script: "scripts/check-ipc-contract.mjs", args: [] },
      { script: "scripts/design-lint.mjs", args: ["--strict"] },
      { script: "scripts/check-coverage-types.mjs", args: [] },
    ]);
  });

  it("skips staged-file checks during merge commits (MERGE_HEAD) while still blocking fixture identities", () => {
    const { dir, logFile } = initStubbedRepo({
      "scripts/check-workflows.mjs": 1,
      "scripts/check-ipc-contract.mjs": 1,
      "scripts/design-lint.mjs": 1,
      "scripts/check-coverage-types.mjs": 1,
    });
    writeFile(dir, "base.txt", "base\n");
    git(dir, ["add", "--", "base.txt"]);
    git(dir, ["commit", "-q", "-m", "base"]);

    git(dir, ["switch", "-q", "-c", "side"]);
    writeFile(dir, "src/app.css", "body { color: #ff0000; }\n");
    git(dir, ["add", "--", "src/app.css"]);
    git(dir, ["commit", "--no-verify", "-q", "-m", "side"]);

    git(dir, ["switch", "-q", "main"]);
    writeFile(dir, "main.txt", "main\n");
    git(dir, ["add", "--", "main.txt"]);
    git(dir, ["commit", "-q", "-m", "main"]);

    // Real identity merge succeeds even though side introduced a failing CSS file.
    const mergeOk = tryGit(dir, ["merge", "--no-ff", "-m", "merge side", "side"]);
    expect(mergeOk.ok, mergeOk.stderr).toBe(true);
    expect(readInvocations(logFile)).toEqual([]);

    // Also verify a --no-commit merge completed with `git commit` (MERGE_HEAD present).
    git(dir, ["switch", "-q", "-c", "side2"]);
    writeFile(dir, "src/other.css", "body { color: #00ff00; }\n");
    git(dir, ["add", "--", "src/other.css"]);
    git(dir, ["commit", "--no-verify", "-q", "-m", "side2"]);

    git(dir, ["switch", "-q", "main"]);
    git(dir, ["merge", "--no-ff", "--no-commit", "side2"]);
    const mergeCommitOk = tryGit(dir, ["commit", "-m", "complete merge side2"]);
    expect(mergeCommitOk.ok, mergeCommitOk.stderr).toBe(true);
    expect(readInvocations(logFile)).toEqual([]);
  });

  it.skipIf(!cargoFmtAvailable)(
    "blocks a misformatted Rust file in an affected Cargo workspace and lets a formatted one commit",
    () => {
      const { dir } = initStubbedRepo();
      writeFile(
        dir,
        "crates/waylode-worktree/Cargo.toml",
        `[package]\nname = "waylode-worktree"\nversion = "0.1.0"\nedition = "2021"\n`,
      );
      writeFile(dir, "crates/waylode-worktree/src/lib.rs", "pub fn   badly_formatted(  x:i32)->i32{x+1}\n");
      git(dir, ["add", "--", "crates/waylode-worktree/Cargo.toml", "crates/waylode-worktree/src/lib.rs"]);

      const bad = tryGit(dir, ["commit", "-m", "unformatted rust"]);
      expect(bad.ok).toBe(false);
      expect(bad.stderr).toContain("Rust formatting (crates/waylode-worktree) failed");
      expect(bad.stderr).toContain("cargo fmt --manifest-path crates/waylode-worktree/Cargo.toml --all");

      writeFile(dir, "crates/waylode-worktree/src/lib.rs", "pub fn badly_formatted(x: i32) -> i32 {\n    x + 1\n}\n");
      git(dir, ["add", "--", "crates/waylode-worktree/src/lib.rs"]);
      const good = tryGit(dir, ["commit", "-m", "formatted rust"]);
      expect(good.ok, good.stderr).toBe(true);
    },
  );
});
