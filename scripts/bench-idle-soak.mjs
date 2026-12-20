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

import { spawnSync } from "node:child_process";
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
    else if (arg === "--soak-ms") opts.soakMs = Number(next());
    else if (arg === "--footprint-before") opts.footprintBefore = path.resolve(next());
    else if (arg === "--footprint-after") opts.footprintAfter = path.resolve(next());
    else if (arg === "--rust-binary") opts.rustBinary = path.resolve(next());
    else if (arg === "--json") opts.json = path.resolve(next());
    else throw new Error(`unknown argument: ${arg}`);
  }
  return opts;
}

/** @param {string[]} argv */
export function main(argv) {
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

    const res = opts.rustBinary
      ? spawnSync(opts.rustBinary, benchArgs, {
          cwd: REPO_ROOT,
          env,
          stdio: ["ignore", "pipe", "pipe"],
          encoding: "utf8",
        })
      : spawnSync(
          "cargo",
          [
            "bench",
            "--manifest-path",
            "src-tauri/Cargo.toml",
            "--locked",
            "--no-default-features",
            "--bench",
            "idle_trim_soak",
            "--",
            ...benchArgs,
          ],
          {
            cwd: REPO_ROOT,
            env,
            stdio: ["ignore", "pipe", "pipe"],
            encoding: "utf8",
          },
        );
    if (res.status !== 0) {
      console.error(res.stderr || res.stdout);
      return res.status ?? 1;
    }
    if (!existsSync(rawJson)) {
      console.error(`bench-idle-soak: expected ${rawJson} to be written by idle_trim_soak`);
      return 1;
    }

    const rustReport = JSON.parse(readFileSync(rawJson, "utf8"));
    const beforeText = opts.footprintBefore ? readFileSync(opts.footprintBefore, "utf8") : null;
    const afterText = opts.footprintAfter ? readFileSync(opts.footprintAfter, "utf8") : null;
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
  process.exitCode = main(process.argv.slice(2));
}
