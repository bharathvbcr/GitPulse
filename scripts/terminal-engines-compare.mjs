#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Browser terminal parity regression gate for `scripts/terminal-engines-bench.mjs`.
 *
 * Validates a JSON report emitted by `scripts/terminal-engines-bench.mjs --json <path>`
 * and compares it against a committed baseline (e.g.
 * `src-tauri/benches/baselines/browser-parity/dedicated-macos-aarch64.json`).
 *
 * Fails (exit 1) when:
 *   - Control-frame noise floor exceeds `MAX_LATE_FRAMES` (0.02) or is missing;
 *   - Required `echo`, `still`, `page`, or `jerk` scenarios are missing for a baselined engine;
 *   - `RustTerminal` regresses past its committed baseline (`rust > base.rust * ratio`
 *     AND `rust - base.rust > floor`);
 *   - `RustTerminal` loses parity with `xterm.js` past the allowed margin
 *     (`change > max_change`, where `change = rust - xterm`, less is better).
 *
 * Exit codes: 0 pass · 1 regression or parity failure · 2 missing/invalid report or baseline.
 *
 * Usage:
 *   node scripts/terminal-engines-compare.mjs --report <file> --baseline <file>
 *     [--ratio 1.35] [--floor-ms 2.0] [--floor-px 1.0]
 *     [--parity-margin-ms 2.0] [--parity-margin-px 1.0]
 *   node scripts/terminal-engines-compare.mjs --report <file> --write-baseline <file>
 */

import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { MAX_LATE_FRAMES } from "./terminal-engines-bench.mjs";

export const SCHEMA = 1;
export const DEFAULT_RATIO = 1.35;
export const DEFAULT_FLOOR_MS = 2.0;
export const DEFAULT_FLOOR_PX = 1.0;
export const DEFAULT_PARITY_MARGIN_MS = 2.0;
export const DEFAULT_PARITY_MARGIN_PX = 1.0;

export const REQUIRED_SCENARIO_PREFIXES = /** @type {const} */ ([
  "echo ",
  "still, ",
  "page, ",
  "jerk, ",
]);

/** @param {unknown} error */
const messageOf = (error) => (error instanceof Error ? error.message : String(error));

/**
 * Validates the structure and noise floor of a `terminal-engines-bench.mjs --json` report.
 * @param {any} report
 * @param {string} [where]
 */
export function validateParityReport(report, where = "report") {
  if (!report || typeof report !== "object") throw new Error(`${where}: not an object`);
  if (report.schema !== SCHEMA) throw new Error(`${where}: schema ${report.schema}, expected ${SCHEMA}`);
  if (report.bench !== "terminal_engines_parity") {
    throw new Error(`${where}: unexpected bench ${report.bench}`);
  }
  if (!report.engines || typeof report.engines !== "object" || Object.keys(report.engines).length === 0) {
    throw new Error(`${where}: missing engines`);
  }
  for (const [engine, data] of Object.entries(report.engines)) {
    const d = /** @type {any} */ (data);
    if (!d?.noise_floor || typeof d.noise_floor !== "object") {
      throw new Error(`${where}: engine ${engine} missing noise_floor`);
    }
    const { frames, usual_ms, late_frames, late_ratio } = d.noise_floor;
    if (!Number.isInteger(frames) || frames <= 0) {
      throw new Error(`${where}: engine ${engine} has invalid noise_floor.frames`);
    }
    if (!Number.isFinite(usual_ms) || usual_ms <= 0) {
      throw new Error(`${where}: engine ${engine} has invalid noise_floor.usual_ms`);
    }
    if (!Number.isInteger(late_frames) || late_frames < 0) {
      throw new Error(`${where}: engine ${engine} has invalid noise_floor.late_frames`);
    }
    if (!Number.isFinite(late_ratio) || late_ratio < 0) {
      throw new Error(`${where}: engine ${engine} has invalid noise_floor.late_ratio`);
    }
    if (!Array.isArray(d.rows) || d.rows.length === 0) {
      throw new Error(`${where}: engine ${engine} has no rows`);
    }
    for (const row of d.rows) {
      for (const key of ["xterm", "rust", "change", "low", "high", "better", "rounds"]) {
        if (typeof row?.[key] !== "number" || !Number.isFinite(row[key])) {
          throw new Error(`${where}: engine ${engine} row ${row?.name ?? "?"} has invalid ${key}`);
        }
      }
      if (typeof row?.name !== "string" || !row.name) {
        throw new Error(`${where}: engine ${engine} row missing name`);
      }
      if (row.unit !== "ms" && row.unit !== "px") {
        throw new Error(`${where}: engine ${engine} row ${row.name} has invalid unit ${row.unit}`);
      }
    }
  }
}

/**
 * Builds a committed baseline object from a validated report.
 * @param {any} report
 */
export function buildParityBaseline(report) {
  validateParityReport(report, "report");
  /** @type {Record<string, any>} */
  const engines = {};
  for (const [engine, data] of Object.entries(report.engines)) {
    const d = /** @type {any} */ (data);
    /** @type {Record<string, any>} */
    const rows = {};
    for (const row of d.rows) {
      const margin = row.unit === "px" ? DEFAULT_PARITY_MARGIN_PX : DEFAULT_PARITY_MARGIN_MS;
      rows[row.name] = {
        unit: row.unit,
        rust: row.rust,
        xterm: row.xterm,
        change: row.change,
        max_change: Number(Math.max(margin, row.change + margin).toFixed(3)),
      };
    }
    engines[engine] = {
      noise_floor: d.noise_floor,
      rows,
    };
  }
  return {
    schema: SCHEMA,
    bench: "terminal_engines_parity",
    runner_class: report.runner_class ?? "dedicated-macos-aarch64",
    os: report.os ?? "macos",
    arch: report.arch ?? "aarch64",
    limits: {
      ratio: DEFAULT_RATIO,
      floor_ms: DEFAULT_FLOOR_MS,
      floor_px: DEFAULT_FLOOR_PX,
      parity_margin_ms: DEFAULT_PARITY_MARGIN_MS,
      parity_margin_px: DEFAULT_PARITY_MARGIN_PX,
      max_late_frames: MAX_LATE_FRAMES,
    },
    engines,
  };
}

/**
 * Compares a browser parity report against a committed baseline.
 * @param {any} baseline
 * @param {any} report
 * @param {{ ratio?: number, floorMs?: number, floorPx?: number, parityMarginMs?: number, parityMarginPx?: number }} [opts]
 * @returns {{ code: 0 | 1 | 2, failures: string[], notes: string[] }}
 */
export function compareParity(baseline, report, opts = {}) {
  /** @type {string[]} */
  const failures = [];
  /** @type {string[]} */
  const notes = [];

  if (!baseline || baseline.schema !== SCHEMA || baseline.bench !== "terminal_engines_parity" || !baseline.engines) {
    return { code: 2, failures: ["baseline is not a schema-1 terminal_engines_parity baseline"], notes };
  }
  try {
    validateParityReport(report, "report");
  } catch (error) {
    return { code: 2, failures: [messageOf(error)], notes };
  }

  const ratio = opts.ratio ?? baseline.limits?.ratio ?? DEFAULT_RATIO;
  const floorMs = opts.floorMs ?? baseline.limits?.floor_ms ?? DEFAULT_FLOOR_MS;
  const floorPx = opts.floorPx ?? baseline.limits?.floor_px ?? DEFAULT_FLOOR_PX;
  const parityMarginMs = opts.parityMarginMs ?? baseline.limits?.parity_margin_ms ?? DEFAULT_PARITY_MARGIN_MS;
  const parityMarginPx = opts.parityMarginPx ?? baseline.limits?.parity_margin_px ?? DEFAULT_PARITY_MARGIN_PX;
  const maxLateFrames = baseline.limits?.max_late_frames ?? MAX_LATE_FRAMES;

  for (const [engine, baseEngine] of Object.entries(baseline.engines)) {
    const runEngine = report.engines[engine];
    if (!runEngine) {
      failures.push(`${engine}: baselined engine missing from report`);
      continue;
    }

    const nf = runEngine.noise_floor;
    if (nf.late_ratio > maxLateFrames) {
      failures.push(
        `${engine}: control-frame late ratio ${(nf.late_ratio * 100).toFixed(2)}% exceeds limit ${(maxLateFrames * 100).toFixed(2)}% (${nf.late_frames}/${nf.frames}, usual ${nf.usual_ms.toFixed(1)} ms)`,
      );
    } else {
      notes.push(
        `${engine}: control noise floor usual=${nf.usual_ms.toFixed(1)}ms late=${nf.late_frames}/${nf.frames} (${(nf.late_ratio * 100).toFixed(2)}%)`,
      );
    }

    /** @type {Map<string, any>} */
    const byName = new Map(runEngine.rows.map((/** @type {any} */ r) => [r.name, r]));

    for (const prefix of REQUIRED_SCENARIO_PREFIXES) {
      const hasPrefix = runEngine.rows.some((/** @type {any} */ r) => r.name.startsWith(prefix));
      if (!hasPrefix) {
        failures.push(`${engine}: missing required scenario group '${prefix.trim()}'`);
      }
    }

    for (const [name, baseRow] of Object.entries(/** @type {any} */ (baseEngine).rows ?? {})) {
      const row = byName.get(name);
      const where = `${engine} / ${name}`;
      if (!row) {
        failures.push(`${where}: baselined scenario missing from report`);
        continue;
      }
      const b = /** @type {any} */ (baseRow);
      const floor = row.unit === "px" ? floorPx : floorMs;
      const parityMargin = row.unit === "px" ? parityMarginPx : parityMarginMs;

      // 1. Regression against committed RustTerminal baseline.
      const grew = row.rust - b.rust;
      if (b.rust > 0 && row.rust > b.rust * ratio && grew > floor) {
        failures.push(
          `${where}: RustTerminal regressed ${row.rust.toFixed(2)}${row.unit} vs baseline ${b.rust.toFixed(2)}${row.unit} ` +
            `(${(row.rust / b.rust).toFixed(2)}x, limit ${ratio}x and +${floor}${row.unit}; range ${row.low.toFixed(1)}..${row.high.toFixed(1)}, better ${row.better}/${row.rounds})`,
        );
      } else if (b.rust === 0 && grew > floor) {
        failures.push(
          `${where}: RustTerminal regressed ${row.rust.toFixed(2)}${row.unit} vs baseline 0${row.unit} (limit +${floor}${row.unit})`,
        );
      }

      // 2. Parity against xterm.js (`change = rust - xterm`, less is better).
      const allowedChange =
        typeof b.max_change === "number" && Number.isFinite(b.max_change)
          ? b.max_change
          : Math.max(parityMargin, (b.change ?? 0) + parityMargin);
      if (row.change > allowedChange) {
        failures.push(
          `${where}: RustTerminal lost parity with xterm.js (rust=${row.rust.toFixed(2)}${row.unit}, xterm=${row.xterm.toFixed(2)}${row.unit}, ` +
            `change=+${row.change.toFixed(2)}${row.unit} > allowed +${allowedChange.toFixed(2)}${row.unit}; range ${row.low.toFixed(1)}..${row.high.toFixed(1)}, better ${row.better}/${row.rounds})`,
        );
      }
    }
  }

  return { code: failures.length > 0 ? 1 : 0, failures, notes };
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  /** @type {{ report?: string, baseline?: string, writeBaseline?: string, ratio?: number, floorMs?: number, floorPx?: number, parityMarginMs?: number, parityMarginPx?: number }} */
  const out = {};
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const next = () => {
      const v = argv[(i += 1)];
      if (v === undefined) throw new Error(`${arg} requires a value`);
      return v;
    };
    if (arg === "--report") out.report = next();
    else if (arg === "--baseline") out.baseline = next();
    else if (arg === "--write-baseline") out.writeBaseline = next();
    else if (arg === "--ratio") out.ratio = Number(next());
    else if (arg === "--floor-ms") out.floorMs = Number(next());
    else if (arg === "--floor-px") out.floorPx = Number(next());
    else if (arg === "--parity-margin-ms") out.parityMarginMs = Number(next());
    else if (arg === "--parity-margin-px") out.parityMarginPx = Number(next());
    else throw new Error(`unknown argument: ${arg}`);
  }
  if (!out.report) throw new Error("--report <file> is required");
  if (Boolean(out.baseline) === Boolean(out.writeBaseline)) {
    throw new Error("exactly one of --baseline <file> or --write-baseline <file> is required");
  }
  return out;
}

/** @param {string[]} argv */
export function main(argv) {
  let args;
  try {
    args = parseArgs(argv);
  } catch (error) {
    console.error(`terminal-engines-compare: ${messageOf(error)}`);
    return 2;
  }
  const reportPath = /** @type {string} */ (args.report);
  if (!existsSync(reportPath)) {
    console.error(`terminal-engines-compare: report ${reportPath} does not exist`);
    return 2;
  }
  let report;
  try {
    report = JSON.parse(readFileSync(reportPath, "utf8"));
  } catch (error) {
    console.error(`terminal-engines-compare: ${reportPath}: ${messageOf(error)}`);
    return 2;
  }
  if (args.writeBaseline) {
    try {
      const baseline = buildParityBaseline(report);
      mkdirSync(path.dirname(args.writeBaseline), { recursive: true });
      writeFileSync(args.writeBaseline, `${JSON.stringify(baseline, null, 2)}\n`);
      console.log(`terminal-engines-compare: wrote ${args.writeBaseline}`);
      return 0;
    } catch (error) {
      console.error(`terminal-engines-compare: ${messageOf(error)}`);
      return 2;
    }
  }
  const baselinePath = /** @type {string} */ (args.baseline);
  if (!existsSync(baselinePath)) {
    console.error(`terminal-engines-compare: NO BASELINE (${baselinePath} does not exist)`);
    return 2;
  }
  let baseline;
  try {
    baseline = JSON.parse(readFileSync(baselinePath, "utf8"));
  } catch (error) {
    console.error(`terminal-engines-compare: ${baselinePath}: ${messageOf(error)}`);
    return 2;
  }
  const verdict = compareParity(baseline, report, {
    ratio: args.ratio,
    floorMs: args.floorMs,
    floorPx: args.floorPx,
    parityMarginMs: args.parityMarginMs,
    parityMarginPx: args.parityMarginPx,
  });
  for (const note of verdict.notes) console.log(`note: ${note}`);
  for (const failure of verdict.failures) console.error(`FAIL: ${failure}`);
  if (verdict.code === 0) {
    console.log(`OK: browser terminal parity within baseline and xterm.js parity limits (${Object.keys(report.engines).join(", ")})`);
  }
  return verdict.code;
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) {
  process.exitCode = main(process.argv.slice(2));
}
