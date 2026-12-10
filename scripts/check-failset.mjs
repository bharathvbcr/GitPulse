#!/usr/bin/env node
/**
 * Run `go vet ./...` and `go test -count=1 ./...` for the merge-train failset
 * Go module under `plugins/waylode/skills/merge-train/failset`.
 *
 * Both commands always run (unless `go` itself cannot be executed) so a `go vet`
 * failure never masks `go test` failures.
 *
 * Exit codes:
 *   0 — both `go vet` and `go test` passed
 *   1 — `go vet` or `go test` failed
 *   2 — the check could not run (missing module, missing `go`, or timeout)
 */
import { spawnSync } from "node:child_process";
import { existsSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
export const FAILSET_DIR = path.join(REPO_ROOT, "plugins", "waylode", "skills", "merge-train", "failset");

// Bounded deadlines so a wedged toolchain cannot hold a CI leg until the job
// timeout, and a timeout reads as "could not run" (exit 2), never "passed".
export const VET_TIMEOUT_MS = 5 * 60 * 1000;
export const TEST_TIMEOUT_MS = 5 * 60 * 1000;

/**
 * spawnSync with an explicit deadline. A child killed at the deadline surfaces
 * as `result.error` (code ETIMEDOUT), which callers map to exit 2.
 *
 * @param {string} program
 * @param {string[]} args
 * @param {import("node:child_process").SpawnSyncOptions} options
 * @param {number} timeoutMs
 */
export function spawnBounded(program, args, options, timeoutMs) {
  return spawnSync(program, args, { ...options, timeout: timeoutMs, killSignal: "SIGKILL" });
}

/**
 * @typedef {{
 *   cwd?: string,
 *   goBin?: string,
 *   env?: NodeJS.ProcessEnv,
 *   stdio?: import("node:child_process").StdioOptions,
 *   vetTimeoutMs?: number,
 *   testTimeoutMs?: number,
 *   runner?: typeof spawnBounded,
 * }} FailsetCheckOptions
 */

/**
 * Run `go vet ./...` and `go test -count=1 ./...` in the failset module.
 *
 * @param {FailsetCheckOptions} [options]
 * @returns {number}
 */
export function runFailsetCheck(options = {}) {
  const cwd = options.cwd ?? FAILSET_DIR;
  const goBin = options.goBin ?? "go";
  const env = options.env ?? process.env;
  const stdio = options.stdio ?? "inherit";
  const vetTimeoutMs = options.vetTimeoutMs ?? VET_TIMEOUT_MS;
  const testTimeoutMs = options.testTimeoutMs ?? TEST_TIMEOUT_MS;
  const runner = options.runner ?? spawnBounded;

  const goModPath = path.join(cwd, "go.mod");
  if (!existsSync(goModPath)) {
    console.error(`check-failset: ${goModPath} is missing`);
    return 2;
  }

  const vetResult = runner(goBin, ["vet", "./..."], { cwd, env, stdio }, vetTimeoutMs);
  if (vetResult.error) {
    console.error(`check-failset: go vet could not run: ${vetResult.error.message}`);
    return 2;
  }
  if (vetResult.signal) {
    console.error(`check-failset: go vet terminated by signal ${vetResult.signal}`);
    return 2;
  }

  // Always run `go test` even when `go vet` failed so one failure does not hide the other.
  const testResult = runner(goBin, ["test", "-count=1", "./..."], { cwd, env, stdio }, testTimeoutMs);
  if (testResult.error) {
    console.error(`check-failset: go test could not run: ${testResult.error.message}`);
    return 2;
  }
  if (testResult.signal) {
    console.error(`check-failset: go test terminated by signal ${testResult.signal}`);
    return 2;
  }

  if (vetResult.status !== 0 || testResult.status !== 0) {
    return 1;
  }
  return 0;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  process.exit(runFailsetCheck());
}
