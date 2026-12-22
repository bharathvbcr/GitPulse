// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** Times `frame_bench.rs` built for wasm32; how to build and run it is written there. */
import { readFileSync } from "node:fs";

const [file, rounds = "41"] = process.argv.slice(2);
if (!file || !(Number(rounds) > 0)) {
  console.error("usage: bun|node frame_bench.mjs <frame_bench.wasm> [rounds]");
  process.exit(2);
}
const { instance } = await WebAssembly.instantiate(readFileSync(file), {});
const bench = /** @type {Record<string, (...args: number[]) => number>} */ (instance.exports);

// The order of `arms()` in frame_bench.rs.
const cases = ["Idle", "OneDirtyRow", "FullRepaint", "ScrollPixel", "ScrollRow"];
const arms = ["Log", "Dense"].flatMap((content) => cases.map((name) => ({ content, name })));
if (bench.bench_setup() !== arms.length) throw new Error("the module has other arms than this script");

/** @type {number[][]} */
const samples = arms.map(() => []);
const built = arms.map(() => 0);
const before = bench.bench_allocations();
// The first rounds run in the engines' baseline compilers.
const WARM_UP = 5;
for (let round = -WARM_UP; round < Number(rounds); round++) {
  arms.forEach((_, i) => {
    const start = performance.now();
    built[i] = bench.bench_run(i);
    const ns = ((performance.now() - start) * 1e6) / bench.bench_frames(i);
    if (round >= 0) samples[i].push(ns);
  });
}
const allocations = bench.bench_allocations() - before;

const runtime = process.versions.bun ? `bun ${process.versions.bun}` : `node ${process.versions.node}`;
const rows = arms.map(({ content, name }, i) => {
  const sorted = samples[i].toSorted((a, b) => a - b);
  return {
    content,
    case: name,
    min_ns: Number(sorted[0].toFixed(1)),
    median_ns: Number(sorted[sorted.length >> 1].toFixed(1)),
    rows_per_frame: Number((built[i] / bench.bench_frames(i)).toFixed(2)),
  };
});
console.log(`wasm on ${runtime}, ${rounds} interleaved rounds, ${allocations} allocations`);
console.table(rows);
console.log(JSON.stringify({ runtime, rounds: Number(rounds), allocations, arms: rows }));
