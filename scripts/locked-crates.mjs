#!/usr/bin/env node
/**
 * Helpers for locating locked Cargo git dependencies (DevCouncil & MarkDev
 * crates) and sibling checkouts.
 *
 * Replaces `scripts/vendor-crates.mjs`: Waylode no longer vendors copies of
 * DevCouncil or MarkDev crates under `src-tauri/vendored/`. Instead, those
 * crates are pinned as Cargo git dependencies in `src-tauri/Cargo.toml` and
 * `src-tauri/Cargo.lock`.
 */
import { execFileSync } from "node:child_process";
import { existsSync, readdirSync, readFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const HERE = path.dirname(fileURLToPath(import.meta.url));
export const REPO_ROOT = path.resolve(HERE, "..");
export const DEFAULT_MANIFEST_PATH = path.join(REPO_ROOT, "src-tauri", "Cargo.toml");
export const DEFAULT_LOCK_PATH = path.join(REPO_ROOT, "src-tauri", "Cargo.lock");

/** The 12 shared DevCouncil crates locked via Cargo git dependencies. */
export const DEVCOUNCIL_CRATES = Object.freeze([
  "dc-evidence",
  "dc-glob",
  "dc-proc",
  "dc-redact",
  "dc-regress",
  "dc-regress-store",
  "dc-store",
  "devmap-analyze",
  "devmap-extract",
  "devmap-query",
  "devmap-resolve",
  "devmap-store",
]);

/** The 4 shared MarkDev crates locked via Cargo git dependencies. */
export const MARKDEV_CRATES = Object.freeze([
  "markdev-highlight",
  "markdev-html",
  "markdev-md",
  "markdev-vault",
]);

/** How long one `git` call may take when discovering sibling checkouts. */
const GIT_TIMEOUT_MS = 30_000;

/** The most `GITPULSE_VENDOR_GIT_TIMEOUT_MS` may ask for: ten minutes. */
const GIT_TIMEOUT_CAP_MS = 600_000;

class GitBoundError extends Error {}

/**
 * The bound for one `git` call: `GITPULSE_VENDOR_GIT_TIMEOUT_MS` when set,
 * which must be a plain decimal integer of 1 to {@link GIT_TIMEOUT_CAP_MS}
 * milliseconds, else {@link GIT_TIMEOUT_MS}.
 *
 * @param {NodeJS.ProcessEnv} [env]
 * @returns {number}
 */
export function gitTimeoutMs(env = process.env) {
  const raw = env.GITPULSE_VENDOR_GIT_TIMEOUT_MS;
  if (raw === undefined) return GIT_TIMEOUT_MS;
  if (!/^[0-9]{1,7}$/.test(raw) || Number(raw) < 1 || Number(raw) > GIT_TIMEOUT_CAP_MS) {
    throw new GitBoundError(
      `GITPULSE_VENDOR_GIT_TIMEOUT_MS=${JSON.stringify(raw)} is not a whole number of milliseconds from 1 to ${GIT_TIMEOUT_CAP_MS}`,
    );
  }
  return Number(raw);
}

/**
 * @param {unknown} error
 * @returns {number}
 */
function refuseGitBound(error) {
  if (!(error instanceof GitBoundError)) throw error;
  console.error(`FAIL: ${error.message}`);
  return 2;
}

/**
 * @param {NodeJS.ProcessEnv} [env]
 * @returns {number | null}
 */
function refuseBadGitBound(env = process.env) {
  try {
    gitTimeoutMs(env);
    return null;
  } catch (error) {
    return refuseGitBound(error);
  }
}

/**
 * Runs a script's work with the `git` bound reported as one `FAIL:` line and
 * exit 2, never a stack trace.
 *
 * @template {number | Promise<number>} T
 * @param {() => T} run
 * @param {NodeJS.ProcessEnv} [env]
 * @returns {T | number}
 */
export function failOnGitBound(run, env = process.env) {
  const refused = refuseBadGitBound(env);
  if (refused !== null) return refused;
  try {
    const out = run();
    return out instanceof Promise ? /** @type {T} */ (out.catch(refuseGitBound)) : out;
  } catch (error) {
    return refuseGitBound(error);
  }
}

/**
 * @param {string[]} args
 * @returns {string}
 */
function runGit(args) {
  const timeout = gitTimeoutMs();
  try {
    return execFileSync("git", args, {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
      timeout,
    });
  } catch (error) {
    if (/** @type {{ code?: string }} */ (error).code === "ETIMEDOUT") {
      throw new GitBoundError(`\`git ${args.join(" ")}\` did not finish within ${timeout} ms`);
    }
    throw error;
  }
}

/**
 * Looks for a sibling checkout by walking up from this repository or its
 * canonical git common dir.
 *
 * @param {string} name
 * @param {string} [from]
 * @returns {string}
 */
export function findSibling(name, from = REPO_ROOT) {
  let dir = from;
  for (let i = 0; i < 8; i++) {
    const candidate = path.join(dir, name);
    if (existsSync(candidate)) return candidate;
    const parent = path.dirname(dir);
    if (parent === dir) break;
    dir = parent;
  }

  try {
    const commonDir = runGit([
      "-C",
      from,
      "rev-parse",
      "--path-format=absolute",
      "--git-common-dir",
    ]).trim();
    const gitDir = path.resolve(from, commonDir);
    const canonical = path.dirname(gitDir);
    const candidate = path.join(path.dirname(canonical), name);
    if (existsSync(candidate)) return candidate;
  } catch (error) {
    if (error instanceof GitBoundError) throw error;
  }
  return path.join(path.dirname(from), name);
}

/**
 * Parse the 40-character git commit SHA locked for `crateName` in Cargo.lock.
 *
 * @param {string} crateName
 * @param {string} [lockPath]
 * @returns {string | null}
 */
export function readLockedCrateRev(crateName, lockPath = DEFAULT_LOCK_PATH) {
  if (!existsSync(lockPath)) return null;
  const text = readFileSync(lockPath, "utf8");
  for (const block of text.split("[[package]]")) {
    const nameMatch = /^name\s*=\s*"([^"]+)"/m.exec(block);
    if (!nameMatch || nameMatch[1] !== crateName) continue;
    const sourceMatch = /^source\s*=\s*"git\+[^"#]+(?:\?[^"#]+)?#([0-9a-f]{40})"/m.exec(block);
    if (sourceMatch) return sourceMatch[1];
  }
  return null;
}

/** @type {Map<string, Map<string, string>>} */
const metadataCache = new Map();

/**
 * Load a map of `crateName -> packageDir` from `cargo metadata --locked`.
 * Tries `--offline` first so cached checkouts resolve instantaneously without
 * touching the network; falls back to online `--locked` fetch when Cargo's git
 * checkout cache is cold (e.g., a fresh CI runner).
 *
 * @param {string} [manifestPath]
 * @returns {Map<string, string>}
 */
export function loadLockedCrateDirs(manifestPath = DEFAULT_MANIFEST_PATH) {
  const key = path.resolve(manifestPath);
  const cached = metadataCache.get(key);
  if (cached) return cached;

  const baseArgs = ["metadata", "--manifest-path", key, "--format-version", "1", "--locked"];
  let stdout = "";
  try {
    stdout = execFileSync("cargo", [...baseArgs, "--offline"], {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
      maxBuffer: 64 * 1024 * 1024,
      timeout: 60_000,
    });
  } catch {
    stdout = execFileSync("cargo", baseArgs, {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
      maxBuffer: 64 * 1024 * 1024,
      timeout: 180_000,
    });
  }

  const parsed = JSON.parse(stdout);
  /** @type {Map<string, string>} */
  const dirs = new Map();
  for (const pkg of parsed.packages ?? []) {
    if (typeof pkg?.name === "string" && typeof pkg?.manifest_path === "string") {
      dirs.set(pkg.name, path.dirname(pkg.manifest_path));
    }
  }
  metadataCache.set(key, dirs);
  return dirs;
}

/**
 * Try locating a locked DevCouncil or MarkDev crate directly inside Cargo's
 * `git/checkouts` cache using the exact 40-char commit SHA from `Cargo.lock`.
 * Works without spawning `cargo` (including when `PATH` is empty).
 *
 * @param {string} crateName
 * @param {string} relativePath
 * @param {string} manifestPath
 * @returns {string | null}
 */
function findInCargoGitCheckouts(crateName, relativePath, manifestPath) {
  const lockPath = path.join(path.dirname(manifestPath), "Cargo.lock");
  const rev = readLockedCrateRev(crateName, lockPath);
  if (!rev) return null;
  const shortRev = rev.slice(0, 7);

  const isDevCouncil = DEVCOUNCIL_CRATES.includes(crateName);
  const isMarkDev = MARKDEV_CRATES.includes(crateName);
  if (!isDevCouncil && !isMarkDev) return null;

  const repoPrefix = isDevCouncil ? "devcouncil-" : "markdev-";
  const subdir = isDevCouncil ? path.join("rust", crateName) : path.join("core", "crates", crateName);

  const cargoHomes = [
    process.env.CARGO_HOME,
    path.join(os.homedir(), ".cargo"),
    "/opt/cargo",
  ].filter(Boolean);

  for (const home of new Set(cargoHomes)) {
    const checkouts = path.join(/** @type {string} */ (home), "git", "checkouts");
    if (!existsSync(checkouts)) continue;
    let entries;
    try {
      entries = readdirSync(checkouts);
    } catch {
      continue;
    }
    for (const entry of entries) {
      if (!entry.toLowerCase().startsWith(repoPrefix)) continue;
      for (const revDir of [shortRev, rev]) {
        const candidate = path.join(checkouts, entry, revDir, subdir, relativePath);
        if (existsSync(candidate)) return candidate;
      }
    }
  }
  return null;
}

/**
 * Resolve a file inside a locked Cargo dependency crate (e.g.
 * `resolveLockedCrateFile("devmap-store", "src/schema.rs")`).
 *
 * @param {string} crateName
 * @param {string} relativePath
 * @param {string} [manifestPath]
 * @returns {string}
 */
export function resolveLockedCrateFile(crateName, relativePath, manifestPath = DEFAULT_MANIFEST_PATH) {
  const fromCache = findInCargoGitCheckouts(crateName, relativePath, manifestPath);
  if (fromCache) return fromCache;

  const dirs = loadLockedCrateDirs(manifestPath);
  const dir = dirs.get(crateName);
  if (!dir) {
    throw new Error(`locked crate ${JSON.stringify(crateName)} not found in cargo metadata for ${manifestPath}`);
  }
  const full = path.join(dir, relativePath);
  if (!existsSync(full)) {
    throw new Error(`file ${relativePath} not found in locked crate ${crateName} at ${dir}`);
  }
  return full;
}
