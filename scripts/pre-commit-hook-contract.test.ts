import { execFileSync } from "node:child_process";
import { chmodSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path, { join } from "node:path";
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

const hasRustfmt = (() => {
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

function envWithIdentity(extra: Record<string, string> = {}): NodeJS.ProcessEnv {
  return {
    ...process.env,
    GIT_AUTHOR_NAME: "Ada",
    GIT_AUTHOR_EMAIL: "ada@gitpulse.dev",
    GIT_COMMITTER_NAME: "Ada",
    GIT_COMMITTER_EMAIL: "ada@gitpulse.dev",
    ...extra,
  };
}

function tryGit(
  cwd: string,
  args: string[],
  env: NodeJS.ProcessEnv = envWithIdentity(),
): { ok: boolean; stdout: string; stderr: string } {
  try {
    const stdout = git(cwd, args, env);
    return { ok: true, stdout, stderr: "" };
  } catch (error) {
    const e = error as { stdout?: unknown; stderr?: unknown };
    return { ok: false, stdout: String(e.stdout ?? ""), stderr: String(e.stderr ?? "") };
  }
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

function createStubBin(stubs: Record<string, string>): string {
  const binDir = mkdtempSync(join(tmpdir(), "gitpulse-pre-commit-bin-"));
  dirs.push(binDir);
  for (const [name, body] of Object.entries(stubs)) {
    const file = join(binDir, name);
    writeFileSync(file, `#!/usr/bin/env bash\n${body}\n`, "utf8");
    chmodSync(file, 0o755);
  }
  return binDir;
}

function envWithPrependedBin(binDir: string): NodeJS.ProcessEnv {
  return envWithIdentity({
    PATH: `${binDir}${path.delimiter}${process.env.PATH ?? ""}`,
  });
}

describe.skipIf(!gitAvailable || !hasBash)("pre-commit staged quality checks", { timeout: 30_000 }, () => {
  it("passes an unrelated text file without invoking bun, node, or rustfmt", () => {
    const dir = initRepo();
    const binDir = createStubBin({
      bun: 'echo "bun should not have been called" >&2; exit 99',
      node: 'echo "node should not have been called" >&2; exit 99',
      rustfmt: 'echo "rustfmt should not have been called" >&2; exit 99',
    });
    writeFileSync(join(dir, "f.txt"), "hello world\n");
    git(dir, ["add", "--", "f.txt"]);

    const result = tryGit(dir, ["commit", "-m", "unrelated text"], envWithPrependedBin(binDir));
    expect(result.ok, result.stderr).toBe(true);
  });

  it("skips bun checks when package.json is absent even if .ts or workflow files are staged", () => {
    const dir = initRepo();
    const binDir = createStubBin({
      bun: 'echo "bun should not run without package.json" >&2; exit 99',
    });
    mkdirSync(join(dir, ".github", "workflows"), { recursive: true });
    writeFileSync(join(dir, "sample.ts"), "export const x = 1;\n");
    writeFileSync(join(dir, ".github", "workflows", "ci.yml"), "name: CI\n");
    git(dir, ["add", "--", "sample.ts", ".github/workflows/ci.yml"]);

    const result = tryGit(dir, ["commit", "-m", "no package json"], envWithPrependedBin(binDir));
    expect(result.ok, result.stderr).toBe(true);
  });

  it.skipIf(!hasRustfmt)("rejects an unformatted staged .rs file and accepts a formatted one", () => {
    const dir = initRepo();
    writeFileSync(join(dir, "lib.rs"), "fn   main( ){let x=1;}\n");
    git(dir, ["add", "--", "lib.rs"]);

    const failed = tryGit(dir, ["commit", "-m", "unformatted rust"]);
    expect(failed.ok, failed.stderr).toBe(false);
    expect(failed.stderr).toContain("Rust formatting check failed");

    writeFileSync(join(dir, "lib.rs"), "fn main() {\n    let _x = 1;\n}\n");
    git(dir, ["add", "--", "lib.rs"]);

    const passed = tryGit(dir, ["commit", "-m", "formatted rust"]);
    expect(passed.ok, passed.stderr).toBe(true);
  });

  it("runs bun run check and bun run design:gate for staged frontend files when package.json exists", () => {
    const dir = initRepo();
    writeFileSync(join(dir, "package.json"), JSON.stringify({ name: "tmp-fe" }) + "\n");
    writeFileSync(join(dir, "App.svelte"), "<script>const x = 1;</script>\n");
    git(dir, ["add", "--", "App.svelte"]);

    const failCheckBin = createStubBin({
      bun: 'if [ "$1" = "run" ] && [ "$2" = "check" ]; then echo "type error" >&2; exit 1; fi; exit 0',
    });
    const failedCheck = tryGit(dir, ["commit", "-m", "bad ts"], envWithPrependedBin(failCheckBin));
    expect(failedCheck.ok).toBe(false);
    expect(failedCheck.stderr).toContain("bun run check");

    const failDesignBin = createStubBin({
      bun: 'if [ "$1" = "run" ] && [ "$2" = "design:gate" ]; then echo "design violation" >&2; exit 1; fi; exit 0',
    });
    const failedDesign = tryGit(dir, ["commit", "-m", "bad design"], envWithPrependedBin(failDesignBin));
    expect(failedDesign.ok).toBe(false);
    expect(failedDesign.stderr).toContain("bun run design:gate");

    const logFile = join(dir, "bun-calls.log");
    const passBin = createStubBin({
      bun: `echo "$*" >> "${logFile.replace(/\\/g, "/")}"\nexit 0`,
    });
    const passed = tryGit(dir, ["commit", "-m", "good fe"], envWithPrependedBin(passBin));
    expect(passed.ok, passed.stderr).toBe(true);
  });

  it("runs bun run check:workflows for staged .github/workflows/*.yml files when package.json exists", () => {
    const dir = initRepo();
    writeFileSync(join(dir, "package.json"), JSON.stringify({ name: "tmp-wf" }) + "\n");
    mkdirSync(join(dir, ".github", "workflows"), { recursive: true });
    writeFileSync(join(dir, ".github", "workflows", "ci.yml"), "name: broken\n");
    git(dir, ["add", "--", ".github/workflows/ci.yml"]);

    const failWfBin = createStubBin({
      bun: 'if [ "$1" = "run" ] && [ "$2" = "check:workflows" ]; then echo "invalid workflow" >&2; exit 1; fi; exit 0',
    });
    const failed = tryGit(dir, ["commit", "-m", "bad workflow"], envWithPrependedBin(failWfBin));
    expect(failed.ok).toBe(false);
    expect(failed.stderr).toContain("bun run check:workflows");

    const passWfBin = createStubBin({
      bun: 'if [ "$1" = "run" ] && [ "$2" = "check:workflows" ]; then exit 0; fi; exit 99',
    });
    const passed = tryGit(dir, ["commit", "-m", "good workflow"], envWithPrependedBin(passWfBin));
    expect(passed.ok, passed.stderr).toBe(true);
  });

  it("rejects staged diffs containing high-confidence credential patterns", () => {
    const privateKey = ["-----BEGIN", "RSA", "PRIVATE KEY-----"].join(" ");
    const ghToken = "ghp_" + "A1b2C3d4E5f6G7h8I9j0K1l2M3n4O5p6Q7r8";
    const awsKey = "AKIA" + "0123456789ABCDEF";

    for (const [label, secret] of [
      ["private key", privateKey],
      ["github token", `TOKEN=${ghToken}`],
      ["aws access key", `AWS_KEY=${awsKey}`],
    ]) {
      const dir = initRepo();
      writeFileSync(join(dir, "config.txt"), `${secret}\n`);
      git(dir, ["add", "--", "config.txt"]);

      const result = tryGit(dir, ["commit", "-m", `add ${label}`]);
      expect(result.ok, `${label} was committed unexpectedly`).toBe(false);
      expect(result.stderr).toContain("high-confidence secret pattern detected");
      expect(result.stderr).toContain("config.txt");
    }
  });

  it("allows removing a previously committed secret without false-positiving on deleted lines", () => {
    const dir = initRepo();
    const ghToken = "ghp_" + "Z9y8X7w6V5u4T3s2R1q0P9o8N7m6L5k4J3i2";
    writeFileSync(join(dir, "config.txt"), `TOKEN=${ghToken}\n`);
    git(dir, ["add", "--", "config.txt"]);
    git(dir, ["commit", "--no-verify", "-q", "-m", "seed"], envWithIdentity());

    writeFileSync(join(dir, "config.txt"), "TOKEN=redacted\n");
    git(dir, ["add", "--", "config.txt"]);
    const result = tryGit(dir, ["commit", "-m", "remove secret"]);
    expect(result.ok, result.stderr).toBe(true);
  });
});
