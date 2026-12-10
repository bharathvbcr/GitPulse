#!/usr/bin/env node
/**
 * Run format, clippy, or test checks across every standalone Rust crate that
 * is eligible on the current host OS, without letting one crate's failure hide
 * the rest.
 *
 * Standalone crates under `crates/` and `src-tauri/crates/` carry their own
 * `Cargo.lock` and target directories (not members of `src-tauri/Cargo.toml`).
 * Centralizing them here ensures `ci.yml`, `release.yml`, and `ci:local` run
 * the exact same checks, while `scripts/check-rust-crates.test.ts` fails if a
 * new standalone `Cargo.toml` is added without registering it here.
 *
 * Exit codes: 0 every eligible crate passed · 1 at least one crate failed ·
 * 2 unknown option or missing/invalid `--mode`.
 */

import { spawnSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { formatUsage, wantsHelp } from "./usage.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/**
 * @typedef {"fmt" | "clippy" | "test"} CheckMode
 * @typedef {{
 *   readonly name: string,
 *   readonly dir: string,
 *   readonly manifest: string,
 *   readonly unixOnly: boolean,
 * }} StandaloneCrate
 * @typedef {{ ok: boolean, detail: string, ms: number }} CrateRunResult
 * @typedef {(program: string, args: string[], cwd: string) => CrateRunResult} CommandRunner
 */

/** @type {readonly CheckMode[]} */
export const VALID_MODES = Object.freeze(["fmt", "clippy", "test"]);

/**
 * Single source of truth for standalone Rust crates outside `src-tauri`'s own
 * Cargo manifest. `scripts/check-rust-crates.test.ts` enforces that every
 * non-fuzz `Cargo.toml` under `crates/<name>/` and `src-tauri/crates/<name>/`
 * appears here and in the workflow `Swatinem/rust-cache` workspace lists.
 *
 * @type {readonly StandaloneCrate[]}
 */
export const STANDALONE_CRATES = Object.freeze([
  Object.freeze({
    name: "waylode-worktree",
    dir: "crates/waylode-worktree",
    manifest: "crates/waylode-worktree/Cargo.toml",
    unixOnly: true,
  }),
  Object.freeze({
    name: "waylode-gate-proxy",
    dir: "crates/waylode-gate-proxy",
    manifest: "crates/waylode-gate-proxy/Cargo.toml",
    unixOnly: false,
  }),
  Object.freeze({
    name: "waylode-vt",
    dir: "src-tauri/crates/waylode-vt",
    manifest: "src-tauri/crates/waylode-vt/Cargo.toml",
    unixOnly: false,
  }),
  Object.freeze({
    name: "waylode-protocol",
    dir: "src-tauri/crates/waylode-protocol",
    manifest: "src-tauri/crates/waylode-protocol/Cargo.toml",
    unixOnly: false,
  }),
]);

/**
 * Crate directories under `crates/` that carry a `Cargo.toml` but are not run
 * by this script. `crates/waylode-headless-tests` is the GTK-free harness for
 * the headless binaries' integration tests: its tests need the binaries built
 * first and their paths passed in, so `scripts/check-headless-tests.mjs` runs
 * it, and ci.yml's `rust-headless` job and ci:local's `headless-tests-*` gates
 * lint it. The discovery contracts skip these directories.
 *
 * @type {readonly string[]}
 */
export const HARNESS_CRATE_DIRS = Object.freeze(["crates/waylode-headless-tests"]);

/**
 * Crates eligible to run on `platform`. Unix-only crates are skipped on
 * Windows; cross-platform crates (such as `waylode-protocol`) run everywhere.
 *
 * @param {NodeJS.Platform} [platform]
 * @param {readonly StandaloneCrate[]} [crates]
 * @returns {StandaloneCrate[]}
 */
export function eligibleCrates(platform = process.platform, crates = STANDALONE_CRATES) {
  return crates.filter((crate) => !crate.unixOnly || platform !== "win32");
}

/**
 * Build the `cargo` argument vector for one crate and check mode.
 *
 * @param {string} manifest
 * @param {CheckMode} mode
 * @returns {string[]}
 */
export function cargoArgsForMode(manifest, mode) {
  switch (mode) {
    case "fmt":
      return ["fmt", "--manifest-path", manifest, "--", "--check"];
    case "clippy":
      return ["clippy", "--manifest-path", manifest, "--locked", "--all-targets", "--", "-D", "warnings"];
    case "test":
      return ["test", "--manifest-path", manifest, "--locked", "--no-fail-fast", "--", "--test-threads=1"];
  }
}

/**
 * Parse CLI arguments.
 *
 * @param {string[]} argv
 * @returns {{ ok: true, help: true } | { ok: true, help: false, mode: CheckMode } | { ok: false, error: string }}
 */
export function parseArgs(argv) {
  if (wantsHelp(argv)) return { ok: true, help: true };
  /** @type {string | undefined} */
  let rawMode;
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--mode") {
      if (i + 1 >= argv.length) return { ok: false, error: "missing value for --mode" };
      rawMode = argv[i + 1];
      i += 1;
    } else if (arg.startsWith("--mode=")) {
      rawMode = arg.slice("--mode=".length);
    } else {
      return { ok: false, error: `unknown argument: ${arg}` };
    }
  }
  if (rawMode === undefined) {
    return { ok: false, error: `missing required --mode (${VALID_MODES.join(" | ")})` };
  }
  if (!isCheckMode(rawMode)) {
    return { ok: false, error: `invalid --mode ${JSON.stringify(rawMode)} (expected ${VALID_MODES.join(" | ")})` };
  }
  return { ok: true, help: false, mode: rawMode };
}

/**
 * @param {string} value
 * @returns {value is CheckMode}
 */
function isCheckMode(value) {
  return value === "fmt" || value === "clippy" || value === "test";
}

/** @type {CommandRunner} */
function defaultRunCommand(program, args, cwd) {
  const started = Date.now();
  const result = spawnSync(program, args, {
    cwd,
    stdio: "inherit",
    encoding: "utf8",
    shell: process.platform === "win32",
  });
  return {
    ok: !result.error && result.status === 0,
    detail: result.error ? result.error.message : `exit ${result.status ?? "signal"}`,
    ms: Date.now() - started,
  };
}

/**
 * Run `mode` across every crate in `crates` eligible on `platform`, without
 * short-circuiting on the first failure. Emits GitHub Actions `::group::`
 * markers per crate so CI logs remain easy to read.
 *
 * @typedef {{ crate: StandaloneCrate, status: "passed" | "failed" | "skipped", detail: string, ms: number }} CrateOutcome
 * @param {{
 *   mode: CheckMode,
 *   platform?: NodeJS.Platform,
 *   crates?: readonly StandaloneCrate[],
 *   run?: CommandRunner,
 *   log?: (line: string) => void,
 *   cwd?: string,
 * }} options
 * @returns {CrateOutcome[]}
 */
export function runChecks(options) {
  const {
    mode,
    platform = process.platform,
    crates = STANDALONE_CRATES,
    run = defaultRunCommand,
    log = console.log,
    cwd = REPO_ROOT,
  } = options;

  /** @type {CrateOutcome[]} */
  const outcomes = [];

  for (const crate of crates) {
    if (crate.unixOnly && platform === "win32") {
      const detail = `unix-only crate skipped on ${platform}`;
      log(`SKIP ${crate.name} (${mode}): ${detail}`);
      outcomes.push({ crate, status: "skipped", detail, ms: 0 });
      continue;
    }

    const args = cargoArgsForMode(crate.manifest, mode);
    log(`::group::${crate.name} (${mode}) — cargo ${args.join(" ")}`);
    /** @type {CrateRunResult} */
    let result;
    try {
      result = run("cargo", args, cwd);
    } finally {
      log("::endgroup::");
    }

    const status = result.ok ? "passed" : "failed";
    log(`${result.ok ? "PASS" : "FAIL"} ${crate.name} (${mode}): ${result.detail}`);
    outcomes.push({ crate, status, detail: result.detail, ms: result.ms });
  }

  return outcomes;
}

const USAGE = formatUsage({
  name: "check-rust-crates",
  summary: "Run cargo fmt, clippy, or test across all standalone Rust crates eligible for this host OS.",
  usage: "node scripts/check-rust-crates.mjs --mode <fmt|clippy|test>",
  flags: [
    { flag: "--mode <mode>", description: "Check mode to run: fmt, clippy, or test" },
    { flag: "-h, --help", description: "Print this usage message and exit 0" },
  ],
  exits: "0 all eligible crates passed · 1 one or more crates failed · 2 invalid arguments",
});

/**
 * CLI entry point.
 *
 * @param {string[]} [argv]
 * @param {{
 *   platform?: NodeJS.Platform,
 *   crates?: readonly StandaloneCrate[],
 *   run?: CommandRunner,
 *   log?: (line: string) => void,
 *   error?: (line: string) => void,
 *   cwd?: string,
 * }} [options]
 * @returns {number}
 */
export function main(argv = process.argv.slice(2), options = {}) {
  const log = options.log ?? console.log;
  const error = options.error ?? console.error;
  const parsed = parseArgs(argv);
  if (!parsed.ok) {
    error(`ERROR: ${parsed.error}\n\n${USAGE}`);
    return 2;
  }
  if (parsed.help) {
    log(USAGE);
    return 0;
  }

  const outcomes = runChecks({
    mode: parsed.mode,
    platform: options.platform,
    crates: options.crates,
    run: options.run,
    log,
    cwd: options.cwd,
  });

  const passed = outcomes.filter((o) => o.status === "passed");
  const failed = outcomes.filter((o) => o.status === "failed");
  const skipped = outcomes.filter((o) => o.status === "skipped");

  log(
    `Summary (${parsed.mode}): ${passed.length} passed, ${failed.length} failed, ${skipped.length} skipped`,
  );
  if (failed.length > 0) {
    error(
      `Failed standalone crates (${parsed.mode}): ${failed.map((o) => `${o.crate.name} (${o.detail})`).join(", ")}`,
    );
    return 1;
  }
  return 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main(process.argv.slice(2)));
}
