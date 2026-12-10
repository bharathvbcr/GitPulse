#!/usr/bin/env node
/**
 * CI-safe Lefthook installer invoked by `package.json`'s `prepare` script
 * and `bun run hooks:install`.
 *
 * - Skips silently when `CI` is truthy (unless `--force` is passed) or when
 *   `LEFTHOOK=0` / `LEFTHOOK=false`, so CI and release builds never install
 *   local hooks.
 * - Unsets any stale local `core.hooksPath` (e.g. `.githooks` from an older
 *   manual setup) so Lefthook-managed hooks in `.git/hooks/` are never
 *   silently shadowed.
 * - Invokes the local `lefthook` binary via Node so it works identically on
 *   Linux, macOS, and Windows.
 */
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/**
 * Returns true when an env var value represents an explicit truthy flag.
 *
 * @param {string | undefined} value
 * @returns {boolean}
 */
export function isTruthyEnv(value) {
  if (value === undefined) return false;
  const normalized = value.trim().toLowerCase();
  return normalized !== "" && normalized !== "0" && normalized !== "false";
}

/**
 * Returns true when an env var value represents an explicit opt-out.
 *
 * @param {string | undefined} value
 * @returns {boolean}
 */
export function isFalsyOptOut(value) {
  if (value === undefined) return false;
  const normalized = value.trim().toLowerCase();
  return normalized === "0" || normalized === "false";
}

/**
 * Installs Lefthook hooks in `cwd`.
 *
 * @param {{ cwd?: string; env?: NodeJS.ProcessEnv; force?: boolean; lefthookBin?: string }} [options]
 * @returns {{ status: number; skipped?: string; unsetLocalHooksPath?: boolean; globalHooksPathWarning?: string }}
 */
export function installHooks(options = {}) {
  const cwd = options.cwd ?? REPO_ROOT;
  const env = options.env ?? process.env;
  const force = options.force ?? false;
  const lefthookBin = options.lefthookBin ?? path.join(REPO_ROOT, "node_modules", "lefthook", "bin", "index.js");

  if (!force && isTruthyEnv(env.CI)) {
    return { status: 0, skipped: "CI environment detected" };
  }
  if (!force && isFalsyOptOut(env.LEFTHOOK)) {
    return { status: 0, skipped: "LEFTHOOK disabled via environment" };
  }

  const inGitRepo = spawnSync("git", ["rev-parse", "--git-dir"], {
    cwd,
    env,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  });
  if (inGitRepo.error || inGitRepo.status !== 0) {
    return { status: 0, skipped: "not a Git working tree" };
  }

  if (!existsSync(lefthookBin)) {
    return { status: 0, skipped: "lefthook package not installed" };
  }

  let unsetLocalHooksPath = false;
  const localHooksPath = spawnSync("git", ["config", "--local", "--get", "core.hooksPath"], {
    cwd,
    env,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  });
  if (!localHooksPath.error && localHooksPath.status === 0 && localHooksPath.stdout.trim() !== "") {
    const previous = localHooksPath.stdout.trim();
    const unset = spawnSync("git", ["config", "--local", "--unset-all", "core.hooksPath"], {
      cwd,
      env,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
    });
    if (unset.error || unset.status !== 0) {
      console.error(`hooks:install: failed to unset local core.hooksPath (${previous}): ${unset.stderr ?? unset.error}`);
      return { status: 1 };
    }
    unsetLocalHooksPath = true;
    console.log(`hooks:install: unset stale local core.hooksPath (${previous}) so Lefthook hooks take effect.`);
  }

  let globalHooksPathWarning;
  const effectiveHooksPath = spawnSync("git", ["config", "--get", "core.hooksPath"], {
    cwd,
    env,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  });
  if (!effectiveHooksPath.error && effectiveHooksPath.status === 0 && effectiveHooksPath.stdout.trim() !== "") {
    const active = effectiveHooksPath.stdout.trim();
    globalHooksPathWarning =
      `hooks:install: warning: global/system core.hooksPath is set to '${active}', which shadows .git/hooks/.`;
    console.warn(globalHooksPathWarning);
    if (!force) {
      console.warn(
        "hooks:install: skipping automatic Lefthook installation during prepare. Unset the global core.hooksPath or run `bun run hooks:install`.",
      );
      return { status: 0, skipped: "global core.hooksPath is set", unsetLocalHooksPath, globalHooksPathWarning };
    }
  }

  const install = spawnSync(process.execPath, [lefthookBin, "install"], {
    cwd,
    env,
    stdio: "inherit",
  });
  if (install.error) {
    console.error(`hooks:install: failed to execute lefthook: ${install.error.message}`);
    return { status: 1, unsetLocalHooksPath, globalHooksPathWarning };
  }
  return {
    status: install.status ?? 1,
    unsetLocalHooksPath,
    globalHooksPathWarning,
  };
}

const isDirectExecution =
  process.argv[1] !== undefined && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);

if (isDirectExecution) {
  const force = process.argv.includes("--force");
  const result = installHooks({ force });
  process.exit(result.status);
}
