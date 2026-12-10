#!/usr/bin/env node
/**
 * Installs Lefthook-managed Git hooks during `bun install` (`prepare`).
 *
 * Skips cleanly (exit 0) when:
 *   - running in CI (`CI` is set and not `0` or `false`), or
 *   - running outside a Git worktree (e.g. a tarball or container build without `.git`), or
 *   - a user has configured a custom `core.hooksPath` other than the legacy `.githooks`.
 *
 * When migrating a checkout that previously ran `git config core.hooksPath .githooks`,
 * unsets that local override before invoking `lefthook install` so Lefthook writes its
 * shims into Git's hooks directory rather than overwriting the tracked `.githooks/`
 * scripts. Never passes `--force`, so custom local hooks are preserved as `.old` backups
 * rather than silently overwritten.
 */
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/**
 * True when the environment indicates a CI runner.
 * @param {NodeJS.ProcessEnv} env
 * @returns {boolean}
 */
export function isCiEnvironment(env = process.env) {
  const raw = env.CI;
  if (raw === undefined) return false;
  const normalized = raw.trim().toLowerCase();
  return normalized !== "" && normalized !== "0" && normalized !== "false";
}

/**
 * Resolves the locally installed `lefthook` binary in `node_modules/.bin`.
 * @param {string} root
 * @param {NodeJS.Platform} platform
 * @returns {string | null}
 */
export function findLefthookBinary(root = REPO_ROOT, platform = process.platform) {
  const candidates =
    platform === "win32"
      ? ["lefthook.exe", "lefthook.cmd", "lefthook"]
      : ["lefthook"];
  for (const name of candidates) {
    const full = path.join(root, "node_modules", ".bin", name);
    if (existsSync(full)) return full;
  }
  return null;
}

/**
 * Checks whether `cwd` is inside a Git worktree.
 * @param {string} cwd
 * @param {NodeJS.ProcessEnv} env
 * @returns {boolean}
 */
export function isInsideGitWorktree(cwd, env = process.env) {
  const res = spawnSync("git", ["rev-parse", "--is-inside-work-tree"], {
    cwd,
    env,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  });
  return res.status === 0 && res.stdout.trim() === "true";
}

/**
 * Reads local `core.hooksPath` if configured in the repository or worktree.
 * @param {string} cwd
 * @param {NodeJS.ProcessEnv} env
 * @returns {string | null}
 */
export function readLocalHooksPath(cwd, env = process.env) {
  const res = spawnSync("git", ["config", "--local", "--get", "core.hooksPath"], {
    cwd,
    env,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  });
  if (res.status !== 0) return null;
  const value = res.stdout.trim();
  return value.length > 0 ? value : null;
}

/**
 * Reads the effective `core.hooksPath` across all Git config scopes (worktree,
 * local, global, system).
 * @param {string} cwd
 * @param {NodeJS.ProcessEnv} env
 * @returns {string | null}
 */
export function readEffectiveHooksPath(cwd, env = process.env) {
  const res = spawnSync("git", ["config", "--get", "core.hooksPath"], {
    cwd,
    env,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  });
  if (res.status !== 0) return null;
  const value = res.stdout.trim();
  return value.length > 0 ? value : null;
}

/**
 * Runs Lefthook hook installation with CI, worktree, and custom-hooksPath guards.
 * @param {{ cwd?: string, env?: NodeJS.ProcessEnv, lefthookBin?: string | null }} [options]
 * @returns {{ status: number, skipped?: string, stderr?: string }}
 */
export function installHooks(options = {}) {
  const cwd = options.cwd ?? REPO_ROOT;
  const env = options.env ?? process.env;

  if (isCiEnvironment(env)) {
    return { status: 0, skipped: "ci" };
  }

  if (!isInsideGitWorktree(cwd, env)) {
    return { status: 0, skipped: "not-a-git-worktree" };
  }

  const localHooksPath = readLocalHooksPath(cwd, env);
  if (localHooksPath !== null) {
    const normalized = localHooksPath.replace(/\\/g, "/").replace(/\/+$/, "");
    if (normalized === ".githooks" || normalized === "./.githooks") {
      // Migrate checkouts that previously ran `git config core.hooksPath .githooks`
      // so Lefthook installs into Git's hooks directory instead of tracked `.githooks/`.
      spawnSync("git", ["config", "--local", "--unset", "core.hooksPath"], {
        cwd,
        env,
        stdio: "ignore",
      });
    }
  }

  const effectiveHooksPath = readEffectiveHooksPath(cwd, env);
  if (effectiveHooksPath !== null) {
    process.stderr.write(
      `prepare: skipping lefthook install because core.hooksPath is set to '${effectiveHooksPath}'.\n`,
    );
    return { status: 0, skipped: "custom-hooks-path" };
  }

  const bin = options.lefthookBin !== undefined ? options.lefthookBin : findLefthookBinary(REPO_ROOT);
  if (!bin) {
    process.stderr.write("prepare: lefthook binary not found in node_modules/.bin; skipping hook install.\n");
    return { status: 0, skipped: "missing-binary" };
  }

  const result = spawnSync(bin, ["install"], {
    cwd,
    env,
    encoding: "utf8",
    stdio: ["ignore", "inherit", "pipe"],
  });

  if (result.stderr) {
    process.stderr.write(result.stderr);
  }

  if (result.error) {
    process.stderr.write(`prepare: failed to run lefthook install: ${result.error.message}\n`);
    return { status: 1, stderr: result.error.message };
  }

  return { status: result.status ?? 1, stderr: result.stderr ?? "" };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const outcome = installHooks();
  process.exit(outcome.status);
}
