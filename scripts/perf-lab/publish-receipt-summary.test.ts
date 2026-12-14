import { describe, expect, it } from "vitest";
import { buildPackagedArtifacts } from "./packaged-bench.mjs";
import { formatReceiptMarkdown } from "./publish-receipt-summary.mjs";

describe("publish-receipt-summary", () => {
  it("renders a Markdown summary table with PASS/FAIL statuses and soak slope", () => {
    const { receipt } = buildPackagedArtifacts({
      runnerClass: "self-hosted-macos-arm64",
      commit: "abc1234",
      tag: "v0.2.0-beta.3",
      mode: "soak",
      telemetry: {
        os: "macos",
        os_version: "15.4",
        arch: "aarch64",
        hardware_model: "Mac16,1",
        thermal_state: "nominal",
        cpu_count: 10,
        load_avg_1m: 0.9,
        load_avg_5m: 0.9,
        load_avg_15m: 0.9,
        load_per_core: 0.09,
      },
      quarantined: false,
      coldStartupSec: [2.0, 2.1],
      warmStartupSec: [0.8, 0.9],
      waylodeRssMib: [200, 205],
      electronRssMib: [480, 490],
      electronWarmStartupSec: [1.6, 1.7],
      electronProvenance: { name: "Visual Studio Code", version: "1.99.3", electronVersion: "34.3.2", sha256: "abc" },
      hibernation: {
        offPhysFootprintMib: 260,
        balancedPhysFootprintMib: 130,
        dirtyWebContentPlusGpuMib: 72,
        hiddenCpuPct: 0.12,
        wakeupsPerSec: 1.4,
        processes: { appPhysMib: 64, webContentPhysMib: 42, gpuPhysMib: 16, networkingPhysMib: 6, ptydPhysMib: 2 },
      },
      soak: { hours: 8, crashes: 0, appPlusWebContentPhysFootprintSlopeMibPerHour: 0.42 },
    });

    const md = formatReceiptMarkdown(receipt);
    expect(md).toContain("v0.2.0-beta.3");
    expect(md).toContain("Warm startup p50 / p95");
    expect(md).toContain("Paired RSS vs Visual Studio Code");
    expect(md).toContain("App + WebContent slope: 0.42 MiB/h");
    expect(md).not.toContain("| FAIL |");
  });
});
