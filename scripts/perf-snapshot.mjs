#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Schema-2 CI-attested telemetry publication manifest builder and validator.
 *
 * Decouples public performance claims (`docs/perf-snapshots/*.json`) from CI
 * regression baselines (`src-tauri/benches/baselines/*.json`). Every attested
 * schema-2 manifest carries CI runner provenance (`github_run_id`, `github_sha`,
 * `runner_class`, `runner_name`, `host_load1`, `measured_rows`, `stub_rows`),
 * full per-row dispersion (`min_ns`, `p50_ns`, `p95_ns`, `max_ns`, `spread_ns`),
 * `noise_floor_ns`, and optional/required Waylode + OSS competitor parity rows.
 *
 * Usage:
 *   node scripts/perf-snapshot.mjs --results <dir> --out <file>
 *     [--parity <file>] [--require-parity] [--counter-only]
 *     [--github-run-id <id>] [--github-sha <sha>] [--runner-name <name>]
 */

import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { loadResults } from "./bench-compare.mjs";

export const SNAPSHOT_SCHEMA = 2;
export const REQUIRED_PARITY_WAYLODE_CASES = [
  "waylode status --json",
  "waylode commit-graph --limit 2000 --json",
];

/** @param {unknown} v */
function isFiniteNonNeg(v) {
  return typeof v === "number" && Number.isFinite(v) && v >= 0;
}

/** @param {unknown} v */
function isNonEmptyString(v) {
  return typeof v === "string" && v.trim().length > 0;
}

/**
 * Extracts `noise_floor_ns` from a schema-1 bench report.
 * @param {any} report
 * @returns {number | null}
 */
export function extractReportNoiseFloorNs(report) {
  if (isFiniteNonNeg(report?.methodology?.noise_floor_ns)) {
    return report.methodology.noise_floor_ns;
  }
  /** @type {number | null} */
  let maxFromRows = null;
  for (const row of Object.values(report?.rows ?? {})) {
    const nf = /** @type {any} */ (row)?.metrics?.noise_floor_ns;
    if (isFiniteNonNeg(nf)) {
      maxFromRows = maxFromRows === null ? nf : Math.max(maxFromRows, nf);
    }
  }
  if (maxFromRows !== null) return maxFromRows;

  // Fall back to paired null A / null B rows if present.
  /** @type {Map<string, { a?: number, b?: number }>} */
  const pairs = new Map();
  for (const [name, row] of Object.entries(report?.rows ?? {})) {
    const m = /^(.*?)\bnull\s+([AB])\b(.*)$/i.exec(name);
    if (!m) continue;
    const key = `${m[1].trim()}|${m[3].trim()}`;
    const slot = pairs.get(key) ?? {};
    const minNs = /** @type {any} */ (row)?.min_ns;
    if (isFiniteNonNeg(minNs)) {
      if (m[2].toUpperCase() === "A") slot.a = minNs;
      else slot.b = minNs;
      pairs.set(key, slot);
    }
  }
  /** @type {number | null} */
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
 * Classifies whether a benchmark row is a `min_ns <= 1` placeholder/stub.
 * @param {any} row
 */
export function isStubRow(row) {
  return typeof row?.min_ns === "number" && row.min_ns <= 1;
}

/**
 * Validates a schema-2 publication manifest. Fails closed on missing CI
 * attestation, local-laptop runner classes, undisclosed stubs, missing
 * dispersion or noise-floor fields, or missing mandatory Waylode parity rows.
 *
 * @param {any} manifest
 * @param {{ where?: string, requireParity?: boolean }} [options]
 * @returns {{ ok: boolean, errors: string[] }}
 */
export function validateSnapshot(manifest, options = {}) {
  const where = options.where ?? "snapshot";
  const requireParity = Boolean(options.requireParity);
  /** @type {string[]} */
  const errors = [];

  if (!manifest || typeof manifest !== "object" || Array.isArray(manifest)) {
    return { ok: false, errors: [`${where}: manifest must be a JSON object`] };
  }
  if (manifest.schema !== SNAPSHOT_SCHEMA) {
    errors.push(`${where}: schema ${manifest.schema}, expected ${SNAPSHOT_SCHEMA}`);
  }
  for (const field of ["runner_class", "os", "arch"]) {
    if (!isNonEmptyString(manifest[field])) {
      errors.push(`${where}: missing non-empty string field ${field}`);
    }
  }

  const status = manifest.status;
  if (status !== "attested" && status !== "pending_attestation") {
    errors.push(`${where}: status must be "attested" or "pending_attestation" (got ${JSON.stringify(status)})`);
    return { ok: false, errors };
  }

  if (status === "pending_attestation") {
    if (!isNonEmptyString(manifest.pending_reason)) {
      errors.push(`${where}: pending_attestation manifest must include a non-empty pending_reason`);
    }
    if (manifest.benches && Object.keys(manifest.benches).length > 0) {
      errors.push(`${where}: pending_attestation manifest must not contain benches`);
    }
    if (manifest.parity != null) {
      errors.push(`${where}: pending_attestation manifest must not contain parity rows`);
    }
    return { ok: errors.length === 0, errors };
  }

  // status === "attested"
  if (typeof manifest.runner_class === "string" && manifest.runner_class.startsWith("local-")) {
    errors.push(
      `${where}: runner_class "${manifest.runner_class}" is a local host class and cannot be published as attested`,
    );
  }

  const att = manifest.attestation;
  if (!att || typeof att !== "object" || Array.isArray(att)) {
    errors.push(`${where}: missing attestation object`);
  } else {
    if (typeof att.github_run_id !== "string" || !/^\d+$/.test(att.github_run_id)) {
      errors.push(`${where}: attestation.github_run_id must be a numeric string`);
    }
    if (typeof att.github_sha !== "string" || !/^[0-9a-f]{7,40}$/i.test(att.github_sha)) {
      errors.push(`${where}: attestation.github_sha must be a valid git hex SHA`);
    }
    if (!isNonEmptyString(att.runner_class) || att.runner_class !== manifest.runner_class) {
      errors.push(`${where}: attestation.runner_class must match manifest.runner_class`);
    }
    if (!isNonEmptyString(att.runner_name)) {
      errors.push(`${where}: attestation.runner_name must be a non-empty string`);
    }
    if (!isFiniteNonNeg(att.host_load1)) {
      errors.push(`${where}: attestation.host_load1 must be a finite non-negative number`);
    }
    if (!Number.isInteger(att.measured_rows) || att.measured_rows < 0) {
      errors.push(`${where}: attestation.measured_rows must be a non-negative integer`);
    }
    if (!Number.isInteger(att.stub_rows) || att.stub_rows < 0) {
      errors.push(`${where}: attestation.stub_rows must be a non-negative integer`);
    }
  }

  const benches = manifest.benches;
  if (!benches || typeof benches !== "object" || Object.keys(benches).length === 0) {
    errors.push(`${where}: attested manifest must include at least one benchmark in benches`);
  } else {
    let actualMeasured = 0;
    let actualStubs = 0;
    for (const [benchName, bench] of Object.entries(benches)) {
      const b = /** @type {any} */ (bench);
      if (!isFiniteNonNeg(b?.noise_floor_ns)) {
        errors.push(`${where}: bench ${benchName} missing finite non-negative noise_floor_ns`);
      }
      const rows = b?.rows;
      if (!rows || typeof rows !== "object" || Object.keys(rows).length === 0) {
        errors.push(`${where}: bench ${benchName} has no rows`);
        continue;
      }
      for (const [rowName, row] of Object.entries(rows)) {
        const r = /** @type {any} */ (row);
        const loc = `${where}: ${benchName} / ${rowName}`;
        if (!Number.isInteger(r?.n) || r.n < 1) {
          errors.push(`${loc}: missing positive integer n`);
        }
        for (const stat of ["min_ns", "p50_ns", "p95_ns", "max_ns", "spread_ns", "noise_floor_ns"]) {
          if (!isFiniteNonNeg(r?.[stat])) {
            errors.push(`${loc}: missing finite non-negative ${stat}`);
          }
        }
        if (isStubRow(r)) {
          actualStubs += 1;
          if (!manifest.counter_only && r.time_gated !== false) {
            errors.push(`${loc}: time_gated row has stub min_ns=${r.min_ns}`);
          }
        } else {
          actualMeasured += 1;
        }
      }
    }
    if (att && typeof att === "object") {
      if (att.measured_rows !== actualMeasured) {
        errors.push(
          `${where}: attestation.measured_rows (${att.measured_rows}) does not match actual measured rows (${actualMeasured})`,
        );
      }
      if (att.stub_rows !== actualStubs) {
        errors.push(
          `${where}: attestation.stub_rows (${att.stub_rows}) does not match actual stub rows (${actualStubs})`,
        );
      }
    }
    if (!manifest.counter_only && actualMeasured === 0) {
      errors.push(`${where}: non-counter-only attested manifest must have measured_rows > 0`);
    }
  }

  if (requireParity && !manifest.parity) {
    errors.push(`${where}: missing required parity section`);
  }
  if (manifest.parity != null) {
    const p = manifest.parity;
    if (typeof p !== "object" || Array.isArray(p)) {
      errors.push(`${where}: parity must be an object`);
    } else {
      if (!isFiniteNonNeg(p.noise_floor_ns)) {
        errors.push(`${where}: parity.noise_floor_ns must be a finite non-negative number`);
      }
      const pRows = p.rows;
      if (!pRows || typeof pRows !== "object" || Object.keys(pRows).length === 0) {
        errors.push(`${where}: parity.rows must be non-empty`);
      } else {
        for (const requiredCase of REQUIRED_PARITY_WAYLODE_CASES) {
          if (!pRows[requiredCase]) {
            errors.push(`${where}: parity.rows missing mandatory Waylode case "${requiredCase}"`);
          }
        }
        for (const [rowName, row] of Object.entries(pRows)) {
          const r = /** @type {any} */ (row);
          const loc = `${where}: parity / ${rowName}`;
          if (!Number.isInteger(r?.n) || r.n < 1) {
            errors.push(`${loc}: missing positive integer n`);
          }
          for (const stat of ["min_ns", "p50_ns", "p95_ns", "max_ns", "spread_ns", "noise_floor_ns"]) {
            if (!isFiniteNonNeg(r?.[stat])) {
              errors.push(`${loc}: missing finite non-negative ${stat}`);
            }
          }
        }
      }
    }
  }

  return { ok: errors.length === 0, errors };
}

/**
 * Builds a schema-2 attested publication manifest from schema-1 Rust bench
 * reports and optional/required competitor-parity JSON.
 *
 * @param {{
 *   results: Record<string, any>,
 *   parity?: any | null,
 *   requireParity?: boolean,
 *   counterOnly?: boolean,
 *   attestation: {
 *     github_run_id: string,
 *     github_sha: string,
 *     runner_class?: string,
 *     runner_name: string,
 *     host_load1?: number | null,
 *     workflow?: string,
 *     generated_at?: string,
 *   },
 * }} params
 */
export function buildAttestedSnapshot(params) {
  const reports = Object.values(params.results ?? {});
  if (reports.length === 0) {
    throw new Error("cannot build schema-2 snapshot from zero bench reports");
  }
  const classes = new Set(reports.map((r) => r.runner_class));
  if (classes.size !== 1) {
    throw new Error(`bench reports span multiple runner classes: ${[...classes].join(", ")}`);
  }
  const sample = reports[0];
  const runnerClass = params.attestation.runner_class || sample.runner_class;
  const counterOnly = Boolean(params.counterOnly);

  /** @type {Record<string, any>} */
  const benches = {};
  let measuredRows = 0;
  let stubRows = 0;
  /** @type {number[]} */
  const loadSamples = [];

  for (const report of reports.sort((a, b) => a.bench.localeCompare(b.bench))) {
    const load1 = report.host?.start?.load?.value?.[0];
    if (isFiniteNonNeg(load1)) loadSamples.push(load1);
    const benchNoiseFloor = extractReportNoiseFloorNs(report);
    if (!isFiniteNonNeg(benchNoiseFloor)) {
      throw new Error(`bench ${report.bench} is missing noise_floor_ns (methodology or row metrics)`);
    }

    /** @type {Record<string, any>} */
    const rows = {};
    for (const [rowName, rawRow] of Object.entries(report.rows)) {
      const r = /** @type {any} */ (rawRow);
      const min_ns = counterOnly ? 1 : r.min_ns;
      const p50_ns = counterOnly ? 1 : r.p50_ns;
      const p95_ns = counterOnly ? 1 : r.p95_ns;
      const max_ns = counterOnly ? 1 : r.max_ns;
      const spread_ns = counterOnly
        ? 0
        : isFiniteNonNeg(r.spread_ns)
          ? r.spread_ns
          : isFiniteNonNeg(p95_ns) && isFiniteNonNeg(min_ns)
            ? Math.max(0, p95_ns - min_ns)
            : undefined;
      const rowNoiseFloor = isFiniteNonNeg(r.metrics?.noise_floor_ns)
        ? r.metrics.noise_floor_ns
        : benchNoiseFloor;

      const builtRow = {
        n: r.n,
        time_gated: counterOnly ? false : r.time_gated !== false,
        min_ns,
        p50_ns,
        p95_ns,
        max_ns,
        spread_ns,
        noise_floor_ns: rowNoiseFloor,
        counters: r.counters ?? {},
        ...(r.metrics && Object.keys(r.metrics).length > 0 ? { metrics: r.metrics } : {}),
      };
      if (isStubRow(builtRow)) stubRows += 1;
      else measuredRows += 1;
      rows[rowName] = builtRow;
    }

    benches[report.bench] = {
      commit: report.commit ?? params.attestation.github_sha,
      smoke: Boolean(report.smoke),
      cpu_count: report.cpu_count,
      load1: isFiniteNonNeg(load1) ? load1 : null,
      noise_floor_ns: benchNoiseFloor,
      rows,
    };
  }

  const resolvedLoad1 = isFiniteNonNeg(params.attestation.host_load1)
    ? params.attestation.host_load1
    : loadSamples.length > 0
      ? Number((loadSamples.reduce((a, b) => a + b, 0) / loadSamples.length).toFixed(2))
      : null;

  /** @type {any} */
  let normalizedParity = null;
  if (params.parity) {
    const p = params.parity;
    const pNoiseFloor = extractReportNoiseFloorNs(p);
    /** @type {Record<string, any>} */
    const pRows = {};
    for (const [rowName, rawRow] of Object.entries(p.rows ?? {})) {
      const r = /** @type {any} */ (rawRow);
      const rowNf = isFiniteNonNeg(r.metrics?.noise_floor_ns) ? r.metrics.noise_floor_ns : pNoiseFloor;
      pRows[rowName] = {
        n: r.n,
        min_ns: r.min_ns,
        p50_ns: r.p50_ns,
        p95_ns: r.p95_ns,
        max_ns: r.max_ns,
        spread_ns: isFiniteNonNeg(r.spread_ns) ? r.spread_ns : Math.max(0, r.p95_ns - r.min_ns),
        noise_floor_ns: rowNf,
        counters: r.counters ?? {},
      };
    }
    normalizedParity = {
      commit: p.commit ?? params.attestation.github_sha,
      runner_class: p.runner_class ?? runnerClass,
      os: p.os ?? sample.os,
      arch: p.arch ?? sample.arch,
      cpu_count: p.cpu_count ?? sample.cpu_count,
      repo: p.methodology?.repo ?? "GitPulse",
      interleaved_ab: Boolean(p.methodology?.interleaved_ab),
      noise_floor_ns: pNoiseFloor,
      paid_accounts_required: p.methodology?.paid_accounts_required ?? 0,
      tools_detected: p.methodology?.tools_detected ?? [],
      rows: pRows,
    };
  }

  const manifest = {
    schema: SNAPSHOT_SCHEMA,
    runner_class: runnerClass,
    os: sample.os,
    arch: sample.arch,
    status: "attested",
    ...(counterOnly ? { counter_only: true } : {}),
    attestation: {
      github_run_id: String(params.attestation.github_run_id ?? ""),
      github_sha: String(params.attestation.github_sha ?? ""),
      runner_class: runnerClass,
      runner_name: String(params.attestation.runner_name ?? ""),
      host_load1: resolvedLoad1,
      measured_rows: measuredRows,
      stub_rows: stubRows,
      workflow: params.attestation.workflow ?? ".github/workflows/benches.yml",
      generated_at: params.attestation.generated_at ?? new Date().toISOString(),
    },
    benches,
    parity: normalizedParity,
  };

  const verdict = validateSnapshot(manifest, {
    where: runnerClass,
    requireParity: Boolean(params.requireParity),
  });
  if (!verdict.ok) {
    throw new Error(`invalid schema-2 snapshot:\n- ${verdict.errors.join("\n- ")}`);
  }
  return manifest;
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  /** @type {{ results?: string, out?: string, parity?: string, requireParity: boolean, counterOnly: boolean, githubRunId?: string, githubSha?: string, runnerName?: string, runnerClass?: string, hostLoad1?: number }} */
  const out = { requireParity: false, counterOnly: false };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const next = () => {
      const v = argv[(i += 1)];
      if (v === undefined) throw new Error(`${arg} requires a value`);
      return v;
    };
    if (arg === "--results") out.results = next();
    else if (arg === "--out") out.out = next();
    else if (arg === "--parity") out.parity = next();
    else if (arg === "--require-parity") out.requireParity = true;
    else if (arg === "--counter-only") out.counterOnly = true;
    else if (arg === "--github-run-id") out.githubRunId = next();
    else if (arg === "--github-sha") out.githubSha = next();
    else if (arg === "--runner-name") out.runnerName = next();
    else if (arg === "--runner-class") out.runnerClass = next();
    else if (arg === "--host-load1") out.hostLoad1 = Number(next());
    else throw new Error(`unknown argument: ${arg}`);
  }
  if (!out.results) throw new Error("--results <dir> is required");
  if (!out.out) throw new Error("--out <file> is required");
  return out;
}

/** @param {string[]} argv */
export function main(argv) {
  try {
    const args = parseArgs(argv);
    const results = loadResults(/** @type {string} */ (args.results));
    let parity = null;
    if (args.parity) {
      if (!existsSync(args.parity)) {
        throw new Error(`parity report not found: ${args.parity}`);
      }
      parity = JSON.parse(readFileSync(args.parity, "utf8"));
    }
    const manifest = buildAttestedSnapshot({
      results,
      parity,
      requireParity: args.requireParity,
      counterOnly: args.counterOnly,
      attestation: {
        github_run_id: args.githubRunId ?? process.env.GITHUB_RUN_ID ?? "",
        github_sha: args.githubSha ?? process.env.GITHUB_SHA ?? "",
        runner_class: args.runnerClass ?? process.env.GITPULSE_BENCH_RUNNER_CLASS,
        runner_name: args.runnerName ?? process.env.RUNNER_NAME ?? "",
        host_load1: args.hostLoad1,
      },
    });
    const outPath = path.resolve(/** @type {string} */ (args.out));
    mkdirSync(path.dirname(outPath), { recursive: true });
    writeFileSync(outPath, `${JSON.stringify(manifest, null, 2)}\n`, "utf8");
    console.log(
      `perf-snapshot: wrote ${outPath} (schema 2, class ${manifest.runner_class}, ` +
        `run ${manifest.attestation.github_run_id}, measured=${manifest.attestation.measured_rows}, ` +
        `stubs=${manifest.attestation.stub_rows}${manifest.parity ? `, parity=${Object.keys(manifest.parity.rows).length} rows` : ""})`,
    );
    return 0;
  } catch (error) {
    console.error(`perf-snapshot: ${error instanceof Error ? error.message : String(error)}`);
    return 2;
  }
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) {
  process.exitCode = main(process.argv.slice(2));
}
