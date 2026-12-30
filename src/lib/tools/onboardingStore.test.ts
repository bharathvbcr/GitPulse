// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { invoke } from "@tauri-apps/api/core";
import {
  cancelInstall,
  cancelRuntimeInstall,
  cloneSource,
  closeSetupWizard,
  dismissFirstRun,
  ensureToolsStatus,
  loadRuntimeDeps,
  finishSetup,
  markOnboardingComplete,
  onboardingStore,
  openSetupWizard,
  refreshSuiteStatus,
  refreshToolConfig,
  refreshToolsStatus,
  resetEnsureToolsStatus,
  resetWizardLoadState,
  retryWizardLoad,
  runInstall,
  runInstallStack,
  runRuntimeInstall,
  runVerify,
  setupOutcome,
  setupStackOutcome,
  setWizardStep,
  setWizardTool,
  setWizardPreset,
  seedToolConfig,
} from "./onboardingStore";
import { bestInstallRung } from "./externalTools";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (_event: string, handler: (e: { payload: { line: string } }) => void) => {
    handler({ payload: { line: "compiling…" } });
    return () => {};
  }),
}));

beforeEach(() => {
  vi.mocked(invoke).mockReset();
  onboardingStore.wizard.set({
    open: false,
    tool: "devmap",
    step: "explain",
    focusToolOnly: false,
    preset: "devmap",
  });
  onboardingStore.verifyByTool.set({ devmap: null, manvi: null });
});

const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

describe("failed reads and actions are shown, not swallowed (SO-2)", () => {
  beforeEach(() => {
    onboardingStore.config.set(null);
    onboardingStore.verifyByTool.set({ devmap: null, manvi: null });
    resetWizardLoadState();
    onboardingStore.actionError.set(null);
    onboardingStore.verifying.set(false);
  });

  it("a rejected ladder read sets loadError and leaves ladder and preflight empty", async () => {
    vi.mocked(invoke).mockRejectedValue("worker down");
    setWizardTool("devmap");
    await flush();
    expect(get(onboardingStore.loadError)).toContain("worker down");
    expect(get(onboardingStore.ladder)).toBeNull();
    expect(get(onboardingStore.preflight)).toBeNull();
  });

  it("retryWizardLoad clears the error and reloads when the read now works", async () => {
    vi.mocked(invoke).mockRejectedValue("worker down");
    setWizardTool("devmap");
    await flush();
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === "cmd_tool_ladder") return { tool: "devmap", selected: null, rungs: [], ok: true, requirements: [], estimate: "s" };
      if (cmd === "cmd_tool_preflight") return { tool: "devmap", ok: true, requirements: [], estimate: "s" };
      if (cmd === "cmd_devcouncil_suite_status") {
        return { suite: { components: [], presets: [], complete: false }, doctor: null, doctor_reason: null, warnings: [] };
      }
      return {};
    });
    retryWizardLoad("devmap");
    await flush();
    expect(get(onboardingStore.loadError)).toBeNull();
    expect(get(onboardingStore.ladder)).not.toBeNull();
    expect(get(onboardingStore.preflight)).not.toBeNull();
  });

  it("a verify that rejects sets actionError and returns verifying to false", async () => {
    vi.mocked(invoke).mockRejectedValue(new Error("no doctor"));
    await runVerify("devmap");
    expect(get(onboardingStore.actionError)).toContain("no doctor");
    expect(get(onboardingStore.verifying)).toBe(false);
    expect(get(onboardingStore.verify)).toBeNull();
  });

  it("verifying is true while the call is out, and a second press does not stack a run", async () => {
    let release!: (value: unknown) => void;
    vi.mocked(invoke).mockReturnValue(new Promise((resolve) => (release = resolve)) as never);
    const first = runVerify("devmap");
    expect(get(onboardingStore.verifying)).toBe(true);
    await runVerify("devmap");
    expect(invoke).toHaveBeenCalledTimes(1);
    release({ tool: "devmap", ok: true, binary: null, detail: "ok" });
    await first;
    expect(get(onboardingStore.verifying)).toBe(false);
    expect(get(onboardingStore.verify)?.ok).toBe(true);
  });

  it("cancelInstall reports a rejection", async () => {
    vi.mocked(invoke).mockRejectedValue(new Error("not running"));
    await cancelInstall();
    expect(get(onboardingStore.actionError)).toContain("not running");
  });

  it("markOnboardingComplete rejects when the configuration cannot be loaded", async () => {
    vi.mocked(invoke).mockRejectedValue(new Error("config unreadable"));
    await expect(markOnboardingComplete()).rejects.toThrow(
      "Tool configuration is not loaded yet, so setup completion couldn't be recorded.",
    );
  });

  it("finishSetup stays open and says why when completion cannot be recorded", async () => {
    vi.mocked(invoke).mockRejectedValue(new Error("config unreadable"));
    openSetupWizard("devmap");
    await flush();
    onboardingStore.actionError.set(null);
    await expect(finishSetup()).resolves.toBe(false);
    expect(get(onboardingStore.wizard).open).toBe(true);
    expect(get(onboardingStore.actionError)).toContain("couldn't be recorded");
  });

  it("finishSetup closes the wizard once completion is recorded", async () => {
    const view = {
      config: { version: 1, devmap: {}, manvi: {}, onboarding: { skipped_tools: [], dismissed: false } },
      path: "/tmp/tools.json",
      stale: [],
    };
    onboardingStore.config.set(view as never);
    vi.mocked(invoke).mockResolvedValue(view);
    openSetupWizard("devmap");
    await flush();
    await expect(finishSetup()).resolves.toBe(true);
    expect(get(onboardingStore.wizard).open).toBe(false);
    expect(get(onboardingStore.actionError)).toBeNull();
  });

  it("cloneSource answers a line for a rejection instead of leaving Cloning… up", async () => {
    vi.mocked(invoke).mockRejectedValue(new Error("no git"));
    await expect(cloneSource("devmap", "/tmp")).resolves.toBe("Clone failed: no git");
    vi.mocked(invoke).mockResolvedValue({ tool: "devmap", ok: true, path: "/tmp/devmap", reason: null });
    await expect(cloneSource("devmap", "/tmp")).resolves.toBe("Cloned to /tmp/devmap");
    vi.mocked(invoke).mockResolvedValue({ tool: "devmap", ok: false, path: null, reason: null });
    await expect(cloneSource("devmap", "/tmp")).resolves.toBe("Clone failed");
  });

  it("cloneSource refreshes status, config, and ladder/preflight for the active wizard tool on success", async () => {
    const clonedStatus = {
      devmap: {
        tool: "devmap",
        installed: false,
        path: null,
        lookup: "missing",
        version: null,
        reason: null,
        source_checkout: "/tmp/DevCouncil",
        install_ready: true,
        install_block: null,
        install_command: "cargo install --path /tmp/DevCouncil/devmap",
      },
      manvi: {
        tool: "manvi",
        installed: false,
        path: null,
        lookup: "missing",
        version: null,
        reason: null,
        source_checkout: null,
        install_ready: false,
        install_block: "no local checkout",
        install_command: "go install",
      },
    };
    const clonedConfig = {
      config: {
        version: 1,
        devmap: { source_root: "/tmp/DevCouncil" },
        manvi: {},
        onboarding: { skipped_tools: [], dismissed: false },
      },
      path: "/tmp/tools.json",
      stale: [],
    };
    const clonedLadder = {
      tool: "devmap",
      selected: "local_checkout",
      rungs: [
        { rung: "already_on_path", available: false, block: "missing", command: null, cost: "nothing" },
        { rung: "prebuilt_release", available: false, block: "unavailable", command: null, cost: "seconds" },
        { rung: "local_checkout", available: true, block: null, command: "cargo install --path /tmp/DevCouncil", cost: "1m" },
      ],
    };
    const clonedPreflight = { tool: "devmap", ok: true, requirements: [], estimate: "1m" };

    openSetupWizard("devmap", "source");
    await flush();
    vi.mocked(invoke).mockReset();

    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === "cmd_onboarding_clone_source") {
        return { tool: "devmap", ok: true, path: "/tmp/DevCouncil", reason: null };
      }
      if (cmd === "cmd_tool_capability_refresh") return undefined;
      if (cmd === "cmd_external_tools_status") return clonedStatus;
      if (cmd === "cmd_tool_config_get") return clonedConfig;
      if (cmd === "cmd_tool_ladder") return clonedLadder;
      if (cmd === "cmd_tool_preflight") return clonedPreflight;
      return {};
    });

    await expect(cloneSource("devmap", "/tmp")).resolves.toBe("Cloned to /tmp/DevCouncil");
    expect(invoke).toHaveBeenCalledWith("cmd_tool_capability_refresh");
    expect(invoke).toHaveBeenCalledWith("cmd_external_tools_status");
    expect(invoke).toHaveBeenCalledWith("cmd_tool_config_get");
    expect(invoke).toHaveBeenCalledWith("cmd_tool_ladder", { tool: "devmap" });
    expect(invoke).toHaveBeenCalledWith("cmd_tool_preflight", { tool: "devmap" });
    expect(get(onboardingStore.status)?.devmap.source_checkout).toBe("/tmp/DevCouncil");
    expect(get(onboardingStore.status)?.devmap.install_ready).toBe(true);
    expect(get(onboardingStore.config)?.config.devmap.source_root).toBe("/tmp/DevCouncil");
    expect(bestInstallRung(get(onboardingStore.ladder))).toBe("local_checkout");
    expect(get(onboardingStore.preflight)).toEqual(clonedPreflight);
  });

  it("cloneSource does not refresh status, config, or ladder when clone fails or rejects", async () => {
    openSetupWizard("devmap", "source");
    await flush();
    vi.mocked(invoke).mockReset();

    vi.mocked(invoke).mockResolvedValue({ tool: "devmap", ok: false, path: null, reason: "permission denied" });
    await expect(cloneSource("devmap", "/tmp")).resolves.toBe("permission denied");
    expect(vi.mocked(invoke).mock.calls.map(([cmd]) => cmd)).toEqual(["cmd_onboarding_clone_source"]);

    vi.mocked(invoke).mockReset();
    vi.mocked(invoke).mockRejectedValue(new Error("network down"));
    await expect(cloneSource("devmap", "/tmp")).resolves.toBe("Clone failed: network down");
    expect(vi.mocked(invoke).mock.calls.map(([cmd]) => cmd)).toEqual(["cmd_onboarding_clone_source"]);
  });

  it("cloneSource skips ladder refresh if the user switched wizard tools while cloning", async () => {
    openSetupWizard("devmap", "source");
    await flush();
    vi.mocked(invoke).mockReset();

    let releaseClone!: (value: unknown) => void;
    vi.mocked(invoke).mockImplementation((cmd: string) => {
      if (cmd === "cmd_onboarding_clone_source") {
        return new Promise((resolve) => {
          releaseClone = resolve;
        }) as never;
      }
      if (cmd === "cmd_tool_ladder") {
        return Promise.resolve({ tool: "manvi", selected: null, rungs: [] }) as never;
      }
      if (cmd === "cmd_tool_preflight") {
        return Promise.resolve({ tool: "manvi", ok: true, requirements: [], estimate: "s" }) as never;
      }
      if (cmd === "cmd_external_tools_status") {
        return Promise.resolve({ devmap: { tool: "devmap", installed: false }, manvi: { tool: "manvi", installed: false } }) as never;
      }
      if (cmd === "cmd_tool_config_get") {
        return Promise.resolve({
          config: { version: 1, devmap: { source_root: "/tmp/DevCouncil" }, manvi: {}, onboarding: { skipped_tools: [], dismissed: false } },
          path: "/tmp/tools.json",
          stale: [],
        }) as never;
      }
      return Promise.resolve(undefined) as never;
    });

    const pending = cloneSource("devmap", "/tmp");
    setWizardTool("manvi");
    await flush();
    const ladderCallsBeforeRelease = vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === "cmd_tool_ladder").length;

    releaseClone({ tool: "devmap", ok: true, path: "/tmp/DevCouncil", reason: null });
    await expect(pending).resolves.toBe("Cloned to /tmp/DevCouncil");

    const ladderCallsAfterRelease = vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === "cmd_tool_ladder");
    expect(ladderCallsAfterRelease).toHaveLength(ladderCallsBeforeRelease);
    expect(ladderCallsAfterRelease.every(([, args]) => (args as { tool?: string })?.tool === "manvi")).toBe(true);
    expect(invoke).toHaveBeenCalledWith("cmd_external_tools_status");
    expect(invoke).toHaveBeenCalledWith("cmd_tool_config_get");
  });

  it("cloneSource still returns the cloned path when post-clone refresh calls fail", async () => {
    openSetupWizard("devmap", "source");
    await flush();
    vi.mocked(invoke).mockReset();

    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === "cmd_onboarding_clone_source") {
        return { tool: "devmap", ok: true, path: "/tmp/DevCouncil", reason: null };
      }
      throw new Error("refresh failed");
    });

    await expect(cloneSource("devmap", "/tmp")).resolves.toBe("Cloned to /tmp/DevCouncil");
    expect(get(onboardingStore.loadError)).toContain("refresh failed");
  });

  it("the last step only claims completion for a passing verify of this tool", () => {
    const report = (tool: "devmap" | "manvi", ok: boolean) => ({ tool, ok, binary: null, detail: "" }) as never;
    expect(setupOutcome(null, "devmap")).toBe("skipped");
    expect(setupOutcome(report("manvi", true), "devmap")).toBe("skipped");
    expect(setupOutcome(report("devmap", false), "devmap")).toBe("failed");
    expect(setupOutcome(report("devmap", true), "devmap")).toBe("passed");
  });

  it("setupStackOutcome requires all checked tools to pass and prioritizes failures over skipped", () => {
    const report = (tool: "devmap" | "manvi", ok: boolean) => ({ tool, ok, binary: null, detail: "" }) as never;
    expect(setupStackOutcome({ devmap: null, manvi: null }, [])).toBe("skipped");
    expect(
      setupStackOutcome({ devmap: report("devmap", true), manvi: report("manvi", true) }, ["devmap", "manvi"]),
    ).toBe("passed");
    expect(
      setupStackOutcome({ devmap: report("devmap", true), manvi: null }, ["devmap", "manvi"]),
    ).toBe("skipped");
    expect(
      setupStackOutcome({ devmap: report("devmap", false), manvi: report("manvi", true) }, ["devmap", "manvi"]),
    ).toBe("failed");
    expect(
      setupStackOutcome({ devmap: null, manvi: report("manvi", false) }, ["devmap", "manvi"]),
    ).toBe("failed");
  });

  it("runVerify rejection or failure updates only that tool's entry and preserves the other tool's report", async () => {
    vi.mocked(invoke).mockResolvedValueOnce({ tool: "devmap", ok: true, binary: "/bin/devmap", detail: "ok" });
    await runVerify("devmap");
    vi.mocked(invoke).mockResolvedValueOnce({ tool: "manvi", ok: true, binary: "/bin/manvi", detail: "ok" });
    await runVerify("manvi");

    vi.mocked(invoke).mockResolvedValueOnce({ tool: "manvi", ok: false, binary: "/bin/manvi", detail: "bad schema" });
    await runVerify("manvi");
    expect(get(onboardingStore.verifyByTool).devmap?.ok).toBe(true);
    expect(get(onboardingStore.verifyByTool).manvi?.ok).toBe(false);

    vi.mocked(invoke).mockRejectedValueOnce(new Error("manvi crashed"));
    await runVerify("manvi");
    expect(get(onboardingStore.verifyByTool).devmap?.ok).toBe(true);
    expect(get(onboardingStore.verifyByTool).manvi).toBeNull();
    expect(get(onboardingStore.actionError)).toContain("manvi crashed");
  });
});

describe("onboardingStore", () => {
  it("opens and closes the wizard", () => {
    openSetupWizard("manvi");
    expect(get(onboardingStore.wizard).open).toBe(true);
    expect(get(onboardingStore.wizard).tool).toBe("manvi");
    closeSetupWizard();
    expect(get(onboardingStore.wizard).open).toBe(false);
  });

  it("opens with the DevMap-only preset", () => {
    openSetupWizard("devmap");
    expect(get(onboardingStore.wizard).preset).toBe("devmap");
    setWizardPreset("analysis");
    expect(get(onboardingStore.wizard).preset).toBe("analysis");
  });

  it("advances steps and switches tools", async () => {
    vi.mocked(invoke).mockResolvedValue({
      tool: "devmap",
      selected: null,
      rungs: [],
      ok: true,
      requirements: [],
      estimate: "seconds",
    });
    openSetupWizard("devmap");
    setWizardStep("preflight");
    expect(get(onboardingStore.wizard).step).toBe("preflight");
    setWizardTool("manvi");
    expect(get(onboardingStore.wizard).tool).toBe("manvi");
    await Promise.resolve();
  });

  it("refreshes status and runs verify", async () => {
    vi.mocked(invoke).mockResolvedValue({
      available: true,
      ok: true,
      tool: "devmap",
      binary: "/bin/devmap",
      detail: "doctor ok",
      devmap: { tool: "devmap", installed: true },
      manvi: { tool: "manvi", installed: false },
    });
    await refreshToolsStatus();
    expect(invoke).toHaveBeenCalledWith("cmd_external_tools_status");
    await runVerify("devmap");
    expect(invoke).toHaveBeenCalledWith("cmd_tool_verify", { tool: "devmap" });
    expect(get(onboardingStore.verify)?.ok).toBe(true);
  });

  it("runs install and records outcome", async () => {
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === "cmd_external_tool_install") {
        return {
          tool: "devmap",
          ok: true,
          binary: "/bin/devmap",
          lookup: "path_search",
          version: "1.2.3",
          source_used: null,
          command: "cargo install",
          exit_code: 0,
          stdout: "",
          stderr: "",
          timed_out: false,
          cancelled: false,
          reason: null,
        };
      }
      if (cmd === "cmd_tool_verify") {
        return { tool: "devmap", ok: true, binary: "/bin/devmap", detail: "ok" };
      }
      if (cmd === "cmd_external_tools_status") {
        return {
          devmap: { tool: "devmap", installed: true },
          manvi: { tool: "manvi", installed: false },
        };
      }
      return {};
    });
    await runInstall("devmap", "local_checkout");
    expect(get(onboardingStore.lastOutcome)?.ok).toBe(true);
    expect(get(onboardingStore.installing)).toBeNull();
  });

  it("records install failure without throwing", async () => {
    vi.mocked(invoke).mockRejectedValue(new Error("boom"));
    await runInstall("manvi");
    expect(get(onboardingStore.lastOutcome)?.ok).toBe(false);
    expect(get(onboardingStore.lastOutcome)?.reason).toContain("boom");
  });

  it("cancels an in-flight install", async () => {
    vi.mocked(invoke).mockResolvedValue(undefined);
    await cancelInstall();
    expect(invoke).toHaveBeenCalledWith("cmd_external_tool_install_cancel");
  });

  it("loads tool config into the store", async () => {
    const { refreshToolConfig } = await import("./onboardingStore");
    vi.mocked(invoke).mockResolvedValue({
      config: {
        version: 1,
        devmap: {},
        manvi: {},
        onboarding: { skipped_tools: [], dismissed: false },
      },
      path: "/tmp/tools.json",
      stale: [],
    });
    const view = await refreshToolConfig();
    expect(view?.path).toBe("/tmp/tools.json");
    expect(get(onboardingStore.config)?.path).toBe("/tmp/tools.json");
  });

  it("dismisses first-run and marks onboarding complete", async () => {
    const saved = {
      config: {
        version: 1,
        devmap: {},
        manvi: {},
        onboarding: { skipped_tools: [] as string[], dismissed: false },
      },
      path: "/tmp/tools.json",
      stale: [] as Array<{ field: string; path: string; reason: string; detail: string }>,
    };
    vi.mocked(invoke).mockResolvedValue(saved);
    await expect(dismissFirstRun()).resolves.toBe(true);
    expect(invoke).toHaveBeenCalledWith(
      "cmd_tool_config_save",
      expect.objectContaining({
        base: saved.config,
        config: expect.objectContaining({
          onboarding: expect.objectContaining({ dismissed: true }),
        }),
      }),
    );
    expect(get(onboardingStore.actionError)).toBeNull();

    vi.mocked(invoke).mockResolvedValue({
      ...saved,
      config: {
        ...saved.config,
        onboarding: {
          skipped_tools: [],
          dismissed: true,
          completed_at: "2026-01-01T00:00:00.000Z",
        },
      },
    });
    await markOnboardingComplete();
    expect(invoke).toHaveBeenCalledWith(
      "cmd_tool_config_save",
      expect.objectContaining({
        config: expect.objectContaining({
          onboarding: expect.objectContaining({
            dismissed: true,
            completed_at: expect.any(String),
          }),
        }),
      }),
    );
  });

  it("names the copy a save was made from, also when the file cannot be read again", async () => {
    const { refreshToolConfig } = await import("./onboardingStore");
    // Without it Rust would save what an organization policy held in that copy.
    const read = {
      config: { version: 1, devmap: {}, manvi: {}, onboarding: { skipped_tools: [] as string[], dismissed: false } },
      path: "/tmp/tools.json",
      stale: [],
    };
    vi.mocked(invoke).mockResolvedValue(read);
    await refreshToolConfig();
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === "cmd_tool_config_get") throw new Error("busy");
      return read;
    });
    await markOnboardingComplete();
    await dismissFirstRun();
    const saves = vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === "cmd_tool_config_save");
    expect(saves.slice(-2).map(([, args]) => (args as { base: unknown }).base)).toEqual([read.config, read.config]);
  });

  it("dismissFirstRun catches config-write failures, sets actionError, and clears it on retry", async () => {
    onboardingStore.actionError.set(null);
    const saved = {
      config: {
        version: 1,
        devmap: {},
        manvi: {},
        onboarding: { skipped_tools: [] as string[], dismissed: true },
      },
      path: "/tmp/tools.json",
      stale: [] as Array<{ field: string; path: string; reason: string; detail: string }>,
    };
    // Each attempt reads the file afresh, then writes it.
    vi.mocked(invoke).mockResolvedValueOnce(saved).mockRejectedValueOnce(new Error("disk full"));
    await expect(dismissFirstRun()).resolves.toBe(false);
    expect(get(onboardingStore.actionError)).toContain("disk full");

    vi.mocked(invoke).mockResolvedValueOnce(saved).mockResolvedValueOnce(saved);
    await expect(dismissFirstRun()).resolves.toBe(true);
    expect(get(onboardingStore.actionError)).toBeNull();
    expect(get(onboardingStore.config)?.config.onboarding.dismissed).toBe(true);
  });
});

describe("ensureToolsStatus", () => {
  beforeEach(() => {
    onboardingStore.status.set(null);
    resetWizardLoadState();
    resetEnsureToolsStatus();
  });

  const statusCalls = () =>
    vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === "cmd_external_tools_status").length;

  it("reads once for every concurrent caller", async () => {
    vi.mocked(invoke).mockImplementation(async (cmd: string) =>
      cmd === "cmd_external_tools_status" ? { devmap: { installed: false }, manvi: { installed: false } } : null,
    );
    await Promise.all([ensureToolsStatus(), ensureToolsStatus(), ensureToolsStatus()]);
    expect(statusCalls()).toBe(1);
    await ensureToolsStatus();
    expect(statusCalls()).toBe(1);
  });

  it("does not retry a failed read; refreshToolsStatus does", async () => {
    vi.mocked(invoke).mockRejectedValue(new Error("Unconfigured command"));
    expect(await ensureToolsStatus()).toBeNull();
    expect(await ensureToolsStatus()).toBeNull();
    expect(statusCalls()).toBeLessThanOrEqual(1);
    const before = vi.mocked(invoke).mock.calls.length;
    await ensureToolsStatus();
    expect(vi.mocked(invoke).mock.calls.length).toBe(before);
    await refreshToolsStatus();
    expect(vi.mocked(invoke).mock.calls.length).toBeGreaterThan(before);
  });
});

describe("bestInstallRung & stack install", () => {
  beforeEach(() => {
    onboardingStore.status.set(null);
    onboardingStore.suite.set(null);
    onboardingStore.lastOutcome.set(null);
    onboardingStore.verifyByTool.set({ devmap: null, manvi: null });
    onboardingStore.stackInstall.set({ active: false, currentLabel: null, completed: [], failures: [] });
  });

  it("bestInstallRung skips already_on_path and picks first available install rung", () => {
    expect(
      bestInstallRung({
        tool: "devmap",
        selected: "already_on_path",
        rungs: [
          { rung: "already_on_path", available: true, block: null, command: null, cost: "nothing" },
          { rung: "prebuilt_release", available: false, block: "none", command: null, cost: "s" },
          { rung: "local_checkout", available: true, block: null, command: "cargo install --path", cost: "m" },
        ],
      }),
    ).toBe("local_checkout");
    expect(
      bestInstallRung({
        tool: "manvi",
        selected: null,
        rungs: [{ rung: "already_on_path", available: false, block: "missing", command: null, cost: "0" }],
      }),
    ).toBeNull();
  });

  it("runInstall forwards analysis preset to cmd_external_tool_install", async () => {
    vi.mocked(invoke).mockImplementation(async (cmd: string) => {
      if (cmd === "cmd_external_tool_install") {
        return {
          tool: "devmap",
          ok: true,
          binary: "/bin/devmap",
          lookup: "path_search",
          version: "0.2.9",
          source_used: null,
          command: "cargo install",
          exit_code: 0,
          stdout: "",
          stderr: "",
          timed_out: false,
          cancelled: false,
          reason: null,
        };
      }
      if (cmd === "cmd_tool_verify") return { tool: "devmap", ok: true, binary: "/bin/devmap", detail: "ok" };
      if (cmd === "cmd_external_tools_status") {
        return { devmap: { tool: "devmap", installed: true }, manvi: { tool: "manvi", installed: false } };
      }
      return {};
    });

    const outcome = await runInstall("devmap", "local_checkout", "analysis");
    expect(outcome?.ok).toBe(true);
    expect(invoke).toHaveBeenCalledWith("cmd_external_tool_install", {
      tool: "devmap",
      rung: "local_checkout",
      preset: "analysis",
    });
  });

  it("runInstallStack installs missing DevCouncil analysis suite and Manvi sequentially when analysis_install_ready is true", async () => {
    const installedTools: string[] = [];
    vi.mocked(invoke).mockImplementation(async (cmd: string, rawArgs?: unknown) => {
      const args = rawArgs as { tool?: string; preset?: string } | undefined;
      if (cmd === "cmd_external_tools_status") {
        return {
          devmap: {
            tool: "devmap",
            installed: installedTools.includes("devmap"),
            install_ready: true,
            analysis_install_ready: true,
          },
          manvi: { tool: "manvi", installed: installedTools.includes("manvi"), install_ready: true },
        };
      }
      if (cmd === "cmd_devcouncil_suite_status") {
        const hasDev = installedTools.includes("devmap");
        return {
          suite: {
            components: [
              { id: "devmap", label: "DevMap", need: "required", purpose: "", installed: hasDev, path: null, version: { kind: "unavailable", detail: "" }, reason: null, presets: ["analysis"] },
              { id: "dcstore", label: "dcstore", need: "host_resolved", purpose: "", installed: hasDev, path: null, version: { kind: "unavailable", detail: "" }, reason: null, presets: ["analysis"] },
              { id: "dcverify", label: "dcverify", need: "host_resolved", purpose: "", installed: hasDev, path: null, version: { kind: "unavailable", detail: "" }, reason: null, presets: ["analysis"] },
              { id: "dcgrep", label: "dcgrep", need: "host_resolved", purpose: "", installed: hasDev, path: null, version: { kind: "unavailable", detail: "" }, reason: null, presets: ["analysis"] },
            ],
            presets: [],
            complete: hasDev && installedTools.includes("manvi"),
          },
          doctor: null,
          doctor_reason: "no repo",
          warnings: [],
        };
      }
      if (cmd === "cmd_tool_ladder") {
        return {
          tool: args?.tool,
          selected: "local_checkout",
          rungs: [
            { rung: "already_on_path", available: false, block: "missing", command: null, cost: "0" },
            { rung: "local_checkout", available: true, block: null, command: "install", cost: "1m" },
          ],
        };
      }
      if (cmd === "cmd_external_tool_install") {
        installedTools.push(args?.tool ?? "");
        return {
          tool: args?.tool,
          ok: true,
          binary: `/bin/${args?.tool}`,
          lookup: "path_search",
          version: "1.0.0",
          source_used: null,
          command: "install",
          exit_code: 0,
          stdout: "",
          stderr: "",
          timed_out: false,
          cancelled: false,
          reason: null,
        };
      }
      if (cmd === "cmd_tool_verify") return { tool: args?.tool, ok: true, binary: `/bin/${args?.tool}`, detail: "ok" };
      return {};
    });

    await expect(runInstallStack({ devcouncilPreset: "analysis" })).resolves.toBe(true);
    const installCalls = vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === "cmd_external_tool_install");
    expect(installCalls).toEqual([
      ["cmd_external_tool_install", { tool: "devmap", rung: "local_checkout", preset: "analysis" }],
      ["cmd_external_tool_install", { tool: "manvi", rung: "local_checkout" }],
    ]);
    expect(get(onboardingStore.stackInstall).failures).toEqual([]);
    expect(get(onboardingStore.stackInstall).completed).toEqual(["devmap", "manvi"]);
    expect(get(onboardingStore.verifyByTool).devmap?.tool).toBe("devmap");
    expect(get(onboardingStore.verifyByTool).devmap?.ok).toBe(true);
    expect(get(onboardingStore.verifyByTool).manvi?.tool).toBe("manvi");
    expect(get(onboardingStore.verifyByTool).manvi?.ok).toBe(true);
    // Derived verify tracks the active wizard tool across switches.
    expect(get(onboardingStore.verify)?.tool).toBe("devmap");
    expect(setupOutcome(get(onboardingStore.verify), "devmap")).toBe("passed");
    expect(
      setupStackOutcome(get(onboardingStore.verifyByTool), get(onboardingStore.stackInstall).completed),
    ).toBe("passed");
    setWizardTool("manvi");
    expect(get(onboardingStore.verify)?.tool).toBe("manvi");
    setWizardTool("devmap");
    expect(get(onboardingStore.verify)?.tool).toBe("devmap");
  });

  it("runInstallStack verifies already-installed tool during partial Quick Install", async () => {
    let manviInstalled = false;
    vi.mocked(invoke).mockImplementation(async (cmd: string, rawArgs?: unknown) => {
      const args = rawArgs as { tool?: string } | undefined;
      if (cmd === "cmd_external_tools_status") {
        return {
          devmap: { tool: "devmap", installed: true },
          manvi: { tool: "manvi", installed: manviInstalled },
        };
      }
      if (cmd === "cmd_devcouncil_suite_status") {
        return {
          suite: {
            components: [
              { id: "devmap", label: "DevMap", need: "required", purpose: "", installed: true, path: "/bin/devmap", version: { kind: "available", detail: "1.0.0" }, reason: null, presets: ["analysis"] },
              { id: "dcstore", label: "dcstore", need: "host_resolved", purpose: "", installed: true, path: "/bin/dcstore", version: { kind: "available", detail: "1.0.0" }, reason: null, presets: ["analysis"] },
              { id: "dcverify", label: "dcverify", need: "host_resolved", purpose: "", installed: true, path: "/bin/dcverify", version: { kind: "available", detail: "1.0.0" }, reason: null, presets: ["analysis"] },
              { id: "dcgrep", label: "dcgrep", need: "host_resolved", purpose: "", installed: true, path: "/bin/dcgrep", version: { kind: "available", detail: "1.0.0" }, reason: null, presets: ["analysis"] },
            ],
            presets: [],
            complete: manviInstalled,
          },
          doctor: null,
          doctor_reason: "no repo",
          warnings: [],
        };
      }
      if (cmd === "cmd_tool_ladder") {
        return {
          tool: args?.tool,
          selected: "local_checkout",
          rungs: [{ rung: "local_checkout", available: true, block: null, command: "install", cost: "1m" }],
        };
      }
      if (cmd === "cmd_external_tool_install") {
        manviInstalled = true;
        return {
          tool: "manvi",
          ok: true,
          binary: "/bin/manvi",
          lookup: "path_search",
          version: "1.0.0",
          source_used: null,
          command: "install",
          exit_code: 0,
          stdout: "",
          stderr: "",
          timed_out: false,
          cancelled: false,
          reason: null,
        };
      }
      if (cmd === "cmd_tool_verify") {
        return { tool: args?.tool, ok: true, binary: `/bin/${args?.tool}`, detail: "ok" };
      }
      return {};
    });

    await expect(runInstallStack({ devcouncilPreset: "analysis" })).resolves.toBe(true);
    const installCalls = vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === "cmd_external_tool_install");
    expect(installCalls).toEqual([["cmd_external_tool_install", { tool: "manvi", rung: "local_checkout" }]]);
    expect(get(onboardingStore.stackInstall).completed).toEqual(["devmap", "manvi"]);
    expect(get(onboardingStore.verifyByTool).devmap?.ok).toBe(true);
    expect(get(onboardingStore.verifyByTool).manvi?.ok).toBe(true);
    expect(
      setupStackOutcome(get(onboardingStore.verifyByTool), get(onboardingStore.stackInstall).completed),
    ).toBe("passed");
  });

  it("runInstallStack preserves passing devmap report and surfaces failed stack outcome when manvi verify fails", async () => {
    const installedTools: string[] = [];
    vi.mocked(invoke).mockImplementation(async (cmd: string, rawArgs?: unknown) => {
      const args = rawArgs as { tool?: string } | undefined;
      if (cmd === "cmd_external_tools_status") {
        return {
          devmap: { tool: "devmap", installed: installedTools.includes("devmap") },
          manvi: { tool: "manvi", installed: installedTools.includes("manvi") },
        };
      }
      if (cmd === "cmd_devcouncil_suite_status") {
        const hasDev = installedTools.includes("devmap");
        return {
          suite: {
            components: [
              { id: "devmap", label: "DevMap", need: "required", purpose: "", installed: hasDev, path: null, version: { kind: "unavailable", detail: "" }, reason: null, presets: ["analysis"] },
              { id: "dcstore", label: "dcstore", need: "host_resolved", purpose: "", installed: hasDev, path: null, version: { kind: "unavailable", detail: "" }, reason: null, presets: ["analysis"] },
              { id: "dcverify", label: "dcverify", need: "host_resolved", purpose: "", installed: hasDev, path: null, version: { kind: "unavailable", detail: "" }, reason: null, presets: ["analysis"] },
              { id: "dcgrep", label: "dcgrep", need: "host_resolved", purpose: "", installed: hasDev, path: null, version: { kind: "unavailable", detail: "" }, reason: null, presets: ["analysis"] },
            ],
            presets: [],
            complete: false,
          },
          doctor: null,
          doctor_reason: "no repo",
          warnings: [],
        };
      }
      if (cmd === "cmd_tool_ladder") {
        return {
          tool: args?.tool,
          selected: "local_checkout",
          rungs: [{ rung: "local_checkout", available: true, block: null, command: "install", cost: "1m" }],
        };
      }
      if (cmd === "cmd_external_tool_install") {
        installedTools.push(args?.tool ?? "");
        return {
          tool: args?.tool,
          ok: true,
          binary: `/bin/${args?.tool}`,
          lookup: "path_search",
          version: "1.0.0",
          source_used: null,
          command: "install",
          exit_code: 0,
          stdout: "",
          stderr: "",
          timed_out: false,
          cancelled: false,
          reason: null,
        };
      }
      if (cmd === "cmd_tool_verify") {
        return {
          tool: args?.tool,
          ok: args?.tool === "devmap",
          binary: `/bin/${args?.tool}`,
          detail: args?.tool === "devmap" ? "ok" : "protocol mismatch",
        };
      }
      return {};
    });

    await expect(runInstallStack({ devcouncilPreset: "analysis" })).resolves.toBe(true);
    expect(get(onboardingStore.verifyByTool).devmap?.ok).toBe(true);
    expect(get(onboardingStore.verifyByTool).manvi?.ok).toBe(false);
    expect(
      setupStackOutcome(get(onboardingStore.verifyByTool), get(onboardingStore.stackInstall).completed),
    ).toBe("failed");
  });

  it("runInstallStack defaults to devmap preset when analysis_install_ready is false", async () => {
    const installedTools: string[] = [];
    vi.mocked(invoke).mockImplementation(async (cmd: string, rawArgs?: unknown) => {
      const args = rawArgs as { tool?: string } | undefined;
      if (cmd === "cmd_external_tools_status") {
        return {
          devmap: {
            tool: "devmap",
            installed: installedTools.includes("devmap"),
            install_ready: true,
            analysis_install_ready: false,
            analysis_install_block: "cargo is not installed",
          },
          manvi: { tool: "manvi", installed: installedTools.includes("manvi"), install_ready: true },
        };
      }
      if (cmd === "cmd_devcouncil_suite_status") {
        return {
          suite: { components: [], presets: [], complete: false },
          doctor: null,
          doctor_reason: "no repo",
          warnings: [],
        };
      }
      if (cmd === "cmd_tool_ladder") {
        return {
          tool: args?.tool,
          selected: "prebuilt_release",
          rungs: [{ rung: "prebuilt_release", available: true, block: null, command: "download", cost: "s" }],
        };
      }
      if (cmd === "cmd_external_tool_install") {
        installedTools.push(args?.tool ?? "");
        return {
          tool: args?.tool,
          ok: true,
          binary: `/bin/${args?.tool}`,
          lookup: "saved_config",
          version: "1.0.0",
          source_used: null,
          command: "download",
          exit_code: 0,
          stdout: "",
          stderr: "",
          timed_out: false,
          cancelled: false,
          reason: null,
        };
      }
      if (cmd === "cmd_tool_verify") return { tool: args?.tool, ok: true, binary: `/bin/${args?.tool}`, detail: "ok" };
      return {};
    });

    await expect(runInstallStack()).resolves.toBe(true);
    const installCalls = vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === "cmd_external_tool_install");
    expect(installCalls).toEqual([
      ["cmd_external_tool_install", { tool: "devmap", rung: "prebuilt_release", preset: "devmap" }],
      ["cmd_external_tool_install", { tool: "manvi", rung: "prebuilt_release" }],
    ]);
    expect(get(onboardingStore.stackInstall).failures).toEqual([]);
  });

  it("runInstallStack continues to install manvi when devmap fails and records both completed and failed tools", async () => {
    vi.mocked(invoke).mockImplementation(async (cmd: string, rawArgs?: unknown) => {
      const args = rawArgs as { tool?: string } | undefined;
      if (cmd === "cmd_external_tools_status") {
        return {
          devmap: { tool: "devmap", installed: false, install_ready: true, analysis_install_ready: true },
          manvi: { tool: "manvi", installed: false, install_ready: true },
        };
      }
      if (cmd === "cmd_devcouncil_suite_status") {
        return {
          suite: {
            components: [
              { id: "devmap", label: "DevMap", need: "required", purpose: "", installed: false, path: null, version: { kind: "unavailable", detail: "" }, reason: null, presets: ["analysis"] },
            ],
            presets: [],
            complete: false,
          },
          doctor: null,
          doctor_reason: "no repo",
          warnings: [],
        };
      }
      if (cmd === "cmd_tool_ladder") {
        return {
          tool: args?.tool,
          selected: "local_checkout",
          rungs: [{ rung: "local_checkout", available: true, block: null, command: "install", cost: "1m" }],
        };
      }
      if (cmd === "cmd_external_tool_install") {
        if (args?.tool === "devmap") {
          return {
            tool: "devmap",
            ok: false,
            binary: null,
            lookup: null,
            version: null,
            source_used: null,
            command: "cargo install",
            exit_code: 1,
            stdout: "",
            stderr: "",
            timed_out: false,
            cancelled: false,
            reason: "cargo failed",
          };
        }
        return {
          tool: "manvi",
          ok: true,
          binary: "/bin/manvi",
          lookup: "saved_config",
          version: "1.0.0",
          source_used: null,
          command: "download",
          exit_code: 0,
          stdout: "",
          stderr: "",
          timed_out: false,
          cancelled: false,
          reason: null,
        };
      }
      if (cmd === "cmd_tool_verify") return { tool: args?.tool, ok: true, binary: `/bin/${args?.tool}`, detail: "ok" };
      return {};
    });

    await expect(runInstallStack({ devcouncilPreset: "analysis" })).resolves.toBe(false);
    const installCalls = vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === "cmd_external_tool_install");
    expect(installCalls).toEqual([
      ["cmd_external_tool_install", { tool: "devmap", rung: "local_checkout", preset: "analysis" }],
      ["cmd_external_tool_install", { tool: "manvi", rung: "local_checkout" }],
    ]);
    expect(get(onboardingStore.stackInstall).completed).toEqual(["manvi"]);
    expect(get(onboardingStore.stackInstall).failures).toEqual([{ tool: "devmap", reason: "cargo failed" }]);
  });

  it("runInstallStack stops immediately on user cancellation without installing manvi", async () => {
    vi.mocked(invoke).mockImplementation(async (cmd: string, rawArgs?: unknown) => {
      const args = rawArgs as { tool?: string } | undefined;
      if (cmd === "cmd_external_tools_status") {
        return {
          devmap: { tool: "devmap", installed: false, install_ready: true, analysis_install_ready: false },
          manvi: { tool: "manvi", installed: false, install_ready: true },
        };
      }
      if (cmd === "cmd_devcouncil_suite_status") {
        return {
          suite: { components: [], presets: [], complete: false },
          doctor: null,
          doctor_reason: "no repo",
          warnings: [],
        };
      }
      if (cmd === "cmd_tool_ladder") {
        return {
          tool: args?.tool,
          selected: "prebuilt_release",
          rungs: [{ rung: "prebuilt_release", available: true, block: null, command: "download", cost: "s" }],
        };
      }
      if (cmd === "cmd_external_tool_install") {
        return {
          tool: "devmap",
          ok: false,
          binary: null,
          lookup: null,
          version: null,
          source_used: null,
          command: "download",
          exit_code: null,
          stdout: "",
          stderr: "",
          timed_out: false,
          cancelled: true,
          reason: "cancelled",
        };
      }
      return {};
    });

    await expect(runInstallStack()).resolves.toBe(false);
    const installCalls = vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === "cmd_external_tool_install");
    expect(installCalls).toHaveLength(1);
    expect(get(onboardingStore.stackInstall).completed).toEqual([]);
    expect(get(onboardingStore.stackInstall).failures).toEqual([{ tool: "devmap", reason: "Cancelled." }]);
  });

  it("runInstallStack rejects a concurrent second call during pre-install awaits", async () => {
    let releaseStatus!: (value: unknown) => void;
    vi.mocked(invoke).mockImplementation((cmd: string, rawArgs?: unknown) => {
      const args = rawArgs as { tool?: string } | undefined;
      if (cmd === "cmd_external_tools_status") {
        return new Promise((resolve) => {
          releaseStatus = resolve;
        }) as never;
      }
      if (cmd === "cmd_devcouncil_suite_status") {
        return Promise.resolve({
          suite: {
            components: [
              { id: "devmap", label: "DevMap", need: "required", purpose: "", installed: false, path: null, version: { kind: "unavailable", detail: "" }, reason: null, presets: ["analysis"] },
            ],
            presets: [],
            complete: false,
          },
          doctor: null,
          doctor_reason: "no repo",
          warnings: [],
        }) as never;
      }
      if (cmd === "cmd_tool_ladder") {
        return Promise.resolve({
          tool: args?.tool,
          selected: "local_checkout",
          rungs: [{ rung: "local_checkout", available: true, block: null, command: "install", cost: "1m" }],
        }) as never;
      }
      if (cmd === "cmd_external_tool_install") {
        return Promise.resolve({
          tool: args?.tool,
          ok: true,
          binary: `/bin/${args?.tool}`,
          lookup: "path_search",
          version: "1.0.0",
          source_used: null,
          command: "install",
          exit_code: 0,
          stdout: "",
          stderr: "",
          timed_out: false,
          cancelled: false,
          reason: null,
        }) as never;
      }
      if (cmd === "cmd_tool_verify") {
        return Promise.resolve({ tool: args?.tool, ok: true, binary: `/bin/${args?.tool}`, detail: "ok" }) as never;
      }
      return Promise.resolve(undefined) as never;
    });

    const first = runInstallStack({ devcouncilPreset: "analysis" });
    expect(get(onboardingStore.stackInstall).active).toBe(true);
    expect(get(onboardingStore.installing)).toBeNull();

    // Second call arrives while the first is still awaiting pre-install status/ladder.
    await expect(runInstallStack({ devcouncilPreset: "analysis" })).resolves.toBe(false);

    // Let the first run finish cleanly (including post-install status refresh).
    await flush();
    vi.mocked(invoke).mockImplementation(async (cmd: string, rawArgs?: unknown) => {
      const args = rawArgs as { tool?: string } | undefined;
      if (cmd === "cmd_external_tools_status") {
        return { devmap: { tool: "devmap", installed: true }, manvi: { tool: "manvi", installed: true } };
      }
      if (cmd === "cmd_devcouncil_suite_status") {
        return {
          suite: {
            components: [
              { id: "devmap", label: "DevMap", need: "required", purpose: "", installed: false, path: null, version: { kind: "unavailable", detail: "" }, reason: null, presets: ["analysis"] },
            ],
            presets: [],
            complete: false,
          },
          doctor: null,
          doctor_reason: "no repo",
          warnings: [],
        };
      }
      if (cmd === "cmd_tool_ladder") {
        return {
          tool: args?.tool,
          selected: "local_checkout",
          rungs: [{ rung: "local_checkout", available: true, block: null, command: "install", cost: "1m" }],
        };
      }
      if (cmd === "cmd_external_tool_install") {
        return {
          tool: args?.tool,
          ok: true,
          binary: `/bin/${args?.tool}`,
          lookup: "path_search",
          version: "1.0.0",
          source_used: null,
          command: "install",
          exit_code: 0,
          stdout: "",
          stderr: "",
          timed_out: false,
          cancelled: false,
          reason: null,
        };
      }
      if (cmd === "cmd_tool_verify") {
        return { tool: args?.tool, ok: true, binary: `/bin/${args?.tool}`, detail: "ok" };
      }
      return {};
    });
    releaseStatus({ devmap: { tool: "devmap", installed: false }, manvi: { tool: "manvi", installed: false } });
    await expect(first).resolves.toBe(true);
    expect(get(onboardingStore.stackInstall).active).toBe(false);
    const installCalls = vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === "cmd_external_tool_install");
    expect(installCalls).toHaveLength(2);
  });
});

describe("Quick Install with DevMap already present", () => {
  const toolStatus = (devmap: boolean, manvi: boolean) => ({
    devmap: { tool: "devmap", installed: devmap, install_ready: true, analysis_install_ready: true },
    manvi: { tool: "manvi", installed: manvi, install_ready: true },
  });
  const suiteOf = (ids: string[], installed: boolean) => ({
    suite: { components: ids.map((id) => ({ id, installed })), presets: [], complete: installed },
    doctor: null,
    doctor_reason: null,
    warnings: [],
  });

  function host(status: unknown, suite: unknown) {
    vi.mocked(invoke).mockImplementation(async (cmd: string, args?: unknown) => {
      const tool = (args as { tool?: string } | undefined)?.tool;
      if (cmd === "cmd_external_tools_status") return status;
      if (cmd === "cmd_devcouncil_suite_status") return suite;
      if (cmd === "cmd_tool_ladder") return { tool, rungs: [] };
      if (cmd === "cmd_external_tool_install") return { tool, ok: true };
      if (cmd === "cmd_tool_verify") return { tool, ok: true };
      return {};
    });
  }
  const installed = () =>
    vi.mocked(invoke).mock.calls
      .filter(([cmd]) => cmd === "cmd_external_tool_install")
      .map(([, args]) => (args as { tool: string }).tool);

  beforeEach(() => {
    onboardingStore.status.set(null);
    onboardingStore.suite.set(null);
    onboardingStore.stackInstall.set({ active: false, currentLabel: null, completed: [], failures: [] });
  });

  it.each([
    ["a missing analysis component", suiteOf(["dcstore", "dcverify", "dcgrep"], false)],
    ["a suite report that lists no analysis component", suiteOf([], true)],
  ])("installs the analysis suite for %s and only verifies Manvi", async (_name, suite) => {
    host(toolStatus(true, true), suite);
    await expect(runInstallStack({ devcouncilPreset: "analysis" })).resolves.toBe(true);
    expect(installed()).toEqual(["devmap"]);
    expect(get(onboardingStore.stackInstall)).toMatchObject({ completed: ["devmap", "manvi"], failures: [] });
    expect(get(onboardingStore.verifyByTool).manvi?.ok).toBe(true);
  });

  it("installs nothing when every analysis component is present", async () => {
    host(toolStatus(true, true), suiteOf(["dcstore", "dcverify", "dcgrep"], true));
    await expect(runInstallStack({ devcouncilPreset: "analysis" })).resolves.toBe(true);
    expect(installed()).toEqual([]);
  });
});

describe("boot seeding and progress listener failures", () => {
  it("seedToolConfig publishes the boot snapshot without reading the host", () => {
    const view = { config: { onboarding: { dismissed: true } } } as never;
    seedToolConfig(view);
    expect(get(onboardingStore.config)).toBe(view);
    expect(invoke).not.toHaveBeenCalled();
  });

  it("opens the wizard even when the progress listener cannot register, and retries next time", async () => {
    vi.resetModules();
    const { listen } = await import("@tauri-apps/api/event");
    vi.mocked(listen).mockClear();
    vi.mocked(listen).mockRejectedValueOnce(new Error("no event bridge"));
    vi.mocked(invoke).mockResolvedValue({});
    const fresh = await import("./onboardingStore");
    fresh.openSetupWizard("devmap");
    await flush();
    expect(get(fresh.onboardingStore.wizard).open).toBe(true);
    fresh.openSetupWizard("devmap");
    await flush();
    expect(listen).toHaveBeenCalledTimes(2);
  });
});

describe("other tools Waylode can use", () => {
  const gitRow = (found: boolean) => ({
    id: "git",
    label: "Git",
    purpose: "p",
    found,
    satisfies: found,
    path: null,
    version: found ? "2.50.0" : null,
    note: null,
    plan: { command: "brew install git", runnable: true, manual_reason: null },
  });
  const idle = { dep: null, active: false, line: null, message: null, failed: false } as const;

  beforeEach(() => {
    onboardingStore.runtimeDeps.set(null);
    onboardingStore.runtimeDepsError.set(null);
    onboardingStore.runtimeInstall.set(idle);
    onboardingStore.installing.set(null);
  });

  it("opening the wizard looks for none of them", async () => {
    vi.mocked(invoke).mockResolvedValue({});
    openSetupWizard("devmap", "preflight");
    await flush();
    const asked = vi.mocked(invoke).mock.calls.map(([cmd]) => cmd);
    expect(asked).toContain("cmd_tool_ladder");
    expect(asked.filter((cmd) => cmd.startsWith("cmd_runtime"))).toEqual([]);
  });

  it("says why a check failed and keeps what it knew", async () => {
    onboardingStore.runtimeDeps.set({ dependencies: [gitRow(true)] } as never);
    vi.mocked(invoke).mockRejectedValue("no bridge");
    await loadRuntimeDeps();
    expect(get(onboardingStore.runtimeDepsError)).toContain("no bridge");
    expect(get(onboardingStore.runtimeDepsLoading)).toBe(false);
    expect(get(onboardingStore.runtimeDeps)?.dependencies).toHaveLength(1);
  });

  it("sends only which program, and takes the row the installer left", async () => {
    onboardingStore.runtimeDeps.set({ dependencies: [gitRow(false)] } as never);
    vi.mocked(invoke).mockResolvedValue({ dep: "git", result: "installed", reason: null, status: gitRow(true) });
    await runRuntimeInstall("git");
    expect(vi.mocked(invoke).mock.calls).toEqual([["cmd_runtime_dep_install_run", { dep: "git" }]]);
    expect(get(onboardingStore.runtimeDeps)?.dependencies[0]?.found).toBe(true);
    expect(get(onboardingStore.runtimeInstall)).toEqual({ ...idle, dep: "git" });
  });

  it("a No is not a failure, and a second install waits", async () => {
    let answer!: (value: unknown) => void;
    vi.mocked(invoke).mockImplementation(() => new Promise((resolve) => { answer = resolve; }));
    const first = runRuntimeInstall("git");
    await flush();
    expect(get(onboardingStore.runtimeInstall)).toMatchObject({ dep: "git", active: true });
    await runRuntimeInstall("go");
    expect(invoke).toHaveBeenCalledTimes(1);
    answer({ dep: "git", result: "declined", reason: "Nothing was installed.", status: null });
    await first;
    expect(get(onboardingStore.runtimeInstall)).toEqual({ ...idle, dep: "git", message: "Nothing was installed." });
  });

  it("waits while the DevMap and Manvi stack is being installed", async () => {
    const before = get(onboardingStore.stackInstall);
    onboardingStore.stackInstall.set({ ...before, active: true });
    vi.mocked(invoke).mockClear();
    await runRuntimeInstall("git");
    expect(invoke).not.toHaveBeenCalled();
    onboardingStore.stackInstall.set(before);
  });

  it("shows an installer's lines on its own row, not on the DevMap install", async () => {
    vi.resetModules();
    const { listen } = await import("@tauri-apps/api/event");
    let emit!: (tool: string, line: string) => void;
    vi.mocked(listen).mockImplementationOnce(async (_event, handler) => {
      emit = (tool, line) => handler({ payload: { tool, line, rung: null } } as never);
      return () => {};
    });
    let answer!: (value: unknown) => void;
    vi.mocked(invoke).mockImplementation(() => new Promise((resolve) => { answer = resolve; }));
    const fresh = await import("./onboardingStore");
    const running = fresh.runRuntimeInstall("git");
    await flush();
    emit("git", "pouring git");
    expect(get(fresh.onboardingStore.runtimeInstall).line).toBe("pouring git");
    expect(get(fresh.onboardingStore.progressLine)).toBeNull();
    emit("devmap", "compiling");
    expect(get(fresh.onboardingStore.progressLine)).toBe("compiling");
    expect(get(fresh.onboardingStore.runtimeInstall).line).toBe("pouring git");
    answer({ dep: "git", result: "cancelled", reason: "Cancelled.", status: null });
    await running;
    // A line that arrives late, or from another window's install, goes nowhere.
    emit("git", "late");
    emit("claude", "elsewhere");
    expect(get(fresh.onboardingStore.progressLine)).toBe("compiling");
    expect(get(fresh.onboardingStore.runtimeInstall).line).toBeNull();
  });

  it("a cancel that can't be sent says so", async () => {
    vi.mocked(invoke).mockRejectedValue("gone");
    await cancelRuntimeInstall();
    expect(get(onboardingStore.runtimeInstall)).toMatchObject({ failed: true });
    expect(get(onboardingStore.runtimeInstall).message).toContain("Couldn't cancel the install.");
  });
});

describe("wizardLoadState per-domain lifecycle and stale-ticket rejection", () => {
  function deferred<T = unknown>() {
    let resolve!: (value: T) => void;
    let reject!: (reason?: unknown) => void;
    const promise = new Promise<T>((res, rej) => {
      resolve = res;
      reject = rej;
    });
    return { promise, resolve, reject };
  }

  beforeEach(() => {
    onboardingStore.status.set(null);
    onboardingStore.suite.set(null);
    onboardingStore.config.set(null);
    onboardingStore.ladder.set(null);
    onboardingStore.preflight.set(null);
    resetWizardLoadState();
  });

  it("tracks idle -> loading -> ready and error transitions for status, suite, config, and ladder", async () => {
    expect(get(onboardingStore.wizardLoadState)).toEqual({
      status: { phase: "idle", error: null },
      suite: { phase: "idle", error: null },
      config: { phase: "idle", error: null },
      ladder: { phase: "idle", error: null },
    });
    expect(get(onboardingStore.loadError)).toBeNull();

    // Status: loading -> ready -> error
    const statusGate = deferred();
    vi.mocked(invoke).mockImplementation((cmd: string) => {
      if (cmd === "cmd_tool_capability_refresh") return Promise.resolve(undefined) as never;
      if (cmd === "cmd_external_tools_status") return statusGate.promise as never;
      return Promise.resolve({}) as never;
    });
    const statusPending = refreshToolsStatus();
    expect(get(onboardingStore.wizardLoadState).status).toEqual({ phase: "loading", error: null });
    statusGate.resolve({ devmap: { tool: "devmap", installed: true }, manvi: { tool: "manvi", installed: false } });
    await statusPending;
    expect(get(onboardingStore.wizardLoadState).status).toEqual({ phase: "ready", error: null });

    vi.mocked(invoke).mockRejectedValueOnce(new Error("status ipc failed"));
    await refreshToolsStatus();
    expect(get(onboardingStore.wizardLoadState).status.phase).toBe("error");
    expect(get(onboardingStore.wizardLoadState).status.error).toContain("status ipc failed");
    expect(get(onboardingStore.loadError)).toContain("status ipc failed");

    // Suite: loading -> error -> ready (never swallowed)
    const suiteGate = deferred();
    vi.mocked(invoke).mockImplementation((cmd: string) => {
      if (cmd === "cmd_devcouncil_suite_status") return suiteGate.promise as never;
      return Promise.resolve({}) as never;
    });
    const suitePending = refreshSuiteStatus();
    expect(get(onboardingStore.wizardLoadState).suite).toEqual({ phase: "loading", error: null });
    suiteGate.reject(new Error("suite probe failed"));
    await suitePending;
    expect(get(onboardingStore.wizardLoadState).suite.phase).toBe("error");
    expect(get(onboardingStore.wizardLoadState).suite.error).toContain("suite probe failed");
    expect(get(onboardingStore.loadError)).toContain("status ipc failed");
    expect(get(onboardingStore.loadError)).toContain("suite probe failed");

    vi.mocked(invoke).mockResolvedValueOnce({
      suite: { components: [], presets: [], complete: false },
      doctor: null,
      doctor_reason: null,
      warnings: [],
    });
    await refreshSuiteStatus();
    expect(get(onboardingStore.wizardLoadState).suite).toEqual({ phase: "ready", error: null });
    // Status error stays intact when suite recovers.
    expect(get(onboardingStore.wizardLoadState).status.phase).toBe("error");

    // Config: loading -> ready -> error
    const configGate = deferred();
    vi.mocked(invoke).mockImplementation((cmd: string) => {
      if (cmd === "cmd_tool_config_get") return configGate.promise as never;
      return Promise.resolve({}) as never;
    });
    const configPending = refreshToolConfig();
    expect(get(onboardingStore.wizardLoadState).config).toEqual({ phase: "loading", error: null });
    configGate.resolve({
      config: { version: 1, devmap: {}, manvi: {}, onboarding: { skipped_tools: [], dismissed: false } },
      path: "/tmp/tools.json",
      stale: [],
    });
    await configPending;
    expect(get(onboardingStore.wizardLoadState).config).toEqual({ phase: "ready", error: null });

    vi.mocked(invoke).mockRejectedValueOnce(new Error("config corrupt"));
    await refreshToolConfig();
    expect(get(onboardingStore.wizardLoadState).config.phase).toBe("error");
    expect(get(onboardingStore.wizardLoadState).config.error).toContain("config corrupt");

    // Ladder: loading -> ready -> error
    const ladderGate = deferred();
    const preflightGate = deferred();
    vi.mocked(invoke).mockImplementation((cmd: string) => {
      if (cmd === "cmd_tool_ladder") return ladderGate.promise as never;
      if (cmd === "cmd_tool_preflight") return preflightGate.promise as never;
      return Promise.resolve({}) as never;
    });
    setWizardTool("devmap");
    expect(get(onboardingStore.wizardLoadState).ladder).toEqual({ phase: "loading", error: null });
    ladderGate.resolve({ tool: "devmap", selected: "prebuilt_release", rungs: [] });
    await flush();
    // Still loading until preflight finishes too.
    expect(get(onboardingStore.wizardLoadState).ladder).toEqual({ phase: "loading", error: null });
    preflightGate.resolve({ tool: "devmap", ok: true, requirements: [], estimate: "s" });
    await flush();
    expect(get(onboardingStore.wizardLoadState).ladder).toEqual({ phase: "ready", error: null });
    // Sibling domain errors were not cleared by ladder load.
    expect(get(onboardingStore.wizardLoadState).status.phase).toBe("error");
    expect(get(onboardingStore.wizardLoadState).config.phase).toBe("error");
  });

  it("ignores superseded replies for status, suite, config, and ladder domains", async () => {
    const firstStatus = deferred();
    const secondStatus = deferred();
    let statusCalls = 0;

    const firstSuite = deferred();
    const secondSuite = deferred();
    let suiteCalls = 0;

    const firstConfig = deferred();
    const secondConfig = deferred();
    let configCalls = 0;

    vi.mocked(invoke).mockImplementation((cmd: string) => {
      if (cmd === "cmd_tool_capability_refresh") return Promise.resolve(undefined) as never;
      if (cmd === "cmd_external_tools_status") {
        statusCalls += 1;
        return (statusCalls === 1 ? firstStatus.promise : secondStatus.promise) as never;
      }
      if (cmd === "cmd_devcouncil_suite_status") {
        suiteCalls += 1;
        return (suiteCalls === 1 ? firstSuite.promise : secondSuite.promise) as never;
      }
      if (cmd === "cmd_tool_config_get") {
        configCalls += 1;
        return (configCalls === 1 ? firstConfig.promise : secondConfig.promise) as never;
      }
      return Promise.resolve({}) as never;
    });

    const pStatus1 = refreshToolsStatus();
    const pSuite1 = refreshSuiteStatus();
    const pConfig1 = refreshToolConfig();
    await flush();

    const pStatus2 = refreshToolsStatus();
    const pSuite2 = refreshSuiteStatus();
    const pConfig2 = refreshToolConfig();
    await flush();

    // Newer tickets succeed first.
    secondStatus.resolve({ devmap: { tool: "devmap", installed: true }, manvi: { tool: "manvi", installed: true } });
    secondSuite.resolve({ suite: { components: [{ id: "devmap", installed: true }], presets: [], complete: true }, doctor: null, doctor_reason: null, warnings: [] });
    secondConfig.resolve({
      config: { version: 1, devmap: { source_root: "/fresh" }, manvi: {}, onboarding: { skipped_tools: [], dismissed: false } },
      path: "/fresh/tools.json",
      stale: [],
    });
    await Promise.all([pStatus2, pSuite2, pConfig2]);

    // Stale tickets fail / return stale payloads afterwards and must be dropped.
    firstStatus.reject(new Error("stale status error"));
    firstSuite.reject(new Error("stale suite error"));
    firstConfig.resolve({
      config: { version: 1, devmap: { source_root: "/stale" }, manvi: {}, onboarding: { skipped_tools: [], dismissed: false } },
      path: "/stale/tools.json",
      stale: [],
    });
    await Promise.all([pStatus1, pSuite1, pConfig1]);

    expect(get(onboardingStore.status)?.devmap.installed).toBe(true);
    expect(get(onboardingStore.suite)?.suite.complete).toBe(true);
    expect(get(onboardingStore.config)?.path).toBe("/fresh/tools.json");
    expect(get(onboardingStore.wizardLoadState)).toEqual({
      status: { phase: "ready", error: null },
      suite: { phase: "ready", error: null },
      config: { phase: "ready", error: null },
      ladder: { phase: "idle", error: null },
    });
    expect(get(onboardingStore.loadError)).toBeNull();
  });
});
