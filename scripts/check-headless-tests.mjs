#!/usr/bin/env node
/**
 * Build the headless binaries and run the headless integration tests from the
 * standalone `crates/waylode-headless-tests` package, failing if any
 * headless-only test did not execute.
 *
 * `check:headless` only compiles the headless binaries. The behaviour that
 * exists solely in that build (`waylode-mcp trust`, the refusal that names it,
 * the stand-ins in `*_headless.rs`) is exercised by `mod headless_build` in
 * `src-tauri/tests/trust_cli_process.rs`, which is `#[cfg(not(feature = "gui"))]`
 * and so is compiled by no default-feature test run, and by
 * `tests/headless_wiring_process.rs`, which pins what the real binaries tell a
 * person on a host with no app. `mcp_stdio` rides along because the one-shot
 * CLI is the same binary. Running those tests from
 * `crates/waylode-headless-tests` avoids `src-tauri/Cargo.toml`'s desktop
 * `[dev-dependencies]` (`tauri`, `tao`, `wry`, Linux `gtk`), so headless Linux
 * hosts need zero GTK3 or WebKit2GTK headers. A cfg flip that left the module
 * empty would still print "test result: ok", so this reads the executed list
 * and requires every `HEADLESS_ONLY` marker to appear in it.
 *
 * It builds into its own target subdirectory (see `headlessTargetDir`), so it
 * cannot replace the binaries a concurrent default-feature `cargo test` execs.
 *
 * Exit codes: 0 passed · 1 the build/tests failed, or none of the headless tests ran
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
];

/**
 * Step 1: compile the four headless binaries with `--no-default-features`.
 * `waylode-ptyd` declares `required-features = ["ptyd"]`, so that one feature
 * is named, as `check:headless` does; it brings in nothing of the GUI.
 */
export const BUILD_CARGO_ARGS = [
  "build",
  "--manifest-path",
  "src-tauri/Cargo.toml",
  "--locked",
  "--no-default-features",
  "--features",
  "ptyd",
  "--bin",
  "waylode-hook",
  "--bin",
  "waylode-mcp",
  "--bin",
  "wayloded",
  "--bin",
  "waylode-ptyd",
];

/** Step 2: run the headless process integration tests from the GTK-free test crate. */
export const CARGO_ARGS = [
  "test",
  "--manifest-path",
  "crates/waylode-headless-tests/Cargo.toml",
  "--locked",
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
 * Explicit paths to the compiled headless binaries under `targetDir[/<triple>]/debug`,
 * passed via environment variables to `crates/waylode-headless-tests`.
 *
 * The `.exe` suffix follows what is being built, not where: with
 * `CARGO_BUILD_TARGET` set the triple decides, so a Linux target named on a
 * Windows host gets no suffix and a Windows target named elsewhere gets one.
 *
 * @param {string} targetDir
 * @param {NodeJS.Platform} [platform]
 * @param {NodeJS.ProcessEnv} [env]
 * @returns {Record<string, string>}
 */
export function headlessBinaryPaths(targetDir, platform = process.platform, env = process.env) {
  const target = env.CARGO_BUILD_TARGET?.trim();
  const windows = target ? /(^|-)windows(-|$)/.test(target) : platform === "win32";
  const ext = windows ? ".exe" : "";
  const binDir = target ? path.join(targetDir, target, "debug") : path.join(targetDir, "debug");
  return {
    WAYLODE_TEST_MCP_BIN: path.join(binDir, `waylode-mcp${ext}`),
    WAYLODE_TEST_HOOK_BIN: path.join(binDir, `waylode-hook${ext}`),
    WAYLODE_TEST_WAYLODED_BIN: path.join(binDir, `wayloded${ext}`),
    WAYLODE_TEST_PTYD_BIN: path.join(binDir, `waylode-ptyd${ext}`),
  };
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
 * The environment the cargo children run with: the caller's, with the target
 * dir moved to the headless one and explicit paths to the headless binaries.
 * `main` spawns with exactly this.
 * @param {NodeJS.ProcessEnv} [env]
 * @returns {NodeJS.ProcessEnv}
 */
export function cargoEnv(env = process.env) {
  const targetDir = headlessTargetDir(env);
  return {
    ...env,
    CARGO_TARGET_DIR: targetDir,
    ...headlessBinaryPaths(targetDir, process.platform, env),
  };
}

/**
 * Spawn one cargo invocation in its own process group, bounded by `timeoutMs`.
 *
 * @param {string[]} args
 * @param {NodeJS.ProcessEnv} env
 * @param {number} timeoutMs
 * @returns {Promise<{ ok: true, status: number | null, output: string } | { ok: false, code: 2, message: string }>}
 */
function runCargo(args, env, timeoutMs) {
  return new Promise((resolve) => {
    // Its own process group, so the timeout can reach the test binaries cargo
    // started: a binary left running keeps the stdout pipe open and `close`
    // would never fire.
    const grouped = process.platform !== "win32";
    const child = spawn("cargo", args, {
      cwd: REPO_ROOT,
      env,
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
    }, timeoutMs);
    child.stdout.on("data", (chunk) => {
      output += chunk;
      process.stdout.write(chunk);
    });
    child.on("error", (error) => {
      clearTimeout(timer);
      resolve({ ok: false, code: 2, message: `check-headless-tests: could not run cargo: ${error.message}` });
    });
    child.on("close", (status, signal) => {
      clearTimeout(timer);
      if (timedOut) {
        resolve({
          ok: false,
          code: 2,
          message: `check-headless-tests: could not finish: killed after ${TIMEOUT_MS / 60000} minutes`,
        });
        return;
      }
      if (signal) {
        resolve({
          ok: false,
          code: 2,
          message: `check-headless-tests: could not finish: cargo was ended by ${signal}, not by the timeout`,
        });
        return;
      }
      resolve({ ok: true, status, output });
    });
  });
}

/** @param {string[]} [argv] */
export async function main(argv = process.argv.slice(2)) {
  if (wantsHelp(argv)) {
    console.log(
      formatUsage({
        name: "check-headless-tests",
        summary: "Build the --no-default-features binaries and run the standalone headless integration tests.",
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
  const env = cargoEnv();
  const deadline = Date.now() + TIMEOUT_MS;

  const build = await runCargo(BUILD_CARGO_ARGS, env, TIMEOUT_MS);
  if (!build.ok) {
    console.error(build.message);
    return build.code;
  }
  if (build.status !== 0) {
    console.error(`FAIL: building the headless binaries exited ${build.status ?? "by signal"}`);
    return 1;
  }

  const remaining = Math.max(1, deadline - Date.now());
  const test = await runCargo(CARGO_ARGS, env, remaining);
  if (!test.ok) {
    console.error(test.message);
    return test.code;
  }
  const verdict = judge({ status: test.status, output: test.output });
  (verdict.code === 0 ? console.log : console.error)(verdict.message);
  return verdict.code;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = await main();
}
