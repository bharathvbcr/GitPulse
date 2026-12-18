import { describe, expect, it, vi } from "vitest";
import {
  confirmAndInstall,
  confirmInstallPlans,
  formatInstallPlanConfirmText,
  formatInstallStackConfirmText,
} from "./confirmInstall";
import type { InstallOutcome, InstallPlan } from "./externalTools";

function samplePlan(overrides: Partial<InstallPlan> = {}): InstallPlan {
  return {
    tool: "devmap",
    preset: "devmap",
    selected_rung: "toolchain_remote",
    command: "cargo install --git https://github.com/bharathvbcr/DevCouncil.git --locked --force devmap-cli",
    binary_path: "/Users/dev/.cargo/bin/devmap",
    binary_paths: ["/Users/dev/.cargo/bin/devmap"],
    config_path: "/Users/dev/Library/Application Support/Waylode/tools.json",
    source_checkout: null,
    ready: true,
    block: null,
    ...overrides,
  };
}

function sampleOutcome(overrides: Partial<InstallOutcome> = {}): InstallOutcome {
  return {
    tool: "devmap",
    ok: true,
    binary: "/Users/dev/.cargo/bin/devmap",
    lookup: "saved_config",
    version: "0.2.9",
    source_used: null,
    command: "cargo install",
    exit_code: 0,
    stdout: "",
    stderr: "",
    timed_out: false,
    cancelled: false,
    reason: null,
    rung: "toolchain_remote",
    ...overrides,
  };
}

describe("confirmInstall", () => {
  it("formats target binary paths, rung, command, and tools.json in the preview", () => {
    const text = formatInstallPlanConfirmText(
      samplePlan({
        preset: "analysis",
        binary_paths: [
          "/Users/dev/.cargo/bin/devmap",
          "/Users/dev/.cargo/bin/dcstore",
          "/Users/dev/.cargo/bin/dcverify",
          "/Users/dev/.cargo/bin/dcgrep",
        ],
      }),
    );
    expect(text).toContain("/Users/dev/.cargo/bin/devmap");
    expect(text).toContain("/Users/dev/.cargo/bin/dcstore");
    expect(text).toContain("/Users/dev/Library/Application Support/Waylode/tools.json");
    expect(text).toContain("Toolchain remote build");
  });

  it("canceling askConfirm spawns no installer and returns null", async () => {
    const askConfirm = vi.fn(async () => false);
    const getExternalToolInstallPlan = vi.fn(async () => samplePlan());
    const installExternalTool = vi.fn(async () => sampleOutcome());

    const result = await confirmAndInstall("devmap", null, null, {
      askConfirm,
      getExternalToolInstallPlan,
      installExternalTool,
    });

    expect(result).toBeNull();
    expect(getExternalToolInstallPlan).toHaveBeenCalledWith("devmap", null, null);
    expect(askConfirm).toHaveBeenCalledTimes(1);
    expect(askConfirm).toHaveBeenCalledWith(
      expect.objectContaining({
        title: "Install devmap?",
        message: expect.stringContaining("/Users/dev/.cargo/bin/devmap"),
      }),
    );
    expect(installExternalTool).not.toHaveBeenCalled();
  });

  it("confirming askConfirm invokes installExternalTool with the resolved rung", async () => {
    const askConfirm = vi.fn(async () => true);
    const getExternalToolInstallPlan = vi.fn(async () =>
      samplePlan({ selected_rung: "prebuilt_release", binary_path: "/app/bin/devmap", binary_paths: ["/app/bin/devmap"] }),
    );
    const installExternalTool = vi.fn(async () => sampleOutcome());

    const result = await confirmAndInstall("devmap", null, "devmap", {
      askConfirm,
      getExternalToolInstallPlan,
      installExternalTool,
    });

    expect(result?.ok).toBe(true);
    expect(installExternalTool).toHaveBeenCalledWith("devmap", "prebuilt_release", "devmap");
  });

  it("refuses unready plans without prompting or spawning", async () => {
    const askConfirm = vi.fn(async () => true);
    const getExternalToolInstallPlan = vi.fn(async () =>
      samplePlan({ ready: false, selected_rung: null, block: "cargo is not installed" }),
    );
    const installExternalTool = vi.fn(async () => sampleOutcome());

    const result = await confirmAndInstall("devmap", null, null, {
      askConfirm,
      getExternalToolInstallPlan,
      installExternalTool,
    });

    expect(result?.ok).toBe(false);
    expect(result?.reason).toContain("cargo is not installed");
    expect(askConfirm).not.toHaveBeenCalled();
    expect(installExternalTool).not.toHaveBeenCalled();
  });

  it("consolidates multi-tool stack installs into a single askConfirm dialog", async () => {
    const devmapPlan = samplePlan({ preset: "analysis" });
    const manviPlan = samplePlan({
      tool: "manvi",
      preset: "devmap",
      binary_path: "/Users/dev/go/bin/manvi",
      binary_paths: ["/Users/dev/go/bin/manvi"],
      command: "go install github.com/bharathvbcr/Manvi/manvi/cmd/manvi@rev",
    });
    const askConfirm = vi.fn(async () => true);

    const confirmed = await confirmInstallPlans([devmapPlan, manviPlan], { askConfirm });
    expect(confirmed).toBe(true);
    expect(askConfirm).toHaveBeenCalledTimes(1);
    const message = formatInstallStackConfirmText([devmapPlan, manviPlan]);
    expect(message).toContain("/Users/dev/.cargo/bin/devmap");
    expect(message).toContain("/Users/dev/go/bin/manvi");
    expect(message).toContain("tools.json");
  });
});
