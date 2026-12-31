#!/usr/bin/env node
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Schema-v1 headless benchmark runner for `crates/waylode-term`.
 *
 * Executes and emits schema-v1 JSON reports compatible with `scripts/bench-compare.mjs` for:
 *   - `waylode_term_vt`           (`crates/waylode-term/vt/examples/bench.rs`)
 *   - `waylode_term_frame_native` (`crates/waylode-term/core/examples/frame_bench.rs`)
 *   - `waylode_term_frame_wasm`   (`crates/waylode-term/core/examples/frame_bench.mjs`)
 *   - `waylode_term_wasm_size`    (`src/lib/terminal/rust/waylode_term.wasm` + staleness check)
 *
 * Usage:
 *   node scripts/bench-waylode-term.mjs [--smoke] [--out-dir <dir>] [--only <names>] [--skip-build]
 */

import { execFileSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, statSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { staleness } from "./build-term-wasm.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const TERM_MANIFEST = path.join(REPO_ROOT, "crates", "waylode-term", "Cargo.toml");
const FRAME_BENCH_MJS = path.join(REPO_ROOT, "crates", "waylode-term", "core", "examples", "frame_bench.mjs");
const WASM_ARTIFACT = path.join(REPO_ROOT, "src", "lib", "terminal", "rust", "waylode_term.wasm");

export const HEADLESS_TERMINAL_BENCHES = /** @type {const} */ ([
  "waylode_term_vt",
  "waylode_term_frame_native",
  "waylode_term_frame_wasm",
  "waylode_term_wasm_size",
]);

/** Maps Node platform/arch to Rust `std::env::consts::{OS, ARCH}` conventions. */
export function platformMeta(env = process.env) {
  const osName = process.platform === "darwin" ? "macos" : process.platform === "win32" ? "windows" : "linux";
  const archName = process.arch === "arm64" ? "aarch64" : process.arch === "x64" ? "x86_64" : process.arch;
  const runnerClass = env.GITPULSE_BENCH_RUNNER_CLASS || `local-${osName}-${archName}`;
  let commit = env.GITHUB_SHA ?? null;
  if (!commit) {
    try {
      commit = execFileSync("git", ["rev-parse", "HEAD"], { cwd: REPO_ROOT, encoding: "utf8" }).trim();
    } catch {
      commit = null;
    }
  }
  return {
    os: osName,
    arch: archName,
    cpu_count: os.cpus().length,
    runner_class: runnerClass,
    commit,
  };
}

/**
 * Builds deterministic synthetic VT corpora for `waylode-term-vt` benchmarking.
 * @param {string} dir
 * @param {number} sizeBytes
 */
export function writeVtCorpora(dir, sizeBytes = 1024 * 1024) {
  /** @type {{ name: string, path: string }[]} */
  const specs = [
    { name: "log_lines", content: makeLogLines(sizeBytes) },
    { name: "ansi_colour", content: makeAnsiColour(sizeBytes) },
    { name: "dense_screen", content: makeDenseScreen(sizeBytes) },
  ].map(({ name, content }) => {
    const file = path.join(dir, `${name}.vt`);
    writeFileSync(file, content);
    return { name, path: file };
  });
  return specs;
}

/** @param {number} len */
function makeLogLines(len) {
  const parts = [];
  let total = 0;
  let n = 0;
  while (total < len) {
    const line =
      n % 4 === 0
        ? `\x1b[1m\x1b[32m   Compiling\x1b[0m crate-${n} v0.${n % 40}.1 (/work/crates/crate-${n})\r\n`
        : n % 4 === 1
          ? `test vt::parser::case_${n} ... \x1b[32mok\x1b[0m\r\n`
          : n % 4 === 2
            ? `\x1b[31m-    let prev_${n} = old_call(${n});\x1b[0m\r\n`
            : `\x1b[32m+    let next_${n} = new_call(${n});\x1b[0m\r\n`;
    parts.push(line);
    total += Buffer.byteLength(line, "utf8");
    n += 1;
  }
  return Buffer.from(parts.join(""), "utf8").subarray(0, len);
}

/** @param {number} len */
function makeAnsiColour(len) {
  const cell = "\x1b[38;5;120mab\x1b[0m cd \x1b[38;5;12mword\x1b[0m ";
  const repeats = Math.ceil(len / Buffer.byteLength(cell, "utf8"));
  return Buffer.from(cell.repeat(repeats), "utf8").subarray(0, len);
}

/** @param {number} len */
function makeDenseScreen(len) {
  const row = "\x1b[38;2;200;180;120m│\x1b[0m 0123456789abcdef ABCDEFGHIJKLMNOPQRSTUVWXYZ status=ok latency=1.2ms\r\n";
  const repeats = Math.ceil(len / Buffer.byteLength(row, "utf8"));
  return Buffer.from(row.repeat(repeats), "utf8").subarray(0, len);
}

/**
 * Converts `waylode-term-vt` `--json` output into a schema-v1 report.
 * @param {{ rounds: number, corpora: Array<{ path: string, bytes: number, n: number, min_ns: number, p50_ns: number, p95_ns: number, max_ns: number, spread_ns: number, mib_per_s: number, history_bytes_per_row: number, noise_floor_ns: number }> }} parsed
 * @param {{ smoke: boolean, meta?: ReturnType<typeof platformMeta> }} opts
 */
export function buildVtReport(parsed, opts) {
  const meta = opts.meta ?? platformMeta();
  /** @type {Record<string, any>} */
  const rows = {};
  for (const corpus of parsed.corpora) {
    const label = path.basename(corpus.path, ".vt");
    rows[`feed: ${label}`] = {
      n: corpus.n,
      time_gated: true,
      min_ns: Math.max(1, Math.round(corpus.min_ns)),
      p50_ns: Math.max(1, Math.round(corpus.p50_ns)),
      p95_ns: Math.max(1, Math.round(corpus.p95_ns)),
      max_ns: Math.max(1, Math.round(corpus.max_ns)),
      spread_ns: Math.max(0, Math.round(corpus.spread_ns)),
      counters: {
        bytes: corpus.bytes,
        history_bytes_per_row: corpus.history_bytes_per_row,
      },
      metrics: {
        mib_per_s: corpus.mib_per_s,
        noise_floor_ns: Math.max(0, Math.round(corpus.noise_floor_ns)),
      },
    };
  }
  return {
    schema: 1,
    bench: "waylode_term_vt",
    commit: meta.commit,
    os: meta.os,
    arch: meta.arch,
    cpu_count: meta.cpu_count,
    runner_class: meta.runner_class,
    smoke: opts.smoke,
    host: { start: { load: { status: "value", value: os.loadavg() } } },
    notes: [`rounds=${parsed.rounds}`],
    rows,
  };
}

/**
 * Converts `frame_bench` (native or WASM) JSON output into a schema-v1 report.
 * @param {"waylode_term_frame_native" | "waylode_term_frame_wasm"} benchName
 * @param {{ runtime: string, rounds: number, allocations: number, arms: Array<{ content: string, case: string, min_ns: number, median_ns: number, rows_per_frame: number }> }} parsed
 * @param {{ smoke: boolean, meta?: ReturnType<typeof platformMeta> }} opts
 */
export function buildFrameReport(benchName, parsed, opts) {
  const meta = opts.meta ?? platformMeta();
  /** @type {Record<string, any>} */
  const rows = {};
  for (const arm of parsed.arms) {
    const minNs = Math.max(1, Math.round(arm.min_ns));
    const p50Ns = Math.max(minNs, Math.round(arm.median_ns));
    const spreadNs = Math.max(0, p50Ns - minNs);
    rows[`${arm.content} / ${arm.case}`] = {
      n: parsed.rounds,
      time_gated: true,
      min_ns: minNs,
      p50_ns: p50Ns,
      p95_ns: p50Ns,
      max_ns: p50Ns,
      spread_ns: spreadNs,
      counters: {
        allocations: parsed.allocations,
        rows_per_frame_x100: Math.round(arm.rows_per_frame * 100),
      },
      metrics: {
        rows_per_frame: arm.rows_per_frame,
        noise_floor_ns: spreadNs,
      },
    };
  }
  return {
    schema: 1,
    bench: benchName,
    commit: meta.commit,
    os: meta.os,
    arch: meta.arch,
    cpu_count: meta.cpu_count,
    runner_class: meta.runner_class,
    smoke: opts.smoke,
    host: { start: { load: { status: "value", value: os.loadavg() } } },
    notes: [`runtime=${parsed.runtime}`, `rounds=${parsed.rounds}`],
    rows,
  };
}

/**
 * Builds the schema-v1 report for the committed `waylode_term.wasm` artifact size and staleness.
 * @param {{ diskBytes: number, staleMessage: string | null, smoke: boolean, meta?: ReturnType<typeof platformMeta> }} opts
 */
export function buildWasmSizeReport(opts) {
  const meta = opts.meta ?? platformMeta();
  return {
    schema: 1,
    bench: "waylode_term_wasm_size",
    commit: meta.commit,
    os: meta.os,
    arch: meta.arch,
    cpu_count: meta.cpu_count,
    runner_class: meta.runner_class,
    smoke: opts.smoke,
    host: { start: { load: { status: "value", value: os.loadavg() } } },
    notes: opts.staleMessage ? [`stale: ${opts.staleMessage}`] : ["source hash verified"],
    rows: {
      "waylode_term.wasm": {
        n: 1,
        time_gated: false,
        min_ns: 1,
        p50_ns: 1,
        p95_ns: 1,
        max_ns: 1,
        spread_ns: 0,
        counters: {
          stale: opts.staleMessage ? 1 : 0,
        },
        metrics: {
          disk_bytes: opts.diskBytes,
          noise_floor_ns: 0,
        },
      },
    },
  };
}

/** @param {string} stdout */
function parseTrailingJson(stdout) {
  const lines = stdout
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
  for (let i = lines.length - 1; i >= 0; i -= 1) {
    if (lines[i].startsWith("{")) {
      return JSON.parse(lines[i]);
    }
  }
  throw new Error(`no JSON object found in output:\n${stdout}`);
}

/** @param {string[]} argv */
export function parseArgs(argv) {
  const out = {
    smoke: false,
    skipBuild: false,
    outDir: process.env.GITPULSE_BENCH_JSON_DIR || path.join(REPO_ROOT, "bench-results"),
    only: /** @type {Set<string> | null} */ (null),
  };
  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    const next = () => {
      const v = argv[(i += 1)];
      if (v === undefined) throw new Error(`${arg} requires a value`);
      return v;
    };
    if (arg === "--smoke") out.smoke = true;
    else if (arg === "--skip-build") out.skipBuild = true;
    else if (arg === "--out-dir") out.outDir = path.resolve(next());
    else if (arg === "--only") {
      out.only = new Set(next().split(",").map((s) => s.trim()).filter(Boolean));
    } else {
      throw new Error(`unknown argument: ${arg}`);
    }
  }
  return out;
}

function targetDir() {
  return process.env.CARGO_TARGET_DIR
    ? path.resolve(process.env.CARGO_TARGET_DIR)
    : path.join(REPO_ROOT, "crates", "waylode-term", "target");
}

/** @param {string[]} argv */
export function main(argv) {
  const args = parseArgs(argv);
  mkdirSync(args.outDir, { recursive: true });
  const selected = (/** @type {string} */ name) => !args.only || args.only.has(name);
  const meta = platformMeta();
  const exe = process.platform === "win32" ? ".exe" : "";
  const tDir = targetDir();

  if (selected("waylode_term_vt")) {
    if (!args.skipBuild) {
      execFileSync(
        "cargo",
        ["build", "--release", "--locked", "--manifest-path", TERM_MANIFEST, "-p", "waylode-term-vt", "--example", "bench"],
        { stdio: "inherit" },
      );
    }
    const tmpDir = mkdtempSync(path.join(os.tmpdir(), "waylode-vt-bench-"));
    try {
      const corpora = writeVtCorpora(tmpDir, 1024 * 1024);
      const bin = path.join(tDir, "release", "examples", `bench${exe}`);
      const rounds = args.smoke ? "3" : "7";
      const stdout = execFileSync(bin, ["--json", rounds, ...corpora.map((c) => c.path)], { encoding: "utf8" });
      const report = buildVtReport(parseTrailingJson(stdout), { smoke: args.smoke, meta });
      const outFile = path.join(args.outDir, "waylode_term_vt.json");
      writeFileSync(outFile, `${JSON.stringify(report, null, 2)}\n`);
      console.log(`waylode_term_vt -> ${outFile}`);
    } finally {
      rmSync(tmpDir, { recursive: true, force: true });
    }
  }

  if (selected("waylode_term_frame_native")) {
    if (!args.skipBuild) {
      execFileSync(
        "cargo",
        ["build", "--release", "--locked", "--manifest-path", TERM_MANIFEST, "-p", "waylode-term-core", "--example", "frame_bench"],
        { stdio: "inherit" },
      );
    }
    const bin = path.join(tDir, "release", "examples", `frame_bench${exe}`);
    const stdout = execFileSync(bin, [], { encoding: "utf8" });
    const report = buildFrameReport("waylode_term_frame_native", parseTrailingJson(stdout), {
      smoke: args.smoke,
      meta,
    });
    const outFile = path.join(args.outDir, "waylode_term_frame_native.json");
    writeFileSync(outFile, `${JSON.stringify(report, null, 2)}\n`);
    console.log(`waylode_term_frame_native -> ${outFile}`);
  }

  if (selected("waylode_term_frame_wasm")) {
    if (!args.skipBuild) {
      execFileSync(
        "cargo",
        [
          "build",
          "--release",
          "--locked",
          "--manifest-path",
          TERM_MANIFEST,
          "-p",
          "waylode-term-core",
          "--example",
          "frame_bench",
          "--target",
          "wasm32-unknown-unknown",
        ],
        {
          stdio: "inherit",
          env: {
            ...process.env,
            RUSTFLAGS: "-C target-feature=+simd128",
          },
        },
      );
    }
    const wasmFile = path.join(tDir, "wasm32-unknown-unknown", "release", "examples", "frame_bench.wasm");
    const rounds = args.smoke ? "11" : "41";
    const stdout = execFileSync(process.execPath, [FRAME_BENCH_MJS, wasmFile, rounds], { encoding: "utf8" });
    const report = buildFrameReport("waylode_term_frame_wasm", parseTrailingJson(stdout), {
      smoke: args.smoke,
      meta,
    });
    const outFile = path.join(args.outDir, "waylode_term_frame_wasm.json");
    writeFileSync(outFile, `${JSON.stringify(report, null, 2)}\n`);
    console.log(`waylode_term_frame_wasm -> ${outFile}`);
  }

  if (selected("waylode_term_wasm_size")) {
    const staleMessage = staleness(REPO_ROOT);
    const diskBytes = statSync(WASM_ARTIFACT).size;
    const report = buildWasmSizeReport({ diskBytes, staleMessage, smoke: args.smoke, meta });
    const outFile = path.join(args.outDir, "waylode_term_wasm_size.json");
    writeFileSync(outFile, `${JSON.stringify(report, null, 2)}\n`);
    console.log(`waylode_term_wasm_size (${diskBytes} bytes) -> ${outFile}`);
  }

  return 0;
}

const invokedPath = process.argv[1] ? path.resolve(process.argv[1]) : "";
if (invokedPath === fileURLToPath(import.meta.url)) {
  process.exitCode = main(process.argv.slice(2));
}
