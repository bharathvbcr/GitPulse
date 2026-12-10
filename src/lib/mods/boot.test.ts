import { beforeEach, describe, expect, it, vi } from "vitest";

const refresh = vi.fn(() => Promise.resolve());
const followFeatures = vi.fn(() => () => undefined);
const setSafeMode = vi.fn();
const handleChangedEvent = vi.fn();
const listen = vi.fn();

vi.mock("@tauri-apps/api/event", () => ({ listen: (...args: unknown[]) => listen(...args) }));
vi.mock("./modStore", () => ({
  modStore: {
    refresh: () => refresh(),
    followFeatures: () => followFeatures(),
    setSafeMode: (...args: unknown[]) => setSafeMode(...args),
    handleChangedEvent: (...args: unknown[]) => handleChangedEvent(...args),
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
    setSafeMode.mockReset();
    handleChangedEvent.mockReset();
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

  it("forwards waylode:mods-changed revision payloads to modStore.handleChangedEvent", async () => {
    let handler: ((event: { payload: { revision: number } | null }) => void) | undefined;
    listen.mockImplementation(async (_name: string, cb: typeof handler) => {
      handler = cb;
      return () => undefined;
    });
    const report = vi.fn();
    const track = vi.fn();
    startMods(track, report);
    await vi.waitFor(() => expect(handler).toBeDefined());
    handler?.({ payload: { revision: 7 } });
    expect(handleChangedEvent).toHaveBeenCalledWith({ revision: 7 });
    // Should not bypass handleChangedEvent with an extra refresh.
    expect(refresh).toHaveBeenCalledTimes(1);
  });
});
