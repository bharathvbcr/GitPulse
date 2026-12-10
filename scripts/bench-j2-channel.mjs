#!/usr/bin/env node
/**
 * J2 benchmark: Tauri `Channel` default `eval` (JSON number array) vs.
 * custom `binary_channel_interceptor` packed binary fetch path.
 *
 * Measures end-to-end encode + wire size + decode/dispatch cost across
 * representative terminal payload sizes (32 B keystroke echo, 256 B / 512 B /
 * 900 B sub-1 KiB agent bursts, and 4,096 B bulk frames) using 5 ABBA sets
 * with warmup, matching the J1 measurement discipline in `docs/PERFORMANCE.md`.
 *
 * Usage:
 *   node scripts/bench-j2-channel.mjs [--out docs/perf-data/j2-channel-bench-2026-12-09.txt]
 */
import { writeFileSync } from "node:fs";
import os from "node:os";
import { performance } from "node:perf_hooks";

const HEADER_BYTES = 12;
const SETS = 5;
const FRAMES_PER_BLOCK = 2000;
const BATCH_SIZE = 16; // typical coalesced multi-pane drain batch at 16 active panes
const PAYLOAD_SIZES = [32, 256, 512, 900, 4096];

/**
 * Deterministic terminal-like ANSI payload.
 * @param {number} size
 * @returns {Uint8Array}
 */
function makePayload(size) {
  const buf = new Uint8Array(size);
  const sample = new TextEncoder().encode("\x1b[32m✓\x1b[0m src/lib/terminal/ptyBus.ts:42 ok\r\n");
  for (let i = 0; i < size; i += 1) {
    buf[i] = sample[i % sample.length];
  }
  return buf;
}

/**
 * Baseline arm: Tauri `ipc/channel.rs:302-304` path for raw frames < 1024 B:
 * `serde_json::to_string(&bytes)` -> JS script evaluation of
 * `new Uint8Array([...]).buffer` + callback dispatch.
 * @param {Uint8Array} payload
 * @param {number} frames
 */
function runBaselineEvalArm(payload, frames) {
  let bytesDispatched = 0;
  let wireBytes = 0;
  const start = performance.now();
  for (let i = 0; i < frames; i += 1) {
    // 1. Rust side: serialize raw bytes as JSON number array + script wrapper.
    const jsonArray = JSON.stringify(Array.from(payload));
    const script = `{ message: new Uint8Array(${jsonArray}).buffer, index: ${i} }`;
    wireBytes += script.length;
    // 2. Webview side: parse JSON array & materialize Uint8Array.buffer.
    const parsed = JSON.parse(jsonArray);
    const ab = new Uint8Array(parsed).buffer;
    bytesDispatched += ab.byteLength;
  }
  const elapsedMs = performance.now() - start;
  return {
    elapsedUsPerFrame: (elapsedMs * 1000) / frames,
    wireBytesPerFrame: wireBytes / frames,
    bytesDispatched,
  };
}

/**
 * New arm: `binary_channel_interceptor` + `BinaryChannelQueue::drain_packed`
 * + `unpackBinaryChannelFrames` (`src/lib/terminal/binaryChannel.ts`).
 * @param {Uint8Array} payload
 * @param {number} frames
 * @param {number} batchSize
 */
function runBinaryChannelArm(payload, frames, batchSize) {
  let bytesDispatched = 0;
  let wireBytes = 0;
  const start = performance.now();
  let sent = 0;
  while (sent < frames) {
    const count = Math.min(batchSize, frames - sent);
    const total = count * (HEADER_BYTES + payload.byteLength);
    const packed = new ArrayBuffer(total);
    const view = new DataView(packed);
    const out = new Uint8Array(packed);
    let offset = 0;
    for (let j = 0; j < count; j += 1) {
      view.setUint32(offset, 42, true);
      view.setUint32(offset + 4, sent + j, true);
      view.setUint32(offset + 8, payload.byteLength, true);
      offset += HEADER_BYTES;
      out.set(payload, offset);
      offset += payload.byteLength;
    }
    wireBytes += total;

    // Frontend `unpackBinaryChannelFrames` exact decode loop.
    const readView = new DataView(packed);
    let readOffset = 0;
    while (readOffset + HEADER_BYTES <= packed.byteLength) {
      readView.getUint32(readOffset, true);
      readView.getUint32(readOffset + 4, true);
      const len = readView.getUint32(readOffset + 8, true);
      readOffset += HEADER_BYTES;
      const slice = packed.slice(readOffset, readOffset + len);
      readOffset += len;
      bytesDispatched += slice.byteLength;
    }
    sent += count;
  }
  const elapsedMs = performance.now() - start;
  return {
    elapsedUsPerFrame: (elapsedMs * 1000) / frames,
    wireBytesPerFrame: wireBytes / frames,
    bytesDispatched,
  };
}

/**
 * @param {number[]} values
 */
function stats(values) {
  const sorted = [...values].sort((a, b) => a - b);
  const mid = Math.floor(sorted.length / 2);
  const median =
    sorted.length % 2 === 0 ? (sorted[mid - 1] + sorted[mid]) / 2 : sorted[mid];
  return {
    median,
    min: sorted[0],
    max: sorted[sorted.length - 1],
  };
}

function main() {
  const outIdx = process.argv.indexOf("--out");
  const outPath = outIdx >= 0 ? process.argv[outIdx + 1] : null;
  /** @type {string[]} */
  const lines = [];
  const log = (line = "") => {
    lines.push(line);
    console.log(line);
  };

  log(`# J2 Terminal Channel Benchmark (${new Date().toISOString()})`);
  log(`host: ${os.platform()} ${os.arch()} · node ${process.version} · cpus ${os.cpus().length}`);
  log(`params: sets=${SETS} (ABBA, n=${SETS * 2} blocks/arm) · frames_per_block=${FRAMES_PER_BLOCK} · batch_size=${BATCH_SIZE}`);
  log("");

  // Warmup JIT
  const warmPayload = makePayload(512);
  runBaselineEvalArm(warmPayload, 500);
  runBinaryChannelArm(warmPayload, 500, BATCH_SIZE);

  log(
    "| payload_bytes | baseline_eval_us_median (min..max) | binary_channel_us_median (min..max) | speedup | wire_bytes_eval | wire_bytes_binary | wire_reduction |",
  );
  log("|---:|---:|---:|---:|---:|---:|---:|");

  for (const size of PAYLOAD_SIZES) {
    const payload = makePayload(size);
    const evalSamples = [];
    const binSamples = [];
    let wireEval = 0;
    let wireBin = 0;

    for (let s = 0; s < SETS; s += 1) {
      // ABBA ordering
      const a1 = runBaselineEvalArm(payload, FRAMES_PER_BLOCK);
      const b1 = runBinaryChannelArm(payload, FRAMES_PER_BLOCK, BATCH_SIZE);
      const b2 = runBinaryChannelArm(payload, FRAMES_PER_BLOCK, BATCH_SIZE);
      const a2 = runBaselineEvalArm(payload, FRAMES_PER_BLOCK);
      evalSamples.push(a1.elapsedUsPerFrame, a2.elapsedUsPerFrame);
      binSamples.push(b1.elapsedUsPerFrame, b2.elapsedUsPerFrame);
      wireEval = a1.wireBytesPerFrame;
      wireBin = b1.wireBytesPerFrame;
    }

    const e = stats(evalSamples);
    const b = stats(binSamples);
    const speedup = e.median / b.median;
    const wireRatio = wireEval / wireBin;

    log(
      `| ${size} | ${e.median.toFixed(2)} (${e.min.toFixed(2)}..${e.max.toFixed(2)}) | ${b.median.toFixed(2)} (${b.min.toFixed(2)}..${b.max.toFixed(2)}) | ${speedup.toFixed(1)}x | ${wireEval.toFixed(0)} | ${wireBin.toFixed(0)} | ${wireRatio.toFixed(2)}x |`,
    );
  }

  log("");
  log("## Projected CPU at stated multi-pane frame rates (512 B sub-1 KiB agent bursts)");
  const p512 = makePayload(512);
  const e512 = runBaselineEvalArm(p512, FRAMES_PER_BLOCK).elapsedUsPerFrame;
  const b512 = runBinaryChannelArm(p512, FRAMES_PER_BLOCK, BATCH_SIZE).elapsedUsPerFrame;
  for (const fps of [60, 500, 2000]) {
    const evalPct = ((e512 * fps) / 1_000_000) * 100;
    const binPct = ((b512 * fps) / 1_000_000) * 100;
    log(
      `- ${fps} frames/s: baseline eval = ${evalPct.toFixed(2)}% of a core · binary channel = ${binPct.toFixed(3)}% of a core`,
    );
  }

  if (outPath) {
    writeFileSync(outPath, `${lines.join("\n")}\n`, "utf8");
    console.log(`\nWrote benchmark report to ${outPath}`);
  }
}

main();
