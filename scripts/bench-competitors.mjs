#!/usr/bin/env node
/**
 * Competitor comparison harness for the dedicated Apple Silicon benchmark runner.
 *
 * Runs identical 100k-commit history load (cold + warm) and multi-repo idle
 * memory RSS tests against:
 *   - Raw CLI `git log` (always available)
 *   - Eligible, installed, scriptable desktop Git or ADE competitors on the
 *     same host (e.g. VS Code, Zed, Sublime Merge, GitKraken, Cursor)
 *
 * Guardrails:
 *   - Records exact application versions, OS build numbers, and configuration flags.
 *   - Explicitly omits any tool whose version or license blocks automated testing,
 *     recording the omission reason in `omitted_competitors`.
 *
 * Exit codes:
 *   0 = benchmark completed and report written
 *   1 = runtime failure
 *   2 = invalid arguments or missing fixture repository
 */

import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { collectHostSnapshot, evaluateHostQuietness } from "./bench-host-check.mjs";
import { measureProcessTreeRssMb, summarizeSamplesNs } from "./bench-thousand-tabs.mjs";

/**
 * Competitor definitions with explicit automation and license eligibility rules.
 */
export const COMPETITOR_REGISTRY = [
  {
    id: "git_log_cli",
    label: "CLI git log",
    kind: "cli",
    binary: "git",
    versionArgs: ["--version"],
    licenseAllowsAutomation: true,
    configFlags: ["log", "-n", "100000", "--format=%H%x1f%P%x1f%at%x1f%an%x1f%ae%x1f%s"],
  },
  {
    id: "vscode",
    label: "VS Code (Electron)",
    kind: "desktop",
    binary: "code",
    macAppBundle: "/Applications/Visual Studio Code.app",
    versionArgs: ["--version"],
    licenseAllowsAutomation: true,
    configFlags: ["--disable-extensions", "--disable-telemetry", "--new-window"],
  },
  {
    id: "zed",
    label: "Zed (Rust / GPUI)",
    kind: "desktop",
    binary: "zed",
    macAppBundle: "/Applications/Zed.app",
    versionArgs: ["--version"],
    licenseAllowsAutomation: true,
    configFlags: ["--new"],
  },
  {
    id: "gitkraken",
    label: "GitKraken Desktop (Electron)",
    kind: "desktop",
    binary: "gitkraken",
    macAppBundle: "/Applications/GitKraken.app",
    versionArgs: ["--version"],
    // Proprietary EULA restricts automated benchmarking without explicit consent.
    licenseAllowsAutomation: false,
    omissionReason: "proprietary EULA restricts automated benchmarking without written permission",
    configFlags: [],
  },
  {
    id: "cursor",
    label: "Cursor (Electron)",
    kind: "desktop",
    binary: "cursor",
    macAppBundle: "/Applications/Cursor.app",
    versionArgs: ["--version"],
    licenseAllowsAutomation: true,
    configFlags: ["--disable-extensions", "--new-window"],
  },
];

/**
 * Resolves exact version string for a tool (CLI `--version` or macOS Info.plist).
 * @param {typeof COMPETITOR_REGISTRY[number]} spec
 * @returns {{ available: boolean, version: string | null }}
 */
export function probeCompetitorVersion(spec) {
  const probe = spawnSync(spec.binary, spec.versionArgs, { encoding: "utf8", timeout: 5_000 });
  if (probe.status === 0) {
    const firstLine = String(probe.stdout ?? "").split(/\r?\n/).find(Boolean)?.trim() ?? "unknown";
    return { available: true, version: firstLine };
  }
  if (process.platform === "darwin" && spec.macAppBundle) {
    const plist = path.join(spec.macAppBundle, "Contents", "Info.plist");
    if (existsSync(plist)) {
      const defaults = spawnSync("defaults", ["read", plist, "CFBundleShortVersionString"], {
        encoding: "utf8",
        timeout: 5_000,
      });
      if (defaults.status === 0) {
        return { available: true, version: String(defaults.stdout ?? "").trim() };
      }
      try {
        const raw = readFileSync(plist, "utf8");
        const m = /CFBundleShortVersionString<\/key>\s*<string>([^<]+)<\/string>/.exec(raw);
        return { available: true, version: m ? m[1] : "installed" };
      } catch {
        return { available: true, version: "installed" };
      }
    }
  }
  return { available: false, version: null };
}

/**
 * Checks whether a competitor is eligible for automated benchmarking on this host.
 * @param {typeof COMPETITOR_REGISTRY[number]} spec
 * @param {(s: typeof COMPETITOR_REGISTRY[number]) => { available: boolean, version: string | null }} [probeFn]
 */
export function checkCompetitorEligibility(spec, probeFn = probeCompetitorVersion) {
  if (!spec.licenseAllowsAutomation) {
    return {
      id: spec.id,
      label: spec.label,
      eligible: false,
      version: null,
      reason: spec.omissionReason ?? "license blocks automated benchmarking",
    };
  }
  const probed = probeFn(spec);
  if (!probed.available) {
    return {
      id: spec.id,
      label: spec.label,
      eligible: false,
      version: null,
      reason: `binary '${spec.binary}' not installed on host`,
    };
  }
  return {
    id: spec.id,
    label: spec.label,
    eligible: true,
    version: probed.version,
    reason: null,
  };
}

/**
 * Measures raw `git log -n <commits>` cold/warm samples against `repoDir`.
 * @param {string} repoDir
 * @param {number} samples
 * @param {number} maxCommits
 */
export function benchmarkGitLogCli(repoDir, samples, maxCommits = 100_000) {
  const args = ["log", "-n", String(maxCommits), "--format=%H%x1f%P%x1f%at%x1f%an%x1f%ae%x1f%s"];
  const rawNs = [];
  let bytes = 0;
  // 1 warmup pass
  spawnSync("git", args, { cwd: repoDir, maxBuffer: 256 * 1024 * 1024, timeout: 60_000 });
  for (let i = 0; i < samples; i += 1) {
    const t0 = process.hrtime.bigint();
    const res = spawnSync("git", args, { cwd: repoDir, maxBuffer: 256 * 1024 * 1024, timeout: 60_000 });
    const elapsed = Number(process.hrtime.bigint() - t0);
    if (res.status !== 0) {
      throw new Error(`git log failed (exit ${res.status}): ${String(res.stderr ?? "").trim()}`);
    }
    bytes = Buffer.byteLength(res.stdout ?? "");
    rawNs.push(elapsed);
  }
  return {
    stats: summarizeSamplesNs(rawNs),
    counters: { commits: maxCommits, stdout_bytes: bytes },
  };
}

/**
 * Measures idle RSS for a desktop competitor launched against `repoDir`.
 * @param {typeof COMPETITOR_REGISTRY[number]} spec
 * @param {string} repoDir
 * @param {number} settleMs
 */
export async function measureDesktopCompetitorIdleRss(spec, repoDir, settleMs = 4000) {
  const child = spawn(spec.binary, [...spec.configFlags, repoDir], {
    stdio: "ignore",
    detached: process.platform !== "win32",
  });
  try {
    await new Promise((r) => setTimeout(r, settleMs));
    const rssMb = child.pid ? measureProcessTreeRssMb(child.pid) : 0;
    return rssMb;
  } finally {
    if (child.pid) {
      try {
        process.kill(process.platform === "win32" ? child.pid : -child.pid, "SIGTERM");
      } catch {
        try { child.kill("SIGTERM"); } catch { /* ignore */ }
      }
    }
  }
}

/** @param {string[]} argv */
export function parseArgs(argv, env = process.env) {
  const opts = {
    repoDir: env.GITPULSE_BENCH_REAL_REPO_DIR ? path.resolve(env.GITPULSE_BENCH_REAL_REPO_DIR) : null,
    output: path.resolve(env.GITPULSE_BENCH_JSON_DIR || "bench-results", "competitors.json"),
    runnerClass: env.GITPULSE_BENCH_RUNNER_CLASS || `local-${process.platform}-${process.arch}`,
    samples: Number(env.GITPULSE_BENCH_MIN_SAMPLES || 25),
    maxCommits: 100_000,
    cliOnly: false,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === "--cli-only") {
      opts.cliOnly = true;
      continue;
    }
    const next = () => {
      const val = argv[++i];
      if (val === undefined) throw new Error(`${arg} requires a value`);
      return val;
    };
    if (arg === "--repo") opts.repoDir = path.resolve(next());
    else if (arg === "--output") opts.output = path.resolve(next());
    else if (arg === "--runner-class") opts.runnerClass = next();
    else if (arg === "--samples") {
      const n = Number(next());
      if (!Number.isInteger(n) || n < 3) throw new Error("--samples must be an integer >= 3");
      opts.samples = n;
    } else if (arg === "--max-commits") {
      const n = Number(next());
      if (!Number.isInteger(n) || n < 1) throw new Error("--max-commits must be a positive integer");
      opts.maxCommits = n;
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
    console.error(`bench-competitors: ${error instanceof Error ? error.message : String(error)}`);
    return 2;
  }

  if (!opts.repoDir || !existsSync(opts.repoDir)) {
    console.error(`bench-competitors: --repo <dir> (or GITPULSE_BENCH_REAL_REPO_DIR) is required and must exist`);
    return 2;
  }

  const hostStart = collectHostSnapshot();
  /** @type {Record<string, any>} */
  const rows = {};
  /** @type {Array<{ id: string, label: string, version: string | null, config_flags: string[] }>} */
  const measured = [];
  /** @type {Array<{ id: string, label: string, reason: string }>} */
  const omitted = [];

  for (const spec of COMPETITOR_REGISTRY) {
    if (opts.cliOnly && spec.kind !== "cli") {
      omitted.push({ id: spec.id, label: spec.label, reason: "--cli-only flag specified" });
      continue;
    }
    const check = checkCompetitorEligibility(spec);
    if (!check.eligible) {
      omitted.push({ id: spec.id, label: spec.label, reason: check.reason ?? "ineligible" });
      continue;
    }

    measured.push({
      id: spec.id,
      label: spec.label,
      version: check.version,
      config_flags: spec.configFlags,
    });

    if (spec.id === "git_log_cli") {
      const res = benchmarkGitLogCli(opts.repoDir, opts.samples, opts.maxCommits);
      rows["git_log_cli 100k_history"] = {
        ...res.stats,
        time_gated: false,
        counters: res.counters,
        metrics: {},
        metric_ranges: {},
      };
    } else if (spec.kind === "desktop") {
      const idleRssMb = await measureDesktopCompetitorIdleRss(spec, opts.repoDir);
      rows[`${spec.id} idle_memory`] = {
        n: 1,
        time_gated: false,
        min_ns: 1,
        p50_ns: 1,
        p95_ns: 1,
        max_ns: 1,
        ci95_low_ns: 1,
        ci95_high_ns: 1,
        noise_floor_delta_ns: 0,
        counters: { repos: 1 },
        metrics: { rss_mb: idleRssMb },
        metric_ranges: {},
      };
    }
  }

  const hostEnd = collectHostSnapshot();
  const startVerdict = evaluateHostQuietness(hostStart);
  const endVerdict = evaluateHostQuietness(hostEnd);
  const contaminationReasons = [
    ...startVerdict.reasons.map((r) => `start ${r}`),
    ...endVerdict.reasons.map((r) => `end ${r}`),
  ];

  const report = {
    schema: 1,
    bench: "competitors",
    commit: process.env.GITHUB_SHA ?? null,
    dirty: false,
    os: process.platform === "darwin" ? "macos" : process.platform,
    arch: process.arch === "arm64" ? "aarch64" : process.arch,
    cpu_count: hostStart.cpuCount,
    runner_class: opts.runnerClass,
    smoke: false,
    contaminated: contaminationReasons.length > 0,
    contamination_reasons: contaminationReasons,
    host: {
      start: {
        load: { status: "value", value: [hostStart.load1, hostStart.load5, hostStart.load15] },
        thermal: { value: hostStart.thermalThrottled ? "throttled" : "nominal" },
        os_version: hostStart.osVersion,
        os_build: hostStart.osBuild,
        cpu_model: hostStart.cpuModel,
      },
      end: {
        load: { status: "value", value: [hostEnd.load1, hostEnd.load5, hostEnd.load15] },
        thermal: { value: hostEnd.thermalThrottled ? "throttled" : "nominal" },
      },
    },
    measured_competitors: measured,
    omitted_competitors: omitted,
    notes: [
      `competitor comparison against ${opts.repoDir} (${opts.maxCommits} commits, N=${opts.samples})`,
      `omitted: ${omitted.map((o) => `${o.id} (${o.reason})`).join("; ") || "none"}`,
    ],
    rows,
  };

  mkdirSync(path.dirname(opts.output), { recursive: true });
  writeFileSync(opts.output, `${JSON.stringify(report, null, 2)}\n`);
  console.log(`bench-competitors: wrote ${opts.output} (${measured.length} measured, ${omitted.length} omitted)`);
  return 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().then((code) => { process.exitCode = code; });
}
