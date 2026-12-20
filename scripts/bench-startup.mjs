#!/usr/bin/env node
/**
 * Startup-time benchmark for the built Waylode desktop binary.
 *
 * Launches the compiled `waylode` binary in automated headless/smoke mode
 * across interleaved cold (fresh isolated profile dir) and warm (reused
 * profile dir) cycles, plus a null A/A pair (`--help` fast-exit) to establish
 * an explicit process-launch noise floor.
 *
 * Modes:
 *   - `--mode gui` (default when a display or `xvfb-run` is available):
 *     launches `waylode` with `WAYLODE_STARTUP_READY_FILE=<tmp>/ready.json`
 *     and measures wall-clock time from spawn until `cmd_main_ready` writes
 *     the marker, then terminates cleanly.
 *   - `--mode smoke` (automatic fallback when headless/no-display or when
 *     explicitly requested): launches `waylode status --json` against an
 *     isolated profile for cold vs warm cycles, measuring binary startup +
 *     profile/config bootstrap + JSON status readiness.
 *
 * Emits schema-1 JSON compatible with `scripts/bench-compare.mjs`, including
 * interleaved A/B metadata, `min_ns`, `p50_ns`, `p95_ns`, `max_ns`,
 * `spread_ns`, and `noise_floor_ns`.
 *
 * Usage:
 *   node scripts/bench-startup.mjs [--binary <path>] [--rounds 5] [--warmup 1]
 *     [--mode auto|gui|smoke] [--smoke] [--json <path>]
 */

import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/** @param {number[]} sorted @param {number} q */
export function percentile(sorted, q) {
  if (sorted.length === 0) throw new Error("percentile of empty array");
  const rank = Math.round((sorted.length - 1) * q);
  return sorted[Math.min(rank, sorted.length - 1)];
}

/** @param {number[]} samplesNs */
export function summarizeNs(samplesNs) {
  const sorted = [...samplesNs].sort((a, b) => a - b);
  const min_ns = sorted[0];
  const p50_ns = percentile(sorted, 0.5);
  const p95_ns = percentile(sorted, 0.95);
  const max_ns = sorted[sorted.length - 1];
  return {
    n: sorted.length,
    min_ns,
    p50_ns,
    p95_ns,
    max_ns,
    spread_ns: Math.max(0, p95_ns - min_ns),
  };
}

/**
 * Resolves the default compiled `waylode` binary path (preferring release, then debug).
 * @param {string} [repoRoot]
 * @param {NodeJS.Platform} [platform]
 * @param {Record<string, string | undefined>} [env]
 */
export function defaultWaylodeBinary(repoRoot = REPO_ROOT, platform = process.platform, env = process.env) {
  const exe = platform === "win32" ? "waylode.exe" : "waylode";
  const targetDir = env.CARGO_TARGET_DIR
    ? path.resolve(repoRoot, env.CARGO_TARGET_DIR)
    : path.join(repoRoot, "src-tauri", "target");
  const release = path.join(targetDir, "release", exe);
  if (existsSync(release)) return release;
  return path.join(targetDir, "debug", exe);
}

/** @param {string} profileRoot @param {Record<string, string | undefined>} baseEnv */
export function isolatedEnv(profileRoot, baseEnv = process.env) {
  const home = path.join(profileRoot, "home");
  const config = path.join(profileRoot, "config");
  const data = path.join(profileRoot, "data");
  const cache = path.join(profileRoot, "cache");
  const logs = path.join(profileRoot, "logs");
  for (const dir of [home, config, data, cache, logs]) {
    mkdirSync(dir, { recursive: true });
  }
  return {
    ...baseEnv,
    HOME: home,
    XDG_CONFIG_HOME: config,
    XDG_DATA_HOME: data,
    XDG_CACHE_HOME: cache,
    GIT_CONFIG_GLOBAL: path.join(profileRoot, "gitconfig"),
    GIT_CONFIG_NOSYSTEM: "1",
    GITPULSE_LOG_DIR: logs,
  };
}

/**
 * Measures one CLI smoke cycle (`waylode status --json` or `--help`).
 * @param {string} binary
 * @param {string[]} args
 * @param {Record<string, string | undefined>} env
 */
function measureCliCycle(binary, args, env) {
  const start = process.hrtime.bigint();
  const res = spawnSync(binary, args, {
    env,
    encoding: "utf8",
    timeout: 30_000,
  });
  const elapsedNs = Number(process.hrtime.bigint() - start);
  if (res.error) throw res.error;
  if (res.status !== 0) {
    throw new Error(`${binary} ${args.join(" ")} exited ${res.status}: ${res.stderr || res.stdout}`);
  }
  return { elapsedNs, stdoutBytes: Buffer.byteLength(res.stdout ?? "", "utf8") };
}

/**
 * Measures one full GUI startup cycle until `WAYLODE_STARTUP_READY_FILE` appears.
 * @param {string} binary
 * @param {Record<string, string | undefined>} env
 * @param {string} readyFile
 * @param {number} timeoutMs
 */
async function measureGuiCycle(binary, env, readyFile, timeoutMs = 20_000) {
  rmSync(readyFile, { force: true });
  const useXvfb = process.platform === "linux" && !env.DISPLAY && existsSync("/usr/bin/xvfb-run");
  const cmd = useXvfb ? "/usr/bin/xvfb-run" : binary;
  const args = useXvfb ? ["-a", binary] : [];
  const childEnv = { ...env, WAYLODE_STARTUP_READY_FILE: readyFile };

  const start = process.hrtime.bigint();
  const child = spawn(cmd, args, { env: childEnv, stdio: "ignore" });

  try {
    const deadline = Date.now() + timeoutMs;
    while (Date.now() < deadline) {
      if (existsSync(readyFile)) {
        const elapsedNs = Number(process.hrtime.bigint() - start);
        return { elapsedNs, stdoutBytes: 0 };
      }
      if (child.exitCode !== null) {
        throw new Error(`waylode exited early with code ${child.exitCode} before ready marker`);
      }
      await new Promise((r) => setTimeout(r, 15));
    }
    throw new Error(`timed out after ${timeoutMs}ms waiting for ${readyFile}`);
  } finally {
    if (child.exitCode === null) {
      child.kill("SIGTERM");
      await new Promise((r) => setTimeout(r, 200));
      if (child.exitCode === null) child.kill("SIGKILL");
    }
  }
}

function gitHead() {
  const res = spawnSync("git", ["rev-parse", "HEAD"], { cwd: REPO_ROOT, encoding: "utf8" });
  return res.status === 0 ? res.stdout.trim() : null;
}

function gitDirty() {
  const res = spawnSync("git", ["status", "--porcelain", "--untracked-files=no"], {
    cwd: REPO_ROOT,
    encoding: "utf8",
  });
  return res.status === 0 ? res.stdout.trim().length > 0 : null;
}

function runnerClass() {
  const arch = process.arch === "x64" ? "x86_64" : process.arch === "arm64" ? "aarch64" : process.arch;
  const plat = process.platform === "darwin" ? "macos" : process.platform;
  return process.env.GITPULSE_BENCH_RUNNER_CLASS || `local-${plat}-${arch}`;
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  const opts = {
    binary: defaultWaylodeBinary(),
    rounds: 5,
    warmup: 1,
    mode: "smoke",
    smoke: false,
    json: /** @type {string | null} */ (null),
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const next = () => {
      const v = argv[(i += 1)];
      if (v === undefined) throw new Error(`${arg} requires a value`);
      return v;
    };
    if (arg === "--binary") opts.binary = path.resolve(next());
    else if (arg === "--rounds") opts.rounds = Number(next());
    else if (arg === "--warmup") opts.warmup = Number(next());
    else if (arg === "--mode") opts.mode = next();
    else if (arg === "--smoke") {
      opts.smoke = true;
      opts.rounds = Math.min(opts.rounds, 3);
      opts.warmup = Math.min(opts.warmup, 1);
    } else if (arg === "--json") opts.json = path.resolve(next());
    else throw new Error(`unknown argument: ${arg}`);
  }
  if (!["auto", "gui", "smoke"].includes(opts.mode)) {
    throw new Error(`--mode must be auto, gui, or smoke (got ${opts.mode})`);
  }
  if (!Number.isInteger(opts.rounds) || opts.rounds < 1) {
    throw new Error(`--rounds must be a positive integer (got ${opts.rounds})`);
  }
  if (!Number.isInteger(opts.warmup) || opts.warmup < 0) {
    throw new Error(`--warmup must be a non-negative integer (got ${opts.warmup})`);
  }
  return opts;
}

/**
 * Builds a schema-1 JSON startup benchmark report from collected sample arrays.
 * @param {{
 *   mode: string,
 *   smoke: boolean,
 *   coldNs: number[],
 *   warmNs: number[],
 *   nullANs: number[],
 *   nullBNs: number[],
 *   wallSeconds: number,
 *   binary: string,
 * }} data
 */
export function buildStartupReport(data) {
  const nullA = summarizeNs(data.nullANs);
  const nullB = summarizeNs(data.nullBNs);
  const noiseFloorNs = Math.abs(nullA.min_ns - nullB.min_ns);
  const cold = summarizeNs(data.coldNs);
  const warm = summarizeNs(data.warmNs);
  const minDeltaNs = cold.min_ns - warm.min_ns;
  const warmSpeedupPct =
    cold.min_ns > 0 ? Math.round(((cold.min_ns - warm.min_ns) / cold.min_ns) * 1000) / 10 : 0;
  const arch = process.arch === "x64" ? "x86_64" : process.arch === "arm64" ? "aarch64" : process.arch;
  const plat = process.platform === "darwin" ? "macos" : process.platform;
  const load = os.loadavg();

  return {
    schema: 1,
    bench: "startup_time",
    commit: gitHead(),
    dirty: gitDirty(),
    os: plat,
    arch,
    cpu_count: os.cpus().length,
    runner_class: runnerClass(),
    smoke: data.smoke,
    wall_seconds: data.wallSeconds,
    methodology: {
      interleaved_ab: true,
      mode: data.mode,
      noise_floor_ns: noiseFloorNs,
      min_delta_ns: minDeltaNs,
      warm_speedup_pct: warmSpeedupPct,
      binary: path.basename(data.binary),
    },
    host: {
      start: { load: { status: "value", value: load } },
      end: { load: { status: "value", value: os.loadavg() } },
    },
    notes: [
      `startup_time (${data.mode}): interleaved cold (fresh isolated profile) vs warm (reused profile) cycles; min_delta_ns=${minDeltaNs} (${warmSpeedupPct}%), null A/A noise_floor_ns=${noiseFloorNs}`,
    ],
    rows: {
      "startup cold": {
        ...cold,
        time_gated: false,
        counters: { cold_profile: 1 },
        metrics: {
          spread_ns: cold.spread_ns,
          noise_floor_ns: noiseFloorNs,
          ab_interleaved: 1,
        },
        metric_ranges: {},
      },
      "startup warm": {
        ...warm,
        time_gated: false,
        counters: { cold_profile: 0 },
        metrics: {
          spread_ns: warm.spread_ns,
          noise_floor_ns: noiseFloorNs,
          min_delta_ns: minDeltaNs,
          warm_speedup_pct: warmSpeedupPct,
          ab_interleaved: 1,
        },
        metric_ranges: {},
      },
      "noise_floor null A": {
        ...nullA,
        time_gated: false,
        counters: {},
        metrics: { spread_ns: nullA.spread_ns },
        metric_ranges: {},
      },
      "noise_floor null B": {
        ...nullB,
        time_gated: false,
        counters: {},
        metrics: { spread_ns: nullB.spread_ns },
        metric_ranges: {},
      },
    },
  };
}

/** @param {string[]} argv */
export async function main(argv) {
  const started = Date.now();
  const opts = parseArgs(argv);
  if (!existsSync(opts.binary)) {
    console.error(`bench-startup: binary not found at ${opts.binary} (build with cargo build --release --manifest-path src-tauri/Cargo.toml --bin waylode)`);
    return 2;
  }

  const tmpRoot = mkdtempSync(path.join(os.tmpdir(), "waylode-startup-bench-"));
  try {
    const warmProfile = path.join(tmpRoot, "warm-profile");
    const warmEnv = isolatedEnv(warmProfile);
    const nullEnv = isolatedEnv(path.join(tmpRoot, "null-profile"));

    let resolvedMode = opts.mode;
    if (resolvedMode === "auto") {
      const canGui = process.platform === "darwin" || Boolean(process.env.DISPLAY) || existsSync("/usr/bin/xvfb-run");
      resolvedMode = canGui ? "gui" : "smoke";
    }

    const runOne = async (/** @type {boolean} */ cold, /** @type {number} */ idx) => {
      const profileDir = cold ? path.join(tmpRoot, `cold-${idx}-${Date.now()}`) : warmProfile;
      const env = cold ? isolatedEnv(profileDir) : warmEnv;
      try {
        if (resolvedMode === "gui") {
          const readyFile = path.join(profileDir, "ready.json");
          return await measureGuiCycle(opts.binary, env, readyFile);
        }
        return measureCliCycle(opts.binary, ["status", "--json"], env);
      } finally {
        if (cold) rmSync(profileDir, { recursive: true, force: true });
      }
    };

    // Null A/A interleaved rounds for explicit process-launch noise floor.
    const nullANs = [];
    const nullBNs = [];
    for (let r = 0; r < opts.rounds; r += 1) {
      if (r % 2 === 0) {
        nullANs.push(measureCliCycle(opts.binary, ["--help"], nullEnv).elapsedNs);
        nullBNs.push(measureCliCycle(opts.binary, ["--help"], nullEnv).elapsedNs);
      } else {
        nullBNs.push(measureCliCycle(opts.binary, ["--help"], nullEnv).elapsedNs);
        nullANs.push(measureCliCycle(opts.binary, ["--help"], nullEnv).elapsedNs);
      }
    }

    // Warmup both arms.
    for (let w = 0; w < opts.warmup; w += 1) {
      await runOne(false, w);
      await runOne(true, w);
    }

    // Interleaved A/B rounds (rotating order each round).
    const coldNs = [];
    const warmNs = [];
    for (let r = 0; r < opts.rounds; r += 1) {
      if (r % 2 === 0) {
        coldNs.push((await runOne(true, r)).elapsedNs);
        warmNs.push((await runOne(false, r)).elapsedNs);
      } else {
        warmNs.push((await runOne(false, r)).elapsedNs);
        coldNs.push((await runOne(true, r)).elapsedNs);
      }
    }

    const report = buildStartupReport({
      mode: resolvedMode,
      smoke: opts.smoke,
      coldNs,
      warmNs,
      nullANs,
      nullBNs,
      wallSeconds: (Date.now() - started) / 1000,
      binary: opts.binary,
    });

    if (opts.json) {
      mkdirSync(path.dirname(opts.json), { recursive: true });
      writeFileSync(opts.json, `${JSON.stringify(report, null, 2)}\n`);
    }
    console.log(JSON.stringify(report, null, 2));
    return 0;
  } finally {
    rmSync(tmpRoot, { recursive: true, force: true });
  }
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2))
    .then((code) => {
      process.exitCode = code;
    })
    .catch((err) => {
      console.error(`bench-startup: ${err instanceof Error ? err.message : String(err)}`);
      process.exitCode = 1;
    });
}
