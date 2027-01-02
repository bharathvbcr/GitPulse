#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Automated performance-table generator and strict CI-attestation publication gate.
 *
 * Reads committed schema-2 CI-attested telemetry manifests from
 * `docs/perf-snapshots/*.json` (strictly decoupled from schema-1 regression
 * baselines in `src-tauri/benches/baselines/*.json`) and renders deterministic
 * Markdown performance and competitor-parity tables into delimited blocks
 * across tracked docs:
 *
 *   <!-- perf-table:start commit-graph-summary -->
 *   ...generated table...
 *   <!-- perf-table:end -->
 *
 *   <!-- perf-table:start committed-baselines -->
 *   ...generated table...
 *   <!-- perf-table:end -->
 *
 *   <!-- perf-table:start competitor-parity -->
 *   ...generated table...
 *   <!-- perf-table:end -->
 *
 * Fails closed (exit 2) when any manifest is missing CI attestation metadata,
 * uses a `local-*` host class as attested, omits dispersion or noise-floor
 * fields, under-reports `min_ns <= 1` stub rows, or omits mandatory Waylode
 * `status` / `commit-graph` parity rows.
 *
 * In `--check` mode (used in PR CI), exits 1 if:
 *   1. Any tracked doc with a `perf-table` block differs from the generated output, OR
 *   2. Any tracked doc (`README.md`, `docs/FEATURES.md`, `docs/WHY_WAYLODE.md`,
 *      `docs/VIEW_REFERENCE.md`) contains a stale `41 ms` / `41.07 ms` lane-solve claim.
 *
 * Never edits the frozen historical record in `docs/PERFORMANCE.md` (Pre-fix
 * baseline `a92e40fb`, superseded).
 *
 * Usage:
 *   node scripts/generate-perf-docs.mjs          # regenerate delimited blocks in-place
 *   node scripts/generate-perf-docs.mjs --check  # fail if any doc is stale or out of sync
 */

import { existsSync, readFileSync, readdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { validateSnapshot } from "./perf-snapshot.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
export const DEFAULT_SNAPSHOTS_DIR = path.join(REPO_ROOT, "docs", "perf-snapshots");

export const MANAGED_DOCS = [
  "README.md",
  "docs/FEATURES.md",
  "docs/PERFORMANCE.md",
  "docs/WHY_WAYLODE.md",
];

export const STALE_CLAIM_DOCS = [
  "README.md",
  "docs/FEATURES.md",
  "docs/WHY_WAYLODE.md",
  "docs/VIEW_REFERENCE.md",
];

const STALE_41MS_RE = /(?:~|about\s+)?41(?:\.07)?\s*ms\b/gi;

/** @param {number | null | undefined} ns */
export function fmtNs(ns) {
  if (typeof ns !== "number" || !Number.isFinite(ns)) return "—";
  if (ns >= 1e9) return `${(ns / 1e9).toFixed(2)} s`;
  if (ns >= 1e6) return `${(ns / 1e6).toFixed(2)} ms`;
  if (ns >= 1e3) return `${(ns / 1e3).toFixed(1)} us`;
  return `${ns} ns`;
}

/** @param {string | null | undefined} sha */
function shortSha(sha) {
  if (!sha) return "unknown";
  return sha.slice(0, 8);
}

/**
 * Loads all schema-2 publication snapshots sorted by filename.
 * @param {string} [snapshotsDir]
 */
export function loadSnapshots(snapshotsDir = DEFAULT_SNAPSHOTS_DIR) {
  if (!existsSync(snapshotsDir)) return [];
  const files = readdirSync(snapshotsDir)
    .filter((f) => f.endsWith(".json"))
    .sort();
  return files.map((file) => {
    const full = path.join(snapshotsDir, file);
    const data = JSON.parse(readFileSync(full, "utf8"));
    return { file, data };
  });
}

/**
 * Validates every loaded schema-2 snapshot. Returns all errors across all files.
 * @param {{ file: string, data: any }[]} snapshots
 */
export function validateSnapshots(snapshots) {
  /** @type {string[]} */
  const errors = [];
  for (const { file, data } of snapshots) {
    const verdict = validateSnapshot(data, { where: file });
    if (!verdict.ok) {
      errors.push(...verdict.errors);
    }
  }
  return errors;
}

/**
 * Computes the POSIX relative Markdown link target to `docs/PERFORMANCE.md`
 * from a repository-relative managed doc path (e.g. `README.md` ->
 * `docs/PERFORMANCE.md`, `docs/FEATURES.md` -> `PERFORMANCE.md`).
 * @param {string} [docRelPath]
 */
export function perfDocLinkTarget(docRelPath = "README.md") {
  const normalized = docRelPath.replace(/\\/g, "/");
  const fromDir = path.posix.dirname(normalized);
  return path.posix.relative(fromDir, "docs/PERFORMANCE.md") || "PERFORMANCE.md";
}

/**
 * Renders the commit-graph pipeline summary table for README.md,
 * docs/FEATURES.md, and docs/PERFORMANCE.md from CI-attested schema-2 snapshots.
 * @param {{ file: string, data: any }[]} snapshots
 * @param {string} [docRelPath]
 */
export function renderCommitGraphSummary(snapshots, docRelPath = "README.md") {
  const lines = [
    "| Host class | Mode | CI Run | Commit | Load1 | Bench | Row | min-of-N | p50 | p95 | spread | noise floor | Counters |",
    "| --- | --- | --- | --- | ---: | --- | --- | ---: | ---: | ---: | ---: | ---: | --- |",
  ];

  const wanted = [
    ["graph_diff", "lane_solver linear 100k"],
    ["graph_diff", "lane_solver merge-heavy 100k"],
    ["graph_window", "assemble 100k"],
    ["graph_window", "serialize 100k"],
    ["graph_window", "decode 100k"],
    ["commit_graph_history", "window 100k graph-on shipped: one cold walk (read and parse)"],
  ];

  for (const { data } of snapshots) {
    if (data.counter_only) continue;
    if (data.status === "pending_attestation") {
      lines.push(
        `| \`${data.runner_class}\` | pending attestation | — | — | — | — | _${data.pending_reason}_ | — | — | — | — | — | — |`,
      );
      continue;
    }
    const runId = `\`#${data.attestation.github_run_id}\``;
    const loadStr = data.attestation.host_load1.toFixed(2);
    for (const [bench, rowName] of wanted) {
      const benchEntry = data.benches?.[bench];
      const row = benchEntry?.rows?.[rowName];
      if (!row) continue;
      const mode = benchEntry.smoke
        ? `smoke (N=${row.n})`
        : `full (N=${row.n})`;
      const counters = Object.entries(row.counters ?? {})
        .map(([k, v]) => `${k}=${v}`)
        .join(", ");
      const commitSha = shortSha(benchEntry.commit ?? data.attestation.github_sha);
      lines.push(
        `| \`${data.runner_class}\` | ${mode} | ${runId} | \`${commitSha}\` | ${loadStr} | \`${bench}\` | \`${rowName}\` | ${fmtNs(row.min_ns)} | ${fmtNs(row.p50_ns)} | ${fmtNs(row.p95_ns)} | ${fmtNs(row.spread_ns)} | ${fmtNs(row.noise_floor_ns)} | ${counters || "—"} |`,
      );
    }
  }

  const perfTarget = perfDocLinkTarget(docRelPath);
  lines.push("");
  lines.push(
    `_Generated by \`node scripts/generate-perf-docs.mjs\` from CI-attested schema-2 manifests in \`docs/perf-snapshots/*.json\`. Full methodology, host load, stub disclosure, and real-repository / soak harnesses live in [docs/PERFORMANCE.md](${perfTarget})._`,
  );
  return lines.join("\n");
}

/**
 * Renders the attested snapshots overview table (including measured vs. stub
 * row disclosure and CI provenance) for docs/PERFORMANCE.md.
 * @param {{ file: string, data: any }[]} snapshots
 * @param {string} [docRelPath]
 */
export function renderCommittedBaselinesTable(snapshots, docRelPath = "docs/PERFORMANCE.md") {
  const lines = [
    "| Runner class | Status | OS / Arch | CI Run | Runner | Load1 | Benches | Measured rows | Stub rows | Commit | Mode |",
    "| --- | --- | --- | --- | --- | ---: | ---: | ---: | ---: | --- | --- |",
  ];

  for (const { data } of snapshots) {
    if (data.status === "pending_attestation") {
      lines.push(
        `| \`${data.runner_class}\` | pending attestation | \`${data.os}/${data.arch}\` | — | — | — | 0 | 0 | 0 | — | pending attestation |`,
      );
      continue;
    }
    const benchEntries = Object.entries(data.benches ?? {});
    const anySmoke = benchEntries.some(([, b]) => Boolean(/** @type {any} */ (b).smoke));
    const allSmoke = benchEntries.every(([, b]) => Boolean(/** @type {any} */ (b).smoke));
    const baseLabel = allSmoke ? "smoke (N=3)" : anySmoke ? "mixed" : "full";
    const modeLabel = data.counter_only ? `${baseLabel}, counter-only` : baseLabel;
    lines.push(
      `| \`${data.runner_class}\` | attested | \`${data.os}/${data.arch}\` | \`#${data.attestation.github_run_id}\` | \`${data.attestation.runner_name}\` | ${data.attestation.host_load1.toFixed(2)} | ${benchEntries.length} | ${data.attestation.measured_rows} | ${data.attestation.stub_rows} | \`${shortSha(data.attestation.github_sha)}\` | ${modeLabel} |`,
    );
  }

  lines.push("");
  lines.push(renderCommitGraphSummary(snapshots, docRelPath));
  return lines.join("\n");
}

/**
 * Renders the CI-attested open-source competitor parity table for
 * docs/WHY_WAYLODE.md. Never emits Waylode-less or local-laptop rows.
 * @param {{ file: string, data: any }[]} snapshots
 * @param {string} [docRelPath]
 */
export function renderCompetitorParityTable(snapshots, docRelPath = "docs/WHY_WAYLODE.md") {
  const attestedWithParity = snapshots
    .map((s) => s.data)
    .filter((d) => d.status === "attested" && d.parity && Object.keys(d.parity.rows ?? {}).length > 0);

  const preferred =
    attestedWithParity.find((d) => d.runner_class === "dedicated-macos-aarch64") ??
    attestedWithParity[0] ??
    null;

  const perfTarget = perfDocLinkTarget(docRelPath);

  if (!preferred) {
    const pendingDedicated = snapshots.find((s) => s.data.runner_class === "dedicated-macos-aarch64")?.data;
    const reason =
      pendingDedicated?.pending_reason ??
      "Awaiting fresh Tier 2 CI run (`waylode status`, `waylode commit-graph`, `git`, and runnable OSS competitors)";
    const lines = [
      `- **Status**: \`pending attestation\` — ${reason}.`,
      "- **Required attested coverage**: `waylode status --json`, `waylode commit-graph --limit 2000 --json`, `git status --porcelain=v2`, `git log --topo-order -n 2000`, and runnable headless OSS competitors (`git-town`, `gix`) with interleaved A/B `noise_floor_ns` and full dispersion.",
      "",
      "| Host class | CI Run | Commit | Load1 | Row | n | min-of-N | p50 | p95 | spread | noise floor | output bytes |",
      "| --- | --- | --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
      `| \`dedicated-macos-aarch64\` | pending attestation | — | — | _${reason}_ | — | — | — | — | — | — | — |`,
      "",
      `_Generated by \`node scripts/generate-perf-docs.mjs\` from CI-attested schema-2 manifests in \`docs/perf-snapshots/*.json\`. Full methodology lives in [docs/PERFORMANCE.md](${perfTarget})._`,
    ];
    return lines.join("\n");
  }

  const p = preferred.parity;
  const att = preferred.attestation;
  const runId = `\`#${att.github_run_id}\``;
  const commitSha = shortSha(p.commit ?? att.github_sha);
  const loadStr = att.host_load1.toFixed(2);
  const lines = [
    `- **Host**: \`${preferred.runner_class}\` (\`${preferred.os}/${preferred.arch}\`, runner \`${att.runner_name}\`, CI run ${runId}, commit \`${commitSha}\`, load1 \`${loadStr}\`)`,
    `- **Methodology**: interleaved A/B \`${Boolean(p.interleaved_ab)}\` · noise floor \`${fmtNs(p.noise_floor_ns)}\` · paid accounts required \`${p.paid_accounts_required ?? 0}\` · repo \`${p.repo ?? "GitPulse"}\``,
    "",
    "| Host class | CI Run | Commit | Load1 | Row | n | min-of-N | p50 | p95 | spread | noise floor | output bytes |",
    "| --- | --- | --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
  ];

  for (const [rowName, row] of Object.entries(p.rows)) {
    const r = /** @type {any} */ (row);
    const bytes = r.counters?.output_bytes ?? "—";
    lines.push(
      `| \`${preferred.runner_class}\` | ${runId} | \`${commitSha}\` | ${loadStr} | \`${rowName}\` | ${r.n} | ${fmtNs(r.min_ns)} | ${fmtNs(r.p50_ns)} | ${fmtNs(r.p95_ns)} | ${fmtNs(r.spread_ns)} | ${fmtNs(r.noise_floor_ns)} | ${bytes} |`,
    );
  }

  lines.push("");
  lines.push(
    `_Generated by \`node scripts/generate-perf-docs.mjs\` from CI-attested schema-2 manifests in \`docs/perf-snapshots/*.json\`. Full methodology lives in [docs/PERFORMANCE.md](${perfTarget})._`,
  );
  return lines.join("\n");
}

/**
 * Replaces all `<!-- perf-table:start <id> --> ... <!-- perf-table:end -->`
 * blocks inside `content` with freshly generated Markdown.
 * @param {string} content
 * @param {{ file: string, data: any }[]} snapshots
 * @param {string} [docRelPath]
 */
export function updatePerfBlocks(content, snapshots, docRelPath = "README.md") {
  const blockRe = /(<!--\s*perf-table:start\s+([a-z0-9-]+)\s*-->)\r?\n[\s\S]*?(<!--\s*perf-table:end\s*-->)/g;
  return content.replace(blockRe, (_full, openTag, id, closeTag) => {
    let body;
    if (id === "commit-graph-summary") {
      body = renderCommitGraphSummary(snapshots, docRelPath);
    } else if (id === "committed-baselines") {
      body = renderCommittedBaselinesTable(snapshots, docRelPath);
    } else if (id === "competitor-parity") {
      body = renderCompetitorParityTable(snapshots, docRelPath);
    } else {
      throw new Error(`unknown perf-table block id: ${id}`);
    }
    return `${openTag}\n${body}\n${closeTag}`;
  });
}

/**
 * Finds stale `41 ms` / `41.07 ms` lane-solve claims in tracked prose docs.
 * @param {string} repoRoot
 * @param {string[]} [docs]
 */
export function findStaleClaims(repoRoot = REPO_ROOT, docs = STALE_CLAIM_DOCS) {
  /** @type {{ doc: string, line: number, match: string }[]} */
  const hits = [];
  for (const rel of docs) {
    const full = path.join(repoRoot, rel);
    if (!existsSync(full)) continue;
    const lines = readFileSync(full, "utf8").split("\n");
    for (let i = 0; i < lines.length; i += 1) {
      for (const m of lines[i].matchAll(STALE_41MS_RE)) {
        hits.push({ doc: rel, line: i + 1, match: m[0] });
      }
    }
  }
  return hits;
}

/**
 * Runs generation or `--check` verification against schema-2 snapshots.
 * @param {{ check?: boolean, repoRoot?: string, snapshotsDir?: string }} [opts]
 */
export function runGenerator(opts = {}) {
  const check = Boolean(opts.check);
  const repoRoot = opts.repoRoot ?? REPO_ROOT;
  const snapshotsDir = opts.snapshotsDir ?? path.join(repoRoot, "docs", "perf-snapshots");
  const snapshots = loadSnapshots(snapshotsDir);
  if (snapshots.length === 0) {
    return {
      code: 2,
      changed: [],
      staleClaims: [],
      validationErrors: [`no schema-2 snapshot JSON files found in ${snapshotsDir}`],
      message: `no schema-2 snapshot JSON files found in ${snapshotsDir}`,
    };
  }

  const validationErrors = validateSnapshots(snapshots);
  if (validationErrors.length > 0) {
    return {
      code: 2,
      changed: [],
      staleClaims: [],
      validationErrors,
      message: `publication gate rejected invalid schema-2 snapshot(s): ${validationErrors.join("; ")}`,
    };
  }

  /** @type {string[]} */
  const changed = [];
  for (const rel of MANAGED_DOCS) {
    const full = path.join(repoRoot, rel);
    if (!existsSync(full)) continue;
    const before = readFileSync(full, "utf8");
    const after = updatePerfBlocks(before, snapshots, rel);
    if (after !== before) {
      changed.push(rel);
      if (!check) {
        writeFileSync(full, after, "utf8");
      }
    }
  }

  const staleClaims = findStaleClaims(repoRoot);
  if (check) {
    const problems = [];
    if (changed.length > 0) {
      problems.push(`out-of-sync generated perf tables in: ${changed.join(", ")}`);
    }
    if (staleClaims.length > 0) {
      problems.push(
        `stale 41 ms claims found: ${staleClaims.map((h) => `${h.doc}:${h.line} (${h.match})`).join(", ")}`,
      );
    }
    if (problems.length > 0) {
      return {
        code: 1,
        changed,
        staleClaims,
        validationErrors: [],
        message: `${problems.join("; ")}. Run \`node scripts/generate-perf-docs.mjs\` to update.`,
      };
    }
    return {
      code: 0,
      changed: [],
      staleClaims: [],
      validationErrors: [],
      message: `OK: ${MANAGED_DOCS.length} docs match ${snapshots.length} schema-2 snapshot(s) with 0 stale 41 ms claims.`,
    };
  }

  return {
    code: 0,
    changed,
    staleClaims,
    validationErrors: [],
    message:
      changed.length > 0
        ? `Updated perf tables in: ${changed.join(", ")}`
        : `All perf tables already up to date.`,
  };
}

/** @param {string[]} argv */
export function main(argv) {
  const check = argv.includes("--check");
  const res = runGenerator({ check });
  if (res.code === 0) console.log(`generate-perf-docs: ${res.message}`);
  else console.error(`generate-perf-docs: ${res.message}`);
  return res.code;
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) {
  process.exitCode = main(process.argv.slice(2));
}
