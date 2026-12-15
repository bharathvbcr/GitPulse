import { describe, expect, it } from "vitest";
import { createFrameProbe, handleFrameProbeCommand } from "../src/lib/diagnostics/frameProbe";
import { parseFootprint } from "./footprint-summary.mjs";
import {
  ARMS,
  countDsrReplies,
  DSR_PROXY_CAVEAT,
  formatReport,
  frame,
  MEMORY_CAVEAT,
  MIN_RUNS,
  MODES,
  parseClock,
  parseFrameReplies,
  parseProcStat,
  parseProcStatus,
  parseProcTaskStats,
  parsePsRssKib,
  parseTargetPids,
  parseThreads,
  spreadStats,
  stripTranscriptMarkers,
  sumFootprints,
  validateMeasureArgs,
  verdict,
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

describe("tui-redraw bench: GPUI arm, CLI validation, and multi-PID parsing", () => {
  it("exposes gpui in ARMS and replay in MODES", () => {
    expect(ARMS).toContain("gpui");
    expect(MODES).toContain("replay");
  });

  it("parses single and comma-separated --target-pid lists and rejects invalid or duplicate PIDs", () => {
    expect(parseTargetPids("18093")).toEqual([18093]);
    expect(parseTargetPids("18093, 18094,18095")).toEqual([18093, 18094, 18095]);
    expect(() => parseTargetPids("")).toThrow();
    expect(() => parseTargetPids("1")).toThrow();
    expect(() => parseTargetPids("18093,18093")).toThrow(/duplicate/);
    expect(() => parseTargetPids("18093,abc")).toThrow(/invalid/);
  });

  it("allows omitting --transparency for --arm gpui and supports --target-pid on macOS and Linux", () => {
    const gpuiLinux = validateMeasureArgs(
      { mode: "redraw", arm: "gpui", targetPid: "4200", out: "/tmp/out.jsonl" },
      "linux",
    );
    expect(gpuiLinux).toMatchObject({ arm: "gpui", transparency: null, pids: [4200] });

    const webglMulti = validateMeasureArgs(
      { mode: "redraw", arm: "webgl", transparency: "false", targetPid: "53227,53226", out: "/tmp/out.jsonl" },
      "darwin",
    );
    expect(webglMulti).toMatchObject({ arm: "webgl", transparency: false, pids: [53227, 53226] });

    const legacyAlias = validateMeasureArgs(
      { mode: "idle", arm: "dom", transparency: "true", webcontentPid: "18093", out: "/tmp/out.jsonl" },
      "darwin",
    );
    expect(legacyAlias.pids).toEqual([18093]);

    const replay = validateMeasureArgs(
      { mode: "replay", arm: "gpui", targetPid: "4200", transcript: "/tmp/session.log", out: "/tmp/out.jsonl" },
      "linux",
    );
    expect(replay).toMatchObject({ mode: "replay", transcript: "/tmp/session.log" });

    expect(() => validateMeasureArgs({ mode: "redraw", arm: "webgl", targetPid: "4200", out: "/tmp/out.jsonl" }, "darwin"))
      .toThrow(/--transparency/);
    expect(() => validateMeasureArgs({ mode: "replay", arm: "gpui", targetPid: "4200", out: "/tmp/out.jsonl" }, "linux"))
      .toThrow(/--transcript/);
    expect(() => validateMeasureArgs({ mode: "redraw", arm: "gpui", targetPid: "4200", out: "/tmp/out.jsonl" }, "win32"))
      .toThrow(/macOS and Linux/);
  });
});

describe("tui-redraw bench: macOS footprint and Linux /proc parsers", () => {
  it("sums ps -o rss= output across multiple PIDs", () => {
    expect(parsePsRssKib("  102400 \n  51200 \n")).toBe(153600);
    expect(parsePsRssKib("\n   \n")).toBeNull();
  });

  it("sums macOS footprint phys_footprint and phys_footprint_peak across PIDs and fails closed on missing PIDs", () => {
    const webContent = parseFootprint([
      "phys_footprint: 200 MB",
      "phys_footprint_peak: 300 MB",
    ].join("\n"));
    const gpuHelper = parseFootprint([
      "phys_footprint: 100 MB",
      "phys_footprint_peak: 150 MB",
    ].join("\n"));
    expect(sumFootprints([webContent, gpuHelper])).toEqual({
      physFootprintMib: 300,
      physFootprintPeakMib: 450,
    });
    expect(sumFootprints([webContent, null])).toEqual({
      physFootprintMib: null,
      physFootprintPeakMib: null,
    });
  });

  it("parses Linux /proc/<pid>/stat including comm names with spaces and parentheses", () => {
    // Fields after `(comm)`: state ppid pgrp session tty tpgid flags minflt cminflt majflt cmajflt utime stime
    const mainStat = "1234 (WebKit (Web) Content) S 1 1234 1234 0 -1 4194304 100 0 0 0 250 50 0 0 20 0 2 0 1000";
    const workerStat = "1235 (worker thread) S 1 1234 1234 0 -1 4194304 10 0 0 0 120 30 0 0 20 0 2 0 1000";
    expect(parseProcStat(mainStat, 100)).toBeCloseTo(3.0);
    expect(parseProcTaskStats([mainStat, workerStat], mainStat, 100)).toEqual({
      main: 3.0,
      total: 4.5,
      threads: 2,
    });
    expect(parseProcStat("malformed")).toBeNaN();
    expect(parseProcTaskStats([], null, 100)).toBeNull();
  });

  it("parses Linux /proc/<pid>/status VmRSS and VmHWM", () => {
    const status = [
      "Name:\twaylode-gpui",
      "VmPeak:\t  512000 kB",
      "VmHWM:\t  143360 kB",
      "VmRSS:\t  122880 kB",
    ].join("\n");
    expect(parseProcStatus(status)).toEqual({ rssKib: 122880, hwmKib: 143360 });
    expect(parseProcStatus("Name:\tempty\n")).toEqual({ rssKib: null, hwmKib: null });
  });

  it("strips waylode-ptyd transcript segment framing markers", () => {
    const framed = Buffer.from("[gitpulse: transcript continues]\r\nhello world\r\n[gitpulse: transcript ends]\r\n", "utf8");
    expect(stripTranscriptMarkers(framed).toString("utf8")).toBe("hello world");
    const plain = Buffer.from("plain output\r\n", "utf8");
    expect(stripTranscriptMarkers(plain).toString("utf8")).toBe("plain output\r\n");
  });
});

describe("tui-redraw bench: spread statistics and Stage 1 pairwise verdicts", () => {
  it("computes min, p25, median, p75, iqr, and max accurately", () => {
    expect(spreadStats([7, 1, 5, 3, 2, 6, 4])).toEqual({
      n: 7,
      min: 1,
      p25: 2.5,
      median: 4,
      p75: 5.5,
      iqr: 3,
      max: 7,
    });
    expect(spreadStats([10, 20, 30, 40])).toEqual({
      n: 4,
      min: 10,
      p25: 17.5,
      median: 25,
      p75: 32.5,
      iqr: 15,
      max: 40,
    });
    expect(spreadStats([null, undefined, Number.NaN])).toEqual({
      n: 0,
      min: null,
      p25: null,
      median: null,
      p75: null,
      iqr: null,
      max: null,
    });
  });

  type Stage1Run = Omit<Run, "transparency"> & {
    transparency?: boolean | null;
    frame_p95_ms?: number;
    rss_mib_peak?: number | null;
    phys_footprint_mib_peak?: number | null;
  };

  function stage1Runs(overrides: Record<string, Partial<Stage1Run>> = {}, n = MIN_RUNS): Stage1Run[] {
    const out: Stage1Run[] = [];
    let clock = 0;
    for (let i = 0; i < n; i += 1) {
      for (const mode of ["redraw", "flood", "idle"]) {
        for (const arm of i % 2 ? ["gpui", "webgl"] : ["webgl", "gpui"]) {
          const isGpui = arm === "gpui";
          out.push({
            mode,
            arm,
            transparency: isGpui ? null : true,
            wall_s: mode === "idle" ? 60 : 30,
            dsr_n: mode === "idle" ? 0 : 100,
            dsr_p95_ms: mode === "idle" ? null : (isGpui ? 8 + i * 0.5 : 18 + i * 0.5),
            dsr_lost: 0,
            main_thread_cpu_s: mode === "idle" ? (isGpui ? 0.3 : 0.6) : (isGpui ? 3 + i * 0.1 : 8 + i * 0.1),
            mb_per_s: isGpui ? 95 + i : 60 + i,
            dropped_frame_fraction: isGpui ? 0.002 : 0.02,
            frame_p95_ms: isGpui ? 8.5 + i * 0.2 : 16.8 + i * 0.2,
            rss_mib_peak: isGpui ? 90 + i : 240 + i,
            phys_footprint_mib_peak: isGpui ? 75 + i : 280 + i,
            at: new Date(Date.UTC(2026, 11, 14, 0, 0, clock++)).toISOString(),
            ...overrides[`${mode}/${arm}`],
          });
        }
      }
    }
    return out;
  }

  it("ships GPUI vs WebGL when all Stage 1 metrics beat baseline and reports spread + caveats", () => {
    const result = verdict(stage1Runs(), { baselineArm: "webgl", candidateArm: "gpui" });
    expect(result.decided).toBe(true);
    expect(result.ships).toBe(true);
    expect(result.reasons).toEqual([]);
    expect(result.arms).toEqual({ baseline: "webgl", candidate: "gpui" });
    expect(result.caveats).toEqual([MEMORY_CAVEAT, DSR_PROXY_CAVEAT]);
    expect(result.spread.frame_p95_ms.gpui.n).toBe(MIN_RUNS);
    expect(result.spread.frame_p95_ms.gpui.median).toBeCloseTo(9.1);
    expect(result.spread.rss_mib_peak.gpui.iqr).toBeCloseTo(3);
    expect(result.spread.phys_footprint_mib_peak.webgl.median).toBeCloseTo(283);

    const report = formatReport(result, { source: "tmp/stage1.jsonl", generatedAt: "2026-12-14T00:00:00Z" });
    expect(report).toContain("verdict: SHIPS");
    expect(report).toContain("frame_p95_ms");
    expect(report).toContain("phys_footprint_mib_peak");
    expect(report).toContain("parse-and-echo proxy");
    expect(report).toContain("splits memory across");
  });

  it("rejects GPUI when frame_p95_ms or memory footprint is worse than baseline", () => {
    const worseFrame = verdict(stage1Runs({ "redraw/gpui": { frame_p95_ms: 25 } }), {
      baselineArm: "webgl",
      candidateArm: "gpui",
    });
    expect(worseFrame.decided).toBe(true);
    expect(worseFrame.ships).toBe(false);
    expect(worseFrame.reasons.join()).toContain("frame p95");

    const worseMem = verdict(stage1Runs({ "redraw/gpui": { phys_footprint_mib_peak: 400 } }), {
      baselineArm: "webgl",
      candidateArm: "gpui",
    });
    expect(worseMem.decided).toBe(true);
    expect(worseMem.ships).toBe(false);
    expect(worseMem.reasons.join()).toContain("peak phys_footprint");
  });

  it("fails closed (decided: false) when memory or frame_p95_ms is missing in Stage 1", () => {
    const noMemory = stage1Runs().map(({ rss_mib_peak: _r, phys_footprint_mib_peak: _p, ...rest }) => rest);
    const memResult = verdict(noMemory, { baselineArm: "webgl", candidateArm: "gpui" });
    expect(memResult.decided).toBe(false);
    expect(memResult.ships).toBeNull();
    expect(memResult.reasons.join()).toContain("rss_mib_peak");

    const noFrameP95 = stage1Runs().map(({ frame_p95_ms: _f, ...rest }) => rest);
    const frameResult = verdict(noFrameP95, { baselineArm: "webgl", candidateArm: "gpui" });
    expect(frameResult.decided).toBe(false);
    expect(frameResult.ships).toBeNull();
    expect(frameResult.reasons.join()).toContain("frame_p95_ms");
  });
});
