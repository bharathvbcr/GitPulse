import { describe, expect, it, vi } from "vitest";
import type { GpuRuntimeTarget } from "./gpuBridge";

describe("terminal gpuBridge", () => {
  it("buffers mutations before registration and replays them when gpuRenderer registers", async () => {
    vi.resetModules();
    const { gpuPolicyBridge, gpuSlotsBridge, registerGpuRuntime } = await import("./gpuBridge");

    expect(gpuPolicyBridge.hideGraceMs).toBe(30_000);
    expect(gpuSlotsBridge.releaseIdle()).toBe(0);

    gpuPolicyBridge.hideGraceMs = 12_000;
    gpuSlotsBridge.setCap(6);
    gpuSlotsBridge.setSuspended(true);
    expect(gpuPolicyBridge.hideGraceMs).toBe(12_000);

    const target: GpuRuntimeTarget = {
      policy: { hideGraceMs: 30_000 },
      slots: {
        setCap: vi.fn(),
        releaseIdle: vi.fn(() => 3),
        setSuspended: vi.fn(),
      },
    };

    registerGpuRuntime(target);

    expect(target.policy.hideGraceMs).toBe(12_000);
    expect(target.slots.setCap).toHaveBeenCalledWith(6);
    expect(target.slots.setSuspended).toHaveBeenCalledWith(true);

    // Post-registration reads and writes go straight to the live target.
    gpuPolicyBridge.hideGraceMs = 5_000;
    expect(gpuPolicyBridge.hideGraceMs).toBe(5_000);
    expect(target.policy.hideGraceMs).toBe(5_000);

    gpuSlotsBridge.setCap(4);
    gpuSlotsBridge.setSuspended(false);
    expect(gpuSlotsBridge.releaseIdle()).toBe(3);
    expect(target.slots.setCap).toHaveBeenLastCalledWith(4);
    expect(target.slots.setSuspended).toHaveBeenLastCalledWith(false);
  });
});
