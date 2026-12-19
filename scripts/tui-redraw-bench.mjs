#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * The TUI-redraw bench for card ft-406d1f4a (xterm WebGL renderer). Run INSIDE
 * a GitPulse terminal session, so every byte takes the production path: real
 * PTY -> reader -> per-session output Channel -> xterm -> paint -> ack.
 *
 *   node scripts/tui-redraw-bench.mjs --mode redraw --arm webgl --transparency true \
 *        --renderer-pid <pid> --out tmp/tui-bench.jsonl [--seconds 30] [--hz 60]
 *   node scripts/tui-redraw-bench.mjs --mode redraw --arm gpui \
 *        --renderer-pid <pid> --out tmp/tui-bench.jsonl [--seconds 30] [--hz 60]
 *   node scripts/tui-redraw-bench.mjs --mode flood  ... [--mib 100]
 *   node scripts/tui-redraw-bench.mjs --mode idle   ... [--seconds 60]
 *   node scripts/tui-redraw-bench.mjs --summarize tmp/tui-bench.jsonl [--baseline webgl --candidate gpui]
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
 * Every mode samples the renderer process named by `--renderer-pid` (or its
 * legacy alias `--webcontent-pid`) with `ps -M` and `ps -o rss=`: CPU-seconds
 * of its first thread (the main thread: threads are listed in creation order —
 * inferred from the ordering, not from a thread name, which `ps` does not
 * print), whole-process CPU-seconds, and resident memory in MiB. `redraw` and
 * `flood` also send a DSR (`ESC [6n`) every 250 ms and time the terminal's
 * reply: the parse-and-answer round trip on the same main thread a keystroke
 * echo waits for. It is a PROXY for keystroke-echo p95 — it does not include
 * the keydown or the final paint — and the summary labels it so.
 *
 * `redraw` also reads frame pacing from the renderer through the terminal's
 * frame probe (OSC 7700, `src/lib/diagnostics/frameProbe.ts` or
 * `crates/waylode-gpui-term/src/replies.rs`). Before the CPU sample starts,
 * 2 s of idle frames give the renderer's own frame period, which can be slower
 * than the display (WebKit runs rAF at 60 Hz on a 120 Hz panel). The redraw is
 * then probed against that period, and the run records `dropped_frame_fraction`
 * (frames longer than 1.5x the period) and `frame_p95_ms`. A terminal that does
 * not answer the probe (an older build, or not GitPulse) leaves them out, and
 * `--summarize` is then undecided and says why. `--arm` and `--transparency`
 * are declared by the person running the bench (Settings > GPU terminal
 * rendering; the allowTransparency build); the script cannot observe them.
 */
import { execFileSync } from "node:child_process";
import { appendFileSync, readFileSync } from "node:fs";
import { cpus, loadavg } from "node:os";
import { performance } from "node:perf_hooks";
import { pathToFileURL } from "node:url";

export const ARMS = Object.freeze(["dom", "webgl", "gpui"]);
export const MODES = Object.freeze(["redraw", "flood", "idle"]);
/** The win rule's N, per arm and mode. */
export const MIN_RUNS = 7;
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
 *   renderer_pid?: number, webcontent_pid?: number,
 *   main_thread_cpu_s: number, process_cpu_s?: number, rss_mib?: number | null,
 *   wall_s: number, dsr_n?: number, dsr_p95_ms?: number | null, dsr_lost?: number,
 *   mb_per_s?: number, dropped_frame_fraction?: number, frame_p95_ms?: number,
 *   frame_intervals?: number }} BenchRecord
 */

/** What one mode measured, before the CPU sample and host load are added. */
/** @typedef {{ wall_s: number, dsr?: number[], dsr_lost?: number, [key: string]: unknown }} ModeResult */

/** A best-of-N figure per arm; null when no run carried it. */
/** @typedef {Record<string, number | null>} Pair */

/**
 * Repeated-run distribution spread for one metric on one arm.
 * @typedef {{ n: number, min: number, p25: number, median: number, p75: number,
 *   iqr: number, p95: number, max: number }} SpreadStats
 */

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

/**
 * Parses `ps -o rss= -p <pid>` output (KiB) into resident memory in MiB.
 * Returns null when empty, non-numeric, or non-positive.
 * @param {string} text @returns {number | null}
 */
export function parseRssMiB(text) {
  const trimmed = text.trim();
  if (!/^\d+(?:\.\d+)?$/.test(trimmed)) return null;
  const kib = Number(trimmed);
  if (!Number.isFinite(kib) || kib <= 0) return null;
  return kib / 1024;
}

/**
 * Resolves `--renderer-pid` or its legacy alias `--webcontent-pid`.
 * @param {Record<string, string | undefined>} args @returns {number}
 */
export function resolveRendererPid(args) {
  const rawRenderer = args.rendererPid;
  const rawWebContent = args.webcontentPid;
  if (rawRenderer !== undefined && rawWebContent !== undefined && rawRenderer !== rawWebContent) {
    throw new Error("--renderer-pid and --webcontent-pid must not conflict");
  }
  const raw = rawRenderer ?? rawWebContent;
  const pid = Number(raw);
  if (!Number.isInteger(pid) || pid <= 1) {
    throw new Error("--renderer-pid (or legacy --webcontent-pid) must be the renderer process id");
  }
  return pid;
}

/** @param {number} pid */
function readRendererStats(pid) {
  const parsed = parseThreads(execFileSync("ps", ["-M", "-p", String(pid)], { encoding: "utf8" }));
  if (!parsed) throw new Error(`ps -M -p ${pid} listed no threads`);
  const rssMib = parseRssMiB(execFileSync("ps", ["-o", "rss=", "-p", String(pid)], { encoding: "utf8" }));
  return { ...parsed, rssMib };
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
export function parseArgs(argv) {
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
  if (!ARMS.includes(args.arm)) throw new Error(`--arm must be one of ${ARMS.join(", ")}`);
  const transparencyRaw = args.arm === "gpui" && args.transparency === undefined ? "false" : args.transparency;
  if (!["true", "false"].includes(transparencyRaw)) throw new Error("--transparency must be true or false (the build's allowTransparency)");
  const pid = resolveRendererPid(args);
  if (!args.out) throw new Error("--out <file.jsonl> is required; stdout is the screen under test");
  const { stdin, stdout } = process;
  if (!stdin.isTTY || !stdout.isTTY) throw new Error("run this inside a GitPulse terminal session, not through a pipe");
  stdin.setRawMode(true);
  stdin.resume();
  // Outside the CPU window: idle frames are not part of the redraw's cost.
  const periodMs = args.mode === "redraw" ? await calibrateFrames(stdin, stdout) : null;
  const load = loadavg()[0];
  const before = readRendererStats(pid);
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
  const after = readRendererStats(pid);
  const { dsr, ...rest } = result;
  const sorted = [...(dsr ?? [])].sort((a, b) => a - b);
  const record = {
    at: new Date().toISOString(),
    mode: args.mode,
    arm: args.arm,
    transparency: transparencyRaw === "true",
    renderer_pid: pid,
    webcontent_pid: pid,
    main_thread_cpu_s: after.main - before.main,
    process_cpu_s: after.total - before.total,
    rss_mib: after.rssMib,
    ...rest,
    dsr_n: sorted.length,
    dsr_p50_ms: quantile(sorted, 0.5),
    dsr_p95_ms: quantile(sorted, 0.95),
    host: { load_start: load, load_end: loadavg()[0], cpus: cpus().length },
  };
  appendFileSync(args.out, `${JSON.stringify(record)}\n`);
  const rssText = typeof record.rss_mib === "number" ? `, RSS ${record.rss_mib.toFixed(1)} MiB` : "";
  stdout.write(`\r\n${args.mode}/${args.arm}: main thread ${record.main_thread_cpu_s.toFixed(2)} CPU-s over ${result.wall_s.toFixed(1)} s${rssText} — appended to ${args.out}\r\n`);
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
 * Linear-interpolated percentile over a non-empty sorted array (matching
 * `crates/waylode-gpui-term/src/bench.rs`).
 * @param {number[]} sorted @param {number} p @returns {number}
 */
function percentileSorted(sorted, p) {
  if (sorted.length === 1) return sorted[0];
  const clamped = Math.max(0, Math.min(1, p));
  const rank = clamped * (sorted.length - 1);
  const lo = Math.floor(rank);
  const hi = Math.ceil(rank);
  const frac = rank - lo;
  return sorted[lo] * (1 - frac) + sorted[hi] * frac;
}

/** @param {number} value */
const round4 = (value) => Math.round(value * 10_000) / 10_000;

/**
 * Full repeated-run distribution spread (`min`, `p25`, `median`, `p75`, `iqr`,
 * `p95`, `max`) over finite values; returns null when no finite values exist.
 * @param {unknown[]} values @returns {SpreadStats | null}
 */
export function computeSpread(values) {
  const sorted = finite(values).sort((a, b) => a - b);
  if (!sorted.length) return null;
  const min = sorted[0];
  const p25 = percentileSorted(sorted, 0.25);
  const median = percentileSorted(sorted, 0.5);
  const p75 = percentileSorted(sorted, 0.75);
  const p95 = percentileSorted(sorted, 0.95);
  const max = sorted[sorted.length - 1];
  return {
    n: sorted.length,
    min: round4(min),
    p25: round4(p25),
    median: round4(median),
    p75: round4(p75),
    iqr: round4(p75 - p25),
    p95: round4(p95),
    max: round4(max),
  };
}

/**
 * The win rule over a results file for a `(baseline, candidate)` arm pair
 * (defaulting to `dom` vs `webgl`). Fails closed: anything missing or invalid
 * is a named reason the verdict is "undecided", never a pass.
 * @param {BenchRecord[]} records
 * @param {{ baseline?: string, candidate?: string }} [options]
 */
export function verdict(records, options = {}) {
  const baseline = options.baseline ?? "dom";
  const candidate = options.candidate ?? "webgl";
  if (!ARMS.includes(baseline)) throw new Error(`--baseline must be one of ${ARMS.join(", ")}`);
  if (!ARMS.includes(candidate)) throw new Error(`--candidate must be one of ${ARMS.join(", ")}`);
  if (baseline === candidate) throw new Error("--baseline and --candidate must be different arms");

  const arms = [baseline, candidate];
  const scoped = records.filter((record) => arms.includes(record.arm));
  /** @type {string[]} */
  const missing = [];
  const valid = scoped.filter((record) => !record.dsr_lost && (record.mode === "idle" || (record.dsr_n ?? 0) > 0));
  if (valid.length !== scoped.length) missing.push(`${scoped.length - valid.length} run(s) lost a DSR reply and were dropped`);
  /** @param {string} mode @param {string} arm */
  const pick = (mode, arm) => valid.filter((record) => record.mode === mode && record.arm === arm);
  for (const mode of MODES) {
    for (const arm of arms) {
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
  const webviewValid = valid.filter((record) => record.arm !== "gpui");
  if (new Set(webviewValid.map((record) => record.transparency)).size > 1) {
    missing.push("the arms ran with different allowTransparency settings");
  }
  /** @param {BenchRecord} record */
  const readDroppedFraction = (record) => (
    record.frame_intervals !== undefined && record.frame_intervals <= 0
      ? null
      : record.dropped_frame_fraction
  );
  /** @param {BenchRecord} record */
  const readFrameP95 = (record) => (
    record.frame_intervals !== undefined && record.frame_intervals <= 0
      ? null
      : record.frame_p95_ms
  );
  /** @param {string} mode @param {(record: BenchRecord) => unknown} read @param {(values: unknown[]) => number | null} best @returns {Pair} */
  const pair = (mode, read, best) => ({
    [baseline]: best(pick(mode, baseline).map(read)),
    [candidate]: best(pick(mode, candidate).map(read)),
  });
  /** @param {string} mode @param {(record: BenchRecord) => unknown} read */
  const spreadPair = (mode, read) => ({
    [baseline]: computeSpread(pick(mode, baseline).map(read)),
    [candidate]: computeSpread(pick(mode, candidate).map(read)),
  });
  const figures = {
    redraw_main_cpu_s: pair("redraw", (record) => record.main_thread_cpu_s, minOf),
    redraw_dsr_p95_ms_proxy_for_echo: pair("redraw", (record) => record.dsr_p95_ms, minOf),
    dropped_frame_fraction: pair("redraw", readDroppedFraction, minOf),
    flood_mb_per_s_best: pair("flood", (record) => record.mb_per_s, maxOf),
    idle_main_cpu_pct_of_core: pair("idle", (record) => (100 * record.main_thread_cpu_s) / record.wall_s, minOf),
  };
  const spread = {
    redraw_main_cpu_s: spreadPair("redraw", (record) => record.main_thread_cpu_s),
    redraw_frame_p95_ms: spreadPair("redraw", readFrameP95),
    redraw_dropped_frame_fraction: spreadPair("redraw", readDroppedFraction),
    redraw_dsr_p95_ms_proxy_for_echo: spreadPair("redraw", (record) => record.dsr_p95_ms),
    redraw_rss_mib: spreadPair("redraw", (record) => record.rss_mib),
    flood_mb_per_s: spreadPair("flood", (record) => record.mb_per_s),
    idle_main_cpu_pct_of_core: spreadPair("idle", (record) => (100 * record.main_thread_cpu_s) / record.wall_s),
    idle_rss_mib: spreadPair("idle", (record) => record.rss_mib),
  };
  for (const [name, values] of Object.entries(figures)) {
    const baseVal = values[baseline];
    const candVal = values[candidate];
    if (baseVal !== null && candVal !== null) continue;
    missing.push(name === "dropped_frame_fraction"
      ? "dropped-frame fraction not measured (the terminal did not answer the OSC 7700 frame probe)"
      : `${name}: no figure for ${baseVal === null ? baseline : candidate}`);
  }
  if (missing.length) return { decided: false, ships: null, baseline, candidate, reasons: missing, figures, spread };
  /** @param {Pair} figure */
  const both = (figure) => ({ base: Number(figure[baseline]), cand: Number(figure[candidate]) });
  const cpu = both(figures.redraw_main_cpu_s);
  const echo = both(figures.redraw_dsr_p95_ms_proxy_for_echo);
  const dropped = both(figures.dropped_frame_fraction);
  const flood = both(figures.flood_mb_per_s_best);
  const idle = both(figures.idle_main_cpu_pct_of_core);
  /** @type {string[]} */
  const reasons = [];
  if (!(cpu.cand * 2 <= cpu.base)) {
    reasons.push(`main-thread CPU ${cpu.cand.toFixed(2)} s (${candidate}) vs ${baseline} ${cpu.base.toFixed(2)} s is not 2x lower`);
  }
  if (echo.cand > echo.base) reasons.push("echo p95 (DSR proxy) is worse");
  if (dropped.cand > dropped.base) reasons.push("dropped-frame fraction is worse");
  if (flood.cand < flood.base) reasons.push("flood throughput is worse");
  if (idle.cand > idle.base + 1) reasons.push("60 s idle CPU is more than 1 pp of a core higher");
  return { decided: true, ships: reasons.length === 0, baseline, candidate, reasons, figures, spread };
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  if (args.summarize) {
    /** @type {BenchRecord[]} */
    const records = readFileSync(args.summarize, "utf8").split("\n").filter(Boolean).map((line) => JSON.parse(line));
    const result = verdict(records, {
      baseline: args.baseline,
      candidate: args.candidate,
    });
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
