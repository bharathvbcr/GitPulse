import { spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import {
  INSTALL_HINT,
  discoverShellScripts,
  hasShellShebang,
  interpret,
  main,
} from "./check-shell.mjs";

const cleanups: string[] = [];

afterEach(() => {
  for (const dir of cleanups.splice(0)) {
    rmSync(dir, { recursive: true, force: true });
  }
});

function makeGitRepo(files: Record<string, string>): string {
  const dir = mkdtempSync(path.join(tmpdir(), "gitpulse-check-shell-"));
  cleanups.push(dir);
  const init = spawnSync("git", ["init", "-q"], { cwd: dir, encoding: "utf8" });
  expect(init.status, init.stderr).toBe(0);

  for (const [relPath, content] of Object.entries(files)) {
    const absPath = path.join(dir, relPath);
    mkdirSync(path.dirname(absPath), { recursive: true });
    writeFileSync(absPath, content, "utf8");
  }

  if (Object.keys(files).length > 0) {
    const add = spawnSync("git", ["add", "."], { cwd: dir, encoding: "utf8" });
    expect(add.status, add.stderr).toBe(0);
  }

  return dir;
}

describe("hasShellShebang", () => {
  it("matches POSIX and bash shebangs", () => {
    for (const line of [
      "#!/bin/sh",
      "#!/bin/sh -eu",
      "#!/bin/bash",
      "#!/usr/bin/env sh",
      "#!/usr/bin/env bash",
      "#!/usr/bin/env -S bash -euo pipefail",
      "#!/bin/dash",
      "#!/bin/sh\r",
    ]) {
      expect(hasShellShebang(line), line).toBe(true);
    }
  });

  it("rejects non-shell shebangs and plain text", () => {
    for (const line of [
      "#!/usr/bin/env node",
      "#!/usr/bin/env python3",
      "# shellcheck shell=bash",
      "echo hello",
      "",
    ]) {
      expect(hasShellShebang(line), line).toBe(false);
    }
  });
});

describe("discoverShellScripts", () => {
  it("discovers tracked shell scripts in the repository, including fixture-identity.sh and excluding fixture-identity.cases", () => {
    const scripts = discoverShellScripts();
    expect(scripts).toContain(".githooks/lib/fixture-identity.sh");
    expect(scripts).not.toContain(".githooks/lib/fixture-identity.cases");
    expect(scripts).toContain(".githooks/pre-commit");
    expect(scripts).toContain(".githooks/pre-push");
    expect(scripts).toContain("plugins/waylode/hooks/waylode-worktree.sh");
    expect(scripts).toContain("src-tauri/src/runner/scripts/probe.v1.sh");
    expect(scripts).toContain("scripts/bin/codesign");
  });

  it("discovers *.sh, .githooks/*, and shebang scripts while excluding fixture-identity.cases and non-shell files", () => {
    const repo = makeGitRepo({
      ".githooks/pre-commit": "#!/usr/bin/env bash\necho ok\n",
      ".githooks/lib/fixture-identity.sh": "# shellcheck shell=bash\nfoo() { :; }\n",
      ".githooks/lib/fixture-identity.cases": "case1\tcase2\n",
      "scripts/helper.sh": "# no shebang\necho hi\n",
      "bin/tool": "#!/bin/sh\necho tool\n",
      "bin/node-tool": "#!/usr/bin/env node\nconsole.log('hi');\n",
      "README.md": "# hello\n",
    });

    expect(discoverShellScripts(repo)).toEqual([
      ".githooks/lib/fixture-identity.sh",
      ".githooks/pre-commit",
      "bin/tool",
      "scripts/helper.sh",
    ]);
  });

  it("returns an empty array when a git repository has no shell scripts", () => {
    const repo = makeGitRepo({
      "README.md": "# docs only\n",
      "src/index.ts": "export const x = 1;\n",
    });
    expect(discoverShellScripts(repo)).toEqual([]);
  });
});

describe("interpret", () => {
  it("returns exit 0 when shellcheck succeeds", () => {
    expect(interpret({ status: 0 })).toEqual({ code: 0, message: null });
  });

  it("returns exit 1 when shellcheck reports lint problems", () => {
    expect(interpret({ status: 1 })).toEqual({ code: 1, message: "shellcheck reported problems" });
  });

  it("returns exit 2 with install hint on ENOENT", () => {
    const err = Object.assign(new Error("spawn shellcheck ENOENT"), { code: "ENOENT" });
    expect(interpret({ status: null, error: err })).toEqual({ code: 2, message: INSTALL_HINT });
  });

  it("returns exit 2 on non-ENOENT spawn errors or unexpected exit codes", () => {
    const err = Object.assign(new Error("ETIMEDOUT"), { code: "ETIMEDOUT" });
    expect(interpret({ status: null, error: err })).toEqual({
      code: 2,
      message: "shellcheck could not run: ETIMEDOUT",
    });
    expect(interpret({ status: 2 })).toEqual({
      code: 2,
      message: "shellcheck exited with 2",
    });
  });
});

describe("main", () => {
  it("fails with exit 2 when no shell scripts are discovered", () => {
    const errors: string[] = [];
    const logs: string[] = [];
    let ran = false;

    const code = main({
      root: "/tmp/empty-repo",
      discover: () => [],
      run: () => {
        ran = true;
        return { status: 0 };
      },
      log: (msg) => logs.push(msg),
      error: (msg) => errors.push(msg),
    });

    expect(code).toBe(2);
    expect(ran).toBe(false);
    expect(logs).toEqual([]);
    expect(errors.join("\n")).toMatch(/no shell scripts found/i);
  });

  it("propagates exit 0, 1, and 2 from the runner", () => {
    const okLogs: string[] = [];
    expect(
      main({
        discover: () => ["a.sh", "b.sh"],
        run: () => ({ status: 0 }),
        log: (msg) => okLogs.push(msg),
        error: () => {},
      }),
    ).toBe(0);
    expect(okLogs.join("\n")).toContain("2 shell scripts lint clean");

    const failErrors: string[] = [];
    expect(
      main({
        discover: () => ["a.sh"],
        run: () => ({ status: 1 }),
        log: () => {},
        error: (msg) => failErrors.push(msg),
      }),
    ).toBe(1);
    expect(failErrors.join("\n")).toContain("shellcheck reported problems");

    const missingErrors: string[] = [];
    const enoent = Object.assign(new Error("spawn shellcheck ENOENT"), { code: "ENOENT" });
    expect(
      main({
        discover: () => ["a.sh"],
        run: () => ({ status: null, error: enoent }),
        log: () => {},
        error: (msg) => missingErrors.push(msg),
      }),
    ).toBe(2);
    expect(missingErrors.join("\n")).toContain(INSTALL_HINT);
  });
});
