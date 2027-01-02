// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { execFileSync, spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { EventEmitter } from "node:events";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { get as httpGet } from "node:http";
import { createConnection, createServer as createNetServer } from "node:net";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it, vi } from "vitest";
import {
  parseStage1BenchParams,
  resolveStage1BenchLauncher,
} from "../src/lib/terminal/stage1Bench";
import {
  TERMINAL_AGENT_SCROLLBACK_DEFAULT,
  TERMINAL_SCROLLBACK_DEFAULT,
  terminalScrollbackFor,
} from "../src/lib/terminal/viewControls";
import {
  AGENT_SCROLLBACK_ROWS,
  ARMS,
  buildInterleavedSchedule,
  buildRedrawFrame,
  buildUnifiedReport,
  checkInterleaving,
  checkLiveDisplayEnvironment,
  computeProcessTreeDelta,
  computeSpread,
  connectPtydWithRetry,
  countDsrReplies,
  createChildProcessMonitor,
  createDsrProbe,
  discoverProcessTree,
  discoverRendererPid,
  encodePtydFrame,
  evaluateStage1Verdict,
  FLOOD_YIELD_CHUNK_BYTES,
  MIN_DSR_SAMPLES,
  MAX_CADENCE_RATIO,
  executeReadyAckBracket,
  MIN_RUNS,
  MODES,
  parseCliArgs,
  parseClock,
  parseEngineReplies,
  parseFrameReplies,
  parseLinuxProcStat,
  parseLinuxProcStatmRssMib,
  parseLinuxProcStatusRssMib,
  parseMacOsPsThreads,
  parseMacOsRssMib,
  PRIMARY_BASELINE_ARM,
  PROCESS_ROLES,
  PTYD_PROTOCOL,
  PTYD_SOCKET_NAME,
  PtydFrameDecoder,
  PtydUnixClient,
  queryObservedEngine,
  REFERENCE_ARMS,
  renderMarkdownReport,
  resolveStage1Scrollback,
  runWorkloadSession,
  sampleProcessTelemetry,
  sampleProcessTreeTelemetry,
  SHELL_SCROLLBACK_ROWS,
  signalReadyAndWaitForAck,
  snapshotWebKitProcessPids,
  STAGE1_GPUI_TRADEOFFS,
  startXtermWebglBridge,
  terminateChildProcess,
  validateLiveSuiteOptions,
  waitForFileOrAbort,
  waitForLiveDsrReady,
  writeFloodPayload,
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
 * Generates N interleaved live release runs for all three arms (`gpui`,
 * `rust-wasm`, `xterm-webgl`) across redraw, flood, and idle with verified
 * `observed_engine` values.
 */
function makeInterleavedRuns(
  overrides: Record<string, Partial<AbRunRecord>> = {},
  n = MIN_RUNS,
): AbRunRecord[] {
  const schedule = buildInterleavedSchedule(n, MODES);
  let tick = 0;
  return schedule.map((step) => {
    const isGpui = step.arm === "gpui";
    const isRustWasm = step.arm === "rust-wasm";
    const observed_engine = isGpui ? "gpui" : isRustWasm ? "rust" : "xterm";
    const base: AbRunRecord = {
      at: new Date(Date.UTC(2026, 11, 18, 0, 0, tick++)).toISOString(),
      iteration: step.iteration,
      mode: step.mode,
      arm: step.arm,
      observed_engine,
      renderer_pid: isGpui ? 2001 : isRustWasm ? 3002 : 3003,
      wall_s: step.mode === "idle" ? 30 : 15,
      main_thread_cpu_s:
        step.mode === "idle"
          ? isGpui
            ? 0.02
            : isRustWasm
              ? 0.08
              : 0.15
          : isGpui
            ? 1.4
            : isRustWasm
              ? 2.2
              : 4.2,
      process_cpu_s:
        step.mode === "idle"
          ? isGpui
            ? 0.03
            : isRustWasm
              ? 0.14
              : 0.25
          : isGpui
            ? 2.1
            : isRustWasm
              ? 3.6
              : 6.0,
      rss_mib: isGpui ? 38.5 : isRustWasm ? 118.0 : 142.0,
      ...(step.mode === "idle"
        ? { idle_cpu_pct: isGpui ? 0.1 : isRustWasm ? 0.4667 : 0.8333 }
        : {}),
      ...(step.mode === "redraw"
        ? {
            dsr_n: 60,
            dsr_lost: 0,
            dsr_p50_ms: isGpui ? 1.8 : isRustWasm ? 2.9 : 4.9,
            dsr_p95_ms: isGpui ? 3.1 : isRustWasm ? 5.2 : 9.4,
            frame_intervals: 890,
            frame_period_ms: 16.67,
            frame_p50_ms: isGpui ? 16.6 : isRustWasm ? 16.65 : 16.7,
            frame_p95_ms: isGpui ? 17.1 : isRustWasm ? 17.8 : 19.8,
            dropped_frame_fraction: isGpui ? 0.002 : isRustWasm ? 0.008 : 0.025,
          }
        : {}),
      ...(step.mode === "flood"
        ? {
            dsr_n: 20,
            dsr_lost: 0,
            dsr_p50_ms: isGpui ? 2.1 : isRustWasm ? 3.4 : 6.2,
            dsr_p95_ms: isGpui ? 4.4 : isRustWasm ? 7.8 : 14.5,
            mb_per_s: isGpui ? 95.0 : isRustWasm ? 72.0 : 48.0,
            bytes: 50 * 1024 * 1024,
          }
        : {}),
    };
    return { ...base, ...overrides[`${step.mode}/${step.arm}`] };
  });
}

describe("stage1-ab-bench: interleaving logic", () => {
  it("generates a balanced three-arm cyclic interleaved schedule across all 3 modes with streak <= 1", () => {
    expect(ARMS).toEqual(["gpui", "rust-wasm", "xterm-webgl"]);
    expect(PRIMARY_BASELINE_ARM).toBe("rust-wasm");
    expect(REFERENCE_ARMS).toEqual(["xterm-webgl"]);

    const schedule = buildInterleavedSchedule(MIN_RUNS);
    expect(schedule).toHaveLength(MIN_RUNS * MODES.length * ARMS.length);
    // Iteration 1: gpui -> rust-wasm -> xterm-webgl
    expect(schedule[0]).toEqual({ iteration: 1, mode: "redraw", arm: "gpui" });
    expect(schedule[1]).toEqual({ iteration: 1, mode: "redraw", arm: "rust-wasm" });
    expect(schedule[2]).toEqual({ iteration: 1, mode: "redraw", arm: "xterm-webgl" });
    // Iteration 2 rotates starting arm to rust-wasm
    expect(schedule[9]).toEqual({ iteration: 2, mode: "redraw", arm: "rust-wasm" });
    expect(schedule[10]).toEqual({ iteration: 2, mode: "redraw", arm: "xterm-webgl" });
    expect(schedule[11]).toEqual({ iteration: 2, mode: "redraw", arm: "gpui" });
    // Iteration 3 rotates starting arm to xterm-webgl
    expect(schedule[18]).toEqual({ iteration: 3, mode: "redraw", arm: "xterm-webgl" });
    expect(schedule[19]).toEqual({ iteration: 3, mode: "redraw", arm: "gpui" });
    expect(schedule[20]).toEqual({ iteration: 3, mode: "redraw", arm: "rust-wasm" });

    const records = makeInterleavedRuns();
    for (const mode of MODES) {
      const result = checkInterleaving(records, mode);
      expect(result.ok).toBe(true);
      expect(result.maxStreak).toBe(1);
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

  it("discovers GPUI, rust-wasm, and xterm-webgl renderer PIDs automatically", () => {
    expect(discoverRendererPid("gpui", PS_DISCOVERY, { sessionHint: "sess-gpui-1" })).toBe(2001);
    expect(discoverRendererPid("rust-wasm", PS_DISCOVERY, { parentPid: 3001 })).toBe(3003);
    expect(discoverRendererPid("rust-wasm", PS_DISCOVERY)).toBe(4001);
    expect(discoverRendererPid("xterm-webgl", PS_DISCOVERY, { parentPid: 3001 })).toBe(3003);
    expect(discoverRendererPid("xterm-webgl", PS_DISCOVERY)).toBe(4001);
  });

  it("enforces strict WebKit/renderer PID discovery and never falls back to unready parentPid", () => {
    // Before WebKitWebProcess spawns, only the Tauri parent and NetworkProcess exist -> must return null.
    const psBeforeSpawn = [
      "  101     1 systemd          /sbin/init",
      " 5001   101 waylode          /app/src-tauri/target/release/waylode",
      " 5002  5001 WebKitNetworkPro /usr/lib/x86_64-linux-gnu/webkit2gtk-4.1/WebKitNetworkProcess 10 20",
    ].join("\n");
    expect(discoverRendererPid("xterm-webgl", psBeforeSpawn, { parentPid: 5001 })).toBeNull();

    // Once WebKitWebProcess spawns as a child of the Tauri app, resolve it strictly.
    const psAfterSpawn = [
      psBeforeSpawn,
      " 5003  5001 WebKitWebProcess /usr/lib/x86_64-linux-gnu/webkit2gtk-4.1/WebKitWebProcess 11 21",
    ].join("\n");
    expect(discoverRendererPid("xterm-webgl", psAfterSpawn, { parentPid: 5001 })).toBe(5003);

    // On macOS WKWebView, com.apple.WebKit.WebContent is an XPC service parented to launchd (PID 1).
    // Pre-existing WebContent PIDs in excludePids must be ignored until the new one spawns.
    const psMacBefore = [
      "    1     0 launchd          /sbin/launchd",
      " 4001     1 com.apple.WebKit /System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.WebContent.xpc/Contents/MacOS/com.apple.WebKit.WebContent",
      " 6001     1 waylode          /Applications/Waylode.app/Contents/MacOS/waylode",
    ].join("\n");
    expect(
      discoverRendererPid("xterm-webgl", psMacBefore, {
        parentPid: 6001,
        excludePids: [4001],
        allowUnparentedWebKit: true,
      }),
    ).toBeNull();

    const psMacAfter = [
      psMacBefore,
      " 6099     1 com.apple.WebKit /System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.WebContent.xpc/Contents/MacOS/com.apple.WebKit.WebContent",
    ].join("\n");
    expect(
      discoverRendererPid("xterm-webgl", psMacAfter, {
        parentPid: 6001,
        excludePids: [4001],
        allowUnparentedWebKit: true,
      }),
    ).toBe(6099);
  });
});

describe("stage1-ab-bench: DSR live-readiness handshake & gated Tauri mode", () => {
  it("ignores detached ptyd 1;1R replies and feed_replay silence until live 2;3R CPR arrives", async () => {
    const fakeStdin = new EventEmitter();
    const sent: string[] = [];
    const fakeStdout = {
      write(chunk: string) {
        sent.push(chunk);
        // Probe 1: simulate detached waylode-ptyd cursor_query.rs answering HOME_REPORT (\x1b[1;1R).
        if (sent.length === 1) {
          setTimeout(() => {
            fakeStdin.emit("data", Buffer.from("\u001b[1;1R"));
          }, 2);
        }
        // Probe 2: simulate feed_replay suppressing replies completely.
        // Probe 3: simulate live attached renderer answering the CUP(2,3)+DSR probe.
        if (sent.length === 3) {
          setTimeout(() => {
            fakeStdin.emit("data", Buffer.from("\u001b[2;3R"));
          }, 5);
        }
        return true;
      },
    };

    const result = await waitForLiveDsrReady(fakeStdin, fakeStdout, {
      timeoutMs: 2_000,
      probeIntervalMs: 20,
      settleMs: 15,
    });
    expect(result.ready).toBe(true);
    expect(result.replies).toBeGreaterThanOrEqual(1);
    const probes = sent.filter((chunk) => chunk === "\u001b[2;3H\u001b[6n");
    expect(probes.length).toBeGreaterThanOrEqual(3);
    expect(sent[sent.length - 1]).toBe("\u001b[H");
    // Listener is cleaned up after handshake completes.
    expect(fakeStdin.listenerCount("data")).toBe(0);
  });

  it("times out cleanly when no renderer answers the DSR readiness handshake", async () => {
    const fakeStdin = new EventEmitter();
    const fakeStdout = { write: () => true };
    await expect(
      waitForLiveDsrReady(fakeStdin, fakeStdout, {
        timeoutMs: 80,
        probeIntervalMs: 20,
        settleMs: 10,
      }),
    ).rejects.toThrow(/Timed out after 80ms waiting for live DSR readiness handshake/);
    expect(fakeStdin.listenerCount("data")).toBe(0);
  });

  it("createDsrProbe buffers split CSI cursor replies across arbitrary byte boundaries without dropping or shifting timestamps", async () => {
    const fakeStdin = new EventEmitter();
    const sentProbes: string[] = [];
    let clockMs = 1000;
    const fakeStdout = {
      write(chunk: string) {
        sentProbes.push(chunk);
        return true;
      },
    };

    const probe = createDsrProbe(fakeStdin, fakeStdout, {
      intervalMs: 0,
      drainMs: 50,
      now: () => clockMs,
    });

    // Probe 1 sent at t=1000; reply "\x1b[12;34R" arrives byte-by-byte at t=1015.
    probe.send();
    clockMs = 1015;
    for (const byte of Buffer.from("\u001b[12;34R", "latin1")) {
      fakeStdin.emit("data", Buffer.from([byte]));
    }

    // Probe 2 sent at t=1050; preceded by >1.2 KiB non-DSR noise and split across 3 chunks at t=1062.
    clockMs = 1050;
    probe.send();
    clockMs = 1062;
    fakeStdin.emit("data", Buffer.from(`${"x".repeat(1300)}\u001b[`, "latin1"));
    fakeStdin.emit("data", Buffer.from("24;8", "latin1"));
    fakeStdin.emit("data", Buffer.from("0R", "latin1"));

    // Probe 3 sent at t=1100; reply arrives split with OSC 7700 traffic in between at t=1125.
    clockMs = 1100;
    probe.send();
    clockMs = 1125;
    fakeStdin.emit("data", Buffer.from("\u001b]7700;frames;n=10\u0007\u001b[5;", "latin1"));
    fakeStdin.emit("data", Buffer.from("9R", "latin1"));

    // Drain sends one final probe at t=1200; reply arrives split across 2 chunks at t=1208.
    clockMs = 1200;
    const drainPromise = probe.drain();
    clockMs = 1208;
    fakeStdin.emit("data", Buffer.from("\u001b[1;1", "latin1"));
    fakeStdin.emit("data", Buffer.from("R", "latin1"));

    const lost = await drainPromise;
    expect(lost).toBe(0);
    expect(sentProbes).toEqual(["\u001b[6n", "\u001b[6n", "\u001b[6n", "\u001b[6n"]);
    expect(probe.samples).toEqual([15, 12, 25, 8]);
    expect(fakeStdin.listenerCount("data")).toBe(0);
  });

  it("keeps gated Stage 1 benchmark attach mode inactive by default and parses explicit params including engine", () => {
    expect(parseStage1BenchParams("")).toBeNull();
    expect(parseStage1BenchParams("?wake=1")).toBeNull();
    expect(parseStage1BenchParams("?engine=rust-wasm")).toBeNull();
    expect(parseStage1BenchParams("?stage1BenchSession=")).toBeNull();
    expect(parseStage1BenchParams("?stage1BenchSession=term-42-1&cols=80&rows=24")).toEqual({
      sessionId: "term-42-1",
      cols: 80,
      rows: 24,
      engine: null,
    });
    expect(
      parseStage1BenchParams("?stage1BenchSession=term-42-2&cols=80&rows=24&engine=rust-wasm"),
    ).toEqual({
      sessionId: "term-42-2",
      cols: 80,
      rows: 24,
      engine: "rust-wasm",
    });
    expect(
      parseStage1BenchParams("?stage1BenchSession=term-42-3&engine=xterm-webgl"),
    ).toEqual({
      sessionId: "term-42-3",
      cols: null,
      rows: null,
      engine: "xterm-webgl",
    });
    expect(
      parseStage1BenchParams("?stage1BenchSession=term-42-4&engine=gpui"),
    ).toEqual({
      sessionId: "term-42-4",
      cols: null,
      rows: null,
      engine: null,
    });
  });

  it("queries and parses OSC 7700 observed_engine replies cleanly", async () => {
    expect(parseEngineReplies("\u001b]7700;engine;engine=rust\u0007")).toEqual(["rust"]);
    expect(
      parseEngineReplies("\u001b]7700;frames;n=12;p95=16.70;engine=xterm\u0007"),
    ).toEqual(["xterm"]);
    expect(parseEngineReplies("\u001b]7700;engine;engine=bogus\u0007")).toEqual([]);

    const fakeStdin = new EventEmitter();
    const sent: string[] = [];
    const fakeStdout = {
      write(chunk: string) {
        sent.push(chunk);
        if (chunk === "\u001b]7700;engine\u0007") {
          setTimeout(() => {
            fakeStdin.emit("data", Buffer.from("\u001b]7700;engine;engine=rust\u0007"));
          }, 5);
        }
        return true;
      },
    };
    const observed = await queryObservedEngine(fakeStdin, fakeStdout, { timeoutMs: 500 });
    expect(observed).toBe("rust");
    expect(sent).toEqual(["\u001b]7700;engine\u0007"]);
    expect(fakeStdin.listenerCount("data")).toBe(0);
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

  it("accepts active macOS Metal and Linux Wayland/X11 surfaces with accurate GPU verification", () => {
    expect(
      checkLiveDisplayEnvironment({ platform: "darwin", env: {}, hasWindowServer: true }),
    ).toEqual({
      ok: true,
      surface: "macos-metal",
      live_display_verified: true,
      renderer_backend: "macos-metal",
      software_renderer_detected: false,
    });
    // Missing Linux probe tools fail closed on live_display_verified rather than assuming a hardware GPU.
    expect(
      checkLiveDisplayEnvironment({ platform: "linux", env: { WAYLAND_DISPLAY: "wayland-0" } }),
    ).toEqual({
      ok: true,
      surface: "linux-wayland",
      live_display_verified: false,
      renderer_backend: "unverified",
      software_renderer_detected: false,
    });
    expect(
      checkLiveDisplayEnvironment({ platform: "linux", env: { DISPLAY: ":0" } }),
    ).toEqual({
      ok: true,
      surface: "linux-x11",
      live_display_verified: false,
      renderer_backend: "unverified",
      software_renderer_detected: false,
    });

    // Confirmed hardware GPU on Linux sets live_display_verified: true even when lavapipe is co-installed.
    const multiGpuVulkan = [
      "Devices:",
      "GPU0:",
      "  deviceType = PHYSICAL_DEVICE_TYPE_DISCRETE_GPU",
      "  deviceName = NVIDIA GeForce RTX 4090",
      "GPU1:",
      "  deviceType = PHYSICAL_DEVICE_TYPE_CPU",
      "  deviceName = llvmpipe (LLVM 15.0.7, 256 bits)",
    ].join("\n");
    const hwGlx = [
      "direct rendering: Yes",
      "OpenGL renderer string: NVIDIA GeForce RTX 4090/PCIe/SSE2",
    ].join("\n");
    expect(
      checkLiveDisplayEnvironment({
        platform: "linux",
        env: { DISPLAY: ":0" },
        psOutput: "  100 Xorg /usr/lib/xorg/Xorg :0 -seat seat0",
        vulkaninfoOutput: multiGpuVulkan,
        glxinfoOutput: hwGlx,
      }),
    ).toEqual({
      ok: true,
      surface: "linux-x11",
      live_display_verified: true,
      renderer_backend: "vulkan:NVIDIA GeForce RTX 4090 / opengl:NVIDIA GeForce RTX 4090/PCIe/SSE2",
      software_renderer_detected: false,
    });
  });

  it("rejects Linux Xvfb displays and software Vulkan/OpenGL drivers by default", () => {
    const xvfbPs = " 4123 Xvfb /usr/bin/Xvfb :99 -screen 0 1280x720x24";
    const xvfbCheck = checkLiveDisplayEnvironment({
      platform: "linux",
      env: { DISPLAY: ":99" },
      psOutput: xvfbPs,
    });
    expect(xvfbCheck.ok).toBe(false);
    expect(xvfbCheck.surface).toBe("linux-xvfb-software");
    expect(xvfbCheck.live_display_verified).toBe(false);
    expect(xvfbCheck.software_renderer_detected).toBe(true);
    expect(xvfbCheck.reason).toContain("Xvfb");

    const xdpyinfoCheck = checkLiveDisplayEnvironment({
      platform: "linux",
      env: { DISPLAY: ":99.0" },
      xdpyinfoOutput: "name of display: :99.0\nvendor string: X.Org Virtual Framebuffer (Xvfb)\n",
    });
    expect(xdpyinfoCheck.ok).toBe(false);
    expect(xdpyinfoCheck.software_renderer_detected).toBe(true);

    const xauthCheck = checkLiveDisplayEnvironment({
      platform: "linux",
      env: { DISPLAY: ":99", XAUTHORITY: "/tmp/xvfb-run.abc123/Xauthority" },
    });
    expect(xauthCheck.ok).toBe(false);
    expect(xauthCheck.software_renderer_detected).toBe(true);

    const lavapipeVulkan = [
      "GPU0:",
      "  deviceType = PHYSICAL_DEVICE_TYPE_CPU",
      "  deviceName = llvmpipe (LLVM 15.0.7, 256 bits)",
      "  driverName = lavapipe",
    ].join("\n");
    const vulkanCheck = checkLiveDisplayEnvironment({
      platform: "linux",
      env: { DISPLAY: ":99" },
      vulkaninfoOutput: lavapipeVulkan,
    });
    expect(vulkanCheck.ok).toBe(false);
    expect(vulkanCheck.live_display_verified).toBe(false);
    expect(vulkanCheck.software_renderer_detected).toBe(true);
    expect(vulkanCheck.reason).toContain("llvmpipe");

    for (const driver of ["llvmpipe", "softpipe", "swrast", "SwiftShader"]) {
      const glxCheck = checkLiveDisplayEnvironment({
        platform: "linux",
        env: { DISPLAY: ":0" },
        glxinfoOutput: `Accelerated: no\nOpenGL renderer string: ${driver} (LLVM 15)\n`,
      });
      expect(glxCheck.ok).toBe(false);
      expect(glxCheck.live_display_verified).toBe(false);
      expect(glxCheck.software_renderer_detected).toBe(true);
      expect(glxCheck.reason).toContain(driver);
    }

    const envSwCheck = checkLiveDisplayEnvironment({
      platform: "linux",
      env: { DISPLAY: ":0", LIBGL_ALWAYS_SOFTWARE: "1" },
    });
    expect(envSwCheck.ok).toBe(false);
    expect(envSwCheck.live_display_verified).toBe(false);
    expect(envSwCheck.software_renderer_detected).toBe(true);
    expect(envSwCheck.reason).toContain("LIBGL_ALWAYS_SOFTWARE=1");
  });

  it("allows diagnostic runs under --allow-software-display while marking provenance unverified", () => {
    const cli = parseCliArgs(["--runs", "7", "--allow-software-display"]);
    expect(cli.allowSoftwareDisplay).toBe("true");

    const allowed = checkLiveDisplayEnvironment({
      platform: "linux",
      env: { DISPLAY: ":99" },
      allowSoftwareDisplay: true,
      psOutput: " 4123 Xvfb /usr/bin/Xvfb :99 -screen 0 1280x720x24",
      vulkaninfoOutput: "GPU0:\n  deviceType = PHYSICAL_DEVICE_TYPE_CPU\n  deviceName = llvmpipe\n",
    });
    expect(allowed.ok).toBe(true);
    expect(allowed.surface).toBe("linux-xvfb-software");
    expect(allowed.live_display_verified).toBe(false);
    expect(allowed.software_renderer_detected).toBe(true);
    expect(allowed.renderer_backend).toContain("llvmpipe");
    expect(allowed.renderer_backend).toContain("Xvfb");

    // Completely headless Linux still fails closed even with --allow-software-display.
    expect(
      checkLiveDisplayEnvironment({ platform: "linux", env: {}, allowSoftwareDisplay: true }).ok,
    ).toBe(false);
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

  it("passes when release interleaved live-window metrics beat or match rust-wasm and emits xterm-webgl reference ratios", () => {
    const verdict = evaluateStage1Verdict(baseLiveInput());
    expect(verdict.status).toBe("pass");
    expect(verdict.decided).toBe(true);
    expect(verdict.passed).toBe(true);
    expect(verdict.primary_baseline).toBe("rust-wasm");
    expect(verdict.reference_arms).toEqual(["xterm-webgl"]);
    expect(verdict.reasons).toEqual([]);
    expect(verdict.comparisons.redraw_dsr_p95_ms.gpui_median).toBe(3.1);
    expect(verdict.comparisons.redraw_dsr_p95_ms.rust_wasm_median).toBe(5.2);
    expect(verdict.comparisons.redraw_dsr_p95_ms.xterm_webgl_median).toBe(9.4);
    expect(verdict.comparisons.redraw_dsr_p95_ms.ratio).toBeCloseTo(3.1 / 5.2, 4);
    expect(verdict.comparisons.redraw_dsr_p95_ms.ratio_vs_rust_wasm).toBeCloseTo(3.1 / 5.2, 4);
    expect(verdict.comparisons.redraw_dsr_p95_ms.ratio_vs_xterm_webgl).toBeCloseTo(3.1 / 9.4, 4);
  });

  it("fails closed as undecided on observed_engine mismatch or missing verification", () => {
    // Silent fallback: rust-wasm arm observed xterm
    const silentFallback = evaluateStage1Verdict({
      ...baseLiveInput(),
      runs: makeInterleavedRuns({ "redraw/rust-wasm": { observed_engine: "xterm" } }),
    });
    expect(silentFallback.status).toBe("undecided");
    expect(silentFallback.decided).toBe(false);
    expect(silentFallback.passed).toBe(false);
    expect(silentFallback.reasons.join(" ")).toContain("engine mismatch on rust-wasm");
    expect(silentFallback.reasons.join(" ")).toContain("observed 'xterm' instead of 'rust'");

    // Reverse mismatch: xterm-webgl arm observed rust
    const reverseMismatch = evaluateStage1Verdict({
      ...baseLiveInput(),
      runs: makeInterleavedRuns({ "flood/xterm-webgl": { observed_engine: "rust" } }),
    });
    expect(reverseMismatch.status).toBe("undecided");
    expect(reverseMismatch.decided).toBe(false);
    expect(reverseMismatch.passed).toBe(false);
    expect(reverseMismatch.reasons.join(" ")).toContain("engine mismatch on xterm-webgl");
    expect(reverseMismatch.reasons.join(" ")).toContain("observed 'rust' instead of 'xterm'");

    // Unverified: observed_engine missing
    const unverified = evaluateStage1Verdict({
      ...baseLiveInput(),
      runs: makeInterleavedRuns({ "idle/rust-wasm": { observed_engine: null } }),
    });
    expect(unverified.status).toBe("undecided");
    expect(unverified.decided).toBe(false);
    expect(unverified.reasons.join(" ")).toContain("unverified engine on rust-wasm");
  });

  it("gates GPUI primarily against rust-wasm even when GPUI still beats xterm-webgl", () => {
    // GPUI DSR p95 (6.5 ms) beats xterm-webgl (9.4 ms) but is worse than rust-wasm (5.2 ms).
    // GPUI flood (60 MiB/s) beats xterm-webgl (48 MiB/s) but is lower than rust-wasm (72 MiB/s).
    const regressedVsRust = evaluateStage1Verdict({
      ...baseLiveInput(),
      runs: makeInterleavedRuns({
        "redraw/gpui": { dsr_p95_ms: 6.5 },
        "flood/gpui": { mb_per_s: 60.0 },
      }),
    });
    expect(regressedVsRust.status).toBe("fail");
    expect(regressedVsRust.decided).toBe(true);
    expect(regressedVsRust.passed).toBe(false);
    const joined = regressedVsRust.reasons.join("\n");
    expect(joined).toContain("rust-wasm");
    expect(joined).toContain("DSR p95");
    expect(joined).toContain("flood throughput");
    expect(regressedVsRust.comparisons.redraw_dsr_p95_ms.ratio_vs_rust_wasm).toBeGreaterThan(1);
    expect(regressedVsRust.comparisons.redraw_dsr_p95_ms.ratio_vs_xterm_webgl).toBeLessThan(1);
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

    const missingFloodRss = evaluateStage1Verdict({
      ...baseLiveInput(),
      runs: makeInterleavedRuns({ "flood/gpui": { rss_mib: null } }),
    });
    expect(missingFloodRss.passed).toBe(false);
    expect(missingFloodRss.decided).toBe(false);
    expect(missingFloodRss.reasons.join(" ")).toContain("flood_rss_mib");

    const blocked = makeInterleavedRuns().sort((a, b) => a.arm.localeCompare(b.arm)).map((r, i) => ({
      ...r,
      at: new Date(Date.UTC(2026, 11, 18, 0, 0, i)).toISOString(),
    }));
    const notInterleaved = evaluateStage1Verdict({ ...baseLiveInput(), runs: blocked });
    expect(notInterleaved.passed).toBe(false);
    expect(notInterleaved.reasons.join(" ")).toContain("not interleaved");

    // Software-rendered --allow-software-display runs must never pass Stage 1.
    const softwareDisplay = evaluateStage1Verdict({
      ...baseLiveInput(),
      platform: "linux",
      arch: "x64",
      display_surface: "linux-xvfb-software",
      live_display_verified: false,
      renderer_backend: "vulkan:llvmpipe (Xvfb DISPLAY=:99)",
      software_renderer_detected: true,
    });
    expect(softwareDisplay.status).toBe("undecided");
    expect(softwareDisplay.decided).toBe(false);
    expect(softwareDisplay.passed).toBe(false);
    expect(softwareDisplay.reasons.join(" ")).toContain("linux-xvfb-software");
  });

  it("returns undecided when calibrated idle frame_period_ms diverges by >25% and preserves pass/fail within parity", () => {
    expect(MAX_CADENCE_RATIO).toBe(1.25);

    // 48.00 ms GPUI software Vulkan floor vs 16.00 ms xterm-webgl rAF -> 3.00x > 1.25x -> undecided.
    const mismatched = evaluateStage1Verdict({
      ...baseLiveInput(),
      runs: makeInterleavedRuns({
        "redraw/gpui": { frame_period_ms: 48.0, frame_p95_ms: 48.43 },
        "redraw/xterm-webgl": { frame_period_ms: 16.0, frame_p95_ms: 28.0 },
      }),
    });
    expect(mismatched.status).toBe("undecided");
    expect(mismatched.decided).toBe(false);
    expect(mismatched.passed).toBe(false);
    expect(mismatched.reasons.join(" ")).toContain("frame_period_ms");
    expect(mismatched.reasons.join(" ")).toContain("3.00x");

    // Reverse direction (16.00 ms vs 48.00 ms) also fails closed as undecided.
    const reverseMismatch = evaluateStage1Verdict({
      ...baseLiveInput(),
      runs: makeInterleavedRuns({
        "redraw/gpui": { frame_period_ms: 16.0 },
        "redraw/xterm-webgl": { frame_period_ms: 48.0 },
      }),
    });
    expect(reverseMismatch.status).toBe("undecided");
    expect(reverseMismatch.decided).toBe(false);

    // Exact 1.25x boundary (20.00 ms vs 16.00 ms) is permitted and still decides pass/fail.
    const atBoundaryPass = evaluateStage1Verdict({
      ...baseLiveInput(),
      runs: makeInterleavedRuns({
        "redraw/gpui": { frame_period_ms: 20.0, frame_p95_ms: 19.5 },
        "redraw/rust-wasm": { frame_period_ms: 16.0, frame_p95_ms: 19.8 },
        "redraw/xterm-webgl": { frame_period_ms: 16.0, frame_p95_ms: 19.8 },
      }),
    });
    expect(atBoundaryPass.status).toBe("pass");
    expect(atBoundaryPass.decided).toBe(true);

    const aboveBoundary = evaluateStage1Verdict({
      ...baseLiveInput(),
      runs: makeInterleavedRuns({
        "redraw/gpui": { frame_period_ms: 20.1 },
        "redraw/xterm-webgl": { frame_period_ms: 16.0 },
      }),
    });
    expect(aboveBoundary.status).toBe("undecided");
    expect(aboveBoundary.decided).toBe(false);

    // The primary rust-wasm baseline is held to the same cadence limit as the reference arm.
    const rustMismatch = evaluateStage1Verdict({
      ...baseLiveInput(),
      runs: makeInterleavedRuns({ "redraw/rust-wasm": { frame_period_ms: 8.33 } }),
    });
    expect(rustMismatch.status).toBe("undecided");
    expect(rustMismatch.reasons.join(" ")).toContain("gpui (16.67 ms) and rust-wasm (8.33 ms)");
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

  it("fails closed on individual regressions in redraw_main_thread_cpu_s, flood_dsr_p95_ms, and flood_rss_mib", () => {
    const mainCpuRegressed = evaluateStage1Verdict({
      ...baseLiveInput(),
      runs: makeInterleavedRuns({
        "redraw/gpui": { main_thread_cpu_s: 6.5 },
      }),
    });
    expect(mainCpuRegressed.status).toBe("fail");
    expect(mainCpuRegressed.decided).toBe(true);
    expect(mainCpuRegressed.passed).toBe(false);
    expect(mainCpuRegressed.reasons.join("\n")).toContain("redraw main-thread CPU");

    const floodDsrRegressed = evaluateStage1Verdict({
      ...baseLiveInput(),
      runs: makeInterleavedRuns({
        "flood/gpui": { dsr_p95_ms: 25.0 },
      }),
    });
    expect(floodDsrRegressed.status).toBe("fail");
    expect(floodDsrRegressed.decided).toBe(true);
    expect(floodDsrRegressed.passed).toBe(false);
    expect(floodDsrRegressed.reasons.join("\n")).toContain("flood DSR p95");

    const floodRssRegressed = evaluateStage1Verdict({
      ...baseLiveInput(),
      runs: makeInterleavedRuns({
        "flood/gpui": { rss_mib: 210.0 },
      }),
    });
    expect(floodRssRegressed.status).toBe("fail");
    expect(floodRssRegressed.decided).toBe(true);
    expect(floodRssRegressed.passed).toBe(false);
    expect(floodRssRegressed.reasons.join("\n")).toContain("flood resident memory");

    // Each value beats xterm-webgl but loses to rust-wasm, so the primary baseline must fail it.
    const regressedVsRust = evaluateStage1Verdict({
      ...baseLiveInput(),
      runs: makeInterleavedRuns({
        "redraw/gpui": { main_thread_cpu_s: 3.0 },
        "flood/gpui": { dsr_p95_ms: 10.0, rss_mib: 130.0 },
      }),
    });
    expect(regressedVsRust.status).toBe("fail");
    const joined = regressedVsRust.reasons.join("\n");
    expect(joined).toContain("redraw main-thread CPU (3.000 s) exceeds rust-wasm");
    expect(joined).toContain("flood DSR p95 latency (10.00 ms) is worse than rust-wasm");
    expect(joined).toContain("flood resident memory (130.00 MiB) exceeds rust-wasm");
  });

  it("rejects under-sampled non-idle runs (such as dsr_n: 1) and honors min_dsr_samples override", () => {
    const singleSampleFlood = evaluateStage1Verdict({
      ...baseLiveInput(),
      runs: makeInterleavedRuns({ "flood/xterm-webgl": { dsr_n: 1 } }),
    });
    expect(singleSampleFlood.status).toBe("undecided");
    expect(singleSampleFlood.decided).toBe(false);
    expect(singleSampleFlood.passed).toBe(false);
    expect(singleSampleFlood.reasons.join(" ")).toContain(`fewer than ${MIN_DSR_SAMPLES} DSR samples`);

    const underSampledRedraw = evaluateStage1Verdict({
      ...baseLiveInput(),
      runs: makeInterleavedRuns({ "redraw/gpui": { dsr_n: MIN_DSR_SAMPLES - 1 } }),
    });
    expect(underSampledRedraw.status).toBe("undecided");
    expect(underSampledRedraw.passed).toBe(false);
    expect(underSampledRedraw.reasons.join(" ")).toContain(`fewer than ${MIN_DSR_SAMPLES} DSR samples`);

    // Explicit lower override allows single-sample runs when requested by a test harness.
    const loweredFloor = evaluateStage1Verdict({
      ...baseLiveInput(),
      min_dsr_samples: 1,
      runs: makeInterleavedRuns({ "flood/xterm-webgl": { dsr_n: 1 } }),
    });
    expect(loweredFloor.status).toBe("pass");
    expect(loweredFloor.passed).toBe(true);

    // Explicit higher override rejects flood runs with dsr_n: 20.
    const raisedFloor = evaluateStage1Verdict({
      ...baseLiveInput(),
      min_dsr_samples: 25,
    });
    expect(raisedFloor.status).toBe("undecided");
    expect(raisedFloor.passed).toBe(false);
    expect(raisedFloor.reasons.join(" ")).toContain("fewer than 25 DSR samples");
  });

  it("renders unified three-arm JSON and Markdown reports with spread tables, ratios, DSR n column, renderer provenance, and plain GPUI tradeoffs", () => {
    const report = buildUnifiedReport({
      ...baseLiveInput(),
      renderer_backend: "macos-metal",
      software_renderer_detected: false,
    });
    expect(report.schema_version).toBe(2);
    expect(report.renderer_backend).toBe("macos-metal");
    expect(report.software_renderer_detected).toBe(false);
    expect(report.arms).toEqual(["gpui", "rust-wasm", "xterm-webgl"]);
    expect(report.primary_baseline).toBe("rust-wasm");
    expect(report.reference_arms).toEqual(["xterm-webgl"]);
    expect(report.verdict.passed).toBe(true);
    expect(report.summary.rss_mib.gpui?.median).toBe(38.5);
    expect(report.summary.rss_mib["xterm-webgl"]?.median).toBe(142);
    expect(report.summary.flood_rss_mib.gpui?.median).toBe(38.5);
    expect(report.summary.flood_rss_mib["xterm-webgl"]?.median).toBe(142);
    expect(report.gpui_tradeoffs.strengths.length).toBeGreaterThanOrEqual(4);
    expect(report.gpui_tradeoffs.weaknesses.length).toBeGreaterThanOrEqual(7);

    const md = renderMarkdownReport(report);
    expect(md).toContain("| Metric | Arm | N | min | p25 | median | p75 | iqr | p95 | max |");
    expect(md).toContain("Redraw resident memory RSS (MiB)");
    expect(md).toContain("Flood resident memory RSS (MiB)");
    expect(md).toContain(
      "| Iter | Mode | Arm | Engine | PID | Wall (s) | Main CPU (s) | Proc CPU (s) | RSS (MiB) | Idle CPU (%) | Frame p95 (ms) | Paint n | DSR p95 (ms) | DSR n | Flood (MiB/s) |",
    );
    expect(md).toContain("`rust-wasm`");
    expect(md).toContain("`xterm-webgl`");
    expect(md).toContain("`gpui / rust-wasm`");
    expect(md).toContain("`gpui / xterm-webgl`");
    expect(md).toContain("| Iter | Mode | Arm | Engine |");
    expect(md).toContain("**PASS**");
    // Verify per-run DSR n values for redraw (60), flood (20), and idle (n/a).
    const perRunLines = md.split("\n").filter((line) => line.startsWith("| 1 | "));
    const redrawRow = perRunLines.find((line) => line.includes("| redraw | `gpui` |"));
    const floodRow = perRunLines.find((line) => line.includes("| flood | `gpui` |"));
    const idleRow = perRunLines.find((line) => line.includes("| idle | `gpui` |"));
    expect(redrawRow).toContain("| 3.10 | 60 | n/a |");
    expect(floodRow).toContain("| 4.40 | 20 | 95.00 |");
    expect(idleRow).toContain("| n/a | n/a | n/a |");
    expect(md).toContain("Renderer**: `macos-metal` | Software renderer detected: `false`");
    // Verify plain-language GPUI strengths and weaknesses are present verbatim.
    for (const s of STAGE1_GPUI_TRADEOFFS.strengths) expect(md).toContain(s);
    for (const w of STAGE1_GPUI_TRADEOFFS.weaknesses) expect(md).toContain(w);
    expect(md).toContain("crates/waylode-term");
    expect(md).toContain("15.6 ms");
    expect(md).toContain("AccessKit");
    expect(md).toContain("EntityInputHandler");
    expect(md).toContain("packages/waylode-core");
    expect(md).toContain("vendored Tauri fork");
    expect(md).toContain("Windows waylode-ptyd transport gap");
  });

  it("re-summarizes the committed Linux Xvfb baseline as UNDECIDED with exit code 2", () => {
    const workDir = mkdtempSync(path.join(tmpdir(), "stage1-ab-summarize-"));
    const jsonOut = path.join(workDir, "report.json");
    const mdOut = path.join(workDir, "report.md");
    const baselinePath = path.join(REPO_ROOT, "docs", "perf-data", "stage1-ab-gpui-vs-xterm.json");
    const scriptPath = path.join(REPO_ROOT, "scripts", "stage1-ab-bench.mjs");
    try {
      let exitCode = 0;
      let stdout = "";
      try {
        stdout = execFileSync(
          process.execPath,
          [scriptPath, "--summarize", baselinePath, "--json-out", jsonOut, "--md-out", mdOut],
          { encoding: "utf8" },
        );
      } catch (err) {
        const execErr = err as { status?: number; stdout?: string };
        exitCode = execErr.status ?? 1;
        stdout = String(execErr.stdout ?? "");
      }
      expect(exitCode).toBe(2);
      const verdict = JSON.parse(stdout) as { status: string; decided: boolean; passed: boolean; reasons: string[] };
      expect(verdict.status).toBe("undecided");
      expect(verdict.decided).toBe(false);
      expect(verdict.passed).toBe(false);
      expect(verdict.reasons.join(" ")).toContain("linux-xvfb-software");
      expect(verdict.reasons.join(" ")).toContain("frame_period_ms");
    } finally {
      rmSync(workDir, { recursive: true, force: true });
    }
  });

  it("summarizes legacy two-arm records safely as undecided with a clear schema note", () => {
    const legacyRuns = makeInterleavedRuns()
      .filter((r) => r.arm !== "rust-wasm")
      .map(({ observed_engine: _ignored, ...rest }) => rest);
    const report = buildUnifiedReport({
      ...baseLiveInput(),
      runs: legacyRuns,
    });
    expect(report.verdict.status).toBe("undecided");
    expect(report.verdict.passed).toBe(false);
    expect(report.schema_note).toContain("Legacy two-arm input detected");
    const md = renderMarkdownReport(report);
    expect(md).toContain("> **Schema note**:");
  });

  it("rejects --xterm-browser for the rust-wasm arm with an actionable error message", () => {
    expect(() => validateLiveSuiteOptions({ xtermBrowser: "true" }, ARMS)).toThrow(
      /Cannot use --xterm-browser with the 'rust-wasm' arm/,
    );
    expect(() =>
      validateLiveSuiteOptions({ xtermBrowser: "/usr/bin/google-chrome" }, ARMS),
    ).toThrow(/startXtermWebglBridge/);

    const scriptPath = path.join(REPO_ROOT, "scripts", "stage1-ab-bench.mjs");
    let caught: { status?: number; stderr?: string } | null = null;
    try {
      execFileSync(process.execPath, [scriptPath, "--xterm-browser"], {
        encoding: "utf8",
        stdio: ["ignore", "pipe", "pipe"],
      });
    } catch (err) {
      caught = err as { status?: number; stderr?: string };
    }
    expect(caught).not.toBeNull();
    expect(caught?.status).not.toBe(0);
    expect(caught?.stderr).toContain("rust-wasm");
    expect(caught?.stderr).toContain("--xterm-browser");
  });
});

describe("stage1-ab-bench: flood payload event-loop yielding", () => {
  it("yields periodically during synchronous blocking writes so interval DSR timers can fire", async () => {
    const emitter = new EventEmitter();
    let writtenBytes = 0;
    let writeCount = 0;
    const fakeBlockingTty = {
      write(chunk: string) {
        writtenBytes += Buffer.byteLength(chunk);
        writeCount += 1;
        // Simulate a blocking Unix TTY write every 200 lines (~17 KiB) while still returning true.
        if (writeCount % 200 === 0) {
          const until = performance.now() + 2;
          while (performance.now() < until) {
            // Busy-wait to mimic synchronous kernel TTY write latency.
          }
        }
        return true;
      },
      once(event: string, listener: () => void) {
        return emitter.once(event, listener);
      },
    };

    let timerTicks = 0;
    const timer = setInterval(() => {
      timerTicks += 1;
    }, 5);

    try {
      const targetBytes = FLOOD_YIELD_CHUNK_BYTES * 6;
      const result = await writeFloodPayload(fakeBlockingTty, targetBytes);
      expect(result.bytes).toBeGreaterThanOrEqual(targetBytes);
      expect(result.bytes).toBe(writtenBytes);
      expect(result.yields).toBeGreaterThanOrEqual(5);
      expect(timerTicks).toBeGreaterThanOrEqual(2);
    } finally {
      clearInterval(timer);
    }
  });

  it("awaits drain when stdout.write returns false under backpressure", async () => {
    const emitter = new EventEmitter();
    let writtenBytes = 0;
    let writeCount = 0;
    let drainCount = 0;
    const backpressuredStream = {
      write(chunk: string) {
        writtenBytes += Buffer.byteLength(chunk);
        writeCount += 1;
        if (writeCount % 50 === 0) {
          setImmediate(() => {
            drainCount += 1;
            emitter.emit("drain");
          });
          return false;
        }
        return true;
      },
      once(event: string, listener: () => void) {
        return emitter.once(event, listener);
      },
    };

    const targetBytes = 32 * 1024;
    const result = await writeFloodPayload(backpressuredStream, targetBytes, {
      yieldEveryBytes: FLOOD_YIELD_CHUNK_BYTES,
    });
    expect(result.bytes).toBeGreaterThanOrEqual(targetBytes);
    expect(result.bytes).toBe(writtenBytes);
    expect(drainCount).toBeGreaterThan(0);
  });
});

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

function findBuiltPtydBinary(): string | null {
  if (process.platform === "win32") return null;
  const candidates = [
    process.env.WAYLODE_PTYD_BIN,
    path.join(REPO_ROOT, "src-tauri", "target", "release", "waylode-ptyd"),
    path.join(REPO_ROOT, "src-tauri", "target", "debug", "waylode-ptyd"),
  ];
  for (const candidate of candidates) {
    if (candidate && existsSync(candidate)) return candidate;
  }
  return null;
}

/**
 * Opens a minimal RFC 6455 WebSocket upgrade request to the local
 * `startXtermWebglBridge` HTTP server and resolves once the 101 Switching
 * Protocols response arrives.
 */
function openBridgeWebSocket(
  port: number,
  sessionId: string,
): Promise<{ socket: import("node:net").Socket; closed: Promise<void> }> {
  return new Promise((resolve, reject) => {
    const socket = createConnection({ host: "127.0.0.1", port });
    const key = randomBytes(16).toString("base64");
    const closed = new Promise<void>((res) => {
      socket.once("close", () => res());
    });
    let upgraded = false;
    let buf = "";

    socket.once("connect", () => {
      socket.write(
        `GET /ws?session=${encodeURIComponent(sessionId)} HTTP/1.1\r\n` +
          `Host: 127.0.0.1:${port}\r\n` +
          "Upgrade: websocket\r\n" +
          "Connection: Upgrade\r\n" +
          `Sec-WebSocket-Key: ${key}\r\n` +
          "Sec-WebSocket-Version: 13\r\n\r\n",
      );
    });

    const onData = (chunk: Buffer) => {
      if (upgraded) return;
      buf += chunk.toString("latin1");
      if (buf.includes("\r\n\r\n")) {
        upgraded = true;
        socket.off("data", onData);
        if (!buf.startsWith("HTTP/1.1 101")) {
          socket.destroy();
          reject(new Error(`Unexpected WebSocket upgrade response: ${buf.split("\r\n")[0]}`));
          return;
        }
        resolve({ socket, closed });
      }
    };
    socket.on("data", onData);
    socket.once("error", (err) => {
      if (!upgraded) reject(err);
    });
  });
}

describe("stage1-ab-bench: single-client handoff & arm error surfacing", () => {
  it("fails fast with exit code and captured stderr when a renderer exits before resultFile appears", async () => {
    const workDir = mkdtempSync(path.join(tmpdir(), "stage1-ab-proc-"));
    const resultFile = path.join(workDir, "never-created.json");
    const proc = spawn(
      process.execPath,
      [
        "-e",
        'process.stderr.write("failed to connect to waylode-ptyd: Another Waylode window is connected\\n"); process.exit(1);',
      ],
      { stdio: ["ignore", "ignore", "pipe"] },
    );
    const monitor = createChildProcessMonitor(proc, "waylode-gpui-term");
    try {
      await expect(
        waitForFileOrAbort(resultFile, 5_000, { processMonitor: monitor }),
      ).rejects.toThrow(/waylode-gpui-term exited unexpectedly \(exit code 1\)[\s\S]*Another Waylode window is connected/);
    } finally {
      await terminateChildProcess(proc);
      rmSync(workDir, { recursive: true, force: true });
    }
  });

  it("rejects clean exit code 0 before resultFile appears and samples live renderer telemetry safely", async () => {
    const workDir = mkdtempSync(path.join(tmpdir(), "stage1-ab-lifecycle-"));
    const missingFile = path.join(workDir, "missing.json");
    const readyFile = path.join(workDir, "ready.json");

    // A renderer that exits early with code 0 before resultFile appears must fail fast
    // rather than returning and crashing sampleProcessTelemetry on a dead PID.
    const exitingProc = spawn(process.execPath, ["-e", "process.exit(0);"], {
      stdio: ["ignore", "ignore", "pipe"],
    });
    const exitingMonitor = createChildProcessMonitor(exitingProc, "waylode-gpui-term");

    // A renderer kept alive until after resultFile appears allows sampleProcessTelemetry to succeed.
    const liveProc = spawn(process.execPath, ["-e", "setInterval(() => {}, 1000);"], {
      stdio: ["ignore", "ignore", "pipe"],
    });
    const liveMonitor = createChildProcessMonitor(liveProc, "waylode-gpui-term");

    try {
      await expect(
        waitForFileOrAbort(missingFile, 5_000, { processMonitor: exitingMonitor }),
      ).rejects.toThrow(/waylode-gpui-term exited unexpectedly \(exit code 0\)/);

      setTimeout(() => writeFileSync(readyFile, '{"wall_s":0.1}\n', "utf8"), 40);
      await waitForFileOrAbort(readyFile, 5_000, { processMonitor: liveMonitor });

      if (process.platform === "linux" || process.platform === "darwin") {
        const telemetry = sampleProcessTelemetry(liveProc.pid as number);
        expect(telemetry.totalCpuS).toBeGreaterThanOrEqual(0);
        expect(telemetry.rssMib).not.toBeNull();
      }
    } finally {
      await terminateChildProcess(exitingProc);
      await terminateChildProcess(liveProc);
      rmSync(workDir, { recursive: true, force: true });
    }
  });

  it("escalates SIGTERM to SIGKILL when a renderer process ignores SIGTERM", async () => {
    const proc = spawn(
      process.execPath,
      ["-e", 'process.on("SIGTERM", () => {}); setInterval(() => {}, 1000);'],
      { stdio: "ignore" },
    );
    // Give Node a moment to register the SIGTERM handler.
    await new Promise((resolve) => setTimeout(resolve, 100));
    await terminateChildProcess(proc, { sigtermTimeoutMs: 150, sigkillTimeoutMs: 2_000 });
    expect(proc.exitCode !== null || proc.signalCode !== null).toBe(true);
  });

  it.runIf(process.platform !== "win32")(
    "enforces single-client handoff and logs bridge connect errors over a PROTOCOL 6 Unix socket",
    async () => {
      const workDir = mkdtempSync(path.join(tmpdir(), "stage1-ab-mock-ptyd-"));
      const socketPath = path.join(workDir, PTYD_SOCKET_NAME);
      const sessions = new Set<string>();
      const attachedSessions: string[] = [];
      const killedSessions: string[] = [];
      let activeClient: import("node:net").Socket | null = null;

      const server = createNetServer((conn) => {
        const decoder = new PtydFrameDecoder();
        conn.on("data", (chunk) => {
          for (const { header } of decoder.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(chunk))) {
            const id = header.id as number;
            if (header.op === "hello") {
              if (activeClient && activeClient !== conn) {
                conn.write(
                  encodePtydFrame({
                    kind: "reply",
                    id,
                    error: "Another Waylode window is connected to this terminal host.",
                  }),
                );
                conn.end();
                continue;
              }
              activeClient = conn;
              conn.write(
                encodePtydFrame({
                  kind: "reply",
                  id,
                  ok: { protocol: PTYD_PROTOCOL, build: "test", pid: process.pid, sessions: sessions.size },
                }),
              );
            } else if (header.op === "spawn") {
              const req = header.request as { session_id: string };
              sessions.add(req.session_id);
              conn.write(encodePtydFrame({ kind: "reply", id, ok: { session: req.session_id } }));
            } else if (header.op === "attach") {
              attachedSessions.push(String(header.session));
              conn.write(encodePtydFrame({ kind: "reply", id, ok: { attached: true } }));
            } else if (header.op === "kill") {
              const sid = String(header.session);
              sessions.delete(sid);
              killedSessions.push(sid);
              conn.write(encodePtydFrame({ kind: "reply", id, ok: { killed: true } }));
            }
          }
        });
        conn.on("close", () => {
          if (activeClient === conn) activeClient = null;
        });
      });

      await new Promise<void>((resolve) => server.listen(socketPath, () => resolve()));
      const bridge = await startXtermWebglBridge(socketPath, 80, 24);
      const stderrSpy = vi.spyOn(process.stderr, "write").mockImplementation(() => true);
      let controlClient: PtydUnixClient | null = null;

      try {
        controlClient = await PtydUnixClient.connect(socketPath, "stage1-ab-controller");
        const sessionId = "handoff-mock-session";
        await controlClient.request({
          op: "spawn",
          request: { session_id: sessionId },
        });

        // While controlClient is held open, a second client is rejected.
        await expect(PtydUnixClient.connect(socketPath, "second-client")).rejects.toThrow(
          /Another Waylode window is connected to this terminal host\./,
        );

        // Bridge connect attempt while controlClient is open logs to stderr and notifies onError.
        const bridgeErrorPromise = new Promise<Error>((resolve) => {
          const unsub = bridge.onError((err) => {
            unsub();
            resolve(err);
          });
        });
        const rejectedWs = await openBridgeWebSocket(bridge.port, sessionId);
        const bridgeErr = await bridgeErrorPromise;
        await rejectedWs.closed;
        expect(bridgeErr.message).toContain("Another Waylode window is connected to this terminal host.");
        const logged = stderrSpy.mock.calls.map(([chunk]) => String(chunk)).join("");
        expect(logged).toContain("[stage1-ab xterm-webgl bridge]");
        expect(logged).toContain("Another Waylode window is connected to this terminal host.");

        // waitForFileOrAbort rejects immediately when the bridge has recorded an error.
        await expect(
          waitForFileOrAbort(path.join(workDir, "missing.json"), 5_000, { bridge }),
        ).rejects.toThrow(/xterm-webgl bridge failed/);

        // Release controlClient so the renderer arm can attach.
        bridge.clearError();
        await controlClient.close();
        controlClient = null;

        const rendererClient = await PtydUnixClient.connect(socketPath, "stage1-ab-gpui");
        await rendererClient.request({ op: "attach", session: sessionId, rows: 24, cols: 80 });
        await rendererClient.close();

        // Bridge WebSocket also attaches cleanly and releases its client on closeActiveClients().
        const ws = await openBridgeWebSocket(bridge.port, sessionId);
        await new Promise((resolve) => setTimeout(resolve, 100));
        expect(bridge.getLastError()).toBeNull();
        expect(attachedSessions).toEqual([sessionId, sessionId]);
        await bridge.closeActiveClients();
        await ws.closed;

        // Reconnect controlClient and kill the session.
        controlClient = await connectPtydWithRetry(socketPath, "stage1-ab-controller");
        await controlClient.request({ op: "kill", session: sessionId });
        expect(killedSessions).toEqual([sessionId]);
      } finally {
        stderrSpy.mockRestore();
        if (controlClient) await controlClient.close();
        await bridge.close();
        await new Promise<void>((resolve) => server.close(() => resolve()));
        rmSync(workDir, { recursive: true, force: true });
      }
    },
  );

  const builtPtydBin = findBuiltPtydBinary();
  it.runIf(Boolean(builtPtydBin))(
    "verifies live waylode-ptyd single-client rejection, handoff, bridge error logging, and kill",
    async () => {
      const ptydBin = builtPtydBin as string;
      const workDir = mkdtempSync(path.join(tmpdir(), "stage1-ab-live-ptyd-"));
      const ptydDir = path.join(workDir, "ptyd");
      mkdirSync(ptydDir, { recursive: true });
      const socketPath = path.join(ptydDir, PTYD_SOCKET_NAME);

      const ptydProc = spawn(ptydBin, ["--dir", ptydDir, "--idle-exit-ms", "30000"], {
        stdio: "ignore",
      });
      const bridge = await startXtermWebglBridge(socketPath, 80, 24);
      const stderrSpy = vi.spyOn(process.stderr, "write").mockImplementation(() => true);
      let controlClient: PtydUnixClient | null = null;
      let secondClient: PtydUnixClient | null = null;

      try {
        await waitForFileOrAbort(socketPath, 10_000);
        controlClient = await PtydUnixClient.connect(socketPath, "stage1-ab-controller");

        const sessionId = `term-${process.pid}-1`;
        let spawned = false;
        try {
          await controlClient.request({
            op: "spawn",
            request: {
              session_id: sessionId,
              place: { kind: "task", cwd: REPO_ROOT },
              rows: 24,
              cols: 80,
              program: process.execPath,
              args: ["-e", "setTimeout(() => {}, 30000)"],
              env: null,
              run_id: sessionId,
            },
          });
          spawned = true;
        } catch (err) {
          const msg = err instanceof Error ? err.message : String(err);
          if (!msg.includes("REPOSITORY_TRUST_REQUIRED")) throw err;
        }

        // Holding controlClient open triggers waylode-ptyd's single-client rejection.
        await expect(PtydUnixClient.connect(socketPath, "stage1-ab-second")).rejects.toThrow(
          /Another Waylode window is connected to this terminal host\./,
        );

        // Opening an xterm-webgl bridge WebSocket while controlClient is open logs the error to stderr.
        const bridgeErrorPromise = new Promise<Error>((resolve) => {
          const unsub = bridge.onError((err) => {
            unsub();
            resolve(err);
          });
        });
        const rejectedWs = await openBridgeWebSocket(bridge.port, sessionId);
        const bridgeErr = await bridgeErrorPromise;
        await rejectedWs.closed;
        expect(bridgeErr.message).toContain("Another Waylode window is connected to this terminal host.");
        const logged = stderrSpy.mock.calls.map(([chunk]) => String(chunk)).join("");
        expect(logged).toContain("[stage1-ab xterm-webgl bridge]");
        expect(logged).toContain("Another Waylode window is connected to this terminal host.");

        // Release controlClient, then connect a second client (attach if spawned, else list) and close it.
        bridge.clearError();
        await controlClient.close();
        controlClient = null;

        secondClient = await connectPtydWithRetry(socketPath, "stage1-ab-second");
        if (spawned) {
          await secondClient.request({ op: "attach", session: sessionId, rows: 24, cols: 80 });
        } else {
          await secondClient.request({ op: "list" });
        }
        await secondClient.close();
        secondClient = null;

        // Reconnect controlClient and kill the session (or list if untrusted sandbox).
        controlClient = await connectPtydWithRetry(socketPath, "stage1-ab-controller");
        if (spawned) {
          await controlClient.request({ op: "kill", session: sessionId });
        } else {
          await controlClient.request({ op: "list" });
        }
        await controlClient.close();
        controlClient = null;
      } finally {
        stderrSpy.mockRestore();
        if (secondClient) await secondClient.close();
        if (controlClient) await controlClient.close();
        await bridge.close();
        await terminateChildProcess(ptydProc);
        rmSync(workDir, { recursive: true, force: true });
      }
    },
    30_000,
  );
});

describe("stage1-ab-bench: ready-and-ack telemetry window", () => {
  it("runs telemetryBefore strictly after waitForLiveDsrReady and calibration in redraw mode", async () => {
    const workDir = mkdtempSync(path.join(tmpdir(), "stage1-ab-ready-redraw-"));
    const readyFile = path.join(workDir, "run.ready");
    const ackFile = path.join(workDir, "run.ack");
    const resultFile = path.join(workDir, "run.json");
    const events: string[] = [];

    const fakeStdin = new EventEmitter();
    let probeCount = 0;
    let frameStops = 0;
    const fakeStdout = {
      columns: 80,
      rows: 24,
      on: () => {},
      once: () => {},
      write(chunk: string) {
        if (chunk === "\u001b[2;3H\u001b[6n") {
          probeCount += 1;
          if (probeCount === 2) {
            events.push("dsr-ready");
            setTimeout(() => fakeStdin.emit("data", Buffer.from("\u001b[2;3R")), 5);
          }
        } else if (chunk.includes(";frames-start")) {
          events.push(frameStops === 0 ? "calibrate-start" : "workload-frames-start");
        } else if (chunk.includes(";frames-stop")) {
          frameStops += 1;
          const label = frameStops === 1 ? "calibrate-stop" : "workload-frames-stop";
          events.push(label);
          setTimeout(() => {
            fakeStdin.emit(
              "data",
              Buffer.from(
                "\u001b]7700;frames;n=12;dropped=0;fraction=0.0000;period=16.67;p50=16.67;p95=17.00;ms=200\u0007",
              ),
            );
          }, 5);
        } else if (chunk === "\u001b[?1049h\u001b[?25l") {
          events.push("workload-alt-screen");
        } else if (chunk === "\u001b]7700;engine\u0007") {
          events.push("engine-query");
          setTimeout(
            () => fakeStdin.emit("data", Buffer.from("\u001b]7700;engine;engine=rust\u0007")),
            2,
          );
        } else if (chunk === "\u001b[6n") {
          setTimeout(() => fakeStdin.emit("data", Buffer.from("\u001b[2;3R")), 2);
        }
        return true;
      },
    };

    try {
      const childPromise = runWorkloadSession(
        {
          arm: "rust-wasm",
          mode: "redraw",
          seconds: "0.08",
          hz: "30",
          cols: "80",
          rows: "24",
          readyFile,
          ackFile,
          resultFile,
        },
        {
          stdin: fakeStdin,
          stdout: fakeStdout,
          calibrateMs: 40,
          dsrOptions: { timeoutMs: 2_000, probeIntervalMs: 15, settleMs: 10 },
          ackOptions: { timeoutMs: 5_000, pollIntervalMs: 10 },
        },
      );

      const bracket = await executeReadyAckBracket({
        readyFile,
        ackFile,
        resultFile,
        readyTimeoutMs: 5_000,
        resultTimeoutMs: 5_000,
        sampleBefore: () => {
          events.push("telemetry-before");
          return { phase: "before" };
        },
        sampleAfter: () => {
          events.push("telemetry-after");
          return { phase: "after" };
        },
      });

      const payload = await childPromise;
      expect(bracket).toEqual({ before: { phase: "before" }, after: { phase: "after" } });
      expect(Number(payload.frame_intervals)).toBeGreaterThan(0);
      expect(payload.observed_engine).toBe("rust");
      expect(events.indexOf("engine-query")).toBeLessThan(events.indexOf("telemetry-before"));

      // Strict ordering: DSR ready -> calibrate start/stop -> telemetryBefore -> timed workload -> telemetryAfter.
      expect(events.indexOf("dsr-ready")).toBeGreaterThanOrEqual(0);
      expect(events.indexOf("calibrate-start")).toBeGreaterThan(events.indexOf("dsr-ready"));
      expect(events.indexOf("calibrate-stop")).toBeGreaterThan(events.indexOf("calibrate-start"));
      expect(events.indexOf("telemetry-before")).toBeGreaterThan(events.indexOf("calibrate-stop"));
      expect(events.indexOf("workload-alt-screen")).toBeGreaterThan(
        events.indexOf("telemetry-before"),
      );
      expect(events.indexOf("telemetry-after")).toBeGreaterThan(
        events.indexOf("workload-frames-stop"),
      );
    } finally {
      rmSync(workDir, { recursive: true, force: true });
    }
  });

  it("runs telemetryBefore strictly after waitForLiveDsrReady in idle and flood modes", async () => {
    const workDir = mkdtempSync(path.join(tmpdir(), "stage1-ab-ready-idle-"));
    try {
      for (const mode of ["idle", "flood"] as const) {
        const readyFile = path.join(workDir, `${mode}.ready`);
        const ackFile = path.join(workDir, `${mode}.ack`);
        const resultFile = path.join(workDir, `${mode}.json`);
        const events: string[] = [];
        const fakeStdin = new EventEmitter();
        let sawFirstFloodLine = false;
        const fakeStdout = {
          columns: 80,
          rows: 24,
          on: () => {},
          once: () => {},
          write(chunk: string) {
            if (chunk === "\u001b[2;3H\u001b[6n") {
              events.push("dsr-ready");
              setTimeout(() => fakeStdin.emit("data", Buffer.from("\u001b[2;3R")), 5);
            } else if (chunk.includes("stage1-ab idle")) {
              events.push("idle-banner");
            } else if (chunk.includes("flood ") && !sawFirstFloodLine) {
              sawFirstFloodLine = true;
              events.push("flood-start");
            } else if (chunk === "\u001b]7700;engine\u0007") {
              events.push("engine-query");
              setTimeout(
                () => fakeStdin.emit("data", Buffer.from("\u001b]7700;engine;engine=rust\u0007")),
                2,
              );
            } else if (chunk === "\u001b[6n") {
              setTimeout(() => fakeStdin.emit("data", Buffer.from("\u001b[2;3R")), 2);
            }
            return true;
          },
        };

        const childPromise = runWorkloadSession(
          {
            arm: "rust-wasm",
            mode,
            seconds: "0.05",
            mib: "0.01",
            cols: "80",
            rows: "24",
            readyFile,
            ackFile,
            resultFile,
          },
          {
            stdin: fakeStdin,
            stdout: fakeStdout,
            dsrOptions: { timeoutMs: 2_000, probeIntervalMs: 15, settleMs: 10 },
            ackOptions: { timeoutMs: 5_000, pollIntervalMs: 10 },
          },
        );

        await executeReadyAckBracket({
          readyFile,
          ackFile,
          resultFile,
          readyTimeoutMs: 5_000,
          resultTimeoutMs: 5_000,
          sampleBefore: () => {
            events.push("telemetry-before");
            return 1;
          },
          sampleAfter: () => {
            events.push("telemetry-after");
            return 2;
          },
        });
        const payload = await childPromise;

        expect(payload.observed_engine).toBe("rust");
        expect(events.indexOf("engine-query")).toBeLessThan(events.indexOf("telemetry-before"));
        expect(events.indexOf("telemetry-before")).toBeGreaterThan(events.indexOf("dsr-ready"));
        if (mode === "idle") {
          expect(events.indexOf("telemetry-before")).toBeGreaterThan(events.indexOf("idle-banner"));
        } else {
          expect(events.indexOf("flood-start")).toBeGreaterThan(events.indexOf("telemetry-before"));
        }
        expect(events.indexOf("telemetry-after")).toBeGreaterThan(
          events.indexOf("telemetry-before"),
        );
      }
    } finally {
      rmSync(workDir, { recursive: true, force: true });
    }
  });

  it("times out cleanly when ackFile never appears", async () => {
    const workDir = mkdtempSync(path.join(tmpdir(), "stage1-ab-ack-timeout-"));
    const readyFile = path.join(workDir, "r.ready");
    const ackFile = path.join(workDir, "never.ack");
    try {
      await expect(
        signalReadyAndWaitForAck(readyFile, ackFile, { timeoutMs: 60, pollIntervalMs: 10 }),
      ).rejects.toThrow(/Timed out after 60ms waiting for telemetry ack file/);
      expect(existsSync(readyFile)).toBe(true);
    } finally {
      rmSync(workDir, { recursive: true, force: true });
    }
  });
});

describe("stage1-ab-bench: full process-tree discovery & multi-PID sampling", () => {
  it("discovers single-process gpui and excludes waylode-ptyd and --workload-child", () => {
    const psOut = [
      "  101     1 systemd          /sbin/init",
      " 2000   101 waylode-ptyd     /app/src-tauri/target/release/waylode-ptyd --dir /tmp/ptyd",
      " 2001   101 waylode-gpui-ter /app/crates/waylode-gpui-term/target/release/waylode-gpui-term --socket /tmp/ptyd-v6.sock --session sess-1 --agent",
      " 2002  2000 bun              /usr/local/bin/bun /app/scripts/stage1-ab-bench.mjs --workload-child --mode idle",
    ].join("\n");

    const tree = discoverProcessTree("gpui", psOut, {
      preferredPid: 2001,
      sessionHint: "sess-1",
    });
    expect(tree.rendererPid).toBe(2001);
    expect(tree.byRole).toEqual({
      host: [],
      renderer: [2001],
      gpu: [],
      network: [],
    });
    expect(tree.processes.map((p) => p.pid)).toEqual([2001]);
  });

  it("discovers Linux WebKitGTK host, renderer, GPU, and network helpers while excluding shared processes", () => {
    const psLinux = [
      "    1     0 systemd          /sbin/init",
      " 5001     1 waylode          /app/src-tauri/target/release/waylode",
      " 5002  5001 WebKitNetworkPr  /usr/lib/x86_64-linux-gnu/webkit2gtk-4.1/WebKitNetworkProcess 10 20",
      " 5003  5001 WebKitWebProces  /usr/lib/x86_64-linux-gnu/webkit2gtk-4.1/WebKitWebProcess 11 21",
      " 5004  5001 WebKitGPUProces  /usr/lib/x86_64-linux-gnu/webkit2gtk-4.1/WebKitGPUProcess 12 22",
      " 5005  5001 waylode-ptyd     /app/src-tauri/target/release/waylode-ptyd --dir /tmp/ptyd",
      " 5006  5005 bun              /usr/local/bin/bun scripts/stage1-ab-bench.mjs --workload-child --mode redraw",
    ].join("\n");

    const tree = discoverProcessTree("xterm-webgl", psLinux, { parentPid: 5001 });
    expect(tree.rendererPid).toBe(5003);
    expect(tree.byRole).toEqual({
      host: [5001],
      renderer: [5003],
      gpu: [5004],
      network: [5002],
    });
    expect(tree.processes.map((p) => p.pid)).not.toContain(5005);
    expect(tree.processes.map((p) => p.pid)).not.toContain(5006);
  });

  it("discovers macOS WKWebView XPC services and excludes pre-existing WebContent, GPU, and Networking PIDs", () => {
    const psBefore = [
      "    1     0 launchd          /sbin/launchd",
      " 4001     1 com.apple.WebKit /System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.WebContent.xpc/Contents/MacOS/com.apple.WebKit.WebContent",
      " 4002     1 com.apple.WebKit /System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.GPU.xpc/Contents/MacOS/com.apple.WebKit.GPU",
      " 4003     1 com.apple.WebKit /System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.Networking.xpc/Contents/MacOS/com.apple.WebKit.Networking",
    ].join("\n");

    const preExisting = snapshotWebKitProcessPids(psBefore);
    expect([...preExisting].sort((a, b) => a - b)).toEqual([4001, 4002, 4003]);

    const psAfter = [
      psBefore,
      " 6001     1 waylode          /Applications/Waylode.app/Contents/MacOS/waylode",
      " 6010     1 com.apple.WebKit /System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.WebContent.xpc/Contents/MacOS/com.apple.WebKit.WebContent",
      " 6011     1 com.apple.WebKit /System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.GPU.xpc/Contents/MacOS/com.apple.WebKit.GPU",
      " 6012     1 com.apple.WebKit /System/Library/Frameworks/WebKit.framework/Versions/A/XPCServices/com.apple.WebKit.Networking.xpc/Contents/MacOS/com.apple.WebKit.Networking",
      " 6020     1 waylode-ptyd     /Applications/Waylode.app/Contents/MacOS/waylode-ptyd",
    ].join("\n");

    const tree = discoverProcessTree("xterm-webgl", psAfter, {
      parentPid: 6001,
      excludePids: preExisting,
      allowUnparentedWebKit: true,
    });
    expect(tree.rendererPid).toBe(6010);
    expect(tree.byRole).toEqual({
      host: [6001],
      renderer: [6010],
      gpu: [6011],
      network: [6012],
    });
  });

  it("discovers Chromium browser fallback host, renderer, GPU, and NetworkService helpers", () => {
    const psChrome = [
      "    1     0 systemd          /sbin/init",
      " 7001     1 chrome           /usr/bin/google-chrome --app=http://127.0.0.1:9999",
      " 7002  7001 chrome           /usr/bin/google-chrome --type=gpu-process",
      " 7003  7001 chrome           /usr/bin/google-chrome --type=utility --utility-sub-type=network.mojom.NetworkService",
      " 7004  7001 chrome           /usr/bin/google-chrome --type=renderer",
    ].join("\n");

    const tree = discoverProcessTree("xterm-webgl", psChrome, { parentPid: 7001 });
    expect(tree.rendererPid).toBe(7004);
    expect(tree.byRole).toEqual({
      host: [7001],
      renderer: [7004],
      gpu: [7002],
      network: [7003],
    });
  });

  it("aggregates multi-PID telemetry and survives transient helper exit without negative deltas", () => {
    const treeBefore = {
      rendererPid: 5003,
      processes: [
        { pid: 5001, role: "host" as const },
        { pid: 5003, role: "renderer" as const },
        { pid: 5004, role: "gpu" as const },
        { pid: 5002, role: "network" as const },
      ],
    };

    const beforeData: Record<number, { mainCpuS: number; totalCpuS: number; rssMib: number }> = {
      5001: { mainCpuS: 1.0, totalCpuS: 1.2, rssMib: 40 },
      5003: { mainCpuS: 2.0, totalCpuS: 2.5, rssMib: 140 },
      5004: { mainCpuS: 0.5, totalCpuS: 0.8, rssMib: 25 },
      5002: { mainCpuS: 0.2, totalCpuS: 0.3, rssMib: 15 },
    };
    const afterData: Record<number, { mainCpuS: number; totalCpuS: number; rssMib: number }> = {
      5001: { mainCpuS: 1.05, totalCpuS: 1.3, rssMib: 42 },
      5003: { mainCpuS: 2.2, totalCpuS: 2.9, rssMib: 145 },
      5004: { mainCpuS: 0.6, totalCpuS: 1.0, rssMib: 28 },
      // PID 5002 (transient network helper) exited before sampleAfter.
    };

    const beforeSnap = sampleProcessTreeTelemetry(treeBefore, {
      sampler: (pid) => beforeData[pid],
    });
    const afterSnap = sampleProcessTreeTelemetry(treeBefore, {
      sampler: (pid) => {
        if (!afterData[pid]) throw new Error(`ENOENT /proc/${pid}/stat`);
        return afterData[pid];
      },
    });

    expect(afterSnap.missingPids).toEqual([5002]);
    expect(beforeSnap.total.rssMib).toBe(220);
    expect(afterSnap.total.rssMib).toBe(215);

    const delta = computeProcessTreeDelta(beforeSnap, afterSnap, 30, "idle");
    // Full-tree CPU delta = (1.3-1.2) + (2.9-2.5) + (1.0-0.8) = 0.1 + 0.4 + 0.2 = 0.7 s
    expect(delta.total.process_cpu_s).toBeCloseTo(0.7, 4);
    expect(delta.total.rss_mib).toBe(215);
    expect(delta.total.idle_cpu_pct).toBeCloseTo((100 * 0.7) / 30, 3);

    // Renderer-only CPU delta = 0.4 s, RSS = 145 MiB
    expect(delta.renderer_only.process_cpu_s).toBeCloseTo(0.4, 4);
    expect(delta.renderer_only.rss_mib).toBe(145);
    expect(delta.process_breakdown.host.rss_mib).toBe(42);
    expect(delta.process_breakdown.gpu.rss_mib).toBe(28);
    expect(delta.process_breakdown.network.pids).toEqual([]);
    expect(delta.process_breakdown.network.rss_mib).toBeNull();

    // Primary renderer failure still propagates.
    expect(() =>
      sampleProcessTreeTelemetry(treeBefore, {
        sampler: (pid) => {
          if (pid === 5003) throw new Error("renderer exited");
          return beforeData[pid];
        },
      }),
    ).toThrow(/renderer exited/);
  });

  it("emits dual-report JSON and Markdown with full-tree gate medians and per-role breakdown table", () => {
    const baseRuns = makeInterleavedRuns().map((r) => {
      const isGpui = r.arm === "gpui";
      const isIdle = r.mode === "idle";
      if (isGpui) {
        const rendererMetrics = {
          pids: [2001],
          main_thread_cpu_s: r.main_thread_cpu_s,
          process_cpu_s: r.process_cpu_s,
          rss_mib: r.rss_mib,
          ...(isIdle ? { idle_cpu_pct: r.idle_cpu_pct ?? null } : {}),
        };
        return {
          ...r,
          process_pids: [2001],
          renderer_only: rendererMetrics,
          process_breakdown: {
            host: { pids: [], main_thread_cpu_s: 0, process_cpu_s: 0, rss_mib: null, ...(isIdle ? { idle_cpu_pct: null } : {}) },
            renderer: rendererMetrics,
            gpu: { pids: [], main_thread_cpu_s: 0, process_cpu_s: 0, rss_mib: null, ...(isIdle ? { idle_cpu_pct: null } : {}) },
            network: { pids: [], main_thread_cpu_s: 0, process_cpu_s: 0, rss_mib: null, ...(isIdle ? { idle_cpu_pct: null } : {}) },
          },
        };
      }
      const hostCpu = isIdle ? 0.05 : 0.6;
      const rendererCpu = isIdle ? 0.15 : 4.2;
      const gpuCpu = isIdle ? 0.04 : 1.0;
      const netCpu = isIdle ? 0.01 : 0.2;
      const totalCpu = hostCpu + rendererCpu + gpuCpu + netCpu;
      return {
        ...r,
        process_pids: [5001, 5003, 5004, 5002],
        process_cpu_s: totalCpu,
        rss_mib: 210,
        ...(isIdle ? { idle_cpu_pct: Number(((100 * totalCpu) / r.wall_s).toFixed(4)) } : {}),
        renderer_only: {
          pids: [5003],
          main_thread_cpu_s: r.main_thread_cpu_s,
          process_cpu_s: rendererCpu,
          rss_mib: 142,
          ...(isIdle ? { idle_cpu_pct: Number(((100 * rendererCpu) / r.wall_s).toFixed(4)) } : {}),
        },
        process_breakdown: {
          host: {
            pids: [5001],
            main_thread_cpu_s: hostCpu,
            process_cpu_s: hostCpu,
            rss_mib: 32,
            ...(isIdle ? { idle_cpu_pct: Number(((100 * hostCpu) / r.wall_s).toFixed(4)) } : {}),
          },
          renderer: {
            pids: [5003],
            main_thread_cpu_s: r.main_thread_cpu_s,
            process_cpu_s: rendererCpu,
            rss_mib: 142,
            ...(isIdle ? { idle_cpu_pct: Number(((100 * rendererCpu) / r.wall_s).toFixed(4)) } : {}),
          },
          gpu: {
            pids: [5004],
            main_thread_cpu_s: gpuCpu,
            process_cpu_s: gpuCpu,
            rss_mib: 24,
            ...(isIdle ? { idle_cpu_pct: Number(((100 * gpuCpu) / r.wall_s).toFixed(4)) } : {}),
          },
          network: {
            pids: [5002],
            main_thread_cpu_s: netCpu,
            process_cpu_s: netCpu,
            rss_mib: 12,
            ...(isIdle ? { idle_cpu_pct: Number(((100 * netCpu) / r.wall_s).toFixed(4)) } : {}),
          },
        },
      };
    });

    const report = buildUnifiedReport({
      build_profile: "release",
      headless: false,
      live_display_verified: true,
      display_surface: "linux-x11",
      platform: "linux",
      arch: "x64",
      runs: baseRuns,
    });

    expect(PROCESS_ROLES).toEqual(["host", "renderer", "gpu", "network"]);
    // Gate verdict uses full process-tree totals (210 MiB for xterm-webgl, 38.5 MiB for gpui).
    expect(report.verdict.comparisons.rss_mib.xterm_webgl_median).toBe(210);
    expect(report.verdict.comparisons.rss_mib.gpui_median).toBe(38.5);
    // Secondary fields expose renderer-only and per-role breakdown.
    expect(report.renderer_only.rss_mib["xterm-webgl"]?.median).toBe(142);
    expect(report.process_breakdown["xterm-webgl"].host.rss_mib?.median).toBe(32);
    expect(report.process_breakdown["xterm-webgl"].renderer.rss_mib?.median).toBe(142);
    expect(report.process_breakdown["xterm-webgl"].gpu.rss_mib?.median).toBe(24);
    expect(report.process_breakdown["xterm-webgl"].network.rss_mib?.median).toBe(12);
    expect(report.gpui_tradeoffs.strengths).toEqual([...STAGE1_GPUI_TRADEOFFS.strengths]);

    const md = renderMarkdownReport(report);
    expect(md).toContain("## Process Tree & Per-Role Breakdown (Medians)");
    expect(md).toContain(
      "| Metric | Arm | Full Tree | Renderer Only | Host | Renderer | GPU | Network |",
    );
    expect(md).toContain(
      "| Resident memory RSS (MiB) | `xterm-webgl` | **210.0000** | 142.0000 | 32.0000 | 142.0000 | 24.0000 | 12.0000 |",
    );
  });
});

describe("stage1-ab-bench: scrollback parity across arms", () => {
  it("aligns scrollback to 4,000 rows in default agent mode and 10,000 rows with --no-agent", () => {
    expect(AGENT_SCROLLBACK_ROWS).toBe(TERMINAL_AGENT_SCROLLBACK_DEFAULT);
    expect(SHELL_SCROLLBACK_ROWS).toBe(TERMINAL_SCROLLBACK_DEFAULT);
    expect(resolveStage1Scrollback(true)).toBe(4_000);
    expect(resolveStage1Scrollback(false)).toBe(10_000);

    const defaults = {
      terminalScrollback: TERMINAL_SCROLLBACK_DEFAULT,
      terminalAgentScrollback: TERMINAL_AGENT_SCROLLBACK_DEFAULT,
    };

    // Default agent mode: Stage1BenchPane resolves launcher="codex" -> 4,000 rows.
    const defaultLauncher = resolveStage1BenchLauncher("term-42-1");
    expect(defaultLauncher).toBe("codex");
    expect(terminalScrollbackFor({ launcher: defaultLauncher }, defaults)).toBe(4_000);

    // --no-agent mode: "-shell" session suffix or query override resolves launcher="shell" -> 10,000 rows.
    const shellBySuffix = resolveStage1BenchLauncher("term-42-1-shell");
    expect(shellBySuffix).toBe("shell");
    expect(terminalScrollbackFor({ launcher: shellBySuffix }, defaults)).toBe(10_000);
    expect(resolveStage1BenchLauncher("term-42-1", "?stage1BenchSession=term-42-1&noAgent=1")).toBe(
      "shell",
    );
    expect(
      resolveStage1BenchLauncher("term-42-1", "?stage1BenchSession=term-42-1&launcher=shell"),
    ).toBe("shell");

    // Stage1BenchPane.svelte delegates to resolveStage1BenchLauncher rather than hardcoding "shell".
    const paneSource = readFileSync(
      path.join(REPO_ROOT, "src", "lib", "components", "Stage1BenchPane.svelte"),
      "utf8",
    );
    expect(paneSource).toContain("resolveStage1BenchLauncher");
    expect(paneSource).toContain("launcher={resolvedLauncher}");
    expect(paneSource).not.toContain('launcher="shell"');
  });

  it("configures xterm-webgl browser fallback bridge with 4,000 rows by default and 10,000 with --no-agent", async () => {
    const fetchHtml = (port: number) =>
      new Promise<string>((resolve, reject) => {
        httpGet(`http://127.0.0.1:${port}/?session=s1`, (res) => {
          let body = "";
          res.setEncoding("utf8");
          res.on("data", (chunk) => {
            body += chunk;
          });
          res.on("end", () => resolve(body));
        }).on("error", reject);
      });

    const agentBridge = await startXtermWebglBridge("/tmp/unused.sock", 80, 24);
    const shellBridge = await startXtermWebglBridge("/tmp/unused.sock", 80, 24, {
      scrollback: resolveStage1Scrollback(false),
    });
    try {
      const agentHtml = await fetchHtml(agentBridge.port);
      const shellHtml = await fetchHtml(shellBridge.port);
      expect(agentHtml).toContain(": 4000;");
      expect(shellHtml).toContain(": 10000;");
    } finally {
      await agentBridge.close();
      await shellBridge.close();
    }
  });
});
