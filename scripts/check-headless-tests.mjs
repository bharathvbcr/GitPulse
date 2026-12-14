#!/usr/bin/env node
/**
 * Run the headless build's own tests, and fail if none of them ran.
 *
 * `check:headless` only compiles the headless binaries. The behaviour that
 * exists solely in that build (`waylode-mcp trust`, the refusal that names it,
 * the stand-ins in `*_headless.rs`) is exercised by `mod headless_build` in
 * `src-tauri/tests/trust_cli_process.rs`, which is `#[cfg(not(feature = "gui"))]`
 * and so is compiled by no default-feature test run, and by
 * `tests/headless_wiring_process.rs`, which pins what the real binaries tell a
 * person on a host with no app. `mcp_stdio` rides along because the one-shot
 * CLI is the same binary. The library's own test target does not compile
 * without the `gui` feature, so these integration tests are the headless
 * coverage there is. A cfg flip that left the
 * module empty would still print "test result: ok", so this reads the executed
 * list and requires at least one `headless_build::` test to appear in it.
 *
 * It builds into its own target subdirectory (see `headlessTargetDir`), so it
 * cannot replace the binaries a concurrent default-feature `cargo test` execs.
 *
 * Exit codes: 0 passed · 1 the tests failed, or none of the headless tests ran
 * · 2 the check could not run (cargo missing or the child outlived its timeout)
 */
import { spawn } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { formatUsage, wantsHelp } from "./usage.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/** A cold headless build plus the tests; bounded so a wedged toolchain reads as "could not run". */
export const TIMEOUT_MS = 60 * 60 * 1000;

/**
 * Tests that exist only without the `gui` feature: the `headless_build` module
 * of `trust_cli_process`, and the kickoff in `headless_wiring_process`. Each
 * must appear in the executed list, so neither can vanish into an empty pass.
 */
export const HEADLESS_ONLY = [
  "headless_build::",
  "a_kickoff_on_a_host_with_no_desktop_says_no_desktop_on_host",
  "headless_waylode_cli_runs_subcommands_and_refuses_gui_launches",
];

/** The one command, shared with the contract test that pins it against the workflow. */
export const CARGO_ARGS = [
  "test",
  "--manifest-path",
  "src-tauri/Cargo.toml",
  "--locked",
  "--no-default-features",
  "--test",
  "trust_cli_process",
  "--test",
  "headless_wiring_process",
  "--test",
  "mcp_stdio",
  "--",
  "--test-threads=2",
];

/**
 * Standalone headless worktree crate tests (depends on waylode with
 * default-features = false). Skips the two `cli_e2e` cases that shell out to
 * an external `devmap` binary (covered by the `Worktree Crate Tests` CI job
 * where `devmap` is installed).
 */
export const WORKTREE_CARGO_ARGS = [
  "test",
  "--manifest-path",
  "crates/waylode-worktree/Cargo.toml",
  "--locked",
  "--",
  "--test-threads=1",
  "--skip",
  "cli_end_to_end_zero_copy_sparse_overlay_agent_bus_radar_and_merge",
  "--skip",
  "cli_zero_copy_lane_from_a_donor_indexed_by_a_real_devmap_build",
];

/**
 * The headless build's own cargo target dir: a `headless` subdirectory of the
 * one cargo would otherwise use (an explicit `CARGO_TARGET_DIR`, else
 * `src-tauri/target`).
 *
 * Both builds uplift `target/debug/waylode-mcp` and `waylode-hook`, and the
 * default-feature integration tests (`trust_cli_process`,
 * `headless_wiring_process`) exec those paths. Sharing one dir, a headless
 * build run while another session's `cargo test` is mid-flight replaces the
 * binary that test is about to exec, and it fails against the wrong build.
 * `check:headless` is `cargo check`, which uplifts nothing, so it stays put.
 *
 * @param {NodeJS.ProcessEnv} [env]
 * @returns {string}
 */
export function headlessTargetDir(env = process.env) {
  const explicit = env.CARGO_TARGET_DIR;
  const base = explicit ? path.resolve(REPO_ROOT, explicit) : path.join(REPO_ROOT, "src-tauri", "target");
  return path.join(base, "headless");
}

/**
 * Names of the headless-only tests that executed and passed.
 *
 * @param {string} output libtest output
 * @returns {string[]}
 */
export function executedHeadlessTests(output) {
  const names = [];
  for (const line of output.split(/\r?\n/)) {
    const match = /^test (\S+) \.\.\. ok$/.exec(line.trim());
    if (match && HEADLESS_ONLY.some((marker) => match[1].includes(marker))) names.push(match[1]);
  }
  return names;
}

/**
 * @param {{ status: number | null, output: string }} run
 * @returns {{ code: number, message: string }}
 */
export function judge(run) {
  if (run.status !== 0) {
    return { code: 1, message: `FAIL: the headless tests exited ${run.status ?? "by signal"}` };
  }
  const ran = executedHeadlessTests(run.output);
  const missing = HEADLESS_ONLY.filter((marker) => !ran.some((name) => name.includes(marker)));
  if (missing.length > 0) {
    return {
      code: 1,
      message:
        `FAIL: the run passed but executed no test matching ${missing.join(", ")}, so part of the headless build ` +
        "went unexercised (a cfg flip or a renamed test leaves an empty pass)",
    };
  }
  return { code: 0, message: `OK: ${ran.length} headless test(s) ran: ${ran.join(", ")}` };
}

/**
 * The environment the cargo child runs with: the caller's, with the target dir
 * moved to the headless one. `main` spawns with exactly this.
 * @param {NodeJS.ProcessEnv} [env]
 * @returns {NodeJS.ProcessEnv}
 */
export function cargoEnv(env = process.env) {
  return { ...env, CARGO_TARGET_DIR: headlessTargetDir(env) };
}

/** @param {string[]} [argv] */
export async function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(
      formatUsage({
        name: "check-headless-tests",
        summary: "Run the --no-default-features integration tests and require that the headless-only ones executed.",
        flags: [],
        exits: "0 passed · 1 failed or no headless test ran · 2 could not run",
      }),
    );
    return 0;
  }
  if (argv.length > 0) {
    console.error(`check-headless-tests: unknown argument: ${argv[0]}`);
    return 2;
  }
  const srcTauriCode = await new Promise((resolve) => {
    // Its own process group, so the timeout can reach the test binaries cargo
    // started: a binary left running keeps the stdout pipe open and `close`
    // would never fire.
    const grouped = process.platform !== "win32";
    const child = spawn("cargo", CARGO_ARGS, {
      cwd: REPO_ROOT,
      env: cargoEnv(),
      stdio: ["ignore", "pipe", "inherit"],
      detached: grouped,
    });
    let output = "";
    let timedOut = false;
    const timer = setTimeout(() => {
      timedOut = true;
      try {
        if (grouped && child.pid !== undefined) process.kill(-child.pid, "SIGKILL");
        else child.kill("SIGKILL");
      } catch {
        child.kill("SIGKILL");
      }
    }, TIMEOUT_MS);
    child.stdout.on("data", (chunk) => {
      output += chunk;
      process.stdout.write(chunk);
    });
    child.on("error", (error) => {
      clearTimeout(timer);
      console.error(`check-headless-tests: could not run cargo: ${error.message}`);
      resolve(2);
    });
    child.on("close", (status, signal) => {
      clearTimeout(timer);
      if (timedOut) {
        console.error(`check-headless-tests: could not finish: killed after ${TIMEOUT_MS / 60000} minutes`);
        resolve(2);
        return;
      }
      if (signal) {
        console.error(`check-headless-tests: could not finish: cargo was ended by ${signal}, not by the timeout`);
        resolve(2);
        return;
      }
      const verdict = judge({ status, output });
      (verdict.code === 0 ? console.log : console.error)(verdict.message);
      resolve(verdict.code);
    });
  });
  if (srcTauriCode !== 0) return srcTauriCode;

  return await new Promise((resolve) => {
    const grouped = process.platform !== "win32";
    const child = spawn("cargo", WORKTREE_CARGO_ARGS, {
      cwd: REPO_ROOT,
      env: cargoEnv(),
      stdio: ["ignore", "inherit", "inherit"],
      detached: grouped,
    });
    let timedOut = false;
    const timer = setTimeout(() => {
      timedOut = true;
      try {
        if (grouped && child.pid !== undefined) process.kill(-child.pid, "SIGKILL");
        else child.kill("SIGKILL");
      } catch {
        child.kill("SIGKILL");
      }
    }, TIMEOUT_MS);
    child.on("error", (error) => {
      clearTimeout(timer);
      console.error(`check-headless-tests: could not run worktree cargo tests: ${error.message}`);
      resolve(2);
    });
    child.on("close", (status, signal) => {
      clearTimeout(timer);
      if (timedOut) {
        console.error(`check-headless-tests: worktree tests timed out after ${TIMEOUT_MS / 60000} minutes`);
        resolve(2);
        return;
      }
      if (signal) {
        console.error(`check-headless-tests: worktree tests ended by ${signal}`);
        resolve(2);
        return;
      }
      if (status !== 0) {
        console.error(`FAIL: crates/waylode-worktree headless tests exited ${status}`);
        resolve(1);
        return;
      }
      console.log("OK: crates/waylode-worktree headless tests passed");
      resolve(0);
    });
  });
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = await main();
}
