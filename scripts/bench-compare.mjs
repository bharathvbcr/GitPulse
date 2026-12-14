#!/usr/bin/env node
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
 *        [--ratio 1.5] [--floor-us 50] [--strict-new]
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
export const DEFAULT_MAX_WALL_OVERHEAD = 0.15;
export const DEFAULT_MAX_DISK_OVERHEAD = 0.15;
export const DEFAULT_MAX_SPREAD = 0.05;
export const SCHEMA = 1;

/** @param {unknown} error */
const messageOf = (error) => (error instanceof Error ? error.message : String(error));

/**
 * Read every `*.json` bench report in `dir`.
 * @param {string} dir
 * @returns {Record<string, any>} keyed by bench name
 */
export function loadResults(dir) {
  if (!existsSync(dir)) throw new Error(`results directory ${dir} does not exist`);
  const files = readdirSync(dir).filter((name) => name.endsWith(".json")).sort();
  if (files.length === 0) throw new Error(`no bench reports (*.json) in ${dir}`);
  /** @type {Record<string, any>} */
  const results = {};
  for (const name of files) {
    const file = path.join(dir, name);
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
 * Collapse a run into a committed baseline: the min and counters per row, and
 * enough provenance to judge how much to trust it.
 * @param {Record<string, any>} results
 */
export function buildBaseline(results) {
  const reports = Object.values(results);
  const classes = new Set(reports.map((r) => r.runner_class));
  if (classes.size !== 1) throw new Error(`reports span runner classes ${[...classes].join(", ")}`);
  const sample = reports[0];
  /** @type {Record<string, any>} */
  const benches = {};
  for (const report of reports) {
    /** @type {Record<string, any>} */
    const rows = {};
    for (const [name, row] of Object.entries(report.rows)) {
      const r = /** @type {any} */ (row);
      rows[name] = {
        n: r.n,
        time_gated: r.time_gated !== false,
        min_ns: r.min_ns,
        counters: r.counters ?? {},
      };
    }
    benches[report.bench] = {
      commit: report.commit ?? null,
      smoke: Boolean(report.smoke),
      cpu_count: report.cpu_count,
      load1: report.host?.start?.load?.value?.[0] ?? null,
      rows,
    };
  }
  return {
    schema: SCHEMA,
    runner_class: sample.runner_class,
    os: sample.os,
    arch: sample.arch,
    benches,
  };
}

/**
 * @typedef {{ ratio?: number, floorUs?: number, strictNew?: boolean }} Options
 * @typedef {{ code: 0 | 1 | 2, failures: string[], notes: string[] }} Verdict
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
  /** @type {string[]} */
  const failures = [];
  /** @type {string[]} */
  const notes = [];
  if (!baseline || baseline.schema !== SCHEMA || typeof baseline.benches !== "object") {
    return { code: 2, failures: ["the baseline is not a schema-1 baseline file"], notes };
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
      };
    }
  }
  for (const [bench, base] of Object.entries(baseline.benches)) {
    const run = results[bench];
    if (!run) {
      failures.push(`${bench}: baselined but produced no report in this run`);
      continue;
    }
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
      if (b.time_gated !== false && row.time_gated !== false) {
        const grew = row.min_ns - b.min_ns;
        if (row.min_ns > b.min_ns * ratio && grew > floorNs) {
          failures.push(
            `${where}: min-of-${row.n} ${fmt(row.min_ns)} vs baseline ${fmt(b.min_ns)} ` +
              `(${(row.min_ns / b.min_ns).toFixed(2)}x, limit ${ratio}x and ${fmt(floorNs)} absolute)`,
          );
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
  }
  return { code: failures.length > 0 ? 1 : 0, failures, notes };
}

/**
 * Evaluate Waylode's multi-agent replay falsification thresholds on a
 * `multi_agent_replay` schema-1 report.
 *
 * For every lane count N with `replay N=<N> {waylode,plain_worktree,shared_checkout}`:
 *   1. Waylode must beat shared checkout on `lanes_per_min`.
 *   2. Waylode p50 wall time must stay within `maxWallOverhead` (default 15%)
 *      of plain `git worktree`, unless Waylode's `failure_rate` is strictly lower.
 *   3. Waylode `disk_delta_bytes` must stay within `maxDiskOverhead` (default 15%)
 *      of plain `git worktree`, unless Waylode's `failure_rate` is strictly lower.
 *
 * @param {any} report
 * @param {{ maxWallOverhead?: number, maxDiskOverhead?: number }} [options]
 */
export function evaluateReplayFalsification(report, options = {}) {
  const maxWallOverhead = options.maxWallOverhead ?? DEFAULT_MAX_WALL_OVERHEAD;
  const maxDiskOverhead = options.maxDiskOverhead ?? DEFAULT_MAX_DISK_OVERHEAD;
  /** @type {string[]} */
  const failures = [];
  /** @type {any[]} */
  const checks = [];
  if (!report || !report.rows || typeof report.rows !== "object") {
    return { ok: false, failures: ["multi_agent_replay report has no rows"], checks };
  }
  /** @type {Map<number, Record<string, any>>} */
  const byLanes = new Map();
  for (const [name, row] of Object.entries(report.rows)) {
    const match = /^replay N=(\d+) (waylode|plain_worktree|shared_checkout)$/.exec(name);
    if (!match) continue;
    const lanes = Number(match[1]);
    const arm = match[2];
    if (!byLanes.has(lanes)) byLanes.set(lanes, {});
    /** @type {Record<string, any>} */ (byLanes.get(lanes))[arm] = row;
  }
  if (byLanes.size === 0) {
    return { ok: false, failures: ["multi_agent_replay report contains no replay N=<N> <arm> rows"], checks };
  }
  for (const lanes of [...byLanes.keys()].sort((a, b) => a - b)) {
    const arms = /** @type {Record<string, any>} */ (byLanes.get(lanes));
    const missing = ["waylode", "plain_worktree", "shared_checkout"].filter((arm) => !arms[arm]);
    if (missing.length > 0) {
      failures.push(`replay N=${lanes}: missing arm(s) ${missing.join(", ")}`);
      continue;
    }
    const w = arms.waylode;
    const p = arms.plain_worktree;
    const s = arms.shared_checkout;

    const wLpm = Number(w.metrics?.lanes_per_min ?? NaN);
    const sLpm = Number(s.metrics?.lanes_per_min ?? NaN);
    const pLpm = Number(p.metrics?.lanes_per_min ?? NaN);
    const wFail = Number(w.metrics?.failure_rate ?? 0);
    const pFail = Number(p.metrics?.failure_rate ?? 0);
    const sFail = Number(s.metrics?.failure_rate ?? 0);
    const wWall = Number(w.p50_ns ?? w.min_ns);
    const pWall = Number(p.p50_ns ?? p.min_ns);
    const wDisk = Number(w.metrics?.disk_delta_bytes ?? 0);
    const pDisk = Number(p.metrics?.disk_delta_bytes ?? 0);

    const lowerFailureRate = wFail < pFail;
    const beatsShared = Number.isFinite(wLpm) && Number.isFinite(sLpm) && wLpm > sLpm;
    if (!beatsShared) {
      failures.push(
        `replay N=${lanes}: waylode lanes/min (${Number.isFinite(wLpm) ? wLpm.toFixed(2) : "NaN"}) ` +
          `did not beat shared_checkout (${Number.isFinite(sLpm) ? sLpm.toFixed(2) : "NaN"})`,
      );
    }

    const wallRatio = pWall > 0 ? wWall / pWall : wWall === 0 ? 1 : Infinity;
    const wallOk = lowerFailureRate || wallRatio <= 1 + maxWallOverhead;
    if (!wallOk) {
      failures.push(
        `replay N=${lanes}: waylode p50 wall time ${fmt(wWall)} exceeds plain_worktree ${fmt(pWall)} ` +
          `by ${((wallRatio - 1) * 100).toFixed(1)}% (limit ${(maxWallOverhead * 100).toFixed(0)}%, failure_rate ${wFail.toFixed(2)} vs ${pFail.toFixed(2)})`,
      );
    }

    const diskRatio = pDisk > 0 ? wDisk / pDisk : wDisk === 0 ? 1 : Infinity;
    const diskOk = lowerFailureRate || diskRatio <= 1 + maxDiskOverhead;
    if (!diskOk) {
      failures.push(
        `replay N=${lanes}: waylode disk_delta_bytes ${fmtBytes(wDisk)} exceeds plain_worktree ${fmtBytes(pDisk)} ` +
          `by ${((diskRatio - 1) * 100).toFixed(1)}% (limit ${(maxDiskOverhead * 100).toFixed(0)}%, failure_rate ${wFail.toFixed(2)} vs ${pFail.toFixed(2)})`,
      );
    }

    checks.push({
      lanes,
      waylode: { lanes_per_min: wLpm, p50_ns: wWall, disk_delta_bytes: wDisk, failure_rate: wFail },
      plain_worktree: { lanes_per_min: pLpm, p50_ns: pWall, disk_delta_bytes: pDisk, failure_rate: pFail },
      shared_checkout: { lanes_per_min: sLpm, p50_ns: Number(s.p50_ns ?? s.min_ns), disk_delta_bytes: Number(s.metrics?.disk_delta_bytes ?? 0), failure_rate: sFail },
      beats_shared_lpm: beatsShared,
      wall_ratio_vs_plain: wallRatio,
      disk_ratio_vs_plain: diskRatio,
      failure_rate_dropped: lowerFailureRate,
      passed: beatsShared && wallOk && diskOk,
    });
  }
  return { ok: failures.length === 0, failures, checks };
}

/**
 * Compare two back-to-back runs of the same bench and verify that both min and
 * p50 wall time stay strictly under `maxSpread` (default 5%).
 *
 * @param {any} reportA
 * @param {any} reportB
 * @param {number} [maxSpread]
 */
export function compareRepeatability(reportA, reportB, maxSpread = DEFAULT_MAX_SPREAD) {
  /** @type {string[]} */
  const failures = [];
  /** @type {any[]} */
  const rows = [];
  if (!reportA || !reportB || reportA.bench !== reportB.bench) {
    return {
      ok: false,
      max_spread: maxSpread,
      failures: [
        `repeatability reports do not match (${reportA?.bench ?? "missing"} vs ${reportB?.bench ?? "missing"})`,
      ],
      rows,
    };
  }
  const spreadOf = (a, b) => {
    const lo = Math.min(a, b);
    if (lo <= 0) return a === b ? 0 : Infinity;
    return Math.abs(a - b) / lo;
  };
  for (const [name, rowA] of Object.entries(reportA.rows ?? {})) {
    const rowB = reportB.rows?.[name];
    if (!rowB) {
      failures.push(`repeatability ${reportA.bench} / ${name}: missing in second run`);
      continue;
    }
    const a = /** @type {any} */ (rowA);
    const b = /** @type {any} */ (rowB);
    const minSpread = spreadOf(a.min_ns, b.min_ns);
    const p50A = a.p50_ns ?? a.min_ns;
    const p50B = b.p50_ns ?? b.min_ns;
    const p50Spread = spreadOf(p50A, p50B);
    const passed = minSpread < maxSpread && p50Spread < maxSpread;
    if (!passed) {
      failures.push(
        `repeatability ${reportA.bench} / ${name}: spread min=${(minSpread * 100).toFixed(2)}% ` +
          `p50=${(p50Spread * 100).toFixed(2)}% (limit < ${(maxSpread * 100).toFixed(1)}%)`,
      );
    }
    rows.push({
      row: name,
      min_a_ns: a.min_ns,
      min_b_ns: b.min_ns,
      min_spread: minSpread,
      p50_a_ns: p50A,
      p50_b_ns: p50B,
      p50_spread: p50Spread,
      passed,
    });
  }
  return { ok: failures.length === 0, bench: reportA.bench, max_spread: maxSpread, failures, rows };
}

/** @param {number} bytes */
function fmtBytes(bytes) {
  if (!Number.isFinite(bytes)) return "n/a";
  if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(2)} GiB`;
  if (bytes >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(2)} MiB`;
  if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  return `${Math.round(bytes)} B`;
}

/**
 * Build a versioned schema-1 JSON summary artifact for release-readiness gating.
 * @param {{ results: Record<string, any>, verdict?: Verdict | null, falsification?: any, repeatability?: any }} input
 */
export function buildSummaryArtifact({ results, verdict = null, falsification = null, repeatability = null }) {
  const reports = Object.values(results);
  const sample = reports[0] ?? {};
  const allOk =
    (verdict ? verdict.code === 0 : true) &&
    (falsification ? Boolean(falsification.ok) : true) &&
    (repeatability ? Boolean(repeatability.ok) : true);
  return {
    schema: SCHEMA,
    kind: "waylode-bench-scorecard",
    runner_class: sample.runner_class ?? "unknown",
    os: sample.os ?? "unknown",
    arch: sample.arch ?? "unknown",
    cpu_count: sample.cpu_count ?? null,
    commit: sample.commit ?? null,
    verdict: allOk ? "pass" : "fail",
    baseline_compare: verdict,
    falsification,
    repeatability,
    benches: Object.fromEntries(
      reports.map((r) => [
        r.bench,
        {
          smoke: Boolean(r.smoke),
          wall_seconds: r.wall_seconds ?? null,
          load1_start: r.host?.start?.load?.value?.[0] ?? null,
          load1_end: r.host?.end?.load?.value?.[0] ?? null,
          rows: r.rows,
        },
      ]),
    ),
  };
}

/**
 * Render a human-readable Markdown scorecard from benchmark results and checks.
 * @param {{ results: Record<string, any>, verdict?: Verdict | null, falsification?: any, repeatability?: any }} input
 */
export function renderScorecard({ results, verdict = null, falsification = null, repeatability = null }) {
  const reports = Object.values(results);
  const sample = reports[0] ?? {};
  const allOk =
    (verdict ? verdict.code === 0 : true) &&
    (falsification ? Boolean(falsification.ok) : true) &&
    (repeatability ? Boolean(repeatability.ok) : true);
  const lines = [
    `# Waylode Multi-Agent Benchmark Scorecard`,
    ``,
    `- **Verdict**: ${allOk ? "PASS" : "FAIL"}`,
    `- **Runner class**: \`${sample.runner_class ?? "unknown"}\` (${sample.os ?? "?"}/${sample.arch ?? "?"}, ${sample.cpu_count ?? "?"} CPUs)`,
    `- **Commit**: \`${sample.commit ?? "unknown"}\``,
    ``,
  ];

  if (results.worktree_create) {
    lines.push(`## worktree_create`, ``, `| Row | n | min | p50 | p95 | max |`, `| --- | ---: | ---: | ---: | ---: | ---: |`);
    for (const [name, row] of Object.entries(results.worktree_create.rows)) {
      const r = /** @type {any} */ (row);
      lines.push(`| ${name} | ${r.n} | ${fmt(r.min_ns)} | ${fmt(r.p50_ns ?? r.min_ns)} | ${fmt(r.p95_ns ?? r.min_ns)} | ${fmt(r.max_ns ?? r.min_ns)} |`);
    }
    lines.push(``);
  }

  if (repeatability) {
    lines.push(
      `## Quiet-Runner Repeatability (${repeatability.ok ? "PASS" : "FAIL"}, limit < ${(repeatability.max_spread * 100).toFixed(1)}%)`,
      ``,
      `| Row | min A | min B | min spread | p50 A | p50 B | p50 spread | Status |`,
      `| --- | ---: | ---: | ---: | ---: | ---: | ---: | --- |`,
    );
    for (const row of repeatability.rows) {
      lines.push(
        `| ${row.row} | ${fmt(row.min_a_ns)} | ${fmt(row.min_b_ns)} | ${(row.min_spread * 100).toFixed(2)}% | ` +
          `${fmt(row.p50_a_ns)} | ${fmt(row.p50_b_ns)} | ${(row.p50_spread * 100).toFixed(2)}% | ${row.passed ? "PASS" : "FAIL"} |`,
      );
    }
    lines.push(``);
  }

  if (results.multi_agent_replay) {
    lines.push(
      `## Multi-Agent Replay Suite`,
      ``,
      `| Row | n | min | p50 | lanes/min | failure rate | APFS df delta | overlay (ms) | slot wait (ms) |`,
      `| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |`,
    );
    for (const [name, row] of Object.entries(results.multi_agent_replay.rows)) {
      const r = /** @type {any} */ (row);
      const m = r.metrics ?? {};
      lines.push(
        `| ${name} | ${r.n} | ${fmt(r.min_ns)} | ${fmt(r.p50_ns ?? r.min_ns)} | ` +
          `${Number(m.lanes_per_min ?? 0).toFixed(2)} | ${(Number(m.failure_rate ?? 0) * 100).toFixed(1)}% | ` +
          `${fmtBytes(Number(m.disk_delta_bytes ?? 0))} | ${Number(m.t_overlay_ms ?? 0).toFixed(1)} | ${Number(m.t_slot_wait_ms ?? 0).toFixed(1)} |`,
      );
    }
    lines.push(``);
  }

  if (falsification) {
    lines.push(
      `## Falsification Thresholds (${falsification.ok ? "PASS" : "FAIL"})`,
      ``,
      `| Lanes (N) | Waylode lanes/min | Shared lanes/min | Wall vs plain | Disk vs plain | Failure rate dropped | Status |`,
      `| ---: | ---: | ---: | ---: | ---: | --- | --- |`,
    );
    for (const c of falsification.checks) {
      lines.push(
        `| ${c.lanes} | ${c.waylode.lanes_per_min.toFixed(2)} | ${c.shared_checkout.lanes_per_min.toFixed(2)} | ` +
          `${(c.wall_ratio_vs_plain * 100).toFixed(1)}% | ${(c.disk_ratio_vs_plain * 100).toFixed(1)}% | ` +
          `${c.failure_rate_dropped ? "yes" : "no"} | ${c.passed ? "PASS" : "FAIL"} |`,
      );
    }
    if (falsification.failures.length > 0) {
      lines.push(``, `### Failures`, ``);
      for (const f of falsification.failures) lines.push(`- ${f}`);
    }
    lines.push(``);
  }

  if (verdict && verdict.failures.length > 0) {
    lines.push(`## Baseline Comparison Failures`, ``);
    for (const f of verdict.failures) lines.push(`- ${f}`);
    lines.push(``);
  }

  return `${lines.join("\n")}\n`;
}

/** @param {number} ns */
function fmt(ns) {
  if (ns >= 1e9) return `${(ns / 1e9).toFixed(2)}s`;
  if (ns >= 1e6) return `${(ns / 1e6).toFixed(2)}ms`;
  if (ns >= 1e3) return `${(ns / 1e3).toFixed(1)}us`;
  return `${ns}ns`;
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  /** @type {{ results?: string, baseline?: string, writeBaseline?: string, ratio?: number, floorUs?: number, strictNew: boolean, checkFalsification: boolean, repeatabilityA?: string, repeatabilityB?: string, maxSpread?: number, scorecard?: string, summaryJson?: string }} */
  const out = { strictNew: false, checkFalsification: false };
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
    else if (arg === "--ratio") out.ratio = Number(value());
    else if (arg === "--floor-us") out.floorUs = Number(value());
    else if (arg === "--strict-new") out.strictNew = true;
    else if (arg === "--check-falsification") out.checkFalsification = true;
    else if (arg === "--repeatability-a") out.repeatabilityA = value();
    else if (arg === "--repeatability-b") out.repeatabilityB = value();
    else if (arg === "--max-spread") out.maxSpread = Number(value());
    else if (arg === "--scorecard") out.scorecard = value();
    else if (arg === "--summary-json") out.summaryJson = value();
    else throw new Error(`unknown argument ${arg}`);
  }
  if (Boolean(out.repeatabilityA) !== Boolean(out.repeatabilityB)) {
    throw new Error("--repeatability-a and --repeatability-b must be provided together");
  }
  const hasRepeatabilityOnly = Boolean(out.repeatabilityA && out.repeatabilityB) && !out.results;
  if (!hasRepeatabilityOnly && !out.results) throw new Error("--results <dir> is required");
  if (out.baseline && out.writeBaseline) {
    throw new Error("cannot combine --baseline <file> and --write-baseline <file>");
  }
  if (!hasRepeatabilityOnly && !out.baseline && !out.writeBaseline && !out.checkFalsification) {
    throw new Error("one of --baseline <file>, --write-baseline <file>, or --check-falsification is required");
  }
  for (const key of /** @type {const} */ (["ratio", "floorUs", "maxSpread"])) {
    if (out[key] !== undefined && !(out[key] > 0)) {
      const flag = key === "ratio" ? "ratio" : key === "floorUs" ? "floor-us" : "max-spread";
      throw new Error(`--${flag} must be positive`);
    }
  }
  return out;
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

  let repeatability = null;
  if (args.repeatabilityA && args.repeatabilityB) {
    try {
      const reportA = JSON.parse(readFileSync(args.repeatabilityA, "utf8"));
      const reportB = JSON.parse(readFileSync(args.repeatabilityB, "utf8"));
      validateReport(reportA, args.repeatabilityA);
      validateReport(reportB, args.repeatabilityB);
      repeatability = compareRepeatability(reportA, reportB, args.maxSpread ?? DEFAULT_MAX_SPREAD);
    } catch (error) {
      console.error(`bench-compare: ${messageOf(error)}`);
      return 2;
    }
    if (!args.results) {
      for (const failure of repeatability.failures) console.error(`FAIL: ${failure}`);
      if (repeatability.ok) {
        console.log(`OK: repeatability ${repeatability.bench} (${repeatability.rows.length} rows within < ${(repeatability.max_spread * 100).toFixed(1)}%)`);
        return 0;
      }
      return 1;
    }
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
      const baseline = buildBaseline(results);
      mkdirSync(path.dirname(args.writeBaseline), { recursive: true });
      writeFileSync(args.writeBaseline, `${JSON.stringify(baseline, null, 2)}\n`);
      const rows = Object.values(baseline.benches).reduce((n, b) => n + Object.keys(b.rows).length, 0);
      console.log(`bench-compare: wrote ${args.writeBaseline} (${Object.keys(baseline.benches).length} benches, ${rows} rows, class ${baseline.runner_class})`);
      return 0;
    } catch (error) {
      console.error(`bench-compare: ${messageOf(error)}`);
      return 2;
    }
  }

  let verdict = null;
  if (args.baseline) {
    const baselinePath = args.baseline;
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
    verdict = compare(baseline, results, { ratio: args.ratio, floorUs: args.floorUs, strictNew: args.strictNew });
    for (const note of verdict.notes) console.log(`note: ${note}`);
    for (const failure of verdict.failures) console.error(`FAIL: ${failure}`);
  }

  let falsification = null;
  if (args.checkFalsification || results.multi_agent_replay) {
    falsification = evaluateReplayFalsification(results.multi_agent_replay);
    for (const failure of falsification.failures) console.error(`FAIL: ${failure}`);
  }

  if (repeatability) {
    for (const failure of repeatability.failures) console.error(`FAIL: ${failure}`);
  }

  if (args.scorecard) {
    mkdirSync(path.dirname(args.scorecard), { recursive: true });
    writeFileSync(args.scorecard, renderScorecard({ results, verdict, falsification, repeatability }));
  }
  if (args.summaryJson) {
    mkdirSync(path.dirname(args.summaryJson), { recursive: true });
    writeFileSync(
      args.summaryJson,
      `${JSON.stringify(buildSummaryArtifact({ results, verdict, falsification, repeatability }), null, 2)}\n`,
    );
  }

  if (verdict && verdict.code === 2) return 2;
  const failed =
    (verdict && verdict.code !== 0) ||
    (falsification && !falsification.ok) ||
    (repeatability && !repeatability.ok);
  if (failed) return 1;

  const rows = Object.values(results).reduce((n, r) => n + Object.keys(r.rows).length, 0);
  const label = args.baseline ? `baseline ${Object.values(results)[0]?.runner_class ?? "unknown"}` : "falsification thresholds";
  console.log(`OK: ${Object.keys(results).length} benches, ${rows} rows passed (${label})`);
  return 0;
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) {
  process.exitCode = main(process.argv.slice(2));
}
