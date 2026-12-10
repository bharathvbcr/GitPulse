import { beforeEach, describe, expect, it, vi } from "vitest";

const refresh = vi.fn(() => Promise.resolve());
const applyDelta = vi.fn((_delta?: unknown) => Promise.resolve());
const followFeatures = vi.fn(() => () => undefined);
const setSafeMode = vi.fn();
const listen = vi.fn();

vi.mock("@tauri-apps/api/event", () => ({ listen: (...args: unknown[]) => listen(...args) }));
vi.mock("./modStore", () => ({
  isModsDeltaEvent: (p: unknown) =>
    Boolean(
      p &&
        typeof p === "object" &&
        typeof (p as Record<string, unknown>).sequence === "number" &&
        Array.isArray((p as Record<string, unknown>).added) &&
        Array.isArray((p as Record<string, unknown>).updated) &&
        Array.isArray((p as Record<string, unknown>).removed),
    ),
  modStore: {
    refresh: () => refresh(),
    applyDelta: (delta: unknown) => applyDelta(delta),
    followFeatures: () => followFeatures(),
    setSafeMode: (...args: unknown[]) => setSafeMode(...args),
  },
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
    applyDelta.mockClear();
    setSafeMode.mockReset();
    listen.mockReset();
  });

  it("applies typed delta payloads without triggering a full refresh", async () => {
    let handler: ((event: { payload: unknown }) => void) | null = null;
    listen.mockImplementation(async (_name: string, cb: (event: { payload: unknown }) => void) => {
      handler = cb;
      return vi.fn();
    });
    startMods(vi.fn(), vi.fn());
    await vi.waitFor(() => expect(handler).not.toBeNull());
    refresh.mockClear();

    const delta = { sequence: 1, added: [], updated: [], removed: ["old-mod"], safeModeChanged: null };
    handler!({ payload: delta });
    expect(applyDelta).toHaveBeenCalledWith(delta);
    expect(refresh).not.toHaveBeenCalled();

    // Non-delta payload falls back to full refresh.
    handler!({ payload: null });
    expect(refresh).toHaveBeenCalledTimes(1);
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
