// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { afterEach, describe, expect, it } from "vitest";
import { validateReport } from "./bench-compare.mjs";
import {
  DEFAULT_MAX_LATE_FRAMES,
  DEFAULT_MAX_LOAD_PER_CORE,
  DEFAULT_MAX_SWAP_PAGES,
  DEFAULT_MAX_SWAP_USED_RATIO,
  DEFAULT_REFRESH_HZ,
  DEFAULT_ROUNDS,
  REQUIRED_DESKTOP_BINARIES,
  buildRoundSchedule,
  buildTerminalE2eReport,
  canWriteBaseline,
  compareTerminalE2eReports,
  evaluateControlFrames,
  evaluateHostHealth,
  parseArgs,
  parseLinuxMemInfo,
  parseLinuxVmStat,
  parseMacOsSwapUsage,
  parseMacOsVmStat,
  prepareIsolatedDesktopProfile,
  renderTerminalE2eMarkdown,
  summarizeMs,
  verifyDesktopReleaseBundle,
} from "./bench-terminal-e2e.mjs";

const tempDirs: string[] = [];
function makeTempDir(prefix: string): string {
  const dir = mkdtempSync(path.join(os.tmpdir(), prefix));
  tempDirs.push(dir);
  return dir;
}

afterEach(() => {
  while (tempDirs.length > 0) {
    const dir = tempDirs.pop();
    if (dir) rmSync(dir, { recursive: true, force: true });
  }
});

function idleSnapshot(overrides: Partial<ReturnType<typeof makeBaseSnapshot>> = {}) {
  return { ...makeBaseSnapshot(), ...overrides };
}

function makeBaseSnapshot() {
  return {
    loadavg: [1.2, 1.0, 0.8] as [number, number, number],
    cpu_count: 10,
    load_per_core: 0.12,
    swap: {
      pageins: 100,
      pageouts: 50,
      used_bytes: 0,
      total_bytes: 1024 * 1024 * 1024,
      used_ratio: 0,
    },
    captured_at: "2026-12-30T16:00:00.000Z",
  };
}

function sampleRounds(count = 7) {
  return buildRoundSchedule(count).map(({ round, order }) => ({
    round,
    order,
    control_frame_ms: Array.from({ length: 60 }, () => 16.67),
    ttft_ms: 42 + round * 0.5,
    echo_idle_ms: [11.2, 12.1, 13.4, 14.0, 15.2],
    echo_streaming_ms: [16.4, 17.8, 19.1, 20.5, 22.0],
    reconnect_local_ms: 58 + round * 0.8,
  }));
}

describe("bench-terminal-e2e", () => {
  it("parses default 60 Hz, 7-round, and optional 120 Hz secondary arm flags", () => {
    const defaults = parseArgs([]);
    expect(defaults.rounds).toBe(DEFAULT_ROUNDS);
    expect(defaults.refresh).toBe(DEFAULT_REFRESH_HZ);
    expect(defaults.mode).toBe("auto");
    expect(defaults.maxLoadPerCore).toBe(DEFAULT_MAX_LOAD_PER_CORE);
    expect(defaults.maxSwapPages).toBe(DEFAULT_MAX_SWAP_PAGES);
    expect(defaults.maxSwapUsedRatio).toBe(DEFAULT_MAX_SWAP_USED_RATIO);
    expect(defaults.maxLateFrames).toBe(DEFAULT_MAX_LATE_FRAMES);

    const arm120 = parseArgs(["--rounds", "9", "--refresh", "120", "--mode", "desktop"]);
    expect(arm120.rounds).toBe(9);
    expect(arm120.refresh).toBe(120);
    expect(arm120.mode).toBe("desktop");

    const smoke = parseArgs(["--smoke"]);
    expect(smoke.smoke).toBe(true);
    expect(smoke.rounds).toBe(3);

    expect(() => parseArgs(["--refresh", "90"])).toThrow(/--refresh must be 60 or 120/);
    expect(() => parseArgs(["--rounds", "0"])).toThrow(/--rounds must be a positive integer/);
  });

  it("rotates interleaved journey order across rounds so no journey always goes first", () => {
    const schedule = buildRoundSchedule(7);
    expect(schedule).toHaveLength(7);
    expect(schedule[0].order[0]).toBe("ttft");
    expect(schedule[1].order[0]).toBe("echo_idle");
    expect(schedule[2].order[0]).toBe("echo_streaming");
    expect(schedule[3].order[0]).toBe("reconnect_local");
    expect(schedule[4].order[0]).toBe("ttft");
  });

  it("parses macOS and Linux swap telemetry accurately", () => {
    const macVm = parseMacOsVmStat(
      "Mach Virtual Memory Statistics: (page size of 16384 bytes)\nPageins:                                 22500.\nPageouts:                                11400.\n",
    );
    expect(macVm).toEqual({ pageins: 22500, pageouts: 11400 });

    const macSwap = parseMacOsSwapUsage("total = 2048.00M  used = 512.00M  free = 1536.00M  (encrypted)");
    expect(macSwap.used_ratio).toBe(0.25);

    const linuxVm = parseLinuxVmStat("nr_free_pages 1000\npswpin 42\npswpout 8\n");
    expect(linuxVm).toEqual({ pageins: 42, pageouts: 8 });

    const linuxMem = parseLinuxMemInfo("MemTotal:       16384 kB\nSwapTotal:      2048 kB\nSwapFree:       1024 kB\n");
    expect(linuxMem.used_ratio).toBe(0.5);
  });

  it("aborts when pre-run or post-run CPU load or swap activity exceeds idle thresholds", () => {
    const cleanStart = idleSnapshot();
    const cleanEnd = idleSnapshot({
      swap: { pageins: 110, pageouts: 55, used_bytes: 0, total_bytes: 1024 ** 3, used_ratio: 0 },
    });
    expect(evaluateHostHealth(cleanStart, cleanEnd).ok).toBe(true);

    const loadedStart = idleSnapshot({ loadavg: [14.0, 11.2, 9.5], cpu_count: 14, load_per_core: 1.0 });
    const preFail = evaluateHostHealth(loadedStart, null);
    expect(preFail.ok).toBe(false);
    expect(preFail.reasons[0]).toMatch(/pre-run CPU load 14\.00 on 14 cores/);

    const swapSpikeEnd = idleSnapshot({
      swap: { pageins: 22600, pageouts: 11450, used_bytes: 900 * 1024 ** 2, total_bytes: 1024 ** 3, used_ratio: 0.88 },
    });
    const postFail = evaluateHostHealth(cleanStart, swapSpikeEnd);
    expect(postFail.ok).toBe(false);
    expect(postFail.reasons.join("; ")).toMatch(/swap utilization/);
    expect(postFail.reasons.join("; ")).toMatch(/swap activity during run/);
  });

  it("rejects runs with excessive late control frames or missing control frames", () => {
    const even = Array.from({ length: 100 }, () => 16.67);
    expect(evaluateControlFrames(even).ok).toBe(true);
    expect(evaluateControlFrames([...even.slice(0, 90), ...Array.from({ length: 10 }, () => 34.0)]).ok).toBe(false);
    expect(evaluateControlFrames([]).ok).toBe(false);
  });

  it("verifies staged release desktop binary + sidecars and configures default 60 Hz isolated profile", () => {
    const dir = makeTempDir("waylode-bundle-");
    const releaseDir = path.join(dir, "target", "release");
    mkdirSync(releaseDir, { recursive: true });
    for (const bin of REQUIRED_DESKTOP_BINARIES) {
      writeFileSync(path.join(releaseDir, bin), "#!/bin/sh\n");
    }
    const ok = verifyDesktopReleaseBundle(path.join(releaseDir, "waylode"), "darwin");
    expect(ok.ok).toBe(true);
    expect(ok.buildProfile).toBe("release");
    expect(ok.missing).toEqual([]);

    const missingOne = verifyDesktopReleaseBundle(path.join(dir, "missing", "waylode"), "darwin");
    expect(missingOne.ok).toBe(false);
    expect(missingOne.missing.length).toBe(REQUIRED_DESKTOP_BINARIES.length);

    const profileDir = makeTempDir("waylode-profile-");
    const profile = prepareIsolatedDesktopProfile(profileDir, 60, {});
    expect(profile.highRefresh).toBe(false);
    expect(profile.env.WAYLODE_BENCH_REFRESH_HZ).toBe("60");
    expect(profile.env.WAYLODE_BENCH_HIGH_REFRESH).toBe("0");
    expect(existsSync(profile.prefsPath)).toBe(true);
    expect(JSON.parse(readFileSync(profile.prefsPath, "utf8"))).toMatchObject({ highRefresh: false, refreshHz: 60 });
  });

  it("emits a valid schema-1 report with median, p95, IQR, per-round samples, and baseline comparison", () => {
    const start = idleSnapshot();
    const end = idleSnapshot();
    const roundsData = sampleRounds(7);
    const controlCheck = evaluateControlFrames(roundsData.flatMap((r) => r.control_frame_ms));

    const report = buildTerminalE2eReport({
      roundsData,
      refreshHz: 60,
      buildProfile: "release",
      captureMode: "desktop-webkit",
      binary: "/tmp/desktop/waylode",
      desktopBootMs: 412.5,
      smoke: false,
      wallSeconds: 18.4,
      hostHealth: {
        passed: true,
        thresholds: {
          maxLoadPerCore: DEFAULT_MAX_LOAD_PER_CORE,
          maxSwapPages: DEFAULT_MAX_SWAP_PAGES,
          maxSwapUsedRatio: DEFAULT_MAX_SWAP_USED_RATIO,
          maxLateFrames: DEFAULT_MAX_LATE_FRAMES,
        },
        start,
        end,
        swap_delta: { pageins: 0, pageouts: 0, total: 0 },
        control_frames: controlCheck,
      },
      runnerClassOverride: "dedicated-macos-aarch64",
      osOverride: "macos",
      archOverride: "aarch64",
    });

    expect(() => validateReport(report, "terminal_e2e_release_60hz.json")).not.toThrow();
    expect(report.schema).toBe(1);
    expect(report.rounds).toBe(7);
    expect(report.refresh_hz).toBe(60);
    expect(report.high_refresh_enabled).toBe(false);
    expect(report.summary.ttft_ms.iqr).toBeGreaterThanOrEqual(0);
    expect(report.summary.echo_idle_ms.p95).toBeGreaterThanOrEqual(report.summary.echo_idle_ms.median);
    expect(report.summary.reconnect_local_ms.n).toBe(7);
    expect(Object.values(report.rows).every((row) => row.time_gated === false)).toBe(true);

    expect(canWriteBaseline(report).ok).toBe(true);
    expect(canWriteBaseline({ ...report, host_health: { ...report.host_health, passed: false } }).ok).toBe(false);
    expect(canWriteBaseline({ ...report, rounds: 3 }).ok).toBe(false);
    expect(canWriteBaseline({ ...report, build_profile: "debug" }).ok).toBe(false);

    const comparison = compareTerminalE2eReports(report, report);
    expect(comparison.runner_class_match).toBe(true);
    expect(comparison.rows.every((row) => row.delta_median_ms === 0)).toBe(true);

    const md = renderTerminalE2eMarkdown(report, comparison);
    expect(md).toContain("Waylode Terminal End-to-End Release Baseline (60 Hz)");
    expect(md).toContain("Time to first token (TTFT)");
    expect(md).toContain("Local session reconnect (worker reset)");
    expect(md).toContain("Comparison Against Committed Baseline");
  });

  it("computes quantiles and IQR accurately", () => {
    const stats = summarizeMs([10, 20, 30, 40, 50]);
    expect(stats).toEqual({
      n: 5,
      min: 10,
      p25: 20,
      median: 30,
      p75: 40,
      iqr: 20,
      p95: 48,
      max: 50,
    });
  });
});
