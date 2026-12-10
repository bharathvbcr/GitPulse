#!/usr/bin/env node
/**
 * Lint all tracked shell scripts in the repository with shellcheck.
 *
 * Discovers tracked scripts dynamically from `git ls-files`: every `.sh` file
 * (including libraries without a shebang such as `.githooks/lib/fixture-identity.sh`)
 * and every extensionless file whose shebang invokes a Bourne-family shell
 * (`sh`, `bash`, `dash`, `ash`, `ksh`), such as `.githooks/*`, `scripts/bin/codesign`,
 * `scripts/bin/lipo`, and runner testdata shims. Non-script files such as
 * `.githooks/lib/fixture-identity.cases` and `Containerfile.linux-test` are excluded.
 *
 * Runs `shellcheck -x` so `source-path=SCRIPTDIR` directives in `.githooks/*`
 * resolve sourced libraries without false SC1091 errors.
 *
 * shellcheck is a separate binary rather than an npm dependency. A missing
 * binary or zero discovered scripts exits 2 (checker could not run) and is
 * reported differently from scripts that were checked and found faulty, which
 * exits 1.
 *
 * Exit codes: 0 scripts are clean · 1 shellcheck found problems · 2 the check could not run
 */

import { spawnSync } from "node:child_process";
import { closeSync, lstatSync, openSync, readSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

export const SHELLCHECK_TIMEOUT_MS = 60_000;

export const INSTALL_HINT =
  "shellcheck is not installed. Install it with `brew install shellcheck`, or see " +
  "https://github.com/koalaman/shellcheck#installing";

const SHELL_SHEBANG_RE =
  /^#!\s*(?:\/usr\/bin\/env\s+(?:-[^\s]+\s+)*|(?:\/[^\s]*\/)?)(?:ba|da|a|k)?sh(?:\s|$)/;

/**
 * Read the first line of a file (up to 256 bytes) without loading large or binary files.
 *
 * @param {string} absPath
 * @returns {string}
 */
function readFirstLine(absPath) {
  let fd;
  try {
    fd = openSync(absPath, "r");
    const buf = Buffer.alloc(256);
    const bytes = readSync(fd, buf, 0, buf.length, 0);
    if (bytes === 0) return "";
    const text = buf.subarray(0, bytes).toString("utf8");
    const newline = text.indexOf("\n");
    return (newline === -1 ? text : text.slice(0, newline)).replace(/\r$/, "");
  } catch {
    return "";
  } finally {
    if (fd !== undefined) closeSync(fd);
  }
}

/**
 * True when a tracked file path (and its first line when needed) is a shell script
 * that shellcheck should lint.
 *
 * @param {string} relPath
 * @param {string} [firstLine]
 * @returns {boolean}
 */
export function isShellScript(relPath, firstLine = "") {
  if (relPath.endsWith(".sh")) return true;
  return SHELL_SHEBANG_RE.test(firstLine);
}

/**
 * Discover all tracked shell scripts under `repoRoot` using `git ls-files -z`.
 *
 * @param {string} [repoRoot]
 * @returns {string[] | null} Sorted repository-relative paths, or null if `git ls-files` failed.
 */
export function trackedShellScripts(repoRoot = REPO_ROOT) {
  const listed = spawnSync("git", ["ls-files", "-z"], {
    cwd: repoRoot,
    encoding: "utf8",
    maxBuffer: 32 * 1024 * 1024,
  });
  if (listed.error || listed.status !== 0) return null;

  /** @type {string[]} */
  const scripts = [];
  for (const relPath of listed.stdout.split("\0")) {
    if (!relPath) continue;
    const absPath = path.join(repoRoot, relPath);
    let stat;
    try {
      stat = lstatSync(absPath);
    } catch {
      continue;
    }
    if (!stat.isFile()) continue;

    if (relPath.endsWith(".sh")) {
      scripts.push(relPath);
      continue;
    }
    if (isShellScript(relPath, readFirstLine(absPath))) {
      scripts.push(relPath);
    }
  }
  return scripts.sort();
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
 * @param {{ repoRoot?: string, shellcheckBin?: string, scripts?: string[] | null }} [options]
 * @returns {number}
 */
export function main(options = {}) {
  const repoRoot = options.repoRoot ?? REPO_ROOT;
  const shellcheckBin = options.shellcheckBin ?? "shellcheck";
  const files = options.scripts !== undefined ? options.scripts : trackedShellScripts(repoRoot);

  if (files === null) {
    console.error(`FAIL: could not list tracked files in ${repoRoot} via git ls-files`);
    return 2;
  }
  if (files.length === 0) {
    console.error(`FAIL: no tracked shell scripts found in ${repoRoot} — nothing was checked`);
    return 2;
  }

  const result = spawnSync(shellcheckBin, ["-x", "--", ...files], {
    cwd: repoRoot,
    stdio: "inherit",
    timeout: SHELLCHECK_TIMEOUT_MS,
    killSignal: "SIGKILL",
  });
  const { code, message } = interpret(result);
  if (code !== 0) {
    console.error(`FAIL: ${message}`);
    return code;
  }
  console.log(`OK: ${files.length} shell scripts lint clean`);
  return 0;
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) {
  process.exitCode = main();
}
