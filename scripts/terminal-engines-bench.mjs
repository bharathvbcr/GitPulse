#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The Rust terminal engine against xterm.js as the app sets it up (WebGL, glides, part rows), on
 * this machine, in one command:
 *
 *   node scripts/terminal-engines-bench.mjs [webkit|chrome|both] [rounds]
 *
 * Both engines run in every round, in an order that turns, and are compared within the round. Per
 * scenario it prints each engine's median over the rounds, the median of the differences with their
 * range, and in how many rounds Rust was the better one:
 *
 *  - `echo`: ms from a keydown to the first picture after its echo, the letter in the middle, the
 *    one in twenty and the slowest, with a quiet terminal and with output streaming in;
 *  - `still`: the longest time the picture stood still during a scroll, ms: the slowest frame a
 *    reader sees, whichever thread it was drawn on;
 *  - `page`: the page's own slowest frame during it, ms;
 *  - `jerk`: how much the speed changes from one frame to the next, CSS px.
 *
 * Times are taken in the page: the keyboard, the compositor and the display are left out for both.
 * `terminal-motion-bench.swift` films real windows and has them in.
 *
 * A busy machine measures itself. Nothing is printed and the exit code is 2 when the load is high
 * before or after, or when an empty page in the same run could not keep the display's rhythm.
 */
import { cpus, loadavg } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { runHarnessPage } from "./harness-page-runner.mjs";
import { quantile, trialMetrics } from "./terminal-scroll-bench.mjs";

/** Runnable processes per core above which the browser has to wait its turn. */
const MAX_LOAD_PER_CORE = 0.6;
/** Share of the control's frames that may be late. */
const MAX_LATE_FRAMES = 0.02;
const LINES = 40;

/** @typedef {{ name: string, unit: string, xterm: number, rust: number, change: number, low: number, high: number, better: number, rounds: number }} Row */

/** Why the machine is too busy, or null. @param {number} load @param {number} cores */
export function busyLoad(load, cores) {
  return load / cores > MAX_LOAD_PER_CORE ? `the load is ${load.toFixed(1)} on ${cores} cores; it has to be under ${(cores * MAX_LOAD_PER_CORE).toFixed(1)}` : null;
}

/** Whether an empty page kept the display's rhythm. @param {any[]} rows */
export function busyFrames(rows) {
  const frames = rows.filter((row) => row.kind === "control").flatMap((row) => row.frameMs);
  if (frames.length === 0) return "no control frame was measured";
  const usual = quantile(frames, 0.5);
  const late = frames.filter((ms) => ms > usual * 1.5).length;
  return late / frames.length > MAX_LATE_FRAMES ? `${late} of ${frames.length} frames of an empty page came late (its usual frame is ${usual.toFixed(1)} ms)` : null;
}

/** The longest time the picture did not change between the first and the last time it did. @param {{ frameMs: number[], shownPx: number[] }} trial */
export function longestStill({ frameMs, shownPx }) {
  let longest = 0;
  let still = 0;
  let moved = false;
  // The last frames, after the last move, are the gesture's end and not a pause in it.
  for (let i = 1; i < shownPx.length; i += 1) {
    still += frameMs[i] ?? 0;
    if (Math.abs(shownPx[i] - shownPx[i - 1]) <= 0.01) continue;
    if (moved) longest = Math.max(longest, still);
    moved = true;
    still = 0;
  }
  return longest;
}

/** @param {any} row */
const engineOf = (row) => (row.renderer === "rust" ? "rust" : "xterm");

/** Every measure of one round and engine, less being better. @param {any} row @returns {[string, string, number][]} */
function measures(row) {
  const output = row.stream ? "output streaming" : "quiet";
  if (row.kind === "typing") {
    return /** @type {[string, string, number][]} */ ([["median", 0.5], ["1 in 20", 0.95], ["slowest", 1]].map(([name, q]) => [`echo ${name}, ${output}`, "ms", quantile(row.delayMs, Number(q))]));
  }
  if (row.kind !== "trial") return [];
  const how = `${row.input === "wheel" ? "wheel" : "trackpad"}, ${output}`;
  const { max, jerk } = trialMetrics(row);
  return [[`still, ${how}`, "ms", longestStill(row)], [`page, ${how}`, "ms", max], [`jerk, ${how}`, "px", jerk]];
}

/** Compares the engines within each round. @param {any[]} rows @returns {Row[]} */
export function compare(rows) {
  /** @type {Map<string, { unit: string, rounds: Map<number, { rust?: number, xterm?: number }> }>} */
  const table = new Map();
  for (const row of rows) {
    for (const [name, unit, value] of measures(row)) {
      const entry = table.get(name) ?? { unit, rounds: new Map() };
      table.set(name, entry);
      entry.rounds.set(row.round, { ...entry.rounds.get(row.round), [engineOf(row)]: value });
    }
  }
  return [...table].map(([name, { unit, rounds }]) => {
    const pairs = [...rounds.values()].flatMap(({ rust, xterm }) => (rust === undefined || xterm === undefined ? [] : [{ rust, xterm }]));
    const changes = pairs.map(({ rust, xterm }) => rust - xterm);
    return {
      name, unit, rounds: pairs.length,
      xterm: quantile(pairs.map((pair) => pair.xterm), 0.5), rust: quantile(pairs.map((pair) => pair.rust), 0.5),
      change: quantile(changes, 0.5), low: quantile(changes, 0), high: quantile(changes, 1), better: changes.filter((change) => change < 0).length,
    };
  });
}

/** @param {string} engine @param {number} rounds */
async function measure(engine, rounds) {
  const { results, errors, rows } = await runHarnessPage({
    engine: /** @type {"chrome" | "webkit"} */ (engine), page: "/harness/terminal-scroll.html", deadlineSeconds: 120 + rounds * 120,
    query: `rounds=${rounds}&typing=1&renderers=webgl,rust&inputs=wheel,pixel&smooths=150&guards=true&lines=${LINES}`,
  });
  const failed = results.filter((check) => !check.pass).map((check) => check.name);
  if (failed.length || errors.length) throw new Error(`${engine}: ${[...failed, ...errors].join("; ")}`);
  return rows;
}

async function main() {
  const [which = "both", count = "9"] = process.argv.slice(2);
  const rounds = Number(count);
  if (!["webkit", "chrome", "both"].includes(which) || !Number.isInteger(rounds) || rounds < 1) {
    throw new Error("usage: terminal-engines-bench.mjs [webkit|chrome|both] [rounds]");
  }
  const cores = cpus().length;
  const refuse = (/** @type {string} */ why) => { console.error(`Not measured: ${why}.`); process.exitCode = 2; };
  const before = busyLoad(loadavg()[0], cores);
  if (before) { refuse(before); return; }
  const tables = [];
  for (const engine of which === "both" ? ["webkit", "chrome"] : [which]) {
    const rows = await measure(engine, rounds);
    const busy = busyFrames(rows) ?? busyLoad(loadavg()[0], cores);
    if (busy) { refuse(`${engine}: ${busy}`); return; }
    tables.push({ engine, table: compare(rows) });
  }
  console.log(`${cpus()[0]?.model}, ${cores} cores, load ${loadavg()[0].toFixed(1)}; ${rounds} rounds; ${LINES} lines every 16 ms while output streams; less is better`);
  for (const { engine, table } of tables) {
    console.log(`\n${engine.padEnd(38)} ${"xterm".padStart(8)} ${"rust".padStart(8)} ${"change".padStart(8)}  ${"range".padEnd(18)} rust better`);
    for (const row of table) {
      const n = (/** @type {number} */ value) => value.toFixed(1).padStart(8);
      console.log(`${`${row.name} (${row.unit})`.padEnd(38)} ${n(row.xterm)} ${n(row.rust)} ${n(row.change)}  ${`${row.low.toFixed(1)} to ${row.high.toFixed(1)}`.padEnd(18)} ${row.better}/${row.rounds}`);
    }
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main().catch((error) => { console.error(error instanceof Error ? error.message : String(error)); process.exitCode = 1; });
}
