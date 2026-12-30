// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";

const invokeMock = vi.fn();
const listenMock = vi.fn();
vi.mock("@tauri-apps/api/core", () => ({ invoke: (...args: unknown[]) => invokeMock(...args) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: (...args: unknown[]) => listenMock(...args) }));

const ladderFor = (tool: string, selected: string) => ({ tool, selected, rungs: [] });

type Gate = { resolve: (value: unknown) => void };

async function freshStore() {
  vi.resetModules();
  return import("./onboardingStore");
}

beforeEach(() => {
  invokeMock.mockReset();
  listenMock.mockReset();
  listenMock.mockImplementation(async () => () => {});
});

describe("setup wizard ladder replies are ticketed", () => {
  it("drops a slow reply for the tool the user switched away from", async () => {
    const gates = new Map<string, Gate>();
    invokeMock.mockImplementation((cmd: string, args?: { tool?: string }) => {
      if (cmd === "cmd_tool_ladder") {
        return new Promise((resolve) => gates.set(args?.tool ?? "", { resolve }));
      }
      return Promise.resolve({});
    });
    const store = await freshStore();
    store.openSetupWizard("devmap");
    store.setWizardTool("manvi");
    // The switch clears what the previous tool's ladder left behind.
    expect(get(store.onboardingStore.ladder)).toBeNull();

    gates.get("manvi")!.resolve(ladderFor("manvi", "prebuilt_release"));
    await vi.waitFor(() => expect(get(store.onboardingStore.ladder)?.selected).toBe("prebuilt_release"));
    gates.get("devmap")!.resolve(ladderFor("devmap", "local_checkout"));
    await new Promise((r) => setTimeout(r, 10));

    expect(get(store.onboardingStore.ladder)?.tool).toBe("manvi");
    expect(get(store.onboardingStore.ladder)?.selected).toBe("prebuilt_release");
    // The late devmap reply must not start a devmap preflight either.
    expect(invokeMock.mock.calls.filter(([cmd, a]) => cmd === "cmd_tool_preflight" && a?.tool === "devmap")).toHaveLength(0);
  });

  it("clears the ladder and preflight at the moment of the switch", async () => {
    invokeMock.mockImplementation(async (cmd: string, args?: { tool?: string }) =>
      cmd === "cmd_tool_ladder" ? ladderFor(args?.tool ?? "", "path") : { tool: args?.tool, requirements: [], estimate: "s" },
    );
    const store = await freshStore();
    store.openSetupWizard("devmap");
    await vi.waitFor(() => expect(get(store.onboardingStore.preflight)).not.toBeNull());
    invokeMock.mockImplementation(() => new Promise(() => {}));
    store.setWizardTool("manvi");
    expect(get(store.onboardingStore.ladder)).toBeNull();
    expect(get(store.onboardingStore.preflight)).toBeNull();
  });
});

describe("wizard load coordinator isolates domains and tickets concurrent reads", () => {
  type Deferred<T = unknown> = {
    promise: Promise<T>;
    resolve: (value: T) => void;
    reject: (reason?: unknown) => void;
  };

  function deferred<T = unknown>(): Deferred<T> {
    let resolve!: (value: T) => void;
    let reject!: (reason?: unknown) => void;
    const promise = new Promise<T>((res, rej) => {
      resolve = res;
      reject = rej;
    });
    return { promise, resolve, reject };
  }

  it("keeps a preflight failure intact when a slower status read resolves later during openSetupWizard", async () => {
    const statusGate = deferred();
    const suiteGate = deferred();
    const configGate = deferred();
    const ladderGate = deferred();
    const preflightGate = deferred();

    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === "cmd_tool_capability_refresh") return Promise.resolve(undefined);
      if (cmd === "cmd_external_tools_status") return statusGate.promise;
      if (cmd === "cmd_devcouncil_suite_status") return suiteGate.promise;
      if (cmd === "cmd_tool_config_get") return configGate.promise;
      if (cmd === "cmd_tool_ladder") return ladderGate.promise;
      if (cmd === "cmd_tool_preflight") return preflightGate.promise;
      return Promise.resolve({});
    });

    const store = await freshStore();
    store.openSetupWizard("devmap");

    // Ladder succeeds, then preflight fails while status is still in flight.
    ladderGate.resolve(ladderFor("devmap", "prebuilt_release"));
    await vi.waitFor(() =>
      expect(invokeMock.mock.calls.some(([cmd]) => cmd === "cmd_tool_preflight")).toBe(true),
    );
    preflightGate.reject(new Error("preflight timed out"));
    await vi.waitFor(() => expect(get(store.onboardingStore.loadError)).toContain("preflight timed out"));

    // Status, suite, and config resolve AFTER preflight failed.
    statusGate.resolve({
      devmap: { tool: "devmap", installed: false, install_ready: true },
      manvi: { tool: "manvi", installed: false, install_ready: true },
    });
    suiteGate.resolve({ suite: { components: [], presets: [], complete: false }, doctor: null, doctor_reason: null, warnings: [] });
    configGate.resolve({
      config: { version: 1, devmap: {}, manvi: {}, onboarding: { skipped_tools: [], dismissed: false } },
      path: "/tmp/tools.json",
      stale: [],
    });
    await new Promise((r) => setTimeout(r, 10));

    expect(get(store.onboardingStore.wizardLoadState)).toEqual({
      status: { phase: "ready", error: null },
      suite: { phase: "ready", error: null },
      config: { phase: "ready", error: null },
      ladder: { phase: "error", error: expect.stringContaining("preflight timed out") },
    });
    expect(get(store.onboardingStore.loadError)).toContain("preflight timed out");
  });

  it("drops stale replies from openSetupWizard when retryWizardLoad supersedes all four domains", async () => {
    const statusGates: Deferred[] = [];
    const suiteGates: Deferred[] = [];
    const configGates: Deferred[] = [];
    const ladderGates: Deferred[] = [];
    const preflightGates: Deferred[] = [];

    invokeMock.mockImplementation((cmd: string) => {
      if (cmd === "cmd_tool_capability_refresh") return Promise.resolve(undefined);
      if (cmd === "cmd_external_tools_status") {
        const d = deferred();
        statusGates.push(d);
        return d.promise;
      }
      if (cmd === "cmd_devcouncil_suite_status") {
        const d = deferred();
        suiteGates.push(d);
        return d.promise;
      }
      if (cmd === "cmd_tool_config_get") {
        const d = deferred();
        configGates.push(d);
        return d.promise;
      }
      if (cmd === "cmd_tool_ladder") {
        const d = deferred();
        ladderGates.push(d);
        return d.promise;
      }
      if (cmd === "cmd_tool_preflight") {
        const d = deferred();
        preflightGates.push(d);
        return d.promise;
      }
      return Promise.resolve({});
    });

    const store = await freshStore();
    store.openSetupWizard("devmap");
    await vi.waitFor(() => {
      expect(statusGates).toHaveLength(1);
      expect(suiteGates).toHaveLength(1);
      expect(configGates).toHaveLength(1);
      expect(ladderGates).toHaveLength(1);
    });

    // User triggers Retry before any of the first wave's reads finish.
    store.retryWizardLoad("devmap");
    await vi.waitFor(() => {
      expect(statusGates).toHaveLength(2);
      expect(suiteGates).toHaveLength(2);
      expect(configGates).toHaveLength(2);
      expect(ladderGates).toHaveLength(2);
    });

    // Newer wave settles with mixed outcomes: status/config/ladder succeed, suite fails.
    statusGates[1].resolve({
      devmap: { tool: "devmap", installed: true, install_ready: true },
      manvi: { tool: "manvi", installed: false, install_ready: true },
    });
    suiteGates[1].reject(new Error("suite daemon unavailable"));
    configGates[1].resolve({
      config: { version: 1, devmap: { source_root: "/new" }, manvi: {}, onboarding: { skipped_tools: [], dismissed: false } },
      path: "/new/tools.json",
      stale: [],
    });
    ladderGates[1].resolve(ladderFor("devmap", "local_checkout"));
    await vi.waitFor(() => expect(preflightGates).toHaveLength(1));
    preflightGates[0].resolve({ tool: "devmap", ok: true, requirements: [], estimate: "1m" });

    await vi.waitFor(() => {
      const state = get(store.onboardingStore.wizardLoadState);
      expect(state.status.phase).toBe("ready");
      expect(state.suite.phase).toBe("error");
      expect(state.config.phase).toBe("ready");
      expect(state.ladder.phase).toBe("ready");
    });

    // Stale first wave settles in reverse / conflicting directions.
    statusGates[0].reject(new Error("stale status failure"));
    suiteGates[0].resolve({ suite: { components: [], presets: [], complete: true }, doctor: null, doctor_reason: null, warnings: [] });
    configGates[0].resolve({
      config: { version: 1, devmap: { source_root: "/stale" }, manvi: {}, onboarding: { skipped_tools: [], dismissed: false } },
      path: "/stale/tools.json",
      stale: [],
    });
    ladderGates[0].reject(new Error("stale ladder failure"));
    await new Promise((r) => setTimeout(r, 10));

    // Newer wave's data, phases, and suite error remain untouched.
    expect(get(store.onboardingStore.status)?.devmap.installed).toBe(true);
    expect(get(store.onboardingStore.config)?.path).toBe("/new/tools.json");
    expect(get(store.onboardingStore.ladder)?.selected).toBe("local_checkout");
    expect(get(store.onboardingStore.suite)).toBeNull();
    expect(get(store.onboardingStore.wizardLoadState)).toEqual({
      status: { phase: "ready", error: null },
      suite: { phase: "error", error: expect.stringContaining("suite daemon unavailable") },
      config: { phase: "ready", error: null },
      ladder: { phase: "ready", error: null },
    });
    expect(get(store.onboardingStore.loadError)).toContain("suite daemon unavailable");
    expect(get(store.onboardingStore.loadError)).not.toContain("stale");
  });
});

describe("tool-install-progress listener", () => {
  it("registers exactly one listener for quick open + install", async () => {
    let release!: (fn: () => void) => void;
    listenMock.mockImplementation(() => new Promise((resolve) => { release = resolve; }));
    invokeMock.mockResolvedValue({});
    const store = await freshStore();
    store.openSetupWizard("devmap");
    const install = store.runInstall("devmap");
    store.openSetupWizard("devmap");
    await new Promise((r) => setTimeout(r, 5));
    release(() => {});
    await install;
    expect(listenMock).toHaveBeenCalledTimes(1);
  });

  it("retries registration after a failed listen instead of caching the failure", async () => {
    listenMock.mockRejectedValueOnce(new Error("no bridge"));
    invokeMock.mockResolvedValue({});
    const store = await freshStore();
    await store.runInstall("devmap");
    await store.runInstall("devmap");
    expect(listenMock).toHaveBeenCalledTimes(2);
  });
});
