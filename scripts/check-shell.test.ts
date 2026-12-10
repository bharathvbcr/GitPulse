import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  INSTALL_HINT,
  SHELL_SCRIPTS,
  SHELLCHECK_TIMEOUT_MS,
  interpret,
  main,
  missingScripts,
} from "./check-shell.mjs";

const REPO_ROOT = fileURLToPath(new URL("..", import.meta.url));

const EXPECTED_SCRIPTS = [
  ".githooks/pre-commit",
  ".githooks/pre-push",
  ".githooks/pre-merge-commit",
  ".githooks/lib/fixture-commits.sh",
  ".githooks/lib/fixture-identity.sh",
  "scripts/run-e2e.sh",
  "scripts/cloud/setup.sh",
  "scripts/cloud/session-start.sh",
  ".devcontainer/setup.sh",
  "apps/mobile/scripts/build-rust-ffi.sh",
  "plugins/waylode/hooks/waylode-worktree.sh",
];

describe("check:shell", () => {
  it("covers all 11 standalone shell scripts and every path exists on disk", () => {
    expect([...SHELL_SCRIPTS]).toEqual(EXPECTED_SCRIPTS);
    expect(missingScripts(REPO_ROOT, SHELL_SCRIPTS)).toEqual([]);
    for (const rel of SHELL_SCRIPTS) {
      expect(existsSync(path.join(REPO_ROOT, rel)), `missing ${rel}`).toBe(true);
    }
  });

  it("bounds shellcheck execution with a finite deadline", () => {
    expect(Number.isFinite(SHELLCHECK_TIMEOUT_MS)).toBe(true);
    expect(SHELLCHECK_TIMEOUT_MS).toBeGreaterThan(0);
  });

  it("separates 'shellcheck is absent' from 'scripts are faulty' and 'clean'", () => {
    const enoent = Object.assign(new Error("spawn shellcheck ENOENT"), { code: "ENOENT" });
    const timedOut = Object.assign(new Error("spawnSync shellcheck ETIMEDOUT"), { code: "ETIMEDOUT" });

    expect(interpret({ status: 0 })).toEqual({ code: 0, message: null });
    expect(interpret({ status: 1 })).toEqual({ code: 1, message: "shellcheck reported problems" });
    expect(interpret({ status: null, error: enoent })).toEqual({ code: 2, message: INSTALL_HINT });
    expect(interpret({ status: null, error: timedOut })).toEqual({
      code: 2,
      message: "shellcheck could not run: spawnSync shellcheck ETIMEDOUT",
    });
    expect(interpret({ status: 2 })).toEqual({ code: 2, message: "shellcheck exited with 2" });
    expect(interpret({ status: 3 })).toEqual({ code: 2, message: "shellcheck exited with 3" });
  });

  it("returns exit code 0 on clean shellcheck runs and passes -x --severity=style", () => {
    const calls: { cmd: string; args: readonly string[] }[] = [];
    const logs: string[] = [];
    const errors: string[] = [];

    const code = main({
      repoRoot: REPO_ROOT,
      scripts: SHELL_SCRIPTS,
      spawn: ((cmd: string, args: readonly string[]) => {
        calls.push({ cmd, args });
        return { status: 0 };
      }) as unknown as typeof spawnSync,
      log: (msg) => logs.push(msg),
      error: (msg) => errors.push(msg),
    });

    expect(code).toBe(0);
    expect(errors).toEqual([]);
    expect(logs).toHaveLength(1);
    expect(logs[0]).toContain("OK: 11 shell scripts lint clean");
    expect(calls).toEqual([
      {
        cmd: "shellcheck",
        args: ["-x", "--severity=style", ...SHELL_SCRIPTS],
      },
    ]);
  });

  it("returns exit code 1 when shellcheck reports findings", () => {
    const errors: string[] = [];

    const code = main({
      repoRoot: REPO_ROOT,
      scripts: SHELL_SCRIPTS,
      spawn: (() => ({ status: 1 })) as unknown as typeof spawnSync,
      log: () => {},
      error: (msg) => errors.push(msg),
    });

    expect(code).toBe(1);
    expect(errors).toEqual(["FAIL: shellcheck reported problems"]);
  });

  it("returns exit code 2 with install hint when shellcheck is missing", () => {
    const enoent = Object.assign(new Error("spawn shellcheck ENOENT"), { code: "ENOENT" });
    const errors: string[] = [];

    const code = main({
      repoRoot: REPO_ROOT,
      scripts: SHELL_SCRIPTS,
      spawn: (() => ({ status: null, error: enoent })) as unknown as typeof spawnSync,
      log: () => {},
      error: (msg) => errors.push(msg),
    });

    expect(code).toBe(2);
    expect(errors).toEqual([`FAIL: ${INSTALL_HINT}`]);
  });

  it("returns exit code 2 when a configured script does not exist", () => {
    const errors: string[] = [];
    let spawned = false;

    const code = main({
      repoRoot: REPO_ROOT,
      scripts: ["scripts/does-not-exist.sh"],
      spawn: (() => {
        spawned = true;
        return { status: 0 };
      }) as unknown as typeof spawnSync,
      log: () => {},
      error: (msg) => errors.push(msg),
    });

    expect(code).toBe(2);
    expect(spawned).toBe(false);
    expect(errors[0]).toContain("missing shell script(s): scripts/does-not-exist.sh");
  });

  it("lints a real clean script as exit 0 and a faulty script as exit 1 when shellcheck is installed", () => {
    const probe = spawnSync("shellcheck", ["--version"], { stdio: "ignore" });
    if (probe.error) return;

    const dir = mkdtempSync(path.join(tmpdir(), "gitpulse-check-shell-"));
    try {
      writeFileSync(path.join(dir, "clean.sh"), "#!/usr/bin/env bash\nset -euo pipefail\necho \"ok\"\n");
      writeFileSync(path.join(dir, "bad.sh"), "#!/usr/bin/env bash\nunused_var=1\necho $1\n");

      expect(main({ repoRoot: dir, scripts: ["clean.sh"], log: () => {}, error: () => {} })).toBe(0);
      expect(main({ repoRoot: dir, scripts: ["bad.sh"], log: () => {}, error: () => {} })).toBe(1);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
