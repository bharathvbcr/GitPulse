import { describe, expect, it } from "vitest";
import {
  buildPackagedArtifacts,
  computeHibernationDropPct,
  QUIET_LOAD_PER_CORE_MAX,
  waitForQuietHost,
} from "./packaged-bench.mjs";

describe("packaged-bench orchestrator", () => {
  it("retries while host load exceeds 0.3/core and quarantines if it never settles", async () => {
    let calls = 0;
    const sleeps: number[] = [];
    const noisy = await waitForQuietHost({
      sampleTelemetry: () => {
        calls += 1;
        return {
          os: "macos",
          os_version: "15.4",
          arch: "aarch64",
          hardware_model: "Mac16,1",
          thermal_state: "nominal",
          cpu_count: 10,
          load_avg_1m: 4.5,
          load_avg_5m: 4.0,
          load_avg_15m: 3.5,
          load_per_core: 0.45,
        };
      },
      maxRetries: 2,
      retryDelayMs: 10,
      sleep: async (ms) => {
        sleeps.push(ms);
      },
    });
    expect(calls).toBe(3);
    expect(sleeps).toEqual([10, 10]);
    expect(noisy.quiet).toBe(false);
    expect(noisy.quarantined).toBe(true);

    let step = 0;
    const settled = await waitForQuietHost({
      sampleTelemetry: () => {
        step += 1;
        return {
          os: "macos",
          os_version: "15.4",
          arch: "aarch64",
          hardware_model: "Mac16,1",
          thermal_state: "nominal",
          cpu_count: 10,
          load_avg_1m: step === 1 ? 5.0 : 1.5,
          load_avg_5m: 2.0,
          load_avg_15m: 2.0,
          load_per_core: step === 1 ? 0.5 : 0.15,
        };
      },
      maxRetries: 2,
      retryDelayMs: 5,
      sleep: async () => {},
    });
    expect(settled.quiet).toBe(true);
    expect(settled.quarantined).toBe(false);
    expect(settled.telemetry.load_per_core).toBeLessThanOrEqual(QUIET_LOAD_PER_CORE_MAX);
  });

  it("builds a schema-1 bench report and signed JSON receipt covering all process groups and Electron CI", () => {
    expect(computeHibernationDropPct(200, 120)).toBeCloseTo(40);
    const { report, receipt } = buildPackagedArtifacts({
      runnerClass: "self-hosted-macos-arm64",
      commit: "deadbeef",
      tag: "v0.2.0",
      mode: "soak",
      telemetry: {
        os: "macos",
        os_version: "15.4",
        arch: "aarch64",
        hardware_model: "Mac16,1",
        thermal_state: "nominal",
        cpu_count: 10,
        load_avg_1m: 1.2,
        load_avg_5m: 1.1,
        load_avg_15m: 1.0,
        load_per_core: 0.12,
      },
      quarantined: false,
      coldStartupSec: [2.2, 2.3, 2.1, 2.4, 2.2, 2.15, 2.25, 2.3, 2.18, 2.22],
      warmStartupSec: [0.9, 0.95, 0.88, 0.92, 0.91, 0.89, 0.93, 0.94, 0.87, 0.9],
      waylodeRssMib: [210, 215, 212, 218, 214, 216, 213, 217, 215, 211],
      electronRssMib: [480, 490, 475, 488, 482, 495, 478, 492, 484, 486],
      electronWarmStartupSec: [1.7, 1.75, 1.68, 1.72, 1.71, 1.69, 1.73, 1.74, 1.67, 1.7],
      electronProvenance: { name: "Visual Studio Code", version: "1.99.3", electronVersion: "34.3.2", sha256: "abc" },
      hibernation: {
        offPhysFootprintMib: 250,
        balancedPhysFootprintMib: 140,
        dirtyWebContentPlusGpuMib: 85,
        hiddenCpuPct: 0.18,
        wakeupsPerSec: 1.8,
        processes: {
          appPhysMib: 65,
          webContentPhysMib: 50,
          gpuPhysMib: 18,
          networkingPhysMib: 5,
          ptydPhysMib: 2,
        },
      },
      soak: {
        hours: 8,
        crashes: 0,
        appPlusWebContentPhysFootprintSlopeMibPerHour: 0.35,
      },
      signingKey: "test-hmac-secret",
    });

    expect(report.schema).toBe(1);
    expect(report.bench).toBe("packaged_macos");
    expect(report.rows.startup_warm.metrics.warm_startup_p50_s).toBeLessThanOrEqual(2.0);
    expect(report.rows.startup_cold.metrics.cold_startup_p50_s).toBeLessThanOrEqual(4.0);
    expect(report.rows.electron_paired_rss.metrics.rss_beats_electron_ci95).toBe(1);
    expect(report.rows.hibernation_balanced_vs_off.metrics.hibernation_phys_footprint_drop_pct).toBeCloseTo(44);
    expect(report.rows.soak_8h.metrics.soak_crashes).toBe(0);

    expect(receipt.integrity.sha256).toMatch(/^[0-9a-f]{64}$/);
    expect(receipt.integrity.signature?.algorithm).toBe("hmac-sha256");
    expect(receipt.hibernation.processes).toEqual({
      appPhysMib: 65,
      webContentPhysMib: 50,
      gpuPhysMib: 18,
      networkingPhysMib: 5,
      ptydPhysMib: 2,
    });
  });
});
