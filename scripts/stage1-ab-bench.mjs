#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Standalone cross-platform (macOS + Linux) Stage 1 A/B benchmark runner
 * comparing release `waylode-gpui-term` against live `xterm.js` WebGL over
 * real `waylode-ptyd` (`PROTOCOL = 6`) sessions.
 *
 * Usage:
 *   node scripts/stage1-ab-bench.mjs --runs 7 [options]
 *   node scripts/stage1-ab-bench.mjs --summarize <records.jsonl|report.json> [--json-out <path>] [--md-out <path>]
 *
 * Leaves `scripts/tui-redraw-bench.mjs` intact for legacy DOM vs WebGL testing
 * and keeps all GPUI tooling strictly outside `src-tauri/`.
 */
import { execFileSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import {
  appendFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { createServer } from "node:http";
import { createConnection } from "node:net";
import { arch, cpus, loadavg, platform, tmpdir } from "node:os";
import path from "node:path";
import { performance } from "node:perf_hooks";
import { fileURLToPath, pathToFileURL } from "node:url";

/** @type {readonly ("gpui" | "rust-wasm" | "xterm-webgl")[]} */
export const ARMS = Object.freeze(["gpui", "rust-wasm", "xterm-webgl"]);
export const PRIMARY_BASELINE_ARM = "rust-wasm";
export const REFERENCE_ARMS = Object.freeze(["xterm-webgl"]);
/** @type {readonly ("redraw" | "flood" | "idle")[]} */
export const MODES = Object.freeze(["redraw", "flood", "idle"]);
export const MIN_RUNS = 7;
export const PTYD_PROTOCOL = 6;
export const PTYD_SOCKET_NAME = `ptyd-v${PTYD_PROTOCOL}.sock`;
export const FRAME_PROBE_OSC = 7700;

const MAX_HEADER_BYTES = 512 * 1024;
const MAX_PAYLOAD_BYTES = 64 * 1024;
const DSR = "\u001b[6n";
const DSR_EVERY_MS = 250;
const DSR_DRAIN_MS = 10_000;
const FRAME_CALIBRATE_MS = 2_000;
const FRAME_REPLY_MS = 5_000;
const WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const GPUI_CRATE_DIR = path.join(REPO_ROOT, "crates", "waylode-gpui-term");
const DEFAULT_PERF_DIR = path.join(REPO_ROOT, "docs", "perf-data");
const DEFAULT_JSON_OUT = path.join(DEFAULT_PERF_DIR, "stage1-ab-gpui-vs-xterm.json");
const DEFAULT_MD_OUT = path.join(DEFAULT_PERF_DIR, "stage1-ab-gpui-vs-xterm.md");

/**
 * Plain-language GPUI strengths and weaknesses included verbatim in every
 * Stage 1 A/B report so sign-off weighs measured performance against
 * maintenance and platform tradeoffs.
 */
export const STAGE1_GPUI_TRADEOFFS = Object.freeze({
  strengths: Object.freeze([
    "No webview workarounds: native Metal/Vulkan rendering eliminates WKWebView/WebKit process crashes, WebGL2 context eviction under multi-pane GPU slot pressure, and OffscreenCanvas/DOM fallback churn.",
    "No JSON IPC or WASM worker boundary: connects directly to waylode-ptyd PROTOCOL = 6 over a binary Unix domain socket (raw payloads, no base64, no Tauri IPC bridge or Web Worker postMessage marshaling).",
    "Path to remove the vendored Tauri fork: decoupling the terminal renderer from WKWebView removes the primary driver of custom Tauri/WebKit patches.",
    "Lower baseline RSS and idle CPU: avoids hosting a separate WebContent process with Svelte, the crates/waylode-term Rust-in-WASM Web Worker (up to 4 WebGL2 terminals per worker), or fallback @xterm/xterm glyph atlases per window.",
  ]),
  weaknesses: Object.freeze([
    "Narrowed latency gap against the shipping Rust-in-WASM Web Worker engine: crates/waylode-term already runs VT parsing and WebGL2 rendering off the JS main thread (up to 4 terminals per worker via OffscreenCanvas), cutting key-to-letter median latency from 22.0 ms (xterm.js) to 15.6 ms and shrinking the margin GPUI must justify.",
    "Manual AccessKit accessibility wiring: GPUI exposes low-level Element::a11y_role/write_a11y_info hooks without a built-in terminal screen-reader model, making VoiceOver/NVDA/Orca support our maintenance burden.",
    "Manual EntityInputHandler IME composition wiring: preedit marking, range replacement, and CJK/dead-key edge cases across macOS/Linux/Windows must be implemented and maintained by hand.",
    "Missing webview and Mermaid or Markdown libraries: extending GPUI beyond the terminal pane would lose mature web libraries (Mermaid, Markdown/KaTeX, CSS layout, Playwright harnesses).",
    "Loss of shared packages/waylode-core TypeScript used by the mobile app: non-terminal GPUI rewrites would split or duplicate domain logic shared with the mobile client.",
    "Pre-1.0 API churn: gpui = \"=0.3.0\" breaks source compatibility across minor releases and carries no formal MSRV guarantee.",
    "Windows waylode-ptyd transport gap: waylode-ptyd uses Unix domain sockets on main; Windows ConPTY named-pipe daemon transport is not yet shipped and is out of scope for Stage 1.",
  ]),
});

/**
 * @typedef {"gpui" | "rust-wasm" | "xterm-webgl"} Stage1Arm
 *
 * @typedef {"gpui" | "rust" | "xterm"} ObservedEngine
 *
 * @typedef {{
 *   n: number,
 *   min: number,
 *   p25: number,
 *   median: number,
 *   p75: number,
 *   iqr: number,
 *   p95: number,
 *   max: number,
 * }} SpreadStats
 *
 * @typedef {{
 *   iteration: number,
 *   mode: "redraw" | "flood" | "idle",
 *   arm: Stage1Arm,
 * }} ScheduleEntry
 *
 * @typedef {{
 *   at: string,
 *   iteration: number,
 *   mode: "redraw" | "flood" | "idle",
 *   arm: Stage1Arm,
 *   observed_engine?: ObservedEngine | null,
 *   renderer_pid: number,
 *   wall_s: number,
 *   main_thread_cpu_s: number,
 *   process_cpu_s: number,
 *   rss_mib: number | null,
 *   idle_cpu_pct?: number | null,
 *   dsr_n?: number,
 *   dsr_lost?: number,
 *   dsr_p50_ms?: number | null,
 *   dsr_p95_ms?: number | null,
 *   frame_intervals?: number | null,
 *   frame_period_ms?: number | null,
 *   frame_p50_ms?: number | null,
 *   frame_p95_ms?: number | null,
 *   dropped_frame_fraction?: number | null,
 *   mb_per_s?: number | null,
 *   bytes?: number,
 *   frames_written?: number,
 *   frames_skipped?: number,
 *   cols?: number,
 *   rows?: number,
 *   hz?: number,
 *   host?: { load_start: number, load_end: number, cpus: number },
 * }} AbRunRecord
 *
 * @typedef {{
 *   build_profile: string,
 *   headless: boolean,
 *   live_display_verified: boolean,
 *   display_surface: string,
 *   platform: string,
 *   arch: string,
 *   runs: AbRunRecord[],
 *   min_runs?: number,
 * }} VerdictInput
 *
 * @typedef {{
 *   gpui_median: number | null,
 *   rust_wasm_median: number | null,
 *   xterm_webgl_median: number | null,
 *   ratio: number | null,
 *   ratio_vs_rust_wasm: number | null,
 *   ratio_vs_xterm_webgl: number | null,
 * }} MetricComparison
 *
 * @typedef {{
 *   status: "pass" | "fail" | "undecided",
 *   decided: boolean,
 *   passed: boolean,
 *   primary_baseline: "rust-wasm",
 *   reference_arms: readonly string[],
 *   reasons: string[],
 *   comparisons: Record<string, MetricComparison>,
 * }} Stage1Verdict
 *
 * @typedef {{
 *   schema_version: number,
 *   benchmark: string,
 *   generated_at: string,
 *   platform: string,
 *   arch: string,
 *   build_profile: string,
 *   display_surface: string,
 *   headless: boolean,
 *   live_display_verified: boolean,
 *   ptyd_protocol: number,
 *   gpui_version: string,
 *   runs_per_arm: number,
 *   modes: string[],
 *   arms: string[],
 *   primary_baseline: "rust-wasm",
 *   reference_arms: string[],
 *   schema_note?: string | null,
 *   summary: Record<string, Record<string, SpreadStats | null>>,
 *   verdict: Stage1Verdict,
 *   gpui_tradeoffs: { strengths: readonly string[], weaknesses: readonly string[] },
 *   runs: AbRunRecord[],
 * }} UnifiedAbReport
 */

/** @param {number} v */
function round4(v) {
  return Math.round(v * 10_000) / 10_000;
}

/**
 * Linearly interpolated percentile on a sorted ascending array, matching
 * `crates/waylode-gpui-term/src/bench.rs::percentile_sorted`.
 * @param {number[]} sorted
 * @param {number} p
 * @returns {number}
 */
function percentileSorted(sorted, p) {
  if (sorted.length === 0) return 0;
  if (sorted.length === 1) return sorted[0];
  const clamped = Math.max(0, Math.min(1, p));
  const rank = clamped * (sorted.length - 1);
  const lo = Math.floor(rank);
  const hi = Math.ceil(rank);
  const frac = rank - lo;
  return sorted[lo] * (1 - frac) + sorted[hi] * frac;
}

/**
 * Computes full distribution spread (`min`, `p25`, `median`, `p75`, `iqr`,
 * `p95`, `max`) over finite numeric samples. Returns `null` when empty.
 * @param {unknown[]} values
 * @returns {SpreadStats | null}
 */
export function computeSpread(values) {
  const sorted = values
    .filter((v) => typeof v === "number" && Number.isFinite(v))
    .map(Number)
    .sort((a, b) => a - b);
  if (sorted.length === 0) return null;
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
 * Builds a balanced three-arm cyclic interleaved run schedule across `runs`
 * iterations and `modes` so each arm rotates evenly through positions 0, 1, 2
 * and consecutive runs of the same engine never exceed 1 per mode.
 * @param {number} runs
 * @param {readonly ("redraw" | "flood" | "idle")[]} [modes]
 * @returns {ScheduleEntry[]}
 */
export function buildInterleavedSchedule(runs, modes = MODES) {
  if (!Number.isInteger(runs) || runs < 1) {
    throw new Error(`runs must be a positive integer, got ${runs}`);
  }
  /** @type {ScheduleEntry[]} */
  const schedule = [];
  for (let i = 0; i < runs; i += 1) {
    const offset = i % ARMS.length;
    /** @type {Stage1Arm[]} */
    const order = ARMS.map((_, idx) => ARMS[(offset + idx) % ARMS.length]);
    for (const mode of modes) {
      for (const arm of order) {
        schedule.push({ iteration: i + 1, mode, arm });
      }
    }
  }
  return schedule;
}

/**
 * Verifies that runs for `mode` are interleaved (max consecutive streak <= 2
 * of any arm when ordered by timestamp).
 * @param {AbRunRecord[]} records
 * @param {string} mode
 * @returns {{ ok: boolean, maxStreak: number, offendingArm: string | null }}
 */
export function checkInterleaving(records, mode) {
  const ordered = records
    .filter((r) => r.mode === mode)
    .sort((a, b) => a.at.localeCompare(b.at))
    .map((r) => r.arm);
  let streak = 0;
  let maxStreak = 0;
  /** @type {string | null} */
  let offendingArm = null;
  for (let i = 0; i < ordered.length; i += 1) {
    streak = i > 0 && ordered[i] === ordered[i - 1] ? streak + 1 : 1;
    if (streak > maxStreak) {
      maxStreak = streak;
      if (streak > 2 && offendingArm === null) {
        offendingArm = ordered[i];
      }
    }
  }
  return { ok: maxStreak <= 2, maxStreak, offendingArm };
}

/**
 * Fail-closed live GPU display check. Refuses headless environments so
 * headless runs can never masquerade as live GPU frame-time benchmarks.
 * @param {{ platform: string, env: Record<string, string | undefined>, hasWindowServer?: boolean }} info
 * @returns {{ ok: boolean, surface: string, reason?: string }}
 */
export function checkLiveDisplayEnvironment(info) {
  if (info.env.HEADLESS === "1" || info.env.WAYLODE_HEADLESS === "1") {
    return {
      ok: false,
      surface: "headless",
      reason: "HEADLESS=1 is set; live GPU display surface is required for Stage 1 A/B benchmarks",
    };
  }
  if (info.platform === "darwin") {
    if (info.hasWindowServer === false) {
      return {
        ok: false,
        surface: "headless",
        reason: "macOS Aqua/WindowServer GUI session is not active; cannot run live Metal frame-time benchmark",
      };
    }
    return { ok: true, surface: "macos-metal" };
  }
  if (info.platform === "linux") {
    if (info.env.WAYLAND_DISPLAY && info.env.WAYLAND_DISPLAY.trim().length > 0) {
      return { ok: true, surface: "linux-wayland" };
    }
    if (info.env.DISPLAY && info.env.DISPLAY.trim().length > 0) {
      return { ok: true, surface: "linux-x11" };
    }
    return {
      ok: false,
      surface: "headless",
      reason: "No DISPLAY or WAYLAND_DISPLAY found on Linux; live GPU display surface is required for Stage 1 A/B benchmarks",
    };
  }
  return {
    ok: false,
    surface: "unsupported",
    reason: `Unsupported platform '${info.platform}' for Stage 1 A/B (macOS Metal and Linux Wayland/X11 only; Windows waylode-ptyd transport is out of scope)`,
  };
}

/**
 * Probes the current host to verify an active GPU window server.
 * @returns {{ ok: boolean, surface: string, reason?: string }}
 */
export function detectLiveDisplay() {
  /** @type {boolean | undefined} */
  let hasWindowServer;
  if (process.platform === "darwin") {
    try {
      const manager = execFileSync("launchctl", ["managername"], {
        encoding: "utf8",
        stdio: ["ignore", "pipe", "ignore"],
      }).trim();
      hasWindowServer = manager === "Aqua";
    } catch {
      hasWindowServer = false;
    }
  }
  return checkLiveDisplayEnvironment({
    platform: process.platform,
    env: process.env,
    hasWindowServer,
  });
}

// ---------------------------------------------------------------------------
// Cross-platform CPU & RSS telemetry parsers (macOS + Linux)
// ---------------------------------------------------------------------------

/**
 * Parses `ps` CPU clock (`M:SS.ss` or `H:MM:SS.ss`) into seconds.
 * @param {string} text
 * @returns {number}
 */
export function parseClock(text) {
  if (!/^\d+(?::\d+){1,2}\.\d+$/.test(text)) return Number.NaN;
  return text.split(":").reduce((total, part) => total * 60 + Number(part), 0);
}

/**
 * Parses macOS `ps -M -p <pid>` output into main-thread CPU-s and total
 * process CPU-s across all threads.
 * @param {string} text
 * @returns {{ mainCpuS: number, totalCpuS: number, threads: number } | null}
 */
export function parseMacOsPsThreads(text) {
  /** @type {number[]} */
  const rows = [];
  for (const line of text.split("\n").slice(1)) {
    const match = /\s(\d+(?::\d+){1,2}\.\d+)\s+(\d+(?::\d+){1,2}\.\d+)(?:\s|$)/.exec(line);
    if (!match) continue;
    const seconds = parseClock(match[1]) + parseClock(match[2]);
    if (Number.isFinite(seconds)) rows.push(seconds);
  }
  if (!rows.length) return null;
  return {
    mainCpuS: rows[0],
    totalCpuS: rows.reduce((sum, value) => sum + value, 0),
    threads: rows.length,
  };
}

/**
 * Parses macOS `ps -o rss= -p <pid>` output (KiB) into resident memory MiB.
 * @param {string} text
 * @returns {number | null}
 */
export function parseMacOsRssMib(text) {
  const trimmed = text.trim();
  if (!/^\d+$/.test(trimmed)) return null;
  const kib = Number(trimmed);
  if (!Number.isFinite(kib) || kib < 0) return null;
  return round4(kib / 1024);
}

/**
 * Parses Linux `/proc/<pid>/stat` or `/proc/<pid>/task/<tid>/stat` into
 * total CPU seconds (`(utime + stime) / clkTck`). Safely handles comm names
 * containing spaces or parentheses by locating the last `)`.
 * @param {string} text
 * @param {number} [clkTck]
 * @returns {number | null}
 */
export function parseLinuxProcStat(text, clkTck = 100) {
  const closeParen = text.lastIndexOf(")");
  if (closeParen === -1) return null;
  const fields = text.slice(closeParen + 1).trim().split(/\s+/);
  // After ')': index 0 is state (field 3), so field 14 (utime) is index 11,
  // and field 15 (stime) is index 12.
  if (fields.length < 13) return null;
  const utime = Number(fields[11]);
  const stime = Number(fields[12]);
  if (!Number.isFinite(utime) || !Number.isFinite(stime) || clkTck <= 0) return null;
  return (utime + stime) / clkTck;
}

/**
 * Parses Linux `/proc/<pid>/status` for `VmRSS:` (kB) and returns MiB.
 * @param {string} text
 * @returns {number | null}
 */
export function parseLinuxProcStatusRssMib(text) {
  const match = /^VmRSS:\s+(\d+)\s+kB$/m.exec(text);
  if (!match) return null;
  const kib = Number(match[1]);
  if (!Number.isFinite(kib) || kib < 0) return null;
  return round4(kib / 1024);
}

/**
 * Parses Linux `/proc/<pid>/statm` (resident pages in field 2) into MiB.
 * @param {string} text
 * @param {number} [pageSizeBytes]
 * @returns {number | null}
 */
export function parseLinuxProcStatmRssMib(text, pageSizeBytes = 4096) {
  const parts = text.trim().split(/\s+/);
  if (parts.length < 2) return null;
  const residentPages = Number(parts[1]);
  if (!Number.isFinite(residentPages) || residentPages < 0 || pageSizeBytes <= 0) return null;
  return round4((residentPages * pageSizeBytes) / (1024 * 1024));
}

/**
 * Discovers a renderer PID from `ps -eo pid=,ppid=,comm=,args=` output.
 *
 * For `rust-wasm` and `xterm-webgl`, enforces strict renderer process discovery: when
 * `options.parentPid` is provided, waits for a real WebKit (`WebKit.WebContent`
 * or `WebKitWebProcess`) or Chromium (`--type=renderer`) child process rather
 * than falling back immediately to `options.parentPid`. On macOS WKWebView,
 * `WebKit.WebContent` is an XPC service parented to `launchd` (PID 1); passing
 * `options.allowUnparentedWebKit: true` with `options.excludePids` matches
 * only newly spawned `WebKit.WebContent` processes while still never locking
 * onto `options.parentPid`.
 *
 * @param {Stage1Arm} arm
 * @param {string} psOutput
 * @param {{
 *   parentPid?: number,
 *   sessionHint?: string,
 *   preferredPid?: number,
 *   excludePids?: Iterable<number>,
 *   allowUnparentedWebKit?: boolean,
 * }} [options]
 * @returns {number | null}
 */
export function discoverRendererPid(arm, psOutput, options = {}) {
  /** @type {{ pid: number, ppid: number, comm: string, args: string }[]} */
  const entries = [];
  for (const rawLine of psOutput.split("\n")) {
    const line = rawLine.trim();
    if (!line) continue;
    const match = /^(\d+)\s+(\d+)\s+(\S+)\s*(.*)$/.exec(line);
    if (!match) continue;
    entries.push({
      pid: Number(match[1]),
      ppid: Number(match[2]),
      comm: match[3],
      args: match[4] || match[3],
    });
  }

  const excluded = new Set(options.excludePids ?? []);

  if (options.preferredPid) {
    const found = entries.find((e) => e.pid === options.preferredPid);
    if (found) return found.pid;
  }

  if (arm === "gpui") {
    const candidates = entries.filter(
      (e) =>
        !excluded.has(e.pid) &&
        (e.comm.includes("waylode-gpui-term") || e.args.includes("waylode-gpui-term")),
    );
    if (options.sessionHint) {
      const exact = candidates.find((e) => e.args.includes(options.sessionHint ?? ""));
      if (exact) return exact.pid;
    }
    return candidates.length > 0 ? candidates[candidates.length - 1].pid : null;
  }

  // rust-wasm and xterm-webgl: strictly require a WebKit WebContent/WebProcess
  // (macOS WKWebView or Linux WebKitGTK) or Chromium renderer process; never fall back to parentPid.
  const isWebKitRenderer = (/** @type {{ comm: string, args: string }} */ e) =>
    e.args.includes("WebKit.WebContent") ||
    e.comm.includes("WebKitWebProcess") ||
    e.args.includes("WebKitWebProcess");

  const isRenderer = (/** @type {{ comm: string, args: string }} */ e) =>
    isWebKitRenderer(e) || e.args.includes("--type=renderer");

  if (options.parentPid) {
    const descendants = new Set([options.parentPid]);
    let grew = true;
    while (grew) {
      grew = false;
      for (const e of entries) {
        if (descendants.has(e.ppid) && !descendants.has(e.pid)) {
          descendants.add(e.pid);
          grew = true;
        }
      }
    }
    const childRenderers = entries.filter(
      (e) =>
        e.pid !== options.parentPid &&
        !excluded.has(e.pid) &&
        descendants.has(e.pid) &&
        isRenderer(e),
    );
    if (childRenderers.length > 0) return childRenderers[childRenderers.length - 1].pid;
    if (options.allowUnparentedWebKit) {
      const unparented = entries.filter(
        (e) => e.pid !== options.parentPid && !excluded.has(e.pid) && isWebKitRenderer(e),
      );
      if (unparented.length > 0) return unparented[unparented.length - 1].pid;
    }
    return null;
  }

  const allRenderers = entries.filter((e) => !excluded.has(e.pid) && isRenderer(e));
  return allRenderers.length > 0 ? allRenderers[allRenderers.length - 1].pid : null;
}

/**
 * Samples main-thread CPU-s, process CPU-s, and RSS (MiB) for `pid` on macOS
 * or Linux.
 * @param {number} pid
 * @param {string} [targetPlatform]
 * @returns {{ mainCpuS: number, totalCpuS: number, rssMib: number | null }}
 */
export function sampleProcessTelemetry(pid, targetPlatform = process.platform) {
  if (targetPlatform === "darwin") {
    const threadsText = execFileSync("ps", ["-M", "-p", String(pid)], { encoding: "utf8" });
    const parsed = parseMacOsPsThreads(threadsText);
    if (!parsed) throw new Error(`ps -M -p ${pid} returned no threads`);
    const rssText = execFileSync("ps", ["-o", "rss=", "-p", String(pid)], { encoding: "utf8" });
    return {
      mainCpuS: parsed.mainCpuS,
      totalCpuS: parsed.totalCpuS,
      rssMib: parseMacOsRssMib(rssText),
    };
  }
  if (targetPlatform === "linux") {
    const clkTck = getLinuxClkTck();
    const pageSize = getLinuxPageSize();
    const procStat = readFileSync(`/proc/${pid}/stat`, "utf8");
    const totalCpuS = parseLinuxProcStat(procStat, clkTck);
    if (totalCpuS === null) throw new Error(`failed to parse /proc/${pid}/stat`);
    let mainCpuS = totalCpuS;
    const mainTaskStatPath = `/proc/${pid}/task/${pid}/stat`;
    if (existsSync(mainTaskStatPath)) {
      const parsedMain = parseLinuxProcStat(readFileSync(mainTaskStatPath, "utf8"), clkTck);
      if (parsedMain !== null) mainCpuS = parsedMain;
    }
    /** @type {number | null} */
    let rssMib = null;
    const statusPath = `/proc/${pid}/status`;
    if (existsSync(statusPath)) {
      rssMib = parseLinuxProcStatusRssMib(readFileSync(statusPath, "utf8"));
    }
    if (rssMib === null) {
      const statmPath = `/proc/${pid}/statm`;
      if (existsSync(statmPath)) {
        rssMib = parseLinuxProcStatmRssMib(readFileSync(statmPath, "utf8"), pageSize);
      }
    }
    return { mainCpuS, totalCpuS, rssMib };
  }
  throw new Error(`Unsupported platform for telemetry sampling: ${targetPlatform}`);
}

/** @type {number | null} */
let cachedClkTck = null;
function getLinuxClkTck() {
  if (cachedClkTck !== null) return cachedClkTck;
  try {
    const out = execFileSync("getconf", ["CLK_TCK"], { encoding: "utf8" }).trim();
    const parsed = Number(out);
    cachedClkTck = Number.isFinite(parsed) && parsed > 0 ? parsed : 100;
  } catch {
    cachedClkTck = 100;
  }
  return cachedClkTck;
}

/** @type {number | null} */
let cachedPageSize = null;
function getLinuxPageSize() {
  if (cachedPageSize !== null) return cachedPageSize;
  try {
    const out = execFileSync("getconf", ["PAGESIZE"], { encoding: "utf8" }).trim();
    const parsed = Number(out);
    cachedPageSize = Number.isFinite(parsed) && parsed > 0 ? parsed : 4096;
  } catch {
    cachedPageSize = 4096;
  }
  return cachedPageSize;
}

// ---------------------------------------------------------------------------
// waylode-ptyd PROTOCOL = 6 binary Unix-socket framing
// ---------------------------------------------------------------------------

/**
 * Encodes a single `waylode-ptyd` `PROTOCOL = 6` frame:
 * 4-byte BE header length + UTF-8 JSON header + 4-byte BE payload length + raw payload.
 * @param {Record<string, unknown>} header
 * @param {Buffer} [payload]
 * @returns {Buffer}
 */
export function encodePtydFrame(header, payload = Buffer.alloc(0)) {
  const headerBuf = Buffer.from(JSON.stringify(header), "utf8");
  if (headerBuf.length === 0 || headerBuf.length > MAX_HEADER_BYTES) {
    throw new Error(`ptyd header length ${headerBuf.length} out of bounds`);
  }
  if (payload.length > MAX_PAYLOAD_BYTES) {
    throw new Error(`ptyd payload length ${payload.length} out of bounds`);
  }
  const out = Buffer.allocUnsafe(8 + headerBuf.length + payload.length);
  out.writeUInt32BE(headerBuf.length, 0);
  headerBuf.copy(out, 4);
  out.writeUInt32BE(payload.length, 4 + headerBuf.length);
  if (payload.length > 0) payload.copy(out, 8 + headerBuf.length);
  return out;
}

/**
 * Incremental decoder for `waylode-ptyd` `PROTOCOL = 6` binary frames.
 */
export class PtydFrameDecoder {
  constructor() {
    /** @type {Buffer} */
    this.buf = Buffer.alloc(0);
  }

  /**
   * Feeds incoming bytes and returns all complete decoded frames.
   * @param {Buffer} chunk
   * @returns {{ header: Record<string, unknown>, payload: Buffer }[]}
   */
  push(chunk) {
    this.buf = this.buf.length === 0 ? chunk : Buffer.concat([this.buf, chunk]);
    /** @type {{ header: Record<string, unknown>, payload: Buffer }[]} */
    const frames = [];
    while (this.buf.length >= 4) {
      const headerLen = this.buf.readUInt32BE(0);
      if (headerLen === 0 || headerLen > MAX_HEADER_BYTES) {
        throw new Error(`ptyd header length ${headerLen} out of bounds`);
      }
      if (this.buf.length < 4 + headerLen + 4) break;
      const payloadLen = this.buf.readUInt32BE(4 + headerLen);
      if (payloadLen > MAX_PAYLOAD_BYTES) {
        throw new Error(`ptyd payload length ${payloadLen} out of bounds`);
      }
      const total = 8 + headerLen + payloadLen;
      if (this.buf.length < total) break;
      const headerJson = this.buf.subarray(4, 4 + headerLen).toString("utf8");
      const payload = Buffer.from(this.buf.subarray(8 + headerLen, total));
      this.buf = this.buf.subarray(total);
      frames.push({ header: JSON.parse(headerJson), payload });
    }
    return frames;
  }
}

/**
 * Minimal async Unix-socket client for `waylode-ptyd` `PROTOCOL = 6`.
 */
export class PtydUnixClient {
  /** @param {import("node:net").Socket} socket */
  constructor(socket) {
    this.socket = socket;
    this.decoder = new PtydFrameDecoder();
    this.nextId = 1;
    /** @type {Map<number, { resolve: (v: unknown) => void, reject: (e: Error) => void }>} */
    this.pending = new Map();
    /** @type {((frame: Record<string, unknown>, payload: Buffer) => void)[]} */
    this.listeners = [];
    this.closed = false;
    this.socketClosed = false;

    socket.on("data", (chunk) => {
      const bufChunk = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
      try {
        for (const { header, payload } of this.decoder.push(bufChunk)) {
          if (header.kind === "reply" && typeof header.id === "number") {
            const waiter = this.pending.get(header.id);
            if (waiter) {
              this.pending.delete(header.id);
              if (typeof header.error === "string") {
                waiter.reject(new Error(header.error));
              } else {
                waiter.resolve(header.ok);
              }
              continue;
            }
          }
          for (const listener of this.listeners) listener(header, payload);
        }
      } catch (err) {
        this.failAll(err instanceof Error ? err : new Error(String(err)));
      }
    });
    socket.on("error", (err) => this.failAll(err));
    /** @type {Promise<void>} */
    this.closedPromise = new Promise((resolve) => {
      socket.once("close", () => {
        this.closed = true;
        this.socketClosed = true;
        this.failAll(new Error("waylode-ptyd socket closed"));
        resolve(undefined);
      });
    });
  }

  /** @param {Error} err */
  failAll(err) {
    for (const waiter of this.pending.values()) waiter.reject(err);
    this.pending.clear();
  }

  /** @param {(frame: Record<string, unknown>, payload: Buffer) => void} fn */
  onFrame(fn) {
    this.listeners.push(fn);
  }

  /**
   * @param {Record<string, unknown>} request
   * @param {Buffer} [payload]
   * @returns {Promise<unknown>}
   */
  request(request, payload = Buffer.alloc(0)) {
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.socket.write(encodePtydFrame({ id, ...request }, payload));
    });
  }

  /**
   * @param {string} socketPath
   * @param {string} build
   * @returns {Promise<PtydUnixClient>}
   */
  static async connect(socketPath, build) {
    /** @type {import("node:net").Socket} */
    const socket = await new Promise((resolve, reject) => {
      const conn = createConnection(socketPath);
      conn.once("connect", () => resolve(conn));
      conn.once("error", reject);
    });
    const client = new PtydUnixClient(socket);
    try {
      const hello = /** @type {{ protocol?: number }} */ (
        await client.request({ op: "hello", protocol: PTYD_PROTOCOL, build })
      );
      if (hello?.protocol !== PTYD_PROTOCOL) {
        await client.close();
        throw new Error(
          `waylode-ptyd protocol mismatch: expected ${PTYD_PROTOCOL}, got ${hello?.protocol}`,
        );
      }
      return client;
    } catch (err) {
      await client.close();
      throw err;
    }
  }

  /**
   * Destroys the underlying Unix socket and resolves once the OS socket close
   * event has fired so `waylode-ptyd` can observe EOF and release the single
   * active client slot before the next client connects.
   * @returns {Promise<void>}
   */
  close() {
    if (!this.closed) {
      this.closed = true;
      this.socket.destroy();
    }
    return this.closedPromise;
  }
}

/**
 * Connects to `waylode-ptyd` with brief retries on transient refusal or
 * single-client handoff races (e.g. while a previous renderer or daemon peer
 * finishes closing its socket).
 * @param {string} socketPath
 * @param {string} build
 * @param {{ timeoutMs?: number, retryDelayMs?: number }} [options]
 * @returns {Promise<PtydUnixClient>}
 */
export async function connectPtydWithRetry(socketPath, build, options = {}) {
  const timeoutMs = options.timeoutMs ?? 3_000;
  const retryDelayMs = options.retryDelayMs ?? 50;
  const deadline = Date.now() + timeoutMs;
  /** @type {unknown} */
  let lastErr = null;
  while (true) {
    try {
      return await PtydUnixClient.connect(socketPath, build);
    } catch (err) {
      lastErr = err;
      const code = /** @type {{ code?: string }} */ (err)?.code;
      const msg = err instanceof Error ? err.message : String(err);
      const transient =
        code === "ECONNREFUSED" ||
        code === "ENOENT" ||
        code === "EAGAIN" ||
        msg.includes("Another Waylode window is connected") ||
        msg.includes("waylode-ptyd socket closed");
      if (!transient || Date.now() >= deadline) {
        throw lastErr;
      }
      await new Promise((resolve) => setTimeout(resolve, retryDelayMs));
    }
  }
}

// ---------------------------------------------------------------------------
// OSC 7700 & DSR helpers (for workload child)
// ---------------------------------------------------------------------------

/**
 * Generates one full-screen colored redraw frame without scrolling.
 * @param {number} index
 * @param {number} cols
 * @param {number} rows
 */
export function buildRedrawFrame(index, cols, rows) {
  const glyphs = "abcdefghijklmnopqrstuvwxyz0123456789 ─│╭╮✓✗";
  let out = "";
  for (let row = 0; row < rows; row += 1) {
    let line = "";
    for (let col = 0; col < cols; col += 1) {
      line += glyphs[(index + row * 7 + col) % glyphs.length];
    }
    out += `\u001b[${row + 1};1H\u001b[${31 + ((index + row) % 6)}m${line}`;
  }
  return `${out}\u001b[0m`;
}

/** @param {string} text */
export function countDsrReplies(text) {
  return (text.match(/\u001b\[\d+;\d+R/g) ?? []).length;
}

/**
 * Parses `OSC 7700 ; frames ; k=v ; ... BEL` replies from terminal stdin.
 * @param {string} text
 * @returns {Record<string, number>[]}
 */
export function parseFrameReplies(text) {
  /** @type {Record<string, number>[]} */
  const replies = [];
  const re = new RegExp(`\\u001b\\]${FRAME_PROBE_OSC};frames;([^\\u0007\\u001b]*)\\u0007`, "g");
  for (const match of text.matchAll(re)) {
    /** @type {Record<string, number>} */
    const fields = {};
    for (const pair of match[1].split(";")) {
      const [key, value] = pair.split("=");
      const num = Number(value);
      if (key && value !== undefined && Number.isFinite(num)) fields[key] = num;
    }
    replies.push(fields);
  }
  return replies;
}

/**
 * Parses `OSC 7700 ; engine ; engine=<rust|xterm|gpui> BEL` replies from terminal stdin.
 * Also extracts `engine=<rust|xterm|gpui>` when appended to `OSC 7700 ; frames ; ... BEL`.
 * @param {string} text
 * @returns {ObservedEngine[]}
 */
export function parseEngineReplies(text) {
  /** @type {ObservedEngine[]} */
  const engines = [];
  const re = new RegExp(`\\u001b\\]${FRAME_PROBE_OSC};(?:engine|frames);([^\\u0007\\u001b]*)\\u0007`, "g");
  for (const match of text.matchAll(re)) {
    for (const pair of match[1].split(";")) {
      const [key, value] = pair.split("=");
      if (key === "engine" && (value === "rust" || value === "xterm" || value === "gpui")) {
        engines.push(value);
      }
    }
  }
  return engines;
}

/**
 * Expected `observed_engine` value for each Tauri benchmark arm.
 * @type {Record<string, ObservedEngine>}
 */
const EXPECTED_OBSERVED_ENGINE = Object.freeze({
  "rust-wasm": "rust",
  "xterm-webgl": "xterm",
});

// ---------------------------------------------------------------------------
// Fail-closed Stage 1 Verdict & Unified Report Rendering
// ---------------------------------------------------------------------------

/**
 * Evaluates the fail-closed Stage 1 gate verdict over a set of three-arm
 * (`gpui`, `rust-wasm`, `xterm-webgl`) run records.
 *
 * Refuses to mark Stage 1 as passed (`status: "undecided"`) when:
 * - run headless or without verified live GPU display surface
 * - GPUI binary was compiled in debug mode (`build_profile !== "release"`)
 * - fewer than `min_runs` (default 7) valid runs exist per `(mode, arm)`
 * - runs are not interleaved (`streak > 2` in any mode)
 * - any `rust-wasm` run observes `xterm` (or lacks verified `observed_engine: "rust"`),
 *   or any `xterm-webgl` run observes `rust` (or lacks verified `observed_engine: "xterm"`)
 * - any run lost a DSR reply or returned zero `OSC 7700` GPU paint intervals
 * - any required metric (frame time, DSR latency, flood throughput, RSS, idle CPU) is missing
 *
 * Performance pass/fail regressions gate `gpui` primarily against the shipping
 * default `rust-wasm` arm while emitting `xterm-webgl` reference ratios.
 *
 * @param {VerdictInput} input
 * @returns {Stage1Verdict}
 */
export function evaluateStage1Verdict(input) {
  const minRuns = input.min_runs ?? MIN_RUNS;
  /** @type {string[]} */
  const blocking = [];

  if (input.headless || !input.live_display_verified || input.display_surface === "headless") {
    blocking.push("headless run cannot satisfy Stage 1 live GPU frame-time gate");
  }
  if (input.build_profile !== "release") {
    blocking.push(`gpui build_profile must be 'release' (got '${input.build_profile}')`);
  }

  const records = input.runs ?? [];
  const valid = records.filter(
    (r) => !(r.dsr_lost && r.dsr_lost > 0) && (r.mode === "idle" || (r.dsr_n ?? 0) > 0),
  );
  if (valid.length !== records.length) {
    blocking.push(`${records.length - valid.length} run(s) lost a DSR reply or recorded 0 DSR samples`);
  }

  // Fail closed on any Tauri arm engine mismatch or missing observed_engine verification.
  for (const [arm, expectedEngine] of Object.entries(EXPECTED_OBSERVED_ENGINE)) {
    const armRuns = records.filter((r) => r.arm === arm);
    const mismatched = armRuns.filter(
      (r) => typeof r.observed_engine === "string" && r.observed_engine !== expectedEngine,
    );
    if (mismatched.length > 0) {
      const seen = [...new Set(mismatched.map((r) => r.observed_engine))].join(", ");
      blocking.push(
        `engine mismatch on ${arm}: ${mismatched.length} run(s) observed '${seen}' instead of '${expectedEngine}'`,
      );
    }
    const unverified = armRuns.filter((r) => r.observed_engine === undefined || r.observed_engine === null);
    if (unverified.length > 0) {
      blocking.push(
        `unverified engine on ${arm}: ${unverified.length} run(s) missing observed_engine (expected '${expectedEngine}')`,
      );
    }
  }

  /** @param {string} mode @param {string} arm */
  const pick = (mode, arm) => valid.filter((r) => r.mode === mode && r.arm === arm);

  for (const mode of MODES) {
    for (const arm of ARMS) {
      const count = pick(mode, arm).length;
      if (count < minRuns) {
        blocking.push(`${mode}/${arm}: ${count} valid run(s), need at least ${minRuns}`);
      }
    }
    const interleave = checkInterleaving(valid, mode);
    if (!interleave.ok) {
      blocking.push(
        `${mode}: runs are not interleaved (${interleave.maxStreak} consecutive ${interleave.offendingArm} runs)`,
      );
    }
  }

  // Verify every redraw run observed active GPU paint intervals via OSC 7700.
  for (const arm of ARMS) {
    const redrawRuns = pick("redraw", arm);
    const zeroPaint = redrawRuns.filter((r) => !(typeof r.frame_intervals === "number" && r.frame_intervals > 0));
    if (zeroPaint.length > 0) {
      blocking.push(
        `redraw/${arm}: ${zeroPaint.length} run(s) reported 0 OSC 7700 GPU paint intervals`,
      );
    }
  }

  /**
   * @param {string} mode
   * @param {(r: AbRunRecord) => unknown} getter
   * @returns {MetricComparison}
   */
  const compare = (mode, getter) => {
    const gpuiSpread = computeSpread(pick(mode, "gpui").map(getter));
    const rustSpread = computeSpread(pick(mode, PRIMARY_BASELINE_ARM).map(getter));
    const xtermSpread = computeSpread(pick(mode, "xterm-webgl").map(getter));
    const gpuiMed = gpuiSpread?.median ?? null;
    const rustMed = rustSpread?.median ?? null;
    const xtermMed = xtermSpread?.median ?? null;
    const ratioVsRust =
      gpuiMed !== null && rustMed !== null && rustMed !== 0 ? round4(gpuiMed / rustMed) : null;
    const ratioVsXterm =
      gpuiMed !== null && xtermMed !== null && xtermMed !== 0 ? round4(gpuiMed / xtermMed) : null;
    return {
      gpui_median: gpuiMed,
      rust_wasm_median: rustMed,
      xterm_webgl_median: xtermMed,
      ratio: ratioVsRust,
      ratio_vs_rust_wasm: ratioVsRust,
      ratio_vs_xterm_webgl: ratioVsXterm,
    };
  };

  const comparisons = {
    redraw_frame_p95_ms: compare("redraw", (r) => r.frame_p95_ms),
    redraw_dropped_frame_fraction: compare("redraw", (r) => r.dropped_frame_fraction),
    redraw_dsr_p95_ms: compare("redraw", (r) => r.dsr_p95_ms),
    redraw_main_thread_cpu_s: compare("redraw", (r) => r.main_thread_cpu_s),
    flood_mb_per_s: compare("flood", (r) => r.mb_per_s),
    flood_dsr_p95_ms: compare("flood", (r) => r.dsr_p95_ms),
    rss_mib: compare("redraw", (r) => r.rss_mib),
    idle_cpu_pct: compare("idle", (r) =>
      typeof r.idle_cpu_pct === "number"
        ? r.idle_cpu_pct
        : r.wall_s > 0
          ? (100 * r.process_cpu_s) / r.wall_s
          : null,
    ),
  };

  for (const [metric, trio] of Object.entries(comparisons)) {
    if (trio.gpui_median === null) {
      blocking.push(`missing required metric '${metric}' for arm 'gpui'`);
    }
    if (trio.rust_wasm_median === null) {
      blocking.push(`missing required metric '${metric}' for arm 'rust-wasm'`);
    }
    if (trio.xterm_webgl_median === null) {
      blocking.push(`missing required metric '${metric}' for arm 'xterm-webgl'`);
    }
  }

  if (blocking.length > 0) {
    return {
      status: "undecided",
      decided: false,
      passed: false,
      primary_baseline: PRIMARY_BASELINE_ARM,
      reference_arms: REFERENCE_ARMS,
      reasons: blocking,
      comparisons,
    };
  }

  /** @type {string[]} */
  const regressions = [];
  const frameP95 = comparisons.redraw_frame_p95_ms;
  if (
    frameP95.gpui_median !== null &&
    frameP95.rust_wasm_median !== null &&
    frameP95.gpui_median > frameP95.rust_wasm_median * 1.05
  ) {
    regressions.push(
      `GPUI redraw frame p95 (${frameP95.gpui_median.toFixed(2)} ms) exceeds rust-wasm (${frameP95.rust_wasm_median.toFixed(2)} ms) by >5%`,
    );
  }
  const dropped = comparisons.redraw_dropped_frame_fraction;
  if (
    dropped.gpui_median !== null &&
    dropped.rust_wasm_median !== null &&
    dropped.gpui_median > dropped.rust_wasm_median + 0.01
  ) {
    regressions.push(
      `GPUI dropped-frame fraction (${dropped.gpui_median.toFixed(4)}) is worse than rust-wasm (${dropped.rust_wasm_median.toFixed(4)})`,
    );
  }
  const dsr = comparisons.redraw_dsr_p95_ms;
  if (
    dsr.gpui_median !== null &&
    dsr.rust_wasm_median !== null &&
    dsr.gpui_median > dsr.rust_wasm_median
  ) {
    regressions.push(
      `GPUI redraw DSR p95 latency (${dsr.gpui_median.toFixed(2)} ms) is worse than rust-wasm (${dsr.rust_wasm_median.toFixed(2)} ms)`,
    );
  }
  const flood = comparisons.flood_mb_per_s;
  if (
    flood.gpui_median !== null &&
    flood.rust_wasm_median !== null &&
    flood.gpui_median < flood.rust_wasm_median
  ) {
    regressions.push(
      `GPUI flood throughput (${flood.gpui_median.toFixed(2)} MiB/s) is lower than rust-wasm (${flood.rust_wasm_median.toFixed(2)} MiB/s)`,
    );
  }
  const rss = comparisons.rss_mib;
  if (
    rss.gpui_median !== null &&
    rss.rust_wasm_median !== null &&
    rss.gpui_median > rss.rust_wasm_median
  ) {
    regressions.push(
      `GPUI resident memory (${rss.gpui_median.toFixed(2)} MiB) exceeds rust-wasm (${rss.rust_wasm_median.toFixed(2)} MiB)`,
    );
  }
  const idle = comparisons.idle_cpu_pct;
  if (
    idle.gpui_median !== null &&
    idle.rust_wasm_median !== null &&
    idle.gpui_median > idle.rust_wasm_median + 1.0
  ) {
    regressions.push(
      `GPUI idle CPU (${idle.gpui_median.toFixed(2)}%) exceeds rust-wasm (${idle.rust_wasm_median.toFixed(2)}%) by >1 pp`,
    );
  }

  return {
    status: regressions.length === 0 ? "pass" : "fail",
    decided: true,
    passed: regressions.length === 0,
    primary_baseline: PRIMARY_BASELINE_ARM,
    reference_arms: REFERENCE_ARMS,
    reasons: regressions,
    comparisons,
  };
}

/**
 * Builds the unified Stage 1 three-arm JSON report with aggregated spreads,
 * fail-closed verdict, and plain-language GPUI tradeoffs.
 * @param {VerdictInput & { runs_per_arm?: number, gpui_version?: string }} input
 * @returns {UnifiedAbReport}
 */
export function buildUnifiedReport(input) {
  const runs = input.runs ?? [];
  /** @param {string} mode @param {string} arm @param {(r: AbRunRecord) => unknown} getter */
  const spreadFor = (mode, arm, getter) =>
    computeSpread(runs.filter((r) => r.mode === mode && r.arm === arm).map(getter));
  /** @param {string} mode @param {(r: AbRunRecord) => unknown} getter */
  const spreadByArm = (mode, getter) => ({
    gpui: spreadFor(mode, "gpui", getter),
    "rust-wasm": spreadFor(mode, "rust-wasm", getter),
    "xterm-webgl": spreadFor(mode, "xterm-webgl", getter),
  });

  /** @type {Record<string, Record<string, SpreadStats | null>>} */
  const summary = {
    redraw_frame_p95_ms: spreadByArm("redraw", (r) => r.frame_p95_ms),
    redraw_dropped_frame_fraction: spreadByArm("redraw", (r) => r.dropped_frame_fraction),
    redraw_dsr_p95_ms: spreadByArm("redraw", (r) => r.dsr_p95_ms),
    redraw_main_thread_cpu_s: spreadByArm("redraw", (r) => r.main_thread_cpu_s),
    flood_mb_per_s: spreadByArm("flood", (r) => r.mb_per_s),
    flood_dsr_p95_ms: spreadByArm("flood", (r) => r.dsr_p95_ms),
    rss_mib: spreadByArm("redraw", (r) => r.rss_mib),
    idle_cpu_pct: spreadByArm("idle", (r) =>
      typeof r.idle_cpu_pct === "number"
        ? r.idle_cpu_pct
        : r.wall_s > 0
          ? (100 * r.process_cpu_s) / r.wall_s
          : null,
    ),
  };

  const hasRustWasmRuns = runs.some((r) => r.arm === "rust-wasm");
  const hasLegacyTwoArmRuns = runs.length > 0 && !hasRustWasmRuns;
  const schemaNote = hasLegacyTwoArmRuns
    ? "Legacy two-arm input detected (no 'rust-wasm' runs or verified observed_engine). Schema v2 requires interleaved three-arm runs across gpui, rust-wasm, and xterm-webgl with OSC 7700 engine verification; verdict fails closed as undecided."
    : null;

  const verdict = evaluateStage1Verdict(input);
  return {
    schema_version: 2,
    benchmark: "stage1-ab-gpui-vs-rust-wasm-vs-xterm-webgl",
    generated_at: new Date().toISOString(),
    platform: input.platform,
    arch: input.arch,
    build_profile: input.build_profile,
    display_surface: input.display_surface,
    headless: input.headless,
    live_display_verified: input.live_display_verified,
    ptyd_protocol: PTYD_PROTOCOL,
    gpui_version: input.gpui_version ?? "0.3.0",
    runs_per_arm: input.runs_per_arm ?? Math.floor(runs.filter((r) => r.mode === "redraw" && r.arm === "gpui").length),
    modes: [...MODES],
    arms: [...ARMS],
    primary_baseline: PRIMARY_BASELINE_ARM,
    reference_arms: [...REFERENCE_ARMS],
    ...(schemaNote ? { schema_note: schemaNote } : {}),
    summary,
    verdict,
    gpui_tradeoffs: {
      strengths: [...STAGE1_GPUI_TRADEOFFS.strengths],
      weaknesses: [...STAGE1_GPUI_TRADEOFFS.weaknesses],
    },
    runs,
  };
}

/**
 * Formats a SpreadStats row for Markdown tables.
 * @param {string} label
 * @param {string} arm
 * @param {SpreadStats | null} stats
 */
function formatSpreadRow(label, arm, stats) {
  if (!stats) {
    return `| ${label} | \`${arm}\` | 0 | n/a | n/a | n/a | n/a | n/a | n/a | n/a |`;
  }
  const f = (/** @type {number} */ n) => n.toFixed(4);
  return `| ${label} | \`${arm}\` | ${stats.n} | ${f(stats.min)} | ${f(stats.p25)} | **${f(stats.median)}** | ${f(stats.p75)} | ${f(stats.iqr)} | ${f(stats.p95)} | ${f(stats.max)} |`;
}

/**
 * Renders the unified Stage 1 three-arm Markdown report with spread statistics,
 * primary vs reference median ratios, fail-closed Stage 1 verdict, plain-language
 * GPUI strengths & weaknesses, and per-run rows with verified `observed_engine`.
 * @param {UnifiedAbReport} report
 * @returns {string}
 */
export function renderMarkdownReport(report) {
  const verdictLabel =
    report.verdict.status === "pass"
      ? "PASS"
      : report.verdict.status === "fail"
        ? "FAIL"
        : "UNDECIDED (fail-closed)";

  const metricLabels = [
    ["redraw_frame_p95_ms", "Redraw frame time p95 (ms)"],
    ["redraw_dropped_frame_fraction", "Redraw dropped-frame fraction"],
    ["redraw_dsr_p95_ms", "Redraw input/DSR latency p95 (ms)"],
    ["redraw_main_thread_cpu_s", "Redraw main-thread CPU (s)"],
    ["flood_mb_per_s", "Flood throughput (MiB/s)"],
    ["flood_dsr_p95_ms", "Flood input/DSR latency p95 (ms)"],
    ["rss_mib", "Resident memory RSS (MiB)"],
    ["idle_cpu_pct", "Idle CPU (% of 1 core)"],
  ];

  const fmtOpt = (/** @type {number | null | undefined} */ v, d = 4) =>
    typeof v === "number" && Number.isFinite(v) ? v.toFixed(d) : "n/a";

  const lines = [
    "# Stage 1 Live A/B Benchmark Report: GPUI vs Rust-in-WASM (Primary) & xterm.js WebGL (Reference)",
    "",
    `- **Stage 1 Verdict**: **${verdictLabel}**`,
    `- **Primary Shipping Gate**: \`gpui\` vs \`rust-wasm\` (\`crates/waylode-term\` Web Worker + WebGL2/OffscreenCanvas, up to 4 terminals per worker); \`xterm-webgl\` (fallback \`@xterm/xterm\` + \`@xterm/addon-webgl\`) reported as reference arm`,
    `- **Environment**: \`${report.platform}/${report.arch}\` | Display surface: \`${report.display_surface}\` | Live GPU verified: \`${report.live_display_verified}\``,
    `- **GPUI Build**: \`crates/waylode-gpui-term\` (\`gpui = "=${report.gpui_version}"\`, build profile: \`${report.build_profile}\`)`,
    `- **Terminal Host**: \`waylode-ptyd\` (\`PROTOCOL = ${report.ptyd_protocol}\`)`,
    `- **Methodology**: Balanced three-arm interleaved rotation across \`${report.arms.join(", ")}\` (\`N = ${report.runs_per_arm}\` per arm) for \`${report.modes.join(", ")}\``,
    "",
  ];

  if (report.schema_note) {
    lines.push(`> **Schema note**: ${report.schema_note}`, "");
  }

  lines.push(
    "## Stage 1 Gate Verdict",
    "",
    report.verdict.reasons.length === 0
      ? "All Stage 1 live-window gate preconditions, engine verification checks, and primary `gpui` vs `rust-wasm` criteria passed."
      : report.verdict.reasons.map((reason) => `- ${reason}`).join("\n"),
    "",
    "## Median Ratios (GPUI vs Primary `rust-wasm` & Reference `xterm-webgl`)",
    "",
    "| Metric | `gpui` | `rust-wasm` (primary) | `gpui / rust-wasm` | `xterm-webgl` (reference) | `gpui / xterm-webgl` |",
    "| --- | ---: | ---: | ---: | ---: | ---: |",
  );

  for (const [key, label] of metricLabels) {
    const cmp = report.verdict.comparisons[key];
    lines.push(
      `| ${label} | ${fmtOpt(cmp?.gpui_median)} | ${fmtOpt(cmp?.rust_wasm_median)} | ${fmtOpt(cmp?.ratio_vs_rust_wasm)} | ${fmtOpt(cmp?.xterm_webgl_median)} | ${fmtOpt(cmp?.ratio_vs_xterm_webgl)} |`,
    );
  }

  lines.push(
    "",
    "## Aggregated Spread Across Interleaved Runs",
    "",
    "| Metric | Arm | N | min | p25 | median | p75 | iqr | p95 | max |",
    "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
  );

  for (const [key, label] of metricLabels) {
    const trio = report.summary[key] ?? { gpui: null, "rust-wasm": null, "xterm-webgl": null };
    for (const arm of ARMS) {
      lines.push(formatSpreadRow(label, arm, trio[arm] ?? null));
    }
  }

  lines.push(
    "",
    "## Plain-Language GPUI Strengths and Weaknesses (Stage 1 Review)",
    "",
    "### GPUI Strengths",
    "",
    ...report.gpui_tradeoffs.strengths.map((item) => `- ${item}`),
    "",
    "### GPUI Weaknesses & Tradeoffs",
    "",
    ...report.gpui_tradeoffs.weaknesses.map((item) => `- ${item}`),
    "",
    "## Per-Run Measurements",
    "",
    "| Iter | Mode | Arm | Engine | PID | Wall (s) | Main CPU (s) | Proc CPU (s) | RSS (MiB) | Idle CPU (%) | Frame p95 (ms) | Paint n | DSR p95 (ms) | Flood (MiB/s) |",
    "| ---: | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
    ...report.runs.map((r) => {
      const num = (/** @type {number | null | undefined} */ v, d = 2) =>
        typeof v === "number" && Number.isFinite(v) ? v.toFixed(d) : "n/a";
      const engine = r.observed_engine ?? "n/a";
      return `| ${r.iteration} | ${r.mode} | \`${r.arm}\` | \`${engine}\` | ${r.renderer_pid} | ${num(r.wall_s, 2)} | ${num(r.main_thread_cpu_s, 3)} | ${num(r.process_cpu_s, 3)} | ${num(r.rss_mib, 2)} | ${num(r.idle_cpu_pct, 3)} | ${num(r.frame_p95_ms, 2)} | ${r.frame_intervals ?? "n/a"} | ${num(r.dsr_p95_ms, 2)} | ${num(r.mb_per_s, 2)} |`;
    }),
    "",
    "## Reproducing",
    "",
    "```bash",
    "node scripts/stage1-ab-bench.mjs --runs 7",
    "```",
    "",
  );
  return lines.join("\n");
}

// ---------------------------------------------------------------------------
// Workload Child (runs INSIDE each live waylode-ptyd PTY session)
// ---------------------------------------------------------------------------

/**
 * @param {NodeJS.ReadStream} stdin
 * @param {NodeJS.WriteStream} stdout
 */
function createDsrProbe(stdin, stdout) {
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
  const send = () => {
    pending.push(performance.now());
    stdout.write(DSR);
  };
  const timer = setInterval(send, DSR_EVERY_MS);
  return {
    samples,
    async drain() {
      clearInterval(timer);
      send();
      const deadline = performance.now() + DSR_DRAIN_MS;
      while (pending.length > 0 && performance.now() < deadline) {
        await new Promise((resolve) => setTimeout(resolve, 5));
      }
      stdin.off("data", onData);
      return pending.length;
    },
  };
}

/**
 * @param {NodeJS.ReadStream} stdin
 * @param {NodeJS.WriteStream} stdout
 */
function createFrameProbeDriver(stdin, stdout) {
  let buffer = "";
  /** @type {Record<string, number>[]} */
  const replies = [];
  /** @param {Buffer} chunk */
  const onData = (chunk) => {
    buffer += chunk.toString("latin1");
    const found = parseFrameReplies(buffer);
    if (found.length > 0) {
      replies.push(...found);
      buffer = buffer.slice(buffer.lastIndexOf("\u0007") + 1);
    }
    if (buffer.length > 4096) buffer = buffer.slice(-512);
  };
  stdin.on("data", onData);
  return {
    /** @param {number} [periodMs] */
    start(periodMs) {
      stdout.write(
        `\u001b]${FRAME_PROBE_OSC};frames-start${periodMs ? `;period=${periodMs.toFixed(2)}` : ""}\u0007`,
      );
    },
    /** @returns {Promise<Record<string, number> | null>} */
    async stop() {
      const before = replies.length;
      stdout.write(`\u001b]${FRAME_PROBE_OSC};frames-stop\u0007`);
      const deadline = performance.now() + FRAME_REPLY_MS;
      while (replies.length === before && performance.now() < deadline) {
        await new Promise((resolve) => setTimeout(resolve, 5));
      }
      return replies.length > before ? replies[replies.length - 1] : null;
    },
    close() {
      stdin.off("data", onData);
    },
  };
}

/**
 * Performs a bounded `DSR` (`CSI 6 n`) live-readiness handshake on the PTY so
 * workload probes never begin before the renderer has completed live attach
 * (and, for `waylode-gpui-term`, finished `feed_replay`, which suppresses VT
 * query replies during historical replay).
 *
 * Positions the cursor at `(2, 3)` before each `DSR` probe and ignores
 * `CSI 1 ; 1 R` (`HOME_REPORT`) replies because `waylode-ptyd`'s
 * `cursor_query.rs` synthesizes `\x1b[1;1R` whenever no live terminal view is
 * attached yet. Only a real attached terminal emulator moves the cursor and
 * reports a non-home position (`\x1b[2;3R`).
 *
 * After the first live `CPR` reply arrives, briefly drains any in-flight
 * duplicate reply during `settleMs` so stale replies cannot skew the
 * subsequent `createDsrProbe` or `createFrameProbeDriver` measurements.
 *
 * @param {import("node:events").EventEmitter} stdin
 * @param {{ write: (chunk: string) => unknown }} stdout
 * @param {{ timeoutMs?: number, probeIntervalMs?: number, settleMs?: number }} [options]
 * @returns {Promise<{ ready: true, replies: number, elapsedMs: number }>}
 */
export async function waitForLiveDsrReady(stdin, stdout, options = {}) {
  const timeoutMs = options.timeoutMs ?? 20_000;
  const probeIntervalMs = options.probeIntervalMs ?? 50;
  const settleMs = options.settleMs ?? 30;
  const start = performance.now();
  const deadline = start + timeoutMs;
  let replies = 0;
  let buffer = "";
  const liveProbe = `\u001b[2;3H${DSR}`;

  /** @param {Buffer | string} chunk */
  const onData = (chunk) => {
    buffer += Buffer.isBuffer(chunk) ? chunk.toString("latin1") : String(chunk);
    const re = /\u001b\[(\d+);(\d+)R/g;
    let lastEnd = 0;
    let match;
    while ((match = re.exec(buffer)) !== null) {
      const row = Number(match[1]);
      const col = Number(match[2]);
      if (row !== 1 || col !== 1) {
        replies += 1;
      }
      lastEnd = match.index + match[0].length;
    }
    if (lastEnd > 0) {
      buffer = buffer.slice(lastEnd);
    }
    if (buffer.length > 1024) buffer = buffer.slice(-128);
  };

  stdin.on("data", onData);
  try {
    while (performance.now() < deadline) {
      stdout.write(liveProbe);
      const nextProbe = Math.min(deadline, performance.now() + probeIntervalMs);
      while (replies === 0 && performance.now() < nextProbe) {
        await new Promise((resolve) => setTimeout(resolve, 5));
      }
      if (replies > 0) {
        if (settleMs > 0) {
          await new Promise((resolve) => setTimeout(resolve, settleMs));
        }
        stdout.write("\u001b[H");
        return {
          ready: true,
          replies,
          elapsedMs: round4(performance.now() - start),
        };
      }
    }
    throw new Error(
      `Timed out after ${timeoutMs}ms waiting for live DSR readiness handshake from attached terminal renderer`,
    );
  } finally {
    stdin.off("data", onData);
  }
}

/**
 * Queries the attached terminal's mounted engine (`rust` or `xterm`) via
 * `OSC 7700 ; engine BEL` so the harness can verify `data-engine` and fail
 * closed on silent fallback or mislabeling.
 *
 * @param {import("node:events").EventEmitter} stdin
 * @param {{ write: (chunk: string) => unknown }} stdout
 * @param {{ timeoutMs?: number }} [options]
 * @returns {Promise<ObservedEngine | null>}
 */
export async function queryObservedEngine(stdin, stdout, options = {}) {
  const timeoutMs = options.timeoutMs ?? 1_500;
  let buffer = "";
  /** @type {ObservedEngine | null} */
  let observed = null;
  /** @param {Buffer | string} chunk */
  const onData = (chunk) => {
    buffer += Buffer.isBuffer(chunk) ? chunk.toString("latin1") : String(chunk);
    const found = parseEngineReplies(buffer);
    if (found.length > 0) {
      observed = found[found.length - 1];
      buffer = buffer.slice(buffer.lastIndexOf("\u0007") + 1);
    }
    if (buffer.length > 4096) buffer = buffer.slice(-512);
  };
  stdin.on("data", onData);
  try {
    stdout.write(`\u001b]${FRAME_PROBE_OSC};engine\u0007`);
    const deadline = performance.now() + timeoutMs;
    while (observed === null && performance.now() < deadline) {
      await new Promise((resolve) => setTimeout(resolve, 5));
    }
    return observed;
  } finally {
    stdin.off("data", onData);
  }
}

/**
 * Runs inside the live `waylode-ptyd` PTY slave for one `(mode, arm)` run.
 * @param {Record<string, string>} args
 */
async function runWorkloadChild(args) {
  const mode = args.mode;
  const arm = args.arm;
  const resultFile = args.resultFile;
  if (!resultFile) throw new Error("--workload-child requires --result-file <path>");
  const { stdin, stdout } = process;
  if (!stdin.isTTY || !stdout.isTTY) {
    throw new Error("--workload-child must run inside a live PTY session");
  }
  const cols = Number(args.cols ?? stdout.columns ?? 80);
  const rows = Number(args.rows ?? stdout.rows ?? 24);
  const seconds = Number(args.seconds ?? (mode === "idle" ? 30 : 15));
  const hz = Number(args.hz ?? 60);
  const mib = Number(args.mib ?? 50);

  stdin.setRawMode(true);
  stdin.resume();

  /** @type {Record<string, unknown>} */
  let payload = {};
  try {
    const probeEngine = async () =>
      arm === "gpui" ? "gpui" : await queryObservedEngine(stdin, stdout);

    if (mode === "redraw") {
      // Wait for live renderer attach and post-replay DSR reply before calibrating.
      await waitForLiveDsrReady(stdin, stdout);
      const initialEngine = await probeEngine();
      const calProbe = createFrameProbeDriver(stdin, stdout);
      calProbe.start();
      await new Promise((resolve) => setTimeout(resolve, FRAME_CALIBRATE_MS));
      const calReply = await calProbe.stop();
      calProbe.close();
      const periodMs = calReply && calReply.n > 0 && calReply.p50 > 0 ? calReply.p50 : null;

      stdout.write("\u001b[?1049h\u001b[?25l");
      const frameProbe = createFrameProbeDriver(stdin, stdout);
      frameProbe.start(periodMs ?? undefined);
      const dsr = createDsrProbe(stdin, stdout);
      const period = 1000 / hz;
      const start = performance.now();
      let written = 0;
      let skipped = 0;
      let bytes = 0;
      let blocked = false;
      stdout.on("drain", () => {
        blocked = false;
      });
      for (let idx = 0; ; idx += 1) {
        const due = start + idx * period;
        if (due - start >= seconds * 1000) break;
        const wait = due - performance.now();
        if (wait > 0) await new Promise((resolve) => setTimeout(resolve, wait));
        if (blocked) {
          skipped += 1;
          continue;
        }
        const text = buildRedrawFrame(idx, cols, rows);
        bytes += Buffer.byteLength(text);
        written += 1;
        if (!stdout.write(text)) blocked = true;
      }
      const lost = await dsr.drain();
      const wallS = (performance.now() - start) / 1000;
      const paced = await frameProbe.stop();
      frameProbe.close();
      const finalEngine = arm === "gpui" ? "gpui" : await queryObservedEngine(stdin, stdout);
      const observedEngine = finalEngine ?? initialEngine;
      stdout.write("\u001b[?25h\u001b[?1049l");

      const dsrSorted = [...dsr.samples].sort((a, b) => a - b);
      payload = {
        observed_engine: observedEngine,
        wall_s: round4(wallS),
        cols,
        rows,
        hz,
        frames_written: written,
        frames_skipped: skipped,
        bytes,
        dsr_n: dsrSorted.length,
        dsr_lost: lost,
        dsr_p50_ms: dsrSorted.length ? round4(percentileSorted(dsrSorted, 0.5)) : null,
        dsr_p95_ms: dsrSorted.length ? round4(percentileSorted(dsrSorted, 0.95)) : null,
        frame_intervals: paced?.n ?? 0,
        frame_period_ms: paced?.period ?? periodMs,
        frame_p50_ms: paced?.p50 ?? null,
        frame_p95_ms: paced?.p95 ?? null,
        dropped_frame_fraction: paced?.fraction ?? null,
      };
    } else if (mode === "flood") {
      await waitForLiveDsrReady(stdin, stdout);
      const initialEngine = await probeEngine();
      const targetBytes = mib * 1024 * 1024;
      const dsr = createDsrProbe(stdin, stdout);
      const start = performance.now();
      let bytes = 0;
      for (let n = 0; bytes < targetBytes; n += 1) {
        const line = `\u001b[3${n % 7}m${String(n).padStart(9, "0")} ${"flood ".repeat(11)}\u001b[0m\r\n`;
        bytes += Buffer.byteLength(line);
        if (!stdout.write(line)) {
          await new Promise((resolve) => stdout.once("drain", resolve));
        }
      }
      const lost = await dsr.drain();
      const wallS = (performance.now() - start) / 1000;
      const finalEngine = arm === "gpui" ? "gpui" : await queryObservedEngine(stdin, stdout);
      const dsrSorted = [...dsr.samples].sort((a, b) => a - b);
      payload = {
        observed_engine: finalEngine ?? initialEngine,
        wall_s: round4(wallS),
        bytes,
        mb_per_s: round4(bytes / (1024 * 1024) / Math.max(wallS, 0.001)),
        dsr_n: dsrSorted.length,
        dsr_lost: lost,
        dsr_p50_ms: dsrSorted.length ? round4(percentileSorted(dsrSorted, 0.5)) : null,
        dsr_p95_ms: dsrSorted.length ? round4(percentileSorted(dsrSorted, 0.95)) : null,
      };
    } else if (mode === "idle") {
      await waitForLiveDsrReady(stdin, stdout);
      const initialEngine = await probeEngine();
      stdout.write(`stage1-ab idle (${seconds}s)\r\n`);
      const start = performance.now();
      await new Promise((resolve) => setTimeout(resolve, seconds * 1000));
      const finalEngine = arm === "gpui" ? "gpui" : await queryObservedEngine(stdin, stdout);
      payload = {
        observed_engine: finalEngine ?? initialEngine,
        wall_s: round4((performance.now() - start) / 1000),
      };
    } else {
      throw new Error(`Unknown workload mode: ${mode}`);
    }
  } finally {
    stdin.setRawMode(false);
    stdin.pause();
  }

  writeFileSync(resultFile, `${JSON.stringify(payload)}\n`, "utf8");
}

// ---------------------------------------------------------------------------
// Live xterm.js WebGL HTTP + RFC 6455 WebSocket bridge to waylode-ptyd
// ---------------------------------------------------------------------------

/**
 * Encodes a server-to-client RFC 6455 WebSocket frame (unmasked).
 * @param {number} opcode 0x1 text, 0x2 binary, 0x8 close
 * @param {Buffer} data
 */
function encodeWsFrame(opcode, data) {
  const len = data.length;
  /** @type {Buffer} */
  let header;
  if (len < 126) {
    header = Buffer.from([0x80 | opcode, len]);
  } else if (len < 65536) {
    header = Buffer.allocUnsafe(4);
    header[0] = 0x80 | opcode;
    header[1] = 126;
    header.writeUInt16BE(len, 2);
  } else {
    header = Buffer.allocUnsafe(10);
    header[0] = 0x80 | opcode;
    header[1] = 127;
    header.writeBigUInt64BE(BigInt(len), 2);
  }
  return Buffer.concat([header, data]);
}

/**
 * Starts a local HTTP + WebSocket bridge that mounts `@xterm/xterm` +
 * `@xterm/addon-webgl` + `OSC 7700` frameProbe in a live browser window and
 * bridges directly to `waylode-ptyd` `PROTOCOL = 6` over `socketPath`.
 * @param {string} socketPath
 * @param {number} cols
 * @param {number} rows
 */
export async function startXtermWebglBridge(socketPath, cols, rows) {
  const xtermJs = path.join(REPO_ROOT, "node_modules", "@xterm", "xterm", "lib", "xterm.js");
  const xtermCss = path.join(REPO_ROOT, "node_modules", "@xterm", "xterm", "css", "xterm.css");
  const webglJs = path.join(
    REPO_ROOT,
    "node_modules",
    "@xterm",
    "addon-webgl",
    "lib",
    "addon-webgl.js",
  );
  if (!existsSync(xtermJs) || !existsSync(webglJs)) {
    throw new Error("Missing @xterm/xterm or @xterm/addon-webgl in node_modules; run bun install first");
  }

  const html = `<!doctype html>
<html>
<head>
  <meta charset="utf-8" />
  <title>Waylode Stage 1 A/B - xterm.js WebGL</title>
  <link rel="stylesheet" href="/xterm.css" />
  <style>html,body,#term{margin:0;padding:0;width:100vw;height:100vh;background:#0d1117;overflow:hidden;}</style>
</head>
<body>
  <div id="term"></div>
  <script src="/xterm.js"></script>
  <script src="/addon-webgl.js"></script>
  <script>
    const params = new URLSearchParams(location.search);
    const session = params.get("session");
    const term = new Terminal({ cols: ${cols}, rows: ${rows}, scrollback: 4000, allowProposedApi: true });
    term.open(document.getElementById("term"));
    const webgl = new WebglAddon.WebglAddon();
    term.loadAddon(webgl);

    const ws = new WebSocket("ws://" + location.host + "/ws?session=" + encodeURIComponent(session));
    ws.binaryType = "arraybuffer";

    // OSC 7700 frame probe matching src/lib/diagnostics/frameProbe.ts
    let rafId = null, intervals = [], lastTs = null, periodOverride = undefined;
    const tick = (ts) => {
      rafId = null;
      if (lastTs !== null) intervals.push(ts - lastTs);
      lastTs = ts;
      rafId = requestAnimationFrame(tick);
    };
    term.parser.registerOscHandler(${FRAME_PROBE_OSC}, (data) => {
      const [cmd, ...fields] = data.split(";");
      if (cmd === "engine") {
        ws.send(new TextEncoder().encode("\\u001b]${FRAME_PROBE_OSC};engine;engine=xterm\\u0007"));
        return true;
      }
      if (cmd === "frames-start") {
        if (rafId !== null) cancelAnimationFrame(rafId);
        intervals = []; lastTs = null;
        const pField = fields.find((f) => f.startsWith("period="));
        periodOverride = pField ? Number(pField.slice(7)) : undefined;
        rafId = requestAnimationFrame(tick);
        return true;
      }
      if (cmd === "frames-stop") {
        if (rafId !== null) cancelAnimationFrame(rafId);
        rafId = null;
        let body = "n=0";
        if (intervals.length > 0) {
          const sorted = [...intervals].sort((a, b) => a - b);
          const q = (p) => sorted[Math.min(sorted.length - 1, Math.floor(p * sorted.length))];
          const p50 = q(0.5);
          const period = Number.isFinite(periodOverride) && periodOverride > 0 ? periodOverride : p50;
          const dropped = intervals.filter((v) => v > 1.5 * period).length;
          const ms = intervals.reduce((a, b) => a + b, 0);
          body = [
            "n=" + intervals.length,
            "dropped=" + dropped,
            "fraction=" + (dropped / intervals.length).toFixed(4),
            "period=" + period.toFixed(2),
            "p50=" + p50.toFixed(2),
            "p95=" + q(0.95).toFixed(2),
            "ms=" + Math.round(ms),
          ].join(";");
        }
        ws.send(new TextEncoder().encode("\\u001b]${FRAME_PROBE_OSC};frames;" + body + "\\u0007"));
        return true;
      }
      return false;
    });

    term.onData((data) => {
      if (ws.readyState === WebSocket.OPEN) ws.send(new TextEncoder().encode(data));
    });
    ws.onmessage = (ev) => {
      const chunk = new Uint8Array(ev.data);
      const byteLength = chunk.byteLength;
      term.write(chunk, () => {
        if (ws.readyState === WebSocket.OPEN && byteLength > 0) {
          ws.send(JSON.stringify({ op: "ack", bytes: byteLength }));
        }
      });
    };
  </script>
</body>
</html>`;

  const server = createServer((req, res) => {
    const urlPath = (req.url ?? "/").split("?")[0];
    if (urlPath === "/xterm.js") {
      res.writeHead(200, { "content-type": "application/javascript" });
      res.end(readFileSync(xtermJs));
      return;
    }
    if (urlPath === "/xterm.css") {
      res.writeHead(200, { "content-type": "text/css" });
      res.end(readFileSync(xtermCss));
      return;
    }
    if (urlPath === "/addon-webgl.js") {
      res.writeHead(200, { "content-type": "application/javascript" });
      res.end(readFileSync(webglJs));
      return;
    }
    res.writeHead(200, { "content-type": "text/html; charset=utf-8" });
    res.end(html);
  });

  /** @type {Set<PtydUnixClient>} */
  const activeClients = new Set();
  /** @type {Set<import("node:stream").Duplex>} */
  const activeSockets = new Set();
  /** @type {Set<(err: Error) => void>} */
  const errorListeners = new Set();
  /** @type {Error | null} */
  let lastError = null;

  server.on("upgrade", (req, socket) => {
    const key = req.headers["sec-websocket-key"];
    if (typeof key !== "string") {
      socket.destroy();
      return;
    }
    activeSockets.add(socket);
    const accept = createHash("sha1").update(key + WS_GUID).digest("base64");
    socket.write(
      "HTTP/1.1 101 Switching Protocols\r\n" +
        "Upgrade: websocket\r\n" +
        "Connection: Upgrade\r\n" +
        `Sec-WebSocket-Accept: ${accept}\r\n\r\n`,
    );

    const parsedUrl = new URL(req.url ?? "/ws", "http://127.0.0.1");
    const sessionId = parsedUrl.searchParams.get("session") ?? "";
    /** @type {PtydUnixClient | null} */
    let ptydClient = null;
    let socketClosed = false;
    /** @type {Buffer} */
    let wsBuf = Buffer.alloc(0);

    PtydUnixClient.connect(socketPath, "stage1-ab-xterm-webgl")
      .then(async (client) => {
        if (socketClosed) {
          await client.close();
          return;
        }
        ptydClient = client;
        activeClients.add(client);
        void client.closedPromise.then(() => {
          activeClients.delete(client);
        });
        client.onFrame((frame, payload) => {
          if (frame.kind === "output" && frame.session === sessionId && payload.length > 0) {
            socket.write(encodeWsFrame(0x2, payload));
          } else if (
            (frame.kind === "end" && frame.session === sessionId) ||
            (frame.kind === "exit" &&
              typeof frame.ended === "object" &&
              frame.ended !== null &&
              /** @type {{ payload?: { id?: string } }} */ (frame.ended).payload?.id === sessionId)
          ) {
            socket.write(encodeWsFrame(0x8, Buffer.alloc(0)));
            socket.end();
          }
        });
        await client.request({ op: "attach", session: sessionId, rows, cols });
      })
      .catch(async (err) => {
        const error = err instanceof Error ? err : new Error(String(err));
        process.stderr.write(
          `[stage1-ab xterm-webgl bridge] failed to connect/attach session '${sessionId}': ${error.message}\n`,
        );
        lastError = error;
        for (const listener of errorListeners) listener(error);
        if (ptydClient) {
          await ptydClient.close();
          ptydClient = null;
        }
        socket.destroy();
      });

    socket.on("data", (chunk) => {
      wsBuf = wsBuf.length === 0 ? chunk : Buffer.concat([wsBuf, chunk]);
      while (wsBuf.length >= 2) {
        const opcode = wsBuf[0] & 0x0f;
        const masked = (wsBuf[1] & 0x80) !== 0;
        let payloadLen = wsBuf[1] & 0x7f;
        let offset = 2;
        if (payloadLen === 126) {
          if (wsBuf.length < 4) return;
          payloadLen = wsBuf.readUInt16BE(2);
          offset = 4;
        } else if (payloadLen === 127) {
          if (wsBuf.length < 10) return;
          payloadLen = Number(wsBuf.readBigUInt64BE(2));
          offset = 10;
        }
        const maskLen = masked ? 4 : 0;
        if (wsBuf.length < offset + maskLen + payloadLen) return;
        const mask = masked ? wsBuf.subarray(offset, offset + 4) : null;
        const payload = Buffer.from(wsBuf.subarray(offset + maskLen, offset + maskLen + payloadLen));
        wsBuf = wsBuf.subarray(offset + maskLen + payloadLen);
        if (mask) {
          for (let i = 0; i < payload.length; i += 1) payload[i] ^= mask[i & 3];
        }
        if (opcode === 0x8) {
          socket.end();
          return;
        }
        if (opcode === 0x1 && ptydClient && payload.length > 0) {
          let handledControl = false;
          try {
            const msg = JSON.parse(payload.toString("utf8"));
            if (msg && msg.op === "ack" && typeof msg.bytes === "number" && msg.bytes > 0) {
              handledControl = true;
              void ptydClient
                .request({ op: "ack", session: sessionId, bytes: msg.bytes })
                .catch(() => {});
            }
          } catch {
            // Not JSON control frame; treat as raw terminal text input below.
          }
          if (!handledControl) {
            void ptydClient.request({ op: "write", session: sessionId }, payload).catch(() => {});
          }
        } else if (opcode === 0x2 && ptydClient && payload.length > 0) {
          void ptydClient.request({ op: "write", session: sessionId }, payload).catch(() => {});
        }
      }
    });

    socket.on("close", () => {
      socketClosed = true;
      activeSockets.delete(socket);
      if (ptydClient) {
        void ptydClient.close();
      }
    });
  });

  /**
   * Closes all active `waylode-ptyd` bridge clients and destroys any open
   * upgraded WebSockets so the single `waylode-ptyd` slot is released cleanly.
   */
  const closeActiveClients = async () => {
    const clients = [...activeClients];
    for (const socket of [...activeSockets]) {
      socket.destroy();
    }
    activeSockets.clear();
    await Promise.all(clients.map((client) => client.close()));
    activeClients.clear();
  };

  await new Promise((resolve) => server.listen(0, "127.0.0.1", () => resolve(undefined)));
  const addr = server.address();
  const port = typeof addr === "object" && addr ? addr.port : 0;
  return {
    port,
    closeActiveClients,
    /** @param {(err: Error) => void} listener */
    onError: (listener) => {
      errorListeners.add(listener);
      return () => {
        errorListeners.delete(listener);
      };
    },
    clearError: () => {
      lastError = null;
    },
    getLastError: () => lastError,
    close: async () => {
      await closeActiveClients();
      await new Promise((resolve) => server.close(() => resolve(undefined)));
    },
  };
}

// ---------------------------------------------------------------------------
// Live Orchestrator
// ---------------------------------------------------------------------------

/** @param {string[]} argv */
function parseCliArgs(argv) {
  /** @type {Record<string, string>} */
  const args = {
    runs: String(MIN_RUNS),
    modes: MODES.join(","),
    seconds: "15",
    idleSeconds: "30",
    hz: "60",
    mib: "50",
    cols: "80",
    rows: "24",
    jsonOut: DEFAULT_JSON_OUT,
    mdOut: DEFAULT_MD_OUT,
  };
  for (let i = 0; i < argv.length; i += 1) {
    const key = argv[i];
    if (key === "--help" || key === "-h") {
      args.help = "true";
      continue;
    }
    if (key === "--workload-child" || key === "--skip-build" || key === "--no-agent") {
      args[key.slice(2).replace(/-([a-z])/g, (_, c) => c.toUpperCase())] = "true";
      continue;
    }
    if (key === "--xterm-browser") {
      const next = argv[i + 1];
      if (next === undefined || next.startsWith("--")) {
        args.xtermBrowser = "true";
      } else {
        args.xtermBrowser = next;
        i += 1;
      }
      continue;
    }
    const value = argv[i + 1];
    if (!key.startsWith("--") || value === undefined) {
      throw new Error(`expected --name value, got ${key}`);
    }
    args[key.slice(2).replace(/-([a-z])/g, (_, c) => c.toUpperCase())] = value;
    i += 1;
  }
  return args;
}

/** @param {string} gpuiBin */
function readGpuiBuildInfo(gpuiBin) {
  const out = execFileSync(gpuiBin, ["--build-info"], { encoding: "utf8" }).trim();
  return /** @type {{ build_profile: string, gpui_version: string, ptyd_protocol: number }} */ (
    JSON.parse(out)
  );
}

/** @param {string | undefined} override @returns {string} */
function resolveTauriBinary(override) {
  if (override) {
    if (!existsSync(override)) {
      throw new Error(`Tauri Waylode binary not found at ${override}`);
    }
    return override;
  }
  const candidates = [
    path.join(REPO_ROOT, "src-tauri", "target", "release", "waylode"),
    ...(process.platform === "darwin"
      ? [
          path.join(
            REPO_ROOT,
            "src-tauri",
            "target",
            "release",
            "bundle",
            "macos",
            "Waylode.app",
            "Contents",
            "MacOS",
            "waylode",
          ),
        ]
      : []),
    path.join(REPO_ROOT, "src-tauri", "target", "debug", "waylode"),
  ];
  for (const candidate of candidates) {
    if (existsSync(candidate)) return candidate;
  }
  throw new Error(
    `Waylode Tauri binary not found at ${candidates[0]}; build it with 'bun run build && cargo build --manifest-path src-tauri/Cargo.toml --release --bin waylode' or pass --tauri-bin <path> (or --xterm-browser <path> for standalone browser fallback)`,
  );
}

/**
 * Snapshots existing WebKit renderer PIDs so macOS WKWebView XPC discovery
 * only matches the process spawned for the current run.
 * @returns {Set<number>}
 */
function snapshotWebKitRendererPids() {
  const pids = new Set();
  try {
    const psOut = execFileSync("ps", ["-eo", "pid=,ppid=,comm=,args="], { encoding: "utf8" });
    for (const rawLine of psOut.split("\n")) {
      const line = rawLine.trim();
      if (!line) continue;
      const match = /^(\d+)\s+(\d+)\s+(\S+)\s*(.*)$/.exec(line);
      if (!match) continue;
      const comm = match[3];
      const args = match[4] || comm;
      if (
        args.includes("WebKit.WebContent") ||
        comm.includes("WebKitWebProcess") ||
        args.includes("WebKitWebProcess")
      ) {
        pids.add(Number(match[1]));
      }
    }
  } catch {
    // Best-effort snapshot.
  }
  return pids;
}

/** @param {string | undefined} override @returns {string} */
function findLiveBrowserBinary(override) {
  if (override) return override;
  const candidates =
    process.platform === "darwin"
      ? [
          "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
          "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ]
      : ["/usr/bin/google-chrome", "/usr/bin/chromium", "/usr/bin/chromium-browser"];
  for (const candidate of candidates) {
    if (existsSync(candidate)) return candidate;
  }
  throw new Error(
    "Could not find a live Chromium/Chrome binary for xterm-webgl arm; pass --xterm-browser <path> or --xterm-pid <pid>",
  );
}

/** @param {string | undefined} override @returns {string} */
function resolvePtydBinary(override) {
  if (override) return override;
  const releaseBin = path.join(REPO_ROOT, "src-tauri", "target", "release", "waylode-ptyd");
  if (existsSync(releaseBin)) return releaseBin;
  const debugBin = path.join(REPO_ROOT, "src-tauri", "target", "debug", "waylode-ptyd");
  if (existsSync(debugBin)) return debugBin;
  throw new Error(
    `waylode-ptyd binary not found at ${releaseBin}; build it with 'cargo build --manifest-path src-tauri/Cargo.toml --release --bin waylode-ptyd' or pass --ptyd-bin <path>`,
  );
}

/**
 * Tracks a spawned child process's exit status and captures bounded stderr so
 * callers can fail fast with full diagnostics if the child exits early.
 * @param {import("node:child_process").ChildProcess} proc
 * @param {string} label
 * @param {number} [maxStderrBytes]
 */
export function createChildProcessMonitor(proc, label, maxStderrBytes = 65_536) {
  let stderr = "";
  let exited = proc.exitCode !== null || proc.signalCode !== null;
  /** @type {number | null} */
  let code = proc.exitCode;
  /** @type {NodeJS.Signals | null} */
  let signal = proc.signalCode;
  /** @type {Set<() => void>} */
  const exitListeners = new Set();

  if (proc.stderr) {
    proc.stderr.on("data", (chunk) => {
      if (stderr.length >= maxStderrBytes) return;
      const text = Buffer.isBuffer(chunk) ? chunk.toString("utf8") : String(chunk);
      stderr += text.slice(0, maxStderrBytes - stderr.length);
    });
  }

  proc.once("exit", (exitCode, exitSignal) => {
    exited = true;
    code = exitCode;
    signal = exitSignal;
    for (const listener of exitListeners) listener();
    exitListeners.clear();
  });

  const formatExitError = (/** @type {string} */ context) => {
    const status =
      code !== null ? `exit code ${code}` : signal !== null ? `signal ${signal}` : "unknown status";
    const trimmed = stderr.trim();
    const detail = trimmed ? `\nCaptured stderr:\n${trimmed}` : "";
    return new Error(`${label} exited unexpectedly (${status}) while ${context}${detail}`);
  };

  return {
    label,
    isExited: () => exited,
    getCode: () => code,
    getSignal: () => signal,
    getStderr: () => stderr,
    formatExitError,
    /** @param {() => void} listener */
    onExit: (listener) => {
      if (exited) {
        listener();
        return () => {};
      }
      exitListeners.add(listener);
      return () => {
        exitListeners.delete(listener);
      };
    },
  };
}

/**
 * Terminates a child process cleanly with `SIGTERM`, escalating to `SIGKILL`
 * if it does not exit within `sigtermTimeoutMs`, and waits for process exit so
 * any held `waylode-ptyd` socket is closed before the next iteration reconnects.
 * @param {import("node:child_process").ChildProcess} proc
 * @param {{ sigtermTimeoutMs?: number, sigkillTimeoutMs?: number }} [options]
 */
export async function terminateChildProcess(proc, options = {}) {
  if (proc.exitCode !== null || proc.signalCode !== null) return;
  const sigtermTimeoutMs = options.sigtermTimeoutMs ?? 3_000;
  const sigkillTimeoutMs = options.sigkillTimeoutMs ?? 2_000;

  /** @param {number} ms */
  const waitExit = (ms) =>
    new Promise((resolve) => {
      if (proc.exitCode !== null || proc.signalCode !== null) {
        resolve(true);
        return;
      }
      const timer = setTimeout(() => {
        proc.off("exit", onExit);
        resolve(false);
      }, ms);
      const onExit = () => {
        clearTimeout(timer);
        resolve(true);
      };
      proc.once("exit", onExit);
    });

  try {
    proc.kill("SIGTERM");
  } catch {
    return;
  }
  if (await waitExit(sigtermTimeoutMs)) return;

  try {
    proc.kill("SIGKILL");
  } catch {
    return;
  }
  await waitExit(sigkillTimeoutMs);
}

/**
 * Waits for `filePath` to appear on disk up to `timeoutMs`, rejecting early if
 * a monitored renderer process exits before `filePath` appears or if the
 * `xterm-webgl` bridge reports a `waylode-ptyd` connection/attach error.
 * @param {string} filePath
 * @param {number} timeoutMs
 * @param {{
 *   processMonitor?: ReturnType<typeof createChildProcessMonitor> | null,
 *   bridge?: {
 *     onError: (listener: (err: Error) => void) => () => void,
 *     getLastError: () => Error | null,
 *   } | null,
 * }} [options]
 */
export async function waitForFileOrAbort(filePath, timeoutMs, options = {}) {
  const { processMonitor = null, bridge = null } = options;
  /** @type {Error | null} */
  let bridgeErr = bridge?.getLastError() ?? null;
  const unsubBridge = bridge
    ? bridge.onError((err) => {
        if (!bridgeErr) bridgeErr = err;
      })
    : () => {};

  const deadline = Date.now() + timeoutMs;
  try {
    while (Date.now() < deadline) {
      if (existsSync(filePath)) return;
      if (bridgeErr) {
        throw new Error(
          `xterm-webgl bridge failed before ${filePath} appeared: ${bridgeErr.message}`,
        );
      }
      if (processMonitor?.isExited()) {
        throw processMonitor.formatExitError(`waiting for ${filePath}`);
      }
      await new Promise((resolve) => setTimeout(resolve, 100));
    }
    if (existsSync(filePath)) return;
    if (bridgeErr) {
      throw new Error(
        `xterm-webgl bridge failed before ${filePath} appeared: ${bridgeErr.message}`,
      );
    }
    throw new Error(`Timed out waiting for ${filePath}`);
  } finally {
    unsubBridge();
  }
}

/**
 * Waits for `filePath` to appear on disk up to `timeoutMs`.
 * @param {string} filePath
 * @param {number} timeoutMs
 */
async function waitForFile(filePath, timeoutMs) {
  await waitForFileOrAbort(filePath, timeoutMs);
}

/**
 * Validates live-suite CLI options before launching any renderer.
 *
 * Refuses `--xterm-browser` whenever the `rust-wasm` arm is included because
 * `startXtermWebglBridge` mounts only raw `@xterm/xterm` and `@xterm/addon-webgl`
 * and cannot run or claim a `rust-wasm` (`crates/waylode-term`) baseline.
 *
 * @param {Record<string, string>} args
 * @param {readonly Stage1Arm[]} [arms]
 */
export function validateLiveSuiteOptions(args, arms = ARMS) {
  if (args.xtermBrowser && arms.includes("rust-wasm")) {
    throw new Error(
      "Cannot use --xterm-browser with the 'rust-wasm' arm: startXtermWebglBridge mounts only raw @xterm/xterm + @xterm/addon-webgl and cannot claim a rust-wasm (crates/waylode-term) baseline. Run against the shipping Waylode Tauri binary (--tauri-bin <path> or default src-tauri/target/release/waylode) so both rust-wasm and xterm-webgl arms are pinned and verified.",
    );
  }
}

/**
 * Polls `ps` to discover the renderer PID for an arm.
 * @param {Stage1Arm} arm
 * @param {{
 *   parentPid?: number,
 *   sessionHint?: string,
 *   preferredPid?: number,
 *   excludePids?: Iterable<number>,
 *   allowUnparentedWebKit?: boolean,
 * }} options
 * @param {number} timeoutMs
 * @param {ReturnType<typeof createChildProcessMonitor> | null} [processMonitor]
 */
async function waitForRendererPid(arm, options, timeoutMs, processMonitor = null) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (processMonitor?.isExited()) {
      throw processMonitor.formatExitError(`discovering renderer PID for arm '${arm}'`);
    }
    const psOut = execFileSync("ps", ["-eo", "pid=,ppid=,comm=,args="], { encoding: "utf8" });
    const pid = discoverRendererPid(arm, psOut, options);
    if (pid !== null) return pid;
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  throw new Error(`Timed out discovering renderer PID for arm '${arm}'`);
}

/**
 * Runs the full interleaved live-window three-arm suite over `waylode-ptyd`.
 * @param {Record<string, string>} args
 */
async function runLiveSuite(args) {
  validateLiveSuiteOptions(args, ARMS);

  const display = detectLiveDisplay();
  if (!display.ok) {
    throw new Error(
      `Aborting Stage 1 live A/B benchmark: ${display.reason}. Headless runs cannot satisfy Stage 1 live frame-time gates.`,
    );
  }

  const runs = Number(args.runs);
  if (!Number.isInteger(runs) || runs < MIN_RUNS) {
    throw new Error(`--runs must be an integer >= ${MIN_RUNS} (got ${args.runs})`);
  }
  const modes = /** @type {("redraw" | "flood" | "idle")[]} */ (
    args.modes.split(",").map((m) => m.trim())
  );
  for (const mode of modes) {
    if (!MODES.includes(mode)) throw new Error(`Invalid mode '${mode}'; expected ${MODES.join(", ")}`);
  }

  const cols = Number(args.cols);
  const rows = Number(args.rows);
  const ptydBin = resolvePtydBinary(args.ptydBin);

  let gpuiBin =
    args.gpuiBin ?? path.join(GPUI_CRATE_DIR, "target", "release", "waylode-gpui-term");
  if (!args.skipBuild && !args.gpuiBin) {
    process.stderr.write("Building crates/waylode-gpui-term (release)...\n");
    execFileSync("cargo", ["build", "--release", "--locked"], {
      cwd: GPUI_CRATE_DIR,
      stdio: "inherit",
    });
  }
  if (!existsSync(gpuiBin)) {
    throw new Error(`GPUI binary not found at ${gpuiBin}`);
  }
  const buildInfo = readGpuiBuildInfo(gpuiBin);
  if (buildInfo.build_profile !== "release") {
    throw new Error(
      `Refusing to run Stage 1 A/B with non-release GPUI binary (build_profile=${buildInfo.build_profile})`,
    );
  }

  const useBrowserFallback = Boolean(args.xtermBrowser);
  const tauriBin = args.xtermPid || useBrowserFallback ? null : resolveTauriBinary(args.tauriBin);
  const browserBin = args.xtermPid || !useBrowserFallback ? null : findLiveBrowserBinary(args.xtermBrowser);
  const workDir = mkdtempSync(path.join(tmpdir(), "waylode-stage1-ab-"));
  const ptydDir = path.join(workDir, "ptyd");
  mkdirSync(ptydDir, { recursive: true });
  const socketPath = path.join(ptydDir, PTYD_SOCKET_NAME);
  const rawJsonl = path.join(workDir, "runs.jsonl");

  const ptydProc = spawn(ptydBin, ["--dir", ptydDir, "--idle-exit-ms", "300000"], {
    stdio: "ignore",
  });

  const bridge = useBrowserFallback ? await startXtermWebglBridge(socketPath, cols, rows) : null;
  /** @type {PtydUnixClient | null} */
  let controlClient = null;
  /** @type {AbRunRecord[]} */
  const records = [];

  try {
    await waitForFile(socketPath, 10_000);
    const schedule = buildInterleavedSchedule(runs, modes);
    const selfScript = fileURLToPath(import.meta.url);

    for (const [idx, step] of schedule.entries()) {
      const runTag = `stage1-${step.arm}-${step.mode}-${step.iteration}-${idx}`;
      const sessionId = `term-${process.pid}-${(idx + 1).toString(16)}`;
      const resultFile = path.join(workDir, `${runTag}.json`);
      const durationSeconds = step.mode === "idle" ? args.idleSeconds : args.seconds;

      bridge?.clearError();

      // Connect controlClient only long enough to spawn the PTY session, then
      // release the single waylode-ptyd client slot before launching the renderer.
      controlClient = await connectPtydWithRetry(socketPath, "stage1-ab-controller");
      await controlClient.request({
        op: "spawn",
        request: {
          session_id: sessionId,
          place: { kind: "task", cwd: REPO_ROOT },
          rows,
          cols,
          program: process.execPath,
          args: [
            selfScript,
            "--workload-child",
            "--arm",
            step.arm,
            "--mode",
            step.mode,
            "--seconds",
            durationSeconds,
            "--hz",
            args.hz,
            "--mib",
            args.mib,
            "--cols",
            String(cols),
            "--rows",
            String(rows),
            "--result-file",
            resultFile,
          ],
          env: null,
          run_id: sessionId,
        },
      });
      await controlClient.close();
      controlClient = null;

      /** @type {import("node:child_process").ChildProcess | null} */
      let rendererProc = null;
      /** @type {ReturnType<typeof createChildProcessMonitor> | null} */
      let rendererMonitor = null;
      /** @type {string | null} */
      let profileDir = null;
      /** @type {number} */
      let rendererPid;

      try {
        if (step.arm === "gpui") {
          // Intentionally omit `--exit-on-session-end` so `waylode-gpui-term`
          // stays alive until after `sampleProcessTelemetry(rendererPid)`
          // completes; `finally` terminates it cleanly.
          const gpuiArgs = [
            "--socket",
            socketPath,
            "--session",
            sessionId,
            "--cols",
            String(cols),
            "--rows",
            String(rows),
          ];
          if (!args.noAgent) gpuiArgs.push("--agent");
          rendererProc = spawn(gpuiBin, gpuiArgs, { stdio: ["ignore", "ignore", "pipe"] });
          rendererMonitor = createChildProcessMonitor(rendererProc, "waylode-gpui-term");
          rendererPid = await waitForRendererPid(
            "gpui",
            { preferredPid: rendererProc.pid, sessionHint: sessionId },
            10_000,
            rendererMonitor,
          );
        } else if (args.xtermPid) {
          rendererPid = Number(args.xtermPid);
        } else if (useBrowserFallback && bridge) {
          profileDir = path.join(workDir, `chrome-${idx}`);
          mkdirSync(profileDir, { recursive: true });
          const url = `http://127.0.0.1:${bridge.port}/?session=${encodeURIComponent(sessionId)}`;
          rendererProc = spawn(
            /** @type {string} */ (browserBin),
            [
              `--user-data-dir=${profileDir}`,
              "--no-first-run",
              "--no-default-browser-check",
              "--window-size=900,600",
              `--app=${url}`,
            ],
            { stdio: ["ignore", "ignore", "pipe"] },
          );
          rendererMonitor = createChildProcessMonitor(rendererProc, "xterm-webgl browser");
          rendererPid = await waitForRendererPid(
            "xterm-webgl",
            { parentPid: rendererProc.pid },
            15_000,
            rendererMonitor,
          );
        } else {
          profileDir = path.join(workDir, `tauri-${idx}`);
          const tauriConfigDir = path.join(profileDir, "config");
          const tauriStateDir = path.join(profileDir, "state");
          const tauriRuntimeDir = path.join(profileDir, "runtime");
          mkdirSync(tauriConfigDir, { recursive: true });
          mkdirSync(tauriStateDir, { recursive: true });
          mkdirSync(tauriRuntimeDir, { recursive: true });
          const existingWebKitPids = snapshotWebKitRendererPids();
          rendererProc = spawn(/** @type {string} */ (tauriBin), [], {
            stdio: ["ignore", "ignore", "pipe"],
            env: {
              ...process.env,
              WAYLODE_STAGE1_BENCH_SESSION: sessionId,
              WAYLODE_STAGE1_BENCH_SOCKET: socketPath,
              WAYLODE_STAGE1_BENCH_COLS: String(cols),
              WAYLODE_STAGE1_BENCH_ROWS: String(rows),
              WAYLODE_STAGE1_BENCH_ENGINE: step.arm,
              WAYLODE_PTYD: ptydBin,
              WAYLODE_CONFIG_DIR: tauriConfigDir,
              WAYLODE_STATE_DIR: tauriStateDir,
              WAYLODE_RUNTIME_DIR: tauriRuntimeDir,
              WAYLODE_SHELL_INTEGRATION: "0",
            },
          });
          rendererMonitor = createChildProcessMonitor(rendererProc, `waylode tauri ${step.arm}`);
          rendererPid = await waitForRendererPid(
            step.arm,
            {
              parentPid: rendererProc.pid,
              excludePids: existingWebKitPids,
              allowUnparentedWebKit: process.platform === "darwin",
            },
            20_000,
            rendererMonitor,
          );
        }

        const loadStart = loadavg()[0];
        const telemetryBefore = sampleProcessTelemetry(rendererPid);
        const timeoutMs = (Number(durationSeconds) + 60) * 1000;
        await waitForFileOrAbort(resultFile, timeoutMs, {
          processMonitor: rendererMonitor,
          bridge: step.arm === "xterm-webgl" ? bridge : null,
        });
        const telemetryAfter = sampleProcessTelemetry(rendererPid);
        const loadEnd = loadavg()[0];

        const childMetrics = /** @type {Record<string, unknown>} */ (
          JSON.parse(readFileSync(resultFile, "utf8"))
        );
        const wallS = Number(childMetrics.wall_s ?? 0);
        const mainCpuS = Math.max(0, telemetryAfter.mainCpuS - telemetryBefore.mainCpuS);
        const totalCpuS = Math.max(0, telemetryAfter.totalCpuS - telemetryBefore.totalCpuS);

        /** @type {AbRunRecord} */
        const record = {
          at: new Date().toISOString(),
          iteration: step.iteration,
          mode: step.mode,
          arm: step.arm,
          renderer_pid: rendererPid,
          wall_s: round4(wallS),
          main_thread_cpu_s: round4(mainCpuS),
          process_cpu_s: round4(totalCpuS),
          rss_mib: telemetryAfter.rssMib,
          ...(step.mode === "idle"
            ? { idle_cpu_pct: wallS > 0 ? round4((100 * totalCpuS) / wallS) : null }
            : {}),
          ...childMetrics,
          host: { load_start: loadStart, load_end: loadEnd, cpus: cpus().length },
        };

        records.push(record);
        appendFileSync(rawJsonl, `${JSON.stringify(record)}\n`, "utf8");
        process.stderr.write(
          `[${idx + 1}/${schedule.length}] iter=${step.iteration} ${step.mode}/${step.arm} engine=${record.observed_engine ?? "n/a"} pid=${rendererPid} rss=${record.rss_mib ?? "n/a"}MiB\n`,
        );
      } finally {
        if (rendererProc) {
          await terminateChildProcess(rendererProc);
        }
        if (bridge) {
          await bridge.closeActiveClients();
        }
        try {
          controlClient = await connectPtydWithRetry(socketPath, "stage1-ab-controller");
          await controlClient.request({ op: "kill", session: sessionId }).catch(() => {});
        } catch {
          // Best-effort cleanup if waylode-ptyd is already shutting down.
        } finally {
          if (controlClient) {
            await controlClient.close();
            controlClient = null;
          }
        }
        if (profileDir) {
          rmSync(profileDir, { recursive: true, force: true });
        }
      }
    }
  } finally {
    if (controlClient) {
      await controlClient.close();
      controlClient = null;
    }
    if (bridge) {
      await bridge.close();
    }
    await terminateChildProcess(ptydProc);
    // Clean up temporary directory while preserving nothing stray in /tmp.
    if (existsSync(workDir)) {
      for (const entry of readdirSync(workDir)) {
        rmSync(path.join(workDir, entry), { recursive: true, force: true });
      }
      rmSync(workDir, { recursive: true, force: true });
    }
  }

  const report = buildUnifiedReport({
    build_profile: buildInfo.build_profile,
    gpui_version: buildInfo.gpui_version,
    headless: false,
    live_display_verified: true,
    display_surface: display.surface,
    platform: platform(),
    arch: arch(),
    runs_per_arm: runs,
    runs: records,
  });

  writeReportArtifacts(report, args.jsonOut, args.mdOut);
  process.exitCode = report.verdict.decided ? (report.verdict.passed ? 0 : 1) : 2;
}

/**
 * Writes unified JSON and Markdown report artifacts.
 * @param {UnifiedAbReport} report
 * @param {string} jsonOut
 * @param {string} mdOut
 */
export function writeReportArtifacts(report, jsonOut, mdOut) {
  mkdirSync(path.dirname(jsonOut), { recursive: true });
  mkdirSync(path.dirname(mdOut), { recursive: true });
  writeFileSync(jsonOut, `${JSON.stringify(report, null, 2)}\n`, "utf8");
  writeFileSync(mdOut, renderMarkdownReport(report), "utf8");
}

/**
 * Re-aggregates a saved JSONL or JSON report file and emits unified JSON +
 * Markdown artifacts with fail-closed Stage 1 verdict evaluation.
 * @param {string} inputPath
 * @param {string} jsonOut
 * @param {string} mdOut
 */
function runSummarize(inputPath, jsonOut, mdOut) {
  const raw = readFileSync(inputPath, "utf8").trim();
  /** @type {VerdictInput} */
  let input;
  if (raw.startsWith("{") && !raw.includes("\n{")) {
    const parsed = JSON.parse(raw);
    input = {
      build_profile: parsed.build_profile ?? "unknown",
      headless: Boolean(parsed.headless),
      live_display_verified: Boolean(parsed.live_display_verified),
      display_surface: parsed.display_surface ?? "headless",
      platform: parsed.platform ?? platform(),
      arch: parsed.arch ?? arch(),
      runs: parsed.runs ?? [],
    };
  } else {
    const runs = raw
      .split("\n")
      .filter(Boolean)
      .map((line) => JSON.parse(line));
    input = {
      build_profile: "unknown",
      headless: true,
      live_display_verified: false,
      display_surface: "headless",
      platform: platform(),
      arch: arch(),
      runs,
    };
  }
  const report = buildUnifiedReport(input);
  writeReportArtifacts(report, jsonOut, mdOut);
  process.stdout.write(`${JSON.stringify(report.verdict, null, 2)}\n`);
  process.exitCode = report.verdict.decided ? (report.verdict.passed ? 0 : 1) : 2;
}

async function main() {
  const args = parseCliArgs(process.argv.slice(2));
  if (args.help) {
    process.stdout.write(
      [
        "Stage 1 standalone cross-platform three-arm benchmark runner (GPUI vs Rust-in-WASM & xterm.js WebGL)",
        "",
        "Usage:",
        "  node scripts/stage1-ab-bench.mjs --runs 7 [options]",
        "  node scripts/stage1-ab-bench.mjs --summarize <file.json|file.jsonl> [--json-out <path>] [--md-out <path>]",
        "",
        "Options:",
        "  --runs <N>            Interleaved iterations per engine (default: 7, min: 7)",
        "  --modes <list>        Comma-separated modes (default: redraw,flood,idle)",
        "  --seconds <N>         Redraw workload duration in seconds (default: 15)",
        "  --idle-seconds <N>    Idle workload duration in seconds (default: 30)",
        "  --hz <N>              Target redraw Hz (default: 60)",
        "  --mib <N>             Flood volume in MiB (default: 50)",
        "  --cols <N>            Terminal columns (default: 80)",
        "  --rows <N>            Terminal rows (default: 24)",
        "  --ptyd-bin <path>     Path to waylode-ptyd binary",
        "  --gpui-bin <path>     Path to release waylode-gpui-term binary",
        "  --tauri-bin <path>    Path to Waylode Tauri binary for pinned rust-wasm & xterm-webgl panes (default)",
        "  --xterm-browser [p]   Rejected for the three-arm suite (cannot run rust-wasm)",
        "  --xterm-pid <pid>     Existing WebContent/renderer PID",
        "  --skip-build          Skip cargo build --release in crates/waylode-gpui-term",
        "  --json-out <path>     Output JSON report (default: docs/perf-data/stage1-ab-gpui-vs-xterm.json)",
        "  --md-out <path>       Output Markdown report (default: docs/perf-data/stage1-ab-gpui-vs-xterm.md)",
        "",
      ].join("\n"),
    );
    return;
  }

  if (args.workloadChild) {
    await runWorkloadChild(args);
    return;
  }

  if (args.summarize) {
    runSummarize(args.summarize, args.jsonOut, args.mdOut);
    return;
  }

  await runLiveSuite(args);
}

if (import.meta.url === pathToFileURL(process.argv[1] ?? "").href) {
  main().catch((err) => {
    process.stderr.write(`${err instanceof Error ? err.message : String(err)}\n`);
    process.exitCode = 2;
  });
}
