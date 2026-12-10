import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import { GATES } from "./ci-local.mjs";
import { INSTALL_HINT, interpret, isShellScript, main, trackedShellScripts } from "./check-shell.mjs";

const REPO_ROOT = fileURLToPath(new URL("..", import.meta.url));

describe("check:shell", () => {
  it("discovers tracked .sh scripts, githooks, and extensionless shell wrappers", () => {
    const files = trackedShellScripts(REPO_ROOT);
    expect(files).not.toBeNull();
    expect(files).toContain(".devcontainer/setup.sh");
    expect(files).toContain(".githooks/pre-commit");
    expect(files).toContain(".githooks/pre-merge-commit");
    expect(files).toContain(".githooks/pre-push");
    expect(files).toContain(".githooks/lib/fixture-commits.sh");
    // Has no shebang, only `# shellcheck shell=bash`, so .sh matching keeps it covered.
    expect(files).toContain(".githooks/lib/fixture-identity.sh");
    expect(files).toContain("scripts/bin/codesign");
    expect(files).toContain("scripts/bin/lipo");
    expect(files).toContain("plugins/waylode/hooks/waylode-worktree.sh");
    expect(files).toContain("apps/mobile/scripts/build-rust-ffi.sh");
    expect(files).toContain("src-tauri/src/runner/scripts/prepare.v1.sh");
  });

  it("excludes non-script tracked files such as data tables and Containerfiles", () => {
    const files = trackedShellScripts(REPO_ROOT);
    expect(files).not.toBeNull();
    expect(files).not.toContain(".githooks/lib/fixture-identity.cases");
    expect(files).not.toContain("Containerfile.linux-test");
    expect(files).not.toContain("package.json");
  });

  it("classifies shell scripts by .sh suffix or Bourne-family shebang", () => {
    expect(isShellScript("foo/bar.sh", "")).toBe(true);
    expect(isShellScript(".githooks/lib/fixture-identity.sh", "# shellcheck shell=bash")).toBe(true);
    expect(isShellScript("scripts/bin/codesign", "#!/usr/bin/env bash")).toBe(true);
    expect(isShellScript("scripts/bin/shim", "#!/bin/sh -eu")).toBe(true);
    expect(isShellScript("scripts/bin/dash-shim", "#!/usr/bin/env -S dash")).toBe(true);
    expect(isShellScript("scripts/bin/ksh-shim", "#!/bin/ksh")).toBe(true);

    expect(isShellScript(".githooks/lib/fixture-identity.cases", "# comment")).toBe(false);
    expect(isShellScript("Containerfile.linux-test", "FROM ubuntu:24.04")).toBe(false);
    expect(isShellScript("scripts/check-shell.mjs", "#!/usr/bin/env node")).toBe(false);
    expect(isShellScript("scripts/tool.py", "#!/usr/bin/env python3")).toBe(false);
  });

  it("separates missing shellcheck (exit 2) from lint findings (exit 1) and clean pass (exit 0)", () => {
    const enoent = Object.assign(new Error("spawn shellcheck ENOENT"), { code: "ENOENT" });
    expect(interpret({ status: null, error: enoent })).toEqual({ code: 2, message: INSTALL_HINT });
    expect(interpret({ status: 0 })).toEqual({ code: 0, message: null });
    expect(interpret({ status: 1 })).toEqual({ code: 1, message: "shellcheck reported problems" });
    expect(interpret({ status: 2 }).code).toBe(2);
    expect(interpret({ status: 3 }).code).toBe(2);
    expect(interpret({ status: null, error: new Error("ETIMEDOUT") }).code).toBe(2);
  });

  it("exits 2 when zero scripts are discovered or shellcheck is missing", () => {
    const errSpy = vi.spyOn(console, "error").mockImplementation(() => {});
    try {
      expect(main({ repoRoot: REPO_ROOT, scripts: [] })).toBe(2);
      expect(main({ repoRoot: REPO_ROOT, scripts: null })).toBe(2);
      expect(
        main({
          repoRoot: REPO_ROOT,
          scripts: [".devcontainer/setup.sh"],
          shellcheckBin: "shellcheck-definitely-not-installed-binary",
        }),
      ).toBe(2);
    } finally {
      errSpy.mockRestore();
    }
  });

  it("wires check:shell into package.json, ci.yml, ci-local.mjs, and .devcontainer/setup.sh", () => {
    const pkg = JSON.parse(readFileSync(path.join(REPO_ROOT, "package.json"), "utf8")) as {
      scripts: Record<string, string>;
    };
    expect(pkg.scripts["check:shell"]).toBe("node scripts/check-shell.mjs");

    const gate = GATES.find((g) => g.id === "shell-lint");
    expect(gate).toBeDefined();
    expect(gate?.program).toBe("bun");
    expect(gate?.args).toEqual(["run", "check:shell"]);
    expect(gate?.covers).toEqual(["bun run check:shell"]);

    const ci = readFileSync(path.join(REPO_ROOT, ".github/workflows/ci.yml"), "utf8");
    const installIdx = ci.indexOf("- name: Install shellcheck");
    const lintIdx = ci.indexOf("- name: Shell Script Lint");
    expect(installIdx).toBeGreaterThan(-1);
    expect(lintIdx).toBeGreaterThan(installIdx);
    const installBlock = ci.slice(installIdx, lintIdx);
    expect(installBlock).toContain("if: ${{ !cancelled() && matrix.os == 'ubuntu-latest' }}");
    expect(installBlock).toContain(
      "11b3672390576d2dc9d7172d52d51a90f917100b07e0f840a1a96bcc6bc9294e",
    );
    expect(installBlock).toContain("sha256sum -c -");
    const lintBlock = ci.slice(lintIdx, lintIdx + 200);
    expect(lintBlock).toContain("if: ${{ !cancelled() && matrix.os == 'ubuntu-latest' }}");
    expect(lintBlock).toContain("run: bun run check:shell");

    const setupSh = readFileSync(path.join(REPO_ROOT, ".devcontainer/setup.sh"), "utf8");
    expect(setupSh).toContain("SHELLCHECK_VERSION=0.12.0");
    expect(setupSh).toContain(
      "SHELLCHECK_SHA256=11b3672390576d2dc9d7172d52d51a90f917100b07e0f840a1a96bcc6bc9294e",
    );
    expect(setupSh).toContain(
      "SHELLCHECK_SHA256=67c620344c90f87fe229844d537bc45499c9e6bb93efeb136d0ccf05b6f51aed",
    );
  });
});
