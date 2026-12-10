#!/usr/bin/env node
/**
 * Configure Git's local `core.hooksPath` to `.githooks` during `bun install`
 * (`package.json` `prepare` script).
 *
 * Exits 0 without mutating Git config when:
 * - `CI` is set (standard CI runners should not mutate local Git config)
 * - `git` is unavailable
 * - the current directory is outside a Git worktree
 * - `core.hooksPath` is already `.githooks` (silent)
 * - `core.hooksPath` is set to another custom path (preserved with a warning)
 */

import { spawnSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { formatUsage, wantsHelp } from "./usage.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const EXPECTED_HOOKS_PATH = ".githooks";

/**
 * @typedef {{ status: number | null, stdout: string, stderr: string, error?: NodeJS.ErrnoException }} GitResult
 * @typedef {(args: string[], options: { cwd: string, env: NodeJS.ProcessEnv }) => GitResult} GitRunner
 */

/** @type {GitRunner} */
function defaultRunGit(args, { cwd, env }) {
  const result = spawnSync("git", args, {
    cwd,
    env,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  });
  return {
    status: result.status,
    stdout: result.stdout ?? "",
    stderr: result.stderr ?? "",
    error: result.error,
  };
}

/**
 * Whether `CI` is set to a truthy value.
 *
 * @param {NodeJS.ProcessEnv} env
 * @returns {boolean}
 */
export function isCiEnvironment(env) {
  const value = env.CI;
  if (value === undefined) return false;
  const trimmed = value.trim().toLowerCase();
  return trimmed !== "" && trimmed !== "0" && trimmed !== "false";
}

/**
 * @typedef {{
 *   cwd?: string,
 *   env?: NodeJS.ProcessEnv,
 *   runGit?: GitRunner,
 *   log?: (message: string) => void,
 *   warn?: (message: string) => void,
 * }} SetupGithooksOptions
 * @typedef {{
 *   code: number,
 *   action: "skipped-ci" | "skipped-no-git" | "skipped-not-worktree" | "already-configured" | "configured" | "preserved-custom" | "error",
 * }} SetupGithooksResult
 */

/**
 * @param {SetupGithooksOptions} [options]
 * @returns {SetupGithooksResult}
 */
export function setupGithooks(options = {}) {
  const {
    cwd = REPO_ROOT,
    env = process.env,
    runGit = defaultRunGit,
    log = (message) => console.log(message),
    warn = (message) => console.warn(message),
  } = options;

  if (isCiEnvironment(env)) {
    return { code: 0, action: "skipped-ci" };
  }

  const gitDir = runGit(["rev-parse", "--git-dir"], { cwd, env });
  if (gitDir.error) {
    return { code: 0, action: "skipped-no-git" };
  }
  if (gitDir.status !== 0 || gitDir.stdout.trim() === "") {
    return { code: 0, action: "skipped-not-worktree" };
  }

  const insideWorkTree = runGit(["rev-parse", "--is-inside-work-tree"], { cwd, env });
  if (insideWorkTree.error) {
    return { code: 0, action: "skipped-no-git" };
  }
  if (insideWorkTree.status !== 0 || insideWorkTree.stdout.trim() !== "true") {
    return { code: 0, action: "skipped-not-worktree" };
  }

  const existing = runGit(["config", "--local", "--get", "core.hooksPath"], { cwd, env });
  if (existing.error) {
    return { code: 0, action: "skipped-no-git" };
  }

  // `git config --get` exits 1 when the key is unset.
  if (existing.status === 0) {
    const current = existing.stdout.trim();
    if (current === EXPECTED_HOOKS_PATH) {
      return { code: 0, action: "already-configured" };
    }
    if (current !== "") {
      warn(
        `setup-githooks: preserving custom core.hooksPath (${JSON.stringify(current)}); ` +
          `repository hooks live in ${EXPECTED_HOOKS_PATH}.`,
      );
      return { code: 0, action: "preserved-custom" };
    }
  } else if (existing.status !== 1) {
    const detail = existing.stderr.trim() || `exit ${existing.status}`;
    warn(`setup-githooks: could not read local core.hooksPath (${detail}).`);
    return { code: 1, action: "error" };
  }

  const setResult = runGit(["config", "--local", "core.hooksPath", EXPECTED_HOOKS_PATH], { cwd, env });
  if (setResult.error || setResult.status !== 0) {
    const detail = setResult.error ? setResult.error.message : setResult.stderr.trim() || `exit ${setResult.status}`;
    warn(`setup-githooks: failed to set core.hooksPath to ${EXPECTED_HOOKS_PATH} (${detail}).`);
    return { code: 1, action: "error" };
  }

  log(`setup-githooks: configured local core.hooksPath to ${EXPECTED_HOOKS_PATH}`);
  return { code: 0, action: "configured" };
}

/**
 * @param {string[]} [argv]
 * @returns {number}
 */
export function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(
      formatUsage({
        name: "setup-githooks",
        summary: "Configure local Git core.hooksPath to .githooks when inside a local Git worktree.",
        flags: [{ flag: "-h, --help", description: "Show this help message and exit." }],
        environment: [{ flag: "CI", description: "When set to a truthy value, skip Git config mutation and exit 0." }],
        exits: "0 configured/preserved/skipped · 1 Git config error · 2 unknown option",
      }),
    );
    return 0;
  }
  if (argv.length > 0) {
    console.error(`setup-githooks: unknown argument ${JSON.stringify(argv[0])}`);
    return 2;
  }
  return setupGithooks().code;
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) {
  process.exitCode = main();
}
