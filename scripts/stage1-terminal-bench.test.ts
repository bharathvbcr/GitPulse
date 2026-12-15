import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { createFrameProbe, handleFrameProbeCommand } from "../src/lib/diagnostics/frameProbe";
import {
  aggregateProcessTree,
  AUTOMATION_PREREQUISITES,
  buildAbbaSchedule,
  buildJsonReport,
  buildReplaySchedule,
  computeSpread,
  createInputLatencyTracker,
  decodePtydFrames,
  encodePtydFrame,
  evaluateStage1Gate,
  generateBurstPayload,
  GPUI_ARM,
  main,
  MIN_RUNS,
  parseGpuiTelemetry,
  parseOsc7700Replies,
  parseProcStatus,
  parseProcTaskStat,
  parseTranscript,
  PHASES,
  PTYD_MAX_PAYLOAD_BYTES,
  PTYD_PROTOCOL,
  renderMarkdownReport,
  sampleLinuxProcess,
  summarizeMemorySnapshots,
  validateInterleaving,
  writeReports,
  type Stage1RunRecord,
} from "./stage1-terminal-bench.mjs";

const FIXTURE_PATH = path.resolve(import.meta.dirname, "fixtures/stage1-agent-transcript.jsonl");

const SAMPLE_PS = [
  "  100     1 140000  4.2 /Applications/GitPulse.app/Contents/MacOS/gitpulse",
  "  101     1 420000 18.5 /System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.WebContent.xpc/Contents/MacOS/com.apple.WebKit.WebContent",
  "  102     1  95000  3.1 /System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.GPU.xpc/Contents/MacOS/com.apple.WebKit.GPU",
  "  200     1  72000  2.4 /tmp/stage1/waylode-gpui-terminal",
].join("\n");

const FP_TAURI = [
  "phys_footprint: 120 MB",
  "phys_footprint_peak: 150 MB",
].join("\n");

const FP_WEBCONTENT = [
  "phys_footprint: 380 MB",
  "phys_footprint_peak: 460 MB",
  "   220 MB   10 MB   15 MB   120 WebKit Malloc",
].join("\n");

const FP_GPU = [
  "phys_footprint: 90 MB",
  "phys_footprint_peak: 110 MB",
].join("\n");

const FP_GPUI = [
  "phys_footprint: 64 MB",
  "phys_footprint_peak: 80 MB",
].join("\n");

/** Builds a valid interleaved A B B A dataset across all 3 phases. */
function makeInterleavedRecords(
  overrides: Partial<Record<string, Partial<Stage1RunRecord>>> = {},
  rounds = MIN_RUNS,
  xtermArm: "xterm-webgl" | "xterm-dom" = "xterm-webgl",
): Stage1RunRecord[] {
  const slots = buildAbbaSchedule(xtermArm, GPUI_ARM, rounds);
  const records: Stage1RunRecord[] = [];
  let seq = 0;
  for (const slot of slots) {
    for (const phase of PHASES) {
      const isGpui = slot.arm === GPUI_ARM;
      const base: Stage1RunRecord = {
        at: new Date(Date.UTC(2026, 11, 14, 0, 0, seq)).toISOString(),
        sequence: seq++,
        round: slot.round,
        arm: slot.arm,
        phase,
        wall_s: phase === "idle_soak" ? 60 : 12,
        frame_p50_ms: isGpui ? 8.3 : 16.6,
        frame_p95_ms: isGpui ? 9.5 + (slot.round % 3) * 0.2 : 19.2 + (slot.round % 3) * 0.5,
        dropped_frame_fraction: isGpui ? 0.002 : 0.045,
        frame_period_ms: isGpui ? 8.33 : 16.67,
        frame_intervals: 720,
        input_latency_p50_ms: isGpui ? 6.2 : 14.5,
        input_latency_p95_ms: isGpui ? 9.8 + (slot.round % 2) * 0.4 : 24.0 + (slot.round % 2) * 1.1,
        input_latency_method: "paint_hook",
        input_latency_fallback: false,
        input_probes_n: 40,
        input_probes_lost: 0,
        rss_peak_bytes: isGpui ? 72 * 1024 * 1024 : 655 * 1024 * 1024,
        phys_footprint_peak_bytes: isGpui ? 80 * 1024 * 1024 : 720 * 1024 * 1024,
        process_breakdown: isGpui
          ? { gpui_app: { pid: 200, rss_peak_bytes: 72 * 1024 * 1024, phys_footprint_peak_bytes: 80 * 1024 * 1024 } }
          : {
              tauri_app: { pid: 100, rss_peak_bytes: 140 * 1024 * 1024, phys_footprint_peak_bytes: 150 * 1024 * 1024 },
              webcontent: { pid: 101, rss_peak_bytes: 420 * 1024 * 1024, phys_footprint_peak_bytes: 460 * 1024 * 1024 },
              gpu_helper: { pid: 102, rss_peak_bytes: 95 * 1024 * 1024, phys_footprint_peak_bytes: 110 * 1024 * 1024 },
            },
        idle_cpu_pct: isGpui ? 0.25 : 0.85,
        throughput_mb_per_s: isGpui ? 110 : 75,
        os: "darwin",
        ...overrides[`${phase}/${slot.arm}`],
      };
      records.push(base);
    }
  }
  return records;
}

describe("stage1-terminal-bench: waylode-ptyd wire framing", () => {
  it("encodes and decodes protocol-6 frames including partial buffers and multiple frames", () => {
    const f1 = encodePtydFrame({ id: 1, op: "hello", protocol: PTYD_PROTOCOL, build: "test" });
    const f2 = encodePtydFrame({ id: 2, op: "write", session: "s1" }, Buffer.from("echo hi\r\n"));
    const combined = Buffer.concat([f1, f2]);

    // Split in the middle of the second frame
    const partA = combined.subarray(0, f1.length + 6);
    const partB = combined.subarray(f1.length + 6);

    const first = decodePtydFrames(partA);
    expect(first.frames).toHaveLength(1);
    expect(first.frames[0].header).toEqual({ id: 1, op: "hello", protocol: PTYD_PROTOCOL, build: "test" });
    expect(first.frames[0].payload.length).toBe(0);
    expect(first.remainder.length).toBe(6);

    const second = decodePtydFrames(Buffer.concat([first.remainder, partB]));
    expect(second.frames).toHaveLength(1);
    expect(second.frames[0].header).toEqual({ id: 2, op: "write", session: "s1" });
    expect(second.frames[0].payload.toString("utf8")).toBe("echo hi\r\n");
    expect(second.remainder.length).toBe(0);
  });

  it("rejects frames exceeding waylode-ptyd payload bounds", () => {
    expect(() =>
      encodePtydFrame({ id: 1, op: "write", session: "s1" }, Buffer.alloc(PTYD_MAX_PAYLOAD_BYTES + 1)),
    ).toThrow(/exceeds bounds/);
  });
});

describe("stage1-terminal-bench: transcript parsing & deterministic replay scheduling", () => {
  it("parses the committed timed JSONL agent transcript fixture and schedules deterministically", () => {
    const raw = readFileSync(FIXTURE_PATH, "utf8");
    const parsed = parseTranscript(raw);
    expect(parsed.format).toBe("jsonl");
    expect(parsed.chunks.length).toBeGreaterThanOrEqual(8);
    expect(parsed.totalBytes).toBeGreaterThan(200);
    expect(parsed.gapMarkers).toBe(0);

    const sched1x = buildReplaySchedule(parsed.chunks, { speed: 1 });
    const sched2x = buildReplaySchedule(parsed.chunks, { speed: 2 });
    expect(sched1x.length).toBe(parsed.chunks.length);
    expect(sched1x[0].atMs).toBe(0);
    expect(sched2x[sched2x.length - 1].atMs).toBeCloseTo(sched1x[sched1x.length - 1].atMs / 2, 2);
  });

  it("parses raw waylode-ptyd .log transcripts, strips markers, and counts gap markers", () => {
    const rawLog = [
      "[gitpulse: transcript continues]\r\n",
      "hello agent\r\n",
      "[gitpulse: 4096 bytes of output were not recorded]\r\n",
      "finished step\r\n",
      "\r\n[gitpulse: transcript ends]\r\n",
    ].join("");
    const parsed = parseTranscript(rawLog, { defaultChunkBytes: 32, defaultChunkIntervalMs: 10 });
    expect(parsed.format).toBe("ptyd-log");
    expect(parsed.gapMarkers).toBe(1);
    expect(parsed.unrecordedBytes).toBe(4096);
    const reassembled = Buffer.concat(parsed.chunks.map((c) => c.data)).toString("utf8");
    expect(reassembled).not.toContain("[gitpulse: transcript continues]");
    expect(reassembled).not.toContain("[gitpulse: transcript ends]");
    expect(reassembled).toContain("hello agent");

    const schedule = buildReplaySchedule(parsed.chunks);
    expect(schedule[0].atMs).toBe(0);
    expect(schedule[1].atMs).toBe(10);
  });

  it("generates deterministic burst payloads", () => {
    const a = generateBurstPayload(0.25, 16 * 1024);
    const b = generateBurstPayload(0.25, 16 * 1024);
    expect(a.totalBytes).toBeGreaterThanOrEqual(0.25 * 1024 * 1024);
    expect(a.totalBytes).toBe(b.totalBytes);
    expect(a.chunks[0].equals(b.chunks[0])).toBe(true);
  });
});

describe("stage1-terminal-bench: interleaved A B B A scheduling", () => {
  it("produces strict A B B A ordering across MIN_RUNS rounds", () => {
    const schedule = buildAbbaSchedule("xterm-webgl", GPUI_ARM, MIN_RUNS);
    expect(schedule).toHaveLength(MIN_RUNS * 2);
    expect(schedule.slice(0, 6).map((s) => s.arm)).toEqual([
      "xterm-webgl",
      "gpui",
      "gpui",
      "xterm-webgl",
      "xterm-webgl",
      "gpui",
    ]);
  });

  it("accepts valid ABBA runs and rejects streaks > 2 or insufficient rounds", () => {
    const valid = makeInterleavedRecords();
    expect(validateInterleaving(valid, ["xterm-webgl", GPUI_ARM], MIN_RUNS)).toEqual([]);

    const tooFew = makeInterleavedRecords({}, MIN_RUNS - 1);
    expect(validateInterleaving(tooFew, ["xterm-webgl", GPUI_ARM], MIN_RUNS).join(";")).toContain(`need at least ${MIN_RUNS}`);

    // Group all xterm runs before all gpui runs to break interleaving
    const blocked = [...valid]
      .sort((a, b) => a.arm.localeCompare(b.arm))
      .map((r, idx) => ({ ...r, sequence: idx }));
    expect(validateInterleaving(blocked, ["xterm-webgl", GPUI_ARM], MIN_RUNS).join(";")).toContain("interleaving violated");
  });
});

describe("stage1-terminal-bench: input latency & unified frame-time diagnostics", () => {
  it("measures keystroke-to-paint latency with paint hooks without fallback flag", () => {
    const tracker = createInputLatencyTracker({ paintHookAvailable: true });
    const p1 = tracker.issueProbe(100);
    const p2 = tracker.issueProbe(200);
    expect(p1.token).toBeTruthy();
    expect(tracker.recordPaint(p1.token!, 108.5)).toBe(true);
    expect(tracker.recordPaint(p2.token!, 212.0)).toBe(true);
    const summary = tracker.summary();
    expect(summary.method).toBe("paint_hook");
    expect(summary.fallback).toBe(false);
    expect(summary.lost).toBe(0);
    expect(summary.p50Ms).toBeCloseTo(10.25, 2);
  });

  it("falls back to DSR round-trip latency and explicitly flags fallback when paint hooks are unavailable", () => {
    const tracker = createInputLatencyTracker({ paintHookAvailable: false });
    const p1 = tracker.issueProbe(1000);
    const p2 = tracker.issueProbe(1250);
    expect(p1.payload).toBe("\u001b[6n");
    expect(p2.token).toBeNull();
    expect(tracker.recordDsrChunk("\u001b[10;1R", 1015)).toBe(1);
    expect(tracker.recordDsrChunk("noise\u001b[10;2R", 1275)).toBe(1);
    const summary = tracker.summary();
    expect(summary.method).toBe("dsr_fallback");
    expect(summary.fallback).toBe(true);
    expect(summary.lost).toBe(0);
    expect(summary.p50Ms).toBeCloseTo(20, 2);
  });

  it("parses OSC 7700 replies produced by frameProbe.ts and GPUI telemetry pipe events", () => {
    let pending: ((time: number) => void) | null = null;
    const probe = createFrameProbe({
      raf: (cb) => {
        pending = cb;
        return 1;
      },
      cancel: () => {
        pending = null;
      },
    });
    handleFrameProbeCommand(probe, "frames-start;period=16.67");
    for (const ts of [0, 16.67, 33.34, 66.68]) {
      const fn = pending as ((time: number) => void) | null;
      pending = null;
      fn?.(ts);
    }
    const oscReply = handleFrameProbeCommand(probe, "frames-stop") ?? "";
    const parsedOsc = parseOsc7700Replies(oscReply);
    expect(parsedOsc).toHaveLength(1);
    expect(parsedOsc[0]).toMatchObject({ n: 3, dropped: 1, period: 16.67 });

    const gpuiPipe = [
      JSON.stringify({ kind: "frame", ts_ms: 0 }),
      JSON.stringify({ kind: "frame", ts_ms: 8.3 }),
      JSON.stringify({ kind: "frame", ts_ms: 16.6 }),
      JSON.stringify({ kind: "frame", ts_ms: 35.0 }),
      JSON.stringify({ kind: "paint", token: "s1p_1", ts_ms: 21.5 }),
    ].join("\n");
    const parsedGpui = parseGpuiTelemetry(gpuiPipe, 8.33);
    expect(parsedGpui.frames).toMatchObject({ intervals: 3, dropped: 1, periodMs: 8.33 });
    expect(parsedGpui.paintEvents).toEqual([{ token: "s1p_1", tsMs: 21.5 }]);
  });
});

describe("stage1-terminal-bench: multi-process memory & CPU attribution", () => {
  it("sums Tauri + WebContent + GPU helper RSS and phys_footprint for xterm vs single GPUI process", () => {
    const xtermSnap = aggregateProcessTree(
      SAMPLE_PS,
      { tauri_app: 100, webcontent: 101, gpu_helper: 102 },
      { tauri_app: FP_TAURI, webcontent: FP_WEBCONTENT, gpu_helper: FP_GPU },
      1000,
    );
    expect(xtermSnap.totalRssBytes).toBe((140000 + 420000 + 95000) * 1024);
    expect(xtermSnap.totalPhysFootprintBytes).toBe((120 + 380 + 90) * 1024 * 1024);
    expect(xtermSnap.totalPhysFootprintPeakBytes).toBe((150 + 460 + 110) * 1024 * 1024);

    const gpuiSnap = aggregateProcessTree(SAMPLE_PS, { gpui_app: 200 }, { gpui_app: FP_GPUI }, 1000);
    expect(gpuiSnap.totalRssBytes).toBe(72000 * 1024);
    expect(gpuiSnap.totalPhysFootprintPeakBytes).toBe(80 * 1024 * 1024);

    const summary = summarizeMemorySnapshots([xtermSnap]);
    expect(summary.rssPeakBytes).toBe(xtermSnap.totalRssBytes);
    expect(summary.physFootprintPeakBytes).toBe(xtermSnap.totalPhysFootprintPeakBytes);
    expect(Object.keys(summary.processBreakdown)).toEqual(["tauri_app", "webcontent", "gpu_helper"]);
  });

  it("parses Linux /proc/<pid>/status and /proc/<pid>/task/*/stat including spaces/parens in thread names", () => {
    const status = parseProcStatus([
      "Name:\tgpui-terminal",
      "VmHWM:\t   92160 kB",
      "VmRSS:\t   81920 kB",
      "RssAnon:\t   51200 kB",
      "RssFile:\t   28672 kB",
      "RssShmem:\t    2048 kB",
    ].join("\n"));
    expect(status.vmRssBytes).toBe(81920 * 1024);
    expect(status.vmHwmBytes).toBe(92160 * 1024);

    const mainStat = parseProcTaskStat("4200 (gpui (main) ui) S 1 4200 4200 0 -1 4194304 100 0 0 0 250 50 0 0 20 0 2 0 1000");
    expect(mainStat).toEqual({ tid: 4200, cpuSeconds: 3.0 });

    const files: Record<string, string> = {
      "/proc/4200/status": "VmRSS:\t 65536 kB\n",
      "/proc/4200/task/4200/stat": "4200 (gpui) S 1 4200 4200 0 -1 0 0 0 0 0 150 50 0 0 20 0 2 0 100",
      "/proc/4200/task/4201/stat": "4201 (render worker) S 1 4200 4200 0 -1 0 0 0 0 0 300 100 0 0 20 0 2 0 100",
    };
    const sample = sampleLinuxProcess(4200, "gpui_app", {
      readText: (p) => files[p],
      listDir: () => ["4200", "4201"],
      clkTck: 100,
    });
    expect(sample?.rssBytes).toBe(65536 * 1024);
    expect(sample?.mainThreadCpuSeconds).toBeCloseTo(2.0);
    expect(sample?.cpuSeconds).toBeCloseTo(6.0);
  });
});

describe("stage1-terminal-bench: spread statistics & fail-closed gate verdicts", () => {
  it("computes n, min, p25, median, p75, iqr, p95, and max accurately", () => {
    const spread = computeSpread([10, 20, 30, 40, 50, 60, 70, 80, 90, 100]);
    expect(spread.n).toBe(10);
    expect(spread.min).toBe(10);
    expect(spread.p25).toBeCloseTo(32.5, 4);
    expect(spread.median).toBeCloseTo(55, 4);
    expect(spread.p75).toBeCloseTo(77.5, 4);
    expect(spread.iqr).toBeCloseTo(45, 4);
    expect(spread.p95).toBeCloseTo(95.5, 4);
    expect(spread.max).toBe(100);

    expect(computeSpread([])).toEqual({
      n: 0,
      min: null,
      p25: null,
      median: null,
      p75: null,
      iqr: null,
      p95: null,
      max: null,
    });
  });

  it("passes (exit 0) when GPUI meets all Stage 1 gate criteria across 7 interleaved rounds", () => {
    const gate = evaluateStage1Gate(makeInterleavedRecords());
    expect(gate.decided).toBe(true);
    expect(gate.passed).toBe(true);
    expect(gate.exitCode).toBe(0);
    expect(gate.reasons).toEqual([]);
    expect(gate.fallbackFlags.input_latency_dsr_fallback).toBe(false);
  });

  it("fails (exit 1) when GPUI regresses on any required metric", () => {
    const regressed = makeInterleavedRecords({
      "active_replay/gpui": { frame_p95_ms: 28.0 },
      "idle_soak/gpui": { idle_cpu_pct: 3.5 },
    });
    const gate = evaluateStage1Gate(regressed);
    expect(gate.decided).toBe(true);
    expect(gate.passed).toBe(false);
    expect(gate.exitCode).toBe(1);
    expect(gate.reasons.join(";")).toContain("frame_p95_ms");
    expect(gate.reasons.join(";")).toContain("idle_soak_cpu_pct");
  });

  it("fails closed (decided: false, exit 2) on missing metrics, < MIN_RUNS, broken interleaving, or lost probes", () => {
    // Missing dropped_frame_fraction
    const missingFrames = makeInterleavedRecords({
      "active_replay/gpui": { dropped_frame_fraction: null },
    });
    const g1 = evaluateStage1Gate(missingFrames);
    expect(g1.decided).toBe(false);
    expect(g1.passed).toBeNull();
    expect(g1.exitCode).toBe(2);
    expect(g1.reasons.join(";")).toContain("active_replay_dropped_frame_fraction");

    // Missing phys_footprint on macOS
    const missingFootprint = makeInterleavedRecords({
      "active_replay/xterm-webgl": { phys_footprint_peak_bytes: null },
    });
    const g2 = evaluateStage1Gate(missingFootprint);
    expect(g2.decided).toBe(false);
    expect(g2.exitCode).toBe(2);
    expect(g2.reasons.join(";")).toContain("phys_footprint");

    // Fewer than MIN_RUNS
    const g3 = evaluateStage1Gate(makeInterleavedRecords({}, MIN_RUNS - 1));
    expect(g3.decided).toBe(false);
    expect(g3.exitCode).toBe(2);

    // Lost input probes
    const lostProbes = makeInterleavedRecords();
    lostProbes[0].input_probes_lost = 2;
    const g4 = evaluateStage1Gate(lostProbes);
    expect(g4.decided).toBe(false);
    expect(g4.exitCode).toBe(2);
    expect(g4.reasons.join(";")).toContain("lost input latency probes");
  });

  it("writes versioned JSON and companion Markdown reports via --summarize CLI", async () => {
    const dir = mkdtempSync(path.join(tmpdir(), "stage1-bench-"));
    try {
      const jsonlPath = path.join(dir, "runs.jsonl");
      const outJson = path.join(dir, "stage1-2026-12-14.json");
      const records = makeInterleavedRecords({
        "active_replay/gpui": { input_latency_method: "dsr_fallback", input_latency_fallback: true },
      });
      writeFileSync(jsonlPath, `${records.map((r) => JSON.stringify(r)).join("\n")}\n`, "utf8");

      const exitCode = await main([
        "--summarize",
        jsonlPath,
        "--out",
        outJson,
        "--display-hz",
        "120",
        "--weakness",
        "IME composition and VoiceOver accessibility tree not yet wired in standalone GPUI prototype",
      ]);
      expect(exitCode).toBe(0);

      const report = JSON.parse(readFileSync(outJson, "utf8"));
      expect(report.schema).toBe(1);
      expect(report.verdict).toMatchObject({ decided: true, passed: true, exit_code: 0 });
      expect(report.fallback_flags.input_latency_dsr_fallback).toBe(true);
      expect(report.gpui_weaknesses).toContain(
        "IME composition and VoiceOver accessibility tree not yet wired in standalone GPUI prototype",
      );
      expect(report.automation_prerequisites.macos.length).toBe(AUTOMATION_PREREQUISITES.macos.length);

      const mdPath = path.join(dir, "stage1-2026-12-14.md");
      const md = readFileSync(mdPath, "utf8");
      expect(md).toContain("Stage 1 Cross-Engine Terminal Replay Benchmark");
      expect(md).toContain("DSR FALLBACK ACTIVE");
      expect(md).toContain("Process-Tree Memory Attribution");
      expect(md).toContain("Accessibility permissions");
      expect(md).toContain("IME composition");

      // Also verify writeReports helper directly
      const reportObj = buildJsonReport(records, evaluateStage1Gate(records), { displayHz: 60 });
      expect(renderMarkdownReport(reportObj)).toContain("Per-Arm Spread Comparison");
      const written = writeReports(path.join(dir, "direct.json"), reportObj);
      expect(readFileSync(written.markdownPath, "utf8")).toContain("PASS (exit 0)");
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  });
});
