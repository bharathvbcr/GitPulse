#!/usr/bin/env node
/**
 * Shared runner for standalone Rust crates outside the `src-tauri` Cargo workspace.
 *
 * Reads `scripts/standalone-crates.json` so `.github/workflows/ci.yml`,
 * `.github/workflows/release.yml`, and `scripts/ci-local.mjs` all enforce the
 * exact same crate list and commands (`cargo fmt`, `cargo clippy`, `cargo test`)
 * without drifting.
 *
 * Every selected check runs even after an earlier check fails so one failure
 * never hides the rest.
 *
 * Exit codes: 0 every check passed · 1 at least one check failed · 2 invalid
 * arguments or empty crate selection.
 */

import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { formatUsage, wantsHelp } from "./usage.mjs";

const SCRIPT_DIR = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(SCRIPT_DIR, "..");
export const STANDALONE_CRATES_PATH = path.join(SCRIPT_DIR, "standalone-crates.json");

/**
 * @typedef {"linux" | "macos" | "windows"} StandaloneOs
 * @typedef {"fmt" | "clippy" | "test"} CheckKind
 * @typedef {"all" | "lightweight" | "tauri"} CrateGroup
 * @typedef {{
 *   name: string,
 *   gatePrefix: string,
 *   displayName: string,
 *   dir: string,
 *   manifest: string,
 *   os: StandaloneOs[],
 *   needsDevmap: boolean,
 *   needsTauriDeps: boolean,
 *   why?: string,
 * }} StandaloneCrate
 * @typedef {{
 *   kind: CheckKind,
 *   crate: StandaloneCrate,
 *   id: string,
 *   name: string,
 *   program: "cargo",
 *   args: string[],
 *   covers: string[],
 *   why?: string,
 * }} StandaloneCrateGate
 * @typedef {{
 *   ok: boolean,
 *   detail: string,
 *   ms: number,
 * }} CommandOutcome
 */

const VALID_OS = new Set(["linux", "macos", "windows"]);
const VALID_CHECKS = /** @type {const} */ (["fmt", "clippy", "test"]);
const VALID_GROUPS = new Set(["all", "lightweight", "tauri"]);

/**
 * Normalize a platform string (Node `process.platform`, GitHub Actions
 * `runner.os`, or registry label) into `"linux" | "macos" | "windows"`.
 *
 * @param {string} raw
 * @returns {StandaloneOs}
 */
export function normalizeOs(raw) {
  const lower = raw.trim().toLowerCase();
  if (lower === "linux" || lower.startsWith("ubuntu")) return "linux";
  if (lower === "macos" || lower === "darwin") return "macos";
  if (lower === "windows" || lower === "win32") return "windows";
  throw new Error(`Unsupported OS "${raw}" (expected linux, macos, or windows)`);
}

/**
 * Load and validate the shared standalone crate registry.
 *
 * @param {string} [registryPath]
 * @returns {StandaloneCrate[]}
 */
export function loadStandaloneCrates(registryPath = STANDALONE_CRATES_PATH) {
  /** @type {unknown} */
  const parsed = JSON.parse(readFileSync(registryPath, "utf8"));
  if (!parsed || typeof parsed !== "object" || !Array.isArray(Reflect.get(parsed, "crates"))) {
    throw new Error(`${registryPath}: expected top-level { "crates": [...] }`);
  }
  /** @type {unknown[]} */
  const rawCrates = Reflect.get(parsed, "crates");
  /** @type {Set<string>} */
  const seenNames = new Set();
  /** @type {Set<string>} */
  const seenManifests = new Set();
  /** @type {StandaloneCrate[]} */
  const crates = [];
  for (const entry of rawCrates) {
    if (!entry || typeof entry !== "object") {
      throw new Error(`${registryPath}: each crate entry must be an object`);
    }
    const name = Reflect.get(entry, "name");
    const gatePrefix = Reflect.get(entry, "gatePrefix");
    const displayName = Reflect.get(entry, "displayName");
    const dir = Reflect.get(entry, "dir");
    const manifest = Reflect.get(entry, "manifest");
    const osList = Reflect.get(entry, "os");
    const needsDevmap = Reflect.get(entry, "needsDevmap");
    const needsTauriDeps = Reflect.get(entry, "needsTauriDeps");
    const why = Reflect.get(entry, "why");

    if (typeof name !== "string" || name === "") throw new Error(`${registryPath}: crate missing non-empty name`);
    if (typeof gatePrefix !== "string" || gatePrefix === "") throw new Error(`${registryPath}: ${name} missing non-empty gatePrefix`);
    if (typeof displayName !== "string" || displayName === "") throw new Error(`${registryPath}: ${name} missing non-empty displayName`);
    if (typeof dir !== "string" || dir === "") throw new Error(`${registryPath}: ${name} missing non-empty dir`);
    if (typeof manifest !== "string" || manifest !== `${dir}/Cargo.toml`) {
      throw new Error(`${registryPath}: ${name} manifest must be "${dir}/Cargo.toml", got ${JSON.stringify(manifest)}`);
    }
    if (!Array.isArray(osList) || osList.length === 0 || osList.some((o) => typeof o !== "string" || !VALID_OS.has(o))) {
      throw new Error(`${registryPath}: ${name} must declare a non-empty os array of linux/macos/windows`);
    }
    if (typeof needsDevmap !== "boolean") throw new Error(`${registryPath}: ${name} needsDevmap must be a boolean`);
    if (typeof needsTauriDeps !== "boolean") throw new Error(`${registryPath}: ${name} needsTauriDeps must be a boolean`);
    if (why !== undefined && typeof why !== "string") throw new Error(`${registryPath}: ${name} why must be a string when present`);
    if (seenNames.has(name)) throw new Error(`${registryPath}: duplicate crate name "${name}"`);
    if (seenManifests.has(manifest)) throw new Error(`${registryPath}: duplicate crate manifest "${manifest}"`);
    seenNames.add(name);
    seenManifests.add(manifest);

    crates.push({
      name,
      gatePrefix,
      displayName,
      dir,
      manifest,
      os: /** @type {StandaloneOs[]} */ ([...osList]),
      needsDevmap,
      needsTauriDeps,
      ...(why !== undefined ? { why } : {}),
    });
  }
  if (crates.length === 0) throw new Error(`${registryPath}: crates list must not be empty`);
  return crates;
}

/**
 * Filter standalone crates by OS, group (`lightweight` / `tauri` / `all`), and
 * optional explicit crate names.
 *
 * @param {StandaloneCrate[]} crates
 * @param {{ os?: StandaloneOs, group?: CrateGroup, crateNames?: string[] }} [options]
 * @returns {StandaloneCrate[]}
 */
export function selectStandaloneCrates(crates, options = {}) {
  const { os, group = "all", crateNames = [] } = options;
  if (!VALID_GROUPS.has(group)) {
    throw new Error(`Unknown group "${group}" (expected all, lightweight, or tauri)`);
  }
  const known = new Set(crates.map((c) => c.name));
  for (const name of crateNames) {
    if (!known.has(name)) {
      throw new Error(`Unknown standalone crate "${name}" (registered: ${crates.map((c) => c.name).join(", ")})`);
    }
  }
  return crates.filter((crate) => {
    if (os && !crate.os.includes(os)) return false;
    if (group === "lightweight" && crate.needsTauriDeps) return false;
    if (group === "tauri" && !crate.needsTauriDeps) return false;
    if (crateNames.length > 0 && !crateNames.includes(crate.name)) return false;
    return true;
  });
}

/**
 * The three canonical cargo commands for one standalone crate.
 *
 * @param {StandaloneCrate} crate
 * @returns {StandaloneCrateGate[]}
 */
export function standaloneCrateCommands(crate) {
  const ciCommand = crate.needsTauriDeps
    ? "node scripts/check-standalone-crates.mjs --group tauri"
    : "node scripts/check-standalone-crates.mjs --group lightweight";
  const covers = [ciCommand, "node scripts/check-standalone-crates.mjs"];
  return [
    {
      kind: "fmt",
      crate,
      id: `${crate.gatePrefix}-fmt`,
      name: `${crate.displayName} format check`,
      program: "cargo",
      args: ["fmt", "--manifest-path", crate.manifest, "--", "--check"],
      covers,
    },
    {
      kind: "clippy",
      crate,
      id: `${crate.gatePrefix}-clippy`,
      name: `${crate.displayName} lint (clippy)`,
      program: "cargo",
      args: ["clippy", "--manifest-path", crate.manifest, "--locked", "--all-targets", "--", "-D", "warnings"],
      covers,
    },
    {
      kind: "test",
      crate,
      id: `${crate.gatePrefix}-tests`,
      name: `${crate.displayName} tests`,
      program: "cargo",
      args: ["test", "--manifest-path", crate.manifest, "--locked", "--no-fail-fast", "--", "--test-threads=1"],
      covers,
      ...(crate.why !== undefined ? { why: crate.why } : {}),
    },
  ];
}

/**
 * Gate entries for `scripts/ci-local.mjs`, derived from `scripts/standalone-crates.json`.
 *
 * @param {StandaloneCrate[]} [crates]
 */
export function standaloneCrateGates(crates = loadStandaloneCrates()) {
  return crates.flatMap((crate) =>
    standaloneCrateCommands(crate).map(({ id, name, program, args, covers, why }) => ({
      id,
      name,
      program,
      args,
      covers,
      ...(why !== undefined ? { why } : {}),
    })),
  );
}

/**
 * Parse CLI arguments for `scripts/check-standalone-crates.mjs`.
 *
 * @param {string[]} argv
 * @returns {{
 *   list: boolean,
 *   os: StandaloneOs | undefined,
 *   group: CrateGroup,
 *   crateNames: string[],
 *   checks: CheckKind[],
 * }}
 */
export function parseArgs(argv) {
  let list = false;
  /** @type {StandaloneOs | undefined} */
  let os;
  /** @type {CrateGroup} */
  let group = "all";
  /** @type {string[]} */
  const crateNames = [];
  /** @type {CheckKind[]} */
  const checks = [];

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--list") {
      list = true;
    } else if (arg === "--os") {
      const value = argv[++i];
      if (!value) throw new Error("--os requires a value (linux, macos, or windows)");
      os = normalizeOs(value);
    } else if (arg === "--group") {
      const value = argv[++i];
      if (!value || !VALID_GROUPS.has(value)) {
        throw new Error(`--group requires one of: all, lightweight, tauri (got ${JSON.stringify(value)})`);
      }
      group = /** @type {CrateGroup} */ (value);
    } else if (arg === "--crate") {
      const value = argv[++i];
      if (!value) throw new Error("--crate requires a crate name");
      crateNames.push(value);
    } else if (arg === "--check") {
      const value = argv[++i];
      if (!value || !VALID_CHECKS.includes(/** @type {CheckKind} */ (value))) {
        throw new Error(`--check requires one of: fmt, clippy, test (got ${JSON.stringify(value)})`);
      }
      const kind = /** @type {CheckKind} */ (value);
      if (!checks.includes(kind)) checks.push(kind);
    } else {
      throw new Error(`Unknown option: ${arg}`);
    }
  }
  return {
    list,
    os,
    group,
    crateNames,
    checks: checks.length > 0 ? checks : [...VALID_CHECKS],
  };
}

/**
 * Execute one cargo command in `REPO_ROOT`.
 *
 * @param {StandaloneCrateGate} gate
 * @returns {CommandOutcome}
 */
function runCargoGate(gate) {
  const started = Date.now();
  const result = spawnSync(gate.program, gate.args, {
    cwd: REPO_ROOT,
    stdio: "inherit",
    encoding: "utf8",
    shell: process.platform === "win32",
  });
  return {
    ok: !result.error && result.status === 0,
    detail: result.error ? result.error.message : `exit ${result.status}`,
    ms: Date.now() - started,
  };
}

/**
 * Run all selected standalone crate checks without stopping on the first failure.
 *
 * @param {StandaloneCrate[]} crates
 * @param {{
 *   checks?: CheckKind[],
 *   run?: (gate: StandaloneCrateGate) => CommandOutcome,
 *   log?: (line: string) => void,
 * }} [options]
 * @returns {{ gate: StandaloneCrateGate, outcome: CommandOutcome }[]}
 */
export function runStandaloneCrateChecks(crates, options = {}) {
  const { checks = [...VALID_CHECKS], run = runCargoGate, log = console.log } = options;
  /** @type {{ gate: StandaloneCrateGate, outcome: CommandOutcome }[]} */
  const results = [];
  for (const crate of crates) {
    const gates = standaloneCrateCommands(crate).filter((g) => checks.includes(g.kind));
    for (const gate of gates) {
      log(`\n=== [${crate.name}] ${gate.name}: ${gate.program} ${gate.args.join(" ")} ===`);
      const outcome = run(gate);
      const tag = outcome.ok ? "PASS" : "FAIL";
      log(`${tag} ${gate.id} (${(outcome.ms / 1000).toFixed(1)}s, ${outcome.detail})`);
      results.push({ gate, outcome });
    }
  }
  return results;
}

const USAGE = {
  name: "check-standalone-crates",
  summary: "Run format, strict clippy, and unit tests for registered standalone Rust crates.",
  flags: [
    { flag: "--list", description: "List registered standalone crates, OS targets, and commands without running them." },
    { flag: "--os <os>", description: "Target OS filter: linux, macos, or windows (defaults to current host OS)." },
    { flag: "--group <group>", description: "Crate group: all (default), lightweight (no Tauri/devmap), or tauri." },
    { flag: "--crate <name>", description: "Restrict execution to one or more registered crate names (repeatable)." },
    { flag: "--check <kind>", description: "Restrict checks to fmt, clippy, and/or test (repeatable; defaults to all)." },
    { flag: "-h, --help", description: "Show this help message and exit." },
  ],
  exits: "0 every check passed · 1 at least one check failed · 2 invalid arguments or empty selection",
};

/**
 * CLI entry point.
 *
 * @param {string[]} [argv]
 * @param {{
 *   platform?: string,
 *   crates?: StandaloneCrate[],
 *   run?: (gate: StandaloneCrateGate) => CommandOutcome,
 *   log?: (line: string) => void,
 *   err?: (line: string) => void,
 * }} [deps]
 * @returns {number}
 */
export function main(argv = process.argv.slice(2), deps = {}) {
  const {
    platform = process.platform,
    crates = loadStandaloneCrates(),
    run = runCargoGate,
    log = console.log,
    err = console.error,
  } = deps;
  if (wantsHelp(argv)) {
    log(formatUsage(USAGE));
    return 0;
  }
  let parsed;
  try {
    parsed = parseArgs(argv);
  } catch (error) {
    err(`ERROR: ${error instanceof Error ? error.message : String(error)}`);
    err("Run with --help for usage.");
    return 2;
  }
  const targetOs = parsed.os ?? (parsed.list ? undefined : normalizeOs(platform));
  let selected;
  try {
    selected = selectStandaloneCrates(crates, {
      os: targetOs,
      group: parsed.group,
      crateNames: parsed.crateNames,
    });
  } catch (error) {
    err(`ERROR: ${error instanceof Error ? error.message : String(error)}`);
    return 2;
  }
  if (selected.length === 0) {
    err(
      `ERROR: no standalone crates matched (os=${targetOs ?? "any"}, group=${parsed.group}, crates=${parsed.crateNames.join(",") || "any"})`,
    );
    return 2;
  }
  if (parsed.list) {
    for (const crate of selected) {
      const groupLabel = crate.needsTauriDeps ? "tauri" : "lightweight";
      const devmapLabel = crate.needsDevmap ? ", needs devmap" : "";
      log(`${crate.name} (${crate.manifest}) [${crate.os.join(", ")}] (${groupLabel}${devmapLabel})`);
      for (const gate of standaloneCrateCommands(crate).filter((g) => parsed.checks.includes(g.kind))) {
        log(`  ${gate.id}: ${gate.program} ${gate.args.join(" ")}`);
      }
    }
    return 0;
  }
  const results = runStandaloneCrateChecks(selected, { checks: parsed.checks, run, log });
  const failed = results.filter((r) => !r.outcome.ok);
  log(`\nStandalone crates summary: ${results.length - failed.length} passed, ${failed.length} failed.`);
  if (failed.length > 0) {
    for (const item of failed) {
      err(`  FAILED ${item.gate.id}: ${item.gate.program} ${item.gate.args.join(" ")} (${item.outcome.detail})`);
    }
    return 1;
  }
  return 0;
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) {
  process.exitCode = main();
}
