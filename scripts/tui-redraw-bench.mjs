#!/usr/bin/env node
/**
 * The TUI-redraw bench for renderer A/Bs (xterm DOM vs WebGL, and Stage 1
 * xterm WebGL vs standalone GPUI terminal pane). Run INSIDE a terminal
 * session, so every byte takes the production path: real PTY -> reader ->
 * renderer -> paint -> ack.
 *
 *   node scripts/tui-redraw-bench.mjs --mode redraw --arm webgl --transparency true \
 *        --target-pid <pid[,pid...]> --out tmp/tui-bench.jsonl [--seconds 30] [--hz 60]
 *   node scripts/tui-redraw-bench.mjs --mode redraw --arm gpui \
 *        --target-pid <pid> --out tmp/tui-bench.jsonl [--seconds 30] [--hz 60]
 *   node scripts/tui-redraw-bench.mjs --mode flood  ... [--mib 100]
 *   node scripts/tui-redraw-bench.mjs --mode idle   ... [--seconds 60]
 *   node scripts/tui-redraw-bench.mjs --mode replay --transcript <file.log> ... [--rate-kib-s 256]
 *   node scripts/tui-redraw-bench.mjs --summarize tmp/tui-bench.jsonl \
 *        [--baseline-arm dom] [--candidate-arm webgl] [--write-report docs/perf-data/stage1.txt]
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
 * - `replay`: streams a captured `waylode-ptyd` agent session transcript at
 *   `--rate-kib-s` (0 for unthrottled) with interleaved DSR and OSC 7700 frame
 *   probes.
 *
 * Every mode samples the renderer process(es) named by `--target-pid` (or the
 * backward-compatible alias `--webcontent-pid`):
 * - CPU: on macOS via `ps -M` (first thread of the primary PID as main thread,
 *   all threads across all target PIDs for total process CPU); on Linux via
 *   `/proc/<pid>/task/<pid>/stat` and per-thread `/proc/<pid>/task/<tid>/stat`.
 * - Memory (before, 1 Hz peak during run, and after): on macOS via `ps -o rss=`
 *   and `footprint` (`parseFootprint()` from `scripts/footprint-summary.mjs`);
 *   on Linux via `/proc/<pid>/status` (`VmRSS` and `VmHWM`). Comma-separated
 *   PIDs are summed so xterm.js WebContent + GPU helper footprints can be
 *   measured together against a single-process GPUI pane.
 *
 * `redraw`, `flood`, and `replay` send a DSR (`ESC [6n`) every 250 ms and time
 * the reply: the parse-and-answer round trip on the same main thread a
 * keystroke echo waits for. It is a PROXY for keystroke-echo p95 — it does not
 * include OS keydown dispatch or final compositor paint — and the summary
 * labels it so.
 *
 * `redraw` and `replay` also read frame pacing through the renderer-neutral
 * `OSC 7700` frame probe (`src/lib/diagnostics/frameProbe.ts`). Both xterm.js
 * (rAF) and a standalone GPUI pane (native frame-present timer) answer
 * `frames-start` and `frames-stop` using the identical wire reply format.
 */
import { execFileSync } from "node:child_process";
import { appendFileSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { cpus, loadavg } from "node:os";
import { dirname } from "node:path";
import { performance } from "node:perf_hooks";
import { pathToFileURL } from "node:url";
import { parseFootprint } from "./footprint-summary.mjs";

export const ARMS = Object.freeze(["dom", "webgl", "gpui"]);
export const MODES = Object.freeze(["redraw", "flood", "idle", "replay"]);
/** Modes always required for a complete verdict; `replay` is validated when present. */
export const CORE_MODES = Object.freeze(["redraw", "flood", "idle"]);
/** The win rule's N, per arm and mode. */
export const MIN_RUNS = 7;

const DSR = "\u001b[6n";
const DSR_EVERY_MS = 250;
const DSR_DRAIN_MS = 10_000;
/** The terminal's frame probe; must match `FRAME_PROBE_OSC` in frameProbe.ts. */
const FRAME_OSC = 7700;
const FRAME_CALIBRATE_MS = 2_000;
const FRAME_REPLY_MS = 5_000;
const MEMORY_SAMPLE_EVERY_MS = 1_000;
const DEFAULT_REPLAY_RATE_KIB_S = 256;
const DEFAULT_REPLAY_CHUNK_BYTES = 4096;
const TRANSCRIPT_CONTINUED = Buffer.from("[gitpulse: transcript continues]\r\n", "utf8");
const TRANSCRIPT_ENDED = Buffer.from("\r\n[gitpulse: transcript ends]\r\n", "utf8");

export const MEMORY_CAVEAT =
  "Memory comparison caveat: xterm.js splits memory across the Tauri host, WebContent, and GPU processes (pass comma-separated PIDs via --target-pid to sum WebContent + GPU helpers), whereas a standalone GPUI pane runs in one process.";
export const DSR_PROXY_CAVEAT =
  "Input latency caveat: dsr_p95_ms is a parse-and-echo proxy for keystroke-echo latency; DSR omits OS keydown dispatch and final compositor paint.";

/**
 * One run, as appended to the results file.
 * @typedef {{
 *   at: string,
 *   mode: string,
 *   arm: string,
 *   transparency?: boolean | null,
 *   webcontent_pid?: number,
 *   target_pids?: number[],
 *   main_thread_cpu_s: number,
 *   process_cpu_s?: number,
 *   wall_s: number,
 *   dsr_n?: number,
 *   dsr_p50_ms?: number | null,
 *   dsr_p95_ms?: number | null,
 *   dsr_lost?: number,
 *   mb_per_s?: number,
 *   dropped_frame_fraction?: number,
 *   frame_p95_ms?: number,
 *   frame_period_ms?: number,
 *   frame_intervals?: number,
 *   rss_mib_before?: number | null,
 *   rss_mib_peak?: number | null,
 *   rss_mib_after?: number | null,
 *   phys_footprint_mib_before?: number | null,
 *   phys_footprint_mib_peak?: number | null,
 *   phys_footprint_mib_after?: number | null,
 *   vm_hwm_mib?: number | null,
 * }} BenchRecord
 */

/** What one mode measured, before the CPU/memory sample and host load are added. */
/** @typedef {{ wall_s: number, dsr?: number[], dsr_lost?: number, [key: string]: unknown }} ModeResult */

/** Per-arm scalar figure; keys are the compared arm names. */
/** @typedef {Record<string, number | null>} ArmPair */

/**
 * Distribution summary across repeated runs.
 * @typedef {{
 *   n: number,
 *   min: number | null,
 *   p25: number | null,
 *   median: number | null,
 *   p75: number | null,
 *   iqr: number | null,
 *   max: number | null,
 * }} SpreadStats
 */

/**
 * @typedef {{
 *   baselineArm?: string,
 *   candidateArm?: string,
 *   requireMemory?: boolean,
 *   requireFrameP95?: boolean,
 * }} VerdictOptions
 */

/**
 * Parses a single or comma-separated list of target PIDs (`--target-pid` / `--webcontent-pid`).
 * @param {string | undefined} raw
 * @returns {number[]}
 */
export function parseTargetPids(raw) {
  if (!raw || !raw.trim()) throw new Error("--target-pid (or --webcontent-pid) must be a positive process id or comma-separated list of pids");
  /** @type {number[]} */
  const pids = [];
  /** @type {Set<number>} */
  const seen = new Set();
  for (const part of raw.split(",")) {
    const trimmed = part.trim();
    const pid = Number(trimmed);
    if (!trimmed || !Number.isInteger(pid) || pid <= 1) {
      throw new Error(`invalid process id "${trimmed}" in --target-pid`);
    }
    if (seen.has(pid)) throw new Error(`duplicate process id ${pid} in --target-pid`);
    seen.add(pid);
    pids.push(pid);
  }
  return pids;
}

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
 * Parses Linux `/proc/<pid>/stat` or `/proc/<pid>/task/<tid>/stat` into CPU seconds
 * (`(utime + stime) / clkTck`). Safely handles spaces and parentheses inside `(comm)`.
 * @param {string} text
 * @param {number} [clkTck]
 * @returns {number}
 */
export function parseProcStat(text, clkTck = 100) {
  const closeParen = text.lastIndexOf(")");
  if (closeParen === -1 || !(clkTck > 0)) return Number.NaN;
  const fields = text.slice(closeParen + 1).trim().split(/\s+/);
  // After `)`, field 0 is state (stat field 3); field 11 is utime (14), field 12 is stime (15).
  if (fields.length < 13) return Number.NaN;
  const utime = Number(fields[11]);
  const stime = Number(fields[12]);
  if (!Number.isFinite(utime) || !Number.isFinite(stime) || utime < 0 || stime < 0) return Number.NaN;
  return (utime + stime) / clkTck;
}

/**
 * Combines Linux `/proc/<pid>/task/*\/stat` lines and an optional main-thread stat line
 * into the same `{ main, total, threads }` shape as `parseThreads()`.
 * @param {string[]} taskStats
 * @param {string | null} [mainStat]
 * @param {number} [clkTck]
 */
export function parseProcTaskStats(taskStats, mainStat = null, clkTck = 100) {
  /** @type {number[]} */
  const rows = [];
  for (const text of taskStats) {
    const seconds = parseProcStat(text, clkTck);
    if (Number.isFinite(seconds)) rows.push(seconds);
  }
  const mainParsed = mainStat !== null ? parseProcStat(mainStat, clkTck) : Number.NaN;
  if (!rows.length && !Number.isFinite(mainParsed)) return null;
  const main = Number.isFinite(mainParsed) ? mainParsed : rows[0];
  const total = rows.length ? rows.reduce((sum, value) => sum + value, 0) : main;
  return { main, total, threads: rows.length || 1 };
}

/**
 * Parses `ps -o rss= -p <pids>` output into summed KiB, or null when no row is readable.
 * @param {string} text
 * @returns {number | null}
 */
export function parsePsRssKib(text) {
  let total = 0;
  let count = 0;
  for (const line of text.split("\n")) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    if (!/^\d+$/.test(trimmed)) continue;
    total += Number(trimmed);
    count += 1;
  }
  return count > 0 ? total : null;
}

/**
 * Parses Linux `/proc/<pid>/status` for `VmRSS` and `VmHWM` (in KiB).
 * @param {string} text
 * @returns {{ rssKib: number | null, hwmKib: number | null }}
 */
export function parseProcStatus(text) {
  const rss = /^VmRSS:\s*(\d+)\s*kB\s*$/m.exec(text);
  const hwm = /^VmHWM:\s*(\d+)\s*kB\s*$/m.exec(text);
  return {
    rssKib: rss ? Number(rss[1]) : null,
    hwmKib: hwm ? Number(hwm[1]) : null,
  };
}

/**
 * Sums macOS `parseFootprint()` results across one or more PIDs into MiB.
 * Fails closed to `null` if any PID is missing a figure so a partial sum is
 * never mistaken for a complete multi-process total.
 * @param {Array<ReturnType<typeof parseFootprint> | null>} summaries
 * @returns {{ physFootprintMib: number | null, physFootprintPeakMib: number | null }}
 */
export function sumFootprints(summaries) {
  if (!summaries.length) return { physFootprintMib: null, physFootprintPeakMib: null };
  let physBytes = 0;
  let physOk = true;
  let peakBytes = 0;
  let peakOk = true;
  for (const summary of summaries) {
    if (!summary || summary.physFootprintBytes === null) physOk = false;
    else physBytes += summary.physFootprintBytes;
    if (!summary || summary.physFootprintPeakBytes === null) peakOk = false;
    else peakBytes += summary.physFootprintPeakBytes;
  }
  return {
    physFootprintMib: physOk ? physBytes / (1024 * 1024) : null,
    physFootprintPeakMib: peakOk ? peakBytes / (1024 * 1024) : null,
  };
}

/** @type {number | null} */
let cachedClkTck = null;

function linuxClkTck() {
  if (cachedClkTck !== null) return cachedClkTck;
  try {
    const parsed = Number(execFileSync("getconf", ["CLK_TCK"], { encoding: "utf8" }).trim());
    cachedClkTck = Number.isFinite(parsed) && parsed > 0 ? parsed : 100;
  } catch {
    cachedClkTck = 100;
  }
  return cachedClkTck;
}

/** @param {number} pid */
function readLinuxSinglePidCpu(pid) {
  const clkTck = linuxClkTck();
  let mainStat = null;
  try {
    mainStat = readFileSync(`/proc/${pid}/task/${pid}/stat`, "utf8");
  } catch {
    try {
      mainStat = readFileSync(`/proc/${pid}/stat`, "utf8");
    } catch {
      throw new Error(`could not read /proc/${pid}/stat`);
    }
  }
  /** @type {string[]} */
  const taskStats = [];
  try {
    for (const tid of readdirSync(`/proc/${pid}/task`)) {
      try {
        taskStats.push(readFileSync(`/proc/${pid}/task/${tid}/stat`, "utf8"));
      } catch {
        // Worker threads can exit between readdir and read; skip vanished tids.
      }
    }
  } catch {
    // Fall back to process-level stat when task dir is unreadable.
    taskStats.push(mainStat);
  }
  const parsed = parseProcTaskStats(taskStats, mainStat, clkTck);
  if (!parsed) throw new Error(`/proc/${pid}/stat could not be parsed`);
  return parsed;
}

/**
 * Reads CPU seconds for one or more renderer PIDs on macOS or Linux.
 * `main` is the primary PID's main thread; `total` sums all threads across all PIDs.
 * @param {number[]} pids
 * @param {NodeJS.Platform} [platform]
 */
export function readProcessCpu(pids, platform = process.platform) {
  if (!pids.length) throw new Error("at least one target PID is required");
  /** @type {Array<{ main: number, total: number, threads: number }>} */
  const perPid = [];
  if (platform === "darwin") {
    for (const pid of pids) {
      const parsed = parseThreads(execFileSync("ps", ["-M", "-p", String(pid)], { encoding: "utf8" }));
      if (!parsed) throw new Error(`ps -M -p ${pid} listed no threads`);
      perPid.push(parsed);
    }
  } else if (platform === "linux") {
    for (const pid of pids) perPid.push(readLinuxSinglePidCpu(pid));
  } else {
    throw new Error(`CPU sampling is supported on macOS and Linux only (got ${platform})`);
  }
  return {
    main: perPid[0].main,
    total: perPid.reduce((sum, item) => sum + item.total, 0),
    threads: perPid.reduce((sum, item) => sum + item.threads, 0),
  };
}

/**
 * Reads resident memory (and on macOS, optional `footprint` physical footprint)
 * summed across all target PIDs.
 * @param {number[]} pids
 * @param {{ includeFootprint?: boolean, platform?: NodeJS.Platform }} [options]
 * @returns {{ rssMib: number | null, physFootprintMib: number | null, physFootprintPeakMib: number | null, vmHwmMib: number | null }}
 */
export function readProcessMemory(pids, options = {}) {
  const { includeFootprint = false, platform = process.platform } = options;
  if (!pids.length) return { rssMib: null, physFootprintMib: null, physFootprintPeakMib: null, vmHwmMib: null };
  if (platform === "darwin") {
    let rssMib = null;
    try {
      const kib = parsePsRssKib(execFileSync("ps", ["-o", "rss=", "-p", pids.join(",")], { encoding: "utf8" }));
      rssMib = kib === null ? null : kib / 1024;
    } catch {
      rssMib = null;
    }
    if (!includeFootprint) {
      return { rssMib, physFootprintMib: null, physFootprintPeakMib: null, vmHwmMib: null };
    }
    const summaries = pids.map((pid) => {
      try {
        return parseFootprint(execFileSync("footprint", ["-p", String(pid)], { encoding: "utf8" }));
      } catch {
        return null;
      }
    });
    const { physFootprintMib, physFootprintPeakMib } = sumFootprints(summaries);
    return { rssMib, physFootprintMib, physFootprintPeakMib, vmHwmMib: null };
  }
  if (platform === "linux") {
    let rssKib = 0;
    let rssOk = true;
    let hwmKib = 0;
    let hwmOk = true;
    for (const pid of pids) {
      try {
        const status = parseProcStatus(readFileSync(`/proc/${pid}/status`, "utf8"));
        if (status.rssKib === null) rssOk = false;
        else rssKib += status.rssKib;
        if (status.hwmKib === null) hwmOk = false;
        else hwmKib += status.hwmKib;
      } catch {
        rssOk = false;
        hwmOk = false;
      }
    }
    return {
      rssMib: rssOk ? rssKib / 1024 : null,
      physFootprintMib: null,
      physFootprintPeakMib: null,
      vmHwmMib: hwmOk ? hwmKib / 1024 : null,
    };
  }
  return { rssMib: null, physFootprintMib: null, physFootprintPeakMib: null, vmHwmMib: null };
}

/**
 * Starts a 1 Hz memory sampler around a benchmark run and captures before/after
 * snapshots (including macOS `footprint` when running on darwin).
 * @param {number[]} pids
 * @param {NodeJS.Platform} [platform]
 */
function createMemorySampler(pids, platform = process.platform) {
  const before = readProcessMemory(pids, { includeFootprint: true, platform });
  /** @type {number[]} */
  const rssSamples = before.rssMib !== null ? [before.rssMib] : [];
  const timer = setInterval(() => {
    const snap = readProcessMemory(pids, { includeFootprint: false, platform });
    if (snap.rssMib !== null) rssSamples.push(snap.rssMib);
  }, MEMORY_SAMPLE_EVERY_MS);
  timer.unref?.();
  return {
    stop() {
      clearInterval(timer);
      const after = readProcessMemory(pids, { includeFootprint: true, platform });
      if (after.rssMib !== null) rssSamples.push(after.rssMib);
      /** @type {Record<string, number | null>} */
      const summary = {
        rss_mib_before: before.rssMib,
        rss_mib_peak: maxOf(rssSamples),
        rss_mib_after: after.rssMib,
      };
      if (platform === "darwin") {
        summary.phys_footprint_mib_before = before.physFootprintMib;
        summary.phys_footprint_mib_peak = maxOf([
          before.physFootprintMib,
          before.physFootprintPeakMib,
          after.physFootprintMib,
          after.physFootprintPeakMib,
        ]);
        summary.phys_footprint_mib_after = after.physFootprintMib;
      } else if (platform === "linux") {
        summary.vm_hwm_mib = maxOf([before.vmHwmMib, after.vmHwmMib]);
      }
      return summary;
    },
  };
}

/**
 * Strips `waylode-ptyd` segment framing markers (`[gitpulse: transcript continues]`
 * and `[gitpulse: transcript ends]`) from a captured transcript buffer.
 * @param {Buffer} buffer
 * @returns {Buffer}
 */
export function stripTranscriptMarkers(buffer) {
  let start = 0;
  let end = buffer.length;
  if (buffer.subarray(0, TRANSCRIPT_CONTINUED.length).equals(TRANSCRIPT_CONTINUED)) {
    start = TRANSCRIPT_CONTINUED.length;
  }
  if (end - start >= TRANSCRIPT_ENDED.length && buffer.subarray(end - TRANSCRIPT_ENDED.length, end).equals(TRANSCRIPT_ENDED)) {
    end -= TRANSCRIPT_ENDED.length;
  }
  return buffer.subarray(start, end);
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
 * Works unchanged for xterm.js and native GPUI panes implementing OSC 7700.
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

/**
 * Linear-interpolation percentile (R-7) over a non-empty ascending array.
 * @param {number[]} sorted
 * @param {number} p in [0, 1]
 * @returns {number}
 */
function percentile(sorted, p) {
  const pos = p * (sorted.length - 1);
  const lo = Math.floor(pos);
  const hi = Math.ceil(pos);
  if (lo === hi) return sorted[lo];
  return sorted[lo] + (sorted[hi] - sorted[lo]) * (pos - lo);
}

/**
 * Computes spread statistics (`n`, `min`, `p25`, `median`, `p75`, `iqr`, `max`)
 * over the finite numbers in `values`.
 * @param {unknown[]} values
 * @returns {SpreadStats}
 */
export function spreadStats(values) {
  const sorted = finite(values).sort((a, b) => a - b);
  if (!sorted.length) {
    return { n: 0, min: null, p25: null, median: null, p75: null, iqr: null, max: null };
  }
  const p25 = percentile(sorted, 0.25);
  const median = percentile(sorted, 0.5);
  const p75 = percentile(sorted, 0.75);
  return {
    n: sorted.length,
    min: sorted[0],
    p25,
    median,
    p75,
    iqr: p75 - p25,
    max: sorted[sorted.length - 1],
  };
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
 * Validates CLI arguments for a benchmark measurement run.
 * @param {Record<string, string>} args
 * @param {NodeJS.Platform} [platform]
 */
export function validateMeasureArgs(args, platform = process.platform) {
  if (platform !== "darwin" && platform !== "linux") {
    throw new Error(`tui-redraw-bench is supported on macOS and Linux only (got ${platform})`);
  }
  if (!MODES.includes(args.mode)) throw new Error(`--mode must be one of ${MODES.join(", ")}`);
  if (!ARMS.includes(args.arm)) throw new Error(`--arm must be one of ${ARMS.join(", ")}`);
  /** @type {boolean | null} */
  let transparency = null;
  if (args.arm === "gpui") {
    if (args.transparency !== undefined) {
      if (!["true", "false"].includes(args.transparency)) {
        throw new Error("--transparency must be true or false when provided");
      }
      transparency = args.transparency === "true";
    }
  } else {
    if (!["true", "false"].includes(args.transparency)) {
      throw new Error("--transparency must be true or false (the build's allowTransparency)");
    }
    transparency = args.transparency === "true";
  }
  const pids = parseTargetPids(args.targetPid ?? args.webcontentPid);
  if (args.mode === "replay" && !args.transcript) {
    throw new Error("--transcript <file.log> is required when --mode replay is selected");
  }
  if (!args.out) throw new Error("--out <file.jsonl> is required; stdout is the screen under test");
  return {
    mode: args.mode,
    arm: args.arm,
    transparency,
    pids,
    out: args.out,
    transcript: args.transcript ?? null,
  };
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
 * The pane's frame period while nothing is drawn: the median of 2 s of idle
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
 * @param {number | null} periodMs the idle frame period, from `calibrateFrames`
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

/**
 * Replays a captured `waylode-ptyd` transcript at a configurable rate while
 * running both the DSR latency probe and the `OSC 7700` frame probe.
 * @param {Record<string, string>} args
 * @param {NodeJS.ReadStream} stdin
 * @param {NodeJS.WriteStream} stdout
 * @param {number | null} periodMs
 * @returns {Promise<ModeResult>}
 */
async function runReplay(args, stdin, stdout, periodMs) {
  const raw = readFileSync(args.transcript);
  const payload = stripTranscriptMarkers(raw);
  const rateKibS = args.rateKibS !== undefined ? Number(args.rateKibS) : DEFAULT_REPLAY_RATE_KIB_S;
  if (!Number.isFinite(rateKibS) || rateKibS < 0) throw new Error("--rate-kib-s must be a non-negative number");
  const chunkBytes = args.chunkBytes !== undefined ? Number(args.chunkBytes) : DEFAULT_REPLAY_CHUNK_BYTES;
  if (!Number.isInteger(chunkBytes) || chunkBytes <= 0) throw new Error("--chunk-bytes must be a positive integer");
  const maxSeconds = args.seconds !== undefined ? Number(args.seconds) : Number.POSITIVE_INFINITY;
  const bytesPerMs = rateKibS > 0 ? (rateKibS * 1024) / 1000 : 0;

  const frames = periodMs === null ? null : frameProbe(stdin, stdout);
  frames?.start(periodMs ?? undefined);
  const probe = dsrProbe(stdin, stdout);
  const start = performance.now();
  let bytes = 0;

  for (let offset = 0; offset < payload.length; offset += chunkBytes) {
    if ((performance.now() - start) / 1000 >= maxSeconds) break;
    const chunk = payload.subarray(offset, Math.min(payload.length, offset + chunkBytes));
    if (!stdout.write(chunk)) await new Promise((resolve) => stdout.once("drain", resolve));
    bytes += chunk.length;
    if (bytesPerMs > 0) {
      const due = start + bytes / bytesPerMs;
      const wait = due - performance.now();
      if (wait > 0) await new Promise((resolve) => setTimeout(resolve, wait));
    }
  }

  const lost = await probe.drain();
  const wall = (performance.now() - start) / 1000;
  const paced = await frames?.stop();
  frames?.close();
  /** @type {ModeResult} */
  const result = {
    wall_s: wall,
    bytes,
    mb_per_s: wall > 0 ? bytes / (1024 * 1024) / wall : 0,
    transcript: args.transcript,
    rate_kib_s: rateKibS,
    dsr: probe.samples,
    dsr_lost: lost,
  };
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

/** @param {Record<string, string>} args */
async function measure(args) {
  const validated = validateMeasureArgs(args);
  const { stdin, stdout } = process;
  if (!stdin.isTTY || !stdout.isTTY) throw new Error("run this inside a terminal session, not through a pipe");
  stdin.setRawMode(true);
  stdin.resume();
  // Outside the CPU/memory window: idle frames are not part of the workload's cost.
  const periodMs = validated.mode === "redraw" || validated.mode === "replay"
    ? await calibrateFrames(stdin, stdout)
    : null;
  const load = loadavg()[0];
  const before = readProcessCpu(validated.pids);
  const memorySampler = createMemorySampler(validated.pids);
  /** @type {ModeResult} */
  let result;
  try {
    result = validated.mode === "redraw" ? await runRedraw(args, stdin, stdout, periodMs)
      : validated.mode === "flood" ? await runFlood(args, stdin, stdout)
        : validated.mode === "replay" ? await runReplay(args, stdin, stdout, periodMs)
          : await runIdle(args, stdout);
  } finally {
    stdin.setRawMode(false);
    stdin.pause();
  }
  const after = readProcessCpu(validated.pids);
  const memory = memorySampler.stop();
  const { dsr, ...rest } = result;
  const sorted = [...(dsr ?? [])].sort((a, b) => a - b);
  const record = {
    at: new Date().toISOString(),
    mode: validated.mode,
    arm: validated.arm,
    transparency: validated.transparency,
    webcontent_pid: validated.pids[0],
    target_pids: validated.pids,
    main_thread_cpu_s: after.main - before.main,
    process_cpu_s: after.total - before.total,
    ...memory,
    ...rest,
    dsr_n: sorted.length,
    dsr_p50_ms: quantile(sorted, 0.5),
    dsr_p95_ms: quantile(sorted, 0.95),
    host: { platform: process.platform, load_start: load, load_end: loadavg()[0], cpus: cpus().length },
  };
  appendFileSync(validated.out, `${JSON.stringify(record)}\n`);
  const rssText = typeof memory.rss_mib_peak === "number" ? `, peak RSS ${memory.rss_mib_peak.toFixed(1)} MiB` : "";
  stdout.write(`\r\n${validated.mode}/${validated.arm}: main thread ${record.main_thread_cpu_s.toFixed(2)} CPU-s over ${result.wall_s.toFixed(1)} s${rssText} — appended to ${validated.out}\r\n`);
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
 * The win rule over a results file. Fails closed: anything missing or invalid
 * is a named reason the verdict is "undecided", never a pass.
 *
 * Defaults to `dom` vs `webgl` for backward compatibility; pass
 * `{ baselineArm: "webgl", candidateArm: "gpui" }` for the Stage 1 GPUI gate.
 * @param {BenchRecord[]} records
 * @param {VerdictOptions} [options]
 */
export function verdict(records, options = {}) {
  const baselineArm = options.baselineArm ?? "dom";
  const candidateArm = options.candidateArm ?? "webgl";
  if (!ARMS.includes(baselineArm)) throw new Error(`--baseline-arm must be one of ${ARMS.join(", ")}`);
  if (!ARMS.includes(candidateArm)) throw new Error(`--candidate-arm must be one of ${ARMS.join(", ")}`);
  if (baselineArm === candidateArm) throw new Error("--baseline-arm and --candidate-arm must differ");

  const comparedArms = [baselineArm, candidateArm];
  const isStage1 = baselineArm === "gpui" || candidateArm === "gpui";
  const requireMemory = options.requireMemory ?? isStage1;
  const requireFrameP95 = options.requireFrameP95 ?? isStage1;

  const relevant = records.filter((record) => comparedArms.includes(record.arm));
  /** @type {string[]} */
  const missing = [];
  const valid = relevant.filter((record) => !record.dsr_lost && (record.mode === "idle" || (record.dsr_n ?? 0) > 0));
  if (valid.length !== relevant.length) {
    missing.push(`${relevant.length - valid.length} run(s) lost a DSR reply and were dropped`);
  }

  /** @param {string} mode @param {string} arm */
  const pick = (mode, arm) => valid.filter((record) => record.mode === mode && record.arm === arm);
  const activeModes = [...CORE_MODES, ...(valid.some((record) => record.mode === "replay") ? ["replay"] : [])];

  for (const mode of activeModes) {
    for (const arm of comparedArms) {
      const n = pick(mode, arm).length;
      if (n < MIN_RUNS) missing.push(`${mode}/${arm}: ${n} run(s), need ${MIN_RUNS}`);
    }
    const order = valid
      .filter((record) => record.mode === mode)
      .sort((a, b) => a.at.localeCompare(b.at))
      .map((record) => record.arm);
    let streak = 0;
    for (let i = 0; i < order.length; i += 1) {
      streak = i > 0 && order[i] === order[i - 1] ? streak + 1 : 1;
      if (streak > 2) {
        missing.push(`${mode}: not interleaved (${streak} ${order[i]} runs in a row)`);
        break;
      }
    }
  }

  const nonGpuiTransparencies = new Set(
    valid
      .filter((record) => record.arm !== "gpui" && record.transparency !== null && record.transparency !== undefined)
      .map((record) => record.transparency),
  );
  if (nonGpuiTransparencies.size > 1) missing.push("the arms ran with different allowTransparency settings");

  /**
   * Reads a metric per arm from `mode` (or falls back to all modes for that arm when `fallbackAll` is true).
   * @param {string} mode
   * @param {(record: BenchRecord) => unknown} read
   * @param {boolean} [fallbackAll]
   */
  const valuesFor = (mode, read, fallbackAll = false) => {
    /** @param {string} arm */
    const forArm = (arm) => {
      const fromMode = finite(pick(mode, arm).map(read));
      if (fromMode.length || !fallbackAll) return fromMode;
      return finite(valid.filter((record) => record.arm === arm).map(read));
    };
    return { [baselineArm]: forArm(baselineArm), [candidateArm]: forArm(candidateArm) };
  };

  /**
   * @param {string} mode
   * @param {(record: BenchRecord) => unknown} read
   * @param {(values: unknown[]) => number | null} best
   * @param {boolean} [fallbackAll]
   * @returns {ArmPair}
   */
  const pair = (mode, read, best, fallbackAll = false) => {
    const vals = valuesFor(mode, read, fallbackAll);
    return { [baselineArm]: best(vals[baselineArm]), [candidateArm]: best(vals[candidateArm]) };
  };

  /**
   * @param {string} mode
   * @param {(record: BenchRecord) => unknown} read
   * @param {boolean} [fallbackAll]
   * @returns {Record<string, SpreadStats>}
   */
  const spreadPair = (mode, read, fallbackAll = false) => {
    const vals = valuesFor(mode, read, fallbackAll);
    return { [baselineArm]: spreadStats(vals[baselineArm]), [candidateArm]: spreadStats(vals[candidateArm]) };
  };

  const idlePct = (/** @type {BenchRecord} */ record) => (100 * record.main_thread_cpu_s) / record.wall_s;

  const figures = {
    redraw_main_cpu_s: pair("redraw", (record) => record.main_thread_cpu_s, minOf),
    redraw_dsr_p95_ms_proxy_for_echo: pair("redraw", (record) => record.dsr_p95_ms, minOf),
    dropped_frame_fraction: pair("redraw", (record) => record.dropped_frame_fraction, minOf),
    frame_p95_ms: pair("redraw", (record) => record.frame_p95_ms, minOf),
    flood_mb_per_s_best: pair("flood", (record) => record.mb_per_s, maxOf),
    idle_main_cpu_pct_of_core: pair("idle", idlePct, minOf),
    rss_mib_peak: pair("redraw", (record) => record.rss_mib_peak, minOf, true),
    phys_footprint_mib_peak: pair("redraw", (record) => record.phys_footprint_mib_peak, minOf, true),
  };

  /** @type {Record<string, Record<string, SpreadStats>>} */
  const spread = {
    frame_p95_ms: spreadPair("redraw", (record) => record.frame_p95_ms),
    dropped_frame_fraction: spreadPair("redraw", (record) => record.dropped_frame_fraction),
    dsr_p95_ms: spreadPair("redraw", (record) => record.dsr_p95_ms),
    rss_mib_peak: spreadPair("redraw", (record) => record.rss_mib_peak, true),
    phys_footprint_mib_peak: spreadPair("redraw", (record) => record.phys_footprint_mib_peak, true),
    redraw_main_cpu_s: spreadPair("redraw", (record) => record.main_thread_cpu_s),
    flood_mb_per_s: spreadPair("flood", (record) => record.mb_per_s),
    idle_main_cpu_pct: spreadPair("idle", idlePct),
  };

  if (activeModes.includes("replay")) {
    spread.replay_frame_p95_ms = spreadPair("replay", (record) => record.frame_p95_ms);
    spread.replay_dropped_frame_fraction = spreadPair("replay", (record) => record.dropped_frame_fraction);
    spread.replay_dsr_p95_ms = spreadPair("replay", (record) => record.dsr_p95_ms);
  }

  /** @type {string[]} */
  const requiredFigures = [
    "redraw_main_cpu_s",
    "redraw_dsr_p95_ms_proxy_for_echo",
    "dropped_frame_fraction",
    "flood_mb_per_s_best",
    "idle_main_cpu_pct_of_core",
  ];
  if (requireFrameP95) requiredFigures.push("frame_p95_ms");
  if (requireMemory) requiredFigures.push("rss_mib_peak");

  for (const name of requiredFigures) {
    const figure = figures[/** @type {keyof typeof figures} */ (name)];
    const baseVal = figure[baselineArm];
    const candVal = figure[candidateArm];
    if (baseVal !== null && candVal !== null) continue;
    if (name === "dropped_frame_fraction") {
      missing.push("dropped-frame fraction not measured (the terminal did not answer the OSC 7700 frame probe)");
    } else if (name === "frame_p95_ms") {
      missing.push("frame_p95_ms not measured (the terminal did not answer the OSC 7700 frame probe)");
    } else {
      const absent = [baseVal === null ? baselineArm : null, candVal === null ? candidateArm : null].filter(Boolean).join(", ");
      missing.push(`${name}: no figure for ${absent}`);
    }
  }

  // If macOS phys_footprint_mib_peak is present on one arm, require it on both.
  const physBase = figures.phys_footprint_mib_peak[baselineArm];
  const physCand = figures.phys_footprint_mib_peak[candidateArm];
  if (requireMemory && (physBase !== null) !== (physCand !== null)) {
    missing.push(`phys_footprint_mib_peak: no figure for ${physBase === null ? baselineArm : candidateArm}`);
  }

  const caveats = [MEMORY_CAVEAT, DSR_PROXY_CAVEAT];
  const arms = { baseline: baselineArm, candidate: candidateArm };

  if (missing.length) {
    return { decided: false, ships: null, reasons: missing, arms, figures, spread, caveats };
  }

  /** @param {ArmPair} figure @returns {{ baseline: number, candidate: number }} */
  const both = (figure) => ({ baseline: Number(figure[baselineArm]), candidate: Number(figure[candidateArm]) });
  const cpu = both(figures.redraw_main_cpu_s);
  const echo = both(figures.redraw_dsr_p95_ms_proxy_for_echo);
  const dropped = both(figures.dropped_frame_fraction);
  const flood = both(figures.flood_mb_per_s_best);
  const idle = both(figures.idle_main_cpu_pct_of_core);

  /** @type {string[]} */
  const reasons = [];
  if (isStage1) {
    const frameP95 = both(figures.frame_p95_ms);
    if (frameP95.candidate > frameP95.baseline) {
      reasons.push(`frame p95 ${frameP95.candidate.toFixed(2)} ms vs ${baselineArm} ${frameP95.baseline.toFixed(2)} ms is worse`);
    }
    if (dropped.candidate > dropped.baseline) reasons.push("dropped-frame fraction is worse");
    if (echo.candidate > echo.baseline) reasons.push("echo p95 (DSR proxy) is worse");
    if (physBase !== null && physCand !== null) {
      if (physCand > physBase) {
        reasons.push(`peak phys_footprint ${physCand.toFixed(1)} MiB vs ${baselineArm} ${physBase.toFixed(1)} MiB is worse`);
      }
    } else {
      const rss = both(figures.rss_mib_peak);
      if (rss.candidate > rss.baseline) {
        reasons.push(`peak RSS ${rss.candidate.toFixed(1)} MiB vs ${baselineArm} ${rss.baseline.toFixed(1)} MiB is worse`);
      }
    }
    if (cpu.candidate > cpu.baseline) {
      reasons.push(`main-thread CPU ${cpu.candidate.toFixed(2)} s vs ${baselineArm} ${cpu.baseline.toFixed(2)} s is worse`);
    }
    if (flood.candidate < flood.baseline) reasons.push("flood throughput is worse");
    if (idle.candidate > idle.baseline + 1) reasons.push("60 s idle CPU is more than 1 pp of a core higher");
  } else {
    if (!(cpu.candidate * 2 <= cpu.baseline)) {
      reasons.push(`main-thread CPU ${cpu.candidate.toFixed(2)} s vs ${baselineArm === "dom" ? "DOM" : baselineArm} ${cpu.baseline.toFixed(2)} s is not 2x lower`);
    }
    if (echo.candidate > echo.baseline) reasons.push("echo p95 (DSR proxy) is worse");
    if (dropped.candidate > dropped.baseline) reasons.push("dropped-frame fraction is worse");
    if (flood.candidate < flood.baseline) reasons.push("flood throughput is worse");
    if (idle.candidate > idle.baseline + 1) reasons.push("60 s idle CPU is more than 1 pp of a core higher");
  }
  return { decided: true, ships: reasons.length === 0, reasons, arms, figures, spread, caveats };
}

/**
 * Formats a `verdict()` summary into a reproducible plain-text/Markdown report
 * suitable for committing under `docs/perf-data/`.
 * @param {ReturnType<typeof verdict>} result
 * @param {{ source?: string, generatedAt?: string }} [meta]
 * @returns {string}
 */
export function formatReport(result, meta = {}) {
  const generatedAt = meta.generatedAt ?? new Date().toISOString();
  const status = !result.decided ? "UNDECIDED" : result.ships ? "SHIPS" : "REJECTED";
  /** @param {number | null} v */
  const fmt = (v) => (v === null ? "n/a" : Number(v.toFixed(4)).toString());
  const lines = [
    `# tui-redraw-bench Stage 1 Summary (${result.arms.baseline} vs ${result.arms.candidate})`,
    `generated_at: ${generatedAt}`,
    ...(meta.source ? [`source: ${meta.source}`] : []),
    `baseline_arm: ${result.arms.baseline}`,
    `candidate_arm: ${result.arms.candidate}`,
    `verdict: ${status} (decided=${result.decided}, ships=${result.ships})`,
    "",
    "## Reasons",
    ...(result.reasons.length ? result.reasons.map((r) => `- ${r}`) : ["- none (all criteria met)"]),
    "",
    "## Spread Statistics",
    "| metric | arm | n | min | p25 | median | p75 | iqr | max |",
    "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
  ];
  for (const [metric, byArm] of Object.entries(result.spread)) {
    for (const arm of [result.arms.baseline, result.arms.candidate]) {
      const s = byArm[arm];
      if (!s) continue;
      lines.push(`| ${metric} | ${arm} | ${s.n} | ${fmt(s.min)} | ${fmt(s.p25)} | ${fmt(s.median)} | ${fmt(s.p75)} | ${fmt(s.iqr)} | ${fmt(s.max)} |`);
    }
  }
  lines.push("", "## Caveats", ...result.caveats.map((c) => `- ${c}`), "");
  return lines.join("\n");
}

async function main() {
  const args = parseArgs(process.argv.slice(2));
  if (args.summarize) {
    /** @type {BenchRecord[]} */
    const records = readFileSync(args.summarize, "utf8").split("\n").filter(Boolean).map((line) => JSON.parse(line));
    const result = verdict(records, {
      baselineArm: args.baselineArm,
      candidateArm: args.candidateArm,
    });
    console.log(JSON.stringify(result, null, 2));
    if (args.writeReport) {
      mkdirSync(dirname(args.writeReport), { recursive: true });
      const content = args.writeReport.endsWith(".json")
        ? `${JSON.stringify(result, null, 2)}\n`
        : formatReport(result, { source: args.summarize });
      writeFileSync(args.writeReport, content, "utf8");
    }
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
