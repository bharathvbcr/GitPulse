#!/usr/bin/env node
/**
 * Standalone Stage 1 cross-engine replay benchmark over `waylode-ptyd`.
 *
 * Compares the shipping xterm.js terminal pane (`xterm-webgl` or `xterm-dom`)
 * against the standalone Stage 1 GPUI terminal pane (`gpui`) under identical
 * captured real agent transcripts, without coupling to xterm-only flags or
 * browser-only `requestAnimationFrame` probes.
 *
 * Usage:
 *   node scripts/stage1-terminal-bench.mjs \
 *     --transcript <file.jsonl|file.log> \
 *     --rounds 7 \
 *     --out docs/perf-data/stage1-2026-12-14.json \
 *     [--xterm-arm xterm-webgl|xterm-dom] \
 *     [--ptyd-socket <path>] \
 *     [--replay-helper <cmd>] \
 *     [--xterm-pids <appPid,webcontentPid,gpuPid>] \
 *     [--gpui-pid <pid>] \
 *     [--gpui-telemetry <fifo-or-file>] \
 *     [--cooldown-ms 3000] \
 *     [--max-load-per-cpu 1.5] \
 *     [--display-hz 120] \
 *     [--idle-seconds 60] \
 *     [--burst-mib 32] \
 *     [--weakness "<note>"]
 *
 * Summarize an existing JSONL run log into JSON + Markdown reports:
 *   node scripts/stage1-terminal-bench.mjs \
 *     --summarize tmp/stage1-runs.jsonl \
 *     --out docs/perf-data/stage1-2026-12-14.json
 *
 * OS-level automation prerequisites (macOS):
 *   - Synthetic keystroke injection (CGEvent / AppleScript / osascript) and
 *     window focus switching between the Tauri app and the standalone GPUI
 *     binary require macOS Accessibility permissions for the invoking terminal
 *     or runner (System Settings > Privacy & Security > Accessibility).
 *   - Must run inside an attended desktop GUI session (not a headless SSH or
 *     background launchd session) so display compositing, vsync pacing, and
 *     window focus events reflect real interactive rendering.
 *   - macOS `footprint -v` for `phys_footprint` accounting may require elevated
 *     privileges or same-user task_for_pid entitlements; missing values are
 *     recorded as null (never zero) and fail closed on macOS gates.
 *
 * Exit codes:
 *   0 — Gate decided and passed (`decided: true, passed: true`)
 *   1 — Gate decided and failed (`decided: true, passed: false`)
 *   2 — Fail-closed / undecided (`decided: false`: missing metric, arm,
 *       fewer than MIN_RUNS rounds, interleaving violation, or runtime error)
 */
import { execFileSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { appendFileSync, existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import net from "node:net";
import { arch, cpus, loadavg, platform } from "node:os";
import path from "node:path";
import { performance } from "node:perf_hooks";
import { fileURLToPath } from "node:url";
import { parseFootprint } from "./footprint-summary.mjs";
import { parsePs } from "./native-sample.mjs";

export const SCHEMA = 1;
/** Must match `PROTOCOL` in `src-tauri/src/terminal/host/proto.rs`. */
export const PTYD_PROTOCOL = 6;
/** Must match `MAX_HEADER_BYTES` in `src-tauri/src/terminal/host/proto.rs`. */
export const PTYD_MAX_HEADER_BYTES = 512 * 1024;
/** Must match `MAX_PAYLOAD_BYTES` in `src-tauri/src/terminal/host/proto.rs`. */
export const PTYD_MAX_PAYLOAD_BYTES = 64 * 1024;

/** @type {readonly ("xterm-webgl" | "xterm-dom")[]} */
export const XTERM_ARMS = Object.freeze(["xterm-webgl", "xterm-dom"]);
export const GPUI_ARM = "gpui";
/** @type {readonly Phase[]} */
export const PHASES = Object.freeze(["active_replay", "burst", "idle_soak"]);
/** Minimum interleaved rounds per arm; matches `scripts/tui-redraw-bench.mjs`. */
export const MIN_RUNS = 7;
export const IDLE_SOAK_SECONDS = 60;
export const DEFAULT_BURST_MIB = 32;
export const DEFAULT_COOLDOWN_MS = 3_000;
export const DEFAULT_SAMPLE_INTERVAL_MS = 1_000;
/** Must match `FRAME_PROBE_OSC` in `src/lib/diagnostics/frameProbe.ts`. */
export const FRAME_OSC = 7700;
const DROPPED_FRAME_FACTOR = 1.5;
const DSR_QUERY = "\u001b[6n";
const TRANSCRIPT_CONTINUED = "[gitpulse: transcript continues]\r\n";
const TRANSCRIPT_ENDED = "\r\n[gitpulse: transcript ends]\r\n";
const GAP_MARKER_RE = /\[gitpulse: (\d+) bytes of output were not recorded\]/g;

export const AUTOMATION_PREREQUISITES = Object.freeze({
  macos: [
    "Grant macOS Accessibility permissions (System Settings > Privacy & Security > Accessibility) to the runner for synthetic keystroke injection and window focus control.",
    "Run in an attended desktop GUI session (not headless SSH) so Metal/WebKit compositing and display vsync pacing are active.",
    "Ensure `footprint -v` can inspect the Tauri app, WebContent, GPU helper, and standalone GPUI PIDs for `phys_footprint` accounting.",
  ],
  linux: [
    "Readable `/proc/<pid>/status` and `/proc/<pid>/task/*/stat` for target renderer PIDs.",
    "Active X11/Wayland compositor session for native frame presentation timestamps.",
  ],
});

// ---------------------------------------------------------------------------
// JSDoc type definitions (strictly checked by tsconfig.node.json)
// ---------------------------------------------------------------------------

/**
 * @typedef {"xterm-webgl" | "xterm-dom" | "gpui"} Arm
 * @typedef {"active_replay" | "burst" | "idle_soak"} Phase
 * @typedef {{ dtMs: number, data: Buffer }} TranscriptChunk
 * @typedef {{
 *   format: "jsonl" | "ptyd-log",
 *   sha256: string,
 *   totalBytes: number,
 *   gapMarkers: number,
 *   unrecordedBytes: number,
 *   chunks: TranscriptChunk[],
 * }} ParsedTranscript
 * @typedef {{ index: number, atMs: number, dtMs: number, bytes: number, data: Buffer }} ScheduledChunk
 * @typedef {{ round: number, slot: number, arm: Arm }} ScheduleSlot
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
 * @typedef {{
 *   role: string,
 *   pid: number,
 *   rssBytes: number,
 *   physFootprintBytes: number | null,
 *   physFootprintPeakBytes: number | null,
 *   cpuPct: number,
 *   cpuSeconds: number | null,
 *   mainThreadCpuSeconds: number | null,
 * }} ProcessRoleSample
 * @typedef {{
 *   tMs: number,
 *   totalRssBytes: number,
 *   totalPhysFootprintBytes: number | null,
 *   totalPhysFootprintPeakBytes: number | null,
 *   roles: ProcessRoleSample[],
 * }} MemorySnapshot
 * @typedef {{
 *   at: string,
 *   sequence: number,
 *   round: number,
 *   arm: Arm,
 *   phase: Phase,
 *   wall_s: number,
 *   frame_p50_ms?: number | null,
 *   frame_p95_ms?: number | null,
 *   dropped_frame_fraction?: number | null,
 *   frame_period_ms?: number | null,
 *   frame_intervals?: number | null,
 *   input_latency_p50_ms?: number | null,
 *   input_latency_p95_ms?: number | null,
 *   input_latency_method?: "paint_hook" | "dsr_fallback" | null,
 *   input_latency_fallback?: boolean,
 *   input_probes_n?: number,
 *   input_probes_lost?: number,
 *   rss_peak_bytes?: number | null,
 *   phys_footprint_peak_bytes?: number | null,
 *   process_breakdown?: Record<string, { pid: number, rss_peak_bytes: number, phys_footprint_peak_bytes: number | null }>,
 *   idle_cpu_pct?: number | null,
 *   cpu_s?: number | null,
 *   throughput_mb_per_s?: number | null,
 *   bytes_replayed?: number,
 *   host_load_start?: number,
 *   host_load_end?: number,
 *   os?: string,
 * }} Stage1RunRecord
 */

// ---------------------------------------------------------------------------
// 1. waylode-ptyd binary protocol codec & client (PROTOCOL = 6)
// ---------------------------------------------------------------------------

/**
 * Encodes one `waylode-ptyd` frame:
 *   4-byte BE header length | JSON header | 4-byte BE payload length | raw payload
 * Matches `write_frame` in `src-tauri/src/terminal/host/proto.rs`.
 * @param {Record<string, unknown>} header
 * @param {Buffer | Uint8Array | string} [payload]
 * @returns {Buffer}
 */
export function encodePtydFrame(header, payload = Buffer.alloc(0)) {
  const headerBuf = Buffer.from(JSON.stringify(header), "utf8");
  const payloadBuf = typeof payload === "string" ? Buffer.from(payload, "utf8") : Buffer.from(payload);
  if (headerBuf.length > PTYD_MAX_HEADER_BYTES || payloadBuf.length > PTYD_MAX_PAYLOAD_BYTES) {
    throw new Error(
      `waylode-ptyd frame of ${headerBuf.length} + ${payloadBuf.length} bytes exceeds bounds (${PTYD_MAX_HEADER_BYTES} + ${PTYD_MAX_PAYLOAD_BYTES})`,
    );
  }
  const frame = Buffer.allocUnsafe(8 + headerBuf.length + payloadBuf.length);
  frame.writeUInt32BE(headerBuf.length, 0);
  headerBuf.copy(frame, 4);
  frame.writeUInt32BE(payloadBuf.length, 4 + headerBuf.length);
  payloadBuf.copy(frame, 8 + headerBuf.length);
  return frame;
}

/**
 * Decodes as many complete `waylode-ptyd` frames as possible from `buffer`.
 * Returns decoded frames and any trailing incomplete bytes.
 * @param {Buffer} buffer
 * @returns {{ frames: Array<{ header: Record<string, any>, payload: Buffer }>, remainder: Buffer }}
 */
export function decodePtydFrames(buffer) {
  /** @type {Array<{ header: Record<string, any>, payload: Buffer }>} */
  const frames = [];
  let offset = 0;
  while (offset + 4 <= buffer.length) {
    const headerLen = buffer.readUInt32BE(offset);
    if (headerLen > PTYD_MAX_HEADER_BYTES) {
      throw new Error(`waylode-ptyd header length ${headerLen} exceeds max ${PTYD_MAX_HEADER_BYTES}`);
    }
    if (offset + 4 + headerLen + 4 > buffer.length) break;
    const payloadLen = buffer.readUInt32BE(offset + 4 + headerLen);
    if (payloadLen > PTYD_MAX_PAYLOAD_BYTES) {
      throw new Error(`waylode-ptyd payload length ${payloadLen} exceeds max ${PTYD_MAX_PAYLOAD_BYTES}`);
    }
    const totalLen = 8 + headerLen + payloadLen;
    if (offset + totalLen > buffer.length) break;
    const headerText = buffer.subarray(offset + 4, offset + 4 + headerLen).toString("utf8");
    const header = JSON.parse(headerText);
    const payload = Buffer.from(buffer.subarray(offset + 8 + headerLen, offset + totalLen));
    frames.push({ header, payload });
    offset += totalLen;
  }
  return { frames, remainder: Buffer.from(buffer.subarray(offset)) };
}

/**
 * Minimal Unix-socket client for `waylode-ptyd` (PROTOCOL = 6).
 */
export class PtydClient {
  /** @param {string} socketPath */
  constructor(socketPath) {
    this.socketPath = socketPath;
    /** @type {net.Socket | null} */
    this.socket = null;
    this.nextId = 1;
    /** @type {Buffer} */
    this.rxBuffer = Buffer.alloc(0);
    /** @type {Map<number, { resolve: (value: any) => void, reject: (err: Error) => void }>} */
    this.pending = new Map();
    /** @type {Array<(session: string, payload: Buffer) => void>} */
    this.outputListeners = [];
  }

  /** @returns {Promise<void>} */
  connect() {
    return new Promise((resolve, reject) => {
      const sock = net.createConnection(this.socketPath);
      this.socket = sock;
      sock.once("connect", () => resolve());
      sock.once("error", (err) => reject(err));
      sock.on("data", (chunk) => {
        const buf = Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk);
        this.rxBuffer = Buffer.concat([this.rxBuffer, buf]);
        const { frames, remainder } = decodePtydFrames(this.rxBuffer);
        this.rxBuffer = remainder;
        for (const frame of frames) {
          if (frame.header.kind === "reply") {
            const waiter = this.pending.get(frame.header.id);
            if (waiter) {
              this.pending.delete(frame.header.id);
              if (frame.header.error) waiter.reject(new Error(String(frame.header.error)));
              else waiter.resolve(frame.header.ok);
            }
          } else if (frame.header.kind === "output") {
            for (const listener of this.outputListeners) {
              listener(String(frame.header.session ?? ""), frame.payload);
            }
          }
        }
      });
      sock.on("close", () => {
        for (const [, waiter] of this.pending) {
          waiter.reject(new Error("waylode-ptyd socket closed"));
        }
        this.pending.clear();
      });
    });
  }

  /**
   * @param {Record<string, unknown>} request
   * @param {Buffer | Uint8Array | string} [payload]
   * @returns {Promise<any>}
   */
  request(request, payload = Buffer.alloc(0)) {
    if (!this.socket) return Promise.reject(new Error("waylode-ptyd client is not connected"));
    const id = this.nextId++;
    const frame = encodePtydFrame({ id, ...request }, payload);
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.socket?.write(frame, (err) => {
        if (err) {
          this.pending.delete(id);
          reject(err);
        }
      });
    });
  }

  /** @param {string} [build] */
  hello(build = "stage1-terminal-bench") {
    return this.request({ op: "hello", protocol: PTYD_PROTOCOL, build });
  }

  /** @param {string} session @param {Buffer | string} payload */
  writeSession(session, payload) {
    return this.request({ op: "write", session }, payload);
  }

  /** @param {string} session @param {number} rows @param {number} cols */
  attach(session, rows, cols) {
    return this.request({ op: "attach", session, rows, cols });
  }

  /** @param {string} session @param {number} bytes */
  ack(session, bytes) {
    return this.request({ op: "ack", session, bytes });
  }

  /** @param {string} session */
  detach(session) {
    return this.request({ op: "detach", session });
  }

  /** @param {(session: string, payload: Buffer) => void} listener */
  onOutput(listener) {
    this.outputListeners.push(listener);
    return () => {
      this.outputListeners = this.outputListeners.filter((fn) => fn !== listener);
    };
  }

  close() {
    this.socket?.end();
    this.socket = null;
  }
}

// ---------------------------------------------------------------------------
// 2. Transcript parsing & deterministic replay scheduling
// ---------------------------------------------------------------------------

/**
 * Parses either:
 * - A timed JSONL agent transcript (`{ dt_ms, data, encoding? }` or `{ t_ms, data, encoding? }`), or
 * - A raw `waylode-ptyd` `.log` transcript (`src-tauri/src/terminal/host/transcripts.rs`),
 *   stripping `[gitpulse: transcript continues]` / `[gitpulse: transcript ends]` markers,
 *   counting gap markers, and chunking deterministically.
 *
 * @param {string | Buffer} input
 * @param {{ defaultChunkBytes?: number, defaultChunkIntervalMs?: number }} [options]
 * @returns {ParsedTranscript}
 */
export function parseTranscript(input, options = {}) {
  const defaultChunkBytes = options.defaultChunkBytes ?? 4096;
  const defaultChunkIntervalMs = options.defaultChunkIntervalMs ?? 16;
  const rawBuf = Buffer.isBuffer(input) ? input : Buffer.from(input, "utf8");
  const sha256 = createHash("sha256").update(rawBuf).digest("hex");
  const text = rawBuf.toString("utf8");
  const nonEmptyLines = text.split(/\r?\n/).filter((line) => line.trim().length > 0);

  // Detect timed JSONL transcript
  if (nonEmptyLines.length > 0 && nonEmptyLines[0].trim().startsWith("{")) {
    let allJson = true;
    /** @type {TranscriptChunk[]} */
    const chunks = [];
    let prevT = 0;
    let totalBytes = 0;
    for (const line of nonEmptyLines) {
      let parsed;
      try {
        parsed = JSON.parse(line);
      } catch {
        allJson = false;
        break;
      }
      if (!parsed || typeof parsed !== "object" || typeof parsed.data !== "string") {
        allJson = false;
        break;
      }
      const encoding = parsed.encoding === "base64" ? "base64" : "utf8";
      const data = Buffer.from(parsed.data, encoding);
      let dtMs = 0;
      if (typeof parsed.dt_ms === "number" && Number.isFinite(parsed.dt_ms)) {
        dtMs = Math.max(0, parsed.dt_ms);
        prevT += dtMs;
      } else if (typeof parsed.t_ms === "number" && Number.isFinite(parsed.t_ms)) {
        dtMs = Math.max(0, parsed.t_ms - prevT);
        prevT = Math.max(prevT, parsed.t_ms);
      }
      chunks.push({ dtMs, data });
      totalBytes += data.length;
    }
    if (allJson) {
      return { format: "jsonl", sha256, totalBytes, gapMarkers: 0, unrecordedBytes: 0, chunks };
    }
  }

  // Raw waylode-ptyd `.log` transcript format
  let cleaned = text;
  if (cleaned.startsWith(TRANSCRIPT_CONTINUED)) {
    cleaned = cleaned.slice(TRANSCRIPT_CONTINUED.length);
  }
  if (cleaned.endsWith(TRANSCRIPT_ENDED)) {
    cleaned = cleaned.slice(0, -TRANSCRIPT_ENDED.length);
  }
  let gapMarkers = 0;
  let unrecordedBytes = 0;
  for (const match of cleaned.matchAll(GAP_MARKER_RE)) {
    gapMarkers += 1;
    unrecordedBytes += Number(match[1]);
  }
  const cleanBuf = Buffer.from(cleaned, "utf8");
  /** @type {TranscriptChunk[]} */
  const chunks = [];
  for (let offset = 0; offset < cleanBuf.length; offset += defaultChunkBytes) {
    const slice = Buffer.from(cleanBuf.subarray(offset, offset + defaultChunkBytes));
    chunks.push({ dtMs: offset === 0 ? 0 : defaultChunkIntervalMs, data: slice });
  }
  return {
    format: "ptyd-log",
    sha256,
    totalBytes: cleanBuf.length,
    gapMarkers,
    unrecordedBytes,
    chunks,
  };
}

/**
 * Builds a deterministic replay timeline from parsed transcript chunks.
 * @param {TranscriptChunk[]} chunks
 * @param {{ speed?: number, maxChunkBytes?: number }} [options]
 * @returns {ScheduledChunk[]}
 */
export function buildReplaySchedule(chunks, options = {}) {
  const speed = options.speed ?? 1;
  const maxChunkBytes = options.maxChunkBytes ?? PTYD_MAX_PAYLOAD_BYTES;
  if (!(speed > 0) || !Number.isFinite(speed)) {
    throw new Error(`replay speed must be positive, got ${speed}`);
  }
  /** @type {ScheduledChunk[]} */
  const schedule = [];
  let cursorMs = 0;
  let index = 0;
  for (const chunk of chunks) {
    const scaledDt = chunk.dtMs / speed;
    cursorMs += scaledDt;
    if (chunk.data.length <= maxChunkBytes) {
      schedule.push({
        index: index++,
        atMs: Number(cursorMs.toFixed(3)),
        dtMs: Number(scaledDt.toFixed(3)),
        bytes: chunk.data.length,
        data: chunk.data,
      });
    } else {
      for (let off = 0; off < chunk.data.length; off += maxChunkBytes) {
        const sub = Buffer.from(chunk.data.subarray(off, off + maxChunkBytes));
        schedule.push({
          index: index++,
          atMs: Number(cursorMs.toFixed(3)),
          dtMs: off === 0 ? Number(scaledDt.toFixed(3)) : 0,
          bytes: sub.length,
          data: sub,
        });
      }
    }
  }
  return schedule;
}

/**
 * Generates deterministic high-throughput burst payload chunks (coloured ANSI lines).
 * @param {number} targetMib
 * @param {number} [chunkBytes]
 * @returns {{ totalBytes: number, chunks: Buffer[] }}
 */
export function generateBurstPayload(targetMib, chunkBytes = 32 * 1024) {
  const targetBytes = Math.max(1, Math.round(targetMib * 1024 * 1024));
  /** @type {Buffer[]} */
  const chunks = [];
  let current = "";
  let totalBytes = 0;
  for (let lineNo = 0; totalBytes < targetBytes; lineNo += 1) {
    const line = `\u001b[3${(lineNo % 6) + 1}m${String(lineNo).padStart(9, "0")} ${"stage1-burst ".repeat(8)}\u001b[0m\r\n`;
    current += line;
    totalBytes += Buffer.byteLength(line);
    if (Buffer.byteLength(current) >= chunkBytes || totalBytes >= targetBytes) {
      chunks.push(Buffer.from(current, "utf8"));
      current = "";
    }
  }
  return { totalBytes, chunks };
}

// ---------------------------------------------------------------------------
// 3. Interleaved A B B A scheduling & validation
// ---------------------------------------------------------------------------

/**
 * Generates an interleaved `A B B A` schedule across `rounds` rounds.
 * Even rounds run `[armA, armB]`, odd rounds run `[armB, armA]`,
 * matching `scripts/terminal-switch-bench.mjs`.
 *
 * @param {Arm} armA
 * @param {Arm} armB
 * @param {number} [rounds]
 * @returns {ScheduleSlot[]}
 */
export function buildAbbaSchedule(armA, armB, rounds = MIN_RUNS) {
  if (!Number.isInteger(rounds) || rounds < 1) {
    throw new Error(`rounds must be a positive integer, got ${rounds}`);
  }
  /** @type {ScheduleSlot[]} */
  const slots = [];
  let slot = 0;
  for (let round = 0; round < rounds; round += 1) {
    const pair = round % 2 === 0 ? [armA, armB] : [armB, armA];
    for (const arm of pair) {
      slots.push({ round, slot: slot++, arm });
    }
  }
  return slots;
}

/**
 * Validates that recorded runs satisfy `MIN_RUNS`, both arms present,
 * and `A B B A` interleaving (max consecutive streak <= 2) for each phase.
 *
 * @param {Stage1RunRecord[]} records
 * @param {[Arm, Arm]} expectedArms
 * @param {number} [minRuns]
 * @returns {string[]} list of violations (empty means valid)
 */
export function validateInterleaving(records, expectedArms, minRuns = MIN_RUNS) {
  /** @type {string[]} */
  const violations = [];
  for (const phase of PHASES) {
    const phaseRecords = records
      .filter((r) => r.phase === phase)
      .sort((a, b) => (a.sequence !== b.sequence ? a.sequence - b.sequence : a.at.localeCompare(b.at)));
    for (const arm of expectedArms) {
      const count = phaseRecords.filter((r) => r.arm === arm).length;
      if (count < minRuns) {
        violations.push(`${phase}/${arm}: ${count} run(s), need at least ${minRuns}`);
      }
    }
    const order = phaseRecords.map((r) => r.arm);
    let streak = 0;
    for (let i = 0; i < order.length; i += 1) {
      streak = i > 0 && order[i] === order[i - 1] ? streak + 1 : 1;
      if (streak > 2) {
        violations.push(`${phase}: interleaving violated (${streak} consecutive ${order[i]} runs)`);
        break;
      }
    }
  }
  return violations;
}

// ---------------------------------------------------------------------------
// 4. End-to-end input latency probe (paint hook + explicit DSR fallback)
// ---------------------------------------------------------------------------

/**
 * Counts cursor-position reports (`ESC [ row ; col R`) in a chunk.
 * @param {string} text
 */
export function countDsrReplies(text) {
  return (text.match(/\u001b\[\d+;\d+R/g) ?? []).length;
}

/**
 * Tracks end-to-end keystroke-to-paint latency using native paint hooks when
 * available, falling back to DSR round-trip latency only when paint hooks are
 * unavailable (and flagging `fallback: true`).
 *
 * @param {{ paintHookAvailable: boolean }} options
 */
export function createInputLatencyTracker(options) {
  const method = options.paintHookAvailable ? "paint_hook" : "dsr_fallback";
  const fallback = !options.paintHookAvailable;
  /** @type {Map<string, number>} */
  const pendingTokens = new Map();
  /** @type {number[]} */
  const pendingDsr = [];
  /** @type {number[]} */
  const samplesMs = [];
  let seq = 0;

  return {
    method,
    fallback,
    /**
     * Issues a probe payload to send to the terminal.
     * @param {number} [nowMs]
     * @returns {{ token: string | null, payload: string }}
     */
    issueProbe(nowMs = performance.now()) {
      if (options.paintHookAvailable) {
        const token = `s1p_${++seq}`;
        pendingTokens.set(token, nowMs);
        return { token, payload: token };
      }
      pendingDsr.push(nowMs);
      return { token: null, payload: DSR_QUERY };
    },
    /**
     * Records a native paint-completion event for a previously sent token.
     * @param {string} token
     * @param {number} [paintTsMs]
     * @returns {boolean}
     */
    recordPaint(token, paintTsMs = performance.now()) {
      const sent = pendingTokens.get(token);
      if (sent === undefined) return false;
      pendingTokens.delete(token);
      samplesMs.push(Math.max(0, paintTsMs - sent));
      return true;
    },
    /**
     * Records terminal replies when running in DSR fallback mode.
     * @param {string} chunk
     * @param {number} [recvTsMs]
     * @returns {number}
     */
    recordDsrChunk(chunk, recvTsMs = performance.now()) {
      const count = countDsrReplies(chunk);
      let matched = 0;
      for (let i = 0; i < count; i += 1) {
        const sent = pendingDsr.shift();
        if (sent !== undefined) {
          samplesMs.push(Math.max(0, recvTsMs - sent));
          matched += 1;
        }
      }
      return matched;
    },
    /** @returns {{ method: "paint_hook" | "dsr_fallback", fallback: boolean, samplesMs: number[], lost: number, p50Ms: number | null, p95Ms: number | null }} */
    summary() {
      const spread = computeSpread(samplesMs);
      const lost = options.paintHookAvailable ? pendingTokens.size : pendingDsr.length;
      return {
        method,
        fallback,
        samplesMs: [...samplesMs],
        lost,
        p50Ms: spread.median,
        p95Ms: spread.p95,
      };
    },
  };
}

// ---------------------------------------------------------------------------
// 5. Out-of-band frame-time diagnostics (OSC 7700 + GPUI telemetry pipe)
// ---------------------------------------------------------------------------

/**
 * Parses `OSC 7700 ; frames ; ... BEL` replies from xterm.js (`frameProbe.ts`)
 * or a GPUI `OSC 7700` handler.
 * @param {string} text
 * @returns {Record<string, number>[]}
 */
export function parseOsc7700Replies(text) {
  /** @type {Record<string, number>[]} */
  const replies = [];
  const re = new RegExp(`\\u001b\\]${FRAME_OSC};frames;([^\\u0007\\u001b]*)\\u0007`, "g");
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
 * Summarizes frame intervals into `{ intervals, dropped, fraction, periodMs, p50Ms, p95Ms }`.
 * Matches the `1.5 * period` dropped-frame rule in `src/lib/diagnostics/frameProbe.ts`.
 * @param {number[]} intervals
 * @param {number} [periodMs]
 */
export function summarizeFrameIntervals(intervals, periodMs) {
  const valid = intervals.filter((v) => typeof v === "number" && Number.isFinite(v) && v >= 0);
  if (!valid.length) return null;
  const spread = computeSpread(valid);
  const p50 = spread.median ?? 0;
  const period = periodMs !== undefined && Number.isFinite(periodMs) && periodMs > 0 ? periodMs : p50;
  const dropped = valid.filter((interval) => interval > DROPPED_FRAME_FACTOR * period).length;
  return {
    intervals: valid.length,
    dropped,
    fraction: Number((dropped / valid.length).toFixed(4)),
    periodMs: Number(period.toFixed(2)),
    p50Ms: Number((spread.median ?? 0).toFixed(2)),
    p95Ms: Number((spread.p95 ?? 0).toFixed(2)),
  };
}

/**
 * Parses NDJSON telemetry events from the standalone GPUI pane's telemetry pipe.
 * Supports:
 * - `{"kind":"frame","ts_ms":1234.5}` (frame-present monotonic timestamps)
 * - `{"kind":"frame_interval","ms":8.33}` (pre-computed frame intervals)
 * - `{"kind":"paint","token":"s1p_1","ts_ms":1235.1}` (keystroke-to-paint hooks)
 * - Embedded `OSC 7700` reply lines.
 *
 * @param {string} text
 * @param {number} [periodMs]
 * @returns {{
 *   frames: ReturnType<typeof summarizeFrameIntervals>,
 *   paintEvents: Array<{ token: string, tsMs: number }>,
 *   oscReplies: Record<string, number>[],
 * }}
 */
export function parseGpuiTelemetry(text, periodMs) {
  /** @type {number[]} */
  const frameTimestamps = [];
  /** @type {number[]} */
  const directIntervals = [];
  /** @type {Array<{ token: string, tsMs: number }>} */
  const paintEvents = [];
  const oscReplies = parseOsc7700Replies(text);

  for (const line of text.split(/\r?\n/)) {
    const trimmed = line.trim();
    if (!trimmed || !trimmed.startsWith("{")) continue;
    let obj;
    try {
      obj = JSON.parse(trimmed);
    } catch {
      continue;
    }
    if (!obj || typeof obj !== "object") continue;
    if (obj.kind === "frame" && typeof obj.ts_ms === "number" && Number.isFinite(obj.ts_ms)) {
      frameTimestamps.push(obj.ts_ms);
    } else if (obj.kind === "frame_interval" && typeof obj.ms === "number" && Number.isFinite(obj.ms)) {
      directIntervals.push(obj.ms);
    } else if (obj.kind === "paint" && typeof obj.token === "string" && typeof obj.ts_ms === "number" && Number.isFinite(obj.ts_ms)) {
      paintEvents.push({ token: obj.token, tsMs: obj.ts_ms });
    }
  }

  /** @type {number[]} */
  const intervals = [...directIntervals];
  for (let i = 1; i < frameTimestamps.length; i += 1) {
    const delta = frameTimestamps[i] - frameTimestamps[i - 1];
    if (delta >= 0) intervals.push(delta);
  }

  let frames = summarizeFrameIntervals(intervals, periodMs);
  if (!frames && oscReplies.length > 0) {
    const last = oscReplies[oscReplies.length - 1];
    if (last.n > 0) {
      frames = {
        intervals: last.n,
        dropped: last.dropped ?? 0,
        fraction: last.fraction ?? 0,
        periodMs: last.period ?? periodMs ?? 0,
        p50Ms: last.p50 ?? 0,
        p95Ms: last.p95 ?? 0,
      };
    }
  }
  return { frames, paintEvents, oscReplies };
}

// ---------------------------------------------------------------------------
// 6. Cross-platform full process-tree memory & CPU attribution (1 Hz)
// ---------------------------------------------------------------------------

/**
 * Parses Linux `/proc/<pid>/status` for RSS metrics (returned in bytes).
 * @param {string} text
 * @returns {{ vmRssBytes: number | null, vmHwmBytes: number | null, rssAnonBytes: number | null, rssFileBytes: number | null, rssShmemBytes: number | null }}
 */
export function parseProcStatus(text) {
  /** @param {string} key */
  const readKib = (key) => {
    const match = new RegExp(`^${key}:\\s*(\\d+)\\s*kB\\s*$`, "mi").exec(text);
    return match ? Number(match[1]) * 1024 : null;
  };
  return {
    vmRssBytes: readKib("VmRSS"),
    vmHwmBytes: readKib("VmHWM"),
    rssAnonBytes: readKib("RssAnon"),
    rssFileBytes: readKib("RssFile"),
    rssShmemBytes: readKib("RssShmem"),
  };
}

/**
 * Parses one Linux `/proc/<pid>/task/<tid>/stat` line for CPU seconds (utime + stime).
 * Handles thread names containing spaces or parentheses by anchoring on the last `)`.
 * @param {string} text
 * @param {number} [clkTck]
 * @returns {{ tid: number, cpuSeconds: number } | null}
 */
export function parseProcTaskStat(text, clkTck = 100) {
  const closeIdx = text.lastIndexOf(")");
  if (closeIdx === -1) return null;
  const prefix = text.slice(0, closeIdx).trim();
  const tid = Number(prefix.split(/\s+/)[0]);
  if (!Number.isInteger(tid)) return null;
  const fields = text.slice(closeIdx + 1).trim().split(/\s+/);
  // After `)`: 0=state, ..., 11=utime, 12=stime
  const utime = Number(fields[11]);
  const stime = Number(fields[12]);
  if (!Number.isFinite(utime) || !Number.isFinite(stime)) return null;
  return { tid, cpuSeconds: (utime + stime) / clkTck };
}

/**
 * Samples a Linux process using `/proc/<pid>/status` and `/proc/<pid>/task/*\/stat`.
 * Accepts optional filesystem readers for deterministic unit testing.
 * @param {number} pid
 * @param {string} role
 * @param {{ readText?: (p: string) => string, listDir?: (p: string) => string[], clkTck?: number }} [deps]
 * @returns {ProcessRoleSample | null}
 */
export function sampleLinuxProcess(pid, role, deps = {}) {
  const readText = deps.readText ?? ((p) => readFileSync(p, "utf8"));
  const listDir = deps.listDir ?? ((p) => readdirSync(p));
  const clkTck = deps.clkTck ?? 100;
  let statusText;
  try {
    statusText = readText(`/proc/${pid}/status`);
  } catch {
    return null;
  }
  const status = parseProcStatus(statusText);
  let totalCpu = 0;
  /** @type {number | null} */
  let mainCpu = null;
  let foundTask = false;
  try {
    const tids = listDir(`/proc/${pid}/task`);
    for (const tidStr of tids) {
      const stat = parseProcTaskStat(readText(`/proc/${pid}/task/${tidStr}/stat`), clkTck);
      if (!stat) continue;
      foundTask = true;
      totalCpu += stat.cpuSeconds;
      if (stat.tid === pid) mainCpu = stat.cpuSeconds;
    }
  } catch {
    // Task directory may disappear if process exits mid-sample.
  }
  return {
    role,
    pid,
    rssBytes: status.vmRssBytes ?? 0,
    physFootprintBytes: null,
    physFootprintPeakBytes: null,
    cpuPct: 0,
    cpuSeconds: foundTask ? totalCpu : null,
    mainThreadCpuSeconds: mainCpu,
  };
}

/**
 * Aggregates memory and CPU across a named set of renderer processes (e.g.
 * `{ tauri_app, webcontent, gpu_helper }` for xterm.js or `{ gpui_app }` for GPUI)
 * from `ps -A -o pid=,ppid=,rss=,%cpu=,comm=` output and optional macOS `footprint -v` outputs.
 *
 * @param {string} psText
 * @param {Record<string, number>} pidsByRole
 * @param {Record<string, string>} [footprintTextByRole]
 * @param {number} [tMs]
 * @returns {MemorySnapshot}
 */
export function aggregateProcessTree(psText, pidsByRole, footprintTextByRole = {}, tMs = Date.now()) {
  const rows = parsePs(psText);
  const byPid = new Map(rows.map((row) => [row.pid, row]));
  /** @type {ProcessRoleSample[]} */
  const roles = [];
  let totalRssBytes = 0;
  let physSum = 0;
  let physCount = 0;
  let physPeakSum = 0;
  let physPeakCount = 0;

  for (const [role, pid] of Object.entries(pidsByRole)) {
    const row = byPid.get(pid);
    const rssBytes = row ? row.rssKib * 1024 : 0;
    const cpuPct = row ? row.cpu : 0;
    const fpText = footprintTextByRole[role];
    const fp = fpText ? parseFootprint(fpText) : null;
    const physFootprintBytes = fp?.physFootprintBytes ?? null;
    const physFootprintPeakBytes = fp?.physFootprintPeakBytes ?? null;
    totalRssBytes += rssBytes;
    if (physFootprintBytes !== null) {
      physSum += physFootprintBytes;
      physCount += 1;
    }
    if (physFootprintPeakBytes !== null) {
      physPeakSum += physFootprintPeakBytes;
      physPeakCount += 1;
    }
    roles.push({
      role,
      pid,
      rssBytes,
      physFootprintBytes,
      physFootprintPeakBytes,
      cpuPct,
      cpuSeconds: null,
      mainThreadCpuSeconds: null,
    });
  }

  const expectedCount = Object.keys(pidsByRole).length;
  return {
    tMs,
    totalRssBytes,
    totalPhysFootprintBytes: expectedCount > 0 && physCount === expectedCount ? physSum : null,
    totalPhysFootprintPeakBytes: expectedCount > 0 && physPeakCount === expectedCount ? physPeakSum : null,
    roles,
  };
}

/**
 * Summarizes a series of 1 Hz `MemorySnapshot`s into peak RSS, peak phys_footprint,
 * and per-role attribution breakdown.
 * @param {MemorySnapshot[]} snapshots
 */
export function summarizeMemorySnapshots(snapshots) {
  if (!snapshots.length) {
    return {
      rssPeakBytes: null,
      physFootprintPeakBytes: null,
      processBreakdown: /** @type {Record<string, { pid: number, rss_peak_bytes: number, phys_footprint_peak_bytes: number | null }>} */ ({}),
    };
  }
  let rssPeak = 0;
  /** @type {number | null} */
  let physPeak = null;
  /** @type {Record<string, { pid: number, rss_peak_bytes: number, phys_footprint_peak_bytes: number | null }>} */
  const breakdown = {};

  for (const snap of snapshots) {
    if (snap.totalRssBytes > rssPeak) rssPeak = snap.totalRssBytes;
    const snapPhys = snap.totalPhysFootprintPeakBytes ?? snap.totalPhysFootprintBytes;
    if (snapPhys !== null && (physPeak === null || snapPhys > physPeak)) {
      physPeak = snapPhys;
    }
    for (const role of snap.roles) {
      const existing = breakdown[role.role];
      const rolePhys = role.physFootprintPeakBytes ?? role.physFootprintBytes;
      if (!existing) {
        breakdown[role.role] = {
          pid: role.pid,
          rss_peak_bytes: role.rssBytes,
          phys_footprint_peak_bytes: rolePhys,
        };
      } else {
        if (role.rssBytes > existing.rss_peak_bytes) existing.rss_peak_bytes = role.rssBytes;
        if (rolePhys !== null && (existing.phys_footprint_peak_bytes === null || rolePhys > existing.phys_footprint_peak_bytes)) {
          existing.phys_footprint_peak_bytes = rolePhys;
        }
      }
    }
  }
  return { rssPeakBytes: rssPeak, physFootprintPeakBytes: physPeak, processBreakdown: breakdown };
}

/**
 * Captures one live process-tree memory snapshot on macOS or Linux.
 * @param {Record<string, number>} pidsByRole
 * @returns {MemorySnapshot}
 */
function sampleLiveProcessTree(pidsByRole) {
  if (platform() === "linux") {
    /** @type {ProcessRoleSample[]} */
    const roles = [];
    let totalRssBytes = 0;
    for (const [role, pid] of Object.entries(pidsByRole)) {
      const sample = sampleLinuxProcess(pid, role);
      if (sample) {
        totalRssBytes += sample.rssBytes;
        roles.push(sample);
      }
    }
    return {
      tMs: Date.now(),
      totalRssBytes,
      totalPhysFootprintBytes: null,
      totalPhysFootprintPeakBytes: null,
      roles,
    };
  }
  const psText = execFileSync("ps", ["-A", "-o", "pid=,ppid=,rss=,%cpu=,comm="], { encoding: "utf8" });
  /** @type {Record<string, string>} */
  const footprints = {};
  if (platform() === "darwin") {
    for (const [role, pid] of Object.entries(pidsByRole)) {
      try {
        footprints[role] = execFileSync("footprint", ["-v", String(pid)], { encoding: "utf8" });
      } catch {
        // Leave absent (null, never zero) if footprint cannot inspect the PID.
      }
    }
  }
  return aggregateProcessTree(psText, pidsByRole, footprints, Date.now());
}

// ---------------------------------------------------------------------------
// 7. Spread statistics (n, min, p25, median, p75, iqr, p95, max)
// ---------------------------------------------------------------------------

/**
 * Linear-interpolation quantile over a pre-sorted ascending array.
 * @param {number[]} sorted
 * @param {number} q in [0, 1]
 * @returns {number}
 */
export function quantile(sorted, q) {
  if (sorted.length === 1) return sorted[0];
  const idx = q * (sorted.length - 1);
  const lo = Math.floor(idx);
  const hi = Math.ceil(idx);
  if (lo === hi) return sorted[lo];
  return sorted[lo] + (sorted[hi] - sorted[lo]) * (idx - lo);
}

/**
 * Computes full spread statistics (`n`, `min`, `p25`, `median`, `p75`, `iqr`, `p95`, `max`)
 * over finite numeric values.
 * @param {unknown[]} values
 * @returns {SpreadStats}
 */
export function computeSpread(values) {
  const finite = values.filter((v) => typeof v === "number" && Number.isFinite(v)).map(Number);
  if (finite.length === 0) {
    return { n: 0, min: null, p25: null, median: null, p75: null, iqr: null, p95: null, max: null };
  }
  const sorted = [...finite].sort((a, b) => a - b);
  const min = sorted[0];
  const p25 = quantile(sorted, 0.25);
  const median = quantile(sorted, 0.5);
  const p75 = quantile(sorted, 0.75);
  const p95 = quantile(sorted, 0.95);
  const max = sorted[sorted.length - 1];
  return {
    n: sorted.length,
    min,
    p25,
    median,
    p75,
    iqr: p75 - p25,
    p95,
    max,
  };
}

// ---------------------------------------------------------------------------
// 8. Fail-closed Stage 1 gate evaluation
// ---------------------------------------------------------------------------

/**
 * Evaluates Stage 1 gate compliance over recorded runs.
 * Fails closed (`decided: false, passed: null, exitCode: 2`) if any required
 * metric, arm, `MIN_RUNS` count, probe integrity, or `A B B A` interleaving
 * constraint is violated.
 *
 * @param {Stage1RunRecord[]} records
 * @param {{
 *   xtermArm?: "xterm-webgl" | "xterm-dom",
 *   minRuns?: number,
 *   requirePhysFootprint?: boolean,
 * }} [options]
 */
export function evaluateStage1Gate(records, options = {}) {
  const minRuns = options.minRuns ?? MIN_RUNS;
  const detectedXterm = records.find((r) => r.arm === "xterm-webgl" || r.arm === "xterm-dom")?.arm;
  /** @type {"xterm-webgl" | "xterm-dom"} */
  const xtermArm = options.xtermArm ?? (detectedXterm === "xterm-dom" ? "xterm-dom" : "xterm-webgl");
  /** @type {[Arm, Arm]} */
  const arms = [xtermArm, GPUI_ARM];

  /** @type {string[]} */
  const missing = [];

  // Check for lost input probes
  const lostProbeRuns = records.filter((r) => (r.input_probes_lost ?? 0) > 0);
  if (lostProbeRuns.length > 0) {
    missing.push(`${lostProbeRuns.length} run(s) lost input latency probes`);
  }

  // Check interleaving & MIN_RUNS across all three phases
  missing.push(...validateInterleaving(records, arms, minRuns));

  /** @param {Phase} phase @param {Arm} arm @param {(r: Stage1RunRecord) => unknown} getter */
  const spreadFor = (phase, arm, getter) =>
    computeSpread(records.filter((r) => r.phase === phase && r.arm === arm).map(getter));

  /** @param {Phase} phase @param {(r: Stage1RunRecord) => unknown} getter */
  const pairSpread = (phase, getter) => ({
    [xtermArm]: spreadFor(phase, xtermArm, getter),
    [GPUI_ARM]: spreadFor(phase, GPUI_ARM, getter),
  });

  const metrics = {
    active_replay_frame_p50_ms: pairSpread("active_replay", (r) => r.frame_p50_ms),
    active_replay_frame_p95_ms: pairSpread("active_replay", (r) => r.frame_p95_ms),
    active_replay_dropped_frame_fraction: pairSpread("active_replay", (r) => r.dropped_frame_fraction),
    active_replay_input_latency_p50_ms: pairSpread("active_replay", (r) => r.input_latency_p50_ms),
    active_replay_input_latency_p95_ms: pairSpread("active_replay", (r) => r.input_latency_p95_ms),
    active_replay_rss_peak_mib: pairSpread("active_replay", (r) => (typeof r.rss_peak_bytes === "number" ? r.rss_peak_bytes / (1024 * 1024) : null)),
    active_replay_phys_footprint_peak_mib: pairSpread("active_replay", (r) =>
      typeof r.phys_footprint_peak_bytes === "number" ? r.phys_footprint_peak_bytes / (1024 * 1024) : null,
    ),
    burst_frame_p95_ms: pairSpread("burst", (r) => r.frame_p95_ms),
    burst_dropped_frame_fraction: pairSpread("burst", (r) => r.dropped_frame_fraction),
    burst_throughput_mb_per_s: pairSpread("burst", (r) => r.throughput_mb_per_s),
    burst_rss_peak_mib: pairSpread("burst", (r) => (typeof r.rss_peak_bytes === "number" ? r.rss_peak_bytes / (1024 * 1024) : null)),
    idle_soak_cpu_pct: pairSpread("idle_soak", (r) => r.idle_cpu_pct),
    idle_soak_rss_peak_mib: pairSpread("idle_soak", (r) => (typeof r.rss_peak_bytes === "number" ? r.rss_peak_bytes / (1024 * 1024) : null)),
    idle_soak_phys_footprint_peak_mib: pairSpread("idle_soak", (r) =>
      typeof r.phys_footprint_peak_bytes === "number" ? r.phys_footprint_peak_bytes / (1024 * 1024) : null,
    ),
  };

  const anyDarwin = records.some((r) => r.os === "darwin");
  const requirePhysFootprint = options.requirePhysFootprint ?? anyDarwin;

  /** @type {Array<keyof typeof metrics>} */
  const requiredMetrics = [
    "active_replay_frame_p50_ms",
    "active_replay_frame_p95_ms",
    "active_replay_dropped_frame_fraction",
    "active_replay_input_latency_p50_ms",
    "active_replay_input_latency_p95_ms",
    "active_replay_rss_peak_mib",
    "burst_frame_p95_ms",
    "burst_dropped_frame_fraction",
    "burst_throughput_mb_per_s",
    "burst_rss_peak_mib",
    "idle_soak_cpu_pct",
    "idle_soak_rss_peak_mib",
  ];
  if (requirePhysFootprint) {
    requiredMetrics.push("active_replay_phys_footprint_peak_mib", "idle_soak_phys_footprint_peak_mib");
  }

  for (const key of requiredMetrics) {
    const pair = metrics[key];
    for (const arm of arms) {
      if (pair[arm].n < minRuns) {
        missing.push(`${key}: ${arm} has ${pair[arm].n} valid sample(s), need ${minRuns}`);
      }
    }
  }

  const dsrFallbackRuns = records.filter((r) => r.input_latency_fallback || r.input_latency_method === "dsr_fallback");
  const fallbackFlags = {
    input_latency_dsr_fallback: dsrFallbackRuns.length > 0,
    dsr_fallback_run_count: dsrFallbackRuns.length,
    input_latency_methods: [...new Set(records.map((r) => r.input_latency_method).filter(Boolean))],
  };

  if (missing.length > 0) {
    return {
      decided: false,
      passed: null,
      exitCode: /** @type {0 | 1 | 2} */ (2),
      xtermArm,
      gpuiArm: GPUI_ARM,
      reasons: missing,
      fallbackFlags,
      metrics,
    };
  }

  /** @type {string[]} */
  const failures = [];
  /** @param {keyof typeof metrics} key */
  const med = (key) => ({
    xterm: Number(metrics[key][xtermArm].median),
    gpui: Number(metrics[key][GPUI_ARM].median),
  });

  const frameP95 = med("active_replay_frame_p95_ms");
  if (frameP95.gpui > frameP95.xterm) {
    failures.push(`active_replay frame_p95_ms median regressed: gpui ${frameP95.gpui.toFixed(2)} ms > ${xtermArm} ${frameP95.xterm.toFixed(2)} ms`);
  }
  const dropped = med("active_replay_dropped_frame_fraction");
  if (dropped.gpui > dropped.xterm) {
    failures.push(`active_replay dropped_frame_fraction median regressed: gpui ${dropped.gpui.toFixed(4)} > ${xtermArm} ${dropped.xterm.toFixed(4)}`);
  }
  const inputP95 = med("active_replay_input_latency_p95_ms");
  if (inputP95.gpui > inputP95.xterm) {
    failures.push(`active_replay input_latency_p95_ms median regressed: gpui ${inputP95.gpui.toFixed(2)} ms > ${xtermArm} ${inputP95.xterm.toFixed(2)} ms`);
  }
  const memKey = requirePhysFootprint ? "active_replay_phys_footprint_peak_mib" : "active_replay_rss_peak_mib";
  const mem = med(memKey);
  if (mem.gpui > mem.xterm) {
    failures.push(`${memKey} median regressed: gpui ${mem.gpui.toFixed(1)} MiB > ${xtermArm} ${mem.xterm.toFixed(1)} MiB`);
  }
  const idleCpu = med("idle_soak_cpu_pct");
  if (idleCpu.gpui > idleCpu.xterm + 1.0) {
    failures.push(`idle_soak_cpu_pct median regressed by >1 pp: gpui ${idleCpu.gpui.toFixed(2)}% > ${xtermArm} ${idleCpu.xterm.toFixed(2)}% + 1.0%`);
  }
  const burst = med("burst_throughput_mb_per_s");
  if (burst.gpui < burst.xterm * 0.95) {
    failures.push(`burst_throughput_mb_per_s median regressed >5%: gpui ${burst.gpui.toFixed(2)} MB/s < 95% of ${xtermArm} ${burst.xterm.toFixed(2)} MB/s`);
  }

  const passed = failures.length === 0;
  return {
    decided: true,
    passed,
    exitCode: /** @type {0 | 1 | 2} */ (passed ? 0 : 1),
    xtermArm,
    gpuiArm: GPUI_ARM,
    reasons: failures,
    fallbackFlags,
    metrics,
  };
}

// ---------------------------------------------------------------------------
// 9. Versioned JSON & Companion Markdown Report Generation
// ---------------------------------------------------------------------------

/**
 * Builds the versioned schema-1 JSON report following `scripts/bench-compare.mjs`
 * provenance conventions.
 *
 * @param {Stage1RunRecord[]} records
 * @param {ReturnType<typeof evaluateStage1Gate>} gate
 * @param {{
 *   transcript?: { path: string, format?: string, sha256?: string, totalBytes?: number, gapMarkers?: number } | null,
 *   displayHz?: number | null,
 *   rounds?: number,
 *   gpuiWeaknesses?: string[],
 *   runnerClass?: string,
 *   os?: string,
 *   arch?: string,
 *   cpuCount?: number,
 *   hostLoadStart?: number[],
 *   hostLoadEnd?: number[],
 * }} [meta]
 */
export function buildJsonReport(records, gate, meta = {}) {
  const hostOs = meta.os ?? platform();
  const hostArch = meta.arch ?? arch();
  const cpuCount = meta.cpuCount ?? cpus().length;
  const runnerClass = meta.runnerClass ?? `local-${hostOs}-${hostArch}`;

  /** @type {Record<string, Record<string, { pid: number, rss_peak_bytes: number, phys_footprint_peak_bytes: number | null }>>} */
  const processAttribution = {};
  for (const arm of [gate.xtermArm, gate.gpuiArm]) {
    /** @type {Record<string, { pid: number, rss_peak_bytes: number, phys_footprint_peak_bytes: number | null }>} */
    const roles = {};
    for (const r of records) {
      if (r.arm !== arm || !r.process_breakdown) continue;
      for (const [role, info] of Object.entries(r.process_breakdown)) {
        const cur = roles[role];
        if (!cur) {
          roles[role] = { ...info };
        } else {
          cur.rss_peak_bytes = Math.max(cur.rss_peak_bytes, info.rss_peak_bytes);
          if (info.phys_footprint_peak_bytes !== null) {
            cur.phys_footprint_peak_bytes = cur.phys_footprint_peak_bytes === null
              ? info.phys_footprint_peak_bytes
              : Math.max(cur.phys_footprint_peak_bytes, info.phys_footprint_peak_bytes);
          }
        }
      }
    }
    processAttribution[arm] = roles;
  }

  return {
    schema: SCHEMA,
    bench: "stage1_terminal_replay",
    generated_at: new Date().toISOString(),
    runner_class: runnerClass,
    os: hostOs,
    arch: hostArch,
    cpu_count: cpuCount,
    display_hz: meta.displayHz ?? null,
    host_load: {
      start: meta.hostLoadStart ?? loadavg(),
      end: meta.hostLoadEnd ?? loadavg(),
    },
    transcript: meta.transcript ?? null,
    arms: [gate.xtermArm, gate.gpuiArm],
    phases: [...PHASES],
    rounds_configured: meta.rounds ?? MIN_RUNS,
    min_runs_required: MIN_RUNS,
    scheduling: "ABBA",
    fallback_flags: gate.fallbackFlags,
    process_attribution: processAttribution,
    automation_prerequisites: AUTOMATION_PREREQUISITES,
    gpui_weaknesses: meta.gpuiWeaknesses ?? [],
    verdict: {
      decided: gate.decided,
      passed: gate.passed,
      exit_code: gate.exitCode,
      reasons: gate.reasons,
    },
    metrics: gate.metrics,
    runs: records,
  };
}

/** @param {number | null} value @param {number} [digits] */
function fmtNum(value, digits = 2) {
  return value === null || !Number.isFinite(value) ? "—" : value.toFixed(digits);
}

/**
 * Renders the companion Markdown summary report for `docs/perf-data/`.
 * @param {ReturnType<typeof buildJsonReport>} report
 * @returns {string}
 */
export function renderMarkdownReport(report) {
  const [xtermArm, gpuiArm] = report.arms;
  const verdictLabel = !report.verdict.decided
    ? "UNDECIDED (fail-closed, exit 2)"
    : report.verdict.passed
      ? "PASS (exit 0)"
      : "FAIL (exit 1)";

  const lines = [
    `# Stage 1 Cross-Engine Terminal Replay Benchmark`,
    ``,
    `> Separate from \`docs/PERFORMANCE.md\` xterm DOM vs WebGL baseline until Stage 1 runs complete.`,
    ``,
    `## Verdict: ${verdictLabel}`,
    ``,
  ];

  if (report.verdict.reasons.length > 0) {
    for (const reason of report.verdict.reasons) {
      lines.push(`- ${reason}`);
    }
    lines.push(``);
  }

  lines.push(
    `## Provenance`,
    ``,
    `| Field | Value |`,
    `| --- | --- |`,
    `| Schema | ${report.schema} |`,
    `| Generated at | ${report.generated_at} |`,
    `| Runner class | ${report.runner_class} |`,
    `| OS / Arch / CPUs | ${report.os} / ${report.arch} / ${report.cpu_count} |`,
    `| Display refresh rate | ${report.display_hz ? `${report.display_hz} Hz` : "unrecorded"} |`,
    `| Host load (start / end 1m) | ${fmtNum(report.host_load.start[0])} / ${fmtNum(report.host_load.end[0])} |`,
    `| Schedule | ${report.scheduling} (min ${report.min_runs_required} rounds per arm) |`,
    `| Transcript | ${report.transcript ? `${report.transcript.path} (${report.transcript.totalBytes ?? 0} bytes, sha256=${(report.transcript.sha256 ?? "").slice(0, 12)})` : "not recorded"} |`,
    `| Input latency method | ${report.fallback_flags.input_latency_methods.join(", ") || "none"}${report.fallback_flags.input_latency_dsr_fallback ? " (**DSR FALLBACK ACTIVE**)" : ""} |`,
    ``,
    `## Per-Arm Spread Comparison`,
    ``,
    `| Metric | Arm | n | min | p25 | median | p75 | iqr | p95 | max |`,
    `| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |`,
  );

  for (const [metricName, pair] of Object.entries(report.metrics)) {
    const digits = metricName.includes("fraction") ? 4 : 2;
    for (const arm of [xtermArm, gpuiArm]) {
      const s = pair[arm];
      lines.push(
        `| \`${metricName}\` | ${arm} | ${s.n} | ${fmtNum(s.min, digits)} | ${fmtNum(s.p25, digits)} | ${fmtNum(s.median, digits)} | ${fmtNum(s.p75, digits)} | ${fmtNum(s.iqr, digits)} | ${fmtNum(s.p95, digits)} | ${fmtNum(s.max, digits)} |`,
      );
    }
  }

  lines.push(
    ``,
    `## Process-Tree Memory Attribution`,
    ``,
    `| Arm | Process Role | PID | Peak RSS (MiB) | Peak phys_footprint (MiB) |`,
    `| --- | --- | ---: | ---: | ---: |`,
  );

  let anyRole = false;
  for (const arm of [xtermArm, gpuiArm]) {
    const roles = report.process_attribution[arm] ?? {};
    for (const [role, info] of Object.entries(roles)) {
      anyRole = true;
      const rssMib = info.rss_peak_bytes / (1024 * 1024);
      const fpMib = info.phys_footprint_peak_bytes === null ? null : info.phys_footprint_peak_bytes / (1024 * 1024);
      lines.push(`| ${arm} | ${role} | ${info.pid} | ${fmtNum(rssMib, 1)} | ${fmtNum(fpMib, 1)} |`);
    }
  }
  if (!anyRole) {
    lines.push(`| — | no process-tree breakdown recorded | — | — | — |`);
  }

  lines.push(``, `## Observed GPUI Weaknesses & Tradeoffs`, ``);
  if (report.gpui_weaknesses.length > 0) {
    for (const item of report.gpui_weaknesses) lines.push(`- ${item}`);
  } else {
    lines.push(`- None recorded in this run (note: audit IME composition, accessibility tree, and clipboard/selection parity during live runs).`);
  }

  lines.push(
    ``,
    `## OS-Level Automation Prerequisites`,
    ``,
    `### macOS`,
    ...AUTOMATION_PREREQUISITES.macos.map((line) => `- ${line}`),
    ``,
    `### Linux`,
    ...AUTOMATION_PREREQUISITES.linux.map((line) => `- ${line}`),
    ``,
  );

  return lines.join("\n");
}

/**
 * Writes the versioned JSON report and companion Markdown report to disk.
 * @param {string} outJsonPath
 * @param {ReturnType<typeof buildJsonReport>} report
 * @returns {{ jsonPath: string, markdownPath: string }}
 */
export function writeReports(outJsonPath, report) {
  const dir = path.dirname(outJsonPath);
  mkdirSync(dir, { recursive: true });
  const markdownPath = outJsonPath.endsWith(".json")
    ? `${outJsonPath.slice(0, -".json".length)}.md`
    : `${outJsonPath}.md`;
  writeFileSync(outJsonPath, `${JSON.stringify(report, null, 2)}\n`, "utf8");
  writeFileSync(markdownPath, renderMarkdownReport(report), "utf8");
  return { jsonPath: outJsonPath, markdownPath };
}

// ---------------------------------------------------------------------------
// 10. Live orchestrator & CLI
// ---------------------------------------------------------------------------

/**
 * @param {string[]} argv
 */
export function parseArgs(argv) {
  /** @type {{
   *   help: boolean,
   *   summarize?: string,
   *   transcript?: string,
   *   rounds: number,
   *   out?: string,
   *   jsonlOut?: string,
   *   xtermArm: "xterm-webgl" | "xterm-dom",
   *   ptydSocket?: string,
   *   replayHelper?: string,
   *   xtermPids: Record<string, number>,
   *   gpuiPid?: number,
   *   gpuiTelemetry?: string,
   *   cooldownMs: number,
   *   maxLoadPerCpu: number,
   *   displayHz?: number,
   *   idleSeconds: number,
   *   burstMib: number,
   *   replaySpeed: number,
   *   requirePhysFootprint?: boolean,
   *   weaknesses: string[],
   * }} */
  const args = {
    help: false,
    rounds: MIN_RUNS,
    xtermArm: "xterm-webgl",
    xtermPids: {},
    cooldownMs: DEFAULT_COOLDOWN_MS,
    maxLoadPerCpu: 1.5,
    idleSeconds: IDLE_SOAK_SECONDS,
    burstMib: DEFAULT_BURST_MIB,
    replaySpeed: 1,
    weaknesses: [],
  };

  for (let i = 0; i < argv.length; i += 1) {
    const flag = argv[i];
    if (flag === "--help" || flag === "-h") {
      args.help = true;
      continue;
    }
    const next = () => {
      const value = argv[++i];
      if (value === undefined) throw new Error(`${flag} requires a value`);
      return value;
    };
    if (flag === "--summarize") args.summarize = next();
    else if (flag === "--transcript") args.transcript = next();
    else if (flag === "--rounds") args.rounds = Number(next());
    else if (flag === "--out") args.out = next();
    else if (flag === "--jsonl-out") args.jsonlOut = next();
    else if (flag === "--xterm-arm") {
      const v = next();
      if (v !== "xterm-webgl" && v !== "xterm-dom") throw new Error(`--xterm-arm must be xterm-webgl or xterm-dom, got ${v}`);
      args.xtermArm = v;
    } else if (flag === "--ptyd-socket") args.ptydSocket = next();
    else if (flag === "--replay-helper") args.replayHelper = next();
    else if (flag === "--xterm-pids") {
      const parts = next().split(",").map((s) => Number(s.trim()));
      if (parts.length !== 3 || parts.some((p) => !Number.isInteger(p) || p <= 1)) {
        throw new Error("--xterm-pids must be three positive integers: <tauriAppPid>,<webcontentPid>,<gpuHelperPid>");
      }
      args.xtermPids = { tauri_app: parts[0], webcontent: parts[1], gpu_helper: parts[2] };
    } else if (flag === "--gpui-pid") {
      const pid = Number(next());
      if (!Number.isInteger(pid) || pid <= 1) throw new Error("--gpui-pid must be a positive integer");
      args.gpuiPid = pid;
    } else if (flag === "--gpui-telemetry") args.gpuiTelemetry = next();
    else if (flag === "--cooldown-ms") args.cooldownMs = Number(next());
    else if (flag === "--max-load-per-cpu") args.maxLoadPerCpu = Number(next());
    else if (flag === "--display-hz") args.displayHz = Number(next());
    else if (flag === "--idle-seconds") args.idleSeconds = Number(next());
    else if (flag === "--burst-mib") args.burstMib = Number(next());
    else if (flag === "--replay-speed") args.replaySpeed = Number(next());
    else if (flag === "--require-phys-footprint") args.requirePhysFootprint = next() === "true";
    else if (flag === "--weakness") args.weaknesses.push(next());
    else throw new Error(`unknown argument: ${flag}`);
  }
  return args;
}

/**
 * Waits for host 1-minute load average per CPU to settle below `maxLoadPerCpu`,
 * up to `maxWaitMs`.
 * @param {number} maxLoadPerCpu
 * @param {number} [maxWaitMs]
 */
async function waitForHostLoad(maxLoadPerCpu, maxWaitMs = 30_000) {
  const cpuCount = Math.max(1, cpus().length);
  const deadline = Date.now() + maxWaitMs;
  while (Date.now() < deadline) {
    const loadPerCpu = loadavg()[0] / cpuCount;
    if (loadPerCpu <= maxLoadPerCpu) return { settled: true, load1: loadavg()[0] };
    await new Promise((resolve) => setTimeout(resolve, 1_000));
  }
  return { settled: false, load1: loadavg()[0] };
}

/**
 * Drives a single phase for one arm via a replay helper command (if supplied)
 * or a connected `PtydClient`, sampling process-tree memory at 1 Hz.
 *
 * @param {{
 *   arm: Arm,
 *   phase: Phase,
 *   round: number,
 *   sequence: number,
 *   schedule: ScheduledChunk[],
 *   burstMib: number,
 *   idleSeconds: number,
 *   pidsByRole: Record<string, number>,
 *   replayHelper?: string,
 *   ptydClient?: PtydClient,
 *   gpuiTelemetryPath?: string,
 * }} ctx
 * @returns {Promise<Stage1RunRecord>}
 */
async function executePhase(ctx) {
  const loadStart = loadavg()[0];
  /** @type {MemorySnapshot[]} */
  const memSnapshots = [];
  const hasPids = Object.keys(ctx.pidsByRole).length > 0;
  let timer = null;
  if (hasPids) {
    memSnapshots.push(sampleLiveProcessTree(ctx.pidsByRole));
    timer = setInterval(() => {
      memSnapshots.push(sampleLiveProcessTree(ctx.pidsByRole));
    }, DEFAULT_SAMPLE_INTERVAL_MS);
  }

  const startMs = performance.now();
  /** @type {Partial<Stage1RunRecord>} */
  let phaseTelemetry = {};

  try {
    if (ctx.replayHelper) {
      // Delegate pane activation, replay, and probe I/O to the configured helper
      // which prints one JSON summary line on stdout.
      const helperOutput = await new Promise((resolve, reject) => {
        const child = spawn(ctx.replayHelper ?? "", [
          "--arm", ctx.arm,
          "--phase", ctx.phase,
          "--round", String(ctx.round),
          "--burst-mib", String(ctx.burstMib),
          "--idle-seconds", String(ctx.idleSeconds),
        ], { stdio: ["pipe", "pipe", "pipe"] });
        let out = "";
        let err = "";
        child.stdout.on("data", (d) => { out += d.toString("utf8"); });
        child.stderr.on("data", (d) => { err += d.toString("utf8"); });
        child.on("error", reject);
        child.on("close", (code) => {
          if (code !== 0) reject(new Error(`replay helper exited with ${code}: ${err.trim()}`));
          else resolve(out.trim());
        });
      });
      if (typeof helperOutput === "string" && helperOutput.startsWith("{")) {
        phaseTelemetry = JSON.parse(helperOutput);
      }
    } else if (ctx.ptydClient) {
      // Direct waylode-ptyd drive: replay schedule or burst or idle soak.
      const sessionName = `stage1-${ctx.arm}-r${ctx.round}-${ctx.phase}`;
      if (ctx.phase === "active_replay") {
        let prevAt = 0;
        let bytes = 0;
        for (const chunk of ctx.schedule) {
          const wait = chunk.atMs - prevAt;
          if (wait > 0) await new Promise((resolve) => setTimeout(resolve, wait));
          prevAt = chunk.atMs;
          await ctx.ptydClient.writeSession(sessionName, chunk.data);
          bytes += chunk.bytes;
        }
        phaseTelemetry.bytes_replayed = bytes;
      } else if (ctx.phase === "burst") {
        const burst = generateBurstPayload(ctx.burstMib);
        for (const chunk of burst.chunks) {
          await ctx.ptydClient.writeSession(sessionName, chunk);
        }
        const elapsedS = Math.max(0.001, (performance.now() - startMs) / 1000);
        phaseTelemetry.bytes_replayed = burst.totalBytes;
        phaseTelemetry.throughput_mb_per_s = burst.totalBytes / (1024 * 1024) / elapsedS;
      } else {
        await new Promise((resolve) => setTimeout(resolve, ctx.idleSeconds * 1000));
      }
      if (ctx.arm === GPUI_ARM && ctx.gpuiTelemetryPath && existsSync(ctx.gpuiTelemetryPath)) {
        const parsed = parseGpuiTelemetry(readFileSync(ctx.gpuiTelemetryPath, "utf8"));
        if (parsed.frames) {
          phaseTelemetry.frame_p50_ms = parsed.frames.p50Ms;
          phaseTelemetry.frame_p95_ms = parsed.frames.p95Ms;
          phaseTelemetry.dropped_frame_fraction = parsed.frames.fraction;
          phaseTelemetry.frame_period_ms = parsed.frames.periodMs;
          phaseTelemetry.frame_intervals = parsed.frames.intervals;
        }
      }
    } else {
      throw new Error(
        "live orchestration requires --ptyd-socket <path> or --replay-helper <cmd> (or use --summarize <file.jsonl>)",
      );
    }
  } finally {
    if (timer) clearInterval(timer);
  }

  const wallS = (performance.now() - startMs) / 1000;
  const memSummary = summarizeMemorySnapshots(memSnapshots);

  return {
    at: new Date().toISOString(),
    sequence: ctx.sequence,
    round: ctx.round,
    arm: ctx.arm,
    phase: ctx.phase,
    wall_s: wallS,
    rss_peak_bytes: memSummary.rssPeakBytes,
    phys_footprint_peak_bytes: memSummary.physFootprintPeakBytes,
    process_breakdown: memSummary.processBreakdown,
    host_load_start: loadStart,
    host_load_end: loadavg()[0],
    os: platform(),
    ...phaseTelemetry,
  };
}

/**
 * CLI entrypoint. Returns process exit code (0, 1, or 2).
 * @param {string[]} argv
 * @returns {Promise<number>}
 */
export async function main(argv) {
  let args;
  try {
    args = parseArgs(argv);
  } catch (err) {
    process.stderr.write(`stage1-terminal-bench: ${err instanceof Error ? err.message : String(err)}\n`);
    return 2;
  }

  if (args.help) {
    process.stdout.write(
      [
        "Stage 1 Cross-Engine Terminal Replay Benchmark (waylode-ptyd)",
        "",
        "Run live A/B comparison:",
        "  node scripts/stage1-terminal-bench.mjs --transcript <file> --rounds 7 --out docs/perf-data/stage1-<date>.json \\",
        "    [--ptyd-socket <path> | --replay-helper <cmd>] [--xterm-arm xterm-webgl|xterm-dom] \\",
        "    [--xterm-pids <app,webcontent,gpu>] [--gpui-pid <pid>] [--gpui-telemetry <file>] [--display-hz <hz>]",
        "",
        "Summarize recorded JSONL runs:",
        "  node scripts/stage1-terminal-bench.mjs --summarize <runs.jsonl> --out docs/perf-data/stage1-<date>.json",
        "",
        "macOS Automation Prerequisites:",
        ...AUTOMATION_PREREQUISITES.macos.map((line) => `  - ${line}`),
        "",
      ].join("\n"),
    );
    return 0;
  }

  if (args.summarize) {
    if (!existsSync(args.summarize)) {
      process.stderr.write(`stage1-terminal-bench: results file not found: ${args.summarize}\n`);
      return 2;
    }
    /** @type {Stage1RunRecord[]} */
    const records = readFileSync(args.summarize, "utf8")
      .split(/\r?\n/)
      .filter((line) => line.trim().length > 0)
      .map((line) => JSON.parse(line));
    const gate = evaluateStage1Gate(records, {
      xtermArm: args.xtermArm,
      minRuns: MIN_RUNS,
      requirePhysFootprint: args.requirePhysFootprint,
    });
    const report = buildJsonReport(records, gate, {
      displayHz: args.displayHz ?? null,
      rounds: args.rounds,
      gpuiWeaknesses: args.weaknesses,
    });
    if (args.out) {
      const written = writeReports(args.out, report);
      process.stdout.write(`wrote ${written.jsonPath} and ${written.markdownPath}\n`);
    } else {
      process.stdout.write(`${JSON.stringify(report, null, 2)}\n`);
    }
    return gate.exitCode;
  }

  if (!args.transcript) {
    process.stderr.write("stage1-terminal-bench: --transcript <file> is required (or pass --summarize <file.jsonl>)\n");
    return 2;
  }
  if (!Number.isInteger(args.rounds) || args.rounds < MIN_RUNS) {
    process.stderr.write(`stage1-terminal-bench: --rounds must be an integer >= ${MIN_RUNS}\n`);
    return 2;
  }
  if (!existsSync(args.transcript)) {
    process.stderr.write(`stage1-terminal-bench: transcript not found: ${args.transcript}\n`);
    return 2;
  }

  const parsedTranscript = parseTranscript(readFileSync(args.transcript));
  const replaySchedule = buildReplaySchedule(parsedTranscript.chunks, { speed: args.replaySpeed });
  const abbaSlots = buildAbbaSchedule(args.xtermArm, GPUI_ARM, args.rounds);
  const hostLoadStart = loadavg();

  /** @type {PtydClient | undefined} */
  let ptydClient;
  if (args.ptydSocket) {
    ptydClient = new PtydClient(args.ptydSocket);
    await ptydClient.connect();
    await ptydClient.hello();
  }

  /** @type {Stage1RunRecord[]} */
  const records = [];
  let sequence = 0;

  try {
    for (const slot of abbaSlots) {
      await waitForHostLoad(args.maxLoadPerCpu);
      const pidsByRole = slot.arm === GPUI_ARM
        ? (args.gpuiPid ? { gpui_app: args.gpuiPid } : {})
        : args.xtermPids;

      for (const phase of PHASES) {
        const record = await executePhase({
          arm: slot.arm,
          phase,
          round: slot.round,
          sequence: sequence++,
          schedule: replaySchedule,
          burstMib: args.burstMib,
          idleSeconds: args.idleSeconds,
          pidsByRole,
          replayHelper: args.replayHelper,
          ptydClient,
          gpuiTelemetryPath: args.gpuiTelemetry,
        });
        records.push(record);
        if (args.jsonlOut) {
          mkdirSync(path.dirname(args.jsonlOut), { recursive: true });
          appendFileSync(args.jsonlOut, `${JSON.stringify(record)}\n`, "utf8");
        }
      }
      if (args.cooldownMs > 0) {
        await new Promise((resolve) => setTimeout(resolve, args.cooldownMs));
      }
    }
  } finally {
    ptydClient?.close();
  }

  const gate = evaluateStage1Gate(records, {
    xtermArm: args.xtermArm,
    minRuns: MIN_RUNS,
    requirePhysFootprint: args.requirePhysFootprint,
  });
  const report = buildJsonReport(records, gate, {
    transcript: {
      path: args.transcript,
      format: parsedTranscript.format,
      sha256: parsedTranscript.sha256,
      totalBytes: parsedTranscript.totalBytes,
      gapMarkers: parsedTranscript.gapMarkers,
    },
    displayHz: args.displayHz ?? null,
    rounds: args.rounds,
    gpuiWeaknesses: args.weaknesses,
    hostLoadStart,
    hostLoadEnd: loadavg(),
  });

  if (args.out) {
    const written = writeReports(args.out, report);
    process.stdout.write(`wrote ${written.jsonPath} and ${written.markdownPath}\n`);
  } else {
    process.stdout.write(`${JSON.stringify(report, null, 2)}\n`);
  }
  return gate.exitCode;
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) {
  main(process.argv.slice(2))
    .then((code) => {
      process.exitCode = code;
    })
    .catch((err) => {
      process.stderr.write(`stage1-terminal-bench: ${err instanceof Error ? err.message : String(err)}\n`);
      process.exitCode = 2;
    });
}
