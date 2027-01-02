#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Head-to-head desktop benchmark on Linux (Xvfb) and macOS (GPU-backed): the
 * same outside observer for every app.
 *
 * Each app gets a copy of a prepared profile (or an empty one), opens the
 * same repository, and is judged only by what reaches the screen. No app is
 * asked whether it is ready, so none can flatter itself.
 *
 *   first_window  spawn until the picture first changes
 *   ready         spawn until the picture reaches, and stays in, the state it
 *                 has at the end of a fixed watch. The watch is the same length
 *                 for every app, so a still splash screen is not "loaded"
 *   graph         the same, for the commit list alone (`graphRect`)
 *   status        a tracked file is modified, until the part of the window that
 *                 lists changed files changes (`statusRect`), so a clock or a
 *                 gauge elsewhere does not count. Each round waits a
 *                 different time first, so an app that polls is met at
 *                 different points of its cycle
 *   scroll        distinct pictures per second while the wheel turns
 *   memory        resident memory of the app's whole process tree at the end
 *                 of the watch (PSS on Linux; `footprint` phys_footprint with
 *                 `ps` RSS fallback on macOS), split into host vs WebContent
 *
 * Runs are interleaved: every round runs each app once, and the starting app
 * moves on by one each round, so drift on the host reaches all of them.
 *
 * The config lists apps and repositories (see docs/parity/runs/README.md):
 *   { "wheelHz": 120,
 *     "apps": [{ "id", "name", "version", "argv": ["...", "{repo}"], "env": {},
 *                "profile": "<folder copied in, may hold {repoId}>",
 *                "scrollAt": [x, y], "statusRect": [x, y, width, height],
 *                "graphRect": [x, y, width, height] }],
 *     "repos": [{ "id", "url", "path", "touch": "<tracked file>",
 *                 "watchMs": 15000 }] }
 *
 * Read an app's licence before adding it. Some forbid benchmarking.
 *
 * Usage:
 *   node scripts/bench-head-to-head.mjs --config <file> --json <file>
 *     [--rounds 5] [--shots <dir>] [--app <id>] [--repo <id>]
 *     [--wheel-hz <rate>] [--platform linux|macos]
 *
 * Linux uses Xvfb software drawing (wheel default ~62.5 Hz). macOS uses
 * hardware-accelerated ScreenCaptureKit / CoreGraphics window capture and
 * CGEvent scroll wheel input (wheel default 120 Hz) and requires Screen
 * Recording and Accessibility permissions.
 */

import { spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  closeSync,
  cpSync,
  existsSync,
  fstatSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readFileSync,
  readSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { isolatedEnv, summarizeNs } from "./bench-startup.mjs";
import { parseFootprint } from "./footprint-summary.mjs";
import { parsePs } from "./native-sample.mjs";

export const WIDTH = 1440;
export const HEIGHT = 900;
const POLL_MS = 8;
const SETTLE_MS = 2500;
const WATCH_MS = 15_000;
/** The picture is compared in tiles of this many samples each way. */
const TILE = 8;
/** Two pictures are the same state when at most this share of tiles differ: a gauge or a caret may tick. */
export const SAME_STATE = 0.02;
const STATUS_TIMEOUT_MS = 20_000;
const SCROLL_MS = 3000;
/** Fewer changed samples than this is a blinking caret or a spinner tick, not a new picture. */
export const MIN_CHANGED = 40;
/** Magic number ("H2HM" little-endian) for the macOS raw BGRA framebuffer file. */
export const FB_MAGIC = 0x4d483248;
export const FB_HEADER_BYTES = 16;
const DEFAULT_LINUX_WHEEL_HZ = 62.5;
const DEFAULT_MACOS_WHEEL_HZ = 120;

const MACOS_HELPER_SOURCE = fileURLToPath(new URL("./bench-head-to-head-macos.swift", import.meta.url));

const sleep = (/** @type {number} */ ms) => new Promise((r) => setTimeout(r, ms));
const now = () => Number(process.hrtime.bigint()) / 1e6;

/**
 * @typedef {{
 *   frame(rect?: number[]): Uint32Array,
 *   ppm(): Buffer,
 *   close(): void,
 * }} BenchScreen
 */

/**
 * @typedef {{
 *   totalBytes: number,
 *   hostBytes: number,
 *   webContentBytes: number,
 *   pids: number[],
 *   webContentPids: number[],
 * }} MemorySample
 */

/**
 * @typedef {{
 *   ok: boolean,
 *   screenRecording: boolean,
 *   accessibility: boolean,
 *   displayRefreshHz: number,
 *   gpu: string,
 * }} MacOSProbeResult
 */

/**
 * @typedef {{
 *   screen: BenchScreen,
 *   envOverrides: Record<string, string>,
 *   onSpawn(pid: number): Promise<void>,
 *   measureMemory(pid: number): MemorySample,
 *   startScroll(pid: number, at: number[], durationMs: number): { stop(): void },
 *   signalApp(pid: number, signal: NodeJS.Signals): void,
 *   teardown(): Promise<void>,
 * }} PlatformSession
 */

/**
 * @typedef {{
 *   id: "linux" | "macos",
 *   defaultWheelHz: number,
 *   hostMetadata(wheelHz: number): {
 *     display: string,
 *     hostExtra: Record<string, unknown>,
 *     wheelHz: number,
 *   },
 *   prepareSession(ctx: {
 *     dir: string,
 *     marker: string,
 *     app: any,
 *     repo: any,
 *     wheelHz: number,
 *   }): Promise<PlatformSession>,
 * }} PlatformAdapter
 */

/**
 * How many sampled pixels differ between two frames.
 * @param {Uint32Array} a @param {Uint32Array} b
 */
export function changedSamples(a, b) {
  let n = 0;
  for (let i = 0; i < a.length; i += 1) if (a[i] !== b[i]) n += 1;
  return n;
}

/**
 * One number per tile of a frame, so a whole startup can be kept in memory.
 * @param {Uint32Array} frame @param {number} columns samples per row
 */
export function tiles(frame, columns) {
  const across = Math.ceil(columns / TILE);
  const out = new Uint32Array(across * Math.ceil(frame.length / columns / TILE));
  for (let i = 0; i < frame.length; i += 1) {
    const t = Math.floor(Math.floor(i / columns) / TILE) * across + Math.floor((i % columns) / TILE);
    out[t] = Math.imul(out[t] ^ frame[i], 16777619) + 1;
  }
  return out;
}

/**
 * The tiles that lie inside a part of the window.
 * @param {number[]} rect x, y, width and height in pixels
 */
export function tilesIn([left, top, width, height]) {
  const side = TILE * 3;
  const across = Math.ceil(WIDTH / side);
  const out = [];
  for (let y = Math.ceil(top / side); (y + 1) * side <= top + height; y += 1) {
    for (let x = Math.ceil(left / side); (x + 1) * side <= left + width; x += 1) out.push(y * across + x);
  }
  return out;
}

/**
 * When the window first drew, and when it reached the state it ended in.
 * @param {{ at: number, tiles: Uint32Array }[]} states every picture seen, in order
 */
export function startupTimes(states) {
  if (states.length === 0) return null;
  const end = states[states.length - 1].tiles;
  let ready = states.length - 1;
  while (ready > 0 && changedSamples(states[ready - 1].tiles, end) <= end.length * SAME_STATE) ready -= 1;
  return { firstWindowMs: states[0].at, readyMs: states[ready].at };
}

/**
 * Every app once per round; the order rotates.
 * @template T @param {T[]} apps @param {number} rounds
 */
export function schedule(apps, rounds) {
  return Array.from({ length: rounds }, (_, r) => apps.map((_a, i) => apps[(i + r) % apps.length]));
}

/**
 * Samples every 3rd pixel of every 3rd row from a 32-bit BGRA/BGRX framebuffer.
 * @param {Buffer} raw
 * @param {number} offset
 * @param {number} stride
 * @param {number[]} rect
 */
function sampleBgraGrid(raw, offset, stride, [left, top, width, height]) {
  const out = new Uint32Array(Math.ceil(width / 3) * Math.ceil(height / 3));
  let n = 0;
  for (let y = top; y < top + height; y += 3) {
    const row = offset + y * stride;
    for (let x = left; x < left + width; x += 3) out[n++] = raw.readUInt32LE(row + x * 4) & 0xffffff;
  }
  return out;
}

/**
 * Encodes a 32-bit BGRA/BGRX framebuffer to binary PPM (P6).
 * @param {Buffer} raw
 * @param {number} offset
 * @param {number} stride
 * @param {number} width
 * @param {number} height
 */
function encodeBgraPpm(raw, offset, stride, width, height) {
  const body = Buffer.alloc(width * height * 3);
  let n = 0;
  for (let y = 0; y < height; y += 1) {
    for (let x = 0; x < width; x += 1) {
      const p = raw.readUInt32LE(offset + y * stride + x * 4);
      body[n++] = (p >> 16) & 255;
      body[n++] = (p >> 8) & 255;
      body[n++] = p & 255;
    }
  }
  return Buffer.concat([Buffer.from(`P6\n${width} ${height}\n255\n`), body]);
}

/** Reads the Xvfb framebuffer file. Sampling every 3rd pixel of every 3rd row sees one changed glyph. */
export class XvfbScreen {
  /** @param {string} file */
  constructor(file) {
    this.fd = openSync(file, "r");
    const size = fstatSync(this.fd).size;
    this.raw = Buffer.alloc(size);
    readSync(this.fd, this.raw, 0, size, 0);
    // XWD header: size at 0, bytes per line at 48, colour map entries at 76 (12 bytes each).
    this.stride = this.raw.readUInt32BE(48);
    this.offset = this.raw.readUInt32BE(0) + this.raw.readUInt32BE(76) * 12;
  }
  /** @param {number[]} rect x, y, width and height of the part to read */
  frame(rect = [0, 0, WIDTH, HEIGHT]) {
    readSync(this.fd, this.raw, 0, this.raw.length, 0);
    return sampleBgraGrid(this.raw, this.offset, this.stride, rect);
  }
  /** Binary PPM, readable by most image tools. */
  ppm() {
    this.frame();
    return encodeBgraPpm(this.raw, this.offset, this.stride, WIDTH, HEIGHT);
  }
  close() {
    closeSync(this.fd);
  }
}

/**
 * Reads the shared raw BGRA framebuffer file written by `bench-head-to-head-macos.swift`.
 * Returns a zeroed grid until the first window frame (`seq > 0`) arrives so
 * `watchStartup` detects `first_window` identically to Linux Xvfb.
 */
export class RawFramebufferScreen {
  /** @param {string} file @param {number} [width] @param {number} [height] */
  constructor(file, width = WIDTH, height = HEIGHT) {
    this.file = file;
    this.width = width;
    this.height = height;
    this.stride = width * 4;
    /** @type {number | null} */
    this.fd = null;
    this.raw = Buffer.alloc(FB_HEADER_BYTES + width * height * 4);
    this.seq = 0;
  }
  /** @returns {boolean} */
  #refresh() {
    if (this.fd === null) {
      if (!existsSync(this.file)) return false;
      try {
        this.fd = openSync(this.file, "r");
      } catch {
        return false;
      }
    }
    const size = fstatSync(this.fd).size;
    if (size < this.raw.length) return false;
    const read = readSync(this.fd, this.raw, 0, this.raw.length, 0);
    if (read < this.raw.length) return false;
    if (this.raw.readUInt32LE(0) !== FB_MAGIC) return false;
    const w = this.raw.readUInt32LE(4);
    const h = this.raw.readUInt32LE(8);
    if (w !== this.width || h !== this.height) return false;
    this.seq = this.raw.readUInt32LE(12);
    return this.seq > 0;
  }
  /** @param {number[]} rect x, y, width and height of the part to read */
  frame(rect = [0, 0, this.width, this.height]) {
    if (!this.#refresh()) {
      const [, , width, height] = rect;
      return new Uint32Array(Math.ceil(width / 3) * Math.ceil(height / 3));
    }
    return sampleBgraGrid(this.raw, FB_HEADER_BYTES, this.stride, rect);
  }
  /** Binary PPM, readable by most image tools. */
  ppm() {
    this.#refresh();
    return encodeBgraPpm(this.raw, FB_HEADER_BYTES, this.stride, this.width, this.height);
  }
  close() {
    if (this.fd !== null) {
      closeSync(this.fd);
      this.fd = null;
    }
  }
}

/**
 * Classifies a process command path into `webcontent` (WebKit/Chromium renderer,
 * GPU, or networking helper) vs `host` (main app binary and native helpers).
 * @param {string} command
 * @returns {"host" | "webcontent"}
 */
export function classifyProcessRole(command) {
  if (
    /com\.apple\.WebKit\.(WebContent|Networking|GPU)\b/i.test(command) ||
    /\bWebKit(Web|Network|GPU)Process\b/i.test(command) ||
    /\bHelper\s*\((Renderer|GPU|Plugin)\)/i.test(command) ||
    /--type=(renderer|gpu-process|utility)\b/i.test(command)
  ) {
    return "webcontent";
  }
  return "host";
}

/**
 * True when a macOS process is a launchd-spawned WKWebView helper that is not
 * a direct child of the app PID in `ps`.
 * @param {string} command
 */
export function isWebKitLaunchdProcess(command) {
  return /com\.apple\.WebKit\.(WebContent|Networking|GPU)\b/i.test(command);
}

/**
 * Discovers the macOS process tree rooted at `rootPid` plus any newly spawned
 * launchd WebKit helper processes not present in `baselineWebKitPids`.
 * @param {ReturnType<typeof parsePs>} rows
 * @param {number} rootPid
 * @param {Set<number>} [baselineWebKitPids]
 */
export function discoverMacOSProcesses(rows, rootPid, baselineWebKitPids = new Set()) {
  /** @type {Map<number, ReturnType<typeof parsePs>>} */
  const children = new Map();
  /** @type {Map<number, ReturnType<typeof parsePs>[number]>} */
  const byPid = new Map();
  for (const row of rows) {
    byPid.set(row.pid, row);
    if (!children.has(row.ppid)) children.set(row.ppid, []);
    children.get(row.ppid)?.push(row);
  }
  /** @type {ReturnType<typeof parsePs>} */
  const attributed = [];
  /** @type {Set<number>} */
  const seen = new Set();
  const root = byPid.get(rootPid);
  if (root) {
    const stack = [root];
    seen.add(root.pid);
    while (stack.length > 0) {
      const current = stack.pop();
      if (!current) break;
      attributed.push(current);
      for (const child of children.get(current.pid) ?? []) {
        if (!seen.has(child.pid)) {
          seen.add(child.pid);
          stack.push(child);
        }
      }
    }
  }
  for (const row of rows) {
    if (!seen.has(row.pid) && isWebKitLaunchdProcess(row.command) && !baselineWebKitPids.has(row.pid)) {
      seen.add(row.pid);
      attributed.push(row);
    }
  }
  const hostRows = attributed.filter((r) => classifyProcessRole(r.command) === "host");
  const webContentRows = attributed.filter((r) => classifyProcessRole(r.command) === "webcontent");
  return {
    hostRows,
    webContentRows,
    pids: attributed.map((r) => r.pid),
    webContentPids: webContentRows.map((r) => r.pid),
  };
}

/**
 * Computes total, host, and WebContent memory bytes on macOS using `footprint -v`
 * (`parseFootprint`) with `ps` RSS fallback when `footprint` is unavailable.
 * @param {ReturnType<typeof parsePs>} rows
 * @param {number} rootPid
 * @param {Set<number>} [baselineWebKitPids]
 * @param {(pid: number) => number | null} [readFootprint]
 * @returns {MemorySample}
 */
export function measureMacOSMemory(rows, rootPid, baselineWebKitPids = new Set(), readFootprint = defaultReadMacOSFootprint) {
  const { hostRows, webContentRows, pids, webContentPids } = discoverMacOSProcesses(rows, rootPid, baselineWebKitPids);
  /** @param {ReturnType<typeof parsePs>} list */
  const sumBytes = (list) => {
    let total = 0;
    for (const row of list) {
      const measured = readFootprint(row.pid);
      total += typeof measured === "number" && Number.isFinite(measured) ? measured : row.rssKib * 1024;
    }
    return total;
  };
  const hostBytes = sumBytes(hostRows);
  const webContentBytes = sumBytes(webContentRows);
  return {
    totalBytes: hostBytes + webContentBytes,
    hostBytes,
    webContentBytes,
    pids,
    webContentPids,
  };
}

/**
 * Invokes macOS `footprint -v -p <pid>` and parses `phys_footprint` via `parseFootprint`.
 * @param {number} pid
 * @returns {number | null}
 */
function defaultReadMacOSFootprint(pid) {
  try {
    const res = spawnSync("footprint", ["-v", "-p", String(pid)], { encoding: "utf8", timeout: 10_000 });
    if (res.status !== 0 || !res.stdout) return null;
    return parseFootprint(res.stdout).physFootprintBytes;
  } catch {
    return null;
  }
}

/**
 * Parses the JSON line printed by `bench-head-to-head-macos.swift probe`.
 * @param {string} stdout
 * @returns {MacOSProbeResult}
 */
export function parseMacOSProbeOutput(stdout) {
  const line = stdout
    .split("\n")
    .map((l) => l.trim())
    .find(Boolean);
  if (!line) throw new Error("macOS probe returned empty output");
  const parsed = JSON.parse(line);
  return {
    ok: Boolean(parsed.ok),
    screenRecording: Boolean(parsed.screenRecording),
    accessibility: Boolean(parsed.accessibility),
    displayRefreshHz: Number(parsed.displayRefreshHz) || 60,
    gpu: typeof parsed.gpu === "string" && parsed.gpu.length > 0 ? parsed.gpu : "Unknown macOS GPU",
  };
}

/**
 * Keeps every distinct picture for a fixed time.
 * @param {BenchScreen} screen @param {number} start @param {number} watchMs @param {Uint32Array} blank
 */
async function watchStartup(screen, start, watchMs, blank) {
  /** @type {{ at: number, tiles: Uint32Array }[]} */
  const states = [];
  let last = blank;
  while (now() - start < watchMs) {
    const frame = screen.frame();
    const at = now() - start;
    if (changedSamples(last, frame) >= MIN_CHANGED) {
      states.push({ at, tiles: tiles(frame, Math.ceil(WIDTH / 3)) });
      last = frame;
    }
    await sleep(POLL_MS);
  }
  return states;
}

/**
 * Waits until nothing in a part of the screen has changed for `quietMs`.
 * Null when it never held still, because a change after that proves nothing.
 * @param {BenchScreen} screen @param {number[]} rect @param {number} quietMs @param {number} timeoutMs
 */
async function holdStill(screen, rect, quietMs, timeoutMs) {
  const start = now();
  let since = start;
  let last = screen.frame(rect);
  while (now() - since < quietMs && now() - start < timeoutMs) {
    const frame = screen.frame(rect);
    if (changedSamples(last, frame) > 0) since = now();
    last = frame;
    await sleep(POLL_MS);
  }
  return now() - since >= quietMs ? last : null;
}

/** Undoes the run in progress when the harness itself is stopped. @type {(() => void) | null} */
let abandon = null;

/** @param {string} marker an environment entry every process of the app inherits */
function linuxProcessTree(marker) {
  const pids = [];
  for (const pid of readdirSync("/proc")) {
    if (!/^\d+$/.test(pid)) continue;
    try {
      if (readFileSync(`/proc/${pid}/environ`, "latin1").split("\0").includes(marker)) pids.push(Number(pid));
    } catch {
      // Gone, or not ours.
    }
  }
  return pids;
}

/**
 * Sums proportional resident memory (PSS) on Linux, splitting host vs WebContent.
 * @param {number[]} pids
 * @returns {MemorySample}
 */
function linuxPssMemory(pids) {
  let hostBytes = 0;
  let webContentBytes = 0;
  /** @type {number[]} */
  const webContentPids = [];
  for (const pid of pids) {
    try {
      const pss = Number(/^Pss:\s+(\d+) kB/m.exec(readFileSync(`/proc/${pid}/smaps_rollup`, "utf8"))?.[1] ?? 0) * 1024;
      let comm = "";
      try {
        comm = readFileSync(`/proc/${pid}/comm`, "utf8").trim();
      } catch {
        // Exited while being read.
      }
      if (classifyProcessRole(comm) === "webcontent") {
        webContentBytes += pss;
        webContentPids.push(pid);
      } else {
        hostBytes += pss;
      }
    } catch {
      // Exited while being read.
    }
  }
  return {
    totalBytes: hostBytes + webContentBytes,
    hostBytes,
    webContentBytes,
    pids,
    webContentPids,
  };
}

/**
 * Linux Xvfb + xdotool + `/proc` platform adapter.
 * Preserves the original software-rendered Linux benchmark behavior.
 * @returns {PlatformAdapter}
 */
export function createLinuxAdapter() {
  return {
    id: "linux",
    defaultWheelHz: DEFAULT_LINUX_WHEEL_HZ,
    hostMetadata(wheelHz) {
      return {
        display: `Xvfb ${WIDTH}x${HEIGHT}, software drawing`,
        hostExtra: {},
        wheelHz,
      };
    },
    async prepareSession({ dir, marker, wheelHz }) {
      const display = `:${90 + Math.floor(Number(process.hrtime.bigint() % 900n))}`;
      const xvfb = spawn("Xvfb", [display, "-screen", "0", `${WIDTH}x${HEIGHT}x24`, "-fbdir", dir, "-nolisten", "tcp"], { stdio: "ignore" });
      /** @type {XvfbScreen | null} */
      let screen = null;
      for (let i = 0; !screen; i += 1) {
        try {
          screen = new XvfbScreen(path.join(dir, "Xvfb_screen0"));
          if (screen.stride === 0) throw new Error("not ready");
        } catch (error) {
          screen = null;
          if (i > 200) {
            xvfb.kill();
            throw error;
          }
          await sleep(25);
        }
      }
      await sleep(300);
      const delayMs = Math.max(1, Math.round(1000 / wheelHz));
      const xdo = (/** @type {(string | number)[]} */ ...args) =>
        spawnSync("xdotool", args.map(String), { env: { ...process.env, DISPLAY: display } });
      return {
        screen,
        envOverrides: { DISPLAY: display, LIBGL_ALWAYS_SOFTWARE: "1" },
        async onSpawn() {
          // Xvfb already captures the entire virtual screen before spawn.
        },
        measureMemory() {
          return linuxPssMemory(linuxProcessTree(marker));
        },
        startScroll(_pid, at, durationMs) {
          xdo("mousemove", ...at);
          const repeat = Math.max(1, Math.ceil(durationMs / delayMs));
          const wheel = spawn("xdotool", ["click", "--repeat", String(repeat), "--delay", String(delayMs), "5"], {
            env: { ...process.env, DISPLAY: display },
            stdio: "ignore",
          });
          return {
            stop() {
              wheel.kill();
            },
          };
        },
        signalApp(_pid, signal) {
          for (const pid of linuxProcessTree(marker)) {
            try {
              process.kill(pid, signal);
            } catch {
              // Already gone.
            }
          }
        },
        async teardown() {
          screen?.close();
          xvfb.kill();
          await sleep(100);
        },
      };
    },
  };
}

/**
 * Compiles `scripts/bench-head-to-head-macos.swift` once per source hash into a
 * cached binary in `os.tmpdir()` so each benchmark round starts immediately.
 * @param {string} [sourcePath]
 */
function ensureMacOSHelper(sourcePath = MACOS_HELPER_SOURCE) {
  const hash = createHash("sha256").update(readFileSync(sourcePath)).digest("hex").slice(0, 12);
  const binPath = path.join(os.tmpdir(), `waylode-h2h-macos-${hash}`);
  if (existsSync(binPath)) return binPath;
  const res = spawnSync(
    "swiftc",
    [
      "-O",
      sourcePath,
      "-o",
      binPath,
      "-framework",
      "AppKit",
      "-framework",
      "CoreGraphics",
      "-framework",
      "CoreMedia",
      "-framework",
      "ScreenCaptureKit",
      "-framework",
      "Metal",
    ],
    { encoding: "utf8" },
  );
  if (res.error) throw res.error;
  if (res.status !== 0) {
    throw new Error(`failed to compile macOS helper (${sourcePath}): ${res.stderr || res.stdout}`);
  }
  return binPath;
}

/**
 * macOS GPU-backed platform adapter using `bench-head-to-head-macos.swift`
 * (ScreenCaptureKit / CoreGraphics window capture + CGEvent wheel input) and
 * `ps` + `footprint -v` process memory accounting.
 * @param {{ helperBinary?: string, probe?: MacOSProbeResult }} [options]
 * @returns {PlatformAdapter}
 */
export function createMacOSAdapter(options = {}) {
  /** @type {string | null} */
  let helperBin = options.helperBinary ?? null;
  /** @type {MacOSProbeResult | null} */
  let cachedProbe = options.probe ?? null;

  const getHelper = () => {
    if (!helperBin) helperBin = ensureMacOSHelper();
    return helperBin;
  };

  const getProbe = () => {
    if (cachedProbe) return cachedProbe;
    const res = spawnSync(getHelper(), ["probe"], { encoding: "utf8", timeout: 15_000 });
    if (res.error) throw res.error;
    if (res.status !== 0) throw new Error(`macOS probe failed: ${res.stderr || res.stdout}`);
    cachedProbe = parseMacOSProbeOutput(res.stdout);
    return cachedProbe;
  };

  const readPs = () => parsePs(spawnSync("ps", ["-A", "-o", "pid=,ppid=,rss=,%cpu=,comm="], { encoding: "utf8" }).stdout ?? "");

  return {
    id: "macos",
    defaultWheelHz: DEFAULT_MACOS_WHEEL_HZ,
    hostMetadata(wheelHz) {
      const probe = getProbe();
      return {
        display: `macOS GPU ${WIDTH}x${HEIGHT} @ ${probe.displayRefreshHz}Hz (${probe.gpu})`,
        hostExtra: {
          gpu: probe.gpu,
          display_refresh_hz: probe.displayRefreshHz,
        },
        wheelHz,
      };
    },
    async prepareSession({ dir, wheelHz }) {
      const probe = getProbe();
      if (!probe.screenRecording || !probe.accessibility) {
        const missing = [
          !probe.screenRecording ? "Screen Recording" : null,
          !probe.accessibility ? "Accessibility" : null,
        ].filter(Boolean);
        throw new Error(`macOS permissions required (${missing.join(" and ")}): grant access in System Settings > Privacy & Security`);
      }
      const fbPath = path.join(dir, "macos_screen0");
      const screen = new RawFramebufferScreen(fbPath, WIDTH, HEIGHT);
      const baselineWebKitPids = new Set(readPs().filter((r) => isWebKitLaunchdProcess(r.command)).map((r) => r.pid));
      /** @type {import("node:child_process").ChildProcess | null} */
      let capturer = null;
      return {
        screen,
        envOverrides: {},
        async onSpawn(pid) {
          const captureFps = Math.max(120, Math.min(240, Math.round(probe.displayRefreshHz * 2)));
          capturer = spawn(getHelper(), ["capture", String(pid), fbPath, String(WIDTH), String(HEIGHT), String(captureFps)], {
            stdio: "ignore",
          });
        },
        measureMemory(pid) {
          return measureMacOSMemory(readPs(), pid, baselineWebKitPids);
        },
        startScroll(pid, at, durationMs) {
          const wheel = spawn(
            getHelper(),
            ["scroll", String(pid), String(Math.round(at[0])), String(Math.round(at[1])), String(wheelHz), String(durationMs)],
            { stdio: "ignore" },
          );
          return {
            stop() {
              wheel.kill();
            },
          };
        },
        signalApp(pid, signal) {
          const { pids } = discoverMacOSProcesses(readPs(), pid, baselineWebKitPids);
          for (const targetPid of pids) {
            try {
              process.kill(targetPid, signal);
            } catch {
              // Already gone.
            }
          }
        },
        async teardown() {
          capturer?.kill("SIGTERM");
          screen.close();
          await sleep(100);
        },
      };
    },
  };
}

/**
 * Selects the platform adapter for `"linux"` or `"macos"` (or `process.platform`).
 * @param {string} [platform]
 * @param {{ helperBinary?: string, probe?: MacOSProbeResult }} [options]
 * @returns {PlatformAdapter}
 */
export function createPlatformAdapter(platform = process.platform, options = {}) {
  if (platform === "darwin" || platform === "macos") return createMacOSAdapter(options);
  if (platform === "linux") return createLinuxAdapter();
  throw new Error(`unsupported platform for bench-head-to-head: ${platform}`);
}

/**
 * How long a round waits before the file change. Without this every round hits
 * an app that polls at the same point of its cycle, and N rounds are one sample.
 * @param {number} round
 */
export const statusDelayMs = (round) => (round * 2_300) % 10_000;

/**
 * @param {any} app
 * @param {any} repo
 * @param {string | null} shot
 * @param {number} round
 * @param {{ adapter?: PlatformAdapter, wheelHz?: number }} [options]
 */
export async function runOnce(app, repo, shot, round, options = {}) {
  const part = app.graphRect ? tilesIn(app.graphRect) : null;
  // No tiles would compare equal in every picture, and time nothing.
  if (part?.length === 0) throw new Error(`${app.id}: graphRect is smaller than one tile`);
  const adapter = options.adapter ?? createPlatformAdapter();
  const wheelHz = options.wheelHz ?? adapter.defaultWheelHz;
  const touched = path.join(repo.path, repo.touch);
  const original = readFileSync(touched);
  const dir = mkdtempSync(path.join(os.tmpdir(), "h2h-"));
  const marker = `H2H_RUN=${path.basename(dir)}`;
  /** @type {PlatformSession | null} */
  let session = null;
  let childPid = 0;

  abandon = () => {
    try {
      writeFileSync(touched, original);
    } finally {
      if (session && childPid) session.signalApp(childPid, "SIGKILL");
      void session?.teardown();
      rmSync(dir, { recursive: true, force: true });
    }
  };

  try {
    session = await adapter.prepareSession({ dir, marker, app, repo, wheelHz });
    const profile = path.join(dir, "profile");
    if (app.profile) cpSync(app.profile.replaceAll("{repoId}", repo.id), profile, { recursive: true });
    const [markerKey, markerValue] = marker.split("=");
    const env = { ...isolatedEnv(profile), ...session.envOverrides, [markerKey]: markerValue };
    const argv = app.argv.map((/** @type {string} */ a) => a.replaceAll("{repo}", repo.path));
    const blank = session.screen.frame();
    const start = now();
    const child = spawn(argv[0], argv.slice(1), { env: { ...env, ...app.env }, cwd: repo.path, stdio: "ignore" });
    childPid = child.pid ?? 0;
    /** @type {Error | null} */
    let failed = null;
    child.on("error", (e) => (failed = e));
    if (childPid) await session.onSpawn(childPid);

    const watchMs = repo.watchMs ?? WATCH_MS;
    const states = await watchStartup(session.screen, start, watchMs, blank);
    if (failed) throw failed;
    const times = startupTimes(states);
    if (!times) throw new Error("nothing was drawn");
    const graph = part && startupTimes(states.map((s) => ({ at: s.at, tiles: Uint32Array.from(part, (t) => s.tiles[t]) })));
    const memory = session.measureMemory(childPid);
    if (shot) writeFileSync(shot, session.screen.ppm());

    // Wheel over the middle of the window, where every app here lists commits.
    const at = app.scrollAt ?? [WIDTH / 2, HEIGHT / 2];
    await sleep(500);
    const wheel = session.startScroll(childPid, at, SCROLL_MS);
    let frames = 0;
    let last = session.screen.frame();
    const scrollStart = now();
    while (now() - scrollStart < SCROLL_MS) {
      const frame = session.screen.frame();
      if (changedSamples(last, frame) >= MIN_CHANGED) {
        frames += 1;
        last = frame;
      }
      await sleep(1);
    }
    wheel.stop();
    if (shot) writeFileSync(shot.replace(/\.ppm$/, "-scrolled.ppm"), session.screen.ppm());

    // Let that part hold still first, so the change seen is the file's.
    // With no such part named, or one that never holds still, this is not measured.
    // The round's own wait comes before that, so nothing can change between the
    // quiet picture and the file.
    await sleep(500 + statusDelayMs(round));
    const rect = app.statusRect;
    const before = rect ? await holdStill(session.screen, rect, SETTLE_MS, 10_000) : null;
    /** @type {number | null} */
    let statusMs = null;
    if (before) {
      const statusStart = now();
      writeFileSync(touched, Buffer.concat([original, Buffer.from("\nbench\n")]));
      while (statusMs === null && now() - statusStart < STATUS_TIMEOUT_MS) {
        if (changedSamples(before, session.screen.frame(rect)) >= MIN_CHANGED) statusMs = now() - statusStart;
        else await sleep(POLL_MS);
      }
      await sleep(400);
      if (shot) writeFileSync(shot.replace(/\.ppm$/, "-status.ppm"), session.screen.ppm());
    }
    return {
      ...times,
      // False when the last state arrived in the closing seconds: the watch was too short to trust.
      held: times.readyMs < watchMs - SETTLE_MS,
      graphMs: graph && graph.readyMs < watchMs - SETTLE_MS ? graph.readyMs : null,
      memoryBytes: memory.totalBytes,
      memoryHostBytes: memory.hostBytes,
      memoryWebContentBytes: memory.webContentBytes,
      scrollFps: (frames * 1000) / SCROLL_MS,
      statusMs,
    };
  } finally {
    try {
      writeFileSync(touched, original);
    } finally {
      if (session && childPid) {
        session.signalApp(childPid, "SIGTERM");
        await sleep(400);
        session.signalApp(childPid, "SIGKILL");
        await sleep(400);
      }
      await session?.teardown();
      rmSync(dir, { recursive: true, force: true });
      abandon = null;
    }
  }
}

/** @param {any[]} runs @param {string} field */
function summary(runs, field) {
  const values = runs.map((r) => r[field]).filter((v) => typeof v === "number");
  if (values.length === 0) return null;
  const s = summarizeNs(values);
  return { n: s.n, min: s.min_ns, median: s.p50_ns, max: s.max_ns, spread: s.max_ns - s.min_ns };
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  /** @type {Record<string, string>} */
  const opts = { rounds: "5" };
  for (let i = 0; i < argv.length; i += 2) {
    const key = argv[i].replace(/^--/, "");
    if (!["config", "json", "rounds", "shots", "app", "repo", "wheel-hz", "platform"].includes(key)) {
      throw new Error(`unknown argument: ${argv[i]}`);
    }
    if (argv[i + 1] === undefined) throw new Error(`${argv[i]} requires a value`);
    opts[key] = argv[i + 1];
  }
  if (!opts.config || !opts.json) throw new Error("--config and --json are required");
  const rounds = Number(opts.rounds);
  if (!Number.isInteger(rounds) || rounds < 1) throw new Error("--rounds takes a whole number above 0");
  /** @type {number | undefined} */
  let wheelHz;
  if (opts["wheel-hz"] !== undefined) {
    wheelHz = Number(opts["wheel-hz"]);
    if (!Number.isFinite(wheelHz) || wheelHz <= 0) throw new Error("--wheel-hz takes a number above 0");
  }
  if (opts.platform !== undefined && !["linux", "macos", "darwin"].includes(opts.platform)) {
    throw new Error(`--platform must be linux or macos, not ${opts.platform}`);
  }
  return {
    ...opts,
    config: opts.config,
    json: opts.json,
    shots: opts.shots,
    app: opts.app,
    repo: opts.repo,
    platform: opts.platform,
    wheelHz,
    rounds,
  };
}

/** @param {string[]} argv */
async function main(argv) {
  const opts = parseArgs(argv);
  for (const signal of /** @type {const} */ (["SIGINT", "SIGTERM"])) {
    process.once(signal, () => {
      abandon?.();
      process.exit(1);
    });
  }
  const config = JSON.parse(readFileSync(opts.config, "utf8"));
  const adapter = createPlatformAdapter(opts.platform ?? config.platform ?? process.platform);
  const wheelHz = opts.wheelHz ?? (typeof config.wheelHz === "number" ? config.wheelHz : adapter.defaultWheelHz);
  const meta = adapter.hostMetadata(wheelHz);

  const apps = config.apps.filter((/** @type {any} */ a) => !opts.app || a.id === opts.app);
  const repos = config.repos.filter((/** @type {any} */ r) => !opts.repo || r.id === opts.repo);
  if (opts.shots) mkdirSync(opts.shots, { recursive: true });
  /** @type {any[]} */
  const results = [];
  for (const repo of repos) {
    /** @type {Map<string, any[]>} */
    const runs = new Map(apps.map((/** @type {any} */ a) => [a.id, []]));
    for (const [round, order] of schedule(apps, opts.rounds).entries()) {
      for (const app of /** @type {any[]} */ (order)) {
        const shot = opts.shots && round === 0 ? path.join(opts.shots, `${repo.id}-${app.id}.ppm`) : null;
        let run;
        try {
          run = await runOnce(app, repo, shot, round, { adapter, wheelHz });
        } catch (error) {
          run = { error: String(error) };
        }
        runs.get(app.id)?.push(run);
        console.log(`${repo.id} round ${round + 1} ${app.id} ${JSON.stringify(run)}`);
      }
    }
    for (const app of apps) {
      const list = runs.get(app.id) ?? [];
      results.push({
        app: app.id,
        repo: repo.id,
        first_window_ms: summary(list, "firstWindowMs"),
        // Only runs that reached a lasting state; the rest stay in `runs`.
        ready_ms: summary(list.filter((/** @type {any} */ r) => r.held), "readyMs"),
        ready_held: list.every((/** @type {any} */ r) => r.held === true),
        graph_ms: summary(list, "graphMs"),
        memory_bytes: summary(list, "memoryBytes"),
        memory_host_bytes: summary(list, "memoryHostBytes"),
        memory_webcontent_bytes: summary(list, "memoryWebContentBytes"),
        scroll_fps: summary(list, "scrollFps"),
        status_ms: summary(list, "statusMs"),
        runs: list,
      });
    }
  }
  // The default 1 MiB of output cuts the file list of a large repository short.
  const git = (/** @type {string} */ cwd, /** @type {string[]} */ ...args) =>
    spawnSync("git", args, { cwd, encoding: "utf8", maxBuffer: 2 ** 28 }).stdout.trim();
  writeFileSync(
    opts.json,
    `${JSON.stringify(
      {
        schema: 1,
        date: new Date().toISOString().slice(0, 10),
        rounds: opts.rounds,
        host: {
          os: `${os.type()} ${os.release()}`,
          arch: process.arch,
          cpu: os.cpus()[0]?.model,
          cpus: os.cpus().length,
          memory_bytes: os.totalmem(),
          load1: os.loadavg()[0],
          wheel_hz: meta.wheelHz,
          ...meta.hostExtra,
        },
        display: meta.display,
        apps: apps.map((/** @type {any} */ a) => ({ id: a.id, name: a.name, version: a.version, sha256: a.sha256 })),
        repos: repos.map((/** @type {any} */ r) => ({
          id: r.id,
          url: r.url,
          head: git(r.path, "rev-parse", "HEAD"),
          commits: Number(git(r.path, "rev-list", "--count", "HEAD")),
          files: git(r.path, "ls-files").split("\n").length,
        })),
        results,
      },
      null,
      2,
    )}\n`,
  );
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) await main(process.argv.slice(2));
