// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Times the desktop diff engine against its native port on the same inputs.
 *
 *   bun scripts/diff-engine-bench.ts [--runs 15]
 *
 * Bun runs JavaScriptCore, the engine behind the macOS and Linux webviews.
 * The view rows are the native viewer alone, headless: no GPU, and gpui's test
 * text system stands in for shaping, so a real window costs more.
 */
import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { buildOutline } from "../src/lib/diff/outline";
import { buildSplitRows, isChangeTone, lineTones, splitTones } from "../src/lib/diff/rowModel";
import { annotateAround, parseUnifiedDiff, replacementBlock, type ReplacementBlock } from "../src/lib/diff/wordDiff";

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const MANIFEST = path.join(ROOT, "crates/waylode-gpui-views/Cargo.toml");
/** Must match SCREEN_ROWS in the crate's `diff/bench.rs`. */
const SCREEN_ROWS = 60;

function manyFiles(files: number): string {
  let out = "";
  for (let f = 0; f < files; f += 1) {
    out += `diff --git a/src/f${f}.ts b/src/f${f}.ts\n--- a/src/f${f}.ts\n+++ b/src/f${f}.ts\n`;
    out += "@@ -1,60 +1,60 @@ export function f()\n";
    out += "   const unchanged = value;\n".repeat(20);
    for (let i = 0; i < 20; i += 1) out += `-  const item${i} = compute(${i}, "old");\n`;
    for (let i = 0; i < 20; i += 1) out += `+  const item${i} = compute(${i + 1}, "new", true);\n`;
    out += "   return unchanged;\n".repeat(20);
  }
  return out;
}

function longLines(pairs: number): string {
  const line = (word: string): string =>
    Array.from({ length: 240 }, (_, i) => (i % 7 === 0 ? `${word}${i}` : `k${i}`)).join(", ");
  return `@@ -1,${pairs} +1,${pairs} @@\n${`-${line("old")}\n`.repeat(pairs)}${`+${line("new")}\n`.repeat(pairs)}`;
}

const CASES: Record<string, string> = {
  "typical commit (20 files)": manyFiles(20),
  "large commit (3,000 files)": manyFiles(3_000),
  "long changed lines": longLines(1_200),
};

function median(values: number[]): number {
  const sorted = [...values].sort((a, b) => a - b);
  const mid = sorted.length >> 1;
  return sorted.length % 2 ? sorted[mid] : (sorted[mid - 1] + sorted[mid]) / 2;
}

function timeTypescript(raw: string, runs: number): Record<"parse" | "derive" | "words", number> {
  const times = { parse: [] as number[], derive: [] as number[], words: [] as number[] };
  // Unmeasured runs first, so the numbers are of optimized code.
  for (let run = -5; run < runs; run += 1) {
    const t0 = performance.now();
    const lines = parseUnifiedDiff(raw);
    const t1 = performance.now();
    buildOutline(lines);
    const tones = lineTones(lines);
    splitTones(buildSplitRows(lines));
    const t2 = performance.now();
    const first = Math.max(0, tones.findIndex(isChangeTone));
    const t3 = performance.now();
    // Rows of one block share its scan, as in DiffViewer.svelte.
    let block: ReplacementBlock | null = null;
    for (let i = first; i < Math.min(first + SCREEN_ROWS, lines.length); i += 1) {
      if (!block || i < block.start || i >= block.end) block = replacementBlock(lines, i);
      annotateAround(lines, i, block);
    }
    const t4 = performance.now();
    if (run < 0) continue;
    times.parse.push(t1 - t0);
    times.derive.push(t2 - t1);
    times.words.push(t4 - t3);
  }
  return { parse: median(times.parse), derive: median(times.derive), words: median(times.words) };
}

const runsFlag = process.argv.indexOf("--runs");
const runs = runsFlag < 0 ? 15 : Number(process.argv[runsFlag + 1]);
if (!Number.isInteger(runs) || runs < 1) throw new Error("--runs takes a positive whole number");

const cargo = ["run", "--quiet", "--release", "--locked", "--manifest-path", MANIFEST, "--"];
const dir = mkdtempSync(path.join(tmpdir(), "diff-engine-bench-"));
try {
  console.log(`Medians in ms over ${runs} runs, ${process.platform}-${process.arch}\n`);
  console.log("| input | step | TypeScript | Rust | ratio |\n| --- | --- | ---: | ---: | ---: |");
  for (const [name, raw] of Object.entries(CASES)) {
    const input = path.join(dir, "input.diff");
    writeFileSync(input, raw);
    const ts = timeTypescript(raw, runs);
    const rust = JSON.parse(
      execFileSync("cargo", [...cargo, "--bench-diff", input, "--runs", String(runs)], { encoding: "utf8" }),
    );
    for (const step of ["parse", "derive", "words"] as const) {
      const native: number = rust[`${step}_ms`].median;
      const ratio = native > 0 ? `${(ts[step] / native).toFixed(1)}×` : "—";
      console.log(`| ${name}, ${rust.lines} lines | ${step} | ${ts[step].toFixed(3)} | ${native.toFixed(3)} | ${ratio} |`);
    }
    console.log(`| ${name} | native view: open | — | ${rust.view_open_ms.median.toFixed(3)} | — |`);
    console.log(`| ${name} | native view: page down | — | ${rust.view_page_ms.median.toFixed(3)} | — |`);
  }
} finally {
  rmSync(dir, { recursive: true, force: true });
}
