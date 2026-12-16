import { EventEmitter } from "node:events";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { describe, expect, it } from "vitest";
import { createFrameProbe, handleFrameProbeCommand } from "../src/lib/diagnostics/frameProbe";
import {
  ARMS,
  chunkBuffer,
  countDsrReplies,
  formatMarkdownReport,
  frame,
  MIN_RUNS,
  MODES,
  parseArgs,
  parseClock,
  parseFrameReplies,
  parseLinuxCpu,
  parseProcStat,
  parseProcStatusMemory,
  parsePsRssKib,
  parseTargetPids,
  parseThreads,
  percentile,
  runReplay,
  SPREAD_METRICS,
  spreadStats,
  sumCpuSnapshots,
  sumFootprints,
  validateMeasureArgs,
  verdict,
  writeReport,
} from "./tui-redraw-bench.mjs";

// Shaped from a real `ps -M -p <pid>` of a WebContent process on 2026-10-14:
// only the first row carries USER and COMMAND, and the thread rows end in a
// space where the command would be.
const PS_M = [
  "USER      PID   TT   %CPU STAT PRI     STIME     UTIME COMMAND",
  "me      18093   ??    0.0 S    20T   0:00.75   0:05.89 /System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.WebContent.xpc/Contents/MacOS/com.apple.WebKit.WebContent",
  "        18093         0.0 S    20T   0:00.02   0:00.09 ",
  "        18093         0.0 S    20T   1:02:03.50   0:00.00",
].join("\n");

describe("tui-redraw bench: sampling", () => {
  it("reads ps CPU times with minutes and with hours", () => {
    expect(parseClock("0:05.89")).toBeCloseTo(5.89);
    expect(parseClock("12:00.50")).toBeCloseTo(720.5);
    expect(parseClock("1:02:03.50")).toBeCloseTo(3723.5);
    expect(parseClock("5.89")).toBeNaN();
    expect(parseClock("")).toBeNaN();
  });

  it("takes the first thread as the main thread and sums every thread for the process", () => {
    const parsed = parseThreads(PS_M);
    expect(parsed?.threads).toBe(3);
    expect(parsed?.main).toBeCloseTo(0.75 + 5.89);
    expect(parsed?.total).toBeCloseTo(0.75 + 5.89 + 0.02 + 0.09 + 3723.5);
  });

  it("reports nothing rather than zero for a process ps did not list", () => {
    expect(parseThreads("USER      PID   TT   %CPU STAT PRI     STIME     UTIME COMMAND\n")).toBeNull();
  });

  it("counts cursor-position replies, including several in one chunk", () => {
    expect(countDsrReplies("\u001b[12;1R")).toBe(1);
    expect(countDsrReplies("x\u001b[1;80R\u001b[24;1Ry")).toBe(2);
    expect(countDsrReplies("\u001b[6n")).toBe(0);
  });

  it("reads the answer the terminal's own frame probe writes, among other replies", () => {
    // Produced by the module TerminalSession runs, so a change to the OSC
    // number or the reply's shape on either side fails here.
    let pending: ((time: number) => void) | null = null;
    const probe = createFrameProbe({ raf: (callback) => { pending = callback; return 1; }, cancel: () => { pending = null; } });
    handleFrameProbeCommand(probe, "frames-start;period=16.67");
    for (const time of [0, 16.67, 33.34, 66.68]) { const run = pending as ((time: number) => void) | null; pending = null; run?.(time); }
    const reply = handleFrameProbeCommand(probe, "frames-stop") ?? "";
    const empty = handleFrameProbeCommand(createFrameProbe({ raf: () => 1, cancel: () => {} }), "frames-stop") ?? "";
    const replies = parseFrameReplies(`\u001b[3;1R${reply}\u001b[4;1R${empty}`);
    expect(replies).toEqual([
      { n: 3, dropped: 1, fraction: 0.3333, period: 16.67, p50: 16.67, p95: 33.34, ms: 67 },
      { n: 0 },
    ]);
    expect(parseFrameReplies("\u001b]7700;frames;n=3")).toEqual([]);
  });

  it("repaints every row of the screen in place, without scrolling it", () => {
    const text = frame(3, 20, 5);
    for (let row = 1; row <= 5; row += 1) expect(text).toContain(`\u001b[${row};1H`);
    expect(text).not.toContain("\n");
    // Successive frames differ, so no renderer can skip a frame as unchanged.
    expect(frame(4, 20, 5)).not.toBe(text);
  });
});

type Run = { mode: string; arm: string; transparency: boolean; main_thread_cpu_s: number; wall_s: number;
  dsr_n: number; dsr_p95_ms: number | null; dsr_lost: number; mb_per_s?: number; dropped_frame_fraction?: number; at: string };

/** N interleaved runs of every mode and arm, with the figures given per arm. */
function runs(figures: Record<string, Partial<Run>>, n = MIN_RUNS): Run[] {
  const out: Run[] = [];
  let clock = 0;
  for (let i = 0; i < n; i += 1) {
    for (const mode of ["redraw", "flood", "idle"]) {
      for (const arm of i % 2 ? ["webgl", "dom"] : ["dom", "webgl"]) {
        out.push({
          mode, arm, transparency: true, wall_s: mode === "idle" ? 60 : 30, dsr_n: mode === "idle" ? 0 : 100,
          dsr_p95_ms: mode === "idle" ? null : 20, dsr_lost: 0, main_thread_cpu_s: 10, mb_per_s: 50,
          dropped_frame_fraction: 0.01, at: new Date(Date.UTC(2026, 9, 14, 0, 0, clock++)).toISOString(),
          ...figures[`${mode}/${arm}`],
        });
      }
    }
  }
  return out;
}

describe("tui-redraw bench: the win rule", () => {
  const winning = { "redraw/dom": { main_thread_cpu_s: 12 }, "redraw/webgl": { main_thread_cpu_s: 5 }, "idle/dom": { main_thread_cpu_s: 0.6 }, "idle/webgl": { main_thread_cpu_s: 0.9 } };

  it("ships when main-thread CPU halves and nothing else is worse", () => {
    const result = verdict(runs(winning));
    expect(result).toMatchObject({ decided: true, ships: true, reasons: [] });
  });

  it("does not ship at less than 2x", () => {
    const result = verdict(runs({ ...winning, "redraw/webgl": { main_thread_cpu_s: 6.5 } }));
    expect(result.ships).toBe(false);
    expect(result.reasons.join()).toContain("not 2x lower");
  });

  it("does not ship when any guard metric is worse", () => {
    expect(verdict(runs({ ...winning, "redraw/webgl": { main_thread_cpu_s: 5, dsr_p95_ms: 21 } })).reasons.join()).toContain("echo p95");
    expect(verdict(runs({ ...winning, "redraw/webgl": { main_thread_cpu_s: 5, dropped_frame_fraction: 0.02 } })).reasons.join()).toContain("dropped-frame");
    expect(verdict(runs({ ...winning, "flood/webgl": { mb_per_s: 49 } })).reasons.join()).toContain("flood");
    // 1 pp of a core over 60 s is 0.6 CPU-s; 1.3 s more is over it.
    expect(verdict(runs({ ...winning, "idle/webgl": { main_thread_cpu_s: 1.9 } })).reasons.join()).toContain("idle");
  });

  it("is undecided, never a pass, without the dropped-frame fraction", () => {
    const records = runs(winning).map(({ dropped_frame_fraction: _, ...rest }) => rest);
    const result = verdict(records);
    expect(result.decided).toBe(false);
    expect(result.ships).toBeNull();
    expect(result.reasons.join()).toContain("dropped-frame fraction not measured");
  });

  it("is undecided with fewer than N runs, mixed transparency, lost replies or no interleaving", () => {
    expect(verdict(runs(winning, MIN_RUNS - 1)).reasons.join()).toContain(`need ${MIN_RUNS}`);
    const mixed = runs(winning);
    mixed[0].transparency = false;
    expect(verdict(mixed).reasons.join()).toContain("different allowTransparency");
    const lost = runs(winning);
    lost[0].dsr_lost = 1;
    expect(verdict(lost).decided).toBe(false);
    const blocked = runs(winning).sort((a, b) => a.arm.localeCompare(b.arm)).map((run, i) => ({ ...run, at: new Date(Date.UTC(2026, 9, 14, 0, 0, i)).toISOString() }));
    expect(verdict(blocked).reasons.join()).toContain("not interleaved");
  });
});

describe("tui-redraw bench: GPUI arm & multi-PID validation", () => {
  it("includes gpui in ARMS and replay in MODES", () => {
    expect(ARMS).toEqual(["dom", "webgl", "gpui"]);
    expect(MODES).toContain("replay");
  });

  it("allows --transparency to be omitted for gpui but still requires it for dom and webgl", () => {
    const gpui = validateMeasureArgs(parseArgs([
      "--mode", "redraw", "--arm", "gpui", "--target-pid", "4242", "--out", "/tmp/out.jsonl",
    ]));
    expect(gpui).toMatchObject({ mode: "redraw", arm: "gpui", transparency: null, pids: [4242] });

    const gpuiExplicit = validateMeasureArgs(parseArgs([
      "--mode", "redraw", "--arm", "gpui", "--transparency", "false", "--target-pid", "4242", "--out", "/tmp/out.jsonl",
    ]));
    expect(gpuiExplicit.transparency).toBe(false);

    expect(() => validateMeasureArgs(parseArgs([
      "--mode", "redraw", "--arm", "webgl", "--target-pid", "4242", "--out", "/tmp/out.jsonl",
    ]))).toThrow(/--transparency/);

    expect(() => validateMeasureArgs(parseArgs([
      "--mode", "redraw", "--arm", "dom", "--target-pid", "4242", "--out", "/tmp/out.jsonl",
    ]))).toThrow(/--transparency/);
  });

  it("parses comma-separated --target-pid and preserves --webcontent-pid alias", () => {
    expect(parseTargetPids("101, 202,303,202")).toEqual([101, 202, 303]);
    expect(() => parseTargetPids("")).toThrow();
    expect(() => parseTargetPids("1")).toThrow();
    expect(() => parseTargetPids("100,abc")).toThrow();

    const viaTarget = validateMeasureArgs(parseArgs([
      "--mode", "redraw", "--arm", "webgl", "--transparency", "true",
      "--target-pid", "101,202,303", "--out", "/tmp/out.jsonl",
    ]));
    expect(viaTarget.pids).toEqual([101, 202, 303]);

    const viaAlias = validateMeasureArgs(parseArgs([
      "--mode", "redraw", "--arm", "webgl", "--transparency", "true",
      "--webcontent-pid", "555", "--out", "/tmp/out.jsonl",
    ]));
    expect(viaAlias.pids).toEqual([555]);

    expect(() => validateMeasureArgs(parseArgs([
      "--mode", "redraw", "--arm", "webgl", "--transparency", "true",
      "--target-pid", "101", "--webcontent-pid", "202", "--out", "/tmp/out.jsonl",
    ]))).toThrow(/conflicting PIDs/);
  });

  it("requires --transcript for --mode replay", () => {
    expect(() => validateMeasureArgs(parseArgs([
      "--mode", "replay", "--arm", "gpui", "--target-pid", "4242", "--out", "/tmp/out.jsonl",
    ]))).toThrow(/--transcript/);

    const valid = validateMeasureArgs(parseArgs([
      "--mode", "replay", "--arm", "gpui", "--transcript", "/tmp/session.log",
      "--target-pid", "4242", "--out", "/tmp/out.jsonl", "--chunk-bytes", "2048",
    ]));
    expect(valid).toMatchObject({ mode: "replay", transcript: "/tmp/session.log", chunkBytes: 2048 });
  });

  it("sums CPU snapshots across multiple target PIDs", () => {
    const summed = sumCpuSnapshots([
      { main: 1.5, total: 2.0, threads: 4 },
      { main: 3.25, total: 5.5, threads: 8 },
      { main: 0.75, total: 1.0, threads: 2 },
    ]);
    expect(summed).toEqual({ main: 5.5, total: 8.5, threads: 14 });
    expect(sumCpuSnapshots([])).toBeNull();
  });
});

describe("tui-redraw bench: cross-platform Linux /proc and macOS footprint parsers", () => {
  it("parses Linux /proc/<pid>/stat including spaces and parentheses in comm", () => {
    // Fields after ') ': state(0) ppid(1) pgrp(2) sess(3) tty(4) tpgid(5) flags(6)
    // minflt(7) cminflt(8) majflt(9) cmajflt(10) utime(11) stime(12)
    const line = "12345 (Web Content (GPU)) S 1 12345 12345 0 -1 4194304 100 0 0 0 250 50 0 0 20 0 4 0 1000";
    const parsed = parseProcStat(line, 100);
    expect(parsed).toEqual({ pid: 12345, utimeTicks: 250, stimeTicks: 50, cpuSeconds: 3.0 });
    expect(parseProcStat("invalid line")).toBeNull();
    expect(parseProcStat("12345 (short) S 1 2")).toBeNull();
  });

  it("combines Linux /proc/<pid>/task/*/stat with tid === pid as main thread", () => {
    const procStat = "500 (waylode-gpui) S 1 500 500 0 -1 0 0 0 0 0 400 100 0 0 20 0 3 0 100";
    const taskStats = [
      "501 (worker-1) S 1 500 500 0 -1 0 0 0 0 0 80 20 0 0 20 0 3 0 100",
      "500 (waylode-gpui) S 1 500 500 0 -1 0 0 0 0 0 250 50 0 0 20 0 3 0 100",
      "502 (worker-2) S 1 500 500 0 -1 0 0 0 0 0 70 30 0 0 20 0 3 0 100",
    ];
    const cpu = parseLinuxCpu(500, procStat, taskStats, 100);
    expect(cpu).toEqual({ main: 3.0, total: 5.0, threads: 3 });

    const fallback = parseLinuxCpu(500, procStat, [], 100);
    expect(fallback).toEqual({ main: 5.0, total: 5.0, threads: 1 });
    expect(parseLinuxCpu(500, null, [], 100)).toBeNull();
  });

  it("parses macOS ps -o rss= and Linux /proc/<pid>/status VmRSS/VmHWM", () => {
    expect(parsePsRssKib("  102400 \n  51200\n")).toBe(153600);
    expect(parsePsRssKib("   \n")).toBeNull();

    const status = [
      "Name:\twaylode",
      "State:\tS (sleeping)",
      "VmPeak:\t 912340 kB",
      "VmHWM:\t 245760 kB",
      "VmRSS:\t 196608 kB",
    ].join("\n");
    expect(parseProcStatusMemory(status)).toEqual({ rssKib: 196608, hwmKib: 245760 });
    expect(parseProcStatusMemory("Name:\tkernel\n")).toEqual({ rssKib: null, hwmKib: null });
  });

  it("sums macOS footprint -v reports across multiple PIDs and fails closed when absent", () => {
    const tauriReport = "Auxiliary data:\n    phys_footprint: 100 MB\n    phys_footprint_peak: 150 MB\n";
    const webContentReport = "Auxiliary data:\n    phys_footprint: 256 MB\n    phys_footprint_peak: 512 MB\n";
    const summed = sumFootprints([tauriReport, webContentReport]);
    expect(summed.physFootprintMib).toBeCloseTo(356, 5);
    expect(summed.physFootprintPeakMib).toBeCloseTo(662, 5);

    const missingPeak = "Auxiliary data:\n    phys_footprint: 100 MB\n";
    const partial = sumFootprints([tauriReport, missingPeak]);
    expect(partial.physFootprintMib).toBeCloseTo(200, 5);
    expect(partial.physFootprintPeakMib).toBeNull();

    expect(sumFootprints([])).toEqual({ physFootprintMib: null, physFootprintPeakMib: null });
  });
});

describe("tui-redraw bench: spread statistics", () => {
  it("computes n, min, p25, median, p75, iqr, p95, and max accurately", () => {
    const stats = spreadStats([70, 10, 50, 30, 60, 20, 40]);
    expect(stats.n).toBe(7);
    expect(stats.min).toBe(10);
    expect(stats.p25).toBeCloseTo(25, 6);
    expect(stats.median).toBeCloseTo(40, 6);
    expect(stats.p75).toBeCloseTo(55, 6);
    expect(stats.iqr).toBeCloseTo(30, 6);
    expect(stats.p95).toBeCloseTo(67, 6);
    expect(stats.max).toBe(70);

    const even = spreadStats([10, 20, 30, 40]);
    expect(even.median).toBeCloseTo(25, 6);
    expect(even.p25).toBeCloseTo(17.5, 6);
    expect(even.p75).toBeCloseTo(32.5, 6);
    expect(even.iqr).toBeCloseTo(15, 6);

    const single = spreadStats([42]);
    expect(single).toEqual({ n: 1, min: 42, p25: 42, median: 42, p75: 42, iqr: 0, p95: 42, max: 42 });

    expect(spreadStats([null, undefined, Number.NaN])).toEqual({
      n: 0, min: null, p25: null, median: null, p75: null, iqr: null, p95: null, max: null,
    });
    expect(percentile([], 0.5)).toBeNull();
  });
});

describe("tui-redraw bench: transcript replay mode", () => {
  it("chunks transcript buffers without dropping bytes", () => {
    const buf = Buffer.from("abcdefghij");
    const chunks = chunkBuffer(buf, 4);
    expect(chunks.map((c) => c.toString())).toEqual(["abcd", "efgh", "ij"]);
    expect(() => chunkBuffer(buf, 0)).toThrow();
  });

  it("replays transcript bytes with interleaved DSR and OSC 7700 frame-probe markers", async () => {
    const stdin = new EventEmitter();
    const written: string[] = [];
    let pendingRaf: ((time: number) => void) | null = null;
    const probe = createFrameProbe({
      raf: (cb) => { pendingRaf = cb; return 1; },
      cancel: () => { pendingRaf = null; },
    });
    let frameTime = 0;

    const stdout = {
      write(chunk: string | Uint8Array) {
        const text = typeof chunk === "string" ? chunk : Buffer.from(chunk).toString("latin1");
        written.push(text);
        if (text.includes("\u001b[6n")) {
          queueMicrotask(() => stdin.emit("data", Buffer.from("\u001b[1;1R")));
        }
        const oscMatch = /\u001b\]7700;([^\u0007]+)\u0007/.exec(text);
        if (oscMatch) {
          const reply = handleFrameProbeCommand(probe, oscMatch[1]);
          if (oscMatch[1].startsWith("frames-start")) {
            for (const step of [0, 16.67, 33.34, 50.01]) {
              frameTime = step;
              const cb = pendingRaf as ((time: number) => void) | null;
              pendingRaf = null;
              cb?.(frameTime);
            }
          }
          if (reply) {
            queueMicrotask(() => stdin.emit("data", Buffer.from(reply)));
          }
        }
        return true;
      },
      once(_event: "drain", listener: () => void) {
        queueMicrotask(listener);
      },
    };

    const transcript = Buffer.from("\u001b[32mclaude>\u001b[0m running tests...\r\n".repeat(40));
    const result = await runReplay(transcript, stdin, stdout, 16.67, {
      chunkBytes: 128,
      dsrIntervalMs: 5,
      dsrDrainMs: 500,
      frameReplyMs: 500,
    });

    expect(result.bytes).toBe(transcript.length);
    expect(result.chunks_written).toBe(Math.ceil(transcript.length / 128));
    expect(result.dsr_lost).toBe(0);
    expect((result.dsr ?? []).length).toBeGreaterThanOrEqual(1);
    expect(result.dropped_frame_fraction).toBe(0);
    expect(result.frame_p95_ms).toBeCloseTo(16.67, 2);
    expect(written.some((chunk) => chunk.includes("\u001b]7700;frames-start;period=16.67\u0007"))).toBe(true);
    expect(written.some((chunk) => chunk.includes("\u001b]7700;frames-stop\u0007"))).toBe(true);
  });
});

type Stage1Run = Run & {
  platform?: string;
  frame_p95_ms?: number;
  rss_mib_peak?: number | null;
  phys_footprint_mib_peak?: number | null;
};

/** N interleaved runs for any baseline vs candidate arm pair with full Stage 1 metrics. */
function stage1Runs(
  baselineArm: string,
  candidateArm: string,
  overrides: Record<string, Partial<Stage1Run>> = {},
  n = MIN_RUNS,
): Stage1Run[] {
  const out: Stage1Run[] = [];
  let clock = 0;
  for (let i = 0; i < n; i += 1) {
    for (const mode of ["redraw", "flood", "idle"]) {
      for (const arm of i % 2 ? [candidateArm, baselineArm] : [baselineArm, candidateArm]) {
        const isGpui = arm === "gpui";
        out.push({
          mode,
          arm,
          transparency: isGpui ? true : true,
          platform: "linux",
          wall_s: mode === "idle" ? 60 : 30,
          dsr_n: mode === "idle" ? 0 : 100,
          dsr_p95_ms: mode === "idle" ? null : (isGpui ? 8 : 20),
          dsr_lost: 0,
          main_thread_cpu_s: mode === "idle" ? (isGpui ? 0.4 : 0.6) : (isGpui ? 4 : 12),
          mb_per_s: isGpui ? 80 : 50,
          dropped_frame_fraction: isGpui ? 0.002 : 0.01,
          frame_p95_ms: isGpui ? 16.5 : 22.0,
          rss_mib_peak: isGpui ? 140 : 420,
          phys_footprint_mib_peak: null,
          at: new Date(Date.UTC(2026, 11, 15, 0, 0, clock++)).toISOString(),
          ...overrides[`${mode}/${arm}`],
        });
      }
    }
  }
  // GPUI runs omit transparency (null) in production.
  for (const row of out) {
    if (row.arm === "gpui") {
      (row as { transparency: boolean | null }).transparency = null;
    }
  }
  return out;
}

describe("tui-redraw bench: Stage 1 pairwise verdicts & report writer", () => {
  it("passes webgl vs gpui with full spread stats for all 8 metrics", () => {
    const records = stage1Runs("webgl", "gpui");
    const result = verdict(records, { baselineArm: "webgl", candidateArm: "gpui" });
    expect(result.decided).toBe(true);
    expect(result.ships).toBe(true);
    expect(result.reasons).toEqual([]);
    expect(result.baseline_arm).toBe("webgl");
    expect(result.candidate_arm).toBe("gpui");
    for (const metric of SPREAD_METRICS) {
      expect(result.spread[metric]).toBeDefined();
      expect(result.spread[metric].webgl).toBeDefined();
      expect(result.spread[metric].gpui).toBeDefined();
    }
    expect(result.spread.frame_p95_ms.gpui.median).toBeCloseTo(16.5);
    expect(result.spread.rss_mib_peak.webgl.median).toBeCloseTo(420);
    expect(result.spread.rss_mib_peak.gpui.median).toBeCloseTo(140);
    expect(result.notes.dsr).toContain("proxy");
    expect(result.notes.frame_probe).toContain("OSC 7700");
  });

  it("fails closed (decided: false) when a required Stage 1 metric or arm is missing", () => {
    // Missing candidate arm entirely
    const onlyWebgl = stage1Runs("webgl", "gpui").filter((r) => r.arm === "webgl");
    const missingArm = verdict(onlyWebgl, { baselineArm: "webgl", candidateArm: "gpui" });
    expect(missingArm.decided).toBe(false);
    expect(missingArm.ships).toBeNull();
    expect(missingArm.reasons.join()).toContain("redraw/gpui: 0 run(s), need 7");

    // Missing frame_p95_ms
    const noFrameP95 = stage1Runs("webgl", "gpui").map(({ frame_p95_ms: _, ...rest }) => rest);
    const missingFrame = verdict(noFrameP95, { baselineArm: "webgl", candidateArm: "gpui" });
    expect(missingFrame.decided).toBe(false);
    expect(missingFrame.reasons.join()).toContain("frame_p95_ms");

    // Missing rss_mib_peak
    const noRss = stage1Runs("webgl", "gpui").map(({ rss_mib_peak: _, ...rest }) => rest);
    const missingRss = verdict(noRss, { baselineArm: "webgl", candidateArm: "gpui" });
    expect(missingRss.decided).toBe(false);
    expect(missingRss.reasons.join()).toContain("rss_mib_peak");

    // macOS runs missing phys_footprint_mib_peak must fail closed
    const macMissingFootprint = stage1Runs("webgl", "gpui").map((r) => ({ ...r, platform: "darwin" }));
    const missingFootprint = verdict(macMissingFootprint, { baselineArm: "webgl", candidateArm: "gpui" });
    expect(missingFootprint.decided).toBe(false);
    expect(missingFootprint.reasons.join()).toContain("phys_footprint_mib_peak");
  });

  it("rejects Stage 1 candidate when frame_p95_ms or rss_mib_peak regresses", () => {
    const worseFrame = verdict(
      stage1Runs("webgl", "gpui", { "redraw/gpui": { frame_p95_ms: 28.0 } }),
      { baselineArm: "webgl", candidateArm: "gpui" },
    );
    expect(worseFrame.decided).toBe(true);
    expect(worseFrame.ships).toBe(false);
    expect(worseFrame.reasons.join()).toContain("frame p95");

    const worseRss = verdict(
      stage1Runs("webgl", "gpui", { "redraw/gpui": { rss_mib_peak: 500 } }),
      { baselineArm: "webgl", candidateArm: "gpui" },
    );
    expect(worseRss.decided).toBe(true);
    expect(worseRss.ships).toBe(false);
    expect(worseRss.reasons.join()).toContain("peak RSS");
  });

  it("writes structured JSON and Markdown reports with all spread columns", () => {
    const dir = mkdtempSync(join(tmpdir(), "tui-bench-report-"));
    try {
      const result = verdict(stage1Runs("webgl", "gpui"), { baselineArm: "webgl", candidateArm: "gpui" });
      const { jsonPath, mdPath } = writeReport(join(dir, "stage1-2026-12-15"), result, {
        generatedAt: "2026-12-15T19:00:00.000Z",
        source: "tmp/stage1.jsonl",
      });
      const json = JSON.parse(readFileSync(jsonPath, "utf8"));
      const md = readFileSync(mdPath, "utf8");
      expect(json.baseline_arm).toBe("webgl");
      expect(json.candidate_arm).toBe("gpui");
      expect(json.decided).toBe(true);
      expect(json.ships).toBe(true);
      expect(json.spread.rss_mib_peak.gpui.median).toBeCloseTo(140);
      expect(md).toContain("# Stage 1 Terminal Benchmark Report (webgl vs gpui)");
      expect(md).toContain("| Metric | Arm | n | min | p25 | median | p75 | IQR | p95 | max |");
      expect(md).toContain("`phys_footprint_mib_peak`");
      expect(md).toContain("OSC 7700");
      expect(md).toContain("proxy");
      expect(formatMarkdownReport(result)).toContain("PASS (ships)");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
