#!/usr/bin/env node
/**
 * Run fast, path-scoped pre-commit checks against staged files without
 * short-circuiting on the first failure.
 *
 * Invoked by `.githooks/pre-commit` after fixture-identity validation.
 * Heavy suites (`vitest`, `cargo clippy`, `cargo nextest`, browser regressions)
 * stay out of pre-commit and run via `bun run ci:local`.
 */

import { spawnSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { INSTALL_HINT as ACTIONLINT_INSTALL_HINT } from "./check-workflows.mjs";
import { formatUsage, wantsHelp } from "./usage.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

const RUST_CRATE_MANIFESTS = [
  {
    id: "vt-fmt",
    prefix: "src-tauri/crates/waylode-vt/",
    manifest: "src-tauri/crates/waylode-vt/Cargo.toml",
    name: "Rust format check (waylode-vt)",
  },
  {
    id: "cargo-fmt",
    prefix: "src-tauri/",
    manifest: "src-tauri/Cargo.toml",
    name: "Rust format check (src-tauri)",
  },
  {
    id: "worktree-fmt",
    prefix: "crates/waylode-worktree/",
    manifest: "crates/waylode-worktree/Cargo.toml",
    name: "Rust format check (waylode-worktree)",
  },
  {
    id: "gate-proxy-fmt",
    prefix: "crates/waylode-gate-proxy/",
    manifest: "crates/waylode-gate-proxy/Cargo.toml",
    name: "Rust format check (waylode-gate-proxy)",
  },
];

/**
 * @typedef {{
 *   id: string,
 *   name: string,
 *   program: string,
 *   args: string[],
 *   remediation: string,
 * }} PreCommitGate
 * @typedef {{
 *   status: number | null,
 *   stdout?: string,
 *   stderr?: string,
 *   error?: Error,
 * }} CommandResult
 * @typedef {(program: string, args: string[], options: { cwd: string, env: NodeJS.ProcessEnv }) => CommandResult} GateRunner
 * @typedef {(args: string[], options: { cwd: string, env: NodeJS.ProcessEnv }) => { status: number | null, stdout: string, stderr: string, error?: Error }} GitRunner
 */

/** @param {string} filePath */
function normalizePath(filePath) {
  return filePath.replace(/\\/g, "/").replace(/^\.\//, "");
}

/** @param {string} file */
function isRustFormatTrigger(file) {
  return file.endsWith(".rs") || file.endsWith("/rustfmt.toml") || file.endsWith("/.rustfmt.toml");
}

/**
 * Map repository-relative staged file paths to the deduplicated, ordered list
 * of pre-commit gates to execute.
 *
 * @param {string[]} rawFiles
 * @returns {PreCommitGate[]}
 */
export function selectGates(rawFiles) {
  const files = rawFiles.map(normalizePath).filter((file) => file.length > 0);
  if (files.length === 0) return [];

  let needFrontendCheck = false;
  let needDesignGate = false;
  let needWorkflowCheck = false;
  let needIpcAndTypes = false;
  let needReleaseCheck = false;
  /** @type {Set<string>} */
  const rustCrateIds = new Set();

  for (const file of files) {
    if (
      file.startsWith("src/") ||
      /^tsconfig[^/]*\.json$/.test(file) ||
      file === "svelte.config.js" ||
      file === "package.json"
    ) {
      needFrontendCheck = true;
    }

    if (file.startsWith("src/") && (file.endsWith(".svelte") || file.endsWith(".ts") || file.endsWith(".css"))) {
      needDesignGate = true;
    }

    if (isRustFormatTrigger(file)) {
      for (const crate of RUST_CRATE_MANIFESTS) {
        if (file.startsWith(crate.prefix)) {
          rustCrateIds.add(crate.id);
          break;
        }
      }
    }

    if (/^\.github\/workflows\/[^/]+\.ya?ml$/.test(file) || file === "scripts/check-workflows.mjs") {
      needWorkflowCheck = true;
    }

    if (
      file.startsWith("src-tauri/src/") ||
      file.startsWith("src/lib/") ||
      file === "scripts/check-ipc-contract.mjs" ||
      file === "scripts/check-coverage-types.mjs"
    ) {
      needIpcAndTypes = true;
    }

    if (
      file === "package.json" ||
      file === "src-tauri/Cargo.toml" ||
      file === "src-tauri/tauri.conf.json" ||
      /^crates\/[^/]+\/Cargo\.toml$/.test(file) ||
      file.startsWith("plugins/")
    ) {
      needReleaseCheck = true;
    }
  }

  /** @type {PreCommitGate[]} */
  const gates = [];

  if (needFrontendCheck) {
    gates.push({
      id: "frontend-check",
      name: "Frontend Svelte and TypeScript check",
      program: "bun",
      args: ["run", "check"],
      remediation: "bun run check",
    });
  }

  if (needDesignGate) {
    gates.push({
      id: "design-gate",
      name: "Design lint (strict)",
      program: "bun",
      args: ["run", "design:gate"],
      remediation: "bun run design:gate",
    });
  }

  for (const crate of RUST_CRATE_MANIFESTS) {
    if (rustCrateIds.has(crate.id)) {
      gates.push({
        id: crate.id,
        name: crate.name,
        program: "cargo",
        args: ["fmt", "--manifest-path", crate.manifest, "--all", "--", "--check"],
        remediation: `cargo fmt --manifest-path ${crate.manifest} --all`,
      });
    }
  }

  if (needWorkflowCheck) {
    gates.push({
      id: "workflow-lint",
      name: "Workflow lint (actionlint & policy)",
      program: "bun",
      args: ["run", "check:workflows"],
      remediation: "bun run check:workflows",
    });
  }

  if (needIpcAndTypes) {
    gates.push({
      id: "ipc-contract",
      name: "IPC command contract",
      program: "bun",
      args: ["run", "check:ipc"],
      remediation: "bun run check:ipc",
    });
    gates.push({
      id: "coverage-types",
      name: "Coverage type contract",
      program: "bun",
      args: ["run", "check:types"],
      remediation: "bun run check:types",
    });
  }

  if (needReleaseCheck) {
    gates.push({
      id: "release-version",
      name: "Release version manifest check",
      program: "bun",
      args: ["run", "check:release"],
      remediation: "bun run check:release",
    });
  }

  return gates;
}

/** @type {GitRunner} */
function defaultRunGit(args, { cwd, env }) {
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

/** @type {GateRunner} */
function defaultRunGate(program, args, { cwd, env }) {
  const result = spawnSync(program, args, {
    cwd,
    env,
    stdio: "inherit",
    encoding: "utf8",
    shell: process.platform === "win32",
  });
  return {
    status: result.status,
    error: result.error,
  };
}

/**
 * List staged files matching Added, Copied, Modified, or Renamed.
 *
 * @param {{ cwd?: string, env?: NodeJS.ProcessEnv, runGit?: GitRunner }} [options]
 * @returns {{ ok: true, files: string[] } | { ok: false, error: string }}
 */
export function getStagedFiles(options = {}) {
  const { cwd = REPO_ROOT, env = process.env, runGit = defaultRunGit } = options;
  const result = runGit(["-c", "core.quotepath=false", "diff", "--cached", "--name-only", "--diff-filter=ACMR"], {
    cwd,
    env,
  });
  if (result.error) {
    return { ok: false, error: `git diff failed to run: ${result.error.message}` };
  }
  if (result.status !== 0) {
    const detail = result.stderr.trim() || `exit ${result.status}`;
    return { ok: false, error: `git diff --cached failed: ${detail}` };
  }
  const files = result.stdout
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter((line) => line.length > 0);
  return { ok: true, files };
}

/**
 * @typedef {{
 *   gate: PreCommitGate,
 *   ok: boolean,
 *   exitCode: number | null,
 *   detail: string,
 * }} GateOutcome
 * @typedef {{
 *   cwd?: string,
 *   env?: NodeJS.ProcessEnv,
 *   stagedFiles?: string[],
 *   runGit?: GitRunner,
 *   runGate?: GateRunner,
 *   log?: (message: string) => void,
 *   error?: (message: string) => void,
 * }} RunPreCommitOptions
 */

/**
 * Execute all matched pre-commit gates in one pass without short-circuiting.
 *
 * @param {RunPreCommitOptions} [options]
 * @returns {{ code: number, gates: PreCommitGate[], outcomes: GateOutcome[] }}
 */
export function runPreCommitChecks(options = {}) {
  const {
    cwd = REPO_ROOT,
    env = process.env,
    stagedFiles,
    runGit = defaultRunGit,
    runGate = defaultRunGate,
    log = (message) => console.log(message),
    error = (message) => console.error(message),
  } = options;

  /** @type {string[]} */
  let files;
  if (stagedFiles !== undefined) {
    files = stagedFiles;
  } else {
    const staged = getStagedFiles({ cwd, env, runGit });
    if (!staged.ok) {
      error(`pre-commit: ${staged.error}`);
      return { code: 1, gates: [], outcomes: [] };
    }
    files = staged.files;
  }

  const gates = selectGates(files);
  if (gates.length === 0) {
    return { code: 0, gates: [], outcomes: [] };
  }

  /** @type {GateOutcome[]} */
  const outcomes = [];
  for (const gate of gates) {
    log(`pre-commit: running ${gate.name} (${[gate.program, ...gate.args].join(" ")})`);
    const result = runGate(gate.program, gate.args, { cwd, env });
    const ok = !result.error && result.status === 0;
    const exitCode = result.error ? null : result.status;
    const detail = result.error ? result.error.message : `exit ${result.status}`;
    outcomes.push({ gate, ok, exitCode, detail });
  }

  const failed = outcomes.filter((outcome) => !outcome.ok);
  if (failed.length === 0) {
    return { code: 0, gates, outcomes };
  }

  error("");
  error(`pre-commit: ${failed.length} of ${outcomes.length} check(s) failed:`);
  for (const failure of failed) {
    error(`  - ${failure.gate.name} (${failure.detail})`);
    error(`    Fix / re-run: ${failure.gate.remediation}`);
    if (failure.gate.id === "workflow-lint" && failure.exitCode === 2) {
      error(`    Hint: ${ACTIONLINT_INSTALL_HINT}`);
    }
  }
  error("Bypass for a deliberate exception: git commit --no-verify");
  return { code: 1, gates, outcomes };
}

/**
 * @param {string[]} [argv]
 * @returns {number}
 */
export function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(
      formatUsage({
        name: "pre-commit-checks",
        summary: "Run path-scoped pre-commit quality and contract gates against staged files.",
        flags: [{ flag: "-h, --help", description: "Show this help message and exit." }],
        exits: "0 all matched gates passed (or none matched) · 1 gate or git failure · 2 unknown option",
      }),
    );
    return 0;
  }
  if (argv.length > 0) {
    console.error(`pre-commit: unknown argument ${JSON.stringify(argv[0])}`);
    return 2;
  }
  return runPreCommitChecks().code;
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) {
  process.exitCode = main();
}
