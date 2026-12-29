// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";

vi.mock("../ipc/invoke", () => ({ invoke: vi.fn() }));
vi.mock("../updates/updateCheck", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../updates/updateCheck")>()),
  checkForAppUpdate: vi.fn(),
}));
vi.mock("./openExternal", () => ({ openExternal: vi.fn(async () => {}) }));

const { invoke } = await import("../ipc/invoke");
const { checkForAppUpdate } = await import("../updates/updateCheck");
const { openExternal } = await import("./openExternal");
const { toastStore } = await import("../stores/toastStore");
const { interfaceStore } = await import("../stores/interfaceStore");
const { menuActivity } = await import("./menuStateStore");
const { checkUpdatesFromMenu, defaultMenuCommandDeps } = await import("./menuCommands");

const invokeMock = vi.mocked(invoke);
const checkMock = vi.mocked(checkForAppUpdate);
const openMock = vi.mocked(openExternal);

beforeEach(() => {
  invokeMock.mockReset();
  checkMock.mockReset();
  openMock.mockClear();
  menuActivity.set({});
});

afterEach(() => vi.restoreAllMocks());

describe("the real dependencies behind the native menu", () => {
  it("reads repository state and menu enablement from the stores", () => {
    const deps = defaultMenuCommandDeps();
    expect(deps.state()).toHaveProperty("openTabs");
    // No repository is open in a bare test run, so nothing in the menu is live.
    expect(deps.enabled("fetch")).toBe(false);
    expect(deps.ready("fetch")).toBe(false);
  });

  it("resolves HEAD through the backend and passes any other ref through untouched", async () => {
    const deps = defaultMenuCommandDeps();
    invokeMock.mockResolvedValue("a".repeat(40));
    await expect(deps.commitId("/r", "HEAD")).resolves.toBe("a".repeat(40));
    expect(invokeMock).toHaveBeenCalledWith("cmd_get_head_id", { repoPath: "/r" });
    await expect(deps.commitId("/r", "b".repeat(40))).resolves.toBe("b".repeat(40));
    expect(invokeMock).toHaveBeenCalledTimes(1);
  });

  it("raises toasts for errors and successes", () => {
    const deps = defaultMenuCommandDeps();
    const error = vi.spyOn(toastStore, "error").mockImplementation(() => "" as never);
    const success = vi.spyOn(toastStore, "success").mockImplementation(() => "" as never);
    deps.error("boom");
    deps.success("done");
    expect(error).toHaveBeenCalledWith("boom");
    expect(success).toHaveBeenCalledWith("done");
  });

  it("records which command a repository is running, and clears it when it ends", () => {
    const deps = defaultMenuCommandDeps();
    deps.activity("/r", "fetch");
    deps.activity("/other", "pull");
    expect(get(menuActivity)).toEqual({ "/r": ["fetch"], "/other": ["pull"] });
    deps.activity("/r", null);
    expect(get(menuActivity)).toEqual({ "/other": ["pull"] });
  });

  it("sends Quick Commit through the real prompt flow, which refuses with no repository open", async () => {
    const deps = defaultMenuCommandDeps();
    await expect(deps.quickCommit()).resolves.toMatchObject({ ok: false });
  });
});

describe("Check for Updates from the menu", () => {
  const result = (over: Partial<Awaited<ReturnType<typeof checkForAppUpdate>>> = {}) => ({
    currentVersion: "1.0.0",
    latestVersion: "1.1.0",
    updateAvailable: true,
    releaseUrl: "https://example.test/releases/tag/v1.1.0",
    checked: true,
    error: null,
    channel: "stable",
    arch: "aarch64",
    installMethod: "macos_app",
    recommendedAsset: "Waylode_1.1.0_universal.dmg",
    checksumsUrl: "https://example.test/releases/download/v1.1.0/Waylode_1.1.0_SHA256SUMS.txt",
    ...over,
  });

  it("reports a check that could not run as an error with a Releases page action", async () => {
    const error = vi.spyOn(toastStore, "error").mockImplementation(() => "" as never);
    const success = vi.spyOn(toastStore, "success").mockImplementation(() => "" as never);
    checkMock.mockResolvedValue(
      result({
        checked: false,
        updateAvailable: false,
        releaseUrl: "https://example.test/releases",
        error: "offline",
      }),
    );
    await checkUpdatesFromMenu();
    expect(checkMock).toHaveBeenCalledWith({ manual: true });
    expect(error).toHaveBeenCalledTimes(1);
    const [, action] = error.mock.calls[0]!;
    expect(action?.label).toBe("Releases page");
    action?.onClick();
    expect(openMock).toHaveBeenCalledWith("https://example.test/releases");
    expect(success).not.toHaveBeenCalled();
  });

  it("omits the Releases page action when a failed check carries no releaseUrl", async () => {
    const error = vi.spyOn(toastStore, "error").mockImplementation(() => "" as never);
    checkMock.mockResolvedValue(
      result({ checked: false, updateAvailable: false, releaseUrl: "", error: "offline" }),
    );
    await checkUpdatesFromMenu();
    expect(error).toHaveBeenCalledWith(expect.stringContaining("offline"));
  });

  it("offers the release, records lastUpdateCheckAt, and dismisses only after View release succeeds", async () => {
    const action = vi.spyOn(toastStore, "action").mockImplementation(() => "" as never);
    const dismiss = vi.spyOn(interfaceStore, "dismissUpdateVersion");
    const markChecked = vi.spyOn(interfaceStore, "markUpdateChecked");
    checkMock.mockResolvedValue(result());
    await checkUpdatesFromMenu();
    expect(markChecked).toHaveBeenCalledTimes(1);
    expect(dismiss).not.toHaveBeenCalled();
    expect(action).toHaveBeenCalledTimes(1);
    const [, label, onClick, duration] = action.mock.calls[0]!;
    expect(label).toBe("View release");
    expect(duration).toBe(12000);
    await (onClick as () => Promise<void | boolean>)();
    expect(openMock).toHaveBeenCalledWith("https://example.test/releases/tag/v1.1.0");
    expect(dismiss).toHaveBeenCalledWith("1.1.0");
  });

  it("surfaces a failure to open the release page, keeps the toast open, and does not dismiss", async () => {
    const action = vi.spyOn(toastStore, "action").mockImplementation(() => "" as never);
    const error = vi.spyOn(toastStore, "error").mockImplementation(() => "" as never);
    const dismiss = vi.spyOn(interfaceStore, "dismissUpdateVersion");
    openMock.mockRejectedValueOnce(new Error("no browser"));
    checkMock.mockResolvedValue(result());
    await checkUpdatesFromMenu();
    const outcome = await (action.mock.calls[0]![2] as () => Promise<void | boolean>)();
    expect(outcome).toBe(false);
    expect(error).toHaveBeenCalledTimes(1);
    expect(dismiss).not.toHaveBeenCalled();
  });

  it("skips markUpdateChecked when the release channel changes mid-flight", async () => {
    const markChecked = vi.spyOn(interfaceStore, "markUpdateChecked");
    const success = vi.spyOn(toastStore, "success").mockImplementation(() => "" as never);
    interfaceStore.setIncludeBetaUpdates(false);
    checkMock.mockImplementationOnce(async () => {
      interfaceStore.setIncludeBetaUpdates(true);
      return result({ updateAvailable: false, latestVersion: "1.0.0" });
    });
    try {
      await checkUpdatesFromMenu();
      expect(markChecked).not.toHaveBeenCalled();
      expect(success).toHaveBeenCalledTimes(1);
    } finally {
      interfaceStore.setIncludeBetaUpdates(false);
    }
  });

  it("skips markUpdateChecked when canonical updaterChannelStatus changes mid-flight", async () => {
    const { updaterChannelStatus } = await import("../updates/updaterClient");
    const markChecked = vi.spyOn(interfaceStore, "markUpdateChecked");
    const success = vi.spyOn(toastStore, "success").mockImplementation(() => "" as never);
    updaterChannelStatus.set({
      current_version: "1.0.0",
      channel: "oss-stable",
      track: "oss",
      config_path: "/tmp/channel.json",
      ptyd_preserves_terminals: true,
      install_kind: "linux_headless_suite",
      self_swap_supported: true,
      rollback_available: false,
    });
    checkMock.mockImplementationOnce(async () => {
      updaterChannelStatus.set({
        current_version: "1.0.0",
        channel: "oss-beta",
        track: "oss",
        config_path: "/tmp/channel.json",
        ptyd_preserves_terminals: true,
        install_kind: "linux_headless_suite",
        self_swap_supported: true,
        rollback_available: false,
      });
      return result({ updateAvailable: false, latestVersion: "1.0.0" });
    });
    try {
      await checkUpdatesFromMenu();
      expect(markChecked).not.toHaveBeenCalled();
      expect(success).toHaveBeenCalledTimes(1);
    } finally {
      updaterChannelStatus.set(null);
    }
  });

  it("says plainly when the build is current", async () => {
    const success = vi.spyOn(toastStore, "success").mockImplementation(() => "" as never);
    checkMock.mockResolvedValue(result({ updateAvailable: false, latestVersion: "1.0.0" }));
    await checkUpdatesFromMenu();
    expect(success).toHaveBeenCalledTimes(1);
  });

  it("opens Settings Updates directly for the headless Linux suite, the one install updated in place", async () => {
    const action = vi.spyOn(toastStore, "action").mockImplementation(() => "" as never);
    const dispatchSpy = vi.fn();
    vi.stubGlobal("window", { dispatchEvent: dispatchSpy });
    invokeMock.mockResolvedValueOnce({
      current_version: "1.0.0",
      channel: "oss-stable",
      track: "oss",
      config_path: "/tmp/channel.json",
      ptyd_preserves_terminals: true,
      install_kind: "linux_headless_suite",
      self_swap_supported: true,
    });
    checkMock.mockResolvedValue(result());

    try {
      await checkUpdatesFromMenu();

      expect(invokeMock).toHaveBeenCalledWith("cmd_updater_channel_status");
      expect(action).toHaveBeenCalledTimes(1);
      const [, label, onClick] = action.mock.calls[0]!;
      expect(label).toBe("Open Updates");
      (onClick as () => void)();
      expect(dispatchSpy).toHaveBeenCalledWith(
        expect.objectContaining({
          type: "waylode:open-settings",
          detail: { section: "updates" },
        }),
      );
      expect(openMock).not.toHaveBeenCalled();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it.each([
    ["mac_os_app_bundle", false],
    ["mac_os_app_bundle", true],
    ["windows_nsis", false],
    ["linux_app_image", false],
    ["package_managed_deb", false],
    ["package_managed_rpm", false],
  ])("leads to the release page for %s (self_swap_supported %s)", async (install_kind, self_swap_supported) => {
    const action = vi.spyOn(toastStore, "action").mockImplementation(() => "" as never);
    invokeMock.mockResolvedValueOnce({
      current_version: "1.0.0",
      channel: "oss-stable",
      track: "oss",
      config_path: "/tmp/channel.json",
      ptyd_preserves_terminals: true,
      install_kind,
      self_swap_supported,
    });
    checkMock.mockResolvedValue(result());

    await checkUpdatesFromMenu();

    expect(action).toHaveBeenCalledTimes(1);
    const [, label] = action.mock.calls[0]!;
    expect(label).toBe("View release");
  });
});

describe("Check for Updates when a follow-up fails", () => {
  const found = {
    currentVersion: "1.0.0",
    latestVersion: "1.1.0",
    updateAvailable: true,
    releaseUrl: "https://example.test/releases",
    checked: true,
    error: null,
    channel: "stable",
    arch: "aarch64",
    installMethod: "macos_app",
    recommendedAsset: "",
    checksumsUrl: "",
  };

  it("reports a Releases page that will not open", async () => {
    const error = vi.spyOn(toastStore, "error").mockImplementation(() => "" as never);
    checkMock.mockResolvedValue({ ...found, checked: false, updateAvailable: false, error: "offline" });
    openMock.mockRejectedValueOnce(new Error("no browser"));
    await checkUpdatesFromMenu();
    error.mock.calls[0]![1]!.onClick();
    await vi.waitFor(() => expect(error).toHaveBeenLastCalledWith("no browser"));
  });

  it("still offers the release when the channel status cannot be read", async () => {
    const action = vi.spyOn(toastStore, "action").mockImplementation(() => "" as never);
    invokeMock.mockRejectedValue(new Error("no status"));
    checkMock.mockResolvedValue(found);
    await checkUpdatesFromMenu();
    expect(action.mock.calls.map((call) => call[1])).toEqual(["View release"]);
  });
});
