#!/usr/bin/env node
/**
 * Discover every tracked `bun.lock` and `Cargo.lock` file in the repository and
 * audit each one with `bun audit` (using scoped ignores from
 * `scripts/bun-audit-ignores.json`) or `cargo deny` (using `src-tauri/deny.toml`).
 *
 * All lockfiles are audited in every run and all failures are collected before
 * exiting non-zero, so a failure in the first lockfile never hides problems in
 * companion packages or crates.
 *
 * Exit codes: 0 all lockfiles passed · 1 one or more lockfile audits failed ·
 * 2 a required tool (`git`, `bun`, `cargo-deny`) or config could not run
 */

import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const DEFAULT_IGNORES_PATH = path.join(REPO_ROOT, "scripts", "bun-audit-ignores.json");
const DEFAULT_DENY_CONFIG = "src-tauri/deny.toml";

export const CARGO_DENY_INSTALL_HINT =
  "cargo-deny is not installed. Install it with `cargo install --locked cargo-deny`, " +
  "or see https://embarkstudios.github.io/cargo-deny/cli/index.html";

export const BUN_INSTALL_HINT =
  "bun is not installed. Install it from https://bun.sh/docs/installation";

/**
 * @typedef {{ lockfile: string, id: string, rationale: string, revisitBy: string }} BunAuditIgnore
 * @typedef {{ stdout: string, stderr: string }} ExecResult
 * @typedef {(file: string, args: string[], options: import("node:child_process").ExecFileSyncOptionsWithStringEncoding) => string} ExecFileFn
 */

/**
 * Discover all tracked `*bun.lock` and `*Cargo.lock` files via `git ls-files`,
 * excluding any path inside `node_modules/`.
 *
 * @param {string} [repoRoot]
 * @param {ExecFileFn} [execFile]
 * @returns {{ bunLockfiles: string[], cargoLockfiles: string[] }}
 */
export function discoverLockfiles(repoRoot = REPO_ROOT, execFile = execFileSync) {
  const output = execFile("git", ["ls-files", "-z", "--", "*bun.lock", "*Cargo.lock"], {
    cwd: repoRoot,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "pipe"],
  });
  const tracked = output
    .split("\0")
    .filter((entry) => entry.length > 0 && !/(?:^|\/)node_modules\//.test(entry))
    .sort();
  return {
    bunLockfiles: tracked.filter((entry) => entry.endsWith("bun.lock")),
    cargoLockfiles: tracked.filter((entry) => entry.endsWith("Cargo.lock")),
  };
}

/**
 * Read the structured `bun audit` ignore policy JSON.
 *
 * @param {string} [policyPath]
 * @returns {BunAuditIgnore[]}
 */
export function loadBunAuditIgnores(policyPath = DEFAULT_IGNORES_PATH) {
  const raw = readFileSync(policyPath, "utf8");
  const parsed = JSON.parse(raw);
  if (!parsed || !Array.isArray(parsed.ignores)) {
    throw new Error(`${policyPath}: expected a JSON object with an "ignores" array`);
  }
  return parsed.ignores;
}

/**
 * Build the argument vector for `bun audit` for one lockfile.
 * Scopes ignores strictly to entries targeting `lockfile`.
 *
 * @param {string} lockfile  repo-relative POSIX path (e.g. `bun.lock` or `apps/mobile/bun.lock`)
 * @param {BunAuditIgnore[]} ignores
 * @returns {string[]}
 */
export function buildBunAuditArgs(lockfile, ignores) {
  const scoped = ignores.filter((entry) => entry.lockfile === lockfile);
  return ["audit", ...scoped.map((entry) => `--ignore=${entry.id}`)];
}

/**
 * Build the argument vector for `cargo deny` for one `Cargo.lock` file.
 *
 * @param {string} lockfile  repo-relative POSIX path (e.g. `src-tauri/Cargo.lock`)
 * @param {string} [denyConfig]
 * @returns {string[]}
 */
export function buildCargoDenyArgs(lockfile, denyConfig = DEFAULT_DENY_CONFIG) {
  const dir = path.posix.dirname(lockfile);
  const manifest = dir === "." ? "Cargo.toml" : path.posix.join(dir, "Cargo.toml");
  return ["deny", "--manifest-path", manifest, "--config", denyConfig, "check", "--all-features"];
}

/**
 * Extract stdout/stderr text from a thrown `execFileSync` error.
 *
 * @param {unknown} error
 * @returns {{ code: string | undefined, status: number | null | undefined, output: string }}
 */
function errorDetails(error) {
  const err = /** @type {{ code?: string, status?: number | null, stdout?: string | Buffer, stderr?: string | Buffer, message?: string }} */ (error);
  const stdout = typeof err?.stdout === "string" ? err.stdout : err?.stdout?.toString("utf8") ?? "";
  const stderr = typeof err?.stderr === "string" ? err.stderr : err?.stderr?.toString("utf8") ?? "";
  const combined = [stdout.trim(), stderr.trim()].filter(Boolean).join("\n");
  return {
    code: err?.code,
    status: err?.status,
    output: combined || err?.message || String(error),
  };
}

/**
 * True when an error from invoking `cargo deny` means `cargo` or the
 * `cargo-deny` subcommand is not installed on this host.
 *
 * @param {unknown} error
 * @returns {boolean}
 */
export function isCargoDenyMissing(error) {
  const { code, output } = errorDetails(error);
  if (code === "ENOENT") return true;
  return /no such command:\s*`?deny`?/i.test(output) || /cargo-deny.*not found/i.test(output);
}

/**
 * True when an error from invoking `bun` means `bun` is not installed.
 *
 * @param {unknown} error
 * @returns {boolean}
 */
export function isBunMissing(error) {
  return errorDetails(error).code === "ENOENT";
}

/**
 * Execute all discovered lockfile audits, collecting every failure before
 * returning an exit code.
 *
 * @param {{
 *   repoRoot?: string,
 *   ignoresPath?: string,
 *   denyConfig?: string,
 *   execFile?: ExecFileFn,
 *   log?: (line: string) => void,
 *   logError?: (line: string) => void,
 * }} [options]
 * @returns {{
 *   exitCode: number,
 *   bunLockfiles: string[],
 *   cargoLockfiles: string[],
 *   failures: Array<{ lockfile: string, tool: "bun" | "cargo-deny", output: string }>,
 *   missingTools: string[],
 * }}
 */
export function runDependencyAudits(options = {}) {
  const repoRoot = options.repoRoot ?? REPO_ROOT;
  const ignoresPath = options.ignoresPath ?? DEFAULT_IGNORES_PATH;
  const denyConfig = options.denyConfig ?? DEFAULT_DENY_CONFIG;
  const execFile = options.execFile ?? execFileSync;
  const log = options.log ?? ((line) => console.log(line));
  const logError = options.logError ?? ((line) => console.error(line));

  /** @type {Array<{ lockfile: string, tool: "bun" | "cargo-deny", output: string }>} */
  const failures = [];
  /** @type {string[]} */
  const missingTools = [];

  let bunLockfiles;
  let cargoLockfiles;
  try {
    ({ bunLockfiles, cargoLockfiles } = discoverLockfiles(repoRoot, execFile));
  } catch (error) {
    const { output } = errorDetails(error);
    logError(`FAIL: could not discover lockfiles via git ls-files: ${output}`);
    return { exitCode: 2, bunLockfiles: [], cargoLockfiles: [], failures, missingTools: ["git"] };
  }

  if (bunLockfiles.length === 0 && cargoLockfiles.length === 0) {
    logError("FAIL: no tracked bun.lock or Cargo.lock files found — nothing was audited");
    return { exitCode: 2, bunLockfiles, cargoLockfiles, failures, missingTools };
  }

  let ignores;
  try {
    ignores = loadBunAuditIgnores(ignoresPath);
  } catch (error) {
    const { output } = errorDetails(error);
    logError(`FAIL: could not load bun audit ignores from ${ignoresPath}: ${output}`);
    return { exitCode: 2, bunLockfiles, cargoLockfiles, failures, missingTools };
  }

  if (bunLockfiles.length > 0) {
    let bunAvailable = true;
    try {
      execFile("bun", ["--version"], {
        cwd: repoRoot,
        encoding: "utf8",
        stdio: ["ignore", "pipe", "pipe"],
      });
    } catch (error) {
      if (isBunMissing(error)) {
        bunAvailable = false;
        missingTools.push("bun");
        logError(`FAIL: ${BUN_INSTALL_HINT} (skipped ${bunLockfiles.length} bun.lock file(s))`);
      }
    }

    if (bunAvailable) {
      for (const lockfile of bunLockfiles) {
        const dir = path.posix.dirname(lockfile);
        const cwd = dir === "." ? repoRoot : path.resolve(repoRoot, ...dir.split("/"));
        const args = buildBunAuditArgs(lockfile, ignores);
        try {
          execFile("bun", args, {
            cwd,
            encoding: "utf8",
            stdio: ["ignore", "pipe", "pipe"],
          });
          log(`PASS [bun audit]: ${lockfile}`);
        } catch (error) {
          if (isBunMissing(error)) {
            missingTools.push("bun");
            logError(`FAIL: ${BUN_INSTALL_HINT}`);
            break;
          }
          const { output } = errorDetails(error);
          failures.push({ lockfile, tool: "bun", output });
          logError(`FAIL [bun audit]: ${lockfile}\n${output}`);
        }
      }
    }
  }

  if (cargoLockfiles.length > 0) {
    let cargoDenyAvailable = true;
    try {
      execFile("cargo", ["deny", "--version"], {
        cwd: repoRoot,
        encoding: "utf8",
        stdio: ["ignore", "pipe", "pipe"],
      });
    } catch (error) {
      if (isCargoDenyMissing(error)) {
        cargoDenyAvailable = false;
        missingTools.push("cargo-deny");
        logError(`FAIL: ${CARGO_DENY_INSTALL_HINT} (skipped ${cargoLockfiles.length} Cargo.lock file(s))`);
      }
    }

    if (cargoDenyAvailable) {
      for (const lockfile of cargoLockfiles) {
        const args = buildCargoDenyArgs(lockfile, denyConfig);
        try {
          execFile("cargo", args, {
            cwd: repoRoot,
            encoding: "utf8",
            stdio: ["ignore", "pipe", "pipe"],
          });
          log(`PASS [cargo-deny]: ${lockfile}`);
        } catch (error) {
          if (isCargoDenyMissing(error)) {
            missingTools.push("cargo-deny");
            logError(`FAIL: ${CARGO_DENY_INSTALL_HINT}`);
            break;
          }
          const { output } = errorDetails(error);
          failures.push({ lockfile, tool: "cargo-deny", output });
          logError(`FAIL [cargo-deny]: ${lockfile}\n${output}`);
        }
      }
    }
  }

  const total = bunLockfiles.length + cargoLockfiles.length;
  if (failures.length > 0) {
    logError(
      `Summary: ${failures.length} of ${total} lockfile audit(s) failed (${failures.map((f) => f.lockfile).join(", ")})` +
        (missingTools.length > 0 ? `; missing tool(s): ${missingTools.join(", ")}` : ""),
    );
    return { exitCode: 1, bunLockfiles, cargoLockfiles, failures, missingTools };
  }
  if (missingTools.length > 0) {
    logError(`Summary: could not complete all ${total} lockfile audits; missing tool(s): ${missingTools.join(", ")}`);
    return { exitCode: 2, bunLockfiles, cargoLockfiles, failures, missingTools };
  }

  log(`OK: audited ${bunLockfiles.length} bun.lock and ${cargoLockfiles.length} Cargo.lock file(s) with zero failures`);
  return { exitCode: 0, bunLockfiles, cargoLockfiles, failures, missingTools };
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) {
  process.exitCode = runDependencyAudits().exitCode;
}
