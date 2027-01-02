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
/** @type {readonly ("host" | "renderer" | "gpu" | "network")[]} */
export const PROCESS_ROLES = Object.freeze(["host", "renderer", "gpu", "network"]);
export const MIN_RUNS = 7;
export const MIN_DSR_SAMPLES = 5;
export const FLOOD_YIELD_CHUNK_BYTES = 64 * 1024;
export const MAX_CADENCE_RATIO = 1.25;
export const PTYD_PROTOCOL = 6;
export const PTYD_SOCKET_NAME = `ptyd-v${PTYD_PROTOCOL}.sock`;
export const FRAME_PROBE_OSC = 7700;
export const AGENT_SCROLLBACK_ROWS = 4_000;
export const SHELL_SCROLLBACK_ROWS = 10_000;

/**
 * Returns the scrollback row capacity shared across all Stage 1 arms:
 * 4,000 rows in default agent mode and 10,000 rows when `--no-agent` is set.
 * @param {boolean} agentMode
 * @returns {number}
 */
export function resolveStage1Scrollback(agentMode) {
  return agentMode ? AGENT_SCROLLBACK_ROWS : SHELL_SCROLLBACK_ROWS;
}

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
 * @typedef {"host" | "renderer" | "gpu" | "network"} ProcessRole
 *
 * @typedef {{
 *   pids: number[],
 *   main_thread_cpu_s: number,
 *   process_cpu_s: number,
 *   rss_mib: number | null,
 *   idle_cpu_pct?: number | null,
 * }} RoleTelemetryMetrics
 *
 * @typedef {{
 *   at: string,
 *   iteration: number,
 *   mode: "redraw" | "flood" | "idle",
 *   arm: Stage1Arm,
 *   observed_engine?: ObservedEngine | null,
 *   renderer_pid: number,
 *   process_pids?: number[],
 *   wall_s: number,
 *   main_thread_cpu_s: number,
 *   process_cpu_s: number,
 *   rss_mib: number | null,
 *   idle_cpu_pct?: number | null,
 *   renderer_only?: RoleTelemetryMetrics,
 *   process_breakdown?: Record<ProcessRole, RoleTelemetryMetrics>,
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
 *   renderer_backend?: string,
 *   software_renderer_detected?: boolean,
 *   platform: string,
 *   arch: string,
 *   runs: AbRunRecord[],
 *   min_runs?: number,
 *   min_dsr_samples?: number,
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
 *   renderer_backend: string,
 *   software_renderer_detected: boolean,
 *   ptyd_protocol: number,
 *   gpui_version: string,
 *   runs_per_arm: number,
 *   modes: string[],
 *   arms: string[],
 *   primary_baseline: "rust-wasm",
 *   reference_arms: string[],
 *   schema_note?: string | null,
 *   summary: Record<string, Record<string, SpreadStats | null>>,
 *   renderer_only: Record<string, Record<string, SpreadStats | null>>,
 *   process_breakdown: Record<string, Record<ProcessRole, Record<string, SpreadStats | null>>>,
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

const SOFTWARE_RENDERER_RE = /\b(lavapipe|llvmpipe|softpipe|swrast|swiftshader)\b/i;

/**
 * Extracts a normalized X11 display token such as `:99` from `DISPLAY` (e.g. `:99.0` or `localhost:99.0`).
 * @param {string | undefined} display
 * @returns {string | null}
 */
function normalizeX11DisplayToken(display) {
  if (!display) return null;
  const match = /:(\d+)(?:\.\d+)?$/.exec(display.trim());
  return match ? `:${match[1]}` : null;
}

/**
 * Inspects Linux `ps` output, `xdpyinfo` output, and environment variables for
 * signs that the active X11 `DISPLAY` is backed by Xvfb.
 * @param {{
 *   display?: string,
 *   env: Record<string, string | undefined>,
 *   psOutput?: string,
 *   xdpyinfoOutput?: string,
 *   isXvfb?: boolean,
 * }} info
 * @returns {{ detected: boolean, detail: string | null }}
 */
function detectLinuxXvfb(info) {
  if (info.isXvfb === true) {
    return { detected: true, detail: `Xvfb (${info.display ?? "X11"})` };
  }
  const displayToken = normalizeX11DisplayToken(info.display);
  if (info.psOutput) {
    for (const rawLine of info.psOutput.split("\n")) {
      const line = rawLine.trim();
      if (!/\bXvfb\b/.test(line)) continue;
      if (!displayToken) {
        return { detected: true, detail: "Xvfb" };
      }
      const hasExplicitDisplay = /\s:\d+(?:\s|$)/.test(line);
      if (
        line.includes(` ${displayToken} `) ||
        line.endsWith(` ${displayToken}`) ||
        (displayToken === ":0" && !hasExplicitDisplay)
      ) {
        return { detected: true, detail: `Xvfb DISPLAY=${displayToken}` };
      }
    }
  }
  if (info.xdpyinfoOutput && /\b(xvfb|virtual\s+framebuffer)\b/i.test(info.xdpyinfoOutput)) {
    return {
      detected: true,
      detail: displayToken ? `Xvfb DISPLAY=${displayToken} (xdpyinfo)` : "Xvfb (xdpyinfo)",
    };
  }
  if (info.env.XAUTHORITY && /xvfb/i.test(info.env.XAUTHORITY)) {
    return {
      detected: true,
      detail: displayToken ? `Xvfb DISPLAY=${displayToken} (XAUTHORITY)` : "Xvfb (XAUTHORITY)",
    };
  }
  return { detected: false, detail: null };
}

/**
 * Parses `vulkaninfo --summary` (or `vulkaninfo`) output to determine whether
 * hardware Vulkan acceleration is present or only a software Vulkan driver
 * (`lavapipe`, `llvmpipe`, `SwiftShader`, `PHYSICAL_DEVICE_TYPE_CPU`).
 * @param {string | undefined} text
 * @returns {{ hardware: boolean, software: boolean, backend: string | null, softwareDriver: string | null }}
 */
function parseLinuxVulkanInfo(text) {
  if (!text || text.trim().length === 0) {
    return { hardware: false, software: false, backend: null, softwareDriver: null };
  }
  /** @type {{ deviceType: string | null, deviceName: string | null, driverName: string | null }[]} */
  const devices = [];
  /** @type {{ deviceType: string | null, deviceName: string | null, driverName: string | null } | null} */
  let current = null;

  for (const rawLine of text.split("\n")) {
    const line = rawLine.trim();
    if (/^GPU\d+\s*:/.test(line)) {
      current = { deviceType: null, deviceName: null, driverName: null };
      devices.push(current);
      continue;
    }
    const typeMatch = /^deviceType\s*=\s*(\S+)/i.exec(line);
    if (typeMatch) {
      if (!current) {
        current = { deviceType: null, deviceName: null, driverName: null };
        devices.push(current);
      }
      current.deviceType = typeMatch[1];
      continue;
    }
    const nameMatch = /^deviceName\s*=\s*(.+)$/i.exec(line);
    if (nameMatch) {
      if (!current) {
        current = { deviceType: null, deviceName: null, driverName: null };
        devices.push(current);
      }
      current.deviceName = nameMatch[1].trim();
      continue;
    }
    const driverMatch = /^driverName\s*=\s*(.+)$/i.exec(line);
    if (driverMatch) {
      if (!current) {
        current = { deviceType: null, deviceName: null, driverName: null };
        devices.push(current);
      }
      current.driverName = driverMatch[1].trim();
    }
  }

  if (devices.length > 0) {
    const hardwareDev = devices.find((d) => {
      const isHwType =
        d.deviceType === "PHYSICAL_DEVICE_TYPE_DISCRETE_GPU" ||
        d.deviceType === "PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU";
      const label = `${d.deviceName ?? ""} ${d.driverName ?? ""}`;
      return isHwType && !SOFTWARE_RENDERER_RE.test(label);
    });
    if (hardwareDev) {
      const label = hardwareDev.deviceName ?? hardwareDev.driverName ?? "hardware-gpu";
      return { hardware: true, software: false, backend: `vulkan:${label}`, softwareDriver: null };
    }
    const softwareDev = devices.find((d) => {
      const label = `${d.deviceName ?? ""} ${d.driverName ?? ""}`;
      return (
        d.deviceType === "PHYSICAL_DEVICE_TYPE_CPU" ||
        SOFTWARE_RENDERER_RE.test(label)
      );
    });
    if (softwareDev) {
      const label = softwareDev.deviceName ?? softwareDev.driverName ?? "cpu-vulkan";
      return {
        hardware: false,
        software: true,
        backend: `vulkan:${label}`,
        softwareDriver: label,
      };
    }
  }

  const swMatch = SOFTWARE_RENDERER_RE.exec(text);
  if (swMatch) {
    return {
      hardware: false,
      software: true,
      backend: `vulkan:${swMatch[1].toLowerCase()}`,
      softwareDriver: swMatch[1].toLowerCase(),
    };
  }
  return { hardware: false, software: false, backend: null, softwareDriver: null };
}

/**
 * Parses `glxinfo -B` (or `glxinfo`) output to determine whether hardware
 * OpenGL acceleration is present or a software renderer (`llvmpipe`,
 * `softpipe`, `swrast`, `SwiftShader`) is active.
 * @param {string | undefined} text
 * @returns {{ hardware: boolean, software: boolean, backend: string | null, softwareDriver: string | null }}
 */
function parseLinuxGlxInfo(text) {
  if (!text || text.trim().length === 0) {
    return { hardware: false, software: false, backend: null, softwareDriver: null };
  }
  const rendererMatch = /OpenGL renderer string:\s*(.+)/i.exec(text);
  const deviceMatch = /Device:\s*(.+)/i.exec(text);
  const renderer = (rendererMatch?.[1] ?? deviceMatch?.[1] ?? "").trim();
  const acceleratedNo = /Accelerated:\s*no\b/i.test(text) || /direct rendering:\s*no\b/i.test(text);
  const acceleratedYes =
    /Accelerated:\s*yes\b/i.test(text) || /direct rendering:\s*yes\b/i.test(text);

  const swMatch = SOFTWARE_RENDERER_RE.exec(renderer || text);
  if (swMatch || acceleratedNo) {
    const label = renderer || swMatch?.[1]?.toLowerCase() || "software-gl";
    return {
      hardware: false,
      software: true,
      backend: `opengl:${label}`,
      softwareDriver: label,
    };
  }
  if (renderer && acceleratedYes) {
    return {
      hardware: true,
      software: false,
      backend: `opengl:${renderer}`,
      softwareDriver: null,
    };
  }
  return { hardware: false, software: false, backend: renderer ? `opengl:${renderer}` : null, softwareDriver: null };
}

/**
 * Inspects Linux environment variables for forced software rendering.
 * @param {Record<string, string | undefined>} env
 * @returns {string[]}
 */
function detectLinuxSoftwareEnvVars(env) {
  /** @type {string[]} */
  const hits = [];
  if (env.LIBGL_ALWAYS_SOFTWARE === "1" || env.LIBGL_ALWAYS_SOFTWARE?.toLowerCase() === "true") {
    hits.push("LIBGL_ALWAYS_SOFTWARE=1");
  }
  if (env.GALLIUM_DRIVER && SOFTWARE_RENDERER_RE.test(env.GALLIUM_DRIVER)) {
    hits.push(`GALLIUM_DRIVER=${env.GALLIUM_DRIVER}`);
  }
  if (env.MESA_LOADER_DRIVER_OVERRIDE && SOFTWARE_RENDERER_RE.test(env.MESA_LOADER_DRIVER_OVERRIDE)) {
    hits.push(`MESA_LOADER_DRIVER_OVERRIDE=${env.MESA_LOADER_DRIVER_OVERRIDE}`);
  }
  for (const key of ["VK_ICD_FILENAMES", "VK_DRIVER_FILES"]) {
    const val = env[key];
    if (val && /lvp_icd|lavapipe|swiftshader|vk_swiftshader/i.test(val)) {
      hits.push(`${key}=${val}`);
    }
  }
  return hits;
}

/**
 * Fail-closed live GPU display check. Refuses headless environments and
 * virtualized/software Linux displays (Xvfb, `lavapipe`, `llvmpipe`,
 * `softpipe`, `swrast`, `SwiftShader`, `LIBGL_ALWAYS_SOFTWARE=1`) unless
 * `allowSoftwareDisplay` is explicitly set for diagnostic VM runs.
 * @param {{
 *   platform: string,
 *   env: Record<string, string | undefined>,
 *   hasWindowServer?: boolean,
 *   allowSoftwareDisplay?: boolean,
 *   psOutput?: string,
 *   xdpyinfoOutput?: string,
 *   vulkaninfoOutput?: string,
 *   glxinfoOutput?: string,
 *   isXvfb?: boolean,
 * }} info
 * @returns {{
 *   ok: boolean,
 *   surface: string,
 *   live_display_verified: boolean,
 *   renderer_backend: string,
 *   software_renderer_detected: boolean,
 *   reason?: string,
 * }}
 */
export function checkLiveDisplayEnvironment(info) {
  if (info.env.HEADLESS === "1" || info.env.WAYLODE_HEADLESS === "1") {
    return {
      ok: false,
      surface: "headless",
      live_display_verified: false,
      renderer_backend: "none",
      software_renderer_detected: false,
      reason: "HEADLESS=1 is set; live GPU display surface is required for Stage 1 A/B benchmarks",
    };
  }
  if (info.platform === "darwin") {
    if (info.hasWindowServer === false) {
      return {
        ok: false,
        surface: "headless",
        live_display_verified: false,
        renderer_backend: "none",
        software_renderer_detected: false,
        reason: "macOS Aqua/WindowServer GUI session is not active; cannot run live Metal frame-time benchmark",
      };
    }
    return {
      ok: true,
      surface: "macos-metal",
      live_display_verified: true,
      renderer_backend: "macos-metal",
      software_renderer_detected: false,
    };
  }
  if (info.platform === "linux") {
    const hasWayland = Boolean(info.env.WAYLAND_DISPLAY && info.env.WAYLAND_DISPLAY.trim().length > 0);
    const hasX11 = Boolean(info.env.DISPLAY && info.env.DISPLAY.trim().length > 0);
    if (!hasWayland && !hasX11) {
      return {
        ok: false,
        surface: "headless",
        live_display_verified: false,
        renderer_backend: "none",
        software_renderer_detected: false,
        reason: "No DISPLAY or WAYLAND_DISPLAY found on Linux; live GPU display surface is required for Stage 1 A/B benchmarks",
      };
    }

    const baseSurface = hasWayland ? "linux-wayland" : "linux-x11";
    const xvfb = hasWayland
      ? { detected: false, detail: null }
      : detectLinuxXvfb({
          display: info.env.DISPLAY,
          env: info.env,
          psOutput: info.psOutput,
          xdpyinfoOutput: info.xdpyinfoOutput,
          isXvfb: info.isXvfb,
        });
    const envSoftware = detectLinuxSoftwareEnvVars(info.env);
    const vulkan = parseLinuxVulkanInfo(info.vulkaninfoOutput);
    const glx = parseLinuxGlxInfo(info.glxinfoOutput);

    const softwareDetected = xvfb.detected || envSoftware.length > 0 || vulkan.software || glx.software;

    /** @type {string[]} */
    const backendParts = [];
    if (vulkan.backend) backendParts.push(vulkan.backend);
    if (glx.backend) backendParts.push(glx.backend);
    if (envSoftware.length > 0) backendParts.push(...envSoftware);
    const baseBackend =
      backendParts.length > 0
        ? backendParts.join(" / ")
        : softwareDetected
          ? "software"
          : "unverified";
    const rendererBackend = xvfb.detail ? `${baseBackend} (${xvfb.detail})` : baseBackend;

    if (softwareDetected) {
      /** @type {string[]} */
      const causes = [];
      if (xvfb.detail) causes.push(xvfb.detail);
      if (vulkan.softwareDriver) causes.push(`software Vulkan (${vulkan.softwareDriver})`);
      if (glx.softwareDriver) causes.push(`software OpenGL (${glx.softwareDriver})`);
      if (envSoftware.length > 0) causes.push(envSoftware.join(", "));
      const causeText = causes.join("; ");

      if (info.allowSoftwareDisplay) {
        return {
          ok: true,
          surface: "linux-xvfb-software",
          live_display_verified: false,
          renderer_backend: rendererBackend,
          software_renderer_detected: true,
          reason: `Running under --allow-software-display (${causeText}); verdict will remain UNDECIDED (fail-closed)`,
        };
      }
      return {
        ok: false,
        surface: "linux-xvfb-software",
        live_display_verified: false,
        renderer_backend: rendererBackend,
        software_renderer_detected: true,
        reason: `Software or virtualized Linux display detected (${causeText}); hardware GPU is required for Stage 1 A/B (pass --allow-software-display for non-gating diagnostic runs)`,
      };
    }

    // Fail closed on Linux when hardware GPU acceleration cannot be confirmed
    // (for example, when vulkaninfo/glxinfo are unavailable).
    const hardwareConfirmed = vulkan.hardware || glx.hardware;
    return {
      ok: true,
      surface: baseSurface,
      live_display_verified: hardwareConfirmed,
      renderer_backend: rendererBackend,
      software_renderer_detected: false,
    };
  }
  return {
    ok: false,
    surface: "unsupported",
    live_display_verified: false,
    renderer_backend: "unsupported",
    software_renderer_detected: false,
    reason: `Unsupported platform '${info.platform}' for Stage 1 A/B (macOS Metal and Linux Wayland/X11 only; Windows waylode-ptyd transport is out of scope)`,
  };
}

/**
 * Best-effort probe command runner that returns `undefined` if the tool is
 * missing or fails, so missing Linux utilities (`vulkaninfo`, `glxinfo`,
 * `xdpyinfo`) never crash display provenance checks.
 * @param {string} cmd
 * @param {string[]} cmdArgs
 * @returns {string | undefined}
 */
function tryProbeCommand(cmd, cmdArgs) {
  try {
    return execFileSync(cmd, cmdArgs, {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
      timeout: 2_000,
    });
  } catch {
    return undefined;
  }
}

/**
 * Probes the current host to verify an active hardware-accelerated GPU window server.
 * @param {{ allowSoftwareDisplay?: boolean }} [options]
 * @returns {{
 *   ok: boolean,
 *   surface: string,
 *   live_display_verified: boolean,
 *   renderer_backend: string,
 *   software_renderer_detected: boolean,
 *   reason?: string,
 * }}
 */
export function detectLiveDisplay(options = {}) {
  /** @type {boolean | undefined} */
  let hasWindowServer;
  /** @type {string | undefined} */
  let psOutput;
  /** @type {string | undefined} */
  let xdpyinfoOutput;
  /** @type {string | undefined} */
  let vulkaninfoOutput;
  /** @type {string | undefined} */
  let glxinfoOutput;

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
  } else if (process.platform === "linux") {
    psOutput = tryProbeCommand("ps", ["-eo", "pid=,comm=,args="]);
    if (process.env.DISPLAY && process.env.DISPLAY.trim().length > 0) {
      xdpyinfoOutput = tryProbeCommand("xdpyinfo", []);
    }
    vulkaninfoOutput = tryProbeCommand("vulkaninfo", ["--summary"]);
    glxinfoOutput = tryProbeCommand("glxinfo", ["-B"]);
  }

  return checkLiveDisplayEnvironment({
    platform: process.platform,
    env: process.env,
    hasWindowServer,
    allowSoftwareDisplay: Boolean(options.allowSoftwareDisplay),
    psOutput,
    xdpyinfoOutput,
    vulkaninfoOutput,
    glxinfoOutput,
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
 * Parses `ps -eo pid=,ppid=,comm=,args=` lines into structured entries.
 * @param {string} psOutput
 * @returns {{ pid: number, ppid: number, comm: string, args: string }[]}
 */
function parsePsEntries(psOutput) {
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
  return entries;
}

/**
 * Returns true for benchmark infrastructure processes shared by both arms
 * (`waylode-ptyd` and the `--workload-child` Node process) that must never
 * be attributed to either engine's process tree.
 * @param {{ comm: string, args: string }} e
 */
function isSharedBenchProcess(e) {
  return (
    e.comm.includes("waylode-ptyd") ||
    e.args.includes("waylode-ptyd") ||
    e.args.includes("--workload-child")
  );
}

/** @param {{ comm: string, args: string }} e */
function isWebKitRendererProcess(e) {
  return (
    e.args.includes("WebKit.WebContent") ||
    e.comm.includes("WebKitWebProces") ||
    e.args.includes("WebKitWebProcess")
  );
}

/** @param {{ comm: string, args: string }} e */
function isWebKitGpuProcess(e) {
  return (
    e.args.includes("WebKit.GPU") ||
    e.comm.includes("WebKitGPUProces") ||
    e.args.includes("WebKitGPUProcess")
  );
}

/** @param {{ comm: string, args: string }} e */
function isWebKitNetworkProcess(e) {
  return (
    e.args.includes("WebKit.Networking") ||
    e.comm.includes("WebKitNetworkPr") ||
    e.args.includes("WebKitNetworkProcess")
  );
}

/** @param {{ comm: string, args: string }} e */
function isChromiumRendererProcess(e) {
  return e.args.includes("--type=renderer");
}

/** @param {{ comm: string, args: string }} e */
function isChromiumGpuProcess(e) {
  return e.args.includes("--type=gpu-process");
}

/** @param {{ comm: string, args: string }} e */
function isChromiumNetworkProcess(e) {
  return (
    e.args.includes("--type=utility") &&
    (e.args.includes("network.mojom.NetworkService") || e.args.includes("NetworkService"))
  );
}

/**
 * Classifies a WebKit or Chromium helper process into its telemetry role.
 * @param {{ comm: string, args: string }} e
 * @returns {"renderer" | "gpu" | "network" | null}
 */
function classifyXtermHelperRole(e) {
  if (isWebKitRendererProcess(e) || isChromiumRendererProcess(e)) return "renderer";
  if (isWebKitGpuProcess(e) || isChromiumGpuProcess(e)) return "gpu";
  if (isWebKitNetworkProcess(e) || isChromiumNetworkProcess(e)) return "network";
  return null;
}

/**
 * Classifies a macOS/Linux WebKit helper process into its telemetry role.
 * @param {{ comm: string, args: string }} e
 * @returns {"renderer" | "gpu" | "network" | null}
 */
function classifyWebKitHelperRole(e) {
  if (isWebKitRendererProcess(e)) return "renderer";
  if (isWebKitGpuProcess(e)) return "gpu";
  if (isWebKitNetworkProcess(e)) return "network";
  return null;
}

/**
 * Discovers the full process tree for an arm from `ps -eo pid=,ppid=,comm=,args=`
 * output, partitioned by role (`host`, `renderer`, `gpu`, `network`).
 *
 * - For `gpui`, returns the single `waylode-gpui-term` process under `renderer`.
 * - For `rust-wasm` and `xterm-webgl`, includes the Tauri or Chromium host (`parentPid`) plus
 *   descendant renderer, GPU, and network helpers on Linux WebKitGTK and
 *   Chromium, and newly spawned unparented `WebKit.WebContent`, `WebKit.GPU`,
 *   and `WebKit.Networking` XPC services on macOS when `allowUnparentedWebKit`
 *   is set (excluding pre-existing PIDs in `excludePids`).
 * - Always excludes shared `waylode-ptyd` and `--workload-child` processes.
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
 * @returns {{
 *   rendererPid: number | null,
 *   processes: { pid: number, role: ProcessRole, comm: string, args: string }[],
 *   byRole: Record<ProcessRole, number[]>,
 * }}
 */
export function discoverProcessTree(arm, psOutput, options = {}) {
  const entries = parsePsEntries(psOutput).filter((e) => !isSharedBenchProcess(e));
  const excluded = new Set(options.excludePids ?? []);

  /** @type {{ pid: number, role: ProcessRole, comm: string, args: string }[]} */
  const processes = [];
  /** @type {Set<number>} */
  const seenPids = new Set();
  /** @type {Record<ProcessRole, number[]>} */
  const byRole = { host: [], renderer: [], gpu: [], network: [] };

  /**
   * @param {{ pid: number, comm: string, args: string }} entry
   * @param {ProcessRole} role
   */
  const addProcess = (entry, role) => {
    if (seenPids.has(entry.pid)) return;
    seenPids.add(entry.pid);
    processes.push({ pid: entry.pid, role, comm: entry.comm, args: entry.args });
    byRole[role].push(entry.pid);
  };

  if (arm === "gpui") {
    if (options.preferredPid) {
      const found = entries.find((e) => e.pid === options.preferredPid);
      if (found) {
        addProcess(found, "renderer");
        return { rendererPid: found.pid, processes, byRole };
      }
    }
    const candidates = entries.filter(
      (e) =>
        !excluded.has(e.pid) &&
        (e.comm.includes("waylode-gpui-term") || e.args.includes("waylode-gpui-term")),
    );
    const chosen =
      (options.sessionHint
        ? candidates.find((e) => e.args.includes(options.sessionHint ?? ""))
        : undefined) ??
      (candidates.length > 0 ? candidates[candidates.length - 1] : undefined);
    if (chosen) {
      addProcess(chosen, "renderer");
      return { rendererPid: chosen.pid, processes, byRole };
    }
    return { rendererPid: null, processes, byRole };
  }

  // rust-wasm or xterm-webgl with explicit --xterm-pid and no parentPid: track that PID as renderer.
  if (options.preferredPid && !options.parentPid) {
    const found = entries.find((e) => e.pid === options.preferredPid);
    if (found) {
      addProcess(found, "renderer");
      return { rendererPid: found.pid, processes, byRole };
    }
  }

  if (options.parentPid) {
    const hostEntry = entries.find((e) => e.pid === options.parentPid && !excluded.has(e.pid));
    if (hostEntry) {
      addProcess(hostEntry, "host");
    }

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

    for (const e of entries) {
      if (e.pid === options.parentPid || excluded.has(e.pid) || !descendants.has(e.pid)) continue;
      const role = classifyXtermHelperRole(e);
      if (role) addProcess(e, role);
    }

    if (options.allowUnparentedWebKit) {
      for (const e of entries) {
        if (e.pid === options.parentPid || excluded.has(e.pid)) continue;
        const role = classifyWebKitHelperRole(e);
        if (role) addProcess(e, role);
      }
    }

    const rendererPid =
      byRole.renderer.length > 0 ? byRole.renderer[byRole.renderer.length - 1] : null;
    return { rendererPid, processes, byRole };
  }

  for (const e of entries) {
    if (excluded.has(e.pid)) continue;
    const role = classifyXtermHelperRole(e);
    if (role) addProcess(e, role);
  }
  const rendererPid =
    byRole.renderer.length > 0 ? byRole.renderer[byRole.renderer.length - 1] : null;
  return { rendererPid, processes, byRole };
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
  return discoverProcessTree(arm, psOutput, options).rendererPid;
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

/**
 * Samples CPU and RSS telemetry across every process in `processTree`,
 * returning full-tree sums, per-role subtotals (`host`, `renderer`, `gpu`,
 * `network`), and per-PID snapshots for delta calculation.
 *
 * If a transient helper process exits before sampling completes, it is
 * recorded in `missingPids` without failing the run. Failure to sample the
 * primary `rendererPid` is still propagated.
 *
 * @param {{
 *   rendererPid: number | null,
 *   processes: { pid: number, role: ProcessRole }[],
 * }} processTree
 * @param {{
 *   targetPlatform?: string,
 *   sampler?: (pid: number, targetPlatform?: string) => { mainCpuS: number, totalCpuS: number, rssMib: number | null },
 * }} [options]
 */
export function sampleProcessTreeTelemetry(processTree, options = {}) {
  const targetPlatform = options.targetPlatform ?? process.platform;
  const sampler = options.sampler ?? sampleProcessTelemetry;

  /** @type {Record<number, { pid: number, role: ProcessRole, mainCpuS: number, totalCpuS: number, rssMib: number | null }>} */
  const byPid = {};
  /** @type {number[]} */
  const missingPids = [];
  /** @type {Set<number>} */
  const seen = new Set();

  /** @type {Record<ProcessRole, { pids: number[], mainCpuS: number, totalCpuS: number, rssMib: number | null, rssCount: number }>} */
  const roleAcc = {
    host: { pids: [], mainCpuS: 0, totalCpuS: 0, rssMib: null, rssCount: 0 },
    renderer: { pids: [], mainCpuS: 0, totalCpuS: 0, rssMib: null, rssCount: 0 },
    gpu: { pids: [], mainCpuS: 0, totalCpuS: 0, rssMib: null, rssCount: 0 },
    network: { pids: [], mainCpuS: 0, totalCpuS: 0, rssMib: null, rssCount: 0 },
  };

  let totalMainCpuS = 0;
  let totalCpuS = 0;
  let totalRssMib = 0;
  let totalRssCount = 0;
  /** @type {number[]} */
  const sampledPids = [];

  for (const proc of processTree.processes) {
    if (seen.has(proc.pid)) continue;
    seen.add(proc.pid);
    /** @type {{ mainCpuS: number, totalCpuS: number, rssMib: number | null }} */
    let sample;
    try {
      sample = sampler(proc.pid, targetPlatform);
    } catch (err) {
      if (processTree.rendererPid !== null && proc.pid === processTree.rendererPid) {
        throw err;
      }
      missingPids.push(proc.pid);
      continue;
    }

    byPid[proc.pid] = {
      pid: proc.pid,
      role: proc.role,
      mainCpuS: sample.mainCpuS,
      totalCpuS: sample.totalCpuS,
      rssMib: sample.rssMib,
    };
    sampledPids.push(proc.pid);
    totalMainCpuS += sample.mainCpuS;
    totalCpuS += sample.totalCpuS;
    if (typeof sample.rssMib === "number" && Number.isFinite(sample.rssMib)) {
      totalRssMib += sample.rssMib;
      totalRssCount += 1;
    }

    const acc = roleAcc[proc.role];
    acc.pids.push(proc.pid);
    acc.mainCpuS += sample.mainCpuS;
    acc.totalCpuS += sample.totalCpuS;
    if (typeof sample.rssMib === "number" && Number.isFinite(sample.rssMib)) {
      acc.rssMib = (acc.rssMib ?? 0) + sample.rssMib;
      acc.rssCount += 1;
    }
  }

  /** @type {Record<ProcessRole, { pids: number[], mainCpuS: number, totalCpuS: number, rssMib: number | null }>} */
  const byRole = {
    host: {
      pids: roleAcc.host.pids,
      mainCpuS: round4(roleAcc.host.mainCpuS),
      totalCpuS: round4(roleAcc.host.totalCpuS),
      rssMib: roleAcc.host.rssCount > 0 ? round4(roleAcc.host.rssMib ?? 0) : null,
    },
    renderer: {
      pids: roleAcc.renderer.pids,
      mainCpuS: round4(roleAcc.renderer.mainCpuS),
      totalCpuS: round4(roleAcc.renderer.totalCpuS),
      rssMib: roleAcc.renderer.rssCount > 0 ? round4(roleAcc.renderer.rssMib ?? 0) : null,
    },
    gpu: {
      pids: roleAcc.gpu.pids,
      mainCpuS: round4(roleAcc.gpu.mainCpuS),
      totalCpuS: round4(roleAcc.gpu.totalCpuS),
      rssMib: roleAcc.gpu.rssCount > 0 ? round4(roleAcc.gpu.rssMib ?? 0) : null,
    },
    network: {
      pids: roleAcc.network.pids,
      mainCpuS: round4(roleAcc.network.mainCpuS),
      totalCpuS: round4(roleAcc.network.totalCpuS),
      rssMib: roleAcc.network.rssCount > 0 ? round4(roleAcc.network.rssMib ?? 0) : null,
    },
  };

  return {
    rendererPid: processTree.rendererPid,
    pids: sampledPids,
    missingPids,
    byPid,
    byRole,
    total: {
      pids: sampledPids,
      mainCpuS: round4(totalMainCpuS),
      totalCpuS: round4(totalCpuS),
      rssMib: totalRssCount > 0 ? round4(totalRssMib) : null,
    },
  };
}

/**
 * Computes per-PID CPU deltas and post-workload RSS sums across `before` and
 * `after` process-tree snapshots, returning full-tree totals, `renderer_only`
 * subtotals, and per-role `process_breakdown` (`host`, `renderer`, `gpu`,
 * `network`). Handles transient helpers that spawn or exit mid-run without
 * producing negative CPU deltas.
 *
 * @param {ReturnType<typeof sampleProcessTreeTelemetry>} before
 * @param {ReturnType<typeof sampleProcessTreeTelemetry>} after
 * @param {number} wallS
 * @param {"redraw" | "flood" | "idle"} mode
 */
export function computeProcessTreeDelta(before, after, wallS, mode) {
  /** @type {Record<ProcessRole, { pids: number[], mainCpuS: number, totalCpuS: number, rssMib: number | null, rssCount: number }>} */
  const acc = {
    host: { pids: [], mainCpuS: 0, totalCpuS: 0, rssMib: null, rssCount: 0 },
    renderer: { pids: [], mainCpuS: 0, totalCpuS: 0, rssMib: null, rssCount: 0 },
    gpu: { pids: [], mainCpuS: 0, totalCpuS: 0, rssMib: null, rssCount: 0 },
    network: { pids: [], mainCpuS: 0, totalCpuS: 0, rssMib: null, rssCount: 0 },
  };

  let totalMainCpuS = 0;
  let totalCpuS = 0;
  let totalRssMib = 0;
  let totalRssCount = 0;
  /** @type {number[]} */
  const allPids = [];

  for (const post of Object.values(after.byPid)) {
    const pre = before.byPid[post.pid];
    const mainDelta = pre ? Math.max(0, post.mainCpuS - pre.mainCpuS) : Math.max(0, post.mainCpuS);
    const totalDelta = pre
      ? Math.max(0, post.totalCpuS - pre.totalCpuS)
      : Math.max(0, post.totalCpuS);

    allPids.push(post.pid);
    totalMainCpuS += mainDelta;
    totalCpuS += totalDelta;
    if (typeof post.rssMib === "number" && Number.isFinite(post.rssMib)) {
      totalRssMib += post.rssMib;
      totalRssCount += 1;
    }

    const roleAcc = acc[post.role];
    roleAcc.pids.push(post.pid);
    roleAcc.mainCpuS += mainDelta;
    roleAcc.totalCpuS += totalDelta;
    if (typeof post.rssMib === "number" && Number.isFinite(post.rssMib)) {
      roleAcc.rssMib = (roleAcc.rssMib ?? 0) + post.rssMib;
      roleAcc.rssCount += 1;
    }
  }

  /**
   * @param {{ pids: number[], mainCpuS: number, totalCpuS: number, rssMib: number | null, rssCount: number }} entry
   * @returns {RoleTelemetryMetrics}
   */
  const finalize = (entry) => {
    const mainRounded = round4(entry.mainCpuS);
    const totalRounded = round4(entry.totalCpuS);
    return {
      pids: entry.pids,
      main_thread_cpu_s: mainRounded,
      process_cpu_s: totalRounded,
      rss_mib: entry.rssCount > 0 ? round4(entry.rssMib ?? 0) : null,
      ...(mode === "idle"
        ? {
            idle_cpu_pct:
              entry.pids.length > 0 && wallS > 0 ? round4((100 * entry.totalCpuS) / wallS) : null,
          }
        : {}),
    };
  };

  /** @type {Record<ProcessRole, RoleTelemetryMetrics>} */
  const process_breakdown = {
    host: finalize(acc.host),
    renderer: finalize(acc.renderer),
    gpu: finalize(acc.gpu),
    network: finalize(acc.network),
  };

  const total = finalize({
    pids: allPids,
    mainCpuS: totalMainCpuS,
    totalCpuS,
    rssMib: totalRssCount > 0 ? totalRssMib : null,
    rssCount: totalRssCount,
  });

  return {
    total,
    renderer_only: process_breakdown.renderer,
    process_breakdown,
  };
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
 * - any run lost a DSR reply, recorded fewer than `min_dsr_samples` (default 5) DSR samples in a non-idle mode, or returned zero `OSC 7700` GPU paint intervals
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
  const minDsrSamples = input.min_dsr_samples ?? MIN_DSR_SAMPLES;
  /** @type {string[]} */
  const blocking = [];

  if (input.headless || input.display_surface === "headless") {
    blocking.push("headless run cannot satisfy Stage 1 live GPU frame-time gate");
  } else if (
    input.software_renderer_detected ||
    input.display_surface === "linux-xvfb-software"
  ) {
    const backendSuffix =
      input.renderer_backend && input.renderer_backend !== "unknown"
        ? `, ${input.renderer_backend}`
        : "";
    blocking.push(
      `software-rendered or virtualized display (${input.display_surface}${backendSuffix}) cannot satisfy Stage 1 hardware-GPU gate`,
    );
  } else if (!input.live_display_verified) {
    blocking.push(
      `unverified display surface (${input.display_surface}) cannot satisfy Stage 1 hardware-GPU gate (live_display_verified=false)`,
    );
  }
  if (input.build_profile !== "release") {
    blocking.push(`gpui build_profile must be 'release' (got '${input.build_profile}')`);
  }

  const records = input.runs ?? [];
  const valid = records.filter(
    (r) => !(r.dsr_lost && r.dsr_lost > 0) && (r.mode === "idle" || (r.dsr_n ?? 0) >= minDsrSamples),
  );
  if (valid.length !== records.length) {
    blocking.push(
      `${records.length - valid.length} run(s) lost a DSR reply or recorded fewer than ${minDsrSamples} DSR samples`,
    );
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
    redraw_frame_period_ms: compare("redraw", (r) => r.frame_period_ms),
    redraw_frame_p95_ms: compare("redraw", (r) => r.frame_p95_ms),
    redraw_dropped_frame_fraction: compare("redraw", (r) => r.dropped_frame_fraction),
    redraw_dsr_p95_ms: compare("redraw", (r) => r.dsr_p95_ms),
    redraw_main_thread_cpu_s: compare("redraw", (r) => r.main_thread_cpu_s),
    flood_mb_per_s: compare("flood", (r) => r.mb_per_s),
    flood_dsr_p95_ms: compare("flood", (r) => r.dsr_p95_ms),
    rss_mib: compare("redraw", (r) => r.rss_mib),
    flood_rss_mib: compare("flood", (r) => r.rss_mib),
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

  // Enforce cadence parity before comparing raw redraw_frame_p95_ms medians so
  // software-rendered or mismatched refresh cadences fail closed as undecided.
  const framePeriod = comparisons.redraw_frame_period_ms;
  for (const [baselineArm, baselineMedian] of /** @type {[string, number | null][]} */ ([
    ["rust-wasm", framePeriod.rust_wasm_median],
    ["xterm-webgl", framePeriod.xterm_webgl_median],
  ])) {
    if (
      framePeriod.gpui_median === null ||
      baselineMedian === null ||
      framePeriod.gpui_median <= 0 ||
      baselineMedian <= 0
    ) {
      continue;
    }
    const slower = Math.max(framePeriod.gpui_median, baselineMedian);
    const faster = Math.min(framePeriod.gpui_median, baselineMedian);
    const cadenceRatio = round4(slower / faster);
    if (cadenceRatio > MAX_CADENCE_RATIO) {
      blocking.push(
        `calibrated idle frame_period_ms mismatch between gpui (${framePeriod.gpui_median.toFixed(2)} ms) and ${baselineArm} (${baselineMedian.toFixed(2)} ms): slower/faster ratio ${cadenceRatio.toFixed(2)}x exceeds ${MAX_CADENCE_RATIO.toFixed(2)}x cadence-parity limit`,
      );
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
  const mainCpu = comparisons.redraw_main_thread_cpu_s;
  if (
    mainCpu.gpui_median !== null &&
    mainCpu.rust_wasm_median !== null &&
    mainCpu.gpui_median > mainCpu.rust_wasm_median
  ) {
    regressions.push(
      `GPUI redraw main-thread CPU (${mainCpu.gpui_median.toFixed(3)} s) exceeds rust-wasm (${mainCpu.rust_wasm_median.toFixed(3)} s)`,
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
  const floodDsr = comparisons.flood_dsr_p95_ms;
  if (
    floodDsr.gpui_median !== null &&
    floodDsr.rust_wasm_median !== null &&
    floodDsr.gpui_median > floodDsr.rust_wasm_median
  ) {
    regressions.push(
      `GPUI flood DSR p95 latency (${floodDsr.gpui_median.toFixed(2)} ms) is worse than rust-wasm (${floodDsr.rust_wasm_median.toFixed(2)} ms)`,
    );
  }
  const rss = comparisons.rss_mib;
  if (
    rss.gpui_median !== null &&
    rss.rust_wasm_median !== null &&
    rss.gpui_median > rss.rust_wasm_median
  ) {
    regressions.push(
      `GPUI redraw resident memory (${rss.gpui_median.toFixed(2)} MiB) exceeds rust-wasm (${rss.rust_wasm_median.toFixed(2)} MiB)`,
    );
  }
  const floodRss = comparisons.flood_rss_mib;
  if (
    floodRss.gpui_median !== null &&
    floodRss.rust_wasm_median !== null &&
    floodRss.gpui_median > floodRss.rust_wasm_median
  ) {
    regressions.push(
      `GPUI flood resident memory (${floodRss.gpui_median.toFixed(2)} MiB) exceeds rust-wasm (${floodRss.rust_wasm_median.toFixed(2)} MiB)`,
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
    flood_rss_mib: spreadByArm("flood", (r) => r.rss_mib),
    idle_cpu_pct: spreadByArm("idle", (r) =>
      typeof r.idle_cpu_pct === "number"
        ? r.idle_cpu_pct
        : r.wall_s > 0
          ? (100 * r.process_cpu_s) / r.wall_s
          : null,
    ),
  };

  const renderer_only = {
    redraw_main_thread_cpu_s: spreadByArm("redraw", (r) => r.renderer_only?.main_thread_cpu_s),
    redraw_process_cpu_s: spreadByArm("redraw", (r) => r.renderer_only?.process_cpu_s),
    rss_mib: spreadByArm("redraw", (r) => r.renderer_only?.rss_mib),
    idle_cpu_pct: spreadByArm("idle", (r) => r.renderer_only?.idle_cpu_pct),
  };

  /** @param {Stage1Arm} arm */
  const breakdownForArm = (arm) => {
    /** @type {Record<ProcessRole, Record<string, SpreadStats | null>>} */
    const roles = {
      host: {},
      renderer: {},
      gpu: {},
      network: {},
    };
    for (const role of PROCESS_ROLES) {
      roles[role] = {
        rss_mib: spreadFor("redraw", arm, (r) => r.process_breakdown?.[role]?.rss_mib),
        redraw_process_cpu_s: spreadFor(
          "redraw",
          arm,
          (r) => r.process_breakdown?.[role]?.process_cpu_s,
        ),
        idle_cpu_pct: spreadFor("idle", arm, (r) => r.process_breakdown?.[role]?.idle_cpu_pct),
      };
    }
    return roles;
  };

  const process_breakdown = {
    gpui: breakdownForArm("gpui"),
    "rust-wasm": breakdownForArm("rust-wasm"),
    "xterm-webgl": breakdownForArm("xterm-webgl"),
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
    renderer_backend: input.renderer_backend ?? "unknown",
    software_renderer_detected: Boolean(input.software_renderer_detected),
    ptyd_protocol: PTYD_PROTOCOL,
    gpui_version: input.gpui_version ?? "0.3.0",
    runs_per_arm: input.runs_per_arm ?? Math.floor(runs.filter((r) => r.mode === "redraw" && r.arm === "gpui").length),
    modes: [...MODES],
    arms: [...ARMS],
    primary_baseline: PRIMARY_BASELINE_ARM,
    reference_arms: [...REFERENCE_ARMS],
    ...(schemaNote ? { schema_note: schemaNote } : {}),
    summary,
    renderer_only,
    process_breakdown,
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
    ["rss_mib", "Redraw resident memory RSS (MiB)"],
    ["flood_rss_mib", "Flood resident memory RSS (MiB)"],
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
    `- **Renderer**: \`${report.renderer_backend}\` | Software renderer detected: \`${report.software_renderer_detected}\``,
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

  /** @param {SpreadStats | null | undefined} stats */
  const fmtMed = (stats) =>
    stats && typeof stats.median === "number" && Number.isFinite(stats.median)
      ? stats.median.toFixed(4)
      : "n/a";

  /** @param {string} label @param {Stage1Arm} arm @param {string} summaryKey @param {string} roleKey */
  const formatBreakdownRow = (label, arm, summaryKey, roleKey) => {
    const fullTree =
      summaryKey === "redraw_process_cpu_s"
        ? computeSpread(
            report.runs
              .filter((r) => r.mode === "redraw" && r.arm === arm)
              .map((r) => r.process_cpu_s),
          )
        : report.summary[summaryKey]?.[arm];
    const rendererOnly = report.renderer_only?.[roleKey]?.[arm];
    const armBreakdown = report.process_breakdown?.[arm];
    return `| ${label} | \`${arm}\` | **${fmtMed(fullTree)}** | ${fmtMed(rendererOnly)} | ${fmtMed(armBreakdown?.host?.[roleKey])} | ${fmtMed(armBreakdown?.renderer?.[roleKey])} | ${fmtMed(armBreakdown?.gpu?.[roleKey])} | ${fmtMed(armBreakdown?.network?.[roleKey])} |`;
  };

  lines.push(
    "",
    "## Process Tree & Per-Role Breakdown (Medians)",
    "",
    "| Metric | Arm | Full Tree | Renderer Only | Host | Renderer | GPU | Network |",
    "| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |",
    ...ARMS.map((arm) => formatBreakdownRow("Resident memory RSS (MiB)", arm, "rss_mib", "rss_mib")),
    ...ARMS.map((arm) =>
      formatBreakdownRow("Redraw process CPU (s)", arm, "redraw_process_cpu_s", "redraw_process_cpu_s"),
    ),
    ...ARMS.map((arm) =>
      formatBreakdownRow("Idle CPU (% of 1 core)", arm, "idle_cpu_pct", "idle_cpu_pct"),
    ),
  );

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
    "| Iter | Mode | Arm | Engine | PID | Wall (s) | Main CPU (s) | Proc CPU (s) | RSS (MiB) | Idle CPU (%) | Frame p95 (ms) | Paint n | DSR p95 (ms) | DSR n | Flood (MiB/s) |",
    "| ---: | --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
    ...report.runs.map((r) => {
      const num = (/** @type {number | null | undefined} */ v, d = 2) =>
        typeof v === "number" && Number.isFinite(v) ? v.toFixed(d) : "n/a";
      const engine = r.observed_engine ?? "n/a";
      return `| ${r.iteration} | ${r.mode} | \`${r.arm}\` | \`${engine}\` | ${r.renderer_pid} | ${num(r.wall_s, 2)} | ${num(r.main_thread_cpu_s, 3)} | ${num(r.process_cpu_s, 3)} | ${num(r.rss_mib, 2)} | ${num(r.idle_cpu_pct, 3)} | ${num(r.frame_p95_ms, 2)} | ${r.frame_intervals ?? "n/a"} | ${num(r.dsr_p95_ms, 2)} | ${r.dsr_n ?? "n/a"} | ${num(r.mb_per_s, 2)} |`;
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
 * Periodically emits `DSR` (`CSI 6 n`) probes on `stdout` and measures round-trip
 * latency from matching `CSI <row>;<col> R` replies arriving on `stdin`.
 *
 * Uses a bounded cross-chunk carry buffer (matching `waitForLiveDsrReady`) so
 * replies split across arbitrary PTY read boundaries are never dropped and
 * never shift `pending.shift()` timestamps for subsequent probes.
 *
 * @param {import("node:events").EventEmitter} stdin
 * @param {{ write: (chunk: string) => unknown }} stdout
 * @param {{ intervalMs?: number, drainMs?: number, now?: () => number }} [options]
 */
export function createDsrProbe(stdin, stdout, options = {}) {
  const intervalMs = options.intervalMs ?? DSR_EVERY_MS;
  const drainMs = options.drainMs ?? DSR_DRAIN_MS;
  const now = options.now ?? (() => performance.now());
  /** @type {number[]} */
  const pending = [];
  /** @type {number[]} */
  const samples = [];
  let buffer = "";
  /** @param {Buffer | string} chunk */
  const onData = (chunk) => {
    buffer += Buffer.isBuffer(chunk) ? chunk.toString("latin1") : String(chunk);
    const re = /\u001b\[\d+;\d+R/g;
    let lastEnd = 0;
    let match;
    while ((match = re.exec(buffer)) !== null) {
      const sent = pending.shift();
      if (sent !== undefined) samples.push(now() - sent);
      lastEnd = match.index + match[0].length;
    }
    if (lastEnd > 0) {
      buffer = buffer.slice(lastEnd);
    }
    if (buffer.length > 1024) {
      const lastEsc = buffer.lastIndexOf("\u001b");
      if (lastEsc >= 0 && buffer.length - lastEsc <= 128) {
        buffer = buffer.slice(lastEsc);
      } else {
        buffer = buffer.slice(-128);
      }
    }
  };
  stdin.on("data", onData);
  const send = () => {
    pending.push(now());
    stdout.write(DSR);
  };
  const timer = intervalMs > 0 ? setInterval(send, intervalMs) : null;
  return {
    samples,
    send,
    async drain() {
      if (timer !== null) clearInterval(timer);
      send();
      const deadline = now() + drainMs;
      while (pending.length > 0 && now() < deadline) {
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
 * Writes `targetBytes` of formatted flood lines to `stdout`, yielding to the
 * event loop via `setImmediate` after every `yieldEveryBytes` (default 64 KiB)
 * written so `setInterval` DSR probes and `stdin` reply listeners can run even
 * when `stdout` is a blocking Unix TTY where `stdout.write()` returns `true`.
 * Keeps the `drain` fallback whenever `stdout.write()` returns `false`.
 *
 * @param {{ write: (chunk: string) => boolean, once: (event: string, listener: () => void) => unknown }} stdout
 * @param {number} targetBytes
 * @param {{ yieldEveryBytes?: number }} [options]
 * @returns {Promise<{ bytes: number, lines: number, yields: number }>}
 */
export async function writeFloodPayload(stdout, targetBytes, options = {}) {
  const yieldEveryBytes = options.yieldEveryBytes ?? FLOOD_YIELD_CHUNK_BYTES;
  let bytes = 0;
  let lines = 0;
  let yields = 0;
  let bytesSinceYield = 0;
  for (let n = 0; bytes < targetBytes; n += 1) {
    const line = `\u001b[3${n % 7}m${String(n).padStart(9, "0")} ${"flood ".repeat(11)}\u001b[0m\r\n`;
    const lineBytes = Buffer.byteLength(line);
    bytes += lineBytes;
    lines += 1;
    bytesSinceYield += lineBytes;
    if (!stdout.write(line)) {
      await new Promise((resolve) => {
        stdout.once("drain", () => resolve(undefined));
      });
      bytesSinceYield = 0;
    } else if (yieldEveryBytes > 0 && bytesSinceYield >= yieldEveryBytes && bytes < targetBytes) {
      await new Promise((resolve) => {
        setImmediate(() => resolve(undefined));
      });
      bytesSinceYield = 0;
      yields += 1;
    }
  }
  return { bytes, lines, yields };
}

/**
 * Writes the child readiness marker after renderer attach and calibration
 * complete, then waits for the parent harness to capture `telemetryBefore`
 * and write `ackFile` before the timed workload begins.
 *
 * @param {string | undefined} readyFile
 * @param {string | undefined} ackFile
 * @param {{ timeoutMs?: number, pollIntervalMs?: number }} [options]
 */
export async function signalReadyAndWaitForAck(readyFile, ackFile, options = {}) {
  const timeoutMs = options.timeoutMs ?? 30_000;
  const pollIntervalMs = options.pollIntervalMs ?? 15;
  if (readyFile) {
    writeFileSync(readyFile, `${JSON.stringify({ ready_at: new Date().toISOString() })}\n`, "utf8");
  }
  if (!ackFile) return;
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (existsSync(ackFile)) return;
    await new Promise((resolve) => setTimeout(resolve, pollIntervalMs));
  }
  if (existsSync(ackFile)) return;
  throw new Error(`Timed out after ${timeoutMs}ms waiting for telemetry ack file ${ackFile}`);
}

/**
 * Executes one workload session (`redraw`, `flood`, or `idle`) over the given
 * PTY stream pair, performing the ready-and-ack handshake strictly after
 * `waitForLiveDsrReady` (and `FRAME_CALIBRATE_MS` in `redraw` mode) finishes.
 *
 * @param {Record<string, string>} args
 * @param {{
 *   stdin: import("node:events").EventEmitter & { columns?: number },
 *   stdout: { write: (chunk: string) => boolean, once: (event: string, fn: () => void) => unknown, on: (event: string, fn: () => void) => unknown, columns?: number, rows?: number },
 *   calibrateMs?: number,
 *   dsrOptions?: { timeoutMs?: number, probeIntervalMs?: number, settleMs?: number },
 *   ackOptions?: { timeoutMs?: number, pollIntervalMs?: number },
 * }} io
 */
export async function runWorkloadSession(args, io) {
  const mode = args.mode;
  const arm = args.arm;
  const resultFile = args.resultFile;
  if (!resultFile) throw new Error("--workload-child requires --result-file <path>");
  const { stdin, stdout } = io;
  const calibrateMs = io.calibrateMs ?? FRAME_CALIBRATE_MS;
  const cols = Number(args.cols ?? stdout.columns ?? 80);
  const rows = Number(args.rows ?? stdout.rows ?? 24);
  const seconds = Number(args.seconds ?? (mode === "idle" ? 30 : 15));
  const hz = Number(args.hz ?? 60);
  const mib = Number(args.mib ?? 50);

  /** @type {Record<string, unknown>} */
  let payload = {};
  const probeEngine = async () =>
    arm === "gpui" ? "gpui" : await queryObservedEngine(stdin, stdout);

  if (mode === "redraw") {
    // Wait for live renderer attach and post-replay DSR reply before calibrating.
    await waitForLiveDsrReady(stdin, stdout, io.dsrOptions);
    const initialEngine = await probeEngine();
    const calProbe = createFrameProbeDriver(
      /** @type {NodeJS.ReadStream} */ (/** @type {unknown} */ (stdin)),
      /** @type {NodeJS.WriteStream} */ (/** @type {unknown} */ (stdout)),
    );
    calProbe.start();
    await new Promise((resolve) => setTimeout(resolve, calibrateMs));
    const calReply = await calProbe.stop();
    calProbe.close();
    const periodMs = calReply && calReply.n > 0 && calReply.p50 > 0 ? calReply.p50 : null;

    await signalReadyAndWaitForAck(args.readyFile, args.ackFile, io.ackOptions);

    stdout.write("\u001b[?1049h\u001b[?25l");
    const frameProbe = createFrameProbeDriver(
      /** @type {NodeJS.ReadStream} */ (/** @type {unknown} */ (stdin)),
      /** @type {NodeJS.WriteStream} */ (/** @type {unknown} */ (stdout)),
    );
    frameProbe.start(periodMs ?? undefined);
    const dsr = createDsrProbe(
      /** @type {NodeJS.ReadStream} */ (/** @type {unknown} */ (stdin)),
      /** @type {NodeJS.WriteStream} */ (/** @type {unknown} */ (stdout)),
    );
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
    const observedEngine = (await probeEngine()) ?? initialEngine;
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
    await waitForLiveDsrReady(stdin, stdout, io.dsrOptions);
    const initialEngine = await probeEngine();
    await signalReadyAndWaitForAck(args.readyFile, args.ackFile, io.ackOptions);
    const targetBytes = mib * 1024 * 1024;
    const dsr = createDsrProbe(
      /** @type {NodeJS.ReadStream} */ (/** @type {unknown} */ (stdin)),
      /** @type {NodeJS.WriteStream} */ (/** @type {unknown} */ (stdout)),
    );
    const start = performance.now();
    const { bytes } = await writeFloodPayload(stdout, targetBytes);
    const lost = await dsr.drain();
    const wallS = (performance.now() - start) / 1000;
    const observedEngine = (await probeEngine()) ?? initialEngine;
    const dsrSorted = [...dsr.samples].sort((a, b) => a - b);
    payload = {
      observed_engine: observedEngine,
      wall_s: round4(wallS),
      bytes,
      mb_per_s: round4(bytes / (1024 * 1024) / Math.max(wallS, 0.001)),
      dsr_n: dsrSorted.length,
      dsr_lost: lost,
      dsr_p50_ms: dsrSorted.length ? round4(percentileSorted(dsrSorted, 0.5)) : null,
      dsr_p95_ms: dsrSorted.length ? round4(percentileSorted(dsrSorted, 0.95)) : null,
    };
  } else if (mode === "idle") {
    await waitForLiveDsrReady(stdin, stdout, io.dsrOptions);
    const initialEngine = await probeEngine();
    stdout.write(`stage1-ab idle (${seconds}s)\r\n`);
    await signalReadyAndWaitForAck(args.readyFile, args.ackFile, io.ackOptions);
    const start = performance.now();
    await new Promise((resolve) => setTimeout(resolve, seconds * 1000));
    const observedEngine = (await probeEngine()) ?? initialEngine;
    payload = {
      observed_engine: observedEngine,
      wall_s: round4((performance.now() - start) / 1000),
    };
  } else {
    throw new Error(`Unknown workload mode: ${mode}`);
  }

  writeFileSync(resultFile, `${JSON.stringify(payload)}\n`, "utf8");
  return payload;
}

/**
 * Runs inside the live `waylode-ptyd` PTY slave for one `(mode, arm)` run.
 * @param {Record<string, string>} args
 */
async function runWorkloadChild(args) {
  const { stdin, stdout } = process;
  if (!stdin.isTTY || !stdout.isTTY) {
    throw new Error("--workload-child must run inside a live PTY session");
  }
  stdin.setRawMode(true);
  stdin.resume();
  try {
    await runWorkloadSession(args, { stdin, stdout });
  } finally {
    stdin.setRawMode(false);
    stdin.pause();
  }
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
 * @param {{ scrollback?: number }} [options]
 */
export async function startXtermWebglBridge(socketPath, cols, rows, options = {}) {
  const defaultScrollback =
    typeof options.scrollback === "number" &&
    Number.isInteger(options.scrollback) &&
    options.scrollback > 0
      ? options.scrollback
      : AGENT_SCROLLBACK_ROWS;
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
    const scrollbackParam = Number(params.get("scrollback"));
    const scrollback = Number.isInteger(scrollbackParam) && scrollbackParam > 0 ? scrollbackParam : ${defaultScrollback};
    const term = new Terminal({ cols: ${cols}, rows: ${rows}, scrollback, allowProposedApi: true });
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
export function parseCliArgs(argv) {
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
    if (
      key === "--workload-child" ||
      key === "--skip-build" ||
      key === "--no-agent" ||
      key === "--allow-software-display"
    ) {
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
 * Snapshots existing WebKit helper PIDs (`WebKit.WebContent`, `WebKit.GPU`,
 * `WebKit.Networking`, and Linux WebKitGTK equivalents) so macOS WKWebView
 * XPC discovery only matches helpers spawned for the current run.
 * @param {string} [psOutput]
 * @returns {Set<number>}
 */
export function snapshotWebKitProcessPids(psOutput) {
  const pids = new Set();
  try {
    const raw =
      psOutput ?? execFileSync("ps", ["-eo", "pid=,ppid=,comm=,args="], { encoding: "utf8" });
    for (const entry of parsePsEntries(raw)) {
      if (classifyWebKitHelperRole(entry) !== null) {
        pids.add(entry.pid);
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
 * Orchestrates the parent side of the ready-and-ack telemetry bracket:
 * waits for `readyFile`, samples `telemetryBefore`, writes `ackFile` so the
 * timed workload begins immediately, waits for `resultFile`, and samples
 * `telemetryAfter`.
 *
 * @template T
 * @param {{
 *   readyFile: string,
 *   ackFile: string,
 *   resultFile: string,
 *   readyTimeoutMs: number,
 *   resultTimeoutMs: number,
 *   processMonitor?: ReturnType<typeof createChildProcessMonitor> | null,
 *   bridge?: {
 *     onError: (listener: (err: Error) => void) => () => void,
 *     getLastError: () => Error | null,
 *   } | null,
 *   sampleBefore: () => Promise<T> | T,
 *   sampleAfter: () => Promise<T> | T,
 * }} options
 * @returns {Promise<{ before: T, after: T }>}
 */
export async function executeReadyAckBracket(options) {
  const abortOpts = {
    processMonitor: options.processMonitor ?? null,
    bridge: options.bridge ?? null,
  };
  await waitForFileOrAbort(options.readyFile, options.readyTimeoutMs, abortOpts);
  const before = await options.sampleBefore();
  writeFileSync(
    options.ackFile,
    `${JSON.stringify({ ack_at: new Date().toISOString() })}\n`,
    "utf8",
  );
  await waitForFileOrAbort(options.resultFile, options.resultTimeoutMs, abortOpts);
  const after = await options.sampleAfter();
  return { before, after };
}

/**
 * Queries `ps` and returns the current process tree for `arm`.
 * @param {Stage1Arm} arm
 * @param {{
 *   parentPid?: number,
 *   sessionHint?: string,
 *   preferredPid?: number,
 *   excludePids?: Iterable<number>,
 *   allowUnparentedWebKit?: boolean,
 * }} options
 */
function discoverCurrentProcessTree(arm, options) {
  const psOut = execFileSync("ps", ["-eo", "pid=,ppid=,comm=,args="], { encoding: "utf8" });
  return discoverProcessTree(arm, psOut, options);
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
    const tree = discoverCurrentProcessTree(arm, options);
    if (tree.rendererPid !== null) return tree.rendererPid;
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

  const allowSoftwareDisplay = args.allowSoftwareDisplay === "true";
  const display = detectLiveDisplay({ allowSoftwareDisplay });
  if (!display.ok) {
    throw new Error(
      `Aborting Stage 1 live A/B benchmark: ${display.reason}.`,
    );
  }
  if (display.software_renderer_detected && display.reason) {
    process.stderr.write(`Warning: ${display.reason}\n`);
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

  const agentMode = !args.noAgent;
  const scrollbackRows = resolveStage1Scrollback(agentMode);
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

  const bridge = useBrowserFallback
    ? await startXtermWebglBridge(socketPath, cols, rows, { scrollback: scrollbackRows })
    : null;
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
      const sessionId = `term-${process.pid}-${(idx + 1).toString(16)}${agentMode ? "" : "-shell"}`;
      const readyFile = path.join(workDir, `${runTag}.ready`);
      const ackFile = path.join(workDir, `${runTag}.ack`);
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
            "--ready-file",
            readyFile,
            "--ack-file",
            ackFile,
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
      /** @type {{ parentPid?: number, sessionHint?: string, preferredPid?: number, excludePids?: Iterable<number>, allowUnparentedWebKit?: boolean }} */
      let discoveryOptions = {};

      try {
        if (step.arm === "gpui") {
          // Intentionally omit `--exit-on-session-end` so `waylode-gpui-term`
          // stays alive until after `sampleProcessTreeTelemetry`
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
          if (agentMode) gpuiArgs.push("--agent");
          rendererProc = spawn(gpuiBin, gpuiArgs, { stdio: ["ignore", "ignore", "pipe"] });
          rendererMonitor = createChildProcessMonitor(rendererProc, "waylode-gpui-term");
          discoveryOptions = { preferredPid: rendererProc.pid, sessionHint: sessionId };
          rendererPid = await waitForRendererPid("gpui", discoveryOptions, 10_000, rendererMonitor);
        } else if (args.xtermPid) {
          rendererPid = Number(args.xtermPid);
          discoveryOptions = { preferredPid: rendererPid };
        } else if (useBrowserFallback && bridge) {
          profileDir = path.join(workDir, `chrome-${idx}`);
          mkdirSync(profileDir, { recursive: true });
          const url = `http://127.0.0.1:${bridge.port}/?session=${encodeURIComponent(sessionId)}&scrollback=${scrollbackRows}`;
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
          discoveryOptions = { parentPid: rendererProc.pid };
          rendererPid = await waitForRendererPid(
            "xterm-webgl",
            discoveryOptions,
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
          const existingWebKitPids = snapshotWebKitProcessPids();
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
          discoveryOptions = {
            parentPid: rendererProc.pid,
            excludePids: existingWebKitPids,
            allowUnparentedWebKit: process.platform === "darwin",
          };
          rendererPid = await waitForRendererPid(
            step.arm,
            discoveryOptions,
            20_000,
            rendererMonitor,
          );
        }

        const sampleTree = () => {
          const tree = discoverCurrentProcessTree(step.arm, discoveryOptions);
          if (tree.processes.length === 0) {
            return sampleProcessTreeTelemetry({
              rendererPid,
              processes: [{ pid: rendererPid, role: "renderer" }],
            });
          }
          return sampleProcessTreeTelemetry(tree);
        };

        let loadStart = 0;
        let loadEnd = 0;
        const readyTimeoutMs = 45_000;
        const resultTimeoutMs = (Number(durationSeconds) + 60) * 1000;
        const { before: telemetryBefore, after: telemetryAfter } = await executeReadyAckBracket({
          readyFile,
          ackFile,
          resultFile,
          readyTimeoutMs,
          resultTimeoutMs,
          processMonitor: rendererMonitor,
          bridge: step.arm === "xterm-webgl" ? bridge : null,
          sampleBefore: () => {
            loadStart = loadavg()[0];
            return sampleTree();
          },
          sampleAfter: () => {
            const sample = sampleTree();
            loadEnd = loadavg()[0];
            return sample;
          },
        });

        const childMetrics = /** @type {Record<string, unknown>} */ (
          JSON.parse(readFileSync(resultFile, "utf8"))
        );
        const wallS = Number(childMetrics.wall_s ?? 0);
        const delta = computeProcessTreeDelta(telemetryBefore, telemetryAfter, wallS, step.mode);
        const primaryRendererPid = telemetryAfter.rendererPid ?? rendererPid;

        /** @type {AbRunRecord} */
        const record = {
          at: new Date().toISOString(),
          iteration: step.iteration,
          mode: step.mode,
          arm: step.arm,
          renderer_pid: primaryRendererPid,
          process_pids: delta.total.pids,
          wall_s: round4(wallS),
          main_thread_cpu_s: delta.total.main_thread_cpu_s,
          process_cpu_s: delta.total.process_cpu_s,
          rss_mib: delta.total.rss_mib,
          ...(step.mode === "idle" ? { idle_cpu_pct: delta.total.idle_cpu_pct ?? null } : {}),
          renderer_only: delta.renderer_only,
          process_breakdown: delta.process_breakdown,
          ...childMetrics,
          host: { load_start: loadStart, load_end: loadEnd, cpus: cpus().length },
        };

        records.push(record);
        appendFileSync(rawJsonl, `${JSON.stringify(record)}\n`, "utf8");
        process.stderr.write(
          `[${idx + 1}/${schedule.length}] iter=${step.iteration} ${step.mode}/${step.arm} engine=${record.observed_engine ?? "n/a"} pid=${primaryRendererPid} tree=${delta.total.pids.length} rss=${record.rss_mib ?? "n/a"}MiB\n`,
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
    live_display_verified: display.live_display_verified,
    display_surface: display.surface,
    renderer_backend: display.renderer_backend,
    software_renderer_detected: display.software_renderer_detected,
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
  /** @type {VerdictInput & { runs_per_arm?: number, gpui_version?: string }} */
  let input;
  if (raw.startsWith("{") && !raw.includes("\n{")) {
    const parsed = JSON.parse(raw);
    input = {
      build_profile: parsed.build_profile ?? "unknown",
      headless: Boolean(parsed.headless),
      live_display_verified: Boolean(parsed.live_display_verified),
      display_surface: parsed.display_surface ?? "headless",
      renderer_backend: parsed.renderer_backend ?? "unknown",
      software_renderer_detected: Boolean(parsed.software_renderer_detected),
      platform: parsed.platform ?? platform(),
      arch: parsed.arch ?? arch(),
      gpui_version: parsed.gpui_version,
      runs_per_arm: parsed.runs_per_arm,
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
      renderer_backend: "unknown",
      software_renderer_detected: false,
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
        "  --no-agent            Use 10,000-row shell scrollback on all arms (default: 4,000-row agent mode)",
        "  --skip-build          Skip cargo build --release in crates/waylode-gpui-term",
        "  --allow-software-display  Allow non-gating diagnostic runs on Xvfb or software Vulkan/OpenGL",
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
