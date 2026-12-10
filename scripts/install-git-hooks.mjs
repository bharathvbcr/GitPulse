#!/usr/bin/env node
/**
 * Configure local Git hooks (`core.hooksPath = .githooks`) idempotently.
 *
 * Wired into `package.json` (`prepare` and `hooks:install`) and
 * `.devcontainer/setup.sh` so fresh local clones and dev containers activate
 * `.githooks` automatically without breaking CI, tarball builds without `.git`,
 * or environments without `git`.
 */
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const HOOKS_DIR = ".githooks";

/**
 * Return true when the environment indicates a CI run.
 *
 * @param {NodeJS.ProcessEnv} env
 * @returns {boolean}
 */
export function isCiEnvironment(env = process.env) {
  const raw = env.CI;
  if (raw === undefined) return false;
  const normalized = String(raw).trim().toLowerCase();
  return normalized !== "" && normalized !== "0" && normalized !== "false";
}

/**
 * Install `.githooks` into local git config for `cwd`.
 *
 * Never throws or fails installation on CI, non-git directories, or missing `git`.
 *
 * @param {{
 *   cwd?: string,
 *   env?: NodeJS.ProcessEnv,
 *   spawn?: typeof spawnSync,
 * }} [options]
 * @returns {{ status: "installed" | "already-configured" | "skipped", reason: string }}
 */
export function installGitHooks(options = {}) {
  const cwd = options.cwd ?? process.cwd();
  const env = options.env ?? process.env;
  const run = options.spawn ?? spawnSync;

  if (isCiEnvironment(env)) {
    return { status: "skipped", reason: "CI environment detected" };
  }

  // `.git` is a directory in a standard clone and a file in a git worktree.
  if (!existsSync(path.join(cwd, ".git"))) {
    return { status: "skipped", reason: "not a git checkout (.git missing)" };
  }

  if (!existsSync(path.join(cwd, HOOKS_DIR))) {
    return { status: "skipped", reason: `${HOOKS_DIR} directory missing` };
  }

  const readConfig = run("git", ["config", "--local", "--get", "core.hooksPath"], {
    cwd,
    env,
    encoding: "utf8",
  });

  if (readConfig.error) {
    const err = /** @type {NodeJS.ErrnoException} */ (readConfig.error);
    return {
      status: "skipped",
      reason: `git unavailable (${err.code ?? err.message})`,
    };
  }

  if (readConfig.status === 0) {
    const current = String(readConfig.stdout ?? "").trim();
    if (current === HOOKS_DIR) {
      return { status: "already-configured", reason: `core.hooksPath is already ${HOOKS_DIR}` };
    }
    if (current !== "") {
      return {
        status: "skipped",
        reason: `preserving custom core.hooksPath (${current})`,
      };
    }
  } else if (readConfig.status !== 1) {
    // Exit status 1 from `git config --get` means the key is unset.
    // Any other non-zero exit code indicates git could not read the repo config.
    return {
      status: "skipped",
      reason: `could not read local git config (exit ${readConfig.status})`,
    };
  }

  const writeConfig = run("git", ["config", "--local", "core.hooksPath", HOOKS_DIR], {
    cwd,
    env,
    encoding: "utf8",
  });

  if (writeConfig.error || writeConfig.status !== 0) {
    const err = /** @type {NodeJS.ErrnoException | undefined} */ (writeConfig.error);
    const detail = err ? String(err.code ?? err.message) : `exit ${writeConfig.status}`;
    return {
      status: "skipped",
      reason: `could not set core.hooksPath (${detail})`,
    };
  }

  return { status: "installed", reason: `set core.hooksPath to ${HOOKS_DIR}` };
}

const isMain =
  process.argv[1] !== undefined &&
  path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));

if (isMain) {
  const result = installGitHooks();
  if (result.status === "installed") {
    console.log(`install-git-hooks: configured core.hooksPath=${HOOKS_DIR}`);
  }
}
