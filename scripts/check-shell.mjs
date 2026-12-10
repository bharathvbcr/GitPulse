#!/usr/bin/env node
/**
 * Lint all standalone shell scripts in the repository with ShellCheck.
 *
 * `actionlint` checks inline shell snippets inside `.github/workflows/*.yml`,
 * but it never inspects standalone scripts under `.githooks/`, `scripts/`,
 * `.devcontainer/`, `apps/mobile/scripts/`, or `plugins/waylode/hooks/`.
 * Running `shellcheck -x` in strict mode here closes that gap and enforces
 * the `# shellcheck` directives already maintained in `.githooks/`.
 *
 * shellcheck is a separate binary rather than an npm dependency. A missing
 * binary or timeout exits 2 (checker could not run) and is reported
 * differently from scripts that were checked and found faulty, which exits 1.
 *
 * Exit codes: 0 scripts are clean · 1 shellcheck found problems · 2 the check
 * could not run
 */

import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

// ShellCheck analyses 11 small shell scripts; a minute is generous. A kill at
// the deadline arrives as `result.error`, which `interpret` maps to exit 2.
export const SHELLCHECK_TIMEOUT_MS = 60_000;

export const INSTALL_HINT =
  "shellcheck is not installed. Install it with `brew install shellcheck` (macOS) or " +
  "`sudo apt-get install shellcheck` (Debian/Ubuntu), or see " +
  "https://github.com/koalaman/shellcheck#installing";

/**
 * Every standalone shell script covered by CI and `bun run check:shell`.
 * Paths are repository-relative so `shellcheck -x` resolves
 * `# shellcheck source-path=SCRIPTDIR` directives consistently from REPO_ROOT.
 *
 * @type {readonly string[]}
 */
export const SHELL_SCRIPTS = Object.freeze([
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
]);

/**
 * Return any scripts in `scripts` that do not exist under `repoRoot`, so a
 * moved or deleted script is reported explicitly rather than silently skipped.
 *
 * @param {string} [repoRoot]
 * @param {readonly string[]} [scripts]
 * @returns {string[]}
 */
export function missingScripts(repoRoot = REPO_ROOT, scripts = SHELL_SCRIPTS) {
  return scripts.filter((rel) => !existsSync(path.join(repoRoot, rel)));
}

/**
 * @param {{ status: number | null, error?: Error }} result
 * @returns {{ code: number, message: string | null }}
 */
export function interpret(result) {
  if (result.error && /** @type {NodeJS.ErrnoException} */ (result.error).code === "ENOENT") {
    return { code: 2, message: INSTALL_HINT };
  }
  if (result.error) return { code: 2, message: `shellcheck could not run: ${result.error.message}` };
  if (result.status === 0) return { code: 0, message: null };
  if (result.status === 1) return { code: 1, message: "shellcheck reported problems" };
  return { code: 2, message: `shellcheck exited with ${result.status}` };
}

/**
 * @param {{
 *   repoRoot?: string,
 *   scripts?: readonly string[],
 *   spawn?: typeof spawnSync,
 *   log?: (msg: string) => void,
 *   error?: (msg: string) => void,
 * }} [options]
 * @returns {number}
 */
export function main(options = {}) {
  const repoRoot = options.repoRoot ?? REPO_ROOT;
  const scripts = options.scripts ?? SHELL_SCRIPTS;
  const spawn = options.spawn ?? spawnSync;
  const log = options.log ?? console.log;
  const error = options.error ?? console.error;

  if (scripts.length === 0) {
    error("FAIL: no shell scripts configured — nothing was checked");
    return 2;
  }

  const missing = missingScripts(repoRoot, scripts);
  if (missing.length > 0) {
    error(`FAIL: missing shell script(s): ${missing.join(", ")}`);
    return 2;
  }

  const result = spawn("shellcheck", ["-x", "--severity=style", ...scripts], {
    cwd: repoRoot,
    stdio: "inherit",
    timeout: SHELLCHECK_TIMEOUT_MS,
    killSignal: "SIGKILL",
  });
  const { code, message } = interpret(result);
  if (code !== 0) {
    error(`FAIL: ${message}`);
    return code;
  }
  log(`OK: ${scripts.length} shell scripts lint clean (${scripts.join(", ")})`);
  return 0;
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) {
  process.exitCode = main();
}
