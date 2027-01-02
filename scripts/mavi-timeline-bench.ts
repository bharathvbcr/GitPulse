#!/usr/bin/env bun
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Reproducible Mavi timeline micro-benchmark measuring `applyLine`, `toRows`,
 * and `allTurnTotals` at 501, 2,001, and 3,800 items across repeated runs with
 * median, p95, and min/max spread.
 *
 * Usage:
 *   bun scripts/mavi-timeline-bench.ts [--runs 7] [--iters 40] [--json <path>]
 */

import { mkdirSync, writeFileSync } from "node:fs";
import path from "node:path";
import { allTurnTotals } from "../src/lib/mavi/changes";
import { applyLine, emptyThread } from "../src/lib/mavi/reduce";
import { toRows } from "../src/lib/mavi/rows";
import type { ThreadState } from "../src/lib/mavi/types";

interface MetricSummary {
  n: number;
  min_ms: number;
  median_ms: number;
  p95_ms: number;
  max_ms: number;
  spread_ms: number;
}

interface SizeRun {
  run_index: number;
  apply_line_median_ms: number;
  to_rows_median_ms: number;
  all_turn_totals_median_ms: number;
  combined_median_ms: number;
  combined_p95_ms: number;
  row_count: number;
  turn_count: number;
}

interface SizeReport {
  target_items: number;
  actual_items: number;
  row_count: number;
  turn_count: number;
  iters_per_run: number;
  runs: SizeRun[];
  summary: {
    apply_line_ms: MetricSummary;
    to_rows_ms: MetricSummary;
    all_turn_totals_ms: MetricSummary;
    combined_ms: MetricSummary;
  };
}

const ROOT = "/repo";
const TARGET_SIZES = [501, 2001, 3800] as const;

function parseArgs(argv: string[]) {
  let runs = 7;
  let iters = 40;
  let jsonPath: string | null = null;
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]!;
    if (arg === "--runs") {
      runs = Math.max(5, Number(argv[++i] ?? 7));
    } else if (arg === "--iters") {
      iters = Math.max(10, Number(argv[++i] ?? 40));
    } else if (arg === "--json") {
      jsonPath = argv[++i] ?? null;
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }
  return { runs, iters, jsonPath };
}

function percentile(sorted: number[], q: number): number {
  if (sorted.length === 0) return 0;
  const rank = Math.round((sorted.length - 1) * q);
  return sorted[Math.min(sorted.length - 1, Math.max(0, rank))]!;
}

function round4(n: number): number {
  return Math.round(n * 10000) / 10000;
}

function summarize(values: number[]): MetricSummary {
  const sorted = [...values].sort((a, b) => a - b);
  const min = sorted[0] ?? 0;
  const max = sorted[sorted.length - 1] ?? 0;
  return {
    n: sorted.length,
    min_ms: round4(min),
    median_ms: round4(percentile(sorted, 0.5)),
    p95_ms: round4(percentile(sorted, 0.95)),
    max_ms: round4(max),
    spread_ms: round4(max - min),
  };
}

/**
 * Builds a realistic multi-turn Mavi thread with `targetItems` items:
 * each turn has a user prompt, thinking block, read/edit/bash tool calls with
 * results, an assistant prose block, and a turn_end marker.
 */
function buildThread(targetItems: number): { state: ThreadState; nextTurn: number; nextSeq: number } {
  const state = emptyThread();
  let turn = 0;
  let seq = 1;
  let toolSeq = 0;

  while (state.items.length < targetItems - 1) {
    turn += 1;
    applyLine(state, JSON.stringify({ type: "mavi_user", text: `Turn ${turn}: inspect and update module ${turn}`, turn }), seq++, 1000 + seq);
    if (state.items.length >= targetItems - 1) break;

    applyLine(
      state,
      JSON.stringify({
        type: "assistant",
        message: { id: `th-${turn}`, content: [{ type: "thinking", thinking: `Checking files for turn ${turn}.` }] },
      }),
      seq++,
      1000 + seq,
    );
    if (state.items.length >= targetItems - 1) break;

    const readId = `tool-r-${++toolSeq}`;
    applyLine(
      state,
      JSON.stringify({
        type: "assistant",
        message: { id: `m-${readId}`, content: [{ type: "tool_use", id: readId, name: "Read", input: { file_path: `${ROOT}/src/mod_${turn % 25}.ts` } }] },
      }),
      seq++,
      1000 + seq,
    );
    applyLine(
      state,
      JSON.stringify({
        type: "user",
        message: { content: [{ type: "tool_result", tool_use_id: readId, content: "export const ok = true;\n" }] },
      }),
      seq++,
      1000 + seq,
    );
    if (state.items.length >= targetItems - 1) break;

    const editId = `tool-e-${++toolSeq}`;
    applyLine(
      state,
      JSON.stringify({
        type: "assistant",
        message: {
          id: `m-${editId}`,
          content: [
            {
              type: "tool_use",
              id: editId,
              name: "Edit",
              input: {
                file_path: `${ROOT}/src/mod_${turn % 25}.ts`,
                old_string: "export const ok = true;",
                new_string: `export const ok = true;\nexport const turn_${turn} = ${turn};`,
              },
            },
          ],
        },
      }),
      seq++,
      1000 + seq,
    );
    applyLine(
      state,
      JSON.stringify({
        type: "user",
        message: { content: [{ type: "tool_result", tool_use_id: editId, content: "edited" }] },
        tool_use_result: {
          structuredPatch: [{ oldStart: 1, oldLines: 1, newStart: 1, newLines: 2, lines: [" export const ok = true;", `+export const turn_${turn} = ${turn};`] }],
        },
      }),
      seq++,
      1000 + seq,
    );
    if (state.items.length >= targetItems - 1) break;

    applyLine(
      state,
      JSON.stringify({
        type: "assistant",
        message: { id: `asst-${turn}`, content: [{ type: "text", text: `Completed update for turn ${turn} in \`src/mod_${turn % 25}.ts\`.` }] },
      }),
      seq++,
      1000 + seq,
    );
    if (state.items.length >= targetItems - 1) break;

    applyLine(
      state,
      JSON.stringify({ type: "result", subtype: "success", duration_ms: 420, total_cost_usd: turn * 0.01 }),
      seq++,
      1000 + seq,
    );
  }

  return { state, nextTurn: turn + 1, nextSeq: seq };
}

function measureSize(targetItems: number, runs: number, iters: number): SizeReport {
  const runResults: SizeRun[] = [];
  const allApplySamples: number[] = [];
  const allToRowsSamples: number[] = [];
  const allTotalsSamples: number[] = [];
  const allCombinedSamples: number[] = [];

  let actualItems = 0;
  let lastRowCount = 0;
  let lastTurnCount = 0;

  // Warmup
  {
    const { state, nextSeq } = buildThread(targetItems);
    toRows(state.items, ROOT);
    allTurnTotals(state, ROOT);
    applyLine(
      state,
      JSON.stringify({ type: "assistant", message: { id: "warmup-msg", content: [{ type: "text", text: "warmup" }] } }),
      nextSeq,
      99999,
    );
    toRows(state.items, ROOT);
    allTurnTotals(state, ROOT);
  }

  for (let r = 0; r < runs; r++) {
    // Keep thread length near targetItems by starting slightly below targetItems - iters.
    const baseTarget = Math.max(20, targetItems - iters);
    const { state, nextTurn, nextSeq } = buildThread(baseTarget);
    let seq = nextSeq;
    // Prime caches on the base thread before timing incremental updates.
    toRows(state.items, ROOT);
    allTurnTotals(state, ROOT);

    const applySamples: number[] = [];
    const rowsSamples: number[] = [];
    const totalsSamples: number[] = [];
    const combinedSamples: number[] = [];

    for (let i = 0; i < iters; i++) {
      const line =
        i % 3 === 0
          ? JSON.stringify({
              type: "assistant",
              message: {
                id: `bench-tool-${r}-${i}`,
                content: [
                  {
                    type: "tool_use",
                    id: `bt-${r}-${i}`,
                    name: "Edit",
                    input: { file_path: `${ROOT}/src/bench_${i % 10}.ts`, old_string: "a", new_string: "b\nc" },
                  },
                ],
              },
            })
          : JSON.stringify({
              type: "assistant",
              message: { id: `bench-asst-${r}-${i}`, content: [{ type: "text", text: `Incremental reply ${nextTurn}-${i}` }] },
            });

      const t0 = performance.now();
      applyLine(state, line, seq++, 20000 + seq);
      const t1 = performance.now();
      const rows = toRows(state.items, ROOT);
      const t2 = performance.now();
      const totals = allTurnTotals(state, ROOT);
      const t3 = performance.now();

      const applyMs = t1 - t0;
      const rowsMs = t2 - t1;
      const totalsMs = t3 - t2;
      const combinedMs = rowsMs + totalsMs;

      applySamples.push(applyMs);
      rowsSamples.push(rowsMs);
      totalsSamples.push(totalsMs);
      combinedSamples.push(combinedMs);

      allApplySamples.push(applyMs);
      allToRowsSamples.push(rowsMs);
      allTotalsSamples.push(totalsMs);
      allCombinedSamples.push(combinedMs);

      lastRowCount = rows.length;
      lastTurnCount = totals.size;
    }

    actualItems = state.items.length;
    const sortedCombined = [...combinedSamples].sort((a, b) => a - b);
    runResults.push({
      run_index: r + 1,
      apply_line_median_ms: round4(percentile([...applySamples].sort((a, b) => a - b), 0.5)),
      to_rows_median_ms: round4(percentile([...rowsSamples].sort((a, b) => a - b), 0.5)),
      all_turn_totals_median_ms: round4(percentile([...totalsSamples].sort((a, b) => a - b), 0.5)),
      combined_median_ms: round4(percentile(sortedCombined, 0.5)),
      combined_p95_ms: round4(percentile(sortedCombined, 0.95)),
      row_count: lastRowCount,
      turn_count: lastTurnCount,
    });
  }

  return {
    target_items: targetItems,
    actual_items: actualItems,
    row_count: lastRowCount,
    turn_count: lastTurnCount,
    iters_per_run: iters,
    runs: runResults,
    summary: {
      apply_line_ms: summarize(allApplySamples),
      to_rows_ms: summarize(allToRowsSamples),
      all_turn_totals_ms: summarize(allTotalsSamples),
      combined_ms: summarize(allCombinedSamples),
    },
  };
}

function main() {
  const { runs, iters, jsonPath } = parseArgs(process.argv.slice(2));
  const sizes = TARGET_SIZES.map((target) => measureSize(target, runs, iters));
  const bunVersion = (globalThis as { Bun?: { version?: string } }).Bun?.version;
  const report = {
    schema_version: 1,
    benchmark: "mavi-timeline-derivation",
    runtime: bunVersion ? `bun ${bunVersion}` : `node ${process.version}`,
    platform: process.platform,
    arch: process.arch,
    runs_per_size: runs,
    iters_per_run: iters,
    sizes,
  };

  for (const s of sizes) {
    console.log(
      `items=${s.actual_items} rows=${s.row_count} | applyLine p50=${s.summary.apply_line_ms.median_ms}ms | toRows p50=${s.summary.to_rows_ms.median_ms}ms | allTurnTotals p50=${s.summary.all_turn_totals_ms.median_ms}ms | combined p50=${s.summary.combined_ms.median_ms}ms p95=${s.summary.combined_ms.p95_ms}ms (min=${s.summary.combined_ms.min_ms}ms max=${s.summary.combined_ms.max_ms}ms)`,
    );
  }

  if (jsonPath) {
    const resolved = path.resolve(jsonPath);
    mkdirSync(path.dirname(resolved), { recursive: true });
    writeFileSync(resolved, `${JSON.stringify(report, null, 2)}\n`);
    console.log(`Wrote ${resolved}`);
  }
}

main();
