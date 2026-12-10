#!/usr/bin/env node
/**
 * Configure Git's `core.hooksPath` to `.githooks` for this worktree.
 *
 * Wired into `package.json`'s `prepare` lifecycle script and
 * `.devcontainer/setup.sh` so fresh clones and dev containers enable the
 * repository's native hooks automatically without manual Git commands.
 *
 * Behaviour:
 *   - Skips (exits 0) when `CI` is set to a truthy value.
 *   - Skips (exits 0) when run outside a Git worktree or when `.githooks` is
 *     absent from the repository root.
 *   - Idempotent: exits 0 quietly when `core.hooksPath` already points to
 *     `.githooks` (or the equivalent resolved path).
 *   - Preserves custom setups: warns on stderr and exits 0 without overwriting
 *     when `core.hooksPath` is already set to another directory.
 *
 * Exit codes: 0 configured or skipped · 1 git config failed · 2 unknown option.
 */

import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { formatUsage, wantsHelp } from "./usage.mjs";

export const DEFAULT_HOOKS_PATH = ".githooks";

/**
 * Whether `env.CI` indicates a CI environment where local Git hook setup
 * should be skipped.
 *
 * @param {NodeJS.ProcessEnv} env
 * @returns {boolean}
 */
export function isCiEnv(env) {
  const value = env.CI;
  if (value === undefined) return false;
  const trimmed = value.trim().toLowerCase();
  return trimmed !== "" && trimmed !== "0" && trimmed !== "false";
}

/**
 * @typedef {{ status: number | null, stdout: string, stderr: string, error?: Error }} GitResult
 * @typedef {(args: string[], cwd: string, env: NodeJS.ProcessEnv) => GitResult} GitRunner
 */

/** @type {GitRunner} */
function runGit(args, cwd, env) {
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
 * Normalize two paths relative to `repoRoot` to detect whether an existing
 * `core.hooksPath` already points to `.githooks` (e.g. `.githooks`,
 * `./.githooks`, or `<repoRoot>/.githooks`).
 *
 * @param {string} repoRoot
 * @param {string} configured
 * @param {string} target
 * @returns {boolean}
 */
function pointsToSameHooksDir(repoRoot, configured, target) {
  if (configured === target) return true;
  const resolvedConfigured = path.resolve(repoRoot, configured);
  const resolvedTarget = path.resolve(repoRoot, target);
  return resolvedConfigured === resolvedTarget;
}

/**
 * @typedef {"configured" | "already-configured" | "skipped-ci" | "skipped-not-git" | "skipped-no-hooks-dir" | "preserved-custom" | "failed"} SetupOutcome
 * @typedef {{
 *   cwd?: string,
 *   env?: NodeJS.ProcessEnv,
 *   git?: GitRunner,
 *   log?: (message: string) => void,
 *   warn?: (message: string) => void,
 *   error?: (message: string) => void,
 * }} SetupOptions
 */

/**
 * Configure `core.hooksPath` to `.githooks` idempotently.
 *
 * @param {SetupOptions} [options]
 * @returns {{ code: number, outcome: SetupOutcome }}
 */
export function setupGithooks(options = {}) {
  const {
    cwd = process.cwd(),
    env = process.env,
    git = runGit,
    log = console.log,
    warn = console.warn,
    error = console.error,
  } = options;

  if (isCiEnv(env)) {
    return { code: 0, outcome: "skipped-ci" };
  }

  const inside = git(["rev-parse", "--is-inside-work-tree"], cwd, env);
  if (inside.error || inside.status !== 0 || inside.stdout.trim() !== "true") {
    return { code: 0, outcome: "skipped-not-git" };
  }

  const topLevelResult = git(["rev-parse", "--show-toplevel"], cwd, env);
  if (topLevelResult.error || topLevelResult.status !== 0) {
    return { code: 0, outcome: "skipped-not-git" };
  }
  const repoRoot = topLevelResult.stdout.trim();
  if (!repoRoot || !existsSync(path.join(repoRoot, DEFAULT_HOOKS_PATH))) {
    return { code: 0, outcome: "skipped-no-hooks-dir" };
  }

  const currentResult = git(["config", "--get", "core.hooksPath"], repoRoot, env);
  if (currentResult.error) {
    error(`setup-githooks: failed to read core.hooksPath: ${currentResult.error.message}`);
    return { code: 1, outcome: "failed" };
  }
  if (currentResult.status === 0) {
    const current = currentResult.stdout.trim();
    if (pointsToSameHooksDir(repoRoot, current, DEFAULT_HOOKS_PATH)) {
      return { code: 0, outcome: "already-configured" };
    }
    warn(
      `setup-githooks: warning: core.hooksPath is already set to ${JSON.stringify(current)}; ` +
        `leaving custom hook path unchanged (repository default is ${JSON.stringify(DEFAULT_HOOKS_PATH)}).`,
    );
    return { code: 0, outcome: "preserved-custom" };
  }
  // `git config --get` exits 1 when the key is unset; any other non-zero exit is an error.
  if (currentResult.status !== 1) {
    const detail = currentResult.stderr.trim() || `exit ${currentResult.status}`;
    error(`setup-githooks: failed to read core.hooksPath: ${detail}`);
    return { code: 1, outcome: "failed" };
  }

  const setResult = git(["config", "core.hooksPath", DEFAULT_HOOKS_PATH], repoRoot, env);
  if (setResult.error || setResult.status !== 0) {
    const detail = setResult.error ? setResult.error.message : setResult.stderr.trim() || `exit ${setResult.status}`;
    error(`setup-githooks: failed to set core.hooksPath to ${DEFAULT_HOOKS_PATH}: ${detail}`);
    return { code: 1, outcome: "failed" };
  }

  log(`setup-githooks: configured core.hooksPath to ${DEFAULT_HOOKS_PATH}`);
  return { code: 0, outcome: "configured" };
}

export function usage() {
  return formatUsage({
    name: "setup-githooks",
    summary: "Configure Git core.hooksPath to .githooks idempotently (skipped in CI or outside Git).",
    flags: [{ flag: "--help, -h", description: "print this message and exit 0" }],
    environment: [{ flag: "CI", description: "when set to a truthy value, skip Git hook configuration and exit 0" }],
    exits: "0 configured or skipped · 1 git config failed · 2 unknown option",
  });
}

/**
 * @param {string[]} [argv]
 * @returns {number}
 */
export function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(usage());
    return 0;
  }
  if (argv.length > 0) {
    console.error(`setup-githooks: unknown argument: ${argv[0]}`);
    console.error("Run with --help for usage.");
    return 2;
  }
  return setupGithooks().code;
}

const isDirectRun =
  process.argv[1] !== undefined && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);
if (isDirectRun) {
  process.exit(main());
}
