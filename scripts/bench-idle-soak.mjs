#!/usr/bin/env node
/**
 * Post-wave idle CPU, memory, and hibernation soak benchmark runner.
 *
 * Orchestrates:
 *   1. The Rust `idle_trim_soak` benchmark (which drives a multi-tab repository
 *      workload, triggers `idle_trim::run_idle_trim_core` / `run_idle_trim`,
 *      asserts non-zero eviction counters, and measures pre- vs post-hibernation
 *      RSS and idle CPU across a soak window).
 *   2. Optional macOS `footprint -v` capture parsing via
 *      `scripts/footprint-summary.mjs` (or `--footprint-before` / `--footprint-after`
 *      captures) to record `phys_footprint` and `WebKit Malloc` alongside RSS.
 *   3. Emits a unified schema-1 JSON report with interleaved A/B rounds,
 *      min-of-N, p50, p95, `spread_ns`, `noise_floor_ns`, eviction counters,
 *      and pre/post hibernation memory and idle CPU.
 *
 * Usage:
 *   node scripts/bench-idle-soak.mjs [--smoke] [--soak-ms 250]
 *     [--footprint-before <file>] [--footprint-after <file>]
 *     [--json <path>]
 */

import { spawn, spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { parseFootprint } from "./footprint-summary.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

/**
 * Merges optional `footprint -v` pre/post captures into an `idle_trim_soak`
 * schema-1 report so `phys_footprint` and `WebKit Malloc` metrics travel with
 * the RSS and eviction counters.
 *
 * @param {any} rustReport
 * @param {string | null} beforeText
 * @param {string | null} afterText
 */
export function attachFootprintMetrics(rustReport, beforeText, afterText) {
  const out = structuredClone(rustReport);
  out.bench = "idle_soak_hibernation";
  const before = beforeText ? parseFootprint(beforeText) : null;
  const after = afterText ? parseFootprint(afterText) : null;

  const preRow = out.rows?.["pre_hibernation multi_tab_active"];
  const postRow = out.rows?.["post_hibernation run_idle_trim"];

  if (preRow && before) {
    preRow.metrics = {
      ...(preRow.metrics ?? {}),
      phys_footprint_bytes: before.physFootprintBytes,
      phys_footprint_peak_bytes: before.physFootprintPeakBytes,
      webkit_malloc_dirty_bytes: before.webkitMalloc?.dirtyBytes ?? null,
    };
  }
  if (postRow && after) {
    postRow.metrics = {
      ...(postRow.metrics ?? {}),
      phys_footprint_bytes: after.physFootprintBytes,
      phys_footprint_peak_bytes: after.physFootprintPeakBytes,
      webkit_malloc_dirty_bytes: after.webkitMalloc?.dirtyBytes ?? null,
      phys_footprint_delta_bytes:
        before?.physFootprintBytes != null && after.physFootprintBytes != null
          ? after.physFootprintBytes - before.physFootprintBytes
          : null,
    };
  }

  const noiseA = out.rows?.["noise_floor null A (idle window)"]?.min_ns ?? 0;
  const noiseB = out.rows?.["noise_floor null B (idle window)"]?.min_ns ?? 0;
  out.methodology = {
    interleaved_ab: true,
    noise_floor_ns: Math.abs(noiseA - noiseB),
    footprint_parsed: Boolean(before || after),
  };
  return out;
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  const opts = {
    smoke: false,
    liveFootprint: false,
    soakMs: /** @type {number | null} */ (null),
    footprintBefore: /** @type {string | null} */ (null),
    footprintAfter: /** @type {string | null} */ (null),
    rustBinary: /** @type {string | null} */ (null),
    json: /** @type {string | null} */ (null),
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const next = () => {
      const v = argv[(i += 1)];
      if (v === undefined) throw new Error(`${arg} requires a value`);
      return v;
    };
    if (arg === "--smoke") opts.smoke = true;
    else if (arg === "--live-footprint") opts.liveFootprint = true;
    else if (arg === "--soak-ms") opts.soakMs = Number(next());
    else if (arg === "--footprint-before") opts.footprintBefore = path.resolve(next());
    else if (arg === "--footprint-after") opts.footprintAfter = path.resolve(next());
    else if (arg === "--rust-binary") opts.rustBinary = path.resolve(next());
    else if (arg === "--json") opts.json = path.resolve(next());
    else throw new Error(`unknown argument: ${arg}`);
  }
  return opts;
}

/**
 * Captures `footprint -v <pid>` output on macOS; returns null on failure or
 * non-macOS hosts.
 * @param {number} pid
 * @returns {string | null}
 */
function captureFootprint(pid) {
  if (process.platform !== "darwin") return null;
  const res = spawnSync("footprint", ["-v", String(pid)], {
    encoding: "utf8",
    timeout: 15_000,
    maxBuffer: 16 * 1024 * 1024,
  });
  if (res.error || res.status !== 0) return null;
  return res.stdout || null;
}

/**
 * Runs `idle_trim_soak` while listening for `WAYLODE_SOAK_PHASE=<phase> pid=<pid>`
 * lines and capturing live macOS `footprint -v <pid>` snapshots at pre- and
 * post-hibernation boundaries.
 * @param {string} cmd
 * @param {string[]} args
 * @param {Record<string, string | undefined>} env
 * @returns {Promise<{ status: number, stdout: string, stderr: string, beforeText: string | null, afterText: string | null }>}
 */
function runWithLiveFootprint(cmd, args, env) {
  return new Promise((resolve) => {
    const child = spawn(cmd, args, {
      cwd: REPO_ROOT,
      env: { ...env, WAYLODE_SOAK_EMIT_MARKERS: "1" },
      stdio: ["ignore", "pipe", "pipe"],
    });
    let stdout = "";
    let stderr = "";
    let partial = "";
    /** @type {string | null} */
    let beforeText = null;
    /** @type {string | null} */
    let afterText = null;

    child.stdout.setEncoding("utf8");
    child.stdout.on("data", (chunk) => {
      stdout += chunk;
      partial += chunk;
      const lines = partial.split("\n");
      partial = lines.pop() ?? "";
      for (const line of lines) {
        const m = /^WAYLODE_SOAK_PHASE=(pre_hibernation|post_hibernation)\s+pid=(\d+)/.exec(line.trim());
        if (!m) continue;
        const phase = m[1];
        const pid = Number(m[2]);
        const captured = captureFootprint(pid);
        if (captured) {
          if (phase === "pre_hibernation") beforeText = captured;
          else if (phase === "post_hibernation") afterText = captured;
        }
      }
    });
    child.stderr.setEncoding("utf8");
    child.stderr.on("data", (chunk) => {
      stderr += chunk;
    });
    child.on("close", (code) => {
      resolve({ status: code ?? 1, stdout, stderr, beforeText, afterText });
    });
    child.on("error", (err) => {
      resolve({ status: 1, stdout, stderr: `${stderr}\n${err.message}`, beforeText, afterText });
    });
  });
}

/** @param {string[]} argv */
export async function main(argv) {
  const opts = parseArgs(argv);
  const tmpDir = mkdtempSync(path.join(os.tmpdir(), "waylode-idle-soak-"));
  const rawJson = path.join(tmpDir, "idle_trim_soak.json");
  try {
    const benchArgs = ["--json", rawJson];
    if (opts.smoke) benchArgs.push("--smoke");

    const env = { ...process.env };
    if (opts.soakMs !== null && Number.isFinite(opts.soakMs)) {
      env.WAYLODE_SOAK_WINDOW_MS = String(opts.soakMs);
    }

    const cmd = opts.rustBinary ? opts.rustBinary : "cargo";
    const cmdArgs = opts.rustBinary
      ? benchArgs
      : [
          "bench",
          "--manifest-path",
          "src-tauri/Cargo.toml",
          "--locked",
          "--no-default-features",
          "--bench",
          "idle_trim_soak",
          "--",
          ...benchArgs,
        ];

    const useLiveFootprint =
      opts.liveFootprint &&
      process.platform === "darwin" &&
      !opts.footprintBefore &&
      !opts.footprintAfter;

    /** @type {string | null} */
    let liveBefore = null;
    /** @type {string | null} */
    let liveAfter = null;

    if (useLiveFootprint) {
      const res = await runWithLiveFootprint(cmd, cmdArgs, env);
      if (res.status !== 0) {
        console.error(res.stderr || res.stdout);
        return res.status;
      }
      liveBefore = res.beforeText;
      liveAfter = res.afterText;
    } else {
      const res = spawnSync(cmd, cmdArgs, {
        cwd: REPO_ROOT,
        env,
        stdio: ["ignore", "pipe", "pipe"],
        encoding: "utf8",
      });
      if (res.status !== 0) {
        console.error(res.stderr || res.stdout);
        return res.status ?? 1;
      }
    }

    if (!existsSync(rawJson)) {
      console.error(`bench-idle-soak: expected ${rawJson} to be written by idle_trim_soak`);
      return 1;
    }

    const rustReport = JSON.parse(readFileSync(rawJson, "utf8"));
    const beforeText = opts.footprintBefore
      ? readFileSync(opts.footprintBefore, "utf8")
      : liveBefore;
    const afterText = opts.footprintAfter
      ? readFileSync(opts.footprintAfter, "utf8")
      : liveAfter;
    const merged = attachFootprintMetrics(rustReport, beforeText, afterText);

    if (opts.json) {
      mkdirSync(path.dirname(opts.json), { recursive: true });
      writeFileSync(opts.json, `${JSON.stringify(merged, null, 2)}\n`);
    }
    console.log(JSON.stringify(merged, null, 2));
    return 0;
  } finally {
    rmSync(tmpDir, { recursive: true, force: true });
  }
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) {
  Promise.resolve(main(process.argv.slice(2))).then((code) => {
    process.exitCode = code;
  });
}
