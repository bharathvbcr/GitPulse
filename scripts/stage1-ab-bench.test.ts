// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import {
  ARMS,
  buildInterleavedSchedule,
  buildRedrawFrame,
  buildUnifiedReport,
  checkInterleaving,
  checkLiveDisplayEnvironment,
  computeSpread,
  countDsrReplies,
  discoverRendererPid,
  encodePtydFrame,
  evaluateStage1Verdict,
  MIN_RUNS,
  MODES,
  parseClock,
  parseFrameReplies,
  parseLinuxProcStat,
  parseLinuxProcStatmRssMib,
  parseLinuxProcStatusRssMib,
  parseMacOsPsThreads,
  parseMacOsRssMib,
  PTYD_PROTOCOL,
  PtydFrameDecoder,
  renderMarkdownReport,
  STAGE1_GPUI_TRADEOFFS,
  type AbRunRecord,
} from "./stage1-ab-bench.mjs";

const MACOS_PS_M = [
  "USER      PID   TT   %CPU STAT PRI     STIME     UTIME COMMAND",
  "dev     42001   ??    1.2 S    20T   0:00.80   0:04.20 /Applications/Waylode.app/Contents/MacOS/waylode-gpui-term",
  "        42001         0.1 S    20T   0:00.10   0:00.40 ",
  "        42001         0.0 S    20T   0:01:02.50   0:00.50",
].join("\n");

const PS_DISCOVERY = [
  "  101     1 launchd          /sbin/launchd",
  " 2001   101 waylode-gpui-ter /tmp/target/release/waylode-gpui-term --socket /tmp/ptyd-v6.sock --session sess-gpui-1",
  " 3001   101 Google Chrome    /Applications/Google Chrome.app/Contents/MacOS/Google Chrome --app=http://127.0.0.1:9999",
  " 3002  3001 Google Chrome He /Applications/Google Chrome.app/Contents/Frameworks/Google Chrome Helper --type=gpu-process",
  " 3003  3001 Google Chrome He /Applications/Google Chrome.app/Contents/Frameworks/Google Chrome Helper --type=renderer",
  " 4001   101 com.apple.WebKit /System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.WebContent.xpc/Contents/MacOS/com.apple.WebKit.WebContent",
].join("\n");

/**
 * Generates N interleaved live release runs for both arms across redraw, flood, and idle.
 */
function makeInterleavedRuns(
  overrides: Record<string, Partial<AbRunRecord>> = {},
  n = MIN_RUNS,
): AbRunRecord[] {
  const schedule = buildInterleavedSchedule(n, MODES);
  let tick = 0;
  return schedule.map((step) => {
    const isGpui = step.arm === "gpui";
    const base: AbRunRecord = {
      at: new Date(Date.UTC(2026, 11, 18, 0, 0, tick++)).toISOString(),
      iteration: step.iteration,
      mode: step.mode,
      arm: step.arm,
      renderer_pid: isGpui ? 2001 : 3003,
      wall_s: step.mode === "idle" ? 30 : 15,
      main_thread_cpu_s: step.mode === "idle" ? (isGpui ? 0.02 : 0.15) : isGpui ? 1.4 : 4.2,
      process_cpu_s: step.mode === "idle" ? (isGpui ? 0.03 : 0.25) : isGpui ? 2.1 : 6.0,
      rss_mib: isGpui ? 38.5 : 142.0,
      ...(step.mode === "idle" ? { idle_cpu_pct: isGpui ? 0.1 : 0.8333 } : {}),
      ...(step.mode === "redraw"
        ? {
            dsr_n: 60,
            dsr_lost: 0,
            dsr_p50_ms: isGpui ? 1.8 : 4.9,
            dsr_p95_ms: isGpui ? 3.1 : 9.4,
            frame_intervals: 890,
            frame_period_ms: 16.67,
            frame_p50_ms: isGpui ? 16.6 : 16.7,
            frame_p95_ms: isGpui ? 17.1 : 19.8,
            dropped_frame_fraction: isGpui ? 0.002 : 0.025,
          }
        : {}),
      ...(step.mode === "flood"
        ? {
            dsr_n: 20,
            dsr_lost: 0,
            dsr_p50_ms: isGpui ? 2.1 : 6.2,
            dsr_p95_ms: isGpui ? 4.4 : 14.5,
            mb_per_s: isGpui ? 95.0 : 48.0,
            bytes: 50 * 1024 * 1024,
          }
        : {}),
    };
    return { ...base, ...overrides[`${step.mode}/${step.arm}`] };
  });
}

describe("stage1-ab-bench: interleaving logic", () => {
  it("generates an ABBA interleaved schedule across all 3 modes with streak <= 2", () => {
    const schedule = buildInterleavedSchedule(MIN_RUNS);
    expect(schedule).toHaveLength(MIN_RUNS * MODES.length * ARMS.length);
    // Iteration 1 starts with gpui, iteration 2 starts with xterm-webgl.
    expect(schedule[0]).toEqual({ iteration: 1, mode: "redraw", arm: "gpui" });
    expect(schedule[1]).toEqual({ iteration: 1, mode: "redraw", arm: "xterm-webgl" });
    expect(schedule[6]).toEqual({ iteration: 2, mode: "redraw", arm: "xterm-webgl" });
    expect(schedule[7]).toEqual({ iteration: 2, mode: "redraw", arm: "gpui" });

    const records = makeInterleavedRuns();
    for (const mode of MODES) {
      const result = checkInterleaving(records, mode);
      expect(result.ok).toBe(true);
      expect(result.maxStreak).toBeLessThanOrEqual(2);
    }
  });

  it("detects non-interleaved blocked runs", () => {
    const blocked = makeInterleavedRuns()
      .filter((r) => r.mode === "redraw")
      .sort((a, b) => a.arm.localeCompare(b.arm))
      .map((r, idx) => ({
        ...r,
        at: new Date(Date.UTC(2026, 11, 18, 0, 0, idx)).toISOString(),
      }));
    const check = checkInterleaving(blocked, "redraw");
    expect(check.ok).toBe(false);
    expect(check.maxStreak).toBe(MIN_RUNS);
    expect(check.offendingArm).toBe("gpui");
  });
});

describe("stage1-ab-bench: cross-platform CPU, RSS, and PID parsers", () => {
  it("parses macOS ps -M thread CPU times and ps -o rss= MiB", () => {
    expect(parseClock("0:04.20")).toBeCloseTo(4.2);
    expect(parseClock("0:01:02.50")).toBeCloseTo(62.5);
    expect(parseClock("invalid")).toBeNaN();

    const parsed = parseMacOsPsThreads(MACOS_PS_M);
    expect(parsed).not.toBeNull();
    expect(parsed?.threads).toBe(3);
    expect(parsed?.mainCpuS).toBeCloseTo(5.0);
    expect(parsed?.totalCpuS).toBeCloseTo(5.0 + 0.5 + 63.0);
    expect(parseMacOsRssMib("  40960 \n")).toBe(40);
    expect(parseMacOsRssMib("n/a")).toBeNull();
  });

  it("parses Linux /proc/<pid>/stat (including spaces/parens in comm), status VmRSS, and statm", () => {
    // Field 14 (utime) = 250 ticks, Field 15 (stime) = 50 ticks -> 3.0 s at 100 Hz
    const stat =
      "42001 (waylode (gpui) term) S 1 42001 42001 0 -1 4194304 100 0 0 0 250 50 0 0 20 0 4 0 12345 0 0";
    expect(parseLinuxProcStat(stat, 100)).toBeCloseTo(3.0);
    expect(parseLinuxProcStat("corrupt line", 100)).toBeNull();

    const status = "Name:\twaylode-gpui\nVmPeak:\t120000 kB\nVmRSS:\t  32768 kB\nThreads:\t6\n";
    expect(parseLinuxProcStatusRssMib(status)).toBe(32);
    expect(parseLinuxProcStatusRssMib("Name:\tfoo\n")).toBeNull();

    // 8192 resident pages * 4096 B = 32 MiB
    expect(parseLinuxProcStatmRssMib("50000 8192 2048 10 0 1000 0", 4096)).toBe(32);
    expect(parseLinuxProcStatmRssMib("bad")).toBeNull();
  });

  it("discovers GPUI and xterm-webgl renderer PIDs automatically", () => {
    expect(discoverRendererPid("gpui", PS_DISCOVERY, { sessionHint: "sess-gpui-1" })).toBe(2001);
    expect(discoverRendererPid("xterm-webgl", PS_DISCOVERY, { parentPid: 3001 })).toBe(3003);
    expect(discoverRendererPid("xterm-webgl", PS_DISCOVERY)).toBe(4001);
  });
});

describe("stage1-ab-bench: live display surface guard", () => {
  it("fails closed on headless Linux, headless macOS, HEADLESS=1, and unsupported OS", () => {
    expect(checkLiveDisplayEnvironment({ platform: "linux", env: {} }).ok).toBe(false);
    expect(
      checkLiveDisplayEnvironment({ platform: "linux", env: { DISPLAY: ":0", HEADLESS: "1" } }).ok,
    ).toBe(false);
    expect(
      checkLiveDisplayEnvironment({ platform: "darwin", env: {}, hasWindowServer: false }).ok,
    ).toBe(false);
    expect(checkLiveDisplayEnvironment({ platform: "win32", env: {} }).ok).toBe(false);
  });

  it("accepts active macOS Metal and Linux Wayland/X11 surfaces", () => {
    expect(
      checkLiveDisplayEnvironment({ platform: "darwin", env: {}, hasWindowServer: true }),
    ).toEqual({ ok: true, surface: "macos-metal" });
    expect(
      checkLiveDisplayEnvironment({ platform: "linux", env: { WAYLAND_DISPLAY: "wayland-0" } }),
    ).toEqual({ ok: true, surface: "linux-wayland" });
    expect(
      checkLiveDisplayEnvironment({ platform: "linux", env: { DISPLAY: ":0" } }),
    ).toEqual({ ok: true, surface: "linux-x11" });
  });
});

describe("stage1-ab-bench: waylode-ptyd PROTOCOL 6 framing & probes", () => {
  it("round-trips binary frames across fragmented chunks", () => {
    const payload = Buffer.from([0x1b, 0x5b, 0x36, 0x6e, 0x00, 0xff]);
    const encoded = encodePtydFrame({ id: 7, op: "write", session: "s1" }, payload);
    const decoder = new PtydFrameDecoder();
    expect(decoder.push(encoded.subarray(0, 6))).toEqual([]);
    const frames = decoder.push(encoded.subarray(6));
    expect(frames).toHaveLength(1);
    expect(frames[0].header).toEqual({ id: 7, op: "write", session: "s1" });
    expect(frames[0].payload).toEqual(payload);
    expect(PTYD_PROTOCOL).toBe(6);
  });

  it("parses OSC 7700 frame replies, DSR replies, and non-scrolling redraw frames", () => {
    expect(
      parseFrameReplies("\u001b[1;1R\u001b]7700;frames;n=120;dropped=1;fraction=0.0083;period=16.67;p50=16.60;p95=17.20;ms=2000\u0007"),
    ).toEqual([
      { n: 120, dropped: 1, fraction: 0.0083, period: 16.67, p50: 16.6, p95: 17.2, ms: 2000 },
    ]);
    expect(countDsrReplies("\u001b[12;4R\u001b[24;80R")).toBe(2);
    const frame = buildRedrawFrame(1, 20, 4);
    expect(frame).toContain("\u001b[4;1H");
    expect(frame).not.toContain("\n");
  });
});

describe("stage1-ab-bench: spread statistics", () => {
  it("computes min, p25, median, p75, iqr, p95, max matching bench.rs", () => {
    const spread = computeSpread([70, 10, 50, 30, 60, 20, 40]);
    expect(spread).toEqual({
      n: 7,
      min: 10,
      p25: 25,
      median: 40,
      p75: 55,
      iqr: 30,
      p95: 67,
      max: 70,
    });
    expect(computeSpread([])).toBeNull();
  });
});

describe("stage1-ab-bench: fail-closed Stage 1 verdict & reporting", () => {
  const baseLiveInput = () => ({
    build_profile: "release",
    headless: false,
    live_display_verified: true,
    display_surface: "macos-metal",
    platform: "darwin",
    arch: "arm64",
    runs: makeInterleavedRuns(),
  });

  it("passes when release interleaved live-window metrics beat or match xterm-webgl", () => {
    const verdict = evaluateStage1Verdict(baseLiveInput());
    expect(verdict.status).toBe("pass");
    expect(verdict.decided).toBe(true);
    expect(verdict.passed).toBe(true);
    expect(verdict.reasons).toEqual([]);
  });

  it("refuses to pass when run headless, compiled in debug, not interleaved, or missing metrics", () => {
    const headless = evaluateStage1Verdict({
      ...baseLiveInput(),
      headless: true,
      live_display_verified: false,
      display_surface: "headless",
    });
    expect(headless.passed).toBe(false);
    expect(headless.decided).toBe(false);
    expect(headless.reasons.join(" ")).toContain("headless");

    const debug = evaluateStage1Verdict({
      ...baseLiveInput(),
      build_profile: "debug",
    });
    expect(debug.passed).toBe(false);
    expect(debug.reasons.join(" ")).toContain("release");

    const tooFew = evaluateStage1Verdict({
      ...baseLiveInput(),
      runs: makeInterleavedRuns({}, MIN_RUNS - 1),
    });
    expect(tooFew.passed).toBe(false);
    expect(tooFew.reasons.join(" ")).toContain(`at least ${MIN_RUNS}`);

    const zeroPaint = evaluateStage1Verdict({
      ...baseLiveInput(),
      runs: makeInterleavedRuns({ "redraw/gpui": { frame_intervals: 0 } }),
    });
    expect(zeroPaint.passed).toBe(false);
    expect(zeroPaint.reasons.join(" ")).toContain("0 OSC 7700 GPU paint intervals");

    const missingRss = evaluateStage1Verdict({
      ...baseLiveInput(),
      runs: makeInterleavedRuns({ "redraw/gpui": { rss_mib: null } }),
    });
    expect(missingRss.passed).toBe(false);
    expect(missingRss.reasons.join(" ")).toContain("rss_mib");

    const blocked = makeInterleavedRuns().sort((a, b) => a.arm.localeCompare(b.arm)).map((r, i) => ({
      ...r,
      at: new Date(Date.UTC(2026, 11, 18, 0, 0, i)).toISOString(),
    }));
    const notInterleaved = evaluateStage1Verdict({ ...baseLiveInput(), runs: blocked });
    expect(notInterleaved.passed).toBe(false);
    expect(notInterleaved.reasons.join(" ")).toContain("not interleaved");
  });

  it("fails with clear reasons when GPUI regresses on frame time, DSR, flood, RSS, or idle CPU", () => {
    const regressed = evaluateStage1Verdict({
      ...baseLiveInput(),
      runs: makeInterleavedRuns({
        "redraw/gpui": { frame_p95_ms: 28.0, dsr_p95_ms: 15.0, rss_mib: 220.0 },
        "flood/gpui": { mb_per_s: 20.0 },
        "idle/gpui": { idle_cpu_pct: 5.5 },
      }),
    });
    expect(regressed.decided).toBe(true);
    expect(regressed.passed).toBe(false);
    expect(regressed.status).toBe("fail");
    const joined = regressed.reasons.join("\n");
    expect(joined).toContain("frame p95");
    expect(joined).toContain("DSR p95");
    expect(joined).toContain("flood throughput");
    expect(joined).toContain("resident memory");
    expect(joined).toContain("idle CPU");
  });

  it("renders unified JSON and Markdown reports with spread tables and plain GPUI tradeoffs", () => {
    const report = buildUnifiedReport(baseLiveInput());
    expect(report.schema_version).toBe(1);
    expect(report.verdict.passed).toBe(true);
    expect(report.gpui_tradeoffs.strengths.length).toBeGreaterThanOrEqual(4);
    expect(report.gpui_tradeoffs.weaknesses.length).toBeGreaterThanOrEqual(6);

    const md = renderMarkdownReport(report);
    expect(md).toContain("| Metric | Arm | N | min | p25 | median | p75 | iqr | p95 | max |");
    expect(md).toContain("**PASS**");
    // Verify plain-language GPUI strengths and weaknesses are present verbatim.
    for (const s of STAGE1_GPUI_TRADEOFFS.strengths) expect(md).toContain(s);
    for (const w of STAGE1_GPUI_TRADEOFFS.weaknesses) expect(md).toContain(w);
    expect(md).toContain("AccessKit");
    expect(md).toContain("EntityInputHandler");
    expect(md).toContain("packages/waylode-core");
    expect(md).toContain("vendored Tauri fork");
    expect(md).toContain("Windows waylode-ptyd transport gap");
  });
});
