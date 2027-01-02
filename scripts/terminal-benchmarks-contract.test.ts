// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/**
 * Contract & parity test for full-stack terminal benchmarks (headless schema-v1
 * gates on Tier 1 & Tier 2 + Chrome/WebKit browser parity gate on Tier 2).
 *
 * Fails before this change (on commit 84b418c0c) and verifies:
 *  1. `scripts/bench-manifest.mjs --group all --platform all --json` discovers
 *     `transcript_write_cost` and all four `crates/waylode-term` headless benches.
 *  2. Schema-v1 reports from `bench-waylode-term.mjs` validate under
 *     `scripts/bench-compare.mjs`, and `waylode_term.wasm` enforces `disk_bytes`
 *     limits against the 318,384-byte committed baseline.
 *  3. `scripts/terminal-engines-bench.mjs` parses `--json <path>`, computes
 *     control-frame noise floor (`usual_ms`, `late_frames`, `late_ratio`), and
 *     emits structured JSON with `echo`, `still`, `page`, and `jerk` medians + spread.
 *  4. `scripts/terminal-engines-compare.mjs` enforces both baseline regression
 *     and `xterm.js` parity gates for Chrome and WebKit, and rejects high noise floors.
 *  5. `.github/workflows/benches.yml` keeps browser parity strictly on Tier 2
 *     (`dedicated-macos-aarch64`), retries cleanly on exit code 2 without ever
 *     treating exit code 2 as passing, uploads under `WAYLODE_DEDICATED_REPORTS_DIR`,
 *     and compares against the committed browser-parity baseline.
 */

import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, statSync } from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import { buildBaseline, compare as compareSchema1, validateReport } from "./bench-compare.mjs";
import { discoverBenches, TERMINAL_HEADLESS_BENCHES } from "./bench-manifest.mjs";
import { buildFrameReport, buildVtReport, buildWasmSizeReport } from "./bench-waylode-term.mjs";
import {
  buildJsonReport,
  compare as compareEngines,
  controlFrameNoiseFloor,
  parseArgs as parseEngineArgs,
} from "./terminal-engines-bench.mjs";
import { buildParityBaseline, compareParity, validateParityReport } from "./terminal-engines-compare.mjs";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const WORKFLOW_PATH = path.join(REPO_ROOT, ".github", "workflows", "benches.yml");
const WASM_PATH = path.join(REPO_ROOT, "src", "lib", "terminal", "rust", "waylode_term.wasm");
const PARITY_BASELINE_PATH = path.join(
  REPO_ROOT,
  "src-tauri",
  "benches",
  "baselines",
  "browser-parity",
  "dedicated-macos-aarch64.json",
);

const EXPECTED_TERMINAL_BENCHES = [
  "transcript_write_cost",
  "waylode_term_vt",
  "waylode_term_frame_native",
  "waylode_term_frame_wasm",
  "waylode_term_wasm_size",
];

function sampleBrowserRows() {
  const evenFrames = Array.from({ length: 120 }, () => 8.33);
  const movedPx = [0, 0, 12, 24, 36, 48, 60, 72];
  const steps = [0, 0, 12, 12, 12, 12, 12, 12];
  const trialFrames = Array.from({ length: 8 }, () => 16.0);
  const rows: any[] = [
    { kind: "control", round: 0, frameMs: evenFrames },
    { kind: "control", round: 1, frameMs: evenFrames },
  ];
  for (const round of [0, 1, 2]) {
    for (const stream of [false, true]) {
      rows.push({ kind: "typing", renderer: "webgl", round, stream, delayMs: [12, 14, 18] });
      rows.push({ kind: "typing", renderer: "rust", round, stream, delayMs: [10, 12, 15] });
      for (const input of ["wheel", "pixel"]) {
        rows.push({ kind: "trial", renderer: "webgl", round, stream, input, frameMs: trialFrames, steps, shownPx: movedPx });
        rows.push({ kind: "trial", renderer: "rust", round, stream, input, frameMs: trialFrames, steps, shownPx: movedPx });
      }
    }
  }
  return rows;
}

describe("manifest discovery for headless terminal and transcript benchmarks", () => {
  it("discovers transcript_write_cost and all crates/waylode-term headless benchmarks via CLI --json", () => {
    const stdout = execFileSync(
      process.execPath,
      [path.join(REPO_ROOT, "scripts", "bench-manifest.mjs"), "--group", "all", "--platform", "all", "--json"],
      { encoding: "utf8" },
    );
    const entries = JSON.parse(stdout) as Array<{ name: string; group: string; runner: string }>;
    const names = new Set(entries.map((e) => e.name));
    for (const expected of EXPECTED_TERMINAL_BENCHES) {
      expect(names.has(expected), `bench-manifest.mjs must discover ${expected}`).toBe(true);
    }

    const terminalGroup = discoverBenches({ group: "terminal", platform: "all" }).map((e) => e.name).sort();
    expect(terminalGroup).toEqual(TERMINAL_HEADLESS_BENCHES.map((b) => b.name).sort());
  });
});

describe("schema-v1 headless terminal reports and WASM size gate", () => {
  const meta = {
    os: "linux",
    arch: "x86_64",
    cpu_count: 4,
    runner_class: "linux-x86_64",
    commit: "deadbeef",
  };

  it("validates VT, native frame_bench, WASM frame_bench, and WASM size reports under bench-compare.mjs", () => {
    const vt = buildVtReport(
      {
        rounds: 3,
        corpora: [
          {
            path: "/tmp/log_lines.vt",
            bytes: 1048576,
            n: 3,
            min_ns: 4_500_000,
            p50_ns: 4_700_000,
            p95_ns: 5_000_000,
            max_ns: 5_000_000,
            spread_ns: 500_000,
            mib_per_s: 220,
            history_bytes_per_row: 59,
            noise_floor_ns: 12_000,
          },
        ],
      },
      { smoke: true, meta },
    );
    const frameNative = buildFrameReport(
      "waylode_term_frame_native",
      {
        runtime: "native",
        rounds: 41,
        allocations: 0,
        arms: [{ content: "Log", case: "FullRepaint", min_ns: 280_000, median_ns: 285_000, rows_per_frame: 61 }],
      },
      { smoke: true, meta },
    );
    const frameWasm = buildFrameReport(
      "waylode_term_frame_wasm",
      {
        runtime: "node 22",
        rounds: 11,
        allocations: 0,
        arms: [{ content: "Log", case: "FullRepaint", min_ns: 400_000, median_ns: 405_000, rows_per_frame: 61 }],
      },
      { smoke: true, meta },
    );
    const wasmSize = buildWasmSizeReport({
      diskBytes: 318_384,
      staleMessage: null,
      smoke: true,
      meta,
    });

    for (const rep of [vt, frameNative, frameWasm, wasmSize]) {
      expect(() => validateReport(rep, rep.bench)).not.toThrow();
    }

    const baseline = buildBaseline({
      waylode_term_vt: vt,
      waylode_term_frame_native: frameNative,
      waylode_term_frame_wasm: frameWasm,
      waylode_term_wasm_size: wasmSize,
    });

    // Clean run passes with --strict-new and --disk-ratio 1.25.
    const pass = compareSchema1(
      baseline,
      {
        waylode_term_vt: vt,
        waylode_term_frame_native: frameNative,
        waylode_term_frame_wasm: frameWasm,
        waylode_term_wasm_size: wasmSize,
      },
      { strictNew: true, diskRatio: 1.25 },
    );
    expect(pass.code).toBe(0);

    // Bloated waylode_term.wasm (>1.25x of 318,384 bytes) fails the disk_bytes gate.
    const bloated = buildWasmSizeReport({
      diskBytes: 420_000,
      staleMessage: null,
      smoke: true,
      meta,
    });
    const fail = compareSchema1(
      baseline,
      {
        waylode_term_vt: vt,
        waylode_term_frame_native: frameNative,
        waylode_term_frame_wasm: frameWasm,
        waylode_term_wasm_size: bloated,
      },
      { strictNew: true, diskRatio: 1.25 },
    );
    expect(fail.code).toBe(1);
    expect(fail.failures.join("\n")).toMatch(/waylode_term_wasm_size.*disk_bytes/);
  });

  it("commits the 318,384-byte waylode_term.wasm baseline across Tier 1 and Tier 2 baselines", () => {
    expect(statSync(WASM_PATH).size).toBe(318_384);
    for (const file of ["linux-x86_64.json", "macos-latest.json", "dedicated-macos-aarch64.json"]) {
      const fullPath = path.join(REPO_ROOT, "src-tauri", "benches", "baselines", file);
      const baseline = JSON.parse(readFileSync(fullPath, "utf8"));
      for (const expected of EXPECTED_TERMINAL_BENCHES) {
        expect(baseline.benches[expected], `${file} missing ${expected}`).toBeDefined();
      }
      expect(baseline.benches.waylode_term_wasm_size.rows["waylode_term.wasm"].metrics.disk_bytes).toBe(318_384);
    }
  });
});

describe("terminal-engines-bench.mjs JSON output, noise floor, and Tier 2 parity gate", () => {
  it("parses --json arguments and produces structured JSON with medians, spread, and control-frame noise floor", () => {
    expect(parseEngineArgs(["both", "5", "--json", "/tmp/out.json"])).toEqual({
      which: "both",
      rounds: 5,
      jsonPath: "/tmp/out.json",
    });
    expect(parseEngineArgs(["chrome", "3", "--json=/tmp/chrome.json"])).toEqual({
      which: "chrome",
      rounds: 3,
      jsonPath: "/tmp/chrome.json",
    });
    expect(() => parseEngineArgs(["both", "5", "--json"])).toThrow(/--json requires a file path/);

    const rows = sampleBrowserRows();
    const nf = controlFrameNoiseFloor(rows);
    expect(nf).toEqual({ frames: 240, usual_ms: 8.33, late_frames: 0, late_ratio: 0 });

    const table = compareEngines(rows);
    const report = buildJsonReport({
      rounds: 3,
      load1Before: 0.4,
      load1After: 0.5,
      cpuModel: "Apple M4 Max",
      cpuCount: 16,
      runnerClass: "dedicated-macos-aarch64",
      osName: "macos",
      archName: "aarch64",
      tables: [
        { engine: "webkit", table, noiseFloor: nf! },
        { engine: "chrome", table, noiseFloor: nf! },
      ],
    });

    expect(() => validateParityReport(report, "test-report")).not.toThrow();
    for (const engine of ["webkit", "chrome"] as const) {
      const names = report.engines[engine].rows.map((r: any) => r.name);
      expect(names.some((n: string) => n.startsWith("echo "))).toBe(true);
      expect(names.some((n: string) => n.startsWith("still, "))).toBe(true);
      expect(names.some((n: string) => n.startsWith("page, "))).toBe(true);
      expect(names.some((n: string) => n.startsWith("jerk, "))).toBe(true);
    }

    const baseline = buildParityBaseline(report);
    expect(compareParity(baseline, report).code).toBe(0);

    // Regression against committed RustTerminal baseline fails.
    const regressed = structuredClone(report);
    const echoRow = regressed.engines.chrome.rows.find((r: any) => r.name === "echo median, quiet");
    echoRow.rust = 30;
    const regVerdict = compareParity(baseline, regressed);
    expect(regVerdict.code).toBe(1);
    expect(regVerdict.failures.join("\n")).toMatch(/chrome \/ echo median, quiet.*regressed/);

    // Loss of parity against xterm.js fails even if RustTerminal did not exceed baseline ratio.
    const lostParity = structuredClone(report);
    const stillRow = lostParity.engines.webkit.rows.find((r: any) => r.name === "still, wheel, quiet");
    stillRow.xterm = 8;
    stillRow.rust = 16;
    stillRow.change = 8;
    const parityVerdict = compareParity(baseline, lostParity);
    expect(parityVerdict.code).toBe(1);
    expect(parityVerdict.failures.join("\n")).toMatch(/webkit \/ still, wheel, quiet.*lost parity with xterm\.js/);

    // High control-frame late ratio fails the gate.
    const noisy = structuredClone(report);
    noisy.engines.chrome.noise_floor.late_frames = 20;
    noisy.engines.chrome.noise_floor.late_ratio = 20 / 240;
    const noisyVerdict = compareParity(baseline, noisy);
    expect(noisyVerdict.code).toBe(1);
    expect(noisyVerdict.failures.join("\n")).toMatch(/control-frame late ratio/);
  });

  it("has no browser parity baseline until a run records one, and refuses a filled-in one", () => {
    const workflow = readFileSync(WORKFLOW_PATH, "utf8");
    // Without the file the gate has to fail, not pass.
    expect(workflow).toMatch(/Missing browser parity baseline[^\n]*\n\s+exit 1/);
    if (!existsSync(PARITY_BASELINE_PATH)) return;
    const baseline = JSON.parse(readFileSync(PARITY_BASELINE_PATH, "utf8"));
    expect(baseline.schema).toBe(1);
    expect(baseline.runner_class).toBe("dedicated-macos-aarch64");
    for (const engine of ["webkit", "chrome"]) {
      const rowNames = Object.keys(baseline.engines[engine].rows);
      expect(rowNames.some((n) => n.startsWith("echo "))).toBe(true);
      expect(rowNames.some((n) => n.startsWith("still, "))).toBe(true);
      expect(rowNames.some((n) => n.startsWith("page, "))).toBe(true);
      expect(rowNames.some((n) => n.startsWith("jerk, "))).toBe(true);
    }
    // Two browsers never measure the same to the last digit.
    expect(baseline.engines.webkit.rows).not.toEqual(baseline.engines.chrome.rows);
  });

  it("never copies one runner's terminal timings into another runner's baseline", () => {
    const read = (file: string) =>
      JSON.parse(readFileSync(path.join(REPO_ROOT, "src-tauri", "benches", "baselines", file), "utf8"));
    const linux = read("linux-x86_64.json");
    const dedicated = read("dedicated-macos-aarch64.json");
    for (const bench of EXPECTED_TERMINAL_BENCHES) {
      for (const [name, row] of Object.entries<any>(dedicated.benches[bench].rows)) {
        if (row.min_ns <= 1) {
          expect(row.time_gated, `${bench} / ${name}`).toBe(false);
          continue;
        }
        expect(row.min_ns, `${bench} / ${name}`).not.toBe(linux.benches[bench].rows[name].min_ns);
      }
    }
  });
});

describe("benches.yml Tier 1 headless and Tier 2 browser parity workflow contract", () => {
  const workflow = readFileSync(WORKFLOW_PATH, "utf8");
  const tier2Start = workflow.indexOf("benches-dedicated-macos:");
  const tier1 = workflow.slice(0, tier2Start);
  const tier2 = workflow.slice(tier2Start);

  it("runs waylode-term headless benchmarks in both Tier 1 and Tier 2 with disk-ratio gating", () => {
    expect(tier1).toContain("node scripts/bench-waylode-term.mjs --smoke");
    expect(tier1).toMatch(/node scripts\/bench-compare\.mjs[^\n]*--disk-ratio [0-9.]+[^\n]*--strict-new/);
    expect(tier2).toContain("node scripts/bench-waylode-term.mjs --out-dir");
  });

  it("runs terminal-engines-bench.mjs ONLY on Tier 2 with bounded retry on exit 2 and baseline comparison", () => {
    expect(tier1).not.toContain("terminal-engines-bench.mjs");
    expect(tier1).not.toContain("terminal-engines-compare.mjs");
    expect(tier1).not.toContain("terminal-motion-bench.swift");
    expect(tier2).not.toContain("terminal-motion-bench.swift");

    expect(tier2).toContain("node scripts/terminal-engines-bench.mjs both 5 --json \"$report\"");
    expect(tier2).toContain("report=\"$WAYLODE_DEDICATED_REPORTS_DIR/terminal_engines_parity.json\"");
    expect(tier2).toMatch(/if \[\[ "\$status" -eq 2 \]\]; then/);
    expect(tier2).toMatch(/exit "\$status"/);
    expect(tier2).toContain("node scripts/terminal-engines-compare.mjs --report \"$report\" --baseline \"$baseline\"");
  });
});
