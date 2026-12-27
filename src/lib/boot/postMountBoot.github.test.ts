// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/** The alert scan, the periodic recheck and the teardown that post-mount boot wires up. */

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { GithubNotifyDeps } from "../health/githubAlerts";
import type { UpdaterStatusEvent } from "../updates/updaterClient";

const mocks = vi.hoisted(() => ({
  scans: [] as unknown[],
  tick: undefined as undefined | (() => void),
  stopTimer: vi.fn(),
  stopWindowState: vi.fn(),
  stopIdle: vi.fn(),
  setActiveTab: vi.fn(),
  watching: false,
  open: (_path: string | null) => {},
  status: undefined as undefined | ((event: UpdaterStatusEvent) => void),
}));

vi.mock("../desktop/openExternal", () => ({ openExternal: vi.fn(async () => {}) }));
vi.mock("../desktop/windowState", () => ({
  installWindowStatePersistence: vi.fn(async () => mocks.stopWindowState),
}));
vi.mock("../runtime/idleShedderWiring", () => ({
  startIdleShedder: vi.fn(),
  stopIdleShedder: mocks.stopIdle,
}));
vi.mock("../stores/resourceBudgetWiring", () => ({ startResourceBudgets: vi.fn() }));
vi.mock("../runtime/adaptiveTimer", () => ({
  createAdaptiveTimer: vi.fn((tick: () => void) => {
    mocks.tick = tick;
    return mocks.stopTimer;
  }),
}));
vi.mock("../stores/repoStore", async () => {
  const { writable } = await import("svelte/store");
  const repo = writable<{ currentPath: string | null }>({ currentPath: null }, () => {
    mocks.watching = true;
    return () => (mocks.watching = false);
  });
  mocks.open = (currentPath) => repo.set({ currentPath });
  return { repoStore: { setActiveTab: mocks.setActiveTab, subscribe: repo.subscribe } };
});
vi.mock("../health/githubAlerts", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../health/githubAlerts")>()),
  maybeNotifyGithubAlerts: vi.fn(async (deps: unknown) => {
    mocks.scans.push(deps);
    return "clean";
  }),
}));
vi.mock("../updates/updateCheck", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../updates/updateCheck")>()),
  checkForAppUpdate: vi.fn(),
}));
vi.mock("../updates/updaterClient", async (importOriginal) => ({
  ...(await importOriginal<typeof import("../updates/updaterClient")>()),
  getUpdaterChannelStatus: vi.fn(),
  onUpdaterStatusChanged: vi.fn(async (handler: (event: UpdaterStatusEvent) => void) => {
    mocks.status = handler;
    return () => {};
  }),
}));

const { checkForAppUpdate, UPDATE_RECHECK_MS } = await import("../updates/updateCheck");
const { getUpdaterChannelStatus } = await import("../updates/updaterClient");
const { interfaceStore } = await import("../stores/interfaceStore");
const { featureStore } = await import("../features/featureStore");
const { toastStore } = await import("../stores/toastStore");
const { diagnostics } = await import("../diagnostics/diagnostics");
const { installWindowStatePersistence } = await import("../desktop/windowState");
const { startPostMountBoot } = await import("./postMountBoot");

const checkMock = vi.mocked(checkForAppUpdate);
const statusMock = vi.mocked(getUpdaterChannelStatus);
const flush = () => new Promise<void>((resolve) => setTimeout(resolve, 0));
const scans = () => mocks.scans as GithubNotifyDeps[];

const update = (over: Record<string, unknown> = {}) => ({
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
  checksumsUrl: "https://example.test/releases/download/v1.1.0/SHA256SUMS.txt",
  ...over,
});

let disposers: Array<() => void> = [];
let disposed = false;
const start = () =>
  startPostMountBoot({
    track: (fn) => disposers.push(fn),
    isDisposed: () => disposed,
    hasOpenModal: () => false,
    onFlushBeforeHibernate: () => {},
  });
const teardown = () => {
  disposed = true;
  for (const fn of disposers.splice(0)) fn();
};

beforeEach(() => {
  disposed = false;
  mocks.scans.length = 0;
  vi.clearAllMocks();
  mocks.open(null);
  interfaceStore.reset();
  interfaceStore.setCheckForUpdates(false);
  featureStore.hydrate({ disabled: [] } as never);
});

afterEach(() => {
  teardown();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("GitHub alert scan", () => {
  it("scans each newly opened repository once, with the preference on", () => {
    start();
    expect(scans()).toEqual([]);
    mocks.open("/repo/a");
    mocks.open("/repo/a");
    mocks.open("/repo/b");
    expect(scans().map((d) => [d.repoPath, d.enabled])).toEqual([["/repo/a", true], ["/repo/b", true]]);
  });

  it("is disabled when Insights health is switched off, or the preference is", () => {
    featureStore.hydrate({ disabled: ["section:insights:health"] } as never);
    start();
    mocks.open("/repo/a");
    featureStore.hydrate({ disabled: [] } as never);
    interfaceStore.setAutoScanGithubAlerts(false);
    mocks.open("/repo/b");
    expect(scans()[0]!.enabled).toBe(false);
    expect(scans().at(-1)).toMatchObject({ repoPath: "/repo/b", enabled: false });
  });

  it("warns with a way into Health, and logs a scan that failed", () => {
    const warning = vi.spyOn(toastStore, "warning").mockImplementation(() => "" as never);
    const warn = vi.spyOn(diagnostics, "warn").mockImplementation(() => {});
    start();
    mocks.open("/repo/a");
    const [deps] = scans();
    deps!.notify({} as never, "2 critical alerts");
    const [message, action] = warning.mock.calls[0]!;
    expect(message).toBe("2 critical alerts");
    action!.onClick();
    expect(mocks.setActiveTab).toHaveBeenCalledExactlyOnceWith("insights", "health");
    deps!.onError("gh refused");
    expect(warn).toHaveBeenCalledWith("github-alerts:check", "gh refused");
  });
});

describe("update check", () => {
  it("contacts the release server only with the preference on", async () => {
    checkMock.mockResolvedValue(update({ updateAvailable: false }) as never);
    start();
    await flush();
    mocks.tick?.();
    await flush();
    expect(checkMock).not.toHaveBeenCalled();
    teardown();

    // The control: the same boot does ask once the person has said yes.
    disposed = false;
    interfaceStore.setCheckForUpdates(true);
    start();
    await flush();
    expect(checkMock).toHaveBeenCalled();
  });
});

describe("teardown", () => {
  it("stops the idle shedder, window persistence, the timer and the repository watch", async () => {
    start();
    await flush();
    expect(mocks.watching).toBe(true);
    expect(mocks.stopIdle).not.toHaveBeenCalled();
    teardown();
    expect(mocks.stopIdle).toHaveBeenCalledTimes(1);
    expect(mocks.stopWindowState).toHaveBeenCalledTimes(1);
    expect(mocks.stopTimer).toHaveBeenCalledTimes(1);
    expect(mocks.watching).toBe(false);
  });
});

describe("release checks", () => {
  it("asks again only once the recheck period has passed", async () => {
    let now = 1_000_000_000_000;
    vi.spyOn(Date, "now").mockImplementation(() => now);
    checkMock.mockResolvedValue(update({ updateAvailable: false }));
    interfaceStore.setCheckForUpdates(true);
    interfaceStore.markUpdateChecked(0);
    start();
    await flush();
    expect(checkMock).toHaveBeenCalledTimes(1);
    interfaceStore.markUpdateChecked(0);
    mocks.tick!();
    await flush();
    expect(checkMock).toHaveBeenCalledTimes(1);
    interfaceStore.markUpdateChecked(0);
    now += UPDATE_RECHECK_MS;
    mocks.tick!();
    await flush();
    expect(checkMock).toHaveBeenCalledTimes(2);
  });

  it("logs a check that could not run", async () => {
    const warn = vi.spyOn(diagnostics, "warn").mockImplementation(() => {});
    checkMock.mockResolvedValue(update({ checked: false, updateAvailable: false, error: "offline" }));
    interfaceStore.setCheckForUpdates(true);
    interfaceStore.markUpdateChecked(0);
    start();
    await flush();
    expect(warn).toHaveBeenCalledWith("update:check", expect.stringContaining("offline"));
  });

  it("leads to the release page when the channel status cannot be read", async () => {
    const action = vi.spyOn(toastStore, "action").mockImplementation(() => "" as never);
    checkMock.mockResolvedValue(update());
    statusMock.mockRejectedValue(new Error("no status"));
    interfaceStore.setCheckForUpdates(true);
    interfaceStore.markUpdateChecked(0);
    start();
    await flush();
    expect(action.mock.calls.map((call) => call[1])).toEqual(["View release"]);
  });
});

describe("a staged update", () => {
  const staged = {
    phase: "staged",
    stagedVersion: "1.1.0",
    readyToRestart: true,
  } as unknown as UpdaterStatusEvent;

  it("offers Updates settings where this install can apply it", async () => {
    const action = vi.spyOn(toastStore, "action").mockImplementation(() => "" as never);
    const dispatched: CustomEvent[] = [];
    vi.stubGlobal("window", { dispatchEvent: (event: CustomEvent) => dispatched.push(event) });
    statusMock.mockResolvedValue({ install_kind: "linux_headless_suite", self_swap_supported: true } as never);
    start();
    mocks.status!(staged);
    await flush();
    (action.mock.calls[0]![2] as () => void)();
    expect(dispatched.map((e) => [e.type, e.detail])).toEqual([["waylode:open-settings", { section: "updates" }]]);
  });

  it("says nothing when the channel status cannot be read", async () => {
    const action = vi.spyOn(toastStore, "action").mockImplementation(() => "" as never);
    statusMock.mockRejectedValue(new Error("no status"));
    start();
    mocks.status!(staged);
    await flush();
    expect(action).not.toHaveBeenCalled();
  });
});

describe("window geometry", () => {
  it("logs a refusal to remember it, and boot carries on", async () => {
    const warn = vi.spyOn(diagnostics, "warn").mockImplementation(() => {});
    const error = new Error("no monitors");
    vi.mocked(installWindowStatePersistence).mockRejectedValueOnce(error);
    start();
    await flush();
    expect(warn).toHaveBeenCalledWith("boot:window-state", error);
    mocks.open("/repo/z");
    expect(scans().at(-1)!.repoPath).toBe("/repo/z");
  });
});
