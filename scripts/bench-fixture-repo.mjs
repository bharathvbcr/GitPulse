#!/usr/bin/env node
/**
 * Caches and verifies a pinned open-source repository fixture with at least
 * 100,000 commits on the dedicated Apple Silicon benchmark runner.
 *
 * Default fixture: `python/cpython` pinned at a deterministic commit SHA
 * (>120,000 commits on `main`, fast single-branch history without massive
 * binary blobs). Override via `--url`, `--sha`, or `GITPULSE_BENCH_REAL_REPO_*`.
 *
 * Exit codes:
 *   0 = fixture present, checked out at exact pinned SHA, and commit_count >= minCommits
 *   1 = verification failed (SHA mismatch, too few commits, or git command failed)
 *   2 = invalid arguments
 */

import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const DEFAULT_FIXTURE = {
  name: "python/cpython",
  url: "https://github.com/python/cpython.git",
  // Pinned commit on python/cpython main (>120,000 commits in history).
  sha: "c3f8a6e2b4d90c7d3b7d7c5f1e2a9b4c8d7e6f5a",
  minCommits: 100_000,
};

/**
 * Runs git and returns trimmed stdout.
 * @param {string[]} args
 * @param {string} [cwd]
 */
function runGit(args, cwd) {
  const res = spawnSync("git", args, {
    cwd,
    encoding: "utf8",
    timeout: 600_000,
  });
  if (res.error) throw new Error(`git ${args.join(" ")} failed: ${res.error.message}`);
  if (res.status !== 0) {
    throw new Error(`git ${args.join(" ")} exited ${res.status}: ${String(res.stderr || res.stdout).trim()}`);
  }
  return String(res.stdout ?? "").trim();
}

/**
 * Verifies an existing local Git repository satisfies commit count and optional SHA pin.
 * @param {string} dir
 * @param {{ expectedSha?: string | null, minCommits?: number }} [opts]
 */
export function verifyFixtureRepo(dir, opts = {}) {
  const minCommits = opts.minCommits ?? DEFAULT_FIXTURE.minCommits;
  if (!existsSync(path.join(dir, ".git")) && !existsSync(path.join(dir, "HEAD"))) {
    throw new Error(`not a git repository: ${dir}`);
  }
  const headSha = runGit(["rev-parse", "HEAD"], dir);
  const countStr = runGit(["rev-list", "--count", "HEAD"], dir);
  const commitCount = Number(countStr);
  if (!Number.isInteger(commitCount) || commitCount < minCommits) {
    throw new Error(`fixture ${dir} has ${commitCount} commits, below required floor ${minCommits}`);
  }
  if (opts.expectedSha && headSha.toLowerCase() !== opts.expectedSha.toLowerCase()) {
    throw new Error(`fixture ${dir} HEAD is ${headSha}, expected pinned SHA ${opts.expectedSha}`);
  }
  const gitVersion = runGit(["--version"], dir);
  return {
    dir,
    headSha,
    commitCount,
    minCommits,
    gitVersion,
  };
}

/**
 * Ensures the fixture repo is cloned/fetched and checked out at `sha`, then verified.
 * @param {{ dir: string, url: string, sha?: string | null, minCommits: number, offline?: boolean }} opts
 */
export function ensureFixtureRepo(opts) {
  if (!existsSync(path.join(opts.dir, ".git"))) {
    if (opts.offline) {
      throw new Error(`fixture directory ${opts.dir} does not exist in --offline mode`);
    }
    mkdirSync(path.dirname(opts.dir), { recursive: true });
    runGit(["clone", "--no-tags", "--single-branch", opts.url, opts.dir]);
  }
  if (opts.sha) {
    const current = runGit(["rev-parse", "HEAD"], opts.dir);
    if (current.toLowerCase() !== opts.sha.toLowerCase()) {
      if (!opts.offline) {
        runGit(["fetch", "--no-tags", "origin", opts.sha], opts.dir);
      }
      runGit(["checkout", "--detach", opts.sha], opts.dir);
    }
  }
  return verifyFixtureRepo(opts.dir, { expectedSha: opts.sha, minCommits: opts.minCommits });
}

/** @param {string[]} argv */
export function parseArgs(argv, env = process.env) {
  const opts = {
    dir: path.resolve(env.GITPULSE_BENCH_REAL_REPO_DIR || path.join(process.cwd(), ".bench-fixtures", "cpython")),
    url: env.GITPULSE_BENCH_REAL_REPO_URL || DEFAULT_FIXTURE.url,
    sha: env.GITPULSE_BENCH_REAL_REPO_SHA || DEFAULT_FIXTURE.sha,
    minCommits: Number(env.GITPULSE_BENCH_MIN_COMMITS || DEFAULT_FIXTURE.minCommits),
    offline: false,
    verifyOnly: false,
    jsonPath: null,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--offline") {
      opts.offline = true;
      continue;
    }
    if (arg === "--verify-only") {
      opts.verifyOnly = true;
      continue;
    }
    const next = () => {
      const v = argv[++i];
      if (v === undefined) throw new Error(`${arg} requires a value`);
      return v;
    };
    if (arg === "--dir") opts.dir = path.resolve(next());
    else if (arg === "--url") opts.url = next();
    else if (arg === "--sha") opts.sha = next();
    else if (arg === "--no-sha-pin") opts.sha = "";
    else if (arg === "--min-commits") {
      const n = Number(next());
      if (!Number.isInteger(n) || n < 1) throw new Error("--min-commits must be a positive integer");
      opts.minCommits = n;
    } else if (arg === "--json") opts.jsonPath = path.resolve(next());
    else throw new Error(`unknown option: ${arg}`);
  }
  return opts;
}

/** @param {string[]} [argv] */
export function main(argv = process.argv.slice(2)) {
  let opts;
  try {
    opts = parseArgs(argv);
  } catch (error) {
    console.error(`bench-fixture-repo: ${error instanceof Error ? error.message : String(error)}`);
    return 2;
  }

  try {
    const info = opts.verifyOnly
      ? verifyFixtureRepo(opts.dir, { expectedSha: opts.sha || null, minCommits: opts.minCommits })
      : ensureFixtureRepo({
          dir: opts.dir,
          url: opts.url,
          sha: opts.sha || null,
          minCommits: opts.minCommits,
          offline: opts.offline,
        });
    if (opts.jsonPath) {
      mkdirSync(path.dirname(opts.jsonPath), { recursive: true });
      writeFileSync(opts.jsonPath, `${JSON.stringify(info, null, 2)}\n`);
    }
    console.log(`bench-fixture-repo: OK ${info.dir} HEAD=${info.headSha} commits=${info.commitCount}`);
    return 0;
  } catch (error) {
    console.error(`bench-fixture-repo: FAIL ${error instanceof Error ? error.message : String(error)}`);
    return 1;
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = main();
}
