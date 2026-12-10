#!/usr/bin/env node
/**
 * Lint tracked shell scripts in the repository with ShellCheck (`shellcheck -x`).
 *
 * Discovers tracked `*.sh` files, `.githooks/*` (excluding non-script data
 * files such as `.githooks/lib/fixture-identity.cases`), and any other tracked
 * file whose first line is a POSIX or bash shebang.
 *
 * ShellCheck is a separate binary rather than an npm dependency. A missing
 * binary exits 2 (checker could not run) and is reported differently from
 * scripts that were checked and found faulty, which exits 1.
 *
 * Exit codes: 0 scripts are clean · 1 shellcheck reported problems · 2 the
 * check could not run
 */

import { spawnSync } from "node:child_process";
import { closeSync, lstatSync, openSync, readSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

export const SHELLCHECK_TIMEOUT_MS = 60_000;

export const INSTALL_HINT =
  "shellcheck is not installed. Install it with `brew install shellcheck` (macOS), " +
  "`sudo apt-get install shellcheck` (Debian/Ubuntu), or see " +
  "https://github.com/koalaman/shellcheck#installing";

/** Tracked paths under `.githooks/` that are data fixtures rather than shell scripts. */
export const EXCLUDED_PATHS = new Set([".githooks/lib/fixture-identity.cases"]);

const SHELL_SHEBANG_RE =
  /^#!\s*(?:\/usr\/bin\/env\s+(?:-S\s+)?(?:ba|da|k|a)?sh|\/(?:usr\/)?bin\/(?:ba|da|k|a)?sh)(?:\s|$)/;

/**
 * Returns true if the first line of a file is a POSIX or bash shebang.
 *
 * @param {string} firstLine
 * @returns {boolean}
 */
export function hasShellShebang(firstLine) {
  return SHELL_SHEBANG_RE.test(firstLine.replace(/\r$/, ""));
}

/**
 * Reads the first line of a regular file (up to 256 bytes) without loading
 * the full file into memory. Returns null if the path is not a regular file
 * or cannot be read.
 *
 * @param {string} filePath
 * @returns {string | null}
 */
function readFirstLine(filePath) {
  try {
    if (!lstatSync(filePath).isFile()) return null;
    const fd = openSync(filePath, "r");
    try {
      const buffer = Buffer.alloc(256);
      const bytesRead = readSync(fd, buffer, 0, buffer.length, 0);
      if (bytesRead <= 0) return "";
      const text = buffer.subarray(0, bytesRead).toString("utf8");
      const newline = text.indexOf("\n");
      return newline === -1 ? text : text.slice(0, newline);
    } finally {
      closeSync(fd);
    }
  } catch {
    return null;
  }
}

/**
 * Discovers all tracked shell scripts under `root` using `git ls-files -z`.
 *
 * Matches:
 * - `*.sh`
 * - `.githooks/*` (excluding `EXCLUDED_PATHS`)
 * - any tracked regular file whose first line is a POSIX or bash shebang
 *
 * @param {string} [root]
 * @returns {string[]} sorted, repository-relative paths using forward slashes
 */
export function discoverShellScripts(root = REPO_ROOT) {
  const git = spawnSync("git", ["ls-files", "-z"], {
    cwd: root,
    encoding: "utf8",
    maxBuffer: 64 * 1024 * 1024,
    stdio: ["ignore", "pipe", "pipe"],
  });
  if (git.error) {
    throw new Error(`git ls-files could not run: ${git.error.message}`);
  }
  if (git.status !== 0) {
    const detail = (git.stderr || "").trim() || `exit ${git.status}`;
    throw new Error(`git ls-files failed: ${detail}`);
  }

  const tracked = (git.stdout || "").split("\0").filter((entry) => entry.length > 0);
  /** @type {Set<string>} */
  const matched = new Set();

  for (const relPath of tracked) {
    if (EXCLUDED_PATHS.has(relPath)) continue;
    const absPath = path.join(root, relPath);
    if (relPath.endsWith(".sh") || relPath.startsWith(".githooks/")) {
      try {
        if (lstatSync(absPath).isFile()) matched.add(relPath);
      } catch {
        // Ignore tracked files removed from the working tree.
      }
      continue;
    }
    const firstLine = readFirstLine(absPath);
    if (firstLine !== null && hasShellShebang(firstLine)) {
      matched.add(relPath);
    }
  }

  return [...matched].sort();
}

/**
 * Maps a `spawnSync("shellcheck", ...)` result to the script's exit code contract.
 *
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
 * @typedef {{
 *   root?: string,
 *   discover?: (root: string) => string[],
 *   run?: (files: string[], root: string) => { status: number | null, error?: Error },
 *   log?: (message: string) => void,
 *   error?: (message: string) => void,
 * }} MainOptions
 */

/**
 * @param {string[]} files
 * @param {string} root
 * @returns {{ status: number | null, error?: Error }}
 */
function runShellCheck(files, root) {
  return spawnSync("shellcheck", ["-x", ...files], {
    cwd: root,
    stdio: "inherit",
    timeout: SHELLCHECK_TIMEOUT_MS,
    killSignal: "SIGKILL",
  });
}

/**
 * @param {MainOptions} [options]
 * @returns {number}
 */
export function main(options = {}) {
  const {
    root = REPO_ROOT,
    discover = discoverShellScripts,
    run = runShellCheck,
    log = console.log,
    error = console.error,
  } = options;

  /** @type {string[]} */
  let files;
  try {
    files = discover(root);
  } catch (err) {
    const detail = err instanceof Error ? err.message : String(err);
    error(`FAIL: ${detail}`);
    return 2;
  }

  if (files.length === 0) {
    error(`FAIL: no shell scripts found in ${root} — nothing was checked`);
    return 2;
  }

  const result = run(files, root);
  const { code, message } = interpret(result);
  if (code !== 0) {
    error(`FAIL: ${message}`);
    return code;
  }

  log(`OK: ${files.length} shell scripts lint clean (${files.join(", ")})`);
  return 0;
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) {
  process.exitCode = main();
}
