#!/usr/bin/env node
/**
 * The TUI-redraw bench for card ft-406d1f4a (xterm WebGL renderer). Run INSIDE
 * a GitPulse terminal session, so every byte takes the production path: real
 * PTY -> reader -> per-session output Channel -> xterm -> paint -> ack.
 *
 *   node scripts/tui-redraw-bench.mjs --mode redraw --arm webgl --transparency true \
 *        --webcontent-pid <pid> --out tmp/tui-bench.jsonl [--seconds 30] [--hz 60]
 *   node scripts/tui-redraw-bench.mjs --mode redraw --baseline native --terminal Ghostty \
 *        --pid <pid> --out tmp/tui-bench.jsonl [--seconds 30] [--hz 60]
 *   node scripts/tui-redraw-bench.mjs --mode flood  ... [--mib 100]
 *   node scripts/tui-redraw-bench.mjs --mode idle   ... [--seconds 60]
 *   node scripts/tui-redraw-bench.mjs --summarize tmp/tui-bench.jsonl
 *
 * Modes, one JSON line appended to `--out` per run (stdout is the screen):
 *
 * - `redraw`: the alternate screen, every cell rewritten (`--hz` frames a
 *   second for `--seconds`), as an agent CLI repaints. A frame the PTY would
 *   not take (backpressure) is skipped and counted, never queued.
 * - `flood`: `--mib` MiB of coloured lines as fast as the PTY takes them.
 *   GitPulse holds the PTY until painted output is acknowledged, so the rate
 *   is end to end; it is timed until the terminal answers a DSR sent after
 *   the last byte, i.e. until everything before it was parsed.
 * - `idle`: nothing written for `--seconds`; the cursor still blinks.
 *
 * Every mode samples the WebContent process named by `--webcontent-pid`
 * with `ps -M`: CPU-seconds of its first thread (the main thread: threads are
 * listed in creation order — inferred from the ordering, not from a thread
 * name, which `ps` does not print) and of the whole process. `redraw` and
 * `flood` also send a DSR (`ESC [6n`) every 250 ms and time xterm's reply:
 * the parse-and-answer round trip on the same main thread a keystroke echo
 * waits for. It is a PROXY for keystroke-echo p95 — it does not include the
 * keydown or the final paint — and the summary labels it so.
 *
 * `redraw` also reads frame pacing from the page through the terminal's
 * frame probe (OSC 7700, `src/lib/diagnostics/frameProbe.ts`). Before the CPU
 * sample starts, 2 s of idle frames give the page's own rAF period, which can
 * be slower than the display (WebKit runs rAF at 60 Hz on a 120 Hz panel).
 * The redraw is then probed against that period, and the run records
 * `dropped_frame_fraction` (frames longer than 1.5x the period) and
 * `frame_p95_ms`. A terminal that does not answer the probe (an older build,
 * or not GitPulse) leaves them out, and `--summarize` is then undecided and
 * says why. `--arm` and `--transparency` are declared by the person running
 * the bench (Settings > GPU terminal rendering; the allowTransparency build);
 * the script cannot observe them.
 */
import { execFileSync } from "node:child_process";
import { appendFileSync, readFileSync } from "node:fs";
import { cpus, loadavg } from "node:os";
import { performance } from "node:perf_hooks";
import { pathToFileURL } from "node:url";

export const ARMS = Object.freeze(["dom", "webgl"]);
export const BASELINES = Object.freeze(["native"]);
export const MODES = Object.freeze(["redraw", "flood", "idle"]);
/** The win rule's N, per arm and mode. */
export const MIN_RUNS = 7;
const BOOTSTRAP_ITERATIONS = 2_000;
const BOOTSTRAP_SEED = 0x9e3779b9;
const DSR = "\u001b[6n";
const DSR_EVERY_MS = 250;
const DSR_DRAIN_MS = 10_000;
/** The terminal's frame probe; must match `FRAME_PROBE_OSC` in frameProbe.ts. */
const FRAME_OSC = 7700;
const FRAME_CALIBRATE_MS = 2_000;
const FRAME_REPLY_MS = 5_000;

/**
 * One run, as appended to the results file.
 * @typedef {{ at: string, mode: string, arm: string, transparency: boolean,
 *   main_thread_cpu_s: number, process_cpu_s?: number, wall_s: number,
 *   frames_written?: number, dsr_n?: number, dsr_p95_ms?: number | null,
 *   dsr_lost?: number, mb_per_s?: number, dropped_frame_fraction?: number,
 *   baseline?: string, terminal?: string }} BenchRecord
 */

/** What one mode measured, before the CPU sample and host load are added. */
/** @typedef {{ wall_s: number, dsr?: number[], dsr_lost?: number, [key: string]: unknown }} ModeResult */

/** A min-of-N or best-of-N figure per arm; null when no run carried it. */
/** @typedef {{ dom: number | null, webgl: number | null }} Pair */

/**
 * Dispersion and bootstrap confidence interval for one metric sample.
 * @typedef {{ n: number, min: number, max: number, median: number, iqr: number, mad: number, ci95: { low: number, high: number } }} MetricStats
 */

/** @typedef {{ dom: MetricStats | null, webgl: MetricStats | null }} StatsPair */

/**
 * `ps` CPU time — `M:SS.ss` or `H:MM:SS.ss` — in seconds; NaN when unreadable.
 * @param {string} text
 */
export function parseClock(text) {
  if (!/^\d+(?::\d+){1,2}\.\d+$/.test(text)) return Number.NaN;
  return text.split(":").reduce((total, part) => total * 60 + Number(part), 0);
}

/**
 * `ps -M -p <pid>` output: main-thread and whole-process CPU-seconds.
 * Columns are USER PID TT %CPU STAT PRI STIME UTIME COMMAND; only the first
 * row carries USER and COMMAND, so each row is read by its two time columns.
 * @param {string} text
 */
export function parseThreads(text) {
  /** @type {number[]} */
  const rows = [];
  for (const line of text.split("\n").slice(1)) {
    const match = /\s(\d+(?::\d+){1,2}\.\d+)\s+(\d+(?::\d+){1,2}\.\d+)(?:\s|$)/.exec(line);
    if (!match) continue;
    const seconds = parseClock(match[1]) + parseClock(match[2]);
    if (Number.isFinite(seconds)) rows.push(seconds);
  }
  if (!rows.length) return null;
  return { main: rows[0], total: rows.reduce((sum, value) => sum + value, 0), threads: rows.length };
}

/** @param {number} pid */
function readWebContent(pid) {
  const parsed = parseThreads(execFileSync("ps", ["-M", "-p", String(pid)], { encoding: "utf8" }));
  if (!parsed) throw new Error(`ps -M -p ${pid} listed no threads`);
  return parsed;
}

/**
 * One full-screen repaint: every row rewritten in place, colour shifted per frame.
 * @param {number} index @param {number} cols @param {number} rows
 */
export function frame(index, cols, rows) {
  const glyphs = "abcdefghijklmnopqrstuvwxyz0123456789 ─│╭╮✓✗";
  let out = "";
  for (let row = 0; row < rows; row += 1) {
    let line = "";
    for (let col = 0; col < cols; col += 1) line += glyphs[(index + row * 7 + col) % glyphs.length];
    out += `\u001b[${row + 1};1H\u001b[${31 + ((index + row) % 6)}m${line}`;
  }
  return `${out}\u001b[0m`;
}

/**
 * Cursor-position reports (`ESC [ row ; col R`) in a chunk of stdin.
 * @param {string} text
 */
export function countDsrReplies(text) {
  return (text.match(/\u001b\[\d+;\d+R/g) ?? []).length;
}

/**
 * The frame probe's answers (`OSC 7700 ; frames ; n=… ; … BEL`) in a chunk of
 * stdin, as numbers by field name. An answer for no frames is `{ n: 0 }`.
 * @param {string} text @returns {Record<string, number>[]}
 */
export function parseFrameReplies(text) {
  /** @type {Record<string, number>[]} */
  const replies = [];
  for (const match of text.matchAll(new RegExp(`\\u001b\\]${FRAME_OSC};frames;([^\\u0007\\u001b]*)\\u0007`, "g"))) {
    /** @type {Record<string, number>} */
    const fields = {};
    for (const pair of match[1].split(";")) {
      const [key, value] = pair.split("=");
      const number = Number(value);
      if (key && value !== undefined && Number.isFinite(number)) fields[key] = number;
    }
    replies.push(fields);
  }
  return replies;
}

/** @param {number[]} sorted @param {number} q @returns {number | null} */
export function quantile(sorted, q) {
  if (!sorted.length) return null;
  return sorted[Math.min(sorted.length - 1, Math.floor(q * sorted.length))];
}

/** @param {string[]} argv @returns {Record<string, string>} */
function parseArgs(argv) {
  /** @type {Record<string, string>} */
  const args = { hz: "60", mib: "100" };
  for (let i = 0; i < argv.length; i += 1) {
    const key = argv[i];
    const value = argv[i + 1];
    if (!key.startsWith("--") || value === undefined) throw new Error(`expected --name value, got ${key}`);
    args[key.slice(2).replace(/-([a-z])/g, (_, c) => c.toUpperCase())] = value;
    i += 1;
  }
  return args;
}

/**
 * Sends a DSR every 250 ms and times each reply; replies arrive in order.
 * @param {NodeJS.ReadStream} stdin @param {NodeJS.WriteStream} stdout
 */
function dsrProbe(stdin, stdout) {
  /** @type {number[]} */
  const pending = [];
  /** @type {number[]} */
  const samples = [];
  /** @param {Buffer} chunk */
  const onData = (chunk) => {
    for (let n = countDsrReplies(chunk.toString("latin1")); n > 0; n -= 1) {
      const sent = pending.shift();
      if (sent !== undefined) samples.push(performance.now() - sent);
    }
  };
  stdin.on("data", onData);
  const send = () => { pending.push(performance.now()); stdout.write(DSR); };
  const timer = setInterval(send, DSR_EVERY_MS);
  return {
    samples,
    /** Stops probing, sends one last DSR, and resolves once every reply is in. */
    async drain() {
      clearInterval(timer);
      send();
      const deadline = performance.now() + DSR_DRAIN_MS;
      while (pending.length && performance.now() < deadline) await new Promise((resolve) => setTimeout(resolve, 5));
      stdin.off("data", onData);
      return pending.length;
    },
  };
}

/**
 * Drives the terminal's frame probe. `stop` resolves with its answer, or null
 * when none arrives in time (a terminal without the probe).
 * @param {NodeJS.ReadStream} stdin @param {NodeJS.WriteStream} stdout
 */
function frameProbe(stdin, stdout) {
  let buffer = "";
  /** @type {Record<string, number>[]} */
  const replies = [];
  /** @param {Buffer} chunk */
  const onData = (chunk) => {
    buffer += chunk.toString("latin1");
    const found = parseFrameReplies(buffer);
    if (found.length) {
      replies.push(...found);
      buffer = buffer.slice(buffer.lastIndexOf("\u0007") + 1);
    }
    // A reply is under 200 bytes; anything older is DSR traffic.
    if (buffer.length > 4096) buffer = buffer.slice(-512);
  };
  stdin.on("data", onData);
  return {
    /** @param {number} [periodMs] */
    start(periodMs) {
      stdout.write(`\u001b]${FRAME_OSC};frames-start${periodMs ? `;period=${periodMs.toFixed(2)}` : ""}\u0007`);
    },
    /** @returns {Promise<Record<string, number> | null>} */
    async stop() {
      const before = replies.length;
      stdout.write(`\u001b]${FRAME_OSC};frames-stop\u0007`);
      const deadline = performance.now() + FRAME_REPLY_MS;
      while (replies.length === before && performance.now() < deadline) await new Promise((resolve) => setTimeout(resolve, 5));
      return replies.length > before ? replies[replies.length - 1] : null;
    },
    close() { stdin.off("data", onData); },
  };
}

/**
 * The page's rAF period while nothing is drawn: the median of 2 s of idle
 * frames. Null when the terminal has no probe or ran no frames.
 * @param {NodeJS.ReadStream} stdin @param {NodeJS.WriteStream} stdout
 * @returns {Promise<number | null>}
 */
async function calibrateFrames(stdin, stdout) {
  const probe = frameProbe(stdin, stdout);
  probe.start();
  await new Promise((resolve) => setTimeout(resolve, FRAME_CALIBRATE_MS));
  const reply = await probe.stop();
  probe.close();
  return reply && reply.n > 0 && reply.p50 > 0 ? reply.p50 : null;
}

/**
 * @param {Record<string, string>} args @param {NodeJS.ReadStream} stdin @param {NodeJS.WriteStream} stdout
 * @param {number | null} periodMs the idle rAF period, from `calibrateFrames`
 * @returns {Promise<ModeResult>}
 */
async function runRedraw(args, stdin, stdout, periodMs) {
  const seconds = Number(args.seconds ?? 30);
  const hz = Number(args.hz);
  const cols = stdout.columns;
  const rows = stdout.rows;
  stdout.write("\u001b[?1049h\u001b[?25l");
  const frames = periodMs === null ? null : frameProbe(stdin, stdout);
  frames?.start(periodMs ?? undefined);
  const probe = dsrProbe(stdin, stdout);
  const period = 1000 / hz;
  const start = performance.now();
  let written = 0;
  let skipped = 0;
  let bytes = 0;
  let blocked = false;
  stdout.on("drain", () => { blocked = false; });
  for (let index = 0; ; index += 1) {
    const due = start + index * period;
    if (due - start >= seconds * 1000) break;
    const wait = due - performance.now();
    if (wait > 0) await new Promise((resolve) => setTimeout(resolve, wait));
    if (blocked) { skipped += 1; continue; }
    const text = frame(index, cols, rows);
    bytes += Buffer.byteLength(text);
    written += 1;
    if (!stdout.write(text)) blocked = true;
  }
  const lost = await probe.drain();
  const wall = (performance.now() - start) / 1000;
  const paced = await frames?.stop();
  frames?.close();
  stdout.write("\u001b[?25h\u001b[?1049l");
  /** @type {ModeResult} */
  const result = { wall_s: wall, cols, rows, hz, frames_written: written, frames_skipped: skipped, bytes, dsr: probe.samples, dsr_lost: lost };
  if (paced && paced.n > 0) {
    Object.assign(result, {
      dropped_frame_fraction: paced.fraction,
      frame_p95_ms: paced.p95,
      frame_period_ms: paced.period,
      frame_intervals: paced.n,
    });
  }
  return result;
}

/**
 * @param {Record<string, string>} args @param {NodeJS.ReadStream} stdin @param {NodeJS.WriteStream} stdout
 * @returns {Promise<ModeResult>}
 */
async function runFlood(args, stdin, stdout) {
  const target = Number(args.mib) * 1024 * 1024;
  /** @param {number} n */
  const line = (n) => `\u001b[3${n % 7}m${String(n).padStart(9, "0")} ${"flood ".repeat(11)}\u001b[0m\r\n`;
  const probe = dsrProbe(stdin, stdout);
  const start = performance.now();
  let bytes = 0;
  for (let n = 0; bytes < target; n += 1) {
    const text = line(n);
    bytes += Buffer.byteLength(text);
    if (!stdout.write(text)) await new Promise((resolve) => stdout.once("drain", resolve));
  }
  const lost = await probe.drain();
  const wall = (performance.now() - start) / 1000;
  return { wall_s: wall, bytes, mb_per_s: bytes / (1024 * 1024) / wall, dsr: probe.samples, dsr_lost: lost };
}

/**
 * @param {Record<string, string>} args @param {NodeJS.WriteStream} stdout
 * @returns {Promise<ModeResult>}
 */
async function runIdle(args, stdout) {
  const seconds = Number(args.seconds ?? 60);
  stdout.write(`idle for ${seconds} s — do not touch this window\r\n`);
  const start = performance.now();
  await new Promise((resolve) => setTimeout(resolve, seconds * 1000));
  return { wall_s: (performance.now() - start) / 1000 };
}

/** @param {Record<string, string>} args */
async function measure(args) {
  if (process.platform !== "darwin") throw new Error("ps -M per-thread times are read on macOS only");
  if (!MODES.includes(args.mode)) throw new Error(`--mode must be one of ${MODES.join(", ")}`);
  const isNativeBaseline = args.baseline !== undefined;
  if (isNativeBaseline && !BASELINES.includes(args.baseline)) {
    throw new Error(`--baseline must be one of ${BASELINES.join(", ")}`);
  }
  const arm = isNativeBaseline ? "native" : args.arm;
  if (isNativeBaseline && args.arm !== undefined && args.arm !== "native") {
    throw new Error("--baseline native cannot be combined with a different --arm");
  }
  if (!isNativeBaseline && !ARMS.includes(arm)) {
    throw new Error(`--arm must be one of ${ARMS.join(", ")} (Settings > GPU terminal rendering)`);
  }
  const transparencyArg = isNativeBaseline ? (args.transparency ?? "false") : args.transparency;
  if (!["true", "false"].includes(transparencyArg)) {
    throw new Error("--transparency must be true or false (the build's allowTransparency)");
  }
  const pid = Number(args.webcontentPid ?? args.pid);
  if (!Number.isInteger(pid) || pid <= 1) {
    throw new Error(isNativeBaseline
      ? "--pid (or --webcontent-pid) is the native terminal emulator's process id"
      : "--webcontent-pid is the test app's WebContent process id");
  }
  if (!args.out) throw new Error("--out <file.jsonl> is required; stdout is the screen under test");
  const { stdin, stdout } = process;
  if (!stdin.isTTY || !stdout.isTTY) {
    throw new Error(isNativeBaseline
      ? "run this inside the target native terminal session, not through a pipe"
      : "run this inside a GitPulse terminal session, not through a pipe");
  }
  stdin.setRawMode(true);
  stdin.resume();
  // Outside the CPU window: idle frames are not part of the redraw's cost.
  // Native terminal emulators do not implement OSC 7700, so skip frame calibration there.
  const periodMs = !isNativeBaseline && args.mode === "redraw" ? await calibrateFrames(stdin, stdout) : null;
  const load = loadavg()[0];
  const before = readWebContent(pid);
  /** @type {ModeResult} */
  let result;
  try {
    result = args.mode === "redraw" ? await runRedraw(args, stdin, stdout, periodMs)
      : args.mode === "flood" ? await runFlood(args, stdin, stdout)
        : await runIdle(args, stdout);
  } finally {
    stdin.setRawMode(false);
    stdin.pause();
  }
  const after = readWebContent(pid);
  const { dsr, ...rest } = result;
  const sorted = [...(dsr ?? [])].sort((a, b) => a - b);
  const record = {
    at: new Date().toISOString(),
    mode: args.mode,
    arm,
    ...(isNativeBaseline ? { baseline: args.baseline, terminal: args.terminal ?? process.env.TERM_PROGRAM ?? "native" } : {}),
    transparency: transparencyArg === "true",
    webcontent_pid: pid,
    main_thread_cpu_s: after.main - before.main,
    process_cpu_s: after.total - before.total,
    ...rest,
    dsr_n: sorted.length,
    dsr_p50_ms: quantile(sorted, 0.5),
    dsr_p95_ms: quantile(sorted, 0.95),
    host: { load_start: load, load_end: loadavg()[0], cpus: cpus().length },
  };
  appendFileSync(args.out, `${JSON.stringify(record)}\n`);
  const label = isNativeBaseline ? `${args.mode}/native(${record.terminal})` : `${args.mode}/${arm}`;
  stdout.write(`\r\n${label}: main thread ${record.main_thread_cpu_s.toFixed(2)} CPU-s (process ${record.process_cpu_s.toFixed(2)} CPU-s) over ${result.wall_s.toFixed(1)} s — appended to ${args.out}\r\n`);
}

/**
 * Finite numbers out of `values`.
 * @param {unknown[]} values @returns {number[]}
 */
const finite = (values) => values.filter((value) => typeof value === "number" && Number.isFinite(value)).map(Number);

/**
 * Lowest of `values`; null when none is a number.
 * @param {unknown[]} values @returns {number | null}
 */
function minOf(values) {
  const numbers = finite(values);
  return numbers.length ? Math.min(...numbers) : null;
}

/**
 * Highest of `values`; null when none is a number.
 * @param {unknown[]} values @returns {number | null}
 */
function maxOf(values) {
  const numbers = finite(values);
  return numbers.length ? Math.max(...numbers) : null;
}

/**
 * Linear-interpolated quantile over a pre-sorted non-empty array of numbers.
 * @param {number[]} sorted @param {number} p @returns {number}
 */
function interpolatedQuantile(sorted, p) {
  if (sorted.length === 1) return sorted[0];
  const pos = (sorted.length - 1) * p;
  const lo = Math.floor(pos);
  const hi = Math.ceil(pos);
  if (lo === hi) return sorted[lo];
  return sorted[lo] + (sorted[hi] - sorted[lo]) * (pos - lo);
}

/**
 * Exact median of finite numbers in `values`; null when empty.
 * @param {unknown[]} values @returns {number | null}
 */
export function median(values) {
  const sorted = finite(values).sort((a, b) => a - b);
  return sorted.length ? interpolatedQuantile(sorted, 0.5) : null;
}

/**
 * Interquartile range (Q3 - Q1) of finite numbers in `values`; null when empty.
 * @param {unknown[]} values @returns {number | null}
 */
export function iqr(values) {
  const sorted = finite(values).sort((a, b) => a - b);
  if (!sorted.length) return null;
  return interpolatedQuantile(sorted, 0.75) - interpolatedQuantile(sorted, 0.25);
}

/**
 * Median absolute deviation `median(|x - median(x)|)`; null when empty.
 * @param {unknown[]} values @returns {number | null}
 */
export function mad(values) {
  const numbers = finite(values);
  if (!numbers.length) return null;
  const med = /** @type {number} */ (median(numbers));
  return median(numbers.map((value) => Math.abs(value - med)));
}

/**
 * Deterministic seeded PRNG (Mulberry32) so bootstrap CIs are reproducible.
 * @param {number} seed
 */
function mulberry32(seed) {
  let state = seed >>> 0;
  return () => {
    state = (state + 0x6d2b79f5) >>> 0;
    let t = Math.imul(state ^ (state >>> 15), 1 | state);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 0x100000000;
  };
}

/**
 * Percentile bootstrap confidence interval for the sample median.
 * @param {unknown[]} values
 * @param {{ iterations?: number, alpha?: number, seed?: number }} [options]
 * @returns {{ low: number, high: number } | null}
 */
export function bootstrapCI(values, { iterations = BOOTSTRAP_ITERATIONS, alpha = 0.05, seed = BOOTSTRAP_SEED } = {}) {
  const numbers = finite(values);
  if (!numbers.length) return null;
  if (numbers.length === 1) return { low: numbers[0], high: numbers[0] };
  const rand = mulberry32(seed);
  const n = numbers.length;
  /** @type {number[]} */
  const resampled = new Array(iterations);
  /** @type {number[]} */
  const sample = new Array(n);
  for (let i = 0; i < iterations; i += 1) {
    for (let j = 0; j < n; j += 1) sample[j] = numbers[Math.floor(rand() * n)];
    sample.sort((a, b) => a - b);
    resampled[i] = interpolatedQuantile(sample, 0.5);
  }
  resampled.sort((a, b) => a - b);
  return {
    low: interpolatedQuantile(resampled, alpha / 2),
    high: interpolatedQuantile(resampled, 1 - alpha / 2),
  };
}

/**
 * Full dispersion summary for one metric sample; null when empty.
 * @param {unknown[]} values @returns {MetricStats | null}
 */
export function summarizeMetric(values) {
  const sorted = finite(values).sort((a, b) => a - b);
  if (!sorted.length) return null;
  const med = interpolatedQuantile(sorted, 0.5);
  const q1 = interpolatedQuantile(sorted, 0.25);
  const q3 = interpolatedQuantile(sorted, 0.75);
  const deviations = sorted.map((value) => Math.abs(value - med)).sort((a, b) => a - b);
  const ci95 = /** @type {{ low: number, high: number }} */ (bootstrapCI(sorted));
  return {
    n: sorted.length,
    min: sorted[0],
    max: sorted[sorted.length - 1],
    median: med,
    iqr: q3 - q1,
    mad: interpolatedQuantile(deviations, 0.5),
    ci95,
  };
}

/**
 * Summarizes `--baseline native` records if any are present in the file.
 * @param {BenchRecord[]} records
 */
function summarizeNativeBaseline(records) {
  const valid = records.filter((record) => !record.dsr_lost && (record.mode === "idle" || (record.dsr_n ?? 0) > 0));
  if (!valid.length) return null;
  /** @param {string} mode */
  const ofMode = (mode) => valid.filter((record) => record.mode === mode);
  const terminals = [...new Set(valid.map((record) => record.terminal).filter((name) => typeof name === "string" && name.length > 0))];
  return {
    terminals,
    runs: {
      redraw: ofMode("redraw").length,
      flood: ofMode("flood").length,
      idle: ofMode("idle").length,
    },
    stats: {
      redraw_main_cpu_s: summarizeMetric(ofMode("redraw").map((record) => record.main_thread_cpu_s)),
      redraw_process_cpu_s: summarizeMetric(ofMode("redraw").map((record) => record.process_cpu_s)),
      redraw_frames_per_s: summarizeMetric(ofMode("redraw").map((record) =>
        typeof record.frames_written === "number" && record.wall_s > 0 ? record.frames_written / record.wall_s : null)),
      redraw_dsr_p95_ms_proxy_for_echo: summarizeMetric(ofMode("redraw").map((record) => record.dsr_p95_ms)),
      flood_mb_per_s_best: summarizeMetric(ofMode("flood").map((record) => record.mb_per_s)),
      idle_main_cpu_pct_of_core: summarizeMetric(ofMode("idle").map((record) => (100 * record.main_thread_cpu_s) / record.wall_s)),
    },
  };
}

/**
 * The win rule over a results file. Fails closed: anything missing, invalid,
 * or indistinguishable from the sample noise floor is a named reason the
 * verdict is "undecided", never a pass.
 * @param {BenchRecord[]} records
 */
export function verdict(records) {
  const abRecords = records.filter((record) => record.arm !== "native");
  const nativeRecords = records.filter((record) => record.arm === "native");
  const nativeSummary = summarizeNativeBaseline(nativeRecords);
  const baseline = nativeSummary ? { native: nativeSummary } : null;

  /** @type {string[]} */
  const missing = [];
  const valid = abRecords.filter((record) => !record.dsr_lost && (record.mode === "idle" || (record.dsr_n ?? 0) > 0));
  if (valid.length !== abRecords.length) missing.push(`${abRecords.length - valid.length} run(s) lost a DSR reply and were dropped`);
  /** @param {string} mode @param {string} arm */
  const pick = (mode, arm) => valid.filter((record) => record.mode === mode && record.arm === arm);
  for (const mode of MODES) {
    for (const arm of ARMS) {
      const n = pick(mode, arm).length;
      if (n < MIN_RUNS) missing.push(`${mode}/${arm}: ${n} run(s), need ${MIN_RUNS}`);
    }
    const order = valid.filter((record) => record.mode === mode).sort((a, b) => a.at.localeCompare(b.at)).map((record) => record.arm);
    let streak = 0;
    for (let i = 0; i < order.length; i += 1) {
      streak = i > 0 && order[i] === order[i - 1] ? streak + 1 : 1;
      if (streak > 2) { missing.push(`${mode}: not interleaved (${streak} ${order[i]} runs in a row)`); break; }
    }
  }
  if (new Set(valid.map((record) => record.transparency)).size > 1) missing.push("the arms ran with different allowTransparency settings");
  /** @param {string} mode @param {(record: BenchRecord) => unknown} read @param {(values: unknown[]) => number | null} best @returns {Pair} */
  const pair = (mode, read, best) => ({ dom: best(pick(mode, "dom").map(read)), webgl: best(pick(mode, "webgl").map(read)) });
  /** @param {string} mode @param {(record: BenchRecord) => unknown} read @returns {StatsPair} */
  const statsPair = (mode, read) => ({
    dom: summarizeMetric(pick(mode, "dom").map(read)),
    webgl: summarizeMetric(pick(mode, "webgl").map(read)),
  });

  const figures = {
    redraw_main_cpu_s: pair("redraw", (record) => record.main_thread_cpu_s, minOf),
    redraw_dsr_p95_ms_proxy_for_echo: pair("redraw", (record) => record.dsr_p95_ms, minOf),
    dropped_frame_fraction: pair("redraw", (record) => record.dropped_frame_fraction, minOf),
    flood_mb_per_s_best: pair("flood", (record) => record.mb_per_s, maxOf),
    idle_main_cpu_pct_of_core: pair("idle", (record) => (100 * record.main_thread_cpu_s) / record.wall_s, minOf),
  };
  const stats = {
    redraw_main_cpu_s: statsPair("redraw", (record) => record.main_thread_cpu_s),
    redraw_dsr_p95_ms_proxy_for_echo: statsPair("redraw", (record) => record.dsr_p95_ms),
    dropped_frame_fraction: statsPair("redraw", (record) => record.dropped_frame_fraction),
    flood_mb_per_s_best: statsPair("flood", (record) => record.mb_per_s),
    idle_main_cpu_pct_of_core: statsPair("idle", (record) => (100 * record.main_thread_cpu_s) / record.wall_s),
  };

  for (const [name, { dom, webgl }] of Object.entries(figures)) {
    if (dom !== null && webgl !== null) continue;
    missing.push(name === "dropped_frame_fraction"
      ? "dropped-frame fraction not measured (the terminal did not answer the OSC 7700 frame probe)"
      : `${name}: no figure for ${dom === null ? "dom" : "webgl"}`);
  }
  if (missing.length) return { decided: false, ships: null, reasons: missing, figures, stats, noise_floor: null, baseline };

  const cpuDom = /** @type {MetricStats} */ (stats.redraw_main_cpu_s.dom);
  const cpuWebgl = /** @type {MetricStats} */ (stats.redraw_main_cpu_s.webgl);
  const echoDom = /** @type {MetricStats} */ (stats.redraw_dsr_p95_ms_proxy_for_echo.dom);
  const echoWebgl = /** @type {MetricStats} */ (stats.redraw_dsr_p95_ms_proxy_for_echo.webgl);
  const droppedDom = /** @type {MetricStats} */ (stats.dropped_frame_fraction.dom);
  const droppedWebgl = /** @type {MetricStats} */ (stats.dropped_frame_fraction.webgl);
  const floodDom = /** @type {MetricStats} */ (stats.flood_mb_per_s_best.dom);
  const floodWebgl = /** @type {MetricStats} */ (stats.flood_mb_per_s_best.webgl);
  const idleDom = /** @type {MetricStats} */ (stats.idle_main_cpu_pct_of_core.dom);
  const idleWebgl = /** @type {MetricStats} */ (stats.idle_main_cpu_pct_of_core.webgl);

  const cpuThresholdS = cpuDom.median * 0.5;
  const cpuNoiseFloorS = Math.max(cpuDom.iqr, cpuWebgl.iqr);
  const cpuCiOverlap = cpuWebgl.ci95.high >= cpuDom.ci95.low && cpuDom.ci95.high >= cpuWebgl.ci95.low;
  const cpuThresholdOverlap = cpuWebgl.ci95.high * 2 > cpuDom.ci95.low;
  const cpuNoiseExceedsThreshold = cpuDom.median > 0 && cpuNoiseFloorS >= cpuThresholdS;
  const noise_floor = {
    redraw_main_cpu_s: {
      dom_iqr: cpuDom.iqr,
      webgl_iqr: cpuWebgl.iqr,
      dom_mad: cpuDom.mad,
      webgl_mad: cpuWebgl.mad,
      max_iqr: cpuNoiseFloorS,
      win_rule_threshold_s: cpuThresholdS,
      ci_overlap: cpuCiOverlap,
      threshold_overlap: cpuThresholdOverlap,
      exceeds_threshold: cpuNoiseExceedsThreshold,
    },
  };

  /** @type {string[]} */
  const reasons = [];
  if (!(cpuWebgl.median * 2 <= cpuDom.median)) {
    reasons.push(`main-thread CPU ${cpuWebgl.median.toFixed(2)} s vs DOM ${cpuDom.median.toFixed(2)} s is not 2x lower`);
  }
  if (echoWebgl.median > echoDom.median) reasons.push("echo p95 (DSR proxy) is worse");
  if (droppedWebgl.median > droppedDom.median) reasons.push("dropped-frame fraction is worse");
  if (floodWebgl.median < floodDom.median) reasons.push("flood throughput is worse");
  if (idleWebgl.median > idleDom.median + 1) reasons.push("60 s idle CPU is more than 1 pp of a core higher");

  // Reject any pass verdict when confidence intervals overlap or sample noise exceeds the win-rule threshold.
  /** @type {string[]} */
  const uncertainty = [];
  if (cpuCiOverlap) {
    uncertainty.push(
      `redraw main-thread CPU 95% CIs overlap (WebGL [${cpuWebgl.ci95.low.toFixed(2)}, ${cpuWebgl.ci95.high.toFixed(2)}] s vs DOM [${cpuDom.ci95.low.toFixed(2)}, ${cpuDom.ci95.high.toFixed(2)}] s)`,
    );
  }
  if (cpuThresholdOverlap && !cpuCiOverlap) {
    uncertainty.push(
      `redraw main-thread CPU 95% CIs overlap the 2x win-rule threshold (2 * WebGL CI high ${(cpuWebgl.ci95.high * 2).toFixed(2)} s > DOM CI low ${cpuDom.ci95.low.toFixed(2)} s)`,
    );
  }
  if (cpuNoiseExceedsThreshold) {
    uncertainty.push(
      `redraw main-thread CPU noise floor (IQR ${cpuNoiseFloorS.toFixed(2)} s) exceeds the 2x win-rule threshold (${cpuThresholdS.toFixed(2)} s)`,
    );
  }
  if (reasons.length === 0 && uncertainty.length > 0) {
    return { decided: false, ships: null, reasons: uncertainty, figures, stats, noise_floor, baseline };
  }
  return { decided: true, ships: reasons.length === 0, reasons, figures, stats, noise_floor, baseline };
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  if (args.summarize) {
    /** @type {BenchRecord[]} */
    const records = readFileSync(args.summarize, "utf8").split("\n").filter(Boolean).map((line) => JSON.parse(line));
    const result = verdict(records);
    console.log(JSON.stringify(result, null, 2));
    process.exitCode = result.decided ? (result.ships ? 0 : 1) : 2;
    return;
  }
  await measure(args);
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  main().catch((error) => {
    process.stderr.write(`${error instanceof Error ? error.message : error}\n`);
    process.exitCode = 2;
  });
}
