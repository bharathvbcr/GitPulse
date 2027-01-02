// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import { policyStatus } from "../enterprise/testStatus";
import type { UpdaterStatusEvent } from "../updates/updaterClient";

vi.mock("../desktop/openExternal", () => ({ openExternal: vi.fn(async () => {}) }));
vi.mock("../desktop/windowState", () => ({
  installWindowStatePersistence: vi.fn(async () => () => {}),
}));
vi.mock("../runtime/idleShedderWiring", () => ({
  startIdleShedder: vi.fn(),
  stopIdleShedder: vi.fn(),
}));
vi.mock("../stores/resourceBudgetWiring", () => ({
  startResourceBudgets: vi.fn(),
}));
vi.mock("../updates/updateCheck", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../updates/updateCheck")>()),
  checkForAppUpdate: vi.fn(),
}));

let statusListener: ((event: UpdaterStatusEvent) => void) | undefined;
vi.mock("../updates/updaterClient", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../updates/updaterClient")>()),
  getUpdaterChannelStatus: vi.fn(),
  setUpdaterChannel: vi.fn(),
  onUpdaterStatusChanged: vi.fn(async (handler?: (event: UpdaterStatusEvent) => void) => {
    statusListener = handler;
    return () => {
      if (statusListener === handler) statusListener = undefined;
    };
  }),
}));

const { openExternal } = await import("../desktop/openExternal");
const { installWindowStatePersistence } = await import("../desktop/windowState");
const { checkForAppUpdate } = await import("../updates/updateCheck");
const { getUpdaterChannelStatus, resetUpdaterStateForTests, setUpdaterChannel, updaterChannelStatus } = await import("../updates/updaterClient");
const { interfaceStore } = await import("../stores/interfaceStore");
const { toastStore } = await import("../stores/toastStore");
const { enterprisePolicyStore, resetEnterprisePolicyStore } = await import("../stores/enterprisePolicyStore");
const { startPostMountBoot } = await import("./postMountBoot");

const openMock = vi.mocked(openExternal);
const checkMock = vi.mocked(checkForAppUpdate);
const channelStatusMock = vi.mocked(getUpdaterChannelStatus);

const flush = async () => {
  await Promise.resolve();
  await Promise.resolve();
  await new Promise((resolve) => setTimeout(resolve, 0));
};

const sampleUpdate = () => ({
  currentVersion: "1.0.0",
  latestVersion: "1.1.0",
  updateAvailable: true,
  releaseUrl: "https://github.com/bharathvbcr/GitPulse/releases/tag/v1.1.0",
  checked: true,
  error: null,
  channel: "oss-stable",
  arch: "aarch64",
  installMethod: "macos_app",
  recommendedAsset: "Waylode_1.1.0_aarch64.dmg",
  checksumsUrl:
    "https://github.com/bharathvbcr/GitPulse/releases/download/v1.1.0/Waylode_1.1.0_SHA256SUMS.txt",
});

describe("startPostMountBoot updater notifications", () => {
  let disposers: Array<() => void> = [];
  let disposed = false;

  beforeEach(() => {
    disposers = [];
    disposed = false;
    statusListener = undefined;
    openMock.mockReset();
    checkMock.mockReset();
    channelStatusMock.mockReset();
    resetUpdaterStateForTests();
    interfaceStore.reset();
    interfaceStore.setCheckForUpdates(true);
    interfaceStore.markUpdateChecked(0);
  });

  afterEach(() => {
    disposed = true;
    for (const fn of disposers) fn();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("opens Settings to Updates for the headless Linux suite", async () => {
    const actionSpy = vi.spyOn(toastStore, "action").mockImplementation(() => "" as never);
    const dispatchSpy = vi.fn(() => true);
    vi.stubGlobal("window", { dispatchEvent: dispatchSpy });
    checkMock.mockResolvedValue(sampleUpdate());
    channelStatusMock.mockResolvedValue({
      current_version: "1.0.0",
      channel: "oss-stable",
      track: "oss",
      config_path: "/tmp/updater.json",
      ptyd_preserves_terminals: true,
      install_kind: "linux_headless_suite",
      self_swap_supported: true,
      rollback_available: false,
    });

    startPostMountBoot({
      track: (fn) => disposers.push(fn),
      isDisposed: () => disposed,
      hasOpenModal: () => false,
      onFlushBeforeHibernate: () => {},
    });
    await flush();

    expect(actionSpy).toHaveBeenCalledTimes(1);
    const [, label, onClick] = actionSpy.mock.calls[0]!;
    expect(label).toBe("Open Updates");
    await onClick();
    expect(dispatchSpy).toHaveBeenCalledWith(
      expect.objectContaining({
        type: "waylode:open-settings",
        detail: { section: "updates" },
      }),
    );
    expect(openMock).not.toHaveBeenCalled();
  });

  it("falls back to View release when self-swap is unsupported", async () => {
    const actionSpy = vi.spyOn(toastStore, "action").mockImplementation(() => "" as never);
    checkMock.mockResolvedValue(sampleUpdate());
    channelStatusMock.mockResolvedValue({
      current_version: "1.0.0",
      channel: "oss-stable",
      track: "oss",
      config_path: "/tmp/updater.json",
      ptyd_preserves_terminals: true,
      install_kind: "package_managed_deb",
      self_swap_supported: false,
      rollback_available: false,
    });

    startPostMountBoot({
      track: (fn) => disposers.push(fn),
      isDisposed: () => disposed,
      hasOpenModal: () => false,
      onFlushBeforeHibernate: () => {},
    });
    await flush();

    expect(actionSpy).toHaveBeenCalledTimes(1);
    const [, label, onClick] = actionSpy.mock.calls[0]!;
    expect(label).toBe("View release");
    await onClick();
    expect(openMock).toHaveBeenCalledWith(
      "https://github.com/bharathvbcr/GitPulse/releases/tag/v1.1.0",
    );
  });

  it.each([
    ["linux_headless_suite", true, 1],
    ["mac_os_app_bundle", false, 0],
    ["mac_os_app_bundle", true, 0],
  ] as const)("says a staged update is ready only where it can be applied: %s, %s", async (install_kind, self_swap_supported, toasts) => {
    const actionSpy = vi.spyOn(toastStore, "action").mockImplementation(() => "" as never);
    channelStatusMock.mockResolvedValue({
      current_version: "1.0.0",
      channel: "oss-stable",
      track: "oss",
      config_path: "/tmp/updater.json",
      ptyd_preserves_terminals: true,
      install_kind,
      self_swap_supported,
      rollback_available: false,
    });
    interfaceStore.setCheckForUpdates(false);

    startPostMountBoot({
      track: (fn) => disposers.push(fn),
      isDisposed: () => disposed,
      hasOpenModal: () => false,
      onFlushBeforeHibernate: () => {},
    });
    await flush();

    expect(statusListener).toBeTypeOf("function");
    statusListener?.({
      phase: "staged",
      channel: "oss-stable",
      latestVersion: "1.1.0",
      stagedVersion: "1.1.0",
      readyToRestart: true,
      deferReasons: [],
      message: "ready",
      isDowngrade: false,
    });
    await flush();

    expect(actionSpy).toHaveBeenCalledTimes(toasts);
    if (toasts === 0) return;
    expect(actionSpy.mock.calls[0]![0]).toContain("1.1.0");
    expect(actionSpy.mock.calls[0]![1]).toBe("Open Updates");
  });

  it.each([
    ["", "main"],
    ["?popout=diff&repo=%2Fr", "diff"],
    ["?popout=terminal", "terminal"],
  ])("remembers the geometry of a window opened on %j as %s", (search, kind) => {
    vi.stubGlobal("window", { location: { search }, dispatchEvent: () => true });
    interfaceStore.setCheckForUpdates(false);
    vi.mocked(installWindowStatePersistence).mockClear();
    vi.mocked(installWindowStatePersistence).mockResolvedValue(() => {});
    startPostMountBoot({
      track: (fn) => disposers.push(fn),
      isDisposed: () => disposed,
      hasOpenModal: () => false,
      onFlushBeforeHibernate: () => {},
    });
    expect(vi.mocked(installWindowStatePersistence).mock.calls[0]![3]).toBe(kind);
  });

  it("hydrates updaterChannelStatus on boot and syncs interfaceStore.includeBetaUpdates from Rust", async () => {
    interfaceStore.setCheckForUpdates(true);
    interfaceStore.setIncludeBetaUpdates(false);
    checkMock.mockResolvedValue({ ...sampleUpdate(), updateAvailable: false, channel: "oss-beta" });
    channelStatusMock.mockResolvedValue({
      current_version: "1.0.0",
      channel: "oss-beta",
      track: "oss",
      config_path: "/tmp/channel.json",
      ptyd_preserves_terminals: true,
      install_kind: "linux_headless_suite",
      self_swap_supported: true,
      rollback_available: false,
    });

    startPostMountBoot({
      track: (fn) => disposers.push(fn),
      isDisposed: () => disposed,
      hasOpenModal: () => false,
      onFlushBeforeHibernate: () => {},
    });
    await flush();

    expect(get(updaterChannelStatus)?.channel).toBe("oss-beta");
    expect(get(interfaceStore).includeBetaUpdates).toBe(true);
    expect(checkMock).toHaveBeenCalledTimes(1);
  });

  describe("with betas chosen before Rust kept the channel", () => {
    const rust = (channel: "oss-stable" | "oss-beta") => ({
      current_version: "1.0.0",
      channel,
      track: "oss" as const,
      config_path: "/tmp/channel.json",
      ptyd_preserves_terminals: true,
      install_kind: "linux_app_image" as const,
      self_swap_supported: false,
      rollback_available: false,
    });
    const setChannelMock = vi.mocked(setUpdaterChannel);
    const boot = async () => {
      startPostMountBoot({
        track: (fn) => disposers.push(fn),
        isDisposed: () => disposed,
        hasOpenModal: () => false,
        onFlushBeforeHibernate: () => {},
      });
      await flush();
    };
    const betasOn = () => get(interfaceStore).includeBetaUpdates;

    beforeEach(() => {
      const kept = new Map<string, string>();
      vi.stubGlobal("localStorage", {
        getItem: (key: string) => kept.get(key) ?? null,
        setItem: (key: string, value: string) => void kept.set(key, value),
      });
      interfaceStore.setIncludeBetaUpdates(true);
      checkMock.mockResolvedValue({ ...sampleUpdate(), updateAvailable: false });
      channelStatusMock.mockResolvedValue(rust("oss-stable"));
      setChannelMock.mockReset();
      resetEnterprisePolicyStore();
    });

    it("tells Rust once, and follows Rust from then on", async () => {
      setChannelMock.mockResolvedValue(rust("oss-beta"));
      await boot();
      expect(setChannelMock.mock.calls).toEqual([["oss-beta"]]);
      expect(betasOn()).toBe(true);
      expect(get(updaterChannelStatus)?.channel).toBe("oss-beta");

      // Later the channel is set back to stable outside this window.
      await boot();
      expect(setChannelMock).toHaveBeenCalledTimes(1);
      expect(betasOn()).toBe(false);
    });

    it("keeps the preference when Rust could not save it, and tries again", async () => {
      setChannelMock.mockRejectedValueOnce(new Error("read-only file system"));
      await boot();
      expect(betasOn()).toBe(true);

      setChannelMock.mockResolvedValue(rust("oss-beta"));
      await boot();
      expect(setChannelMock).toHaveBeenCalledTimes(2);
      expect(get(updaterChannelStatus)?.channel).toBe("oss-beta");
    });

    it("leaves the channel an organization fixed", async () => {
      vi.stubGlobal("window", {
        __TAURI_INTERNALS__: {
          invoke: async (command: string) =>
            command === "cmd_enterprise_policy_status"
              ? policyStatus({ state: "managed", pinned_channel: "oss-stable" })
              : null,
        },
      });
      await boot();
      expect(get(enterprisePolicyStore).status?.pinned_channel).toBe("oss-stable");
      expect(setChannelMock).not.toHaveBeenCalled();
      expect(betasOn()).toBe(false);
    });

    it("never overrides a stable channel on an install that had no betas chosen", async () => {
      interfaceStore.setIncludeBetaUpdates(false);
      await boot();
      interfaceStore.setIncludeBetaUpdates(true);
      await boot();
      expect(setChannelMock).not.toHaveBeenCalled();
      expect(betasOn()).toBe(false);
    });
  });
});
