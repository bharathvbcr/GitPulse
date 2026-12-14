#!/usr/bin/env node
/**
 * Quiet-host and thermal verifier for dedicated Apple Silicon benchmark runs.
 *
 * Enforces the guardrail:
 *   - load1 / cpu_count < 0.25 (default --max-load-per-cpu 0.25)
 *   - No active thermal throttling (macOS `pmset -g therm` CPU_Speed_Limit == 100)
 *
 * Also records exact OS build number, CPU model, CPU count, and memory size
 * for provenance in benchmark reports.
 *
 * Exit codes:
 *   0 = host is quiet and unthrottled
 *   1 = host is contaminated (load >= threshold or thermal throttling active)
 *   2 = invalid arguments
 */

import { spawnSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const DEFAULT_MAX_LOAD_PER_CPU = 0.25;

/**
 * Parses `pmset -g therm` output on macOS.
 * @param {string} text
 * @returns {{ throttled: boolean, cpuSpeedLimit: number | null, detail: string }}
 */
export function parseMacThermOutput(text) {
  const match = /CPU_Speed_Limit\s*=\s*(\d+)/i.exec(text);
  if (!match) {
    return { throttled: false, cpuSpeedLimit: null, detail: "CPU_Speed_Limit not reported" };
  }
  const limit = Number(match[1]);
  return {
    throttled: Number.isFinite(limit) && limit < 100,
    cpuSpeedLimit: limit,
    detail: `CPU_Speed_Limit=${limit}`,
  };
}

/**
 * Evaluates host readings against the quiet-host guardrail.
 * @param {{
 *   load1: number,
 *   cpuCount: number,
 *   thermalThrottled?: boolean,
 *   thermalDetail?: string,
 *   maxLoadPerCpu?: number,
 * }} snapshot
 */
export function evaluateHostQuietness(snapshot) {
  const maxLoadPerCpu = snapshot.maxLoadPerCpu ?? DEFAULT_MAX_LOAD_PER_CPU;
  const cpuCount = Math.max(1, snapshot.cpuCount);
  const load1PerCpu = snapshot.load1 / cpuCount;
  /** @type {string[]} */
  const reasons = [];

  if (!Number.isFinite(snapshot.load1) || snapshot.load1 < 0) {
    reasons.push(`invalid load1 reading: ${snapshot.load1}`);
  } else if (load1PerCpu >= maxLoadPerCpu) {
    reasons.push(
      `load1/cpu_count=${load1PerCpu.toFixed(3)} >= ${maxLoadPerCpu.toFixed(2)} (load1=${snapshot.load1.toFixed(2)}, cpus=${cpuCount})`,
    );
  }

  if (snapshot.thermalThrottled) {
    reasons.push(`thermal throttling active (${snapshot.thermalDetail ?? "non-nominal"})`);
  }

  return {
    quiet: reasons.length === 0,
    contaminated: reasons.length > 0,
    load1: snapshot.load1,
    cpuCount,
    load1PerCpu,
    maxLoadPerCpu,
    thermalThrottled: Boolean(snapshot.thermalThrottled),
    reasons,
  };
}

/**
 * Runs a command safely and returns trimmed stdout or null.
 * @param {string} cmd
 * @param {string[]} args
 */
function safeExec(cmd, args) {
  try {
    const res = spawnSync(cmd, args, { encoding: "utf8", timeout: 5_000 });
    if (res.status === 0) return String(res.stdout ?? "").trim();
  } catch {
    // best-effort probe
  }
  return null;
}

/**
 * Collects live host hardware, OS build, load average, and thermal readings.
 */
export function collectHostSnapshot() {
  const loadavg = os.loadavg();
  const cpus = os.cpus();
  const cpuCount = cpus.length || 1;
  const platform = process.platform;
  const arch = process.arch;

  let osVersion = os.release();
  let osBuild = null;
  let cpuModel = cpus[0]?.model ?? "unknown";
  let thermal = { throttled: false, cpuSpeedLimit: null, detail: "not-applicable" };

  if (platform === "darwin") {
    osVersion = safeExec("sw_vers", ["-productVersion"]) ?? osVersion;
    osBuild = safeExec("sw_vers", ["-buildVersion"]);
    cpuModel = safeExec("sysctl", ["-n", "machdep.cpu.brand_string"]) ?? cpuModel;
    const thermOut = safeExec("pmset", ["-g", "therm"]);
    if (thermOut) thermal = parseMacThermOutput(thermOut);
  } else if (platform === "linux") {
    osBuild = safeExec("uname", ["-v"]);
  }

  return {
    timestamp: new Date().toISOString(),
    platform,
    arch,
    osVersion,
    osBuild,
    cpuModel,
    cpuCount,
    totalMemBytes: os.totalmem(),
    load1: loadavg[0],
    load5: loadavg[1],
    load15: loadavg[2],
    thermalThrottled: thermal.throttled,
    thermalDetail: thermal.detail,
    cpuSpeedLimit: thermal.cpuSpeedLimit,
  };
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  const opts = {
    maxLoadPerCpu: DEFAULT_MAX_LOAD_PER_CPU,
    jsonPath: null,
    phase: "pre-run",
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const next = () => {
      const val = argv[++i];
      if (val === undefined) throw new Error(`${arg} requires a value`);
      return val;
    };
    if (arg === "--max-load-per-cpu") {
      const n = Number(next());
      if (!Number.isFinite(n) || n <= 0) throw new Error("--max-load-per-cpu must be positive");
      opts.maxLoadPerCpu = n;
    } else if (arg === "--json") {
      opts.jsonPath = path.resolve(next());
    } else if (arg === "--phase") {
      opts.phase = next();
    } else {
      throw new Error(`unknown option: ${arg}`);
    }
  }
  return opts;
}

/** @param {string[]} [argv] */
export function main(argv = process.argv.slice(2)) {
  let opts;
  try {
    opts = parseArgs(argv);
  } catch (error) {
    console.error(`bench-host-check: ${error instanceof Error ? error.message : String(error)}`);
    return 2;
  }

  const snapshot = collectHostSnapshot();
  const verdict = evaluateHostQuietness({
    load1: snapshot.load1,
    cpuCount: snapshot.cpuCount,
    thermalThrottled: snapshot.thermalThrottled,
    thermalDetail: snapshot.thermalDetail,
    maxLoadPerCpu: opts.maxLoadPerCpu,
  });

  const payload = {
    phase: opts.phase,
    ...snapshot,
    ...verdict,
  };

  if (opts.jsonPath) {
    mkdirSync(path.dirname(opts.jsonPath), { recursive: true });
    writeFileSync(opts.jsonPath, `${JSON.stringify(payload, null, 2)}\n`);
  }

  const status = verdict.quiet ? "QUIET" : "CONTAMINATED";
  console.log(
    `bench-host-check [${opts.phase}]: ${status} load1=${snapshot.load1.toFixed(2)} cpus=${snapshot.cpuCount} ` +
      `ratio=${verdict.load1PerCpu.toFixed(3)} limit=${opts.maxLoadPerCpu.toFixed(2)} thermal=${snapshot.thermalDetail}`,
  );
  if (verdict.contaminated) {
    for (const reason of verdict.reasons) console.error(`  CONTAMINATED: ${reason}`);
    return 1;
  }
  return 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exitCode = main();
}
