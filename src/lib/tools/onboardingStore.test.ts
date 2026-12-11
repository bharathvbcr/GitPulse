import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { invoke } from "@tauri-apps/api/core";
import {
  cancelInstall,
  cloneSource,
  closeSetupWizard,
  dismissCoachMark,
  dismissFirstRun,
  ensureToolsStatus,
  finishSetup,
  hydrateOnboarding,
  markOnboardingComplete,
  mergeLegacyOnboardingState,
  onboardingStore,
  openSetupWizard,
  refreshToolsStatus,
  resetAllOnboarding,
  resetEnsureToolsStatus,
  resetOnboardingHydrationForTests,
  retryWizardLoad,
  runInstall,
  runInstallStack,
  runVerify,
  saveTourProgress,
  setTourOpen,
  setupOutcome,
  setWizardStep,
  setWizardTool,
  setWizardPreset,
} from "./onboardingStore";
import { productTour } from "./productTour";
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
  closeSetupWizard();
});

const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

describe("failed reads and actions are shown, not swallowed (SO-2)", () => {
  beforeEach(() => {
    onboardingStore.config.set(null);
    onboardingStore.verify.set(null);
    onboardingStore.loadError.set(null);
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

  it("the last step only claims completion for a passing verify of this tool", () => {
    const report = (tool: "devmap" | "manvi", ok: boolean) => ({ tool, ok, binary: null, detail: "" }) as never;
    expect(setupOutcome(null, "devmap")).toBe("skipped");
    expect(setupOutcome(report("manvi", true), "devmap")).toBe("skipped");
    expect(setupOutcome(report("devmap", false), "devmap")).toBe("failed");
    expect(setupOutcome(report("devmap", true), "devmap")).toBe("passed");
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
    await runInstall("devmap", "toolchain_remote");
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
    await dismissFirstRun();
    expect(invoke).toHaveBeenCalledWith(
      "cmd_tool_config_save",
      expect.objectContaining({
        config: expect.objectContaining({
          onboarding: expect.objectContaining({ dismissed: true }),
        }),
      }),
    );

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
});

describe("ensureToolsStatus", () => {
  beforeEach(() => {
    onboardingStore.status.set(null);
    onboardingStore.loadError.set(null);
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
    onboardingStore.verify.set(null);
    onboardingStore.stackInstall.set({ active: false, currentLabel: null, completed: [], failed: null });
  });

  it("bestInstallRung skips already_on_path and picks first available install rung", () => {
    expect(
      bestInstallRung({
        tool: "devmap",
        selected: "already_on_path",
        rungs: [
          { rung: "already_on_path", available: true, block: null, command: null, cost: "nothing" },
          { rung: "prebuilt_release", available: false, block: "none", command: null, cost: "s" },
          { rung: "toolchain_remote", available: true, block: null, command: "cargo install", cost: "m" },
          { rung: "local_checkout", available: true, block: null, command: "cargo install --path", cost: "m" },
        ],
      }),
    ).toBe("toolchain_remote");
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

    const outcome = await runInstall("devmap", "toolchain_remote", "analysis");
    expect(outcome?.ok).toBe(true);
    expect(invoke).toHaveBeenCalledWith("cmd_external_tool_install", {
      tool: "devmap",
      rung: "toolchain_remote",
      preset: "analysis",
    });
  });

  it("runInstallStack installs missing DevCouncil analysis suite and Manvi sequentially", async () => {
    const installedTools: string[] = [];
    vi.mocked(invoke).mockImplementation(async (cmd: string, rawArgs?: unknown) => {
      const args = rawArgs as { tool?: string; preset?: string } | undefined;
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
          selected: "toolchain_remote",
          rungs: [
            { rung: "already_on_path", available: false, block: "missing", command: null, cost: "0" },
            { rung: "toolchain_remote", available: true, block: null, command: "install", cost: "1m" },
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
      ["cmd_external_tool_install", { tool: "devmap", rung: "toolchain_remote", preset: "analysis" }],
      ["cmd_external_tool_install", { tool: "manvi", rung: "toolchain_remote" }],
    ]);
    expect(get(onboardingStore.stackInstall).failed).toBeNull();
  });

  it("runInstallStack stops on first failure without installing manvi", async () => {
    vi.mocked(invoke).mockImplementation(async (cmd: string, rawArgs?: unknown) => {
      const args = rawArgs as { tool?: string } | undefined;
      if (cmd === "cmd_external_tools_status") {
        return { devmap: { tool: "devmap", installed: false }, manvi: { tool: "manvi", installed: false } };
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
          selected: "toolchain_remote",
          rungs: [{ rung: "toolchain_remote", available: true, block: null, command: "install", cost: "1m" }],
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
          command: "cargo install",
          exit_code: 1,
          stdout: "",
          stderr: "",
          timed_out: false,
          cancelled: false,
          reason: "cargo failed",
        };
      }
      return {};
    });

    await expect(runInstallStack({ devcouncilPreset: "analysis" })).resolves.toBe(false);
    const installCalls = vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === "cmd_external_tool_install");
    expect(installCalls).toHaveLength(1);
    expect(get(onboardingStore.stackInstall).failed).toEqual({ tool: "devmap", reason: "cargo failed" });
  });
});

describe("unified onboarding state in tools.json", () => {
  function memoryStorage(initial: Record<string, string> = {}) {
    const map = new Map(Object.entries(initial));
    return {
      getItem: (key: string) => map.get(key) ?? null,
      setItem: (key: string, value: string) => {
        map.set(key, value);
      },
      removeItem: (key: string) => {
        map.delete(key);
      },
      map,
    };
  }

  beforeEach(() => {
    onboardingStore.config.set(null);
    resetOnboardingHydrationForTests();
  });

  it("migrates legacy product-tour and seenCoachMarks into tools.json when absent and is idempotent", async () => {
    const storage = memoryStorage({
      "gitpulse.product-tour.v1": JSON.stringify({ version: 1, step: 8, status: "completed" }),
      gitpulse_interface_prefs: JSON.stringify({ seenCoachMarks: { "coach-palette": true } }),
    });

    const initialView = {
      config: {
        version: 1,
        devmap: { binary: "/usr/local/bin/devmap" },
        manvi: {},
        onboarding: { skipped_tools: [], dismissed: false },
      },
      path: "/tmp/tools.json",
      stale: [],
    };

    vi.mocked(invoke).mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "cmd_tool_config_get") return initialView;
      if (cmd === "cmd_tool_config_save") {
        return { ...initialView, config: args?.config };
      }
      return {};
    });

    const migrated = await hydrateOnboarding(storage);
    expect(migrated.tour_step).toBe(8);
    expect(migrated.tour_status).toBe("completed");
    expect(migrated.seen_coach_marks).toEqual({ "coach-palette": true });

    const saveCalls = vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === "cmd_tool_config_save");
    expect(saveCalls).toHaveLength(1);
    expect(saveCalls[0]?.[1]).toEqual({
      config: expect.objectContaining({
        devmap: { binary: "/usr/local/bin/devmap" },
        onboarding: expect.objectContaining({
          tour_step: 8,
          tour_status: "completed",
          seen_coach_marks: { "coach-palette": true },
        }),
      }),
    });

    // Idempotent: merging again against migrated tools.json produces no change.
    const second = mergeLegacyOnboardingState(migrated, storage);
    expect(second.changed).toBe(false);
    expect(second.onboarding.tour_status).toBe("completed");
    expect(second.onboarding.seen_coach_marks).toEqual({ "coach-palette": true });
  });

  it("does not re-open completed tour or coach marks after localStorage is cleared", async () => {
    const emptyStorage = memoryStorage({});
    const completedView = {
      config: {
        version: 1,
        devmap: {},
        manvi: {},
        onboarding: {
          skipped_tools: [],
          dismissed: true,
          completed_at: "2026-04-01T00:00:00Z",
          tour_step: 8,
          tour_status: "completed" as const,
          seen_coach_marks: { "coach-palette": true },
        },
      },
      path: "/tmp/tools.json",
      stale: [],
    };

    vi.mocked(invoke).mockResolvedValue(completedView);
    const hydrated = await hydrateOnboarding(emptyStorage);
    productTour.syncFromOnboarding(hydrated);

    expect(get(productTour).open).toBe(false);
    expect(get(productTour).status).toBe("completed");
    expect(get(onboardingStore.seenCoachMarks)["coach-palette"]).toBe(true);
    expect(get(onboardingStore.showWelcomeChecklist)).toBe(false);
  });

  it("coordinates overlays so CoachMark never renders while ProductTour or SetupWizard is open", () => {
    setTourOpen(false);
    closeSetupWizard();
    expect(get(onboardingStore.canShowCoachMark)).toBe(true);

    setTourOpen(true);
    expect(get(onboardingStore.canShowCoachMark)).toBe(false);

    setTourOpen(false);
    openSetupWizard("devmap", "explain");
    expect(get(onboardingStore.canShowCoachMark)).toBe(false);

    closeSetupWizard();
    expect(get(onboardingStore.canShowCoachMark)).toBe(true);
  });

  it("persists tour progress and coach marks, and resets all onboarding state in one save", async () => {
    const currentView = {
      config: {
        version: 1,
        devmap: {},
        manvi: {},
        onboarding: {
          skipped_tools: ["manvi"],
          dismissed: true,
          completed_at: "2026-04-01T00:00:00Z",
          tour_step: 4,
          tour_status: "deferred" as const,
          seen_coach_marks: { "coach-palette": true },
        },
      },
      path: "/tmp/tools.json",
      stale: [],
    };
    onboardingStore.config.set(currentView);
    vi.mocked(invoke).mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === "cmd_tool_config_save") {
        return { ...currentView, config: args?.config };
      }
      return currentView;
    });

    await expect(saveTourProgress(5, "active")).resolves.toBe(true);
    expect(get(onboardingStore.onboarding).tour_step).toBe(5);
    expect(get(onboardingStore.onboarding).tour_status).toBe("active");

    await dismissCoachMark("coach-extra");
    expect(get(onboardingStore.seenCoachMarks)["coach-extra"]).toBe(true);

    vi.mocked(invoke).mockClear();
    await expect(resetAllOnboarding()).resolves.toBe(true);

    const saveCalls = vi.mocked(invoke).mock.calls.filter(([cmd]) => cmd === "cmd_tool_config_save");
    expect(saveCalls).toHaveLength(1);
    expect(saveCalls[0]?.[1]).toEqual({
      config: expect.objectContaining({
        onboarding: {
          completed_at: null,
          skipped_tools: [],
          dismissed: false,
          tour_step: null,
          tour_status: null,
          seen_coach_marks: {},
        },
      }),
    });
    expect(get(onboardingStore.seenCoachMarks)).toEqual({});
    expect(get(onboardingStore.onboarding).dismissed).toBe(false);
  });
});
