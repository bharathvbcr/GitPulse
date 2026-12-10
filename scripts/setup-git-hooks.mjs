#!/usr/bin/env node
/**
 * Configure Git's `core.hooksPath` to `.githooks` for this checkout.
 *
 * Wired into `package.json`'s `prepare` lifecycle script and `.devcontainer/setup.sh`
 * so fresh clones, devcontainers, and worktrees activate the repository's native
 * pre-commit and pre-push hooks automatically without third-party hook managers.
 *
 * Safe to run repeatedly and safe in CI or non-Git archives:
 *   - Skips silently (exit 0) when `CI` is truthy, `git` is unavailable, or the
 *     current directory is not inside a Git worktree containing `.githooks`.
 *   - Preserves any custom `core.hooksPath` other than `.githooks` with an
 *     informational notice instead of overwriting user configuration.
 *
 * Exit codes: 0 configured, already configured, or skipped · 2 unknown option.
 */

import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { formatUsage, wantsHelp } from "./usage.mjs";

const USAGE = formatUsage({
  name: "setup-git-hooks",
  summary: "Configure local Git core.hooksPath to .githooks when unset.",
  flags: [
    { flag: "-h, --help", description: "Print this usage message and exit 0" },
  ],
  environment: [
    { flag: "CI", description: "Skip silently when set to a truthy value (not 0 or false)" },
  ],
  exits: "0 configured or skipped · 2 unknown option",
});

/**
 * Return true when an environment variable value represents a truthy CI flag.
 *
 * @param {string | undefined} value
 * @returns {boolean}
 */
export function isTruthyCi(value) {
  if (value === undefined) return false;
  const normalized = value.trim().toLowerCase();
  return normalized !== "" && normalized !== "0" && normalized !== "false";
}

/**
 * Return true when a configured hooksPath already points at `.githooks`.
 *
 * @param {string} hooksPath
 * @returns {boolean}
 */
export function isRepoHooksPath(hooksPath) {
  const normalized = hooksPath.trim().replace(/\\/g, "/").replace(/\/+$/, "");
  return normalized === ".githooks" || normalized === "./.githooks";
}

/**
 * Configure `core.hooksPath` to `.githooks` if appropriate.
 *
 * @param {{
 *   cwd?: string,
 *   env?: NodeJS.ProcessEnv,
 *   gitBin?: string,
 *   log?: (message: string) => void,
 *   warn?: (message: string) => void,
 * }} [options]
 * @returns {{ status: "skipped-ci" | "skipped-no-git" | "skipped-not-worktree" | "skipped-no-hooks-dir" | "already-configured" | "preserved-custom" | "configured" | "config-failed", hooksPath?: string }}
 */
export function setupGitHooks(options = {}) {
  const cwd = options.cwd ?? process.cwd();
  const env = options.env ?? process.env;
  const gitBin = options.gitBin ?? "git";
  const log = options.log ?? ((msg) => console.log(msg));
  const warn = options.warn ?? ((msg) => console.error(msg));

  if (isTruthyCi(env.CI)) {
    return { status: "skipped-ci" };
  }

  /** @param {string[]} args */
  const runGit = (args) =>
    spawnSync(gitBin, args, {
      cwd,
      env,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
    });

  const inside = runGit(["rev-parse", "--is-inside-work-tree"]);
  if (inside.error) {
    return { status: "skipped-no-git" };
  }
  if (inside.status !== 0 || inside.stdout.trim() !== "true") {
    return { status: "skipped-not-worktree" };
  }

  const topLevel = runGit(["rev-parse", "--show-toplevel"]);
  if (topLevel.error || topLevel.status !== 0 || !topLevel.stdout.trim()) {
    return { status: "skipped-not-worktree" };
  }

  const repoRoot = topLevel.stdout.trim();
  if (!existsSync(path.join(repoRoot, ".githooks"))) {
    return { status: "skipped-no-hooks-dir" };
  }

  const current = runGit(["config", "--get", "core.hooksPath"]);
  if (current.error) {
    return { status: "skipped-no-git" };
  }

  const existing = current.status === 0 ? current.stdout.trim() : "";
  if (existing) {
    if (isRepoHooksPath(existing)) {
      return { status: "already-configured", hooksPath: existing };
    }
    log(
      `setup-git-hooks: preserving existing core.hooksPath (${existing}). ` +
        `Run \`git config core.hooksPath .githooks\` to use this repository's hooks.`,
    );
    return { status: "preserved-custom", hooksPath: existing };
  }

  const setResult = runGit(["config", "core.hooksPath", ".githooks"]);
  if (setResult.error || setResult.status !== 0) {
    const detail = (setResult.stderr || setResult.error?.message || "").trim();
    warn(`setup-git-hooks: could not set core.hooksPath to .githooks${detail ? `: ${detail}` : ""}`);
    return { status: "config-failed" };
  }

  return { status: "configured", hooksPath: ".githooks" };
}

/**
 * CLI entry point.
 *
 * @param {string[]} argv
 * @param {{ cwd?: string, env?: NodeJS.ProcessEnv, gitBin?: string, log?: (message: string) => void, warn?: (message: string) => void }} [options]
 * @returns {number}
 */
export function main(argv = process.argv.slice(2), options = {}) {
  if (wantsHelp(argv)) {
    (options.log ?? console.log)(USAGE);
    return 0;
  }
  if (argv.length > 0) {
    (options.warn ?? console.error)(`setup-git-hooks: unknown argument: ${argv[0]}\n\n${USAGE}`);
    return 2;
  }
  setupGitHooks(options);
  return 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main());
}
