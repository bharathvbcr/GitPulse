import { execFileSync } from "node:child_process";
import { copyFileSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { afterEach, describe, expect, it } from "vitest";
import { runStagedSecretScan, scanUnifiedDiff } from "./check-staged-secrets.mjs";
import { installHooks, isFalsyOptOut, isTruthyEnv } from "./install-hooks.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const LEFTHOOK_BIN = path.join(REPO_ROOT, "node_modules", "lefthook", "bin", "index.js");

const gitAvailable = (() => {
  try {
    execFileSync("git", ["--version"], { stdio: "ignore" });
    return true;
  } catch {
    return false;
  }
})();

const tempDirs: string[] = [];

afterEach(() => {
  for (const dir of tempDirs.splice(0)) {
    rmSync(dir, { recursive: true, force: true });
  }
});

function cleanGitEnv(extra: Record<string, string | undefined> = {}): NodeJS.ProcessEnv {
  const env: NodeJS.ProcessEnv = { ...process.env };
  delete env.CI;
  delete env.LEFTHOOK;
  env.GIT_CONFIG_GLOBAL = process.platform === "win32" ? "NUL" : "/dev/null";
  env.GIT_CONFIG_NOSYSTEM = "1";
  for (const [key, value] of Object.entries(extra)) {
    if (value === undefined) delete env[key];
    else env[key] = value;
  }
  return env;
}

function initTempGitRepo(): string {
  const dir = mkdtempSync(path.join(tmpdir(), "gitpulse-lefthook-"));
  tempDirs.push(dir);
  const env = cleanGitEnv();
  execFileSync("git", ["init", "-q", "-b", "main"], { cwd: dir, env });
  execFileSync("git", ["config", "user.name", "Ada"], { cwd: dir, env });
  execFileSync("git", ["config", "user.email", "ada@gitpulse.dev"], { cwd: dir, env });
  copyFileSync(path.join(REPO_ROOT, "lefthook.yml"), path.join(dir, "lefthook.yml"));
  return dir;
}

describe("Lefthook configuration and wiring", () => {
  it("pins lefthook in package.json devDependencies and wires prepare and hooks:install", () => {
    const pkg = JSON.parse(readFileSync(path.join(REPO_ROOT, "package.json"), "utf8")) as {
      scripts: Record<string, string>;
      devDependencies: Record<string, string>;
    };
    expect(pkg.devDependencies.lefthook).toMatch(/^\d+\.\d+\.\d+$/);
    expect(pkg.scripts.prepare).toBe("node scripts/install-hooks.mjs");
    expect(pkg.scripts["hooks:install"]).toBe("node scripts/install-hooks.mjs --force");
  });

  it("declares valid parallel pre-commit, pre-merge-commit, and pre-push jobs in lefthook.yml", () => {
    const config = readFileSync(path.join(REPO_ROOT, "lefthook.yml"), "utf8");
    expect(config).toContain("pre-commit:");
    expect(config).toContain("parallel: true");
    expect(config).toContain("bash .githooks/pre-commit");
    expect(config).toContain("rustfmt --check {staged_files}");
    expect(config).toContain("bun run check");
    expect(config).toContain("bun run design:gate");
    expect(config).toContain("bun run check:workflows");
    expect(config).toContain("node scripts/check-staged-secrets.mjs");
    expect(config).toContain("pre-merge-commit:");
    expect(config).toContain("bash .githooks/pre-merge-commit");
    expect(config).toContain("pre-push:");
    expect(config).toContain("use_stdin: true");
    expect(config).toContain("bash .githooks/pre-push");

    if (existsSync(LEFTHOOK_BIN)) {
      const output = execFileSync(process.execPath, [LEFTHOOK_BIN, "validate"], {
        cwd: REPO_ROOT,
        encoding: "utf8",
        env: cleanGitEnv(),
      });
      expect(output).toContain("all good");
    }
  });

  it("activates Lefthook hooks in .devcontainer/setup.sh", () => {
    const setup = readFileSync(path.join(REPO_ROOT, ".devcontainer/setup.sh"), "utf8");
    expect(setup).toContain("bun install --frozen-lockfile");
    expect(setup).toContain("bun run hooks:install");
  });

  it("documents Lefthook setup and LEFTHOOK_EXCLUDE in CONTRIBUTING.md and AGENTS.md", () => {
    for (const file of ["CONTRIBUTING.md", "AGENTS.md", "CLAUDE.md"]) {
      const text = readFileSync(path.join(REPO_ROOT, file), "utf8");
      expect(text, `${file} should mention Lefthook`).toContain("Lefthook");
      expect(text, `${file} should mention LEFTHOOK_EXCLUDE`).toContain("LEFTHOOK_EXCLUDE");
      expect(text, `${file} should mention hooks:install`).toContain("hooks:install");
    }
  });
});

describe("scripts/install-hooks.mjs", () => {
  it("parses CI and LEFTHOOK env flags accurately", () => {
    expect(isTruthyEnv("true")).toBe(true);
    expect(isTruthyEnv("1")).toBe(true);
    expect(isTruthyEnv("false")).toBe(false);
    expect(isTruthyEnv("0")).toBe(false);
    expect(isTruthyEnv("")).toBe(false);
    expect(isTruthyEnv(undefined)).toBe(false);
    expect(isFalsyOptOut("0")).toBe(true);
    expect(isFalsyOptOut("false")).toBe(true);
    expect(isFalsyOptOut("1")).toBe(false);
  });

  it.skipIf(!gitAvailable)("skips installation when CI=true or LEFTHOOK=0", () => {
    const dir = initTempGitRepo();
    const ciResult = installHooks({ cwd: dir, env: cleanGitEnv({ CI: "true" }) });
    expect(ciResult.status).toBe(0);
    expect(ciResult.skipped).toContain("CI");
    expect(existsSync(path.join(dir, ".git", "hooks", "pre-commit"))).toBe(false);

    const optOutResult = installHooks({ cwd: dir, env: cleanGitEnv({ LEFTHOOK: "0" }) });
    expect(optOutResult.status).toBe(0);
    expect(optOutResult.skipped).toContain("LEFTHOOK");
    expect(existsSync(path.join(dir, ".git", "hooks", "pre-commit"))).toBe(false);
  });

  it.skipIf(!gitAvailable || !existsSync(LEFTHOOK_BIN))(
    "unsets stale local core.hooksPath and installs Lefthook hooks",
    () => {
      const dir = initTempGitRepo();
      const env = cleanGitEnv();
      execFileSync("git", ["config", "--local", "core.hooksPath", ".githooks"], { cwd: dir, env });

      const result = installHooks({ cwd: dir, env, lefthookBin: LEFTHOOK_BIN });
      expect(result.status).toBe(0);
      expect(result.unsetLocalHooksPath).toBe(true);

      let hooksPathAfter = "";
      try {
        hooksPathAfter = execFileSync("git", ["config", "--local", "--get", "core.hooksPath"], {
          cwd: dir,
          env,
          encoding: "utf8",
        }).trim();
      } catch {
        hooksPathAfter = "";
      }
      expect(hooksPathAfter).toBe("");

      for (const hook of ["pre-commit", "pre-merge-commit", "pre-push"]) {
        const hookFile = path.join(dir, ".git", "hooks", hook);
        expect(existsSync(hookFile), `missing ${hook}`).toBe(true);
        expect(readFileSync(hookFile, "utf8")).toContain("lefthook");
      }
    },
    30_000,
  );
});

describe("scripts/check-staged-secrets.mjs", () => {
  // Assemble synthetic tokens dynamically so this test file never triggers
  // secret scanners on itself.
  const fakeAwsKey = ["AKIA", "IOSFODNN7EXAMPLE"].join("");
  const fakeGhToken = ["ghp_", "a1b2c3d4e5f6g7h8i9j0k1l2m3n4o5p6q7r8"].join("");
  const fakePrivKey = ["-----BEGIN ", "RSA PRIVATE KEY-----"].join("");

  it("detects added secrets, ignores removed lines, and respects gitleaks:allow", () => {
    const diff = [
      "diff --git a/src/example.ts b/src/example.ts",
      "--- a/src/example.ts",
      "+++ b/src/example.ts",
      "@@ -1,2 +1,4 @@",
      `-const oldKey = "${fakeAwsKey}";`,
      `+const ok = "hello world";`,
      `+const leakedAws = "${fakeAwsKey}";`,
      `+const allowed = "${fakeGhToken}"; // gitleaks:allow`,
      `+const keyHeader = "${fakePrivKey}";`,
    ].join("\n");

    const findings = scanUnifiedDiff(diff);
    expect(findings.map((f) => ({ file: f.file, line: f.line, rule: f.rule }))).toEqual([
      { file: "src/example.ts", line: 2, rule: "aws-access-key-id" },
      { file: "src/example.ts", line: 4, rule: "private-key" },
    ]);
  });

  it.skipIf(!gitAvailable)("passes on clean staged diffs and fails on staged secrets", () => {
    const dir = initTempGitRepo();
    const env = cleanGitEnv();

    writeFileSync(path.join(dir, "clean.txt"), "just normal text\n");
    execFileSync("git", ["add", "clean.txt"], { cwd: dir, env });
    expect(runStagedSecretScan({ cwd: dir, env, skipGitleaks: true })).toBe(0);

    writeFileSync(path.join(dir, "leak.txt"), `token = ${fakeGhToken}\n`);
    execFileSync("git", ["add", "leak.txt"], { cwd: dir, env });
    expect(runStagedSecretScan({ cwd: dir, env, skipGitleaks: true })).toBe(1);
  });
});
