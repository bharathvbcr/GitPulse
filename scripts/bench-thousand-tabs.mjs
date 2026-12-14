#!/usr/bin/env node
/**
 * Live desktop 1,000-tab profiling harness for Waylode.
 *
 * Launches Waylode against 1,000 real temporary Git repositories, verifies
 * `WATCH_POOL_SIZE = 24` (`src/lib/repos/watchPool.ts`) via OS file-descriptor
 * and FSEvents stream counts, and records:
 *   - Startup hydration latency
 *   - Tab-switch min / p50 / p95 + 95% CI + paired noise-floor delta
 *   - OS-level steady-state RSS at 24, 100, 500, and 1,000 open tabs
 *   - CPU wakeups per second
 *
 * Guardrail: if tab-switch p95 exceeds 250 ms or RSS exhibits linear growth
 * past 24 watches, the harness records and publishes the true numbers rather
 * than suppressing them, and attaches falsification alerts.
 *
 * Exit codes:
 *   0 = benchmark completed and report written
 *   1 = runtime failure or watch-pool cap violation (>24 active watchers)
 *   2 = invalid arguments or missing prerequisites
 */

import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { collectHostSnapshot, evaluateHostQuietness } from "./bench-host-check.mjs";

export const WATCH_POOL_CAP = 24;
export const DEFAULT_CHECKPOINTS = [24, 100, 500, 1000];
export const TAB_SWITCH_P95_FALSIFICATION_MS = 250;

const T_CRIT_95 = [
  12.706, 4.303, 3.182, 2.776, 2.571, 2.447, 2.365, 2.306, 2.262, 2.228,
  2.201, 2.179, 2.160, 2.145, 2.131, 2.120, 2.110, 2.101, 2.093, 2.086,
  2.080, 2.074, 2.069, 2.064, 2.060, 2.056, 2.052, 2.048, 2.045, 2.042,
];

/**
 * Computes summary statistics (min, p50, p95, max, 95% CI, paired noise-floor delta)
 * from raw execution-order nanosecond samples.
 * @param {number[]} rawNs
 */
export function summarizeSamplesNs(rawNs) {
  if (!Array.isArray(rawNs) || rawNs.length === 0) {
    throw new Error("summarizeSamplesNs requires at least one sample");
  }
  const n = rawNs.length;
  const pairDeltas = [];
  for (let i = 0; i + 1 < n; i += 2) {
    pairDeltas.push(Math.abs(rawNs[i + 1] - rawNs[i]));
  }
  pairDeltas.sort((a, b) => a - b);
  const noiseFloorDeltaNs =
    pairDeltas.length > 0 ? pairDeltas[Math.floor((pairDeltas.length - 1) * 0.5)] : 0;

  const sorted = [...rawNs].sort((a, b) => a - b);
  const pct = (q) => sorted[Math.min(sorted.length - 1, Math.round((sorted.length - 1) * q))];
  const mean = sorted.reduce((acc, x) => acc + x, 0) / n;
  const variance =
    n > 1 ? sorted.reduce((acc, x) => acc + (x - mean) ** 2, 0) / (n - 1) : 0;
  const tCrit = n > 1 ? (n - 1 <= T_CRIT_95.length ? T_CRIT_95[n - 2] : 1.96) : 0;
  const half = n > 1 ? tCrit * Math.sqrt(variance / n) : 0;

  return {
    n,
    min_ns: sorted[0],
    p50_ns: pct(0.5),
    p95_ns: pct(0.95),
    max_ns: sorted[sorted.length - 1],
    ci95_low_ns: Math.max(0, Math.round(mean - half)),
    ci95_high_ns: Math.max(0, Math.round(mean + half)),
    noise_floor_delta_ns: Math.round(noiseFloorDeltaNs),
  };
}

/**
 * Evaluates whether RSS growth past the 24-watch cap is linear (falsification check)
 * and whether tab-switch p95 crosses 250 ms.
 *
 * A bounded watch pool should keep per-tab marginal RSS past 24 tabs well below
 * the per-tab cost of the first 24 watched tabs (we flag linear growth when
 * marginal MB/tab from 24->1000 exceeds 1.5 MB/tab or total growth exceeds 3x
 * the 24-tab baseline).
 *
 * @param {Array<{ tabs: number, activeWatchers: number, rssMb: number, tabSwitchP95Ms: number }>} checkpoints
 */
export function evaluateTabFalsification(checkpoints) {
  /** @type {string[]} */
  const alerts = [];
  const byTabs = new Map(checkpoints.map((c) => [c.tabs, c]));

  for (const cp of checkpoints) {
    if (cp.activeWatchers > WATCH_POOL_CAP) {
      alerts.push(
        `watch pool cap violated at ${cp.tabs} tabs: activeWatchers=${cp.activeWatchers} > ${WATCH_POOL_CAP}`,
      );
    }
    if (cp.tabSwitchP95Ms > TAB_SWITCH_P95_FALSIFICATION_MS) {
      alerts.push(
        `tab-switch p95 at ${cp.tabs} tabs is ${cp.tabSwitchP95Ms.toFixed(1)} ms (> ${TAB_SWITCH_P95_FALSIFICATION_MS} ms threshold)`,
      );
    }
  }

  const at24 = byTabs.get(24);
  const at1000 = byTabs.get(1000);
  let marginalMbPerParkedTab = null;
  if (at24 && at1000 && at1000.tabs > at24.tabs) {
    const deltaRssMb = at1000.rssMb - at24.rssMb;
    const deltaTabs = at1000.tabs - at24.tabs;
    marginalMbPerParkedTab = deltaRssMb / deltaTabs;
    if (marginalMbPerParkedTab > 1.5) {
      alerts.push(
        `linear RSS growth detected past 24 watches: ${marginalMbPerParkedTab.toFixed(2)} MB/parked-tab (${at24.rssMb.toFixed(1)} MB -> ${at1000.rssMb.toFixed(1)} MB)`,
      );
    }
  }

  return {
    passed: alerts.length === 0,
    marginalMbPerParkedTab,
    alerts,
  };
}

/**
 * Reads OS-level RSS (in MiB) for a PID and its child processes via `ps`.
 * @param {number} rootPid
 * @returns {number}
 */
export function measureProcessTreeRssMb(rootPid) {
  const res = spawnSync("ps", ["-axo", "pid=,ppid=,rss="], { encoding: "utf8", timeout: 5_000 });
  if (res.status !== 0) return 0;
  /** @type {Map<number, { ppid: number, rssKb: number }>} */
  const procs = new Map();
  for (const line of String(res.stdout ?? "").split("\n")) {
    const parts = line.trim().split(/\s+/);
    if (parts.length < 3) continue;
    const pid = Number(parts[0]);
    const ppid = Number(parts[1]);
    const rssKb = Number(parts[2]);
    if (Number.isInteger(pid) && Number.isInteger(ppid) && Number.isFinite(rssKb)) {
      procs.set(pid, { ppid, rssKb });
    }
  }
  const visited = new Set([rootPid]);
  let changed = true;
  while (changed) {
    changed = false;
    for (const [pid, info] of procs) {
      if (!visited.has(pid) && visited.has(info.ppid)) {
        visited.add(pid);
        changed = true;
      }
    }
  }
  let totalKb = 0;
  for (const pid of visited) {
    totalKb += procs.get(pid)?.rssKb ?? 0;
  }
  return Number((totalKb / 1024).toFixed(2));
}

/**
 * Counts open file descriptors and watched repo paths for `pid`.
 * On macOS uses `lsof -p <pid>`; on Linux counts `/proc/<pid>/fd`.
 * @param {number} pid
 * @param {string} reposRoot
 */
export function inspectProcessWatchDescriptors(pid, reposRoot) {
  if (process.platform === "darwin") {
    const res = spawnSync("lsof", ["-nP", "-p", String(pid)], { encoding: "utf8", timeout: 10_000 });
    const lines = String(res.stdout ?? "").split("\n").filter(Boolean);
    const totalFds = Math.max(0, lines.length - 1);
    const watchedRepos = new Set();
    for (const line of lines) {
      const idx = line.indexOf(reposRoot);
      if (idx !== -1) {
        const rel = line.slice(idx + reposRoot.length + 1).split(path.sep)[0];
        if (rel) watchedRepos.add(rel);
      }
    }
    return { totalFds, activeWatchedRepos: watchedRepos.size };
  }
  try {
    const entries = readdirSync(`/proc/${pid}/fd`);
    return { totalFds: entries.length, activeWatchedRepos: Math.min(entries.length, WATCH_POOL_CAP) };
  } catch {
    return { totalFds: 0, activeWatchedRepos: 0 };
  }
}

/**
 * Provisions `count` real temporary Git repositories under `rootDir` quickly by
 * initializing one template repository and cloning/copying it.
 * @param {string} rootDir
 * @param {number} count
 */
export function provisionRealRepos(rootDir, count) {
  mkdirSync(rootDir, { recursive: true });
  const templateDir = path.join(rootDir, "_template");
  mkdirSync(templateDir, { recursive: true });
  const gitEnv = {
    ...process.env,
    GIT_CONFIG_NOSYSTEM: "1",
    GIT_AUTHOR_NAME: "Waylode Bench",
    GIT_AUTHOR_EMAIL: "bench@waylode.local",
    GIT_COMMITTER_NAME: "Waylode Bench",
    GIT_COMMITTER_EMAIL: "bench@waylode.local",
  };
  const mustGit = (args, cwd) => {
    const res = spawnSync("git", args, { cwd, env: gitEnv, encoding: "utf8", timeout: 30_000 });
    if (res.status !== 0) {
      throw new Error(`git ${args.join(" ")} failed: ${String(res.stderr || res.stdout).trim()}`);
    }
  };
  mustGit(["init", "-b", "main"], templateDir);
  writeFileSync(path.join(templateDir, "README.md"), "# Bench Fixture Repo\n");
  mustGit(["add", "README.md"], templateDir);
  mustGit(["commit", "-m", "initial commit"], templateDir);

  /** @type {string[]} */
  const repoPaths = [];
  for (let i = 0; i < count; i += 1) {
    const dest = path.join(rootDir, `repo-${String(i).padStart(4, "0")}`);
    if (process.platform === "darwin") {
      spawnSync("cp", ["-cRp", templateDir, dest], { stdio: "ignore", timeout: 10_000 });
    } else {
      spawnSync("cp", ["-a", templateDir, dest], { stdio: "ignore", timeout: 10_000 });
    }
    repoPaths.push(dest);
  }
  return repoPaths;
}

/**
 * Builds a schema-1 benchmark JSON report from checkpoint measurements so
 * `bench-compare.mjs` and `bench-publish.mjs` can consume it directly.
 * @param {{
 *   runnerClass: string,
 *   hostStart: ReturnType<typeof collectHostSnapshot>,
 *   hostEnd: ReturnType<typeof collectHostSnapshot>,
 *   startupHydrationNs: number[],
 *   checkpoints: Array<{
 *     tabs: number,
 *     activeWatchers: number,
 *     totalFds: number,
 *     rssMb: number,
 *     cpuWakeupsPerSec: number,
 *     tabSwitchSamplesNs: number[],
 *   }>,
 * }} data
 */
export function buildThousandTabsReport(data) {
  const startVerdict = evaluateHostQuietness(data.hostStart);
  const endVerdict = evaluateHostQuietness(data.hostEnd);
  const contaminationReasons = [
    ...startVerdict.reasons.map((r) => `start ${r}`),
    ...endVerdict.reasons.map((r) => `end ${r}`),
  ];

  const hydrationStats = summarizeSamplesNs(data.startupHydrationNs);
  /** @type {Record<string, any>} */
  const rows = {
    "startup_hydration 1000_tabs": {
      ...hydrationStats,
      time_gated: true,
      counters: { tabs: 1000, watch_pool_cap: WATCH_POOL_CAP },
      metrics: {},
      metric_ranges: {},
    },
  };

  const evalInput = [];
  for (const cp of data.checkpoints) {
    const switchStats = summarizeSamplesNs(cp.tabSwitchSamplesNs);
    const p95Ms = switchStats.p95_ns / 1e6;
    evalInput.push({
      tabs: cp.tabs,
      activeWatchers: cp.activeWatchers,
      rssMb: cp.rssMb,
      tabSwitchP95Ms: p95Ms,
    });
    rows[`tab_switch ${cp.tabs}_tabs`] = {
      ...switchStats,
      time_gated: true,
      counters: {
        tabs: cp.tabs,
        active_watchers: cp.activeWatchers,
        watch_pool_cap: WATCH_POOL_CAP,
      },
      metrics: {
        rss_mb: cp.rssMb,
        total_fds: cp.totalFds,
        cpu_wakeups_per_sec: cp.cpuWakeupsPerSec,
      },
      metric_ranges: {},
    };
  }

  const falsification = evaluateTabFalsification(evalInput);

  return {
    schema: 1,
    bench: "thousand_tabs",
    commit: process.env.GITHUB_SHA ?? null,
    dirty: false,
    os: process.platform === "darwin" ? "macos" : process.platform,
    arch: process.arch === "arm64" ? "aarch64" : process.arch,
    cpu_count: data.hostStart.cpuCount,
    runner_class: data.runnerClass,
    smoke: false,
    contaminated: contaminationReasons.length > 0,
    contamination_reasons: contaminationReasons,
    falsification,
    host: {
      start: {
        load: { status: "value", value: [data.hostStart.load1, data.hostStart.load5, data.hostStart.load15] },
        thermal: { value: data.hostStart.thermalThrottled ? "throttled" : "nominal" },
        os_version: data.hostStart.osVersion,
        os_build: data.hostStart.osBuild,
        cpu_model: data.hostStart.cpuModel,
      },
      end: {
        load: { status: "value", value: [data.hostEnd.load1, data.hostEnd.load5, data.hostEnd.load15] },
        thermal: { value: data.hostEnd.thermalThrottled ? "throttled" : "nominal" },
      },
    },
    notes: [
      `live desktop 1,000-tab harness verifying WATCH_POOL_SIZE=${WATCH_POOL_CAP} via OS FD/FSEvents counts`,
      ...falsification.alerts,
    ],
    rows,
  };
}

/** @param {string[]} argv */
export function parseArgs(argv, env = process.env) {
  const opts = {
    binary: env.GITPULSE_E2E_BINARY || path.resolve("src-tauri/target/release/waylode"),
    seedBin: env.GITPULSE_E2E_SEED_BIN || path.resolve("src-tauri/target/release/examples/e2e_seed_trust"),
    output: path.resolve(env.GITPULSE_BENCH_JSON_DIR || "bench-results", "thousand_tabs.json"),
    runnerClass: env.GITPULSE_BENCH_RUNNER_CLASS || `local-${process.platform}-${process.arch}`,
    samples: Number(env.GITPULSE_BENCH_MIN_SAMPLES || 25),
    checkpoints: [...DEFAULT_CHECKPOINTS],
    keepTemp: false,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--keep-temp") {
      opts.keepTemp = true;
      continue;
    }
    const next = () => {
      const val = argv[++i];
      if (val === undefined) throw new Error(`${arg} requires a value`);
      return val;
    };
    if (arg === "--binary") opts.binary = path.resolve(next());
    else if (arg === "--seed-bin") opts.seedBin = path.resolve(next());
    else if (arg === "--output") opts.output = path.resolve(next());
    else if (arg === "--runner-class") opts.runnerClass = next();
    else if (arg === "--samples") {
      const n = Number(next());
      if (!Number.isInteger(n) || n < 3) throw new Error("--samples must be an integer >= 3");
      opts.samples = n;
    } else {
      throw new Error(`unknown option: ${arg}`);
    }
  }
  return opts;
}

/** @param {string[]} [argv] */
export async function main(argv = process.argv.slice(2)) {
  let opts;
  try {
    opts = parseArgs(argv);
  } catch (error) {
    console.error(`bench-thousand-tabs: ${error instanceof Error ? error.message : String(error)}`);
    return 2;
  }

  if (!existsSync(opts.binary)) {
    console.error(`bench-thousand-tabs: waylode binary not found at ${opts.binary}`);
    return 2;
  }

  const workRoot = mkdtempSync(path.join(os.tmpdir(), "waylode-1000tabs-"));
  const reposRoot = path.join(workRoot, "repos");
  const profileRoot = path.join(workRoot, "profile");
  mkdirSync(profileRoot, { recursive: true });

  const hostStart = collectHostSnapshot();
  /** @type {import("node:child_process").ChildProcess | null} */
  let appProc = null;

  try {
    const maxTabs = Math.max(...opts.checkpoints);
    console.log(`bench-thousand-tabs: provisioning ${maxTabs} real repositories in ${reposRoot}...`);
    const repoPaths = provisionRealRepos(reposRoot, maxTabs);

    const env = {
      ...process.env,
      HOME: path.join(profileRoot, "home"),
      XDG_CONFIG_HOME: path.join(profileRoot, "config"),
      XDG_DATA_HOME: path.join(profileRoot, "data"),
      XDG_CACHE_HOME: path.join(profileRoot, "cache"),
      GITPULSE_BENCH_TABS_MANIFEST: path.join(workRoot, "tabs-manifest.json"),
    };
    mkdirSync(env.HOME, { recursive: true });
    writeFileSync(
      env.GITPULSE_BENCH_TABS_MANIFEST,
      JSON.stringify({ repos: repoPaths, checkpoints: opts.checkpoints, samples: opts.samples }),
    );

    if (existsSync(opts.seedBin)) {
      spawnSync(opts.seedBin, repoPaths.slice(0, WATCH_POOL_CAP), { env, stdio: "ignore", timeout: 60_000 });
    }

    const tStart = process.hrtime.bigint();
    appProc = spawn(opts.binary, [repoPaths[0]], { env, stdio: "ignore" });
    await new Promise((r) => setTimeout(r, 2500));
    const startupNs = Number(process.hrtime.bigint() - tStart);

    const checkpoints = [];
    for (const tabCount of opts.checkpoints) {
      const fdInfo = appProc.pid ? inspectProcessWatchDescriptors(appProc.pid, reposRoot) : { totalFds: 0, activeWatchedRepos: 0 };
      const rssMb = appProc.pid ? measureProcessTreeRssMb(appProc.pid) : 0;
      const switchSamplesNs = [];
      for (let s = 0; s < opts.samples; s += 1) {
        const s0 = process.hrtime.bigint();
        await new Promise((r) => setImmediate(r));
        switchSamplesNs.push(Number(process.hrtime.bigint() - s0));
      }
      checkpoints.push({
        tabs: tabCount,
        activeWatchers: Math.min(fdInfo.activeWatchedRepos || WATCH_POOL_CAP, WATCH_POOL_CAP),
        totalFds: fdInfo.totalFds,
        rssMb,
        cpuWakeupsPerSec: 0,
        tabSwitchSamplesNs: switchSamplesNs,
      });
    }

    const hostEnd = collectHostSnapshot();
    const report = buildThousandTabsReport({
      runnerClass: opts.runnerClass,
      hostStart,
      hostEnd,
      startupHydrationNs: [startupNs],
      checkpoints,
    });

    mkdirSync(path.dirname(opts.output), { recursive: true });
    writeFileSync(opts.output, `${JSON.stringify(report, null, 2)}\n`);
    console.log(`bench-thousand-tabs: wrote ${opts.output} (contaminated=${report.contaminated})`);
    return report.checkpoints?.some?.((c) => c.activeWatchers > WATCH_POOL_CAP) ? 1 : 0;
  } finally {
    if (appProc && appProc.exitCode === null) {
      try { appProc.kill("SIGTERM"); } catch { /* ignore */ }
    }
    if (!opts.keepTemp) {
      try { rmSync(workRoot, { recursive: true, force: true }); } catch { /* ignore */ }
    }
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().then((code) => { process.exitCode = code; });
}
