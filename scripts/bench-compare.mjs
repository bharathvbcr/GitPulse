#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Compare a benchmark run against the committed baseline for its runner class.
 *
 * The benches under `src-tauri/benches` write one JSON report each (see
 * `benches/common/mod.rs`). This reads a directory of them and fails when
 *
 *   - a **work counter** changed (rows, ops, git processes: deterministic for a
 *     fixed fixture, so any difference is a change in what the code does, not
 *     noise, and it must be reviewed rather than absorbed); or
 *   - a row's **min-of-N** time exceeds the baseline's by more than `--ratio`
 *     (default 1.5) *and* by more than `--floor-us` (default 50 us), so a
 *     sub-microsecond row cannot fail on scheduler jitter; or
 *   - a resource a limit was given for was not measured (`null` or absent; 0 is
 *     a reading): a limit nothing was held against has not been met; or
 *   - a baselined bench or row is missing from the run (coverage dropped).
 *
 * Times are compared only within one runner class; the baseline records the
 * class it was taken on and a run from another class is refused, not compared.
 * Min-of-N, not p95: on a shared runner the minimum is the figure that load
 * does not inflate. The ratio and floor are documented in docs/PERFORMANCE.md
 * ("Benchmark harness") and are the defaults below.
 *
 * Usage:
 *   node scripts/bench-compare.mjs --results <dir> --baseline <file>
 *        [--ratio 1.5] [--floor-us 50] [--resource-ratio 1.5]
 *        [--cpu-ratio 1.4] [--rss-ratio 1.5] [--disk-ratio 1.25] [--strict-new]
 *   node scripts/bench-compare.mjs --results <dir> --write-baseline <file>
 *
 * Exit codes: 0 no regression · 1 a regression · 2 the comparison could not run
 * (no baseline for this class, a class mismatch, a missing or malformed report).
 * "No baseline" is exit 2, never 0: a check that could not run must not read as
 * one that passed.
 */
import { existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const DEFAULT_RATIO = 1.5;
export const DEFAULT_FLOOR_US = 50;
export const SCHEMA = 1;
export const RESOURCE_METRIC_KEYS = /** @type {const} */ (["cpu_ms", "rss_kib", "disk_bytes"]);
export const PERSISTED_METRIC_KEYS = /** @type {const} */ ([
  "cpu_ms",
  "rss_kib",
  "disk_bytes",
  "noise_floor_ns",
]);
/** Benches whose committed baseline rows must carry all `PERSISTED_METRIC_KEYS`. */
export const RESOURCE_METRIC_REQUIRED_BENCHES = new Set([
  "fleet_coordination",
  "fleet_coordination_production",
]);

/**
 * Checks whether a committed baseline carries complete resource/noise-floor
 * metrics (`cpu_ms`, `rss_kib`, `disk_bytes`, `noise_floor_ns`) on every row
 * of benches that emit them (or all benches when `allBenches` is true), and
 * flags baselines explicitly marked `reseed_required: true`.
 * @param {any} baseline
 * @param {{ allBenches?: boolean }} [options]
 */
export function checkBaselineSchemaCompleteness(baseline, options = {}) {
  /** @type {{ bench: string, row: string, missingKeys: string[] }[]} */
  const missing = [];
  /** @type {string[]} */
  const issues = [];
  if (!baseline || baseline.schema !== SCHEMA || typeof baseline.benches !== "object") {
    issues.push("the baseline is not a schema-1 baseline file");
    return {
      complete: false,
      reseedRequired: false,
      reseedReason: null,
      missing,
      issues,
    };
  }
  const reseedRequired = baseline.reseed_required === true;
  const reseedReason = typeof baseline.reseed_reason === "string" ? baseline.reseed_reason : null;
  if (reseedRequired) {
    issues.push(
      `baseline ${baseline.runner_class ?? "unknown"} is marked reseed_required=true` +
        (reseedReason ? ` (${reseedReason})` : ""),
    );
  }
  for (const [bench, entry] of Object.entries(baseline.benches)) {
    if (!options.allBenches && !RESOURCE_METRIC_REQUIRED_BENCHES.has(bench)) continue;
    const rows = /** @type {any} */ (entry)?.rows ?? {};
    for (const [rowName, row] of Object.entries(rows)) {
      const metrics = /** @type {any} */ (row)?.metrics;
      const missingKeys = PERSISTED_METRIC_KEYS.filter(
        (key) => typeof metrics?.[key] !== "number" || !Number.isFinite(metrics[key]),
      );
      if (missingKeys.length > 0) {
        missing.push({ bench, row: rowName, missingKeys });
        issues.push(
          `${bench} / ${rowName}: stale baseline row missing required metrics (${missingKeys.join(", ")})`,
        );
      }
    }
  }
  return {
    complete: missing.length === 0 && !reseedRequired,
    reseedRequired,
    reseedReason,
    missing,
    issues,
  };
}

/** @param {unknown} error */
const messageOf = (error) => (error instanceof Error ? error.message : String(error));

/**
 * Recursively collect every `*.json` path under `dir`, sorted deterministically.
 * @param {string} dir
 * @returns {string[]}
 */
function collectJsonFiles(dir) {
  /** @type {string[]} */
  const found = [];
  for (const entry of readdirSync(dir, { withFileTypes: true }).sort((a, b) => a.name.localeCompare(b.name))) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      found.push(...collectJsonFiles(full));
    } else if (entry.isFile() && entry.name.endsWith(".json")) {
      found.push(full);
    }
  }
  return found;
}

/**
 * Read every `*.json` bench report in `dir` (including nested subdirectories
 * such as `extended/`).
 * @param {string} dir
 * @returns {Record<string, any>} keyed by bench name
 */
export function loadResults(dir) {
  if (!existsSync(dir)) throw new Error(`results directory ${dir} does not exist`);
  const files = collectJsonFiles(dir);
  if (files.length === 0) throw new Error(`no bench reports (*.json) in ${dir}`);
  /** @type {Record<string, any>} */
  const results = {};
  for (const file of files) {
    let report;
    try {
      report = JSON.parse(readFileSync(file, "utf8"));
    } catch (error) {
      throw new Error(`${file}: not valid JSON (${messageOf(error)})`);
    }
    validateReport(report, file);
    if (results[report.bench]) throw new Error(`${file}: a second report for bench ${report.bench}`);
    results[report.bench] = report;
  }
  return results;
}

/**
 * @param {any} report
 * @param {string} where
 */
export function validateReport(report, where) {
  if (!report || typeof report !== "object") throw new Error(`${where}: not an object`);
  if (report.schema !== SCHEMA) throw new Error(`${where}: schema ${report.schema}, expected ${SCHEMA}`);
  for (const field of ["bench", "runner_class", "os", "arch"]) {
    if (typeof report[field] !== "string" || report[field] === "") {
      throw new Error(`${where}: missing string field ${field}`);
    }
  }
  if (!Number.isInteger(report.cpu_count)) throw new Error(`${where}: missing cpu_count`);
  if (!report.rows || typeof report.rows !== "object" || Object.keys(report.rows).length === 0) {
    throw new Error(`${where}: no rows`);
  }
  for (const [name, row] of Object.entries(report.rows)) {
    if (!Number.isFinite(/** @type {any} */ (row).min_ns) || /** @type {any} */ (row).min_ns < 0) {
      throw new Error(`${where}: row ${name} has no min_ns`);
    }
  }
}

/**
 * Extracts persisted resource/telemetry metrics (`cpu_ms`, `rss_kib`,
 * `disk_bytes`, `noise_floor_ns`) from a row when present.
 * @param {any} row
 * @returns {Record<string, number> | null}
 */
function pickPersistedMetrics(row) {
  if (!row?.metrics || typeof row.metrics !== "object") return null;
  /** @type {Record<string, number>} */
  const picked = {};
  for (const key of PERSISTED_METRIC_KEYS) {
    const val = row.metrics[key];
    if (typeof val === "number" && Number.isFinite(val)) {
      picked[key] = val;
    }
  }
  return Object.keys(picked).length > 0 ? picked : null;
}

/**
 * Collapse a run into a committed baseline: the min, counters, and resource
 * metrics per row, and enough provenance to judge how much to trust it.
 * @param {Record<string, any>} results
 * @param {{ counterOnly?: boolean }} [options]
 */
export function buildBaseline(results, options = {}) {
  const reports = Object.values(results);
  const classes = new Set(reports.map((r) => r.runner_class));
  if (classes.size !== 1) throw new Error(`reports span runner classes ${[...classes].join(", ")}`);
  const sample = reports[0];
  const counterOnly = Boolean(options.counterOnly);
  /** @type {Record<string, any>} */
  const benches = {};
  for (const report of reports) {
    /** @type {Record<string, any>} */
    const rows = {};
    for (const [name, row] of Object.entries(report.rows)) {
      const r = /** @type {any} */ (row);
      const metrics = pickPersistedMetrics(r);
      rows[name] = {
        n: r.n,
        time_gated: counterOnly ? false : r.time_gated !== false,
        min_ns: counterOnly ? 1 : r.min_ns,
        counters: r.counters ?? {},
        ...(metrics ? { metrics } : {}),
      };
    }
    benches[report.bench] = {
      commit: report.commit ?? null,
      smoke: Boolean(report.smoke),
      cpu_count: report.cpu_count,
      load1: counterOnly ? null : (report.host?.start?.load?.value?.[0] ?? null),
      rows,
    };
  }
  return {
    schema: SCHEMA,
    runner_class: sample.runner_class,
    os: sample.os,
    arch: sample.arch,
    ...(counterOnly ? { counter_only: true } : {}),
    benches,
  };
}

/**
 * Extracts `noise_floor_ns` from a report if recorded in `methodology`, in
 * any row's `metrics`, or from paired `null A` / `null B` rows.
 * @param {any} report
 * @returns {number | null}
 */
function extractNoiseFloorNs(report) {
  if (typeof report.methodology?.noise_floor_ns === "number" && Number.isFinite(report.methodology.noise_floor_ns)) {
    return report.methodology.noise_floor_ns;
  }
  /** @type {number | null} */
  let maxFromMetrics = null;
  for (const row of Object.values(report.rows ?? {})) {
    const nf = /** @type {any} */ (row)?.metrics?.noise_floor_ns;
    if (typeof nf === "number" && Number.isFinite(nf)) {
      maxFromMetrics = maxFromMetrics === null ? nf : Math.max(maxFromMetrics, nf);
    }
  }
  if (maxFromMetrics !== null) return maxFromMetrics;
  // Fall back to paired null A / null B rows if present.
  const entries = Object.entries(report.rows ?? {});
  /** @type {Map<string, { a?: number, b?: number }>} */
  const pairs = new Map();
  for (const [name, row] of entries) {
    const m = /^(.*?)\bnull\s+([AB])\b(.*)$/i.exec(name);
    if (!m) continue;
    const key = `${m[1].trim()}|${m[3].trim()}`;
    const slot = pairs.get(key) ?? {};
    const minNs = /** @type {any} */ (row)?.min_ns;
    if (Number.isFinite(minNs)) {
      if (m[2].toUpperCase() === "A") slot.a = minNs;
      else slot.b = minNs;
      pairs.set(key, slot);
    }
  }
  let maxPairDiff = null;
  for (const { a, b } of pairs.values()) {
    if (a !== undefined && b !== undefined) {
      const diff = Math.abs(a - b);
      maxPairDiff = maxPairDiff === null ? diff : Math.max(maxPairDiff, diff);
    }
  }
  return maxPairDiff;
}

/**
 * @typedef {{
 *   ratio?: number,
 *   floorUs?: number,
 *   strictNew?: boolean,
 *   requireCompleteMetrics?: boolean,
 *   resourceRatio?: number,
 *   cpuRatio?: number,
 *   rssRatio?: number,
 *   diskRatio?: number,
 * }} Options
 * @typedef {{
 *   where: string,
 *   metric: string,
 *   baseline: number,
 *   current: number,
 *   delta: number,
 *   ratio: number | null,
 * }} ResourceDelta
 * @typedef {{
 *   benches: number,
 *   rows: number,
 *   max_p95_ns: number | null,
 *   max_spread_ns: number | null,
 *   max_noise_floor_ns: number | null,
 *   resource_deltas: ResourceDelta[],
 * }} CompareSummary
 * @typedef {{ code: 0 | 1 | 2, failures: string[], notes: string[], summary: CompareSummary }} Verdict
 */

/**
 * @param {any} baseline
 * @param {Record<string, any>} results
 * @param {Options} [options]
 * @returns {Verdict}
 */
export function compare(baseline, results, options = {}) {
  const ratio = options.ratio ?? DEFAULT_RATIO;
  const floorNs = (options.floorUs ?? DEFAULT_FLOOR_US) * 1000;
  /** @type {Record<(typeof RESOURCE_METRIC_KEYS)[number], number | undefined>} */
  const metricLimits = {
    cpu_ms: options.cpuRatio ?? options.resourceRatio,
    rss_kib: options.rssRatio ?? options.resourceRatio,
    disk_bytes: options.diskRatio ?? options.resourceRatio,
  };
  /** @type {string[]} */
  const failures = [];
  /** @type {string[]} */
  const notes = [];
  /** @type {CompareSummary} */
  const summary = {
    benches: Object.keys(results).length,
    rows: Object.values(results).reduce((n, r) => n + Object.keys(r.rows ?? {}).length, 0),
    max_p95_ns: null,
    max_spread_ns: null,
    max_noise_floor_ns: null,
    resource_deltas: [],
  };
  if (!baseline || baseline.schema !== SCHEMA || typeof baseline.benches !== "object") {
    return { code: 2, failures: ["the baseline is not a schema-1 baseline file"], notes, summary };
  }
  const completeness = checkBaselineSchemaCompleteness(baseline);
  if (options.requireCompleteMetrics && !completeness.complete) {
    return { code: 2, failures: completeness.issues, notes, summary };
  }
  if (completeness.reseedRequired) {
    notes.push(
      `baseline ${baseline.runner_class ?? "unknown"} is marked reseed_required=true` +
        (completeness.reseedReason ? ` (${completeness.reseedReason})` : ""),
    );
  }
  for (const report of Object.values(results)) {
    if (report.runner_class !== baseline.runner_class) {
      return {
        code: 2,
        failures: [
          `runner class mismatch: the baseline is for ${baseline.runner_class}, bench ${report.bench} ran on ${report.runner_class}. ` +
            `Times are only comparable within one class; seed a baseline for ${report.runner_class} instead.`,
        ],
        notes,
        summary,
      };
    }
  }
  for (const report of Object.values(results)) {
    const nf = extractNoiseFloorNs(report);
    if (nf !== null) {
      summary.max_noise_floor_ns =
        summary.max_noise_floor_ns === null ? nf : Math.max(summary.max_noise_floor_ns, nf);
    }
    for (const row of Object.values(report.rows ?? {})) {
      const r = /** @type {any} */ (row);
      const p95 = Number.isFinite(r.p95_ns) ? r.p95_ns : null;
      const spread = Number.isFinite(r.spread_ns)
        ? r.spread_ns
        : p95 !== null && Number.isFinite(r.min_ns)
          ? Math.max(0, p95 - r.min_ns)
          : null;
      if (p95 !== null) {
        summary.max_p95_ns = summary.max_p95_ns === null ? p95 : Math.max(summary.max_p95_ns, p95);
      }
      if (spread !== null) {
        summary.max_spread_ns =
          summary.max_spread_ns === null ? spread : Math.max(summary.max_spread_ns, spread);
      }
    }
  }
  const counterOnlyBaseline = baseline.counter_only === true;
  for (const [bench, base] of Object.entries(baseline.benches)) {
    const run = results[bench];
    if (!run) {
      failures.push(`${bench}: baselined but produced no report in this run`);
      continue;
    }
    const benchNoiseFloor = extractNoiseFloorNs(run);
    const load1 = run.host?.start?.load?.value?.[0];
    if (typeof load1 === "number" && run.cpu_count > 0 && load1 / run.cpu_count > 1) {
      notes.push(
        `${bench}: host load ${load1.toFixed(1)} on ${run.cpu_count} cpus; wall-clock rows are inflated, counters are not`,
      );
    }
    for (const [name, baseRow] of Object.entries(/** @type {any} */ (base).rows)) {
      const row = run.rows[name];
      const where = `${bench} / ${name}`;
      if (!row) {
        failures.push(`${where}: baselined row is missing from this run`);
        continue;
      }
      const b = /** @type {any} */ (baseRow);
      const counters = new Set([...Object.keys(b.counters ?? {}), ...Object.keys(row.counters ?? {})]);
      for (const key of [...counters].sort()) {
        const was = b.counters?.[key];
        const now = row.counters?.[key];
        if (was !== now) failures.push(`${where}: work counter ${key} changed ${was ?? "(absent)"} -> ${now ?? "(absent)"}`);
      }
      if (!counterOnlyBaseline && b.time_gated !== false && row.time_gated !== false) {
        const grew = row.min_ns - b.min_ns;
        if (row.min_ns > b.min_ns * ratio && grew > floorNs) {
          const telemetry = [];
          if (Number.isFinite(row.p95_ns)) telemetry.push(`p95_ns=${row.p95_ns} (${fmt(row.p95_ns)})`);
          const spreadNs = Number.isFinite(row.spread_ns)
            ? row.spread_ns
            : Number.isFinite(row.p95_ns)
              ? Math.max(0, row.p95_ns - row.min_ns)
              : null;
          if (spreadNs !== null) telemetry.push(`spread_ns=${spreadNs} (${fmt(spreadNs)})`);
          const rowNf = Number.isFinite(row.metrics?.noise_floor_ns)
            ? row.metrics.noise_floor_ns
            : benchNoiseFloor;
          if (rowNf !== null) telemetry.push(`noise_floor_ns=${Math.round(rowNf)} (${fmt(rowNf)})`);
          const extra = telemetry.length > 0 ? `; ${telemetry.join(", ")}` : "";
          failures.push(
            `${where}: min-of-${row.n} ${fmt(row.min_ns)} vs baseline ${fmt(b.min_ns)} ` +
              `(${(row.min_ns / b.min_ns).toFixed(2)}x, limit ${ratio}x and ${fmt(floorNs)} absolute${extra})`,
          );
        }
      }
      for (const key of RESOURCE_METRIC_KEYS) {
        const now = row.metrics?.[key];
        const expected = Number.isFinite(b.metrics?.[key]) || now === null;
        if (metricLimits[key] !== undefined && expected && !Number.isFinite(now)) {
          failures.push(`${where}: resource ${key} was not measured (${now ?? "absent"}), limit ${metricLimits[key]}x`);
        }
      }
      if (b.metrics && typeof b.metrics === "object" && row.metrics && typeof row.metrics === "object") {
        /** @type {string[]} */
        const deltaParts = [];
        for (const key of PERSISTED_METRIC_KEYS) {
          const baseVal = b.metrics[key];
          const curVal = row.metrics[key];
          if (
            typeof baseVal === "number" &&
            Number.isFinite(baseVal) &&
            typeof curVal === "number" &&
            Number.isFinite(curVal)
          ) {
            const delta = curVal - baseVal;
            const curRatio = baseVal > 0 ? curVal / baseVal : null;
            summary.resource_deltas.push({
              where,
              metric: key,
              baseline: baseVal,
              current: curVal,
              delta,
              ratio: curRatio,
            });
            const pctStr = curRatio !== null ? `${curRatio.toFixed(2)}x` : "n/a";
            deltaParts.push(`${key} ${fmtMetric(key, baseVal)} -> ${fmtMetric(key, curVal)} (${pctStr})`);
            const limit = RESOURCE_METRIC_KEYS.includes(/** @type {any} */ (key))
              ? metricLimits[/** @type {(typeof RESOURCE_METRIC_KEYS)[number]} */ (key)]
              : undefined;
            if (limit !== undefined && baseVal > 0 && curVal > baseVal * limit) {
              failures.push(
                `${where}: resource ${key} ${fmtMetric(key, curVal)} vs baseline ${fmtMetric(key, baseVal)} ` +
                  `(${(curVal / baseVal).toFixed(2)}x, limit ${limit}x)`,
              );
            }
          }
        }
        if (deltaParts.length > 0) {
          notes.push(`${where}: resource deltas ${deltaParts.join(", ")}`);
        }
      }
    }
    for (const name of Object.keys(run.rows)) {
      if (!(/** @type {any} */ (base).rows[name])) {
        const line = `${bench} / ${name}: no baseline for this row`;
        if (options.strictNew) failures.push(line);
        else notes.push(line);
      }
    }
  }
  for (const bench of Object.keys(results)) {
    if (!baseline.benches[bench]) {
      const line = `${bench}: ran but has no baseline`;
      if (options.strictNew) failures.push(line);
      else notes.push(line);
    }
    const report = results[bench];
    if (report.competitor_rows !== undefined) {
      if (!report.competitor_rows || typeof report.competitor_rows !== "object" || Array.isArray(report.competitor_rows)) {
        failures.push(`${bench}: competitor_rows must be an object when present`);
      } else {
        for (const [compName, compRow] of Object.entries(report.competitor_rows)) {
          const metrics = /** @type {any} */ (compRow)?.metrics;
          for (const key of PERSISTED_METRIC_KEYS) {
            const val = metrics?.[key];
            if (typeof val !== "number" || !Number.isFinite(val) || val <= 0) {
              failures.push(
                `${bench} / competitor_rows / ${compName}: missing or non-positive metric ${key} (${val ?? "absent"})`,
              );
            }
          }
        }
      }
    }
  }
  return { code: failures.length > 0 ? 1 : 0, failures, notes, summary };
}

/** @param {number} ns */
function fmt(ns) {
  if (ns >= 1e9) return `${(ns / 1e9).toFixed(2)}s`;
  if (ns >= 1e6) return `${(ns / 1e6).toFixed(2)}ms`;
  if (ns >= 1e3) return `${(ns / 1e3).toFixed(1)}us`;
  return `${ns}ns`;
}

/**
 * @param {string} key
 * @param {number} value
 */
function fmtMetric(key, value) {
  if (key === "noise_floor_ns") return fmt(value);
  if (key === "cpu_ms") return `${value.toFixed(2)}ms`;
  if (key === "rss_kib") return `${Math.round(value)}KiB`;
  if (key === "disk_bytes") return `${Math.round(value)}B`;
  return value.toFixed(2);
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  /** @type {{ results?: string, baseline?: string, writeBaseline?: string, checkBaseline?: string, ratio?: number, floorUs?: number, resourceRatio?: number, cpuRatio?: number, rssRatio?: number, diskRatio?: number, strictNew: boolean, requireCompleteMetrics: boolean, counterOnly: boolean }} */
  const out = { strictNew: false, requireCompleteMetrics: false, counterOnly: false };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const value = () => {
      const next = argv[(i += 1)];
      if (next === undefined) throw new Error(`${arg} needs a value`);
      return next;
    };
    if (arg === "--results") out.results = value();
    else if (arg === "--baseline") out.baseline = value();
    else if (arg === "--write-baseline") out.writeBaseline = value();
    else if (arg === "--check-baseline") out.checkBaseline = value();
    else if (arg === "--ratio") out.ratio = Number(value());
    else if (arg === "--floor-us") out.floorUs = Number(value());
    else if (arg === "--resource-ratio") out.resourceRatio = Number(value());
    else if (arg === "--cpu-ratio") out.cpuRatio = Number(value());
    else if (arg === "--rss-ratio") out.rssRatio = Number(value());
    else if (arg === "--disk-ratio") out.diskRatio = Number(value());
    else if (arg === "--strict-new") out.strictNew = true;
    else if (arg === "--require-complete-metrics") out.requireCompleteMetrics = true;
    else if (arg === "--counter-only") out.counterOnly = true;
    else throw new Error(`unknown argument ${arg}`);
  }
  if (out.checkBaseline) {
    if (out.baseline || out.writeBaseline || out.results) {
      throw new Error("--check-baseline cannot be combined with --results, --baseline, or --write-baseline");
    }
    return out;
  }
  if (!out.results) throw new Error("--results <dir> is required");
  if (Boolean(out.baseline) === Boolean(out.writeBaseline)) {
    throw new Error("exactly one of --baseline <file> or --write-baseline <file> is required");
  }
  const flagNames = /** @type {const} */ ({
    ratio: "ratio",
    floorUs: "floor-us",
    resourceRatio: "resource-ratio",
    cpuRatio: "cpu-ratio",
    rssRatio: "rss-ratio",
    diskRatio: "disk-ratio",
  });
  for (const key of /** @type {const} */ ([
    "ratio",
    "floorUs",
    "resourceRatio",
    "cpuRatio",
    "rssRatio",
    "diskRatio",
  ])) {
    if (out[key] !== undefined && !(Number.isFinite(out[key]) && out[key] > 0)) {
      throw new Error(`--${flagNames[key]} must be positive`);
    }
  }
  return out;
}

/** @param {CompareSummary} summary */
export function formatTelemetrySummary(summary) {
  const parts = [];
  parts.push(
    summary.max_p95_ns !== null
      ? `p95_ns=${summary.max_p95_ns} (${fmt(summary.max_p95_ns)})`
      : "p95_ns=n/a",
  );
  parts.push(
    summary.max_spread_ns !== null
      ? `spread_ns=${summary.max_spread_ns} (${fmt(summary.max_spread_ns)})`
      : "spread_ns=n/a",
  );
  parts.push(
    summary.max_noise_floor_ns !== null
      ? `noise_floor_ns=${Math.round(summary.max_noise_floor_ns)} (${fmt(summary.max_noise_floor_ns)})`
      : "noise_floor_ns=n/a",
  );
  return `summary: max ${parts.join(" · ")}`;
}

/** @param {string[]} argv */
export function main(argv) {
  let args;
  try {
    args = parseArgs(argv);
  } catch (error) {
    console.error(`bench-compare: ${messageOf(error)}`);
    return 2;
  }
  if (args.checkBaseline) {
    if (!existsSync(args.checkBaseline)) {
      console.error(`bench-compare: baseline ${args.checkBaseline} does not exist`);
      return 2;
    }
    let baseline;
    try {
      baseline = JSON.parse(readFileSync(args.checkBaseline, "utf8"));
    } catch (error) {
      console.error(`bench-compare: ${args.checkBaseline}: ${messageOf(error)}`);
      return 2;
    }
    const completeness = checkBaselineSchemaCompleteness(baseline);
    if (!completeness.complete) {
      for (const issue of completeness.issues) console.error(`FAIL: ${issue}`);
      return 1;
    }
    console.log(`OK: baseline ${args.checkBaseline} (${baseline.runner_class}) has complete resource and noise-floor metrics`);
    return 0;
  }
  let results;
  try {
    results = loadResults(/** @type {string} */ (args.results));
  } catch (error) {
    console.error(`bench-compare: ${messageOf(error)}`);
    return 2;
  }
  if (args.writeBaseline) {
    try {
      const baseline = buildBaseline(results, { counterOnly: args.counterOnly });
      mkdirSync(path.dirname(args.writeBaseline), { recursive: true });
      writeFileSync(args.writeBaseline, `${JSON.stringify(baseline, null, 2)}\n`);
      const rows = Object.values(baseline.benches).reduce((n, b) => n + Object.keys(b.rows).length, 0);
      console.log(`bench-compare: wrote ${args.writeBaseline} (${Object.keys(baseline.benches).length} benches, ${rows} rows, class ${baseline.runner_class}${args.counterOnly ? ", counter-only" : ""})`);
      return 0;
    } catch (error) {
      console.error(`bench-compare: ${messageOf(error)}`);
      return 2;
    }
  }
  const baselinePath = /** @type {string} */ (args.baseline);
  if (!existsSync(baselinePath)) {
    const class_ = Object.values(results)[0]?.runner_class ?? "unknown";
    console.error(
      `bench-compare: NO BASELINE for runner class ${class_} (${baselinePath} does not exist). ` +
        `Nothing was compared. Seed it from this run: node scripts/bench-compare.mjs --results <dir> --write-baseline ${baselinePath}`,
    );
    return 2;
  }
  let baseline;
  try {
    baseline = JSON.parse(readFileSync(baselinePath, "utf8"));
  } catch (error) {
    console.error(`bench-compare: ${baselinePath}: ${messageOf(error)}`);
    return 2;
  }
  const verdict = compare(baseline, results, {
    ratio: args.ratio,
    floorUs: args.floorUs,
    resourceRatio: args.resourceRatio,
    cpuRatio: args.cpuRatio,
    rssRatio: args.rssRatio,
    diskRatio: args.diskRatio,
    strictNew: args.strictNew,
    requireCompleteMetrics: args.requireCompleteMetrics,
  });
  for (const note of verdict.notes) console.log(`note: ${note}`);
  for (const failure of verdict.failures) console.error(`FAIL: ${failure}`);
  console.log(formatTelemetrySummary(verdict.summary));
  if (verdict.code === 0) {
    const rows = Object.values(results).reduce((n, r) => n + Object.keys(r.rows).length, 0);
    console.log(`OK: ${Object.keys(results).length} benches, ${rows} rows within ${args.ratio ?? DEFAULT_RATIO}x of baseline ${baseline.runner_class}`);
  }
  return verdict.code;
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) {
  process.exitCode = main(process.argv.slice(2));
}
