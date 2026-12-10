#!/usr/bin/env node
/**
 * Guarded Lefthook installer invoked by `package.json` `prepare` (during `bun install`).
 *
 * Skips cleanly (exit 0) when:
 *   - Running in CI (`CI` is set and not `0` / `false`),
 *   - Running outside a Git repository (e.g. a tarball export) or without `git`,
 *   - A custom `core.hooksPath` is configured locally or globally (so existing
 *     or sandboxed hook setups do not fail `bun install`).
 *
 * Fails closed (non-zero) when all guards pass and `lefthook install` fails.
 */
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/**
 * Returns true when the environment indicates a CI runner.
 *
 * @param {NodeJS.ProcessEnv} env
 * @returns {boolean}
 */
export function isCiEnv(env = process.env) {
  const raw = env.CI;
  if (!raw) return false;
  const normalized = raw.trim().toLowerCase();
  return normalized !== "" && normalized !== "0" && normalized !== "false";
}

/**
 * Resolves the local Lefthook executable across macOS, Linux, and Windows.
 *
 * @param {string} repoRoot
 * @param {NodeJS.Platform} platform
 * @returns {string | null}
 */
export function resolveLefthookBin(repoRoot = REPO_ROOT, platform = process.platform) {
  const binDir = path.join(repoRoot, "node_modules", ".bin");
  const candidates =
    platform === "win32"
      ? [path.join(binDir, "lefthook.cmd"), path.join(binDir, "lefthook.exe"), path.join(binDir, "lefthook")]
      : [path.join(binDir, "lefthook")];
  for (const candidate of candidates) {
    if (existsSync(candidate)) return candidate;
  }
  return null;
}

/**
 * Installs Lefthook Git hooks in `cwd` unless guarded off by CI, non-Git directory,
 * or a configured `core.hooksPath`.
 *
 * @param {{ cwd?: string; env?: NodeJS.ProcessEnv; lefthookBin?: string }} [options]
 * @returns {{ status: number; skipped?: string; stderr?: string }}
 */
export function installGitHooks(options = {}) {
  const cwd = options.cwd ?? REPO_ROOT;
  const env = options.env ?? process.env;

  if (isCiEnv(env)) {
    return { status: 0, skipped: "CI" };
  }

  const gitCheck = spawnSync("git", ["rev-parse", "--git-dir"], {
    cwd,
    env,
    encoding: "utf8",
  });
  if (gitCheck.error || gitCheck.status !== 0) {
    return { status: 0, skipped: "not-a-git-repo" };
  }

  const hooksPathCheck = spawnSync("git", ["config", "--get", "core.hooksPath"], {
    cwd,
    env,
    encoding: "utf8",
  });
  const customHooksPath = (hooksPathCheck.stdout ?? "").trim();
  if (hooksPathCheck.status === 0 && customHooksPath !== "") {
    return { status: 0, skipped: `custom-hooks-path:${customHooksPath}` };
  }

  const lefthookBin = options.lefthookBin ?? resolveLefthookBin(REPO_ROOT);
  if (!lefthookBin) {
    return {
      status: 1,
      stderr: "install-git-hooks: lefthook binary not found in node_modules/.bin. Run `bun install`.",
    };
  }

  const install = spawnSync(lefthookBin, ["install"], {
    cwd,
    env,
    encoding: "utf8",
    shell: process.platform === "win32" && lefthookBin.endsWith(".cmd"),
  });

  if (install.error) {
    return { status: 1, stderr: `install-git-hooks: failed to run lefthook: ${install.error.message}` };
  }
  if (install.status !== 0) {
    return {
      status: install.status ?? 1,
      stderr: (install.stderr || install.stdout || "lefthook install failed").trim(),
    };
  }
  return { status: 0 };
}

const isEntrypoint =
  process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url);

if (isEntrypoint) {
  const result = installGitHooks();
  if (result.skipped?.startsWith("custom-hooks-path:")) {
    const customPath = result.skipped.slice("custom-hooks-path:".length);
    console.log(
      `install-git-hooks: skipping Lefthook install because core.hooksPath is set to '${customPath}'.` +
        (customPath === ".githooks"
          ? " To switch to Lefthook, run: git config --unset core.hooksPath && bun run prepare"
          : ""),
    );
  }
  if (result.status !== 0 && result.stderr) {
    console.error(result.stderr);
  }
  process.exit(result.status);
}
