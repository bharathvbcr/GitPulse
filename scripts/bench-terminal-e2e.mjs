#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Automated release desktop app capture harness for end-to-end terminal baselines.
 *
 * Measures the shipped release Waylode desktop binary and Rust terminal engine at
 * default 60 Hz settings (or optional 120 Hz secondary arm) across repeated
 * interleaved rounds for three primary journeys:
 *   1. Time to first token (TTFT) after terminal open (`ttft_ms`)
 *   2. Key-to-screen echo latency under idle (`echo_idle_ms`) and streaming load (`echo_streaming_ms`)
 *   3. Local session reconnect time after worker reset (`reconnect_local_ms`)
 *
 * Enforces strict pre-run and post-run host health checks (CPU load average per
 * core, swap page activity and usage ratio, and empty-page control-frame pacing).
 * Loaded runs exit with code 2 and refuse to write or update committed baselines.
 *
 * Exit codes:
 *   0  clean measurement completed within host-health limits
 *   1  unexpected runtime or measurement error
 *   2  host health gate failed, unsupported platform for desktop capture, or invalid usage
 */

import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { defaultWaylodeBinary, isolatedEnv } from "./bench-startup.mjs";
import { runHarnessPage } from "./harness-page-runner.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

export const DEFAULT_ROUNDS = 7;
export const DEFAULT_REFRESH_HZ = 60;
export const DEFAULT_KEYS_PER_ROUND = 15;
export const DEFAULT_STREAM_LINES = 40;
export const DEFAULT_CONTROL_FRAMES = 60;
export const DEFAULT_MAX_LOAD_PER_CORE = 0.6;
export const DEFAULT_MAX_SWAP_PAGES = 100;
export const DEFAULT_MAX_SWAP_USED_RATIO = 0.75;
export const DEFAULT_MAX_LATE_FRAMES = 0.02;

/** Desktop binary and sidecars built by Tier 2 (`benches.yml:L321-L330`). */
export const REQUIRED_DESKTOP_BINARIES = Object.freeze([
  "waylode",
  "waylode-ptyd",
  "waylode-mcp",
  "waylode-hook",
  "wl",
  "wayloded",
]);

export const JOURNEYS = Object.freeze(["ttft", "echo_idle", "echo_streaming", "reconnect_local"]);

/**
 * @typedef {{
 *   loadavg: [number, number, number],
 *   cpu_count: number,
 *   load_per_core: number,
 *   swap: {
 *     pageins: number | null,
 *     pageouts: number | null,
 *     used_bytes: number | null,
 *     total_bytes: number | null,
 *     used_ratio: number | null,
 *   },
 *   captured_at: string,
 * }} HostHealthSnapshot
 *
 * @typedef {{
 *   maxLoadPerCore?: number,
 *   maxSwapPages?: number,
 *   maxSwapUsedRatio?: number,
 *   maxLateFrames?: number,
 * }} HostHealthThresholds
 *
 * @typedef {{
 *   n: number,
 *   min: number,
 *   p25: number,
 *   median: number,
 *   p75: number,
 *   iqr: number,
 *   p95: number,
 *   max: number,
 * }} SpreadStats
 */

/** Linear-interpolation quantile matching `docs/perf-data/stage1-gpui-terminal-bench.json`. @param {number[]} values @param {number} q */
export function quantile(values, q) {
  if (values.length === 0) throw new Error("quantile of empty array");
  const sorted = [...values].sort((a, b) => a - b);
  const pos = (sorted.length - 1) * q;
  const lo = Math.floor(pos);
  const hi = Math.min(sorted.length - 1, Math.ceil(pos));
  if (lo === hi) return sorted[lo];
  const frac = pos - lo;
  return sorted[lo] + (sorted[hi] - sorted[lo]) * frac;
}

/** Round to 4 decimal places for stable JSON/Markdown reporting. @param {number} value */
function round4(value) {
  return Math.round(value * 10_000) / 10_000;
}

/** Summarize an array of millisecond samples. @param {number[]} values @returns {SpreadStats} */
export function summarizeMs(values) {
  if (values.length === 0) throw new Error("summarizeMs requires at least one sample");
  const min = quantile(values, 0);
  const p25 = quantile(values, 0.25);
  const median = quantile(values, 0.5);
  const p75 = quantile(values, 0.75);
  const p95 = quantile(values, 0.95);
  const max = quantile(values, 1);
  return {
    n: values.length,
    min: round4(min),
    p25: round4(p25),
    median: round4(median),
    p75: round4(p75),
    iqr: round4(Math.max(0, p75 - p25)),
    p95: round4(p95),
    max: round4(max),
  };
}

/** Build the rotated interleaved journey schedule across `rounds`. @param {number} rounds */
export function buildRoundSchedule(rounds) {
  return Array.from({ length: rounds }, (_, round) => {
    const offset = round % JOURNEYS.length;
    return {
      round,
      order: [...JOURNEYS.slice(offset), ...JOURNEYS.slice(0, offset)],
    };
  });
}

/**
 * Verifies that the staged release desktop binary and all required sidecars exist
 * beside it (matching `.github/workflows/benches.yml:L321-L330`).
 * @param {string} binaryPath
 * @param {NodeJS.Platform} [platform]
 */
export function verifyDesktopReleaseBundle(binaryPath, platform = process.platform) {
  const dir = path.dirname(binaryPath);
  const ext = platform === "win32" ? ".exe" : "";
  /** @type {string[]} */
  const missing = [];
  /** @type {Record<string, string>} */
  const resolved = {};

  for (const name of REQUIRED_DESKTOP_BINARIES) {
    const candidate = name === "waylode" ? binaryPath : path.join(dir, `${name}${ext}`);
    if (!existsSync(candidate)) {
      missing.push(candidate);
      continue;
    }
    const st = statSync(candidate);
    if (!st.isFile()) {
      missing.push(candidate);
      continue;
    }
    resolved[name] = candidate;
  }

  const normalized = binaryPath.replace(/\\/g, "/");
  const isDebugTarget = normalized.includes("/target/debug/");
  return {
    ok: missing.length === 0,
    missing,
    resolved,
    buildProfile: isDebugTarget ? "debug" : "release",
  };
}

/**
 * Prepares an isolated profile directory with explicit 60 Hz default (or optional
 * 120 Hz secondary arm) interface settings so runs never read developer prefs.
 * @param {string} profileRoot
 * @param {60 | 120} refreshHz
 * @param {Record<string, string | undefined>} [baseEnv]
 */
export function prepareIsolatedDesktopProfile(profileRoot, refreshHz = DEFAULT_REFRESH_HZ, baseEnv = process.env) {
  const env = isolatedEnv(profileRoot, baseEnv);
  const highRefresh = refreshHz === 120;
  const prefsDir = path.join(env.XDG_CONFIG_HOME ?? path.join(profileRoot, "config"), "waylode");
  mkdirSync(prefsDir, { recursive: true });
  const prefsPath = path.join(prefsDir, "bench-interface-prefs.json");
  writeFileSync(
    prefsPath,
    JSON.stringify(
      {
        highRefresh,
        refreshHz,
        isolated: true,
      },
      null,
      2,
    ) + "\n",
  );
  return {
    env: {
      ...env,
      WAYLODE_BENCH_REFRESH_HZ: String(refreshHz),
      WAYLODE_BENCH_HIGH_REFRESH: highRefresh ? "1" : "0",
    },
    prefsPath,
    highRefresh,
  };
}

/** Parse macOS `vm_stat` output for cumulative pageins and pageouts. @param {string} text */
export function parseMacOsVmStat(text) {
  const read = (/** @type {string} */ label) => {
    const match = new RegExp(`^${label}:\\s*(\\d+)`, "m").exec(text);
    return match ? Number(match[1]) : null;
  };
  return {
    pageins: read("Pageins"),
    pageouts: read("Pageouts"),
  };
}

/** Parse macOS `sysctl -n vm.swapusage` output into bytes. @param {string} text */
export function parseMacOsSwapUsage(text) {
  const parseField = (/** @type {string} */ name) => {
    const match = new RegExp(`${name}\\s*=\\s*([0-9.]+)([KMGTP])`, "i").exec(text);
    if (!match) return null;
    const value = Number(match[1]);
    const unit = match[2].toUpperCase();
    const scale = { K: 1024, M: 1024 ** 2, G: 1024 ** 3, T: 1024 ** 4, P: 1024 ** 5 }[unit] ?? 1;
    return Math.round(value * scale);
  };
  const total_bytes = parseField("total");
  const used_bytes = parseField("used");
  const used_ratio =
    total_bytes !== null && used_bytes !== null
      ? total_bytes > 0
        ? round4(used_bytes / total_bytes)
        : 0
      : null;
  return { total_bytes, used_bytes, used_ratio };
}

/** Parse Linux `/proc/vmstat` for cumulative swap pageins/pageouts. @param {string} text */
export function parseLinuxVmStat(text) {
  const read = (/** @type {string} */ key) => {
    const match = new RegExp(`^${key}\\s+(\\d+)`, "m").exec(text);
    return match ? Number(match[1]) : null;
  };
  return {
    pageins: read("pswpin"),
    pageouts: read("pswpout"),
  };
}

/** Parse Linux `/proc/meminfo` for swap total/used bytes. @param {string} text */
export function parseLinuxMemInfo(text) {
  const readKiB = (/** @type {string} */ key) => {
    const match = new RegExp(`^${key}:\\s*(\\d+)\\s*kB`, "m").exec(text);
    return match ? Number(match[1]) * 1024 : null;
  };
  const total_bytes = readKiB("SwapTotal");
  const free_bytes = readKiB("SwapFree");
  const used_bytes = total_bytes !== null && free_bytes !== null ? Math.max(0, total_bytes - free_bytes) : null;
  const used_ratio =
    total_bytes !== null && used_bytes !== null
      ? total_bytes > 0
        ? round4(used_bytes / total_bytes)
        : 0
      : null;
  return { total_bytes, used_bytes, used_ratio };
}

/**
 * Captures a host CPU load + swap activity snapshot on macOS or Linux.
 * @returns {HostHealthSnapshot}
 */
export function captureHostHealth() {
  const load = os.loadavg();
  const cpuCount = Math.max(1, os.cpus().length);
  /** @type {HostHealthSnapshot["swap"]} */
  let swap = { pageins: null, pageouts: null, used_bytes: null, total_bytes: null, used_ratio: null };

  if (process.platform === "darwin") {
    const vm = spawnSync("vm_stat", [], { encoding: "utf8", timeout: 5_000 });
    const pages = vm.status === 0 ? parseMacOsVmStat(vm.stdout) : { pageins: null, pageouts: null };
    const su = spawnSync("sysctl", ["-n", "vm.swapusage"], { encoding: "utf8", timeout: 5_000 });
    const usage = su.status === 0 ? parseMacOsSwapUsage(su.stdout) : { total_bytes: null, used_bytes: null, used_ratio: null };
    swap = { ...pages, ...usage };
  } else if (process.platform === "linux") {
    try {
      const vmstat = readFileSync("/proc/vmstat", "utf8");
      const meminfo = readFileSync("/proc/meminfo", "utf8");
      swap = { ...parseLinuxVmStat(vmstat), ...parseLinuxMemInfo(meminfo) };
    } catch {
      // Leave swap fields null if /proc is unavailable.
    }
  }

  return {
    loadavg: [round4(load[0]), round4(load[1]), round4(load[2])],
    cpu_count: cpuCount,
    load_per_core: round4(load[0] / cpuCount),
    swap,
    captured_at: new Date().toISOString(),
  };
}

/**
 * Evaluates pre-run and post-run host health snapshots against idle limits.
 * @param {HostHealthSnapshot} before
 * @param {HostHealthSnapshot | null} after
 * @param {HostHealthThresholds} [thresholds]
 */
export function evaluateHostHealth(before, after, thresholds = {}) {
  const maxLoadPerCore = thresholds.maxLoadPerCore ?? DEFAULT_MAX_LOAD_PER_CORE;
  const maxSwapPages = thresholds.maxSwapPages ?? DEFAULT_MAX_SWAP_PAGES;
  const maxSwapUsedRatio = thresholds.maxSwapUsedRatio ?? DEFAULT_MAX_SWAP_USED_RATIO;

  /** @type {string[]} */
  const reasons = [];

  if (before.load_per_core > maxLoadPerCore) {
    reasons.push(
      `pre-run CPU load ${before.loadavg[0].toFixed(2)} on ${before.cpu_count} cores (${before.load_per_core.toFixed(2)}/core) exceeds limit ${maxLoadPerCore.toFixed(2)}/core`,
    );
  }
  if (before.swap.used_ratio !== null && before.swap.used_ratio > maxSwapUsedRatio) {
    reasons.push(
      `pre-run swap utilization ${(before.swap.used_ratio * 100).toFixed(1)}% exceeds limit ${(maxSwapUsedRatio * 100).toFixed(1)}%`,
    );
  }

  let deltaPageins = null;
  let deltaPageouts = null;
  let totalSwapDelta = null;

  if (after) {
    if (after.load_per_core > maxLoadPerCore) {
      reasons.push(
        `post-run CPU load ${after.loadavg[0].toFixed(2)} on ${after.cpu_count} cores (${after.load_per_core.toFixed(2)}/core) exceeds limit ${maxLoadPerCore.toFixed(2)}/core`,
      );
    }
    if (after.swap.used_ratio !== null && after.swap.used_ratio > maxSwapUsedRatio) {
      reasons.push(
        `post-run swap utilization ${(after.swap.used_ratio * 100).toFixed(1)}% exceeds limit ${(maxSwapUsedRatio * 100).toFixed(1)}%`,
      );
    }
    if (before.swap.pageins !== null && after.swap.pageins !== null) {
      deltaPageins = Math.max(0, after.swap.pageins - before.swap.pageins);
    }
    if (before.swap.pageouts !== null && after.swap.pageouts !== null) {
      deltaPageouts = Math.max(0, after.swap.pageouts - before.swap.pageouts);
    }
    if (deltaPageins !== null || deltaPageouts !== null) {
      totalSwapDelta = (deltaPageins ?? 0) + (deltaPageouts ?? 0);
      if (totalSwapDelta > maxSwapPages) {
        reasons.push(
          `swap activity during run was ${totalSwapDelta} pages (in=${deltaPageins ?? 0}, out=${deltaPageouts ?? 0}), exceeding limit ${maxSwapPages}`,
        );
      }
    }
  }

  return {
    ok: reasons.length === 0,
    reasons,
    swap_delta: {
      pageins: deltaPageins,
      pageouts: deltaPageouts,
      total: totalSwapDelta,
    },
  };
}

/**
 * Checks whether empty-page control frames kept display rhythm (matching `busyFrames`
 * in `scripts/terminal-engines-bench.mjs`).
 * @param {number[]} controlFrameMs
 * @param {number} [maxLateFrames]
 */
export function evaluateControlFrames(controlFrameMs, maxLateFrames = DEFAULT_MAX_LATE_FRAMES) {
  if (!Array.isArray(controlFrameMs) || controlFrameMs.length === 0) {
    return {
      ok: false,
      total: 0,
      late: 0,
      late_ratio: 1,
      median_ms: null,
      reason: "no control frames were measured",
    };
  }
  const medianMs = quantile(controlFrameMs, 0.5);
  const late = controlFrameMs.filter((ms) => ms > medianMs * 1.5).length;
  const lateRatio = late / controlFrameMs.length;
  const ok = lateRatio <= maxLateFrames;
  return {
    ok,
    total: controlFrameMs.length,
    late,
    late_ratio: round4(lateRatio),
    median_ms: round4(medianMs),
    reason: ok
      ? null
      : `${late} of ${controlFrameMs.length} control frames (${(lateRatio * 100).toFixed(1)}%) exceeded 1.5x median (${medianMs.toFixed(1)} ms); limit is ${(maxLateFrames * 100).toFixed(1)}%`,
  };
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  const opts = {
    binary: defaultWaylodeBinary(),
    build: false,
    rounds: DEFAULT_ROUNDS,
    refresh: /** @type {60 | 120} */ (DEFAULT_REFRESH_HZ),
    mode: /** @type {"auto" | "desktop" | "harness"} */ ("auto"),
    engine: /** @type {"auto" | "webkit" | "chrome"} */ ("auto"),
    captureBox: /** @type {string | null} */ (null),
    keys: DEFAULT_KEYS_PER_ROUND,
    lines: DEFAULT_STREAM_LINES,
    controlFrames: DEFAULT_CONTROL_FRAMES,
    maxLoadPerCore: DEFAULT_MAX_LOAD_PER_CORE,
    maxSwapPages: DEFAULT_MAX_SWAP_PAGES,
    maxSwapUsedRatio: DEFAULT_MAX_SWAP_USED_RATIO,
    maxLateFrames: DEFAULT_MAX_LATE_FRAMES,
    allowSoftware: false,
    smoke: false,
    json: /** @type {string | null} */ (null),
    markdown: /** @type {string | null} */ (null),
    compare: /** @type {string | null} */ (null),
    writeBaseline: /** @type {string | null} */ (null),
    help: false,
  };

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const next = () => {
      const value = argv[(i += 1)];
      if (value === undefined) throw new Error(`${arg} requires a value`);
      return value;
    };
    if (arg === "--help" || arg === "-h") opts.help = true;
    else if (arg === "--binary") opts.binary = path.resolve(next());
    else if (arg === "--build") opts.build = true;
    else if (arg === "--rounds") opts.rounds = Number(next());
    else if (arg === "--refresh") opts.refresh = /** @type {60 | 120} */ (Number(next()));
    else if (arg === "--mode") opts.mode = /** @type {"auto" | "desktop" | "harness"} */ (next());
    else if (arg === "--engine") opts.engine = /** @type {"auto" | "webkit" | "chrome"} */ (next());
    else if (arg === "--capture-box") opts.captureBox = next();
    else if (arg === "--keys") opts.keys = Number(next());
    else if (arg === "--lines") opts.lines = Number(next());
    else if (arg === "--control-frames") opts.controlFrames = Number(next());
    else if (arg === "--max-load-per-core") opts.maxLoadPerCore = Number(next());
    else if (arg === "--max-swap-pages") opts.maxSwapPages = Number(next());
    else if (arg === "--max-swap-used-ratio") opts.maxSwapUsedRatio = Number(next());
    else if (arg === "--max-late-frames") opts.maxLateFrames = Number(next());
    else if (arg === "--allow-software") opts.allowSoftware = true;
    else if (arg === "--smoke") {
      opts.smoke = true;
      opts.rounds = Math.min(opts.rounds, 3);
    } else if (arg === "--json") opts.json = path.resolve(next());
    else if (arg === "--markdown") opts.markdown = path.resolve(next());
    else if (arg === "--compare") opts.compare = path.resolve(next());
    else if (arg === "--write-baseline") opts.writeBaseline = path.resolve(next());
    else throw new Error(`unknown argument: ${arg}`);
  }

  if (!Number.isInteger(opts.rounds) || opts.rounds < 1) {
    throw new Error(`--rounds must be a positive integer (got ${opts.rounds})`);
  }
  if (opts.refresh !== 60 && opts.refresh !== 120) {
    throw new Error(`--refresh must be 60 or 120 (got ${opts.refresh})`);
  }
  if (!["auto", "desktop", "harness"].includes(opts.mode)) {
    throw new Error(`--mode must be auto, desktop, or harness (got ${opts.mode})`);
  }
  if (!["auto", "webkit", "chrome"].includes(opts.engine)) {
    throw new Error(`--engine must be auto, webkit, or chrome (got ${opts.engine})`);
  }
  if (!Number.isInteger(opts.keys) || opts.keys < 1) {
    throw new Error(`--keys must be a positive integer (got ${opts.keys})`);
  }
  if (!Number.isFinite(opts.maxLoadPerCore) || opts.maxLoadPerCore <= 0) {
    throw new Error(`--max-load-per-core must be > 0 (got ${opts.maxLoadPerCore})`);
  }
  if (!Number.isFinite(opts.maxSwapPages) || opts.maxSwapPages < 0) {
    throw new Error(`--max-swap-pages must be >= 0 (got ${opts.maxSwapPages})`);
  }
  if (!Number.isFinite(opts.maxSwapUsedRatio) || opts.maxSwapUsedRatio <= 0 || opts.maxSwapUsedRatio > 1) {
    throw new Error(`--max-swap-used-ratio must be in (0, 1] (got ${opts.maxSwapUsedRatio})`);
  }
  if (!Number.isFinite(opts.maxLateFrames) || opts.maxLateFrames < 0 || opts.maxLateFrames > 1) {
    throw new Error(`--max-late-frames must be in [0, 1] (got ${opts.maxLateFrames})`);
  }
  return opts;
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

/** Convert ms summary into a schema-1 row compatible with `scripts/bench-compare.mjs`. @param {SpreadStats} stats */
function schemaRowFromMs(stats, counters = {}) {
  const toNs = (/** @type {number} */ ms) => Math.round(ms * 1_000_000);
  const min_ns = toNs(stats.min);
  const p50_ns = toNs(stats.median);
  const p95_ns = toNs(stats.p95);
  const max_ns = toNs(stats.max);
  return {
    n: stats.n,
    min_ns,
    p50_ns,
    p95_ns,
    max_ns,
    spread_ns: Math.max(0, p95_ns - min_ns),
    iqr_ns: toNs(stats.iqr),
    time_gated: false,
    counters,
    metrics: {
      median_ms: stats.median,
      p95_ms: stats.p95,
      iqr_ms: stats.iqr,
    },
    metric_ranges: {},
  };
}

/**
 * Builds the structured JSON report for an end-to-end terminal release capture run.
 * @param {{
 *   roundsData: Array<{
 *     round: number,
 *     order: string[],
 *     control_frame_ms: number[],
 *     ttft_ms: number,
 *     echo_idle_ms: number[],
 *     echo_streaming_ms: number[],
 *     reconnect_local_ms: number,
 *     scanout_echo_idle_ms?: number[],
 *   }>,
 *   refreshHz: 60 | 120,
 *   buildProfile: string,
 *   captureMode: string,
 *   binary: string | null,
 *   desktopBootMs?: number | null,
 *   smoke: boolean,
 *   wallSeconds: number,
 *   hostHealth: {
 *     passed: boolean,
 *     thresholds: HostHealthThresholds,
 *     start: HostHealthSnapshot,
 *     end: HostHealthSnapshot,
 *     swap_delta: { pageins: number | null, pageouts: number | null, total: number | null },
 *     control_frames: ReturnType<typeof evaluateControlFrames>,
 *   },
 *   runnerClassOverride?: string,
 *   osOverride?: string,
 *   archOverride?: string,
 * }} data
 */
export function buildTerminalE2eReport(data) {
  const arch = data.archOverride ?? (process.arch === "x64" ? "x86_64" : process.arch === "arm64" ? "aarch64" : process.arch);
  const plat = data.osOverride ?? (process.platform === "darwin" ? "macos" : process.platform);
  const rc = data.runnerClassOverride ?? runnerClass();

  const perRound = data.roundsData.map((row) => {
    const echoIdleSummary = summarizeMs(row.echo_idle_ms);
    const echoStreamingSummary = summarizeMs(row.echo_streaming_ms);
    const controlSummary = evaluateControlFrames(row.control_frame_ms, data.hostHealth.thresholds.maxLateFrames);
    return {
      round: row.round,
      order: row.order,
      ttft_ms: round4(row.ttft_ms),
      echo_idle_median_ms: echoIdleSummary.median,
      echo_idle_p95_ms: echoIdleSummary.p95,
      echo_idle_samples_ms: row.echo_idle_ms.map(round4),
      echo_streaming_median_ms: echoStreamingSummary.median,
      echo_streaming_p95_ms: echoStreamingSummary.p95,
      echo_streaming_samples_ms: row.echo_streaming_ms.map(round4),
      reconnect_local_ms: round4(row.reconnect_local_ms),
      control_frame_median_ms: controlSummary.median_ms,
      control_frame_late_ratio: controlSummary.late_ratio,
      ...(row.scanout_echo_idle_ms?.length
        ? { scanout_echo_idle_samples_ms: row.scanout_echo_idle_ms.map(round4) }
        : {}),
    };
  });

  const ttftSummary = summarizeMs(perRound.map((r) => r.ttft_ms));
  const echoIdleAll = data.roundsData.flatMap((r) => r.echo_idle_ms);
  const echoIdleRoundMedians = perRound.map((r) => r.echo_idle_median_ms);
  const echoIdleSummary = summarizeMs(echoIdleAll);
  const echoStreamingAll = data.roundsData.flatMap((r) => r.echo_streaming_ms);
  const echoStreamingRoundMedians = perRound.map((r) => r.echo_streaming_median_ms);
  const echoStreamingSummary = summarizeMs(echoStreamingAll);
  const reconnectSummary = summarizeMs(perRound.map((r) => r.reconnect_local_ms));
  const allControlFrames = data.roundsData.flatMap((r) => r.control_frame_ms);
  const controlSummary = summarizeMs(allControlFrames);

  const scanoutSamples = data.roundsData.flatMap((r) => r.scanout_echo_idle_ms ?? []);
  const scanoutSummary = scanoutSamples.length > 0 ? summarizeMs(scanoutSamples) : null;

  return {
    schema: 1,
    bench: "terminal_e2e_release",
    generated_at: new Date().toISOString(),
    commit: gitHead(),
    dirty: gitDirty(),
    os: plat,
    arch,
    cpu_count: os.cpus().length,
    cpu_model: os.cpus()[0]?.model ?? "unknown",
    runner_class: rc,
    build_profile: data.buildProfile,
    refresh_hz: data.refreshHz,
    high_refresh_enabled: data.refreshHz === 120,
    capture_mode: data.captureMode,
    interleaved: true,
    rounds: perRound.length,
    smoke: data.smoke,
    wall_seconds: round4(data.wallSeconds),
    desktop_boot_ms: data.desktopBootMs ?? null,
    methodology: {
      interleaved_rounds: true,
      refresh_hz: data.refreshHz,
      high_refresh_enabled: data.refreshHz === 120,
      build_profile: data.buildProfile,
      capture_mode: data.captureMode,
      binary: data.binary ? path.basename(data.binary) : null,
      journeys: [...JOURNEYS],
    },
    host: {
      start: { load: { status: "value", value: data.hostHealth.start.loadavg } },
      end: { load: { status: "value", value: data.hostHealth.end.loadavg } },
    },
    host_health: data.hostHealth,
    summary: {
      ttft_ms: ttftSummary,
      echo_idle_ms: echoIdleSummary,
      echo_idle_round_median_ms: summarizeMs(echoIdleRoundMedians),
      echo_streaming_ms: echoStreamingSummary,
      echo_streaming_round_median_ms: summarizeMs(echoStreamingRoundMedians),
      reconnect_local_ms: reconnectSummary,
      control_frame_ms: controlSummary,
      ...(scanoutSummary ? { scanout_echo_idle_ms: scanoutSummary } : {}),
    },
    rounds_data: perRound,
    rows: {
      "ttft after terminal open": schemaRowFromMs(ttftSummary, { rounds: perRound.length }),
      "key-to-screen echo (idle)": schemaRowFromMs(echoIdleSummary, { samples: echoIdleAll.length }),
      "key-to-screen echo (streaming)": schemaRowFromMs(echoStreamingSummary, { samples: echoStreamingAll.length }),
      "local session reconnect after worker reset": schemaRowFromMs(reconnectSummary, { rounds: perRound.length }),
    },
    notes: [
      `terminal_e2e_release (${data.captureMode}, ${data.buildProfile}, ${data.refreshHz} Hz): ${perRound.length} interleaved rounds; TTFT median=${ttftSummary.median}ms, echo idle median=${echoIdleSummary.median}ms (p95=${echoIdleSummary.p95}ms), echo streaming median=${echoStreamingSummary.median}ms (p95=${echoStreamingSummary.p95}ms), local reconnect median=${reconnectSummary.median}ms.`,
    ],
  };
}

/**
 * Checks whether a report is eligible to be written as a committed baseline.
 * @param {any} report
 * @param {{ smoke?: boolean, minRounds?: number }} [options]
 */
export function canWriteBaseline(report, options = {}) {
  const minRounds = options.smoke ? 1 : (options.minRounds ?? DEFAULT_ROUNDS);
  /** @type {string[]} */
  const reasons = [];
  if (!report?.host_health?.passed) reasons.push("host health checks did not pass");
  if ((report?.rounds ?? 0) < minRounds) reasons.push(`only ${report?.rounds ?? 0} rounds recorded (minimum ${minRounds})`);
  if (report?.build_profile !== "release") reasons.push(`build_profile is ${report?.build_profile}, expected release`);
  return { ok: reasons.length === 0, reasons };
}

/**
 * Compares a current E2E terminal report against a committed baseline JSON.
 * @param {any} current
 * @param {any} baseline
 */
export function compareTerminalE2eReports(current, baseline) {
  const metrics = [
    { key: "ttft_ms", label: "Time to first token (TTFT)" },
    { key: "echo_idle_ms", label: "Key-to-screen echo (idle)" },
    { key: "echo_streaming_ms", label: "Key-to-screen echo (streaming)" },
    { key: "reconnect_local_ms", label: "Local session reconnect (worker reset)" },
  ];

  return {
    baseline_runner_class: baseline?.runner_class ?? "unknown",
    current_runner_class: current?.runner_class ?? "unknown",
    runner_class_match: baseline?.runner_class === current?.runner_class,
    rows: metrics.map(({ key, label }) => {
      const cur = current?.summary?.[key];
      const base = baseline?.summary?.[key];
      const deltaMedian = cur && base ? round4(cur.median - base.median) : null;
      const pctMedian = cur && base && base.median > 0 ? round4(((cur.median - base.median) / base.median) * 100) : null;
      const deltaP95 = cur && base ? round4(cur.p95 - base.p95) : null;
      return {
        key,
        label,
        baseline_median_ms: base?.median ?? null,
        current_median_ms: cur?.median ?? null,
        delta_median_ms: deltaMedian,
        pct_median: pctMedian,
        baseline_p95_ms: base?.p95 ?? null,
        current_p95_ms: cur?.p95 ?? null,
        delta_p95_ms: deltaP95,
      };
    }),
  };
}

/**
 * Renders a Markdown report (and optional baseline comparison) for `docs/perf-data/`.
 * @param {any} report
 * @param {ReturnType<typeof compareTerminalE2eReports> | null} [comparison]
 */
export function renderTerminalE2eMarkdown(report, comparison = null) {
  const fmt = (/** @type {unknown} */ v) => (typeof v === "number" && Number.isFinite(v) ? v.toFixed(2) : "n/a");
  const lines = [
    `# Waylode Terminal End-to-End Release Baseline (${report.refresh_hz} Hz)`,
    "",
    `- **Runner class**: \`${report.runner_class}\` (\`${report.os}/${report.arch}\`, ${report.cpu_count} CPUs, ${report.cpu_model})`,
    `- **Build profile**: \`${report.build_profile}\` · **Refresh arm**: \`${report.refresh_hz} Hz\` (\`highRefresh=${report.high_refresh_enabled}\`)`,
    `- **Capture mode**: \`${report.capture_mode}\` · **Interleaved rounds**: \`N=${report.rounds}\``,
    `- **Commit**: \`${(report.commit ?? "unknown").slice(0, 12)}\` (dirty: \`${report.dirty}\`) · **Captured at**: \`${report.generated_at}\``,
    `- **Host health gate**: \`${report.host_health.passed ? "PASS" : "FAIL"}\` — load/core start \`${report.host_health.start.load_per_core}\`, end \`${report.host_health.end.load_per_core}\` (limit \`<= ${report.host_health.thresholds.maxLoadPerCore}\`), swap delta \`${report.host_health.swap_delta.total ?? "n/a"}\` pages (limit \`<= ${report.host_health.thresholds.maxSwapPages}\`), control late frames \`${(report.host_health.control_frames.late_ratio * 100).toFixed(2)}%\` (limit \`<= ${(report.host_health.thresholds.maxLateFrames * 100).toFixed(1)}%\`)`,
  ];

  if (report.desktop_boot_ms !== null && report.desktop_boot_ms !== undefined) {
    lines.push(`- **Release desktop binary boot (` + "`WAYLODE_STARTUP_READY_FILE`" + `)**: \`${fmt(report.desktop_boot_ms)} ms\``);
  }

  lines.push(
    "",
    "## Aggregated Summary (ms, lower is better)",
    "",
    "| Journey | Samples | min | p25 | median | p75 | IQR | p95 | max |",
    "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
  );

  const summaryRows = [
    ["Time to first token (TTFT)", report.summary.ttft_ms],
    ["Key-to-screen echo (idle)", report.summary.echo_idle_ms],
    ["Key-to-screen echo (streaming)", report.summary.echo_streaming_ms],
    ["Local session reconnect (worker reset)", report.summary.reconnect_local_ms],
    ["Control frame interval", report.summary.control_frame_ms],
  ];
  if (report.summary.scanout_echo_idle_ms) {
    summaryRows.push(["ScreenCaptureKit scanout echo (idle)", report.summary.scanout_echo_idle_ms]);
  }
  for (const [label, s] of summaryRows) {
    lines.push(
      `| ${label} | ${s.n} | ${fmt(s.min)} | ${fmt(s.p25)} | **${fmt(s.median)}** | ${fmt(s.p75)} | ${fmt(s.iqr)} | ${fmt(s.p95)} | ${fmt(s.max)} |`,
    );
  }

  if (comparison) {
    lines.push(
      "",
      `## Comparison Against Committed Baseline (\`${comparison.baseline_runner_class}\`${comparison.runner_class_match ? "" : " — cross-runner advisory only"})`,
      "",
      "| Journey | Baseline median (ms) | Current median (ms) | Delta (ms) | Delta (%) | Baseline p95 (ms) | Current p95 (ms) |",
      "| --- | ---: | ---: | ---: | ---: | ---: | ---: |",
    );
    for (const row of comparison.rows) {
      const sign = row.delta_median_ms !== null && row.delta_median_ms > 0 ? "+" : "";
      const pct = row.pct_median !== null ? `${sign}${row.pct_median.toFixed(1)}%` : "n/a";
      lines.push(
        `| ${row.label} | ${fmt(row.baseline_median_ms)} | ${fmt(row.current_median_ms)} | ${row.delta_median_ms !== null ? `${sign}${fmt(row.delta_median_ms)}` : "n/a"} | ${pct} | ${fmt(row.baseline_p95_ms)} | ${fmt(row.current_p95_ms)} |`,
      );
    }
  }

  lines.push(
    "",
    "## Per-Round Measurements",
    "",
    "| Round | Order | TTFT (ms) | Echo idle p50 (ms) | Echo idle p95 (ms) | Echo stream p50 (ms) | Echo stream p95 (ms) | Reconnect (ms) | Control p50 (ms) | Late frames |",
    "| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
  );
  for (const r of report.rounds_data) {
    lines.push(
      `| ${r.round + 1} | \`${r.order.join(" -> ")}\` | ${fmt(r.ttft_ms)} | ${fmt(r.echo_idle_median_ms)} | ${fmt(r.echo_idle_p95_ms)} | ${fmt(r.echo_streaming_median_ms)} | ${fmt(r.echo_streaming_p95_ms)} | ${fmt(r.reconnect_local_ms)} | ${fmt(r.control_frame_median_ms)} | ${(r.control_frame_late_ratio * 100).toFixed(1)}% |`,
    );
  }
  lines.push("");
  return lines.join("\n");
}

/**
 * Builds the release desktop binary and its sidecars (matching `benches.yml:L321-L324`).
 */
function buildReleaseDesktopBinaries() {
  const args = ["build", "--release", "--manifest-path", "src-tauri/Cargo.toml", "--locked"];
  for (const bin of REQUIRED_DESKTOP_BINARIES) args.push("--bin", bin);
  const res = spawnSync("cargo", args, { cwd: REPO_ROOT, stdio: "inherit" });
  if (res.error) throw res.error;
  if (res.status !== 0) throw new Error(`cargo build --release failed with exit code ${res.status}`);
}

/**
 * Boots the release desktop binary once in an isolated 60 Hz (or 120 Hz) profile,
 * waiting for `WAYLODE_STARTUP_READY_FILE`, and optionally runs ScreenCaptureKit
 * `--keys` capture via `scripts/terminal-motion-bench.swift` if `--capture-box` is set.
 * @param {string} binary
 * @param {60 | 120} refreshHz
 * @param {string | null} captureBox
 * @param {number} keysPerRound
 */
async function probeReleaseDesktopApp(binary, refreshHz, captureBox, keysPerRound) {
  const profileRoot = mkdtempSync(path.join(os.tmpdir(), "waylode-e2e-desktop-"));
  const readyFile = path.join(profileRoot, "ready.json");
  const { env } = prepareIsolatedDesktopProfile(profileRoot, refreshHz, process.env);
  const childEnv = { ...env, WAYLODE_STARTUP_READY_FILE: readyFile };

  const start = process.hrtime.bigint();
  const child = spawn(binary, [], { env: childEnv, stdio: "ignore" });
  /** @type {number[]} */
  const scanoutEchoMs = [];
  try {
    const deadline = Date.now() + 25_000;
    let bootMs = null;
    while (Date.now() < deadline) {
      if (existsSync(readyFile)) {
        bootMs = Number(process.hrtime.bigint() - start) / 1e6;
        break;
      }
      if (child.exitCode !== null) {
        throw new Error(`release desktop binary exited early (${child.exitCode}) before WAYLODE_STARTUP_READY_FILE`);
      }
      await new Promise((r) => setTimeout(r, 20));
    }
    if (bootMs === null) {
      throw new Error("timed out waiting 25s for release desktop binary WAYLODE_STARTUP_READY_FILE");
    }

    if (captureBox && process.platform === "darwin" && child.pid) {
      const swiftScript = path.join(REPO_ROOT, "scripts", "terminal-motion-bench.swift");
      const res = spawnSync("swift", [swiftScript, String(child.pid), captureBox, String(keysPerRound), "120", "--keys"], {
        encoding: "utf8",
        timeout: 60_000,
      });
      if (res.status === 0) {
        for (const line of res.stdout.split("\n")) {
          if (!line.trim().startsWith("{")) continue;
          try {
            const parsed = JSON.parse(line);
            if (typeof parsed.ms === "number" && Number.isFinite(parsed.ms)) scanoutEchoMs.push(parsed.ms);
          } catch {
            // Ignore malformed stdout lines.
          }
        }
      }
    }

    return { desktopBootMs: round4(bootMs), scanoutEchoMs };
  } finally {
    if (child.exitCode === null) {
      child.kill("SIGTERM");
      await new Promise((r) => setTimeout(r, 300));
      if (child.exitCode === null) child.kill("SIGKILL");
    }
    rmSync(profileRoot, { recursive: true, force: true });
  }
}

function usageText() {
  return [
    "Usage: node scripts/bench-terminal-e2e.mjs [options]",
    "",
    "Options:",
    "  --binary <path>               Release waylode binary (default: src-tauri/target/release/waylode)",
    "  --build                       Build release desktop binary + sidecars before running",
    "  --rounds <N>                  Interleaved rounds (default: 7; --smoke caps at 3)",
    "  --refresh <60|120>            Interface refresh arm in Hz (default: 60)",
    "  --mode <auto|desktop|harness> Capture mode (default: auto; desktop requires macOS)",
    "  --engine <auto|webkit|chrome> WebView/browser engine for harness page (default: auto)",
    "  --capture-box <l,t,w,h>       Optional macOS ScreenCaptureKit box for pixel-level --keys echo",
    "  --keys <N>                    Echo key samples per round per load state (default: 15)",
    "  --lines <N>                   Streaming lines per 16 ms tick (default: 40)",
    "  --control-frames <N>          Control frames sampled per round (default: 60)",
    "  --max-load-per-core <num>     Max 1-min load per core (default: 0.6)",
    "  --max-swap-pages <num>        Max swap pagein+pageout delta during run (default: 100)",
    "  --max-swap-used-ratio <num>   Max swap usage ratio (default: 0.75)",
    "  --max-late-frames <num>       Max fraction of late control frames (default: 0.02)",
    "  --allow-software              Allow software WebGL fallback in headless environments",
    "  --json <path>                 Write structured JSON report",
    "  --markdown <path>             Write Markdown summary report",
    "  --compare <baseline.json>     Compare run against a committed baseline JSON",
    "  --write-baseline <path>       Write committed baseline JSON (refused if host health fails)",
    "  --smoke                       Quick local verification (caps rounds at 3)",
    "  -h, --help                    Show this help message",
  ].join("\n");
}

async function main() {
  const opts = parseArgs(process.argv.slice(2));
  if (opts.help) {
    console.log(usageText());
    return;
  }

  const effectiveMode = opts.mode === "auto" ? (process.platform === "darwin" ? "desktop" : "unsupported") : opts.mode;
  if (effectiveMode === "unsupported" || (effectiveMode === "desktop" && process.platform !== "darwin")) {
    console.error(
      "Refused: release desktop capture mode requires macOS Apple Silicon (dedicated-macos-aarch64). Cross-platform Linux desktop screen-capture parity is out of scope; pass --mode harness for local browser-engine verification.",
    );
    process.exitCode = 2;
    return;
  }

  const thresholds = {
    maxLoadPerCore: opts.maxLoadPerCore,
    maxSwapPages: opts.maxSwapPages,
    maxSwapUsedRatio: opts.maxSwapUsedRatio,
    maxLateFrames: opts.maxLateFrames,
  };

  // Pre-run host health gate (fail closed before launching or touching baselines).
  const healthStart = captureHostHealth();
  const preCheck = evaluateHostHealth(healthStart, null, thresholds);
  if (!preCheck.ok) {
    console.error(`Host health gate failed (pre-run): ${preCheck.reasons.join("; ")}. Baseline not updated.`);
    process.exitCode = 2;
    return;
  }

  let buildProfile = "release";
  let desktopBootMs = null;
  /** @type {number[]} */
  let scanoutEchoMs = [];

  if (effectiveMode === "desktop") {
    if (opts.build) buildReleaseDesktopBinaries();
    const bundle = verifyDesktopReleaseBundle(opts.binary);
    if (!bundle.ok) {
      console.error(`Release desktop bundle incomplete: missing ${bundle.missing.join(", ")}`);
      process.exitCode = 2;
      return;
    }
    buildProfile = bundle.buildProfile;
    if (buildProfile !== "release") {
      console.error(`Refused: binary ${opts.binary} appears to be a debug build; release build required.`);
      process.exitCode = 2;
      return;
    }
    const probe = await probeReleaseDesktopApp(opts.binary, opts.refresh, opts.captureBox, opts.keys);
    desktopBootMs = probe.desktopBootMs;
    scanoutEchoMs = probe.scanoutEchoMs;
  }

  const engine = opts.engine === "auto" ? (process.platform === "darwin" ? "webkit" : "chrome") : opts.engine;
  const startedWall = performance.now();
  const query = `rounds=${opts.rounds}&keys=${opts.keys}&lines=${opts.lines}&controlFrames=${opts.controlFrames}${opts.allowSoftware ? "&software=1" : ""}`;
  const chromeArgs = opts.allowSoftware
    ? ["--use-gl=angle", "--use-angle=swiftshader-webgl", "--enable-webgl", "--ignore-gpu-blocklist"]
    : [];

  const { results, errors, rows } = await runHarnessPage({
    engine,
    page: "/harness/terminal-e2e-capture.html",
    query,
    deadlineSeconds: 120 + opts.rounds * 60,
    chromeArgs,
  });

  const failedChecks = results.filter((check) => !check.pass).map((check) => check.name);
  if (failedChecks.length > 0 || errors.length > 0) {
    throw new Error(`terminal-e2e-capture harness failed: ${[...failedChecks, ...errors].join("; ")}`);
  }

  const wallSeconds = (performance.now() - startedWall) / 1000;
  const healthEnd = captureHostHealth();
  const postCheck = evaluateHostHealth(healthStart, healthEnd, thresholds);
  const allControlFrames = rows.flatMap((row) => row.control_frame_ms ?? []);
  const controlCheck = evaluateControlFrames(allControlFrames, opts.maxLateFrames);

  const healthViolations = [...postCheck.reasons];
  if (!controlCheck.ok && controlCheck.reason) healthViolations.push(controlCheck.reason);

  if (healthViolations.length > 0) {
    console.error(`Host health gate failed (post-run): ${healthViolations.join("; ")}. Baseline not updated.`);
    process.exitCode = 2;
    return;
  }

  if (scanoutEchoMs.length > 0 && rows.length > 0) {
    rows[0].scanout_echo_idle_ms = scanoutEchoMs;
  }

  const captureMode = effectiveMode === "desktop" ? `desktop-${engine}` : `harness-${engine}`;
  const report = buildTerminalE2eReport({
    roundsData: rows,
    refreshHz: opts.refresh,
    buildProfile,
    captureMode,
    binary: effectiveMode === "desktop" ? opts.binary : null,
    desktopBootMs,
    smoke: opts.smoke,
    wallSeconds,
    hostHealth: {
      passed: true,
      thresholds,
      start: healthStart,
      end: healthEnd,
      swap_delta: postCheck.swap_delta,
      control_frames: controlCheck,
    },
  });

  let comparison = null;
  if (opts.compare && existsSync(opts.compare)) {
    const baseline = JSON.parse(readFileSync(opts.compare, "utf8"));
    comparison = compareTerminalE2eReports(report, baseline);
  }

  if (opts.writeBaseline) {
    const eligibility = canWriteBaseline(report, { smoke: opts.smoke });
    if (!eligibility.ok) {
      console.error(`Refused to write baseline: ${eligibility.reasons.join("; ")}`);
      process.exitCode = 2;
      return;
    }
    mkdirSync(path.dirname(opts.writeBaseline), { recursive: true });
    writeFileSync(opts.writeBaseline, JSON.stringify(report, null, 2) + "\n");
  }

  if (opts.json) {
    mkdirSync(path.dirname(opts.json), { recursive: true });
    writeFileSync(opts.json, JSON.stringify(report, null, 2) + "\n");
  }

  const markdown = renderTerminalE2eMarkdown(report, comparison);
  if (opts.markdown) {
    mkdirSync(path.dirname(opts.markdown), { recursive: true });
    writeFileSync(opts.markdown, markdown);
  }

  console.log(markdown);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().catch((error) => {
    console.error(error instanceof Error ? error.message : String(error));
    process.exitCode = 1;
  });
}
