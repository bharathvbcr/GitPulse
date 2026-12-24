#!/usr/bin/env bun
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Parse throughput of the Rust terminal engine (wasm) against xterm.js on the
 * same bytes, in Chrome or the system WKWebView. No drawing in either arm.
 *
 *   bun scripts/term-engine-bench.mjs <chrome|webkit> [rounds] [MiB]
 *
 * Arms run interleaved; `max` over the rounds is the figure least touched by
 * the host's load, the median says how usual it is.
 */
import { runHarnessPage } from "./harness-page-runner.mjs";

const [engine = "webkit", rounds = "9", mib = "32"] = process.argv.slice(2);
const { errors, rows } = await runHarnessPage({
  engine: /** @type {"chrome" | "webkit"} */ (engine), page: "/harness/term-engine.html",
  query: `rounds=${Number(rounds)}&mib=${Number(mib)}`, deadlineSeconds: 200,
});
if (errors.length) { console.error(errors.join("\n")); process.exitCode = 1; }
/** @param {number[]} v */
const median = (v) => [...v].sort((a, b) => a - b)[Math.floor(v.length / 2)];
const arms = [...new Set(rows.map((r) => r.arm))];
console.log(`${engine}: MiB/s, max / median of ${rounds} interleaved rounds`);
for (const corpus of [...new Set(rows.map((r) => r.corpus))]) {
  const cells = arms.map((arm) => {
    const v = rows.filter((r) => r.corpus === corpus && r.arm === arm).map((r) => r.mibs);
    const row = rows.find((r) => r.corpus === corpus && r.arm === arm && r.rowBytes)?.rowBytes;
    return `${arm} ${Math.max(...v).toFixed(0)} / ${median(v).toFixed(0)}${row ? ` (${row.toFixed(0)} B a history row)` : ""}`;
  });
  console.log(`  ${corpus.padEnd(8)} ${cells.join("   ")}`);
}
