#!/usr/bin/env node
/**
 * Local-only CI:local telemetry aggregator.
 *
 * Reads redacted JSONL telemetry written by `src-tauri/src/ci_local.rs`
 * (strictly opt-in via WAYLODE_CI_LOCAL_TELEMETRY=1) and summarizes:
 *   - Scoped vs full-suite run counts and fallback percentage
 *   - Fallback reason breakdown (fixed enum categories only)
 *   - Median duration for affected vs full-suite runs and median duration ratio
 *   - Estimated wall-time savings percentage
 *   - Per-step-category median durations
 *
 * Strictly allowlists numeric/enum fields so repository paths, file names,
 * symbol names, or URLs can never be exported in summaries.
 */

import { existsSync, readFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

export const ALLOWED_FALLBACK_REASONS = new Set([
  "no_seeds",
  "git_status_error",
  "graph_untrusted",
  "no_affected_tests",
  "uncovered_runner",
  "missing_ci_runner",
  "rust_scope_unsupported",
  "other",
]);

export const ALLOWED_STEP_CATEGORIES = new Set([
  "frontend_tests",
  "rust_tests",
  "go_tests",
  "python_tests",
  "rust_clippy",
  "format",
  "lint",
  "typecheck",
  "build",
  "other",
]);

export function defaultTelemetryPath() {
  if (process.env.WAYLODE_CI_LOCAL_TELEMETRY_PATH) {
    return process.env.WAYLODE_CI_LOCAL_TELEMETRY_PATH;
  }
  if (process.platform === "win32" && process.env.LOCALAPPDATA) {
    return path.join(process.env.LOCALAPPDATA, "waylode", "telemetry", "ci_local.jsonl");
  }
  const base = process.env.XDG_DATA_HOME || path.join(os.homedir(), ".local", "share");
  return path.join(base, "waylode", "telemetry", "ci_local.jsonl");
}

export function median(values) {
  if (!values.length) return null;
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  return sorted.length % 2 === 1 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
}

export function parseJsonl(text) {
  const records = [];
  let malformedLines = 0;
  for (const rawLine of text.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line) continue;
    try {
      const obj = JSON.parse(line);
      if (obj && typeof obj === "object") {
        records.push(obj);
      } else {
        malformedLines += 1;
      }
    } catch {
      malformedLines += 1;
    }
  }
  return { records, malformedLines };
}

export function summarizeTelemetryRecords(records, malformedLines = 0) {
  let affectedRuns = 0;
  let fullSuiteRuns = 0;
  let failClosedRuns = 0;
  const affectedDurations = [];
  const fullSuiteDurations = [];
  const affectedTestCounts = [];
  const fallbackReasonCounts = {};
  const stepDurationsByCategory = {};

  for (const rec of records) {
    const mode = rec.mode === "affected" && !rec.fail_closed ? "affected" : "full_suite";
    const durationMs =
      typeof rec.total_duration_ms === "number" && Number.isFinite(rec.total_duration_ms) && rec.total_duration_ms >= 0
        ? rec.total_duration_ms
        : null;

    if (mode === "affected") {
      affectedRuns += 1;
      if (durationMs !== null) affectedDurations.push(durationMs);
      if (typeof rec.affected_test_count === "number" && rec.affected_test_count >= 0) {
        affectedTestCounts.push(rec.affected_test_count);
      }
    } else {
      fullSuiteRuns += 1;
      if (rec.fail_closed) failClosedRuns += 1;
      if (durationMs !== null) fullSuiteDurations.push(durationMs);
      const rawReason = typeof rec.fallback_reason === "string" ? rec.fallback_reason : "other";
      const safeReason = ALLOWED_FALLBACK_REASONS.has(rawReason) ? rawReason : "other";
      fallbackReasonCounts[safeReason] = (fallbackReasonCounts[safeReason] || 0) + 1;
    }

    if (Array.isArray(rec.steps)) {
      for (const step of rec.steps) {
        if (!step || typeof step !== "object") continue;
        const rawCat = typeof step.category === "string" ? step.category : "other";
        const safeCat = ALLOWED_STEP_CATEGORIES.has(rawCat) ? rawCat : "other";
        if (typeof step.duration_ms === "number" && Number.isFinite(step.duration_ms) && step.duration_ms >= 0) {
          if (!stepDurationsByCategory[safeCat]) stepDurationsByCategory[safeCat] = [];
          stepDurationsByCategory[safeCat].push(step.duration_ms);
        }
      }
    }
  }

  const totalRuns = affectedRuns + fullSuiteRuns;
  const fallbackRate = totalRuns > 0 ? fullSuiteRuns / totalRuns : 0;
  const medianAffectedMs = median(affectedDurations);
  const medianFullSuiteMs = median(fullSuiteDurations);
  const medianDurationRatio =
    medianAffectedMs !== null && medianFullSuiteMs !== null && medianFullSuiteMs > 0
      ? Number((medianAffectedMs / medianFullSuiteMs).toFixed(4))
      : null;
  const estimatedWallTimeSavingsPct =
    medianDurationRatio !== null ? Number(((1 - medianDurationRatio) * 100).toFixed(2)) : null;

  const fallbackReasons = Object.fromEntries(
    Object.entries(fallbackReasonCounts)
      .sort((a, b) => b[1] - a[1] || a[0].localeCompare(b[0]))
      .map(([reason, count]) => [
        reason,
        {
          count,
          pct_of_runs: totalRuns > 0 ? Number(((count / totalRuns) * 100).toFixed(2)) : 0,
        },
      ]),
  );

  const stepMedianDurationsMs = Object.fromEntries(
    Object.entries(stepDurationsByCategory)
      .sort((a, b) => a[0].localeCompare(b[0]))
      .map(([cat, vals]) => [cat, median(vals)]),
  );

  return {
    schema_version: 1,
    total_runs: totalRuns,
    affected_runs: affectedRuns,
    full_suite_runs: fullSuiteRuns,
    fail_closed_runs: failClosedRuns,
    malformed_lines: malformedLines,
    fallback_rate: Number(fallbackRate.toFixed(4)),
    fallback_pct: Number((fallbackRate * 100).toFixed(2)),
    median_affected_test_count: median(affectedTestCounts),
    median_affected_duration_ms: medianAffectedMs,
    median_full_suite_duration_ms: medianFullSuiteMs,
    median_duration_ratio: medianDurationRatio,
    estimated_wall_time_savings_pct: estimatedWallTimeSavingsPct,
    fallback_reasons: fallbackReasons,
    step_median_durations_ms: stepMedianDurationsMs,
  };
}

export function formatHumanSummary(summary) {
  const lines = [
    "CI:local Telemetry Summary (redacted, local-only)",
    `  Total runs        : ${summary.total_runs} (affected: ${summary.affected_runs}, full_suite: ${summary.full_suite_runs})`,
    `  Fallback rate     : ${summary.fallback_pct}%`,
    `  Median affected   : ${summary.median_affected_duration_ms ?? "n/a"} ms`,
    `  Median full_suite : ${summary.median_full_suite_duration_ms ?? "n/a"} ms`,
    `  Median ratio      : ${summary.median_duration_ratio ?? "n/a"} (est. wall-time savings: ${summary.estimated_wall_time_savings_pct ?? "n/a"}%)`,
  ];
  const reasons = Object.entries(summary.fallback_reasons);
  if (reasons.length) {
    lines.push("  Fallback reasons  :");
    for (const [reason, info] of reasons) {
      lines.push(`    - ${reason}: ${info.count} (${info.pct_of_runs}%)`);
    }
  }
  return `${lines.join("\n")}\n`;
}

function main(argv) {
  let inputPath = defaultTelemetryPath();
  let asJson = false;
  for (let i = 0; i < argv.length; i += 1) {
    if (argv[i] === "--input" && argv[i + 1]) {
      inputPath = argv[i + 1];
      i += 1;
    } else if (argv[i] === "--json") {
      asJson = true;
    }
  }

  if (!existsSync(inputPath)) {
    const empty = summarizeTelemetryRecords([], 0);
    if (asJson) {
      process.stdout.write(`${JSON.stringify(empty, null, 2)}\n`);
    } else {
      process.stdout.write(
        "No local CI:local telemetry file found. Opt in with WAYLODE_CI_LOCAL_TELEMETRY=1.\n",
      );
    }
    return 0;
  }

  const { records, malformedLines } = parseJsonl(readFileSync(inputPath, "utf8"));
  const summary = summarizeTelemetryRecords(records, malformedLines);
  if (asJson) {
    process.stdout.write(`${JSON.stringify(summary, null, 2)}\n`);
  } else {
    process.stdout.write(formatHumanSummary(summary));
  }
  return 0;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(main(process.argv.slice(2)));
}
