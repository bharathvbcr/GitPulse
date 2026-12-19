#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Repeatable Stage 2 GPUI + `wry` bridge benchmark runner.
 *
 * Builds `crates/waylode-gpui-shell` in release mode, executes `--bench-bridge`
 * across >= 7 repeated runs (default: 9 runs x 5,000 iterations), and persists:
 *   - `docs/perf-data/stage2-gpui-shell-bench.json`
 *   - `docs/perf-data/stage2-gpui-shell-bench.md`
 *
 * Usage:
 *   node scripts/stage2-bridge-bench.mjs [--runs 9] [--iterations 5000] [--idle-ms 100]
 */
import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const CRATE_DIR = path.join(REPO_ROOT, "crates", "waylode-gpui-shell");
const PERF_DIR = path.join(REPO_ROOT, "docs", "perf-data");
const JSON_OUT = path.join(PERF_DIR, "stage2-gpui-shell-bench.json");
const MD_OUT = path.join(PERF_DIR, "stage2-gpui-shell-bench.md");

/**
 * @typedef {{ min: number, p25: number, median: number, p75: number, iqr: number, p95: number, max: number }} SpreadStats
 * @typedef {{
 *   run_index: number,
 *   direct_cmd_p50_us: number,
 *   direct_cmd_p95_us: number,
 *   tauri_json_cmd_p50_us: number,
 *   tauri_json_cmd_p95_us: number,
 *   direct_event_p50_us: number,
 *   tauri_json_event_p50_us: number,
 *   peak_rss_mib: number,
 *   idle_cpu_pct: number,
 * }} BenchSample
 * @typedef {{
 *   crate_version: string,
 *   gpui_version: string,
 *   wry_version: string,
 *   target_os: string,
 *   target_arch: string,
 *   rss_metric: string,
 *   runs: number,
 *   iterations_per_run: number,
 *   idle_window_ms: number,
 *   summary: {
 *     direct_cmd_p50_us: SpreadStats,
 *     direct_cmd_p95_us: SpreadStats,
 *     tauri_json_cmd_p50_us: SpreadStats,
 *     tauri_json_cmd_p95_us: SpreadStats,
 *     direct_event_p50_us: SpreadStats,
 *     direct_event_p95_us: SpreadStats,
 *     tauri_json_event_p50_us: SpreadStats,
 *     tauri_json_event_p95_us: SpreadStats,
 *     peak_rss_mib: SpreadStats,
 *     idle_cpu_pct: SpreadStats,
 *     cmd_p50_speedup_ratio: number,
 *     cmd_p95_speedup_ratio: number,
 *     event_p50_speedup_ratio: number,
 *     event_p95_speedup_ratio: number,
 *   },
 *   samples: BenchSample[],
 * }} BenchReport
 */

/**
 * @param {string} name
 * @param {number} fallback
 * @returns {number}
 */
function parseArg(name, fallback) {
  const idx = process.argv.indexOf(name);
  if (idx === -1 || idx + 1 >= process.argv.length) return fallback;
  const parsed = Number.parseInt(process.argv[idx + 1], 10);
  if (!Number.isFinite(parsed) || parsed <= 0) {
    throw new Error(`${name} expects a positive integer`);
  }
  return parsed;
}

/**
 * @param {number} n
 * @returns {string}
 */
function fmt(n) {
  return Number(n).toFixed(3);
}

/**
 * @param {string} label
 * @param {string} unit
 * @param {SpreadStats} s
 * @returns {string}
 */
function spreadRow(label, unit, s) {
  return `| ${label} | ${unit} | ${fmt(s.min)} | ${fmt(s.p25)} | **${fmt(s.median)}** | ${fmt(s.p75)} | ${fmt(s.iqr)} | ${fmt(s.p95)} | ${fmt(s.max)} |`;
}

/**
 * @param {BenchReport} report
 * @returns {string}
 */
function renderMarkdown(report) {
  const s = report.summary;
  const lines = [
    "# Stage 2 GPUI + `wry` Direct Bridge Benchmark Report",
    "",
    `- **Crate**: \`crates/waylode-gpui-shell\` v${report.crate_version} (\`gpui = "=${report.gpui_version}"\`, \`wry = "=${report.wry_version}"\`)`,
    `- **Target**: \`${report.target_os}/${report.target_arch}\` (release build; RSS metric: \`${report.rss_metric}\`)`,
    `- **Methodology**: ${report.runs} repeated runs × ${report.iterations_per_run.toLocaleString("en-US")} command round-trips + ${report.iterations_per_run.toLocaleString("en-US")} event dispatches per run; ${report.idle_window_ms} ms idle CPU window per run.`,
    `- **Raw data**: \`docs/perf-data/stage2-gpui-shell-bench.json\``,
    "",
    "## Summary Spread Across Repeated Runs",
    "",
    "| Metric | Unit | Min | p25 | Median | p75 | IQR | p95 | Max |",
    "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
    spreadRow("Direct Rust Bridge Command p50", "µs", s.direct_cmd_p50_us),
    spreadRow("Direct Rust Bridge Command p95", "µs", s.direct_cmd_p95_us),
    spreadRow("Tauri JSON IPC Baseline Command p50", "µs", s.tauri_json_cmd_p50_us),
    spreadRow("Tauri JSON IPC Baseline Command p95", "µs", s.tauri_json_cmd_p95_us),
    spreadRow("Direct Rust Event Channel p50", "µs", s.direct_event_p50_us),
    spreadRow("Direct Rust Event Channel p95", "µs", s.direct_event_p95_us),
    spreadRow("Tauri JSON Event Baseline p50", "µs", s.tauri_json_event_p50_us),
    spreadRow("Tauri JSON Event Baseline p95", "µs", s.tauri_json_event_p95_us),
    spreadRow("Peak Resident Memory (Peak RSS)", "MiB", s.peak_rss_mib),
    spreadRow("Idle CPU", "%", s.idle_cpu_pct),
    "",
    "## Median Speedup (Direct Rust Bridge vs Tauri JSON IPC Baseline)",
    "",
    `- **Command round-trip p50**: **${s.cmd_p50_speedup_ratio.toFixed(2)}×** faster (${fmt(s.direct_cmd_p50_us.median)} µs direct vs ${fmt(s.tauri_json_cmd_p50_us.median)} µs JSON IPC)`,
    `- **Command round-trip p95**: **${s.cmd_p95_speedup_ratio.toFixed(2)}×** faster (${fmt(s.direct_cmd_p95_us.median)} µs direct vs ${fmt(s.tauri_json_cmd_p95_us.median)} µs JSON IPC)`,
    `- **Event dispatch p50**: **${s.event_p50_speedup_ratio.toFixed(2)}×** faster (${fmt(s.direct_event_p50_us.median)} µs direct vs ${fmt(s.tauri_json_event_p50_us.median)} µs JSON event)`,
    `- **Event dispatch p95**: **${s.event_p95_speedup_ratio.toFixed(2)}×** faster (${fmt(s.direct_event_p95_us.median)} µs direct vs ${fmt(s.tauri_json_event_p95_us.median)} µs JSON event)`,
    "",
    "## Per-Run Samples",
    "",
    "| Run | Direct Cmd p50 (µs) | Direct Cmd p95 (µs) | JSON Cmd p50 (µs) | JSON Cmd p95 (µs) | Direct Evt p50 (µs) | JSON Evt p50 (µs) | Peak RSS (MiB) | Idle CPU (%) |",
    "| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
    ...report.samples.map(
      (r) =>
        `| ${r.run_index} | ${fmt(r.direct_cmd_p50_us)} | ${fmt(r.direct_cmd_p95_us)} | ${fmt(r.tauri_json_cmd_p50_us)} | ${fmt(r.tauri_json_cmd_p95_us)} | ${fmt(r.direct_event_p50_us)} | ${fmt(r.tauri_json_event_p50_us)} | ${fmt(r.peak_rss_mib)} | ${fmt(r.idle_cpu_pct)} |`,
    ),
    "",
    "## Reproducing",
    "",
    "```bash",
    "node scripts/stage2-bridge-bench.mjs --runs 9 --iterations 5000",
    "```",
    "",
  ];
  return lines.join("\n");
}

function main() {
  const runs = parseArg("--runs", 9);
  const iterations = parseArg("--iterations", 5000);
  const idleMs = parseArg("--idle-ms", 100);

  if (runs < 7) {
    throw new Error(`--runs must be >= 7 for repeated-run spread validity (got ${runs})`);
  }

  mkdirSync(PERF_DIR, { recursive: true });

  console.log(`Building crates/waylode-gpui-shell (release)...`);
  execFileSync("cargo", ["build", "--release", "--locked"], {
    cwd: CRATE_DIR,
    stdio: "inherit",
  });

  const binPath = path.join(
    CRATE_DIR,
    "target",
    "release",
    process.platform === "win32" ? "waylode-gpui-shell.exe" : "waylode-gpui-shell",
  );

  console.log(`Running ${runs} repeated benchmark rounds (${iterations} iterations/run)...`);
  execFileSync(
    binPath,
    [
      "--bench-bridge",
      "--runs",
      String(runs),
      "--iterations",
      String(iterations),
      "--idle-ms",
      String(idleMs),
      "--json-out",
      JSON_OUT,
    ],
    {
      cwd: REPO_ROOT,
      stdio: "inherit",
    },
  );

  const report = JSON.parse(readFileSync(JSON_OUT, "utf8"));
  writeFileSync(MD_OUT, renderMarkdown(report), "utf8");
  console.log(`Wrote ${path.relative(REPO_ROOT, MD_OUT)}`);
}

main();
