#!/usr/bin/env node
/**
 * Does the compiler cache pay for itself? For someone holding the build slot.
 *
 *   node scripts/bench-compiler-cache.mjs --wrapper <waylode-rustc> \
 *     [--repo .] [--manifest src-tauri/Cargo.toml] [--touch src-tauri/src/lib.rs] \
 *     [--rounds 5] [--lanes 8] [--cargo "check --locked"] [--out results.json]
 *
 * Arms, interleaved with the order rotating each round:
 *   plain        plain cargo, incremental as cargo decides (the baseline)
 *   plain-noinc  plain cargo, CARGO_INCREMENTAL=0
 *   cached       RUSTC_WRAPPER set as an agent terminal gets it
 * Scenarios: cold (empty cache, empty target), warm (a second worktree, empty
 * target, cache filled by the first), edit (one source file changed, rebuilt),
 * lanes (N worktrees at once, empty targets).
 *
 * It builds only in scratch worktrees it adds under <repo>/.gitpulse/scratch and
 * removes again, with its own cache, state and target folders.
 */
import { spawn, execFileSync } from "node:child_process";
import { appendFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";

export const ARMS = ["plain", "plain-noinc", "cached"];

/** @typedef {{n: number, min: number, median: number, spread: number}} Summary */
/** @typedef {Record<string, Partial<Record<string, Summary>>>} Results */
/** @typedef {{ok: boolean, seconds: number, tail?: string}} Run */

/** Arm order for `round`: each arm takes each position in turn. */
export function order(/** @type {number} */ round, arms = ARMS) {
  return arms.map((_, index) => arms[(index + round) % arms.length]);
}

/**
 * @param {string} arm
 * @param {{wrapper: string, cacheDir: string, base: Record<string, string | undefined>}} context
 */
export function armEnv(arm, { wrapper, cacheDir, base }) {
  const env = { ...base };
  for (const key of ["RUSTC_WRAPPER", "CARGO_BUILD_RUSTC_WRAPPER", "CARGO_INCREMENTAL", "CARGO_TARGET_DIR", "WAYLODE_BUILD_CACHE_SWITCH"]) {
    delete env[key];
  }
  if (arm === "plain-noinc") env.CARGO_INCREMENTAL = "0";
  if (arm === "cached") {
    env.RUSTC_WRAPPER = wrapper;
    env.WAYLODE_BUILD_CACHE_DIR = cacheDir;
  }
  return env;
}

const median = (/** @type {number[]} */ values) => {
  const sorted = [...values].sort((a, b) => a - b);
  const mid = sorted.length >> 1;
  return sorted.length % 2 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
};

export function summarize(/** @type {number[]} */ seconds) {
  return { n: seconds.length, min: Math.min(...seconds), median: median(seconds), spread: Math.max(...seconds) - Math.min(...seconds) };
}

/**
 * What speaks against switching the cache on. A difference counts only when it
 * is larger than the wider spread of the two arms being compared.
 *
 * @param {Results} results
 * @param {{warmHits: number | null, failures: Array<{arm: string}>}} extra
 */
export function against(results, { warmHits, failures }) {
  const reasons = [];
  const compare = (/** @type {string} */ scenario) => {
    const { plain, cached } = results[scenario] ?? {};
    if (!plain || !cached) return null;
    return { delta: cached.median - plain.median, noise: Math.max(plain.spread, cached.spread) };
  };
  for (const scenario of ["cold", "edit", "lanes"]) {
    const c = compare(scenario);
    if (c && c.delta > c.noise) reasons.push(`${scenario}: the cache is ${c.delta.toFixed(1)} s slower than plain cargo (spread ${c.noise.toFixed(1)} s)`);
  }
  const warm = compare("warm");
  if (warm && -warm.delta <= warm.noise) reasons.push("warm: a second worktree is not faster than plain cargo beyond the spread, so there is nothing to gain");
  if (warmHits === 0) reasons.push("warm: the cache reported no hit, so nothing was measured about it");
  if (failures.some((f) => f.arm === "cached")) reasons.push("a build failed with the cache: compare it with the same build in the plain arm");
  return reasons;
}

function parseArgs(/** @type {string[]} */ argv) {
  /** @type {Record<string, string>} */
  const given = { repo: ".", manifest: "src-tauri/Cargo.toml", touch: "src-tauri/src/lib.rs", rounds: "5", lanes: "8", cargo: "check --locked", out: "", wrapper: "" };
  for (let i = 0; i < argv.length; i += 2) {
    const key = argv[i].replace(/^--/, "");
    if (!(key in given)) throw new Error(`unknown option ${argv[i]}`);
    if (argv[i + 1] === undefined) throw new Error(`${argv[i]} needs a value`);
    given[key] = argv[i + 1];
  }
  const { repo, manifest, touch, cargo: command, out, wrapper } = given;
  if (!wrapper) throw new Error("--wrapper <path to a release waylode-rustc> is required");
  const rounds = Number(given.rounds);
  const lanes = Number(given.lanes);
  if (!(rounds >= 3)) throw new Error("--rounds must be at least 3: one run is a sample, not a result");
  return { repo, manifest, touch, cargo: command, out, wrapper, rounds, lanes };
}

/**
 * @param {ReturnType<typeof parseArgs>} args
 * @param {string} cwd
 * @param {NodeJS.ProcessEnv} env
 * @returns {Promise<Run>}
 */
function cargo(args, cwd, env) {
  const started = process.hrtime.bigint();
  return new Promise((resolve) => {
    let tail = "";
    const child = spawn("cargo", [...args.cargo.split(" "), "--manifest-path", args.manifest], { cwd, env, stdio: ["ignore", "ignore", "pipe"] });
    child.stderr.on("data", (chunk) => (tail = (tail + chunk).slice(-4000)));
    child.on("close", (code) => resolve({ ok: code === 0, seconds: Number(process.hrtime.bigint() - started) / 1e9, tail }));
    child.on("error", (error) => resolve({ ok: false, seconds: 0, tail: String(error) }));
  });
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  const repo = path.resolve(args.repo);
  const wrapper = path.resolve(args.wrapper);
  const scratch = path.join(repo, ".gitpulse", "scratch");
  mkdirSync(scratch, { recursive: true });
  const root = mkdtempSync(path.join(scratch, "bench-cc-"));
  const git = (/** @type {string[]} */ ...rest) => execFileSync("git", ["-C", repo, ...rest], { stdio: ["ignore", "pipe", "inherit"] });
  /** @type {string[]} */
  const worktrees = [];
  /** @type {Record<string, Record<string, number[]>>} */
  const samples = {};
  /** @type {Array<{arm: string, scenario: string, round: number, tail: string}>} */
  const failures = [];
  /** @type {number | null} */
  let warmHits = null;
  try {
    for (let lane = 0; lane < Math.max(2, args.lanes); lane += 1) {
      const dir = path.join(root, `wt${lane}`);
      git("worktree", "add", "--detach", dir, "HEAD");
      worktrees.push(dir);
    }
    for (let round = 0; round < args.rounds; round += 1) {
      for (const arm of order(round)) {
        const home = path.join(root, `r${round}-${arm}`);
        const cacheDir = path.join(home, "cache");
        const env = (/** @type {number} */ lane, /** @type {string | undefined} */ target = undefined) => ({
          ...armEnv(arm, { wrapper, cacheDir, base: process.env }),
          WAYLODE_HOME: path.join(home, "waylode"),
          CARGO_TARGET_DIR: path.join(home, target ?? `target${lane}`),
        });
        const record = (/** @type {string} */ scenario, /** @type {Run} */ result) => {
          if (!result.ok) failures.push({ arm, scenario, round, tail: result.tail ?? "" });
          else ((samples[scenario] ??= {})[arm] ??= []).push(result.seconds);
          console.log(`round ${round} ${scenario} ${arm}: ${result.ok ? `${result.seconds.toFixed(1)} s` : "FAILED"}`);
        };
        record("cold", await cargo(args, worktrees[0], env(0)));
        record("warm", await cargo(args, worktrees[1], env(1)));
        if (arm === "cached") {
          try {
            warmHits = (warmHits ?? 0) + JSON.parse(readFileSync(path.join(cacheDir, "stats.json"), "utf8")).hits;
          } catch {
            warmHits ??= 0;
          }
        }
        const touched = path.join(worktrees[1], args.touch);
        const original = readFileSync(touched);
        appendFileSync(touched, `\n// bench ${round} ${arm}\n`);
        record("edit", await cargo(args, worktrees[1], env(1)));
        writeFileSync(touched, original);
        const together = process.hrtime.bigint();
        const lanes = await Promise.all(worktrees.slice(0, args.lanes).map((dir, lane) => cargo(args, dir, env(lane, `lane${lane}`))));
        const bad = lanes.find((l) => !l.ok);
        record("lanes", bad ?? { ok: true, seconds: Number(process.hrtime.bigint() - together) / 1e9 });
        rmSync(home, { recursive: true, force: true });
      }
    }
  } finally {
    // Not forced: a worktree with changes is left where it is and named.
    for (const dir of worktrees) {
      try {
        git("worktree", "remove", dir);
      } catch {
        console.error(`left in place: ${dir}`);
      }
    }
    try {
      rmSync(root, { recursive: false });
    } catch {
      // Not empty: something above was kept.
    }
  }
  const results = Object.fromEntries(
    Object.entries(samples).map(([scenario, arms]) => [scenario, Object.fromEntries(Object.entries(arms).map(([arm, s]) => [arm, summarize(s)]))]),
  );
  const report = { args, rounds: args.rounds, results, warmHits, failures, against: against(results, { warmHits, failures }) };
  console.log(JSON.stringify(report, null, 2));
  if (args.out) writeFileSync(args.out, `${JSON.stringify(report, null, 2)}\n`);
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  main().catch((error) => {
    console.error(error.message);
    process.exit(1);
  });
}
