#!/usr/bin/env node
/**
 * Stage 1 terminal benchmark harness (xterm.js `dom`/`webgl` and native `gpui`).
 * Run INSIDE a GitPulse terminal session so every byte takes the production
 * path: real PTY -> reader -> per-session output path -> renderer -> paint -> ack.
 *
 *   node scripts/tui-redraw-bench.mjs --mode redraw --arm webgl --transparency true \
 *        --target-pid <pid[,pid...]> --out tmp/tui-bench.jsonl [--seconds 30] [--hz 60]
 *   node scripts/tui-redraw-bench.mjs --mode redraw --arm gpui \
 *        --target-pid <pid> --out tmp/tui-bench.jsonl [--seconds 30] [--hz 60]
 *   node scripts/tui-redraw-bench.mjs --mode replay --arm gpui --transcript <path> \
 *        --target-pid <pid> --out tmp/tui-bench.jsonl [--chunk-bytes 4096]
 *   node scripts/tui-redraw-bench.mjs --mode flood  ... [--mib 100]
 *   node scripts/tui-redraw-bench.mjs --mode idle   ... [--seconds 60]
 *   node scripts/tui-redraw-bench.mjs --summarize tmp/tui-bench.jsonl \
 *        [--baseline-arm dom] [--candidate-arm webgl] \
 *        [--write-report docs/perf-data/stage1-report]
 *
 * Modes, one JSON line appended to `--out` per run (stdout is the screen):
 *
 * - `redraw`: the alternate screen, every cell rewritten (`--hz` frames a
 *   second for `--seconds`), as an agent CLI repaints. A frame the PTY would
 *   not take (backpressure) is skipped and counted, never queued.
 * - `replay`: replays a captured `waylode-ptyd` agent transcript (`--transcript`)
 *   in chunks with interleaved DSR probes and OSC 7700 frame-probe markers.
 * - `flood`: `--mib` MiB of coloured lines as fast as the PTY takes them.
 *   GitPulse holds the PTY until painted output is acknowledged, so the rate
 *   is end to end; it is timed until the terminal answers a DSR sent after
 *   the last byte, i.e. until everything before it was parsed.
 * - `idle`: nothing written for `--seconds`; the cursor still blinks.
 *
 * Process sampling (`--target-pid <pid[,pid...]>`, alias `--webcontent-pid`):
 * xterm.js runs across multiple processes (Tauri + WebContent + GPU helper),
 * so comma-separated PIDs are summed for CPU and memory; GPUI targets its
 * single process.
 *
 * - CPU: macOS uses `ps -M -p <pid>` (first thread as main thread, all threads
 *   summed for process total); Linux reads `/proc/<pid>/stat` and
 *   `/proc/<pid>/task/<tid>/stat` (tid === pid as main thread).
 * - Memory: RSS is sampled before, at 1 Hz during (recording peak), and after
 *   each run (`ps -o rss=` on macOS, `/proc/<pid>/status` `VmRSS`/`VmHWM` on
 *   Linux). On macOS, `footprint -v -p <pid>` is also parsed via
 *   `scripts/footprint-summary.mjs` `parseFootprint()` for `phys_footprint`
 *   and `phys_footprint_peak`.
 *
 * Input latency proxy (DSR): `redraw`, `replay`, and `flood` send a DSR
 * (`ESC [6n`) every 250 ms and time the terminal's cursor-position reply
 * (`ESC [row;colR`): the parse-and-echo round trip on the same main thread a
 * keystroke echo waits for. DSR is a PROXY for keystroke-echo p95 — it does
 * not include OS keydown dispatch or final compositor paint — and reports
 * label it explicitly as a parse-and-echo proxy.
 *
 * Renderer-neutral OSC 7700 frame-probe contract:
 * `redraw` and `replay` measure frame pacing through OSC 7700, implemented in
 * xterm.js by `src/lib/diagnostics/frameProbe.ts` (rAF intervals) and in GPUI
 * by its native frame callback responding to the exact same wire sequence:
 *
 *   Request start:  ESC ] 7700 ; frames-start [; period=<ms>] BEL
 *   Request stop:   ESC ] 7700 ; frames-stop BEL
 *   Reply:          ESC ] 7700 ; frames ; n=<intervals> ; dropped=<n> ;
 *                     fraction=<f> ; period=<ms> ; p50=<ms> ; p95=<ms> ;
 *                     ms=<recorded> BEL
 *
 * Before the CPU window starts, 2 s of idle frames calibrate the renderer's
 * own frame period (`p50`). The active run is then probed against that period,
 * recording `dropped_frame_fraction` (frames > 1.5x period) and `frame_p95_ms`.
 * A terminal that does not answer OSC 7700 omits them, and `--summarize` fails
 * closed (`decided: false`, exit code 2).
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
export const REQUIRED_MODES = Object.freeze(["redraw", "flood", "idle"]);
/** The win rule's N, per arm and mode. */
export const MIN_RUNS = 7;
export const SPREAD_METRICS = Object.freeze([
  "frame_p95_ms",
  "dropped_frame_fraction",
  "dsr_p95_ms",
  "rss_mib_peak",
  "phys_footprint_mib_peak",
  "redraw_main_cpu_s",
  "flood_mb_per_s",
  "idle_main_cpu_pct",
]);

const DSR = "\u001b[6n";
const DSR_EVERY_MS = 250;
const DSR_DRAIN_MS = 10_000;
/** The terminal's frame probe; must match `FRAME_PROBE_OSC` in frameProbe.ts. */
const FRAME_OSC = 7700;
const FRAME_CALIBRATE_MS = 2_000;
const FRAME_REPLY_MS = 5_000;
const RSS_POLL_MS = 1_000;
const DEFAULT_CHUNK_BYTES = 4096;
const BYTES_PER_MIB = 1024 * 1024;
const KIB_PER_MIB = 1024;

/**
 * One run, as appended to the results file.
 * @typedef {{
 *   at: string,
 *   mode: string,
 *   arm: string,
 *   transparency?: boolean | null,
 *   platform?: string,
 *   target_pids?: number[],
 *   webcontent_pid?: number,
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
 *   vm_hwm_mib?: number | null,
 *   phys_footprint_mib?: number | null,
 *   phys_footprint_mib_peak?: number | null,
 *   [key: string]: unknown,
 * }} BenchRecord
 */

/** What one mode measured, before the CPU/memory sample and host load are added. */
/** @typedef {{ wall_s: number, dsr?: number[], dsr_lost?: number, [key: string]: unknown }} ModeResult */

/** @typedef {{ main: number, total: number, threads: number }} CpuSnapshot */

/**
 * Spread summary for a metric across repeated runs.
 * @typedef {{
 *   n: number,
 *   min: number | null,
 *   p25: number | null,
 *   median: number | null,
 *   p75: number | null,
 *   iqr: number | null,
 *   p95: number | null,
 *   max: number | null,
 * }} SpreadStats
 */

/** @typedef {Record<string, number | null>} Pair */

/**
 * @typedef {{
 *   baselineArm?: string,
 *   candidateArm?: string,
 *   stage1?: boolean,
 *   requireFootprint?: boolean,
 * }} VerdictOptions
 */

/**
 * @typedef {{
 *   baseline_arm: string,
 *   candidate_arm: string,
 *   decided: boolean,
 *   ships: boolean | null,
 *   reasons: string[],
 *   figures: Record<string, Pair>,
 *   spread: Record<string, Record<string, SpreadStats>>,
 *   notes: { dsr: string, frame_probe: string },
 * }} VerdictResult
 */

/** @type {number | null} */
let cachedClkTck = null;

/** Reads Linux `CLK_TCK` (ticks per second) once, falling back to 100. */
function getClkTck() {
  if (cachedClkTck !== null) return cachedClkTck;
  try {
    const raw = execFileSync("getconf", ["CLK_TCK"], { encoding: "utf8" }).trim();
    const parsed = Number(raw);
    cachedClkTck = Number.isFinite(parsed) && parsed > 0 ? parsed : 100;
  } catch {
    cachedClkTck = 100;
  }
  return cachedClkTck;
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
 * @returns {CpuSnapshot | null}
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
 * Parses a Linux `/proc/<pid>/stat` or `/proc/<pid>/task/<tid>/stat` line.
 * Handles spaces and parentheses inside `(comm)` by slicing after the last `)`.
 * Fields after `)`: 0=state, ..., 11=utime, 12=stime (in clock ticks).
 * @param {string} text
 * @param {number} [clkTck]
 * @returns {{ pid: number, utimeTicks: number, stimeTicks: number, cpuSeconds: number } | null}
 */
export function parseProcStat(text, clkTck = 100) {
  if (!Number.isFinite(clkTck) || clkTck <= 0) return null;
  const trimmed = text.trim();
  const open = trimmed.indexOf("(");
  const close = trimmed.lastIndexOf(")");
  if (open <= 0 || close <= open) return null;
  const pid = Number(trimmed.slice(0, open).trim());
  if (!Number.isInteger(pid) || pid <= 0) return null;
  const rest = trimmed.slice(close + 1).trim().split(/\s+/);
  if (rest.length < 13) return null;
  const utimeTicks = Number(rest[11]);
  const stimeTicks = Number(rest[12]);
  if (!Number.isFinite(utimeTicks) || !Number.isFinite(stimeTicks) || utimeTicks < 0 || stimeTicks < 0) return null;
  return {
    pid,
    utimeTicks,
    stimeTicks,
    cpuSeconds: (utimeTicks + stimeTicks) / clkTck,
  };
}

/**
 * Combines Linux `/proc/<pid>/stat` and `/proc/<pid>/task/<tid>/stat` lines
 * into `{ main, total, threads }`. The thread whose tid equals `pid` is the
 * main thread; falls back to the first task or process stat if unavailable.
 * @param {number} pid
 * @param {string | null} processStatText
 * @param {string[]} taskStatTexts
 * @param {number} [clkTck]
 * @returns {CpuSnapshot | null}
 */
export function parseLinuxCpu(pid, processStatText, taskStatTexts, clkTck = 100) {
  const tasks = taskStatTexts
    .map((text) => parseProcStat(text, clkTck))
    .filter((entry) => entry !== null);
  const proc = processStatText ? parseProcStat(processStatText, clkTck) : null;
  if (tasks.length) {
    const mainTask = tasks.find((entry) => entry.pid === pid) ?? tasks[0];
    const total = tasks.reduce((sum, entry) => sum + entry.cpuSeconds, 0);
    return { main: mainTask.cpuSeconds, total, threads: tasks.length };
  }
  if (proc) {
    return { main: proc.cpuSeconds, total: proc.cpuSeconds, threads: 1 };
  }
  return null;
}

/**
 * Sums CPU snapshots across multiple target PIDs (e.g. Tauri + WebContent +
 * GPU helper for xterm.js).
 * @param {CpuSnapshot[]} snapshots
 * @returns {CpuSnapshot | null}
 */
export function sumCpuSnapshots(snapshots) {
  if (!snapshots.length) return null;
  let main = 0;
  let total = 0;
  let threads = 0;
  for (const snap of snapshots) {
    main += snap.main;
    total += snap.total;
    threads += snap.threads;
  }
  return { main, total, threads };
}

/**
 * Parses `ps -o rss=` output (KiB, one or more lines). Returns summed KiB or
 * null when no numeric rows are present.
 * @param {string} text
 * @returns {number | null}
 */
export function parsePsRssKib(text) {
  let sum = 0;
  let count = 0;
  for (const line of text.split("\n")) {
    const trimmed = line.trim();
    if (!trimmed) continue;
    if (!/^\d+$/.test(trimmed)) continue;
    sum += Number(trimmed);
    count += 1;
  }
  return count > 0 ? sum : null;
}

/**
 * Parses Linux `/proc/<pid>/status` for `VmRSS` and `VmHWM` (in KiB).
 * Missing fields are `null`, never zero.
 * @param {string} text
 * @returns {{ rssKib: number | null, hwmKib: number | null }}
 */
export function parseProcStatusMemory(text) {
  const rss = /^VmRSS:\s*(\d+)\s*kB\b/m.exec(text);
  const hwm = /^VmHWM:\s*(\d+)\s*kB\b/m.exec(text);
  return {
    rssKib: rss ? Number(rss[1]) : null,
    hwmKib: hwm ? Number(hwm[1]) : null,
  };
}

/**
 * Parses and sums macOS `footprint -v` outputs across one or more target PIDs
 * via `scripts/footprint-summary.mjs` `parseFootprint()`. Fails closed (`null`)
 * for a metric if any report is missing that field.
 * @param {string[]} reports
 * @returns {{ physFootprintMib: number | null, physFootprintPeakMib: number | null }}
 */
export function sumFootprints(reports) {
  if (!reports.length) return { physFootprintMib: null, physFootprintPeakMib: null };
  let physBytes = 0;
  let peakBytes = 0;
  let physValid = true;
  let peakValid = true;
  for (const report of reports) {
    const parsed = parseFootprint(report);
    if (parsed.physFootprintBytes === null) physValid = false;
    else physBytes += parsed.physFootprintBytes;
    if (parsed.physFootprintPeakBytes === null) peakValid = false;
    else peakBytes += parsed.physFootprintPeakBytes;
  }
  return {
    physFootprintMib: physValid ? physBytes / BYTES_PER_MIB : null,
    physFootprintPeakMib: peakValid ? peakBytes / BYTES_PER_MIB : null,
  };
}

/**
 * Parses `--target-pid <pid[,pid...]>` into a deduplicated list of integer PIDs > 1.
 * @param {string | undefined} raw
 * @returns {number[]}
 */
export function parseTargetPids(raw) {
  if (!raw || !raw.trim()) {
    throw new Error("--target-pid <pid[,pid...]> (or --webcontent-pid) must be one or more process ids > 1");
  }
  const parts = raw.split(",");
  /** @type {number[]} */
  const pids = [];
  const seen = new Set();
  for (const part of parts) {
    const trimmed = part.trim();
    if (!/^\d+$/.test(trimmed)) {
      throw new Error(`invalid target PID "${trimmed}" in "${raw}"`);
    }
    const pid = Number(trimmed);
    if (!Number.isInteger(pid) || pid <= 1) {
      throw new Error(`target PID must be an integer > 1, got ${trimmed}`);
    }
    if (!seen.has(pid)) {
      seen.add(pid);
      pids.push(pid);
    }
  }
  return pids;
}

/**
 * Reads CPU snapshot for a single PID on macOS or Linux.
 * @param {number} pid
 * @returns {CpuSnapshot}
 */
function readSingleProcessCpu(pid) {
  if (process.platform === "darwin") {
    const parsed = parseThreads(execFileSync("ps", ["-M", "-p", String(pid)], { encoding: "utf8" }));
    if (!parsed) throw new Error(`ps -M -p ${pid} listed no threads`);
    return parsed;
  }
  if (process.platform === "linux") {
    const procStat = readFileSync(`/proc/${pid}/stat`, "utf8");
    /** @type {string[]} */
    const taskStats = [];
    try {
      const tids = readdirSync(`/proc/${pid}/task`);
      for (const tid of tids) {
        try {
          taskStats.push(readFileSync(`/proc/${pid}/task/${tid}/stat`, "utf8"));
        } catch {
          // Thread may exit between readdir and readFile.
        }
      }
    } catch {
      // Fall back to process stat when /proc/<pid>/task is unreadable.
    }
    const parsed = parseLinuxCpu(pid, procStat, taskStats, getClkTck());
    if (!parsed) throw new Error(`failed to parse /proc/${pid}/stat`);
    return parsed;
  }
  throw new Error(`unsupported platform for CPU sampling: ${process.platform}`);
}

/**
 * Reads summed CPU snapshot across all target PIDs.
 * @param {number[]} pids
 * @returns {CpuSnapshot}
 */
function readTargetCpu(pids) {
  const snapshots = pids.map((pid) => readSingleProcessCpu(pid));
  const summed = sumCpuSnapshots(snapshots);
  if (!summed) throw new Error("no target PIDs to sample");
  return summed;
}

/**
 * Samples summed RSS (and Linux VmHWM when available) across all target PIDs.
 * @param {number[]} pids
 * @returns {{ rssMib: number | null, vmHwmMib: number | null }}
 */
function readTargetMemory(pids) {
  if (process.platform === "darwin") {
    let totalKib = 0;
    for (const pid of pids) {
      try {
        const kib = parsePsRssKib(execFileSync("ps", ["-o", "rss=", "-p", String(pid)], { encoding: "utf8" }));
        if (kib === null) return { rssMib: null, vmHwmMib: null };
        totalKib += kib;
      } catch {
        return { rssMib: null, vmHwmMib: null };
      }
    }
    return { rssMib: totalKib / KIB_PER_MIB, vmHwmMib: null };
  }
  if (process.platform === "linux") {
    let totalRssKib = 0;
    let totalHwmKib = 0;
    let hwmValid = true;
    for (const pid of pids) {
      try {
        const mem = parseProcStatusMemory(readFileSync(`/proc/${pid}/status`, "utf8"));
        if (mem.rssKib === null) return { rssMib: null, vmHwmMib: null };
        totalRssKib += mem.rssKib;
        if (mem.hwmKib === null) hwmValid = false;
        else totalHwmKib += mem.hwmKib;
      } catch {
        return { rssMib: null, vmHwmMib: null };
      }
    }
    return {
      rssMib: totalRssKib / KIB_PER_MIB,
      vmHwmMib: hwmValid ? totalHwmKib / KIB_PER_MIB : null,
    };
  }
  return { rssMib: null, vmHwmMib: null };
}

/**
 * Reads macOS `footprint -v -p <pid>` for each target PID and sums them.
 * Returns nulls on non-macOS or if `footprint` fails / lacks permission.
 * @param {number[]} pids
 * @returns {{ physFootprintMib: number | null, physFootprintPeakMib: number | null }}
 */
function readTargetFootprint(pids) {
  if (process.platform !== "darwin") {
    return { physFootprintMib: null, physFootprintPeakMib: null };
  }
  /** @type {string[]} */
  const reports = [];
  for (const pid of pids) {
    try {
      reports.push(execFileSync("footprint", ["-v", "-p", String(pid)], { encoding: "utf8" }));
    } catch {
      return { physFootprintMib: null, physFootprintPeakMib: null };
    }
  }
  return sumFootprints(reports);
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

/**
 * Linear-interpolated percentile (Type 7) over an ascending sorted array.
 * @param {number[]} sorted @param {number} p @returns {number | null}
 */
export function percentile(sorted, p) {
  if (!sorted.length) return null;
  if (sorted.length === 1) return sorted[0];
  const clamped = Math.max(0, Math.min(1, p));
  const idx = clamped * (sorted.length - 1);
  const lo = Math.floor(idx);
  const hi = Math.ceil(idx);
  if (lo === hi) return sorted[lo];
  return sorted[lo] + (idx - lo) * (sorted[hi] - sorted[lo]);
}

/**
 * Finite numbers out of `values`.
 * @param {unknown[]} values @returns {number[]}
 */
const finite = (values) => values.filter((value) => typeof value === "number" && Number.isFinite(value)).map(Number);

/**
 * Computes repeated-run spread statistics: `n`, `min`, `p25`, `median`, `p75`,
 * `iqr`, `p95`, and `max`.
 * @param {unknown[]} values
 * @returns {SpreadStats}
 */
export function spreadStats(values) {
  const sorted = finite(values).sort((a, b) => a - b);
  if (!sorted.length) {
    return { n: 0, min: null, p25: null, median: null, p75: null, iqr: null, p95: null, max: null };
  }
  const p25 = percentile(sorted, 0.25);
  const median = percentile(sorted, 0.5);
  const p75 = percentile(sorted, 0.75);
  const p95 = percentile(sorted, 0.95);
  return {
    n: sorted.length,
    min: sorted[0],
    p25,
    median,
    p75,
    iqr: p75 !== null && p25 !== null ? p75 - p25 : null,
    p95,
    max: sorted[sorted.length - 1],
  };
}

/**
 * Splits a Buffer into chunks of at most `chunkBytes` bytes.
 * @param {Buffer} buffer
 * @param {number} [chunkBytes]
 * @returns {Buffer[]}
 */
export function chunkBuffer(buffer, chunkBytes = DEFAULT_CHUNK_BYTES) {
  if (!Number.isInteger(chunkBytes) || chunkBytes <= 0) {
    throw new Error(`--chunk-bytes must be a positive integer, got ${chunkBytes}`);
  }
  /** @type {Buffer[]} */
  const chunks = [];
  for (let offset = 0; offset < buffer.length; offset += chunkBytes) {
    chunks.push(buffer.subarray(offset, Math.min(buffer.length, offset + chunkBytes)));
  }
  return chunks;
}

/** @param {string[]} argv @returns {Record<string, string>} */
export function parseArgs(argv) {
  /** @type {Record<string, string>} */
  const args = { hz: "60", mib: "100", chunkBytes: String(DEFAULT_CHUNK_BYTES) };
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
 * Validates measure-mode CLI arguments without requiring a live TTY.
 * @param {Record<string, string>} args
 * @returns {{ mode: string, arm: string, transparency: boolean | null, pids: number[], out: string, transcript: string | null, chunkBytes: number }}
 */
export function validateMeasureArgs(args) {
  if (!MODES.includes(args.mode)) throw new Error(`--mode must be one of ${MODES.join(", ")}`);
  if (!ARMS.includes(args.arm)) throw new Error(`--arm must be one of ${ARMS.join(", ")}`);
  /** @type {boolean | null} */
  let transparency = null;
  if (args.arm === "gpui") {
    if (args.transparency !== undefined) {
      if (!["true", "false"].includes(args.transparency)) {
        throw new Error("--transparency must be true or false when provided for gpui");
      }
      transparency = args.transparency === "true";
    }
  } else {
    if (!["true", "false"].includes(args.transparency)) {
      throw new Error("--transparency must be true or false (the build's allowTransparency)");
    }
    transparency = args.transparency === "true";
  }
  if (args.targetPid && args.webcontentPid && args.targetPid !== args.webcontentPid) {
    throw new Error("pass either --target-pid or --webcontent-pid (or identical values), not conflicting PIDs");
  }
  const pids = parseTargetPids(args.targetPid ?? args.webcontentPid);
  if (!args.out) throw new Error("--out <file.jsonl> is required; stdout is the screen under test");
  const transcript = args.mode === "replay" ? (args.transcript ?? null) : null;
  if (args.mode === "replay" && !transcript) {
    throw new Error("--transcript <path> is required when --mode replay is used");
  }
  const chunkBytes = Number(args.chunkBytes ?? DEFAULT_CHUNK_BYTES);
  if (!Number.isInteger(chunkBytes) || chunkBytes <= 0) {
    throw new Error(`--chunk-bytes must be a positive integer, got ${args.chunkBytes}`);
  }
  return { mode: args.mode, arm: args.arm, transparency, pids, out: args.out, transcript, chunkBytes };
}

/**
 * Minimal stream interfaces so probe & replay helpers can be unit-tested with mock TTYs.
 * @typedef {{ on(event: "data", listener: (chunk: Buffer) => void): unknown, off(event: "data", listener: (chunk: Buffer) => void): unknown }} ProbeInput
 * @typedef {{ write(chunk: string | Uint8Array): boolean, once(event: "drain", listener: () => void): unknown }} ProbeOutput
 */

/**
 * Sends a DSR every 250 ms and times each reply; replies arrive in order.
 * @param {ProbeInput} stdin @param {ProbeOutput} stdout
 * @param {{ intervalMs?: number, drainMs?: number }} [opts]
 */
function dsrProbe(stdin, stdout, opts = {}) {
  const intervalMs = opts.intervalMs ?? DSR_EVERY_MS;
  const drainMs = opts.drainMs ?? DSR_DRAIN_MS;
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
  const timer = setInterval(send, intervalMs);
  return {
    samples,
    /** Stops probing, sends one last DSR, and resolves once every reply is in. */
    async drain() {
      clearInterval(timer);
      send();
      const deadline = performance.now() + drainMs;
      while (pending.length && performance.now() < deadline) await new Promise((resolve) => setTimeout(resolve, 5));
      stdin.off("data", onData);
      return pending.length;
    },
  };
}

/**
 * Drives the terminal's frame probe. `stop` resolves with its answer, or null
 * when none arrives in time (a terminal without the probe).
 * @param {ProbeInput} stdin @param {ProbeOutput} stdout
 * @param {{ replyMs?: number }} [opts]
 */
function frameProbe(stdin, stdout, opts = {}) {
  const replyMs = opts.replyMs ?? FRAME_REPLY_MS;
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
      const deadline = performance.now() + replyMs;
      while (replies.length === before && performance.now() < deadline) await new Promise((resolve) => setTimeout(resolve, 5));
      return replies.length > before ? replies[replies.length - 1] : null;
    },
    close() { stdin.off("data", onData); },
  };
}

/**
 * The page's rAF period while nothing is drawn: the median of 2 s of idle
 * frames. Null when the terminal has no probe or ran no frames.
 * @param {ProbeInput} stdin @param {ProbeOutput} stdout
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
 * Replays a captured `waylode-ptyd` agent transcript with interleaved DSR
 * probes and OSC 7700 frame-probe markers.
 * @param {Buffer} data
 * @param {ProbeInput} stdin
 * @param {ProbeOutput} stdout
 * @param {number | null} periodMs
 * @param {{ chunkBytes?: number, intervalMs?: number, dsrIntervalMs?: number, dsrDrainMs?: number, frameReplyMs?: number }} [opts]
 * @returns {Promise<ModeResult>}
 */
export async function runReplay(data, stdin, stdout, periodMs, opts = {}) {
  if (!data.length) throw new Error("transcript file is empty");
  const chunkBytes = opts.chunkBytes ?? DEFAULT_CHUNK_BYTES;
  const intervalMs = opts.intervalMs ?? 0;
  const chunks = chunkBuffer(data, chunkBytes);
  const frames = periodMs === null ? null : frameProbe(stdin, stdout, { replyMs: opts.frameReplyMs });
  frames?.start(periodMs ?? undefined);
  const probe = dsrProbe(stdin, stdout, { intervalMs: opts.dsrIntervalMs, drainMs: opts.dsrDrainMs });
  const start = performance.now();
  for (const chunk of chunks) {
    if (!stdout.write(chunk)) {
      await new Promise((resolve) => stdout.once("drain", () => resolve(undefined)));
    }
    if (intervalMs > 0) {
      await new Promise((resolve) => setTimeout(resolve, intervalMs));
    }
  }
  const lost = await probe.drain();
  const wall = Math.max(1e-6, (performance.now() - start) / 1000);
  const paced = await frames?.stop();
  frames?.close();
  /** @type {ModeResult} */
  const result = {
    wall_s: wall,
    bytes: data.length,
    chunks_written: chunks.length,
    mb_per_s: data.length / BYTES_PER_MIB / wall,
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

/**
 * @param {Record<string, string>} args @param {NodeJS.ReadStream} stdin @param {NodeJS.WriteStream} stdout
 * @returns {Promise<ModeResult>}
 */
async function runFlood(args, stdin, stdout) {
  const target = Number(args.mib) * BYTES_PER_MIB;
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
  return { wall_s: wall, bytes, mb_per_s: bytes / BYTES_PER_MIB / wall, dsr: probe.samples, dsr_lost: lost };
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
  if (process.platform !== "darwin" && process.platform !== "linux") {
    throw new Error(`CPU and RSS sampling are supported on macOS and Linux only (got ${process.platform})`);
  }
  const validated = validateMeasureArgs(args);
  const transcriptData = validated.transcript ? readFileSync(validated.transcript) : null;
  const { stdin, stdout } = process;
  if (!stdin.isTTY || !stdout.isTTY) throw new Error("run this inside a GitPulse terminal session, not through a pipe");
  stdin.setRawMode(true);
  stdin.resume();
  // Outside the CPU window: idle frames are not part of the active run's cost.
  const periodMs = validated.mode === "redraw" || validated.mode === "replay"
    ? await calibrateFrames(stdin, stdout)
    : null;
  const load = loadavg()[0];
  const before = readTargetCpu(validated.pids);
  const memBefore = readTargetMemory(validated.pids);
  /** @type {number | null} */
  let rssPeakMib = memBefore.rssMib;
  const rssSampler = setInterval(() => {
    const sample = readTargetMemory(validated.pids);
    if (sample.rssMib !== null) {
      rssPeakMib = rssPeakMib === null ? sample.rssMib : Math.max(rssPeakMib, sample.rssMib);
    }
  }, RSS_POLL_MS);
  /** @type {ModeResult} */
  let result;
  try {
    if (validated.mode === "redraw") {
      result = await runRedraw(args, stdin, stdout, periodMs);
    } else if (validated.mode === "replay") {
      const intervalMs = args.replayIntervalMs ? Number(args.replayIntervalMs) : 0;
      result = await runReplay(
        /** @type {Buffer} */ (transcriptData),
        stdin,
        stdout,
        periodMs,
        { chunkBytes: validated.chunkBytes, intervalMs },
      );
    } else if (validated.mode === "flood") {
      result = await runFlood(args, stdin, stdout);
    } else {
      result = await runIdle(args, stdout);
    }
  } finally {
    clearInterval(rssSampler);
    stdin.setRawMode(false);
    stdin.pause();
  }
  const after = readTargetCpu(validated.pids);
  const memAfter = readTargetMemory(validated.pids);
  if (memAfter.rssMib !== null) {
    rssPeakMib = rssPeakMib === null ? memAfter.rssMib : Math.max(rssPeakMib, memAfter.rssMib);
  }
  const footprint = readTargetFootprint(validated.pids);
  const { dsr, ...rest } = result;
  const sorted = [...(dsr ?? [])].sort((a, b) => a - b);
  const record = {
    at: new Date().toISOString(),
    mode: validated.mode,
    arm: validated.arm,
    transparency: validated.transparency,
    platform: process.platform,
    target_pids: validated.pids,
    webcontent_pid: validated.pids[0],
    main_thread_cpu_s: after.main - before.main,
    process_cpu_s: after.total - before.total,
    rss_mib_before: memBefore.rssMib,
    rss_mib_peak: rssPeakMib,
    rss_mib_after: memAfter.rssMib,
    ...(memAfter.vmHwmMib !== null ? { vm_hwm_mib: memAfter.vmHwmMib } : {}),
    ...(footprint.physFootprintMib !== null ? { phys_footprint_mib: footprint.physFootprintMib } : {}),
    ...(footprint.physFootprintPeakMib !== null ? { phys_footprint_mib_peak: footprint.physFootprintPeakMib } : {}),
    ...(validated.transcript ? { transcript: validated.transcript } : {}),
    ...rest,
    dsr_n: sorted.length,
    dsr_p50_ms: quantile(sorted, 0.5),
    dsr_p95_ms: quantile(sorted, 0.95),
    host: { load_start: load, load_end: loadavg()[0], cpus: cpus().length },
  };
  appendFileSync(validated.out, `${JSON.stringify(record)}\n`);
  stdout.write(`\r\n${validated.mode}/${validated.arm}: main thread ${record.main_thread_cpu_s.toFixed(2)} CPU-s over ${result.wall_s.toFixed(1)} s — appended to ${validated.out}\r\n`);
}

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

const REPORT_NOTES = Object.freeze({
  dsr: "DSR (ESC [6n]) measures main-thread VT parse-and-echo round-trip latency; it is a proxy for keystroke-echo p95 and excludes keydown dispatch and final compositor paint.",
  frame_probe: "OSC 7700 is a renderer-neutral frame-timing contract (rAF intervals in xterm.js, native frame pacing in GPUI).",
});

/**
 * Pairwise win rule and spread summary over a results file. Fails closed:
 * anything missing or invalid is a named reason the verdict is "undecided",
 * never a pass. Defaults to `dom` vs `webgl` for backward compatibility.
 * @param {BenchRecord[]} records
 * @param {VerdictOptions} [options]
 * @returns {VerdictResult}
 */
export function verdict(records, options = {}) {
  const baselineArm = options.baselineArm ?? "dom";
  const candidateArm = options.candidateArm ?? "webgl";
  const comparedArms = [baselineArm, candidateArm];
  const isStage1 = options.stage1 ?? (baselineArm === "gpui" || candidateArm === "gpui");

  /** @type {string[]} */
  const missing = [];
  if (!ARMS.includes(baselineArm)) missing.push(`unknown baseline arm: ${baselineArm}`);
  if (!ARMS.includes(candidateArm)) missing.push(`unknown candidate arm: ${candidateArm}`);
  if (baselineArm === candidateArm) missing.push(`baseline and candidate arms must differ (both "${baselineArm}")`);

  const scoped = records.filter((record) => record.arm === baselineArm || record.arm === candidateArm);
  const valid = scoped.filter((record) => !record.dsr_lost && (record.mode === "idle" || (record.dsr_n ?? 0) > 0));
  if (valid.length !== scoped.length) missing.push(`${scoped.length - valid.length} run(s) lost a DSR reply and were dropped`);

  /** @param {string} mode @param {string} arm */
  const pick = (mode, arm) => valid.filter((record) => record.mode === mode && record.arm === arm);

  for (const mode of REQUIRED_MODES) {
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

  // Enforce consistent allowTransparency across records that carry it (gpui may omit it).
  const transparencies = new Set(
    valid
      .map((record) => record.transparency)
      .filter((value) => typeof value === "boolean"),
  );
  if (transparencies.size > 1) missing.push("the arms ran with different allowTransparency settings");

  /**
   * @param {string} mode
   * @param {(record: BenchRecord) => unknown} read
   * @param {(values: unknown[]) => number | null} best
   * @returns {Pair}
   */
  const pair = (mode, read, best) => ({
    [baselineArm]: best(pick(mode, baselineArm).map(read)),
    [candidateArm]: best(pick(mode, candidateArm).map(read)),
  });

  /**
   * @param {string} mode
   * @param {(record: BenchRecord) => unknown} read
   * @returns {Record<string, SpreadStats>}
   */
  const spreadPair = (mode, read) => ({
    [baselineArm]: spreadStats(pick(mode, baselineArm).map(read)),
    [candidateArm]: spreadStats(pick(mode, candidateArm).map(read)),
  });

  /** @param {BenchRecord} record */
  const idlePct = (record) => (record.wall_s > 0 ? (100 * record.main_thread_cpu_s) / record.wall_s : null);

  const figures = {
    redraw_main_cpu_s: pair("redraw", (record) => record.main_thread_cpu_s, minOf),
    redraw_dsr_p95_ms_proxy_for_echo: pair("redraw", (record) => record.dsr_p95_ms, minOf),
    dropped_frame_fraction: pair("redraw", (record) => record.dropped_frame_fraction, minOf),
    flood_mb_per_s_best: pair("flood", (record) => record.mb_per_s, maxOf),
    idle_main_cpu_pct_of_core: pair("idle", idlePct, minOf),
  };

  /** @type {Record<string, Record<string, SpreadStats>>} */
  const spread = {
    frame_p95_ms: spreadPair("redraw", (record) => record.frame_p95_ms),
    dropped_frame_fraction: spreadPair("redraw", (record) => record.dropped_frame_fraction),
    dsr_p95_ms: spreadPair("redraw", (record) => record.dsr_p95_ms),
    rss_mib_peak: spreadPair("redraw", (record) => record.rss_mib_peak),
    phys_footprint_mib_peak: spreadPair("redraw", (record) => record.phys_footprint_mib_peak),
    redraw_main_cpu_s: spreadPair("redraw", (record) => record.main_thread_cpu_s),
    flood_mb_per_s: spreadPair("flood", (record) => record.mb_per_s),
    idle_main_cpu_pct: spreadPair("idle", idlePct),
  };

  for (const [name, pairValues] of Object.entries(figures)) {
    const baseVal = pairValues[baselineArm];
    const candVal = pairValues[candidateArm];
    if (baseVal !== null && candVal !== null) continue;
    if (name === "dropped_frame_fraction") {
      missing.push("dropped-frame fraction not measured (the terminal did not answer the OSC 7700 frame probe)");
    } else {
      const missingArms = comparedArms.filter((arm) => pairValues[arm] === null);
      missing.push(`${name}: no figure for ${missingArms.join(", ")}`);
    }
  }

  if (isStage1) {
    for (const metric of ["frame_p95_ms", "rss_mib_peak"]) {
      const baseMedian = spread[metric][baselineArm].median;
      const candMedian = spread[metric][candidateArm].median;
      if (baseMedian === null || candMedian === null) {
        const missingArms = comparedArms.filter((arm) => spread[metric][arm].median === null);
        missing.push(`${metric}: no figure for ${missingArms.join(", ")}`);
      }
    }
    const baseFoot = spread.phys_footprint_mib_peak[baselineArm].median;
    const candFoot = spread.phys_footprint_mib_peak[candidateArm].median;
    const darwinPresent = valid.some((record) => record.platform === "darwin");
    const asymmetricFootprint = (baseFoot === null) !== (candFoot === null);
    if ((options.requireFootprint || darwinPresent || asymmetricFootprint) && (baseFoot === null || candFoot === null)) {
      const missingArms = comparedArms.filter((arm) => spread.phys_footprint_mib_peak[arm].median === null);
      missing.push(`phys_footprint_mib_peak: no figure for ${missingArms.join(", ")}`);
    }
  }

  if (missing.length) {
    return {
      baseline_arm: baselineArm,
      candidate_arm: candidateArm,
      decided: false,
      ships: null,
      reasons: missing,
      figures,
      spread,
      notes: { ...REPORT_NOTES },
    };
  }

  /** @param {Pair} figure @returns {{ base: number, cand: number }} */
  const both = (figure) => ({ base: Number(figure[baselineArm]), cand: Number(figure[candidateArm]) });
  /** @type {string[]} */
  const reasons = [];

  if (!isStage1) {
    const cpu = both(figures.redraw_main_cpu_s);
    const echo = both(figures.redraw_dsr_p95_ms_proxy_for_echo);
    const dropped = both(figures.dropped_frame_fraction);
    const flood = both(figures.flood_mb_per_s_best);
    const idle = both(figures.idle_main_cpu_pct_of_core);
    if (!(cpu.cand * 2 <= cpu.base)) {
      reasons.push(`main-thread CPU ${cpu.cand.toFixed(2)} s vs ${baselineArm.toUpperCase()} ${cpu.base.toFixed(2)} s is not 2x lower`);
    }
    if (echo.cand > echo.base) reasons.push("echo p95 (DSR proxy) is worse");
    if (dropped.cand > dropped.base) reasons.push("dropped-frame fraction is worse");
    if (flood.cand < flood.base) reasons.push("flood throughput is worse");
    if (idle.cand > idle.base + 1) reasons.push("60 s idle CPU is more than 1 pp of a core higher");
  } else {
    /** @param {string} metric */
    const medians = (metric) => ({
      base: Number(spread[metric][baselineArm].median),
      cand: Number(spread[metric][candidateArm].median),
    });
    const cpu = medians("redraw_main_cpu_s");
    const frameP95 = medians("frame_p95_ms");
    const dropped = medians("dropped_frame_fraction");
    const echo = medians("dsr_p95_ms");
    const rss = medians("rss_mib_peak");
    const flood = medians("flood_mb_per_s");
    const idle = medians("idle_main_cpu_pct");

    if (!(cpu.cand * 2 <= cpu.base)) {
      reasons.push(`main-thread CPU median ${cpu.cand.toFixed(2)} s vs ${baselineArm} ${cpu.base.toFixed(2)} s is not 2x lower`);
    }
    if (frameP95.cand > frameP95.base) reasons.push("frame p95 (OSC 7700) is worse");
    if (dropped.cand > dropped.base) reasons.push("dropped-frame fraction is worse");
    if (echo.cand > echo.base) reasons.push("echo p95 (DSR proxy) is worse");
    if (rss.cand > rss.base) reasons.push("peak RSS is worse");
    const baseFoot = spread.phys_footprint_mib_peak[baselineArm].median;
    const candFoot = spread.phys_footprint_mib_peak[candidateArm].median;
    if (baseFoot !== null && candFoot !== null && candFoot > baseFoot) {
      reasons.push("peak physical footprint is worse");
    }
    if (flood.cand < flood.base) reasons.push("flood throughput is worse");
    if (idle.cand > idle.base + 1) reasons.push("60 s idle CPU is more than 1 pp of a core higher");
  }

  return {
    baseline_arm: baselineArm,
    candidate_arm: candidateArm,
    decided: true,
    ships: reasons.length === 0,
    reasons,
    figures,
    spread,
    notes: { ...REPORT_NOTES },
  };
}

/** @param {number | null} value */
function fmt(value) {
  return value === null ? "—" : value.toFixed(3);
}

/**
 * Formats a Markdown summary report for `docs/perf-data/`.
 * @param {VerdictResult} result
 * @param {{ generatedAt?: string, source?: string }} [meta]
 * @returns {string}
 */
export function formatMarkdownReport(result, meta = {}) {
  const generatedAt = meta.generatedAt ?? new Date().toISOString();
  const status = !result.decided ? "UNDECIDED" : result.ships ? "PASS (ships)" : "FAIL (does not ship)";
  const lines = [
    `# Stage 1 Terminal Benchmark Report (${result.baseline_arm} vs ${result.candidate_arm})`,
    "",
    `- **Generated**: ${generatedAt}`,
    ...(meta.source ? [`- **Source**: \`${meta.source}\``] : []),
    `- **Verdict**: ${status} (\`decided=${result.decided}\`, \`ships=${result.ships}\`)`,
    `- **Minimum runs**: ${MIN_RUNS} per required mode/arm (interleaved, max streak 2)`,
    "",
  ];
  if (result.reasons.length) {
    lines.push("## Gate Reasons", "");
    for (const reason of result.reasons) lines.push(`- ${reason}`);
    lines.push("");
  }
  lines.push(
    "## Spread Summary",
    "",
    "| Metric | Arm | n | min | p25 | median | p75 | IQR | p95 | max |",
    "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
  );
  const arms = [result.baseline_arm, result.candidate_arm];
  for (const metric of SPREAD_METRICS) {
    for (const arm of arms) {
      const s = result.spread[metric]?.[arm];
      if (!s) continue;
      lines.push(
        `| \`${metric}\` | \`${arm}\` | ${s.n} | ${fmt(s.min)} | ${fmt(s.p25)} | ${fmt(s.median)} | ${fmt(s.p75)} | ${fmt(s.iqr)} | ${fmt(s.p95)} | ${fmt(s.max)} |`,
      );
    }
  }
  lines.push(
    "",
    "## Methodology Notes",
    "",
    `- **DSR proxy**: ${result.notes.dsr}`,
    `- **Frame probe**: ${result.notes.frame_probe}`,
    "",
  );
  return lines.join("\n");
}

/**
 * Writes structured JSON and Markdown reports to `<path>.json` and `<path>.md`
 * (stripping an existing `.json` or `.md` suffix if provided).
 * @param {string} targetPath
 * @param {VerdictResult} result
 * @param {{ generatedAt?: string, source?: string }} [meta]
 * @returns {{ jsonPath: string, mdPath: string }}
 */
export function writeReport(targetPath, result, meta = {}) {
  const base = targetPath.replace(/\.(json|md)$/i, "");
  const jsonPath = `${base}.json`;
  const mdPath = `${base}.md`;
  const generatedAt = meta.generatedAt ?? new Date().toISOString();
  mkdirSync(dirname(jsonPath), { recursive: true });
  writeFileSync(jsonPath, `${JSON.stringify({ generated_at: generatedAt, ...(meta.source ? { source: meta.source } : {}), ...result }, null, 2)}\n`);
  writeFileSync(mdPath, formatMarkdownReport(result, { ...meta, generatedAt }));
  return { jsonPath, mdPath };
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
    if (args.writeReport) {
      writeReport(args.writeReport, result, { source: args.summarize });
    }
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
