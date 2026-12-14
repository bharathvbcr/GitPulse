import { describe, expect, it } from "vitest";
import {
  CURRENT_RELIEF_DEFAULTS,
  DEFAULT_FREEZE_CAP_SECS,
  DEFAULT_RUNNER_MARKER,
  REQUIRED_CONSENT_VALUE,
  assertIsolatedMacRunner,
  calibrateReliefThresholds,
  parseSwapUsage,
  parseVmStat,
  percentile,
  summarizeTrace,
} from "./guards.mjs";

describe("stress-lab safety guards", () => {
  const validOpts = () => ({
    platform: "darwin",
    env: {
      WAYLODE_STRESS_LAB_CONSENT: REQUIRED_CONSENT_VALUE,
      GITHUB_ACTIONS: "true",
    },
    fsExists: (p: string) => p === DEFAULT_RUNNER_MARKER,
    pgrepMemguard: () => false,
    hostname: "waylode-stress-arm64-01",
  });

  it("allows execution only when all isolated macOS runner guards pass", () => {
    const res = assertIsolatedMacRunner(validOpts());
    expect(res).toEqual({
      ok: true,
      markerPath: DEFAULT_RUNNER_MARKER,
      runnerHost: "waylode-stress-arm64-01",
    });
  });

  it("refuses non-macOS platforms", () => {
    expect(() =>
      assertIsolatedMacRunner({ ...validOpts(), platform: "linux" }),
    ).toThrow(/requires darwin/i);
  });

  it("refuses missing or wrong consent flag", () => {
    expect(() =>
      assertIsolatedMacRunner({
        ...validOpts(),
        env: { GITHUB_ACTIONS: "true" },
      }),
    ).toThrow(/missing explicit consent/i);
  });

  it("refuses when isolated runner marker file is absent", () => {
    expect(() =>
      assertIsolatedMacRunner({
        ...validOpts(),
        fsExists: () => false,
      }),
    ).toThrow(/isolated runner marker/i);
  });

  it("refuses when live memguard is detected", () => {
    expect(() =>
      assertIsolatedMacRunner({
        ...validOpts(),
        pgrepMemguard: () => true,
      }),
    ).toThrow(/live memguard/i);
  });

  it("refuses on interactive developer terminals", () => {
    expect(() =>
      assertIsolatedMacRunner({
        ...validOpts(),
        env: {
          WAYLODE_STRESS_LAB_CONSENT: REQUIRED_CONSENT_VALUE,
          TERM_PROGRAM: "iTerm.app",
        },
      }),
    ).toThrow(/interactive developer terminal/i);
  });

  it("refuses interactive SSH TTY outside GitHub Actions unless explicitly allowed", () => {
    expect(() =>
      assertIsolatedMacRunner({
        ...validOpts(),
        env: {
          WAYLODE_STRESS_LAB_CONSENT: REQUIRED_CONSENT_VALUE,
          SSH_TTY: "/dev/ttys001",
        },
      }),
    ).toThrow(/interactive SSH TTY/i);
  });
});

describe("macOS telemetry parsers", () => {
  it("parses vm_stat output accurately", () => {
    const sample = [
      "Mach Virtual Memory Statistics: (page size of 16384 bytes)",
      "Pages free:                               1000.",
      "Pages active:                             2000.",
      "Pages inactive:                           3000.",
      "Pages wired down:                         4000.",
      "Pages stored in compressor:               5000.",
      "Pages occupied by compressor:             2500.",
      "Swapins:                                    42.",
      "Swapouts:                                  128.",
    ].join("\n");

    const parsed = parseVmStat(sample);
    expect(parsed.pageSize).toBe(16384);
    expect(parsed.freeBytes).toBe(1000 * 16384);
    expect(parsed.compressorOccupiedBytes).toBe(2500 * 16384);
    expect(parsed.compressorStoredBytes).toBe(5000 * 16384);
    expect(parsed.swapins).toBe(42);
    expect(parsed.swapouts).toBe(128);
  });

  it("parses sysctl vm.swapusage output", () => {
    const parsed = parseSwapUsage(
      "vm.swapusage: total = 4096.00M  used = 1536.00M  free = 2560.00M  (encrypted)",
    );
    expect(parsed.totalBytes).toBe(4096 * 1024 * 1024);
    expect(parsed.usedBytes).toBe(1536 * 1024 * 1024);
    expect(parsed.freeBytes).toBe(2560 * 1024 * 1024);
    expect(parsed.encrypted).toBe(true);
  });
});

describe("trace summarization and relief threshold calibration", () => {
  it("computes percentiles, peak metrics, and SIGSTOP recovery latency within FREEZE_CAP", () => {
    const samples = [
      { t_sec: 0, swap_used_bytes: 512e6, compressor_segment_pct: 40, ui_stall_ms: 12, lease_wait_ms: 100, pressure_level: "warn", tier: "elevated", rung_a_slowed: 4, rung_b_frozen: 0 },
      { t_sec: 2, swap_used_bytes: 1024e6, compressor_segment_pct: 78, ui_stall_ms: 45, lease_wait_ms: 400, pressure_level: "critical", tier: "severe", rung_a_slowed: 8, rung_b_frozen: 1 },
      { t_sec: 4, swap_used_bytes: 1100e6, compressor_segment_pct: 80, ui_stall_ms: 90, lease_wait_ms: 600, pressure_level: "critical", tier: "severe", rung_a_slowed: 8, rung_b_frozen: 1 },
      { t_sec: 26, swap_used_bytes: 900e6, compressor_segment_pct: 62, ui_stall_ms: 18, lease_wait_ms: 150, pressure_level: "warn", tier: "elevated", rung_a_slowed: 4, rung_b_frozen: 0 },
    ];
    const summary = summarizeTrace(samples);
    expect(summary.sampleCount).toBe(4);
    expect(summary.peakSwapBytes).toBe(1100e6);
    expect(summary.peakCompressorSegmentPct).toBe(80);
    expect(summary.maxRungASlowed).toBe(8);
    expect(summary.maxRungBFrozen).toBe(1);
    expect(summary.sigstopTriggered).toBe(true);
    expect(summary.reliefLatencySecs).toBe(24);
    expect(summary.freezeCapSecs).toBe(DEFAULT_FREEZE_CAP_SECS);
    expect(summary.recoveredWithinFreezeCap).toBe(true);
    expect(summary.uiStallMs.max).toBe(90);
    expect(percentile([10, 20, 30, 40, 50], 0.5)).toBe(30);
  });

  it("refuses calibration when fewer than 10 severe samples exist", () => {
    const res = calibrateReliefThresholds([{ tier: "severe", swap_used_bytes: 100 }]);
    expect(res.sufficientData).toBe(false);
    expect(res.recommended).toBeNull();
    expect(res.current).toEqual(CURRENT_RELIEF_DEFAULTS);
  });

  it("produces clamped threshold recommendations from sustained severe trace data", () => {
    const samples = Array.from({ length: 16 }, (_, i) => ({
      t_sec: i * 2,
      tier: "severe",
      pressure_level: "critical",
      swap_used_bytes: 512 * 1024 * 1024 + i * 24 * 1024 * 1024,
      compressor_segment_pct: 70 + i * 0.4,
    }));
    const cal = calibrateReliefThresholds(samples);
    expect(cal.sufficientData).toBe(true);
    expect(cal.recommended).not.toBeNull();
    expect(cal.recommended!.SEVERE_SAMPLES).toBeGreaterThanOrEqual(10);
    expect(cal.recommended!.SEVERE_SAMPLES).toBeLessThanOrEqual(60);
    expect(cal.recommended!.SWAP_RISE_BYTES).toBeGreaterThanOrEqual(64 * 1024 * 1024);
    expect(cal.recommended!.SEGMENT_RISE_POINTS).toBeGreaterThanOrEqual(0.5);
    expect(cal.recommended!.FLAT_SAMPLES).toBe(15);
  });
});
