#!/usr/bin/env node
/**
 * Compare a benchmark run against the committed anchor baseline and optional
 * rolling multi-run history for its runner class.
 *
 * The benches under `src-tauri/benches` write one `schema: 2` JSON report each
 * (see `benches/common/mod.rs`), emitting full `samples_ns`, `gated_metrics`,
 * and `metric_samples` arrays per row. This reads a directory of them and fails
 * when:
 *
 *   - a **work counter** changed relative to the committed anchor baseline
 *     (deterministic for a fixed fixture; rolling history never auto-absorbs
 *     a work-counter change); or
 *   - a time-gated row's `samples_ns` distribution regresses against the
 *     rolling baseline window (last `K = 5` passing runs, or anchor baseline
 *     when history is absent): two-sample Mann-Whitney U one-sided `p < alpha`
 *     (default 0.01), Hodges-Lehmann shift ratio `> --ratio` (default 1.15x),
 *     AND absolute shift `> --floor-us` (default 50 us); or
 *   - a declared `gated_metric` (such as `interrupt_wkups_per_s` or
 *     `ctx_switches_per_s`) regresses with `p < alpha`, ratio `> --ratio`,
 *     AND absolute shift `> --metric-floor` (default 2.0/s); or
 *   - a baselined bench or row is missing from the run (unless `--only-present`
 *     is set for a sharded matrix slice).
 *
 * Usage:
 *   node scripts/bench-compare.mjs --results <dir> --baseline <file>
 *        [--history <file>] [--ratio 1.15] [--floor-us 50]
 *        [--metric-floor 2.0] [--alpha 0.01] [--window-k 5]
 *        [--strict-new] [--only-present] [--verdict-json <file>]
 *   node scripts/bench-compare.mjs --results <dir> --write-baseline <file>
 *   node scripts/bench-compare.mjs --results <dir> --append-history <file> [--window-k 5]
 *
 * Exit codes: 0 no regression · 1 a regression · 2 the comparison could not run
 * (no baseline for this class, a class mismatch, a missing or malformed report).
 */
import { existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const DEFAULT_RATIO = 1.15;
export const DEFAULT_FLOOR_US = 50;
export const DEFAULT_METRIC_FLOOR = 2.0;
export const DEFAULT_ALPHA = 0.01;
export const DEFAULT_WINDOW_K = 5;
export const SCHEMA = 2;

const Z_975 = 1.959963984540054;

/** @param {unknown} error */
const messageOf = (error) => (error instanceof Error ? error.message : String(error));

/**
 * Complementary error function `erfc(x)` via Abramowitz & Stegun 7.1.26
 * (max absolute error < 1.5e-7). Pure JS, no native dependencies.
 * @param {number} x
 * @returns {number}
 */
export function erfc(x) {
  const z = Math.abs(x);
  const t = 1 / (1 + 0.5 * z);
  const ans =
    t *
    Math.exp(
      -z * z -
        1.26551223 +
        t *
          (1.00002368 +
            t *
              (0.37409196 +
                t *
                  (0.09678418 +
                    t *
                      (-0.18628806 +
                        t *
                          (0.27886807 +
                            t *
                              (-1.13520398 +
                                t * (1.48851587 + t * (-0.82215223 + t * 0.17087277)))))))),
    );
  return x >= 0 ? ans : 2 - ans;
}

/**
 * Standard normal upper-tail probability `P(Z >= z)`.
 * @param {number} z
 * @returns {number}
 */
export function normalUpperTail(z) {
  return 0.5 * erfc(z / Math.SQRT2);
}

/**
 * Median of a non-empty numeric array (does not mutate input).
 * @param {number[]} values
 * @returns {number}
 */
export function medianOf(values) {
  if (values.length === 0) throw new Error("median of empty sample");
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 === 1 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
}

/**
 * Two-sample Mann-Whitney U test (one-sided upper tail: tests whether
 * `candidateSamples` is stochastically greater than `baselineSamples`).
 * Uses midranks with tie-corrected variance and continuity correction.
 *
 * @param {number[]} baselineSamples
 * @param {number[]} candidateSamples
 */
export function mannWhitneyU(baselineSamples, candidateSamples) {
  const n1 = baselineSamples.length;
  const n2 = candidateSamples.length;
  if (n1 === 0 || n2 === 0) {
    throw new Error("mannWhitneyU requires non-empty baseline and candidate samples");
  }
  const combined = [
    ...baselineSamples.map((v) => ({ v, group: 0 })),
    ...candidateSamples.map((v) => ({ v, group: 1 })),
  ].sort((a, b) => a.v - b.v);

  const N = n1 + n2;
  let rankSumCandidate = 0;
  let tieCorrection = 0;
  let i = 0;
  while (i < N) {
    let j = i + 1;
    while (j < N && combined[j].v === combined[i].v) j += 1;
    const count = j - i;
    const midrank = (i + 1 + j) / 2;
    for (let k = i; k < j; k += 1) {
      if (combined[k].group === 1) rankSumCandidate += midrank;
    }
    if (count > 1) tieCorrection += count * count * count - count;
    i = j;
  }

  const u = rankSumCandidate - (n2 * (n2 + 1)) / 2;
  const mean = (n1 * n2) / 2;
  const variance =
    N > 1 ? ((n1 * n2) / 12) * (N + 1 - tieCorrection / (N * (N - 1))) : 0;
  if (variance <= 0) {
    return { u, mean, sd: 0, z: 0, pValue: 1, nBaseline: n1, nCandidate: n2 };
  }
  const sd = Math.sqrt(variance);
  // Continuity correction toward the null for the upper-tail regression test.
  const z = u > mean ? (u - mean - 0.5) / sd : (u - mean) / sd;
  const pValue = normalUpperTail(z);
  return { u, mean, sd, z, pValue, nBaseline: n1, nCandidate: n2 };
}

/**
 * Hodges-Lehmann location shift estimator and distribution-free 95% confidence
 * interval (Lehmann/Moses order-statistic bounds on pairwise differences and
 * pairwise ratios).
 *
 * @param {number[]} baselineSamples
 * @param {number[]} candidateSamples
 */
export function hodgesLehmann(baselineSamples, candidateSamples) {
  const n1 = baselineSamples.length;
  const n2 = candidateSamples.length;
  if (n1 === 0 || n2 === 0) {
    throw new Error("hodgesLehmann requires non-empty baseline and candidate samples");
  }
  /** @type {number[]} */
  const diffs = [];
  let allBasePositive = true;
  for (const x of baselineSamples) {
    if (!(x > 0)) allBasePositive = false;
    for (const y of candidateSamples) {
      diffs.push(y - x);
    }
  }
  diffs.sort((a, b) => a - b);

  const m = diffs.length;
  const mid = Math.floor(m / 2);
  const shift = m % 2 === 1 ? diffs[mid] : (diffs[mid - 1] + diffs[mid]) / 2;

  const mu = m / 2;
  const sd = Math.sqrt((n1 * n2 * (n1 + n2 + 1)) / 12);
  const lowIdx = Math.max(0, Math.floor(mu - Z_975 * sd - 0.5));
  const highIdx = Math.min(m - 1, Math.ceil(mu + Z_975 * sd - 0.5));
  const ciLow = diffs[lowIdx];
  const ciHigh = diffs[highIdx];

  const baselineMedian = medianOf(baselineSamples);
  const candidateMedian = medianOf(candidateSamples);

  let ratio;
  let ratioCiLow;
  let ratioCiHigh;
  if (allBasePositive) {
    /** @type {number[]} */
    const ratios = [];
    for (const x of baselineSamples) {
      for (const y of candidateSamples) {
        ratios.push(y / x);
      }
    }
    ratios.sort((a, b) => a - b);
    ratio = m % 2 === 1 ? ratios[mid] : (ratios[mid - 1] + ratios[mid]) / 2;
    ratioCiLow = ratios[lowIdx];
    ratioCiHigh = ratios[highIdx];
  } else {
    /** @param {number} delta */
    const toRatio = (delta) =>
      baselineMedian > 0 ? (baselineMedian + delta) / baselineMedian : delta > 0 ? Number.POSITIVE_INFINITY : 1;
    ratio = toRatio(shift);
    ratioCiLow = toRatio(ciLow);
    ratioCiHigh = toRatio(ciHigh);
  }

  return {
    shift,
    ciLow,
    ciHigh,
    ratio,
    ratioCiLow,
    ratioCiHigh,
    baselineMedian,
    candidateMedian,
  };
}

/**
 * Evaluate whether `candidateSamples` regressed relative to `baselineSamples`.
 *
 * @param {number[]} baselineSamples
 * @param {number[]} candidateSamples
 * @param {{ ratio?: number, floor?: number, alpha?: number }} [opts]
 */
export function evaluateDistribution(baselineSamples, candidateSamples, opts = {}) {
  const ratioLimit = opts.ratio ?? DEFAULT_RATIO;
  const floor = opts.floor ?? DEFAULT_FLOOR_US * 1000;
  const alpha = opts.alpha ?? DEFAULT_ALPHA;
  const mw = mannWhitneyU(baselineSamples, candidateSamples);
  const hl = hodgesLehmann(baselineSamples, candidateSamples);
  const significant =
    baselineSamples.length >= 2 && candidateSamples.length >= 2 ? mw.pValue < alpha : true;
  const regressed = significant && hl.ratio > ratioLimit && hl.shift > floor;
  return { regressed, mannWhitney: mw, hodgesLehmann: hl };
}

/**
 * Read every `*.json` bench report in `dir`.
 * @param {string} dir
 * @returns {Record<string, any>} keyed by bench name
 */
export function loadResults(dir) {
  if (!existsSync(dir)) throw new Error(`results directory ${dir} does not exist`);
  const files = readdirSync(dir)
    .filter((name) => name.endsWith(".json"))
    .sort();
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
 * @param {any} arr
 * @returns {boolean}
 */
function isFiniteNumberArray(arr) {
  return Array.isArray(arr) && arr.length > 0 && arr.every((v) => typeof v === "number" && Number.isFinite(v));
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
    const r = /** @type {any} */ (row);
    if (!Number.isFinite(r.min_ns) || r.min_ns < 0) {
      throw new Error(`${where}: row ${name} has no min_ns`);
    }
    if (!isFiniteNumberArray(r.samples_ns) || r.samples_ns.some((/** @type {number} */ v) => v < 0)) {
      throw new Error(`${where}: row ${name} has no valid samples_ns array`);
    }
    if (r.gated_metrics !== undefined && !Array.isArray(r.gated_metrics)) {
      throw new Error(`${where}: row ${name} has invalid gated_metrics`);
    }
  }
}

/**
 * Collapse a run into a committed schema-2 anchor baseline.
 * @param {Record<string, any>} results
 * @param {{ windowK?: number }} [options]
 */
export function buildBaseline(results, options = {}) {
  const reports = Object.values(results);
  if (reports.length === 0) throw new Error("cannot build baseline from empty results");
  const classes = new Set(reports.map((r) => r.runner_class));
  if (classes.size !== 1) throw new Error(`reports span runner classes ${[...classes].join(", ")}`);
  const sample = reports[0];
  /** @type {Record<string, any>} */
  const benches = {};
  for (const report of reports.sort((a, b) => a.bench.localeCompare(b.bench))) {
    /** @type {Record<string, any>} */
    const rows = {};
    for (const [name, row] of Object.entries(report.rows)) {
      const r = /** @type {any} */ (row);
      const samplesNs = isFiniteNumberArray(r.samples_ns) ? [...r.samples_ns] : [r.min_ns];
      rows[name] = {
        n: r.n ?? samplesNs.length,
        time_gated: r.time_gated !== false,
        gated_metrics: Array.isArray(r.gated_metrics) ? [...r.gated_metrics] : [],
        min_ns: r.min_ns,
        p50_ns: r.p50_ns ?? medianOf(samplesNs),
        samples_ns: samplesNs,
        counters: r.counters ?? {},
        metrics: r.metrics ?? {},
        metric_samples: r.metric_samples ?? {},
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
    window_k: options.windowK ?? DEFAULT_WINDOW_K,
    benches,
  };
}

/**
 * Append a passing run's distribution samples to a rolling history store,
 * retaining the last `windowK` runs (default 5). Work counters are NOT stored
 * here because counters are always gated against the committed anchor baseline.
 *
 * @param {any | null} existingHistory
 * @param {Record<string, any>} results
 * @param {{ windowK?: number, recordedAt?: string }} [options]
 */
export function appendHistory(existingHistory, results, options = {}) {
  const windowK = options.windowK ?? DEFAULT_WINDOW_K;
  const snapshot = buildBaseline(results, { windowK });
  let history;
  if (existingHistory) {
    if (existingHistory.schema !== SCHEMA || !Array.isArray(existingHistory.runs)) {
      throw new Error("existing history is not a schema-2 history file");
    }
    if (existingHistory.runner_class !== snapshot.runner_class) {
      throw new Error(
        `history runner class mismatch: history is ${existingHistory.runner_class}, run is ${snapshot.runner_class}`,
      );
    }
    history = {
      schema: SCHEMA,
      runner_class: existingHistory.runner_class,
      os: existingHistory.os ?? snapshot.os,
      arch: existingHistory.arch ?? snapshot.arch,
      window_k: windowK,
      runs: [...existingHistory.runs],
    };
  } else {
    history = {
      schema: SCHEMA,
      runner_class: snapshot.runner_class,
      os: snapshot.os,
      arch: snapshot.arch,
      window_k: windowK,
      runs: [],
    };
  }

  /** @type {Record<string, any>} */
  const benches = {};
  for (const [bench, entry] of Object.entries(snapshot.benches)) {
    /** @type {Record<string, any>} */
    const rows = {};
    for (const [rowName, row] of Object.entries(entry.rows)) {
      rows[rowName] = {
        n: row.n,
        time_gated: row.time_gated,
        gated_metrics: row.gated_metrics,
        min_ns: row.min_ns,
        p50_ns: row.p50_ns,
        samples_ns: row.samples_ns,
        metric_samples: row.metric_samples,
      };
    }
    benches[bench] = {
      commit: entry.commit,
      smoke: entry.smoke,
      cpu_count: entry.cpu_count,
      load1: entry.load1,
      rows,
    };
  }

  history.runs.push({
    recorded_at: options.recordedAt ?? new Date().toISOString(),
    benches,
  });
  if (history.runs.length > windowK) {
    history.runs = history.runs.slice(history.runs.length - windowK);
  }
  return history;
}

/**
 * Pool baseline samples across up to the last `windowK` runs in `history`.
 *
 * @param {any | null | undefined} history
 * @param {string} bench
 * @param {string} rowName
 * @param {number} windowK
 * @param {string | null} [metricName]
 * @returns {{ samples: number[], runCount: number }}
 */
export function poolHistorySamples(history, bench, rowName, windowK, metricName = null) {
  if (!history || !Array.isArray(history.runs) || history.runs.length === 0) {
    return { samples: [], runCount: 0 };
  }
  const recent = history.runs.slice(-windowK);
  /** @type {number[]} */
  const pooled = [];
  let runCount = 0;
  for (const run of recent) {
    const row = run?.benches?.[bench]?.rows?.[rowName];
    if (!row) continue;
    const arr = metricName ? row.metric_samples?.[metricName] : row.samples_ns;
    if (isFiniteNumberArray(arr)) {
      pooled.push(...arr);
      runCount += 1;
    }
  }
  return { samples: pooled, runCount };
}

/**
 * @typedef {{
 *   ratio?: number,
 *   floorUs?: number,
 *   metricFloor?: number,
 *   alpha?: number,
 *   windowK?: number,
 *   strictNew?: boolean,
 *   onlyPresent?: boolean,
 *   history?: any | null,
 * }} Options
 *
 * @typedef {{
 *   code: 0 | 1 | 2,
 *   failures: string[],
 *   notes: string[],
 *   suspect_benches: string[],
 *   counter_failures: string[],
 *   stat_failures: string[],
 *   missing_failures: string[],
 * }} Verdict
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
  const metricFloor = options.metricFloor ?? DEFAULT_METRIC_FLOOR;
  const alpha = options.alpha ?? DEFAULT_ALPHA;
  const windowK = options.windowK ?? baseline?.window_k ?? DEFAULT_WINDOW_K;
  const history = options.history ?? null;

  /** @type {string[]} */
  const failures = [];
  /** @type {string[]} */
  const notes = [];
  /** @type {string[]} */
  const counterFailures = [];
  /** @type {string[]} */
  const statFailures = [];
  /** @type {string[]} */
  const missingFailures = [];
  /** @type {Set<string>} */
  const suspectSet = new Set();

  if (!baseline || baseline.schema !== SCHEMA || typeof baseline.benches !== "object") {
    return {
      code: 2,
      failures: [`the baseline is not a schema-${SCHEMA} baseline file`],
      notes,
      suspect_benches: [],
      counter_failures: [],
      stat_failures: [],
      missing_failures: [],
    };
  }
  if (history !== null) {
    if (!history || history.schema !== SCHEMA || !Array.isArray(history.runs)) {
      return {
        code: 2,
        failures: [`the history file is not a schema-${SCHEMA} rolling history`],
        notes,
        suspect_benches: [],
        counter_failures: [],
        stat_failures: [],
        missing_failures: [],
      };
    }
    if (history.runner_class !== baseline.runner_class) {
      return {
        code: 2,
        failures: [
          `history runner class mismatch: baseline is ${baseline.runner_class}, history is ${history.runner_class}`,
        ],
        notes,
        suspect_benches: [],
        counter_failures: [],
        stat_failures: [],
        missing_failures: [],
      };
    }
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
        suspect_benches: [],
        counter_failures: [],
        stat_failures: [],
        missing_failures: [],
      };
    }
  }

  for (const [bench, base] of Object.entries(baseline.benches)) {
    const run = results[bench];
    if (!run) {
      if (options.onlyPresent) continue;
      const msg = `${bench}: baselined but produced no report in this run`;
      failures.push(msg);
      missingFailures.push(msg);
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
        const msg = `${where}: baselined row is missing from this run`;
        failures.push(msg);
        missingFailures.push(msg);
        continue;
      }
      const b = /** @type {any} */ (baseRow);

      // 1. Work counters: always compared strictly against the committed anchor baseline.
      const counters = new Set([...Object.keys(b.counters ?? {}), ...Object.keys(row.counters ?? {})]);
      for (const key of [...counters].sort()) {
        const was = b.counters?.[key];
        const now = row.counters?.[key];
        if (was !== now) {
          const msg = `${where}: work counter ${key} changed ${was ?? "(absent)"} -> ${now ?? "(absent)"}`;
          failures.push(msg);
          counterFailures.push(msg);
        }
      }

      // 2. Time-gated rows: non-parametric Mann-Whitney U + Hodges-Lehmann shift & 95% CI.
      if (b.time_gated !== false && row.time_gated !== false) {
        const pooled = poolHistorySamples(history, bench, name, windowK, null);
        const baseSamples =
          pooled.samples.length > 0
            ? pooled.samples
            : isFiniteNumberArray(b.samples_ns)
              ? b.samples_ns
              : [b.min_ns];
        const candSamples = isFiniteNumberArray(row.samples_ns) ? row.samples_ns : [row.min_ns];
        const evalRes = evaluateDistribution(baseSamples, candSamples, {
          ratio,
          floor: floorNs,
          alpha,
        });
        if (evalRes.regressed) {
          const hl = evalRes.hodgesLehmann;
          const mw = evalRes.mannWhitney;
          const source = pooled.runCount > 0 ? `${pooled.runCount}-run history` : "anchor baseline";
          const msg =
            `${where}: HL shift +${fmt(hl.shift)} (${hl.ratio.toFixed(2)}x, 95% CI [${fmt(hl.ciLow)}, ${fmt(hl.ciHigh)}]), ` +
            `MWU p=${mw.pValue.toExponential(2)} < ${alpha} ` +
            `(n=${candSamples.length} vs ${baseSamples.length} from ${source}, limit ${ratio}x and ${fmt(floorNs)} absolute)`;
          failures.push(msg);
          statFailures.push(msg);
          suspectSet.add(bench);
        }
      }

      // 3. Gated metrics (e.g. interrupt_wkups_per_s, ctx_switches_per_s).
      const gatedMetrics = new Set([...(b.gated_metrics ?? []), ...(row.gated_metrics ?? [])]);
      for (const metric of [...gatedMetrics].sort()) {
        const candSamples = row.metric_samples?.[metric];
        if (!isFiniteNumberArray(candSamples)) {
          const msg = `${where}: gated metric ${metric} has no metric_samples in this run`;
          failures.push(msg);
          missingFailures.push(msg);
          continue;
        }
        const pooled = poolHistorySamples(history, bench, name, windowK, metric);
        const anchorSamples = b.metric_samples?.[metric];
        const baseSamples =
          pooled.samples.length > 0
            ? pooled.samples
            : isFiniteNumberArray(anchorSamples)
              ? anchorSamples
              : [];
        if (baseSamples.length === 0) {
          const line = `${where}: gated metric ${metric} has no baseline samples`;
          if (options.strictNew) {
            failures.push(line);
            missingFailures.push(line);
          } else {
            notes.push(line);
          }
          continue;
        }
        const evalRes = evaluateDistribution(baseSamples, candSamples, {
          ratio,
          floor: metricFloor,
          alpha,
        });
        if (evalRes.regressed) {
          const hl = evalRes.hodgesLehmann;
          const mw = evalRes.mannWhitney;
          const source = pooled.runCount > 0 ? `${pooled.runCount}-run history` : "anchor baseline";
          const ratioText = Number.isFinite(hl.ratio) ? `${hl.ratio.toFixed(2)}x` : "inf";
          const msg =
            `${where} [${metric}]: HL shift +${hl.shift.toFixed(2)} (${ratioText}, 95% CI [${hl.ciLow.toFixed(2)}, ${hl.ciHigh.toFixed(2)}]), ` +
            `MWU p=${mw.pValue.toExponential(2)} < ${alpha} ` +
            `(n=${candSamples.length} vs ${baseSamples.length} from ${source}, limit ${ratio}x and ${metricFloor.toFixed(1)} absolute)`;
          failures.push(msg);
          statFailures.push(msg);
          suspectSet.add(bench);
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

  return {
    code: failures.length > 0 ? 1 : 0,
    failures,
    notes,
    suspect_benches: [...suspectSet].sort(),
    counter_failures: counterFailures,
    stat_failures: statFailures,
    missing_failures: missingFailures,
  };
}

/**
 * Evaluate the combined verdict of Pass 1 and a confirmation Pass 2 re-run of
 * suspect benches. Deterministic failures (work-counter changes or missing
 * baselined rows/benches) fail immediately and cannot be cleared by re-running.
 *
 * @param {Verdict} pass1
 * @param {Verdict | null} [pass2]
 */
export function evaluateConfirmation(pass1, pass2 = null) {
  if (pass1.code === 0) {
    return {
      code: /** @type {0} */ (0),
      status: "passed",
      confirmed_benches: /** @type {string[]} */ ([]),
      cleared_benches: /** @type {string[]} */ ([]),
      failures: /** @type {string[]} */ ([]),
    };
  }
  if (pass1.code === 2) {
    return {
      code: /** @type {2} */ (2),
      status: "error",
      confirmed_benches: /** @type {string[]} */ ([]),
      cleared_benches: /** @type {string[]} */ ([]),
      failures: pass1.failures,
    };
  }
  if (pass1.counter_failures.length > 0 || pass1.missing_failures.length > 0) {
    return {
      code: /** @type {1} */ (1),
      status: "deterministic_failure",
      confirmed_benches: pass1.suspect_benches,
      cleared_benches: /** @type {string[]} */ ([]),
      failures: pass1.failures,
    };
  }
  if (!pass2) {
    return {
      code: /** @type {2} */ (2),
      status: "missing_confirmation",
      confirmed_benches: pass1.suspect_benches,
      cleared_benches: /** @type {string[]} */ ([]),
      failures: ["suspect benches require a confirmation pass"],
    };
  }
  if (pass2.code === 0) {
    return {
      code: /** @type {0} */ (0),
      status: "cleared_on_rerun",
      confirmed_benches: /** @type {string[]} */ ([]),
      cleared_benches: pass1.suspect_benches,
      failures: /** @type {string[]} */ ([]),
    };
  }
  const confirmed = pass2.suspect_benches.filter((b) => pass1.suspect_benches.includes(b));
  const cleared = pass1.suspect_benches.filter((b) => !pass2.suspect_benches.includes(b));
  return {
    code: pass2.code,
    status: "confirmed_regression",
    confirmed_benches: confirmed.length > 0 ? confirmed : pass2.suspect_benches,
    cleared_benches: cleared,
    failures: pass2.failures,
  };
}

/** @param {number} ns */
function fmt(ns) {
  const sign = ns < 0 ? "-" : "";
  const abs = Math.abs(ns);
  if (abs >= 1e9) return `${sign}${(abs / 1e9).toFixed(2)}s`;
  if (abs >= 1e6) return `${sign}${(abs / 1e6).toFixed(2)}ms`;
  if (abs >= 1e3) return `${sign}${(abs / 1e3).toFixed(1)}us`;
  return `${sign}${Math.round(abs)}ns`;
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  /**
   * @type {{
   *   results?: string,
   *   baseline?: string,
   *   writeBaseline?: string,
   *   history?: string,
   *   appendHistory?: string,
   *   verdictJson?: string,
   *   ratio?: number,
   *   floorUs?: number,
   *   metricFloor?: number,
   *   alpha?: number,
   *   windowK?: number,
   *   strictNew: boolean,
   *   onlyPresent: boolean,
   * }}
   */
  const out = { strictNew: false, onlyPresent: false };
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
    else if (arg === "--history") out.history = value();
    else if (arg === "--append-history") out.appendHistory = value();
    else if (arg === "--verdict-json") out.verdictJson = value();
    else if (arg === "--ratio") out.ratio = Number(value());
    else if (arg === "--floor-us") out.floorUs = Number(value());
    else if (arg === "--metric-floor") out.metricFloor = Number(value());
    else if (arg === "--alpha") out.alpha = Number(value());
    else if (arg === "--window-k") out.windowK = Number(value());
    else if (arg === "--strict-new") out.strictNew = true;
    else if (arg === "--only-present") out.onlyPresent = true;
    else throw new Error(`unknown argument ${arg}`);
  }
  if (!out.results) throw new Error("--results <dir> is required");
  const modes = [out.baseline, out.writeBaseline, out.appendHistory].filter(Boolean).length;
  if (modes !== 1) {
    throw new Error("exactly one of --baseline <file>, --write-baseline <file>, or --append-history <file> is required");
  }
  if (out.ratio !== undefined && !(out.ratio > 0)) throw new Error("--ratio must be positive");
  if (out.floorUs !== undefined && !(out.floorUs > 0)) throw new Error("--floor-us must be positive");
  if (out.metricFloor !== undefined && !(out.metricFloor >= 0)) throw new Error("--metric-floor must be non-negative");
  if (out.alpha !== undefined && !(out.alpha > 0 && out.alpha < 1)) throw new Error("--alpha must be between 0 and 1");
  if (out.windowK !== undefined && (!Number.isInteger(out.windowK) || out.windowK < 1)) {
    throw new Error("--window-k must be a positive integer");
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
  let results;
  try {
    results = loadResults(/** @type {string} */ (args.results));
  } catch (error) {
    console.error(`bench-compare: ${messageOf(error)}`);
    return 2;
  }
  if (args.writeBaseline) {
    try {
      const baseline = buildBaseline(results, { windowK: args.windowK });
      mkdirSync(path.dirname(args.writeBaseline), { recursive: true });
      writeFileSync(args.writeBaseline, `${JSON.stringify(baseline, null, 2)}\n`);
      const rows = Object.values(baseline.benches).reduce((n, b) => n + Object.keys(b.rows).length, 0);
      console.log(
        `bench-compare: wrote ${args.writeBaseline} (${Object.keys(baseline.benches).length} benches, ${rows} rows, class ${baseline.runner_class}, schema ${SCHEMA})`,
      );
      return 0;
    } catch (error) {
      console.error(`bench-compare: ${messageOf(error)}`);
      return 2;
    }
  }
  if (args.appendHistory) {
    try {
      let existing = null;
      if (existsSync(args.appendHistory)) {
        existing = JSON.parse(readFileSync(args.appendHistory, "utf8"));
      }
      const updated = appendHistory(existing, results, { windowK: args.windowK });
      mkdirSync(path.dirname(args.appendHistory), { recursive: true });
      writeFileSync(args.appendHistory, `${JSON.stringify(updated, null, 2)}\n`);
      console.log(
        `bench-compare: appended run to ${args.appendHistory} (${updated.runs.length}/${updated.window_k} runs, class ${updated.runner_class})`,
      );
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

  let history = null;
  if (args.history) {
    if (existsSync(args.history)) {
      try {
        history = JSON.parse(readFileSync(args.history, "utf8"));
      } catch (error) {
        console.error(`bench-compare: ${args.history}: ${messageOf(error)}`);
        return 2;
      }
    } else {
      console.log(`note: rolling history ${args.history} not found yet; comparing against committed anchor baseline`);
    }
  }

  const verdict = compare(baseline, results, {
    ratio: args.ratio,
    floorUs: args.floorUs,
    metricFloor: args.metricFloor,
    alpha: args.alpha,
    windowK: args.windowK,
    strictNew: args.strictNew,
    onlyPresent: args.onlyPresent,
    history,
  });

  if (args.verdictJson) {
    mkdirSync(path.dirname(args.verdictJson), { recursive: true });
    writeFileSync(args.verdictJson, `${JSON.stringify(verdict, null, 2)}\n`);
  }

  for (const note of verdict.notes) console.log(`note: ${note}`);
  for (const failure of verdict.failures) console.error(`FAIL: ${failure}`);
  if (verdict.code === 0) {
    const rows = Object.values(results).reduce((n, r) => n + Object.keys(r.rows).length, 0);
    console.log(
      `OK: ${Object.keys(results).length} benches, ${rows} rows within ${args.ratio ?? DEFAULT_RATIO}x (alpha=${args.alpha ?? DEFAULT_ALPHA}) of baseline ${baseline.runner_class}`,
    );
  }
  return verdict.code;
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) {
  process.exitCode = main(process.argv.slice(2));
}
