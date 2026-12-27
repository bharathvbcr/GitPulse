// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";

const refresh = vi.fn(() => Promise.resolve());
const followFeatures = vi.fn(() => () => undefined);
const setSafeMode = vi.fn();
const listen = vi.fn();
const startExtensions = vi.fn();
const refreshExtensions = vi.fn();
let modsChanged: (mods: { safeMode: boolean }) => void = () => {};

vi.mock("@tauri-apps/api/event", () => ({ listen: (...args: unknown[]) => listen(...args) }));
vi.mock("./modStore", () => ({
  modStore: {
    refresh: () => refresh(),
    followFeatures: () => followFeatures(),
    setSafeMode: (...args: unknown[]) => setSafeMode(...args),
    subscribe: (run: typeof modsChanged) => {
      modsChanged = run;
      run({ safeMode: false });
      return () => undefined;
    },
  },
}));

// Its own behaviour is tested beside it (vscode/extensionStore.test.ts).
vi.mock("../vscode/extensionStore", () => ({
  extensionStore: { refresh: () => refreshExtensions() },
  startExtensions: (...args: unknown[]) => startExtensions(...args),
}));

import { enterSafeMode, startMods } from "./boot";
import { modsFailureMessage } from "./failure";

describe("modsFailureMessage", () => {
  it("says what failed and why", () => {
    expect(modsFailureMessage("start", new Error("chunk 404"))).toBe("Mods couldn't start. chunk 404");
    expect(modsFailureMessage("start", "boom")).toBe("Mods couldn't start. boom");
    expect(modsFailureMessage("start", "  ")).toBe("Mods couldn't start.");
  });
});

describe("mods boot", () => {
  beforeEach(() => {
    refresh.mockClear();
    setSafeMode.mockReset();
    listen.mockReset();
  });

  it("reports a failed listen instead of staying silent", async () => {
    listen.mockRejectedValue(new Error("no event bridge"));
    const report = vi.fn();
    const track = vi.fn();
    startMods(track, report);
    await vi.waitFor(() => expect(report).toHaveBeenCalledTimes(1));
    expect(report.mock.calls[0][0]).toContain("no event bridge");
    expect(refresh).toHaveBeenCalledTimes(1);
  });

  it("tracks the unlisten function when listening works, and reports nothing", async () => {
    const unlisten = vi.fn();
    listen.mockResolvedValue(unlisten);
    const report = vi.fn();
    const track = vi.fn();
    startMods(track, report);
    await vi.waitFor(() => expect(track).toHaveBeenCalledWith(unlisten));
    expect(report).not.toHaveBeenCalled();
  });

  it("starts the VS Code extensions with the same clean-up and report", () => {
    listen.mockResolvedValue(vi.fn());
    const report = vi.fn();
    const track = vi.fn();
    startMods(track, report);
    expect(startExtensions).toHaveBeenLastCalledWith(track, report);
  });

  it("reads the extensions again when Safe Mode changes, and not for other mod changes", () => {
    listen.mockResolvedValue(vi.fn());
    refreshExtensions.mockClear();
    startMods(vi.fn(), vi.fn());
    modsChanged({ safeMode: false });
    expect(refreshExtensions).not.toHaveBeenCalled();
    modsChanged({ safeMode: true });
    expect(refreshExtensions).toHaveBeenCalledTimes(1);
  });

  it("reports a failed Safe Mode request", async () => {
    setSafeMode.mockRejectedValue(new Error("cmd_mods_safe_mode refused"));
    const report = vi.fn();
    await enterSafeMode(report);
    expect(report).toHaveBeenCalledWith(expect.stringContaining("cmd_mods_safe_mode refused"));
  });

  it("stays quiet when Safe Mode is entered", async () => {
    setSafeMode.mockResolvedValue(undefined);
    const report = vi.fn();
    await enterSafeMode(report);
    expect(report).not.toHaveBeenCalled();
  });
});

describe("a change announced by the app", () => {
  it("re-reads the mods", async () => {
    refresh.mockClear();
    let changed: () => void = () => {};
    listen.mockImplementation(async (_event: string, handler: () => void) => {
      changed = handler;
      return () => {};
    });
    startMods(vi.fn(), vi.fn());
    expect(listen).toHaveBeenCalledWith("waylode:mods-changed", expect.any(Function));
    refresh.mockClear();
    changed();
    expect(refresh).toHaveBeenCalledTimes(1);
  });
});
