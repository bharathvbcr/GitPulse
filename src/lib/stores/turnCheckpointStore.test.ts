import { get } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";

const { invoke, isTauriMock } = vi.hoisted(() => ({
  invoke: vi.fn(),
  isTauriMock: vi.fn(() => true),
}));

vi.mock("../ipc/invoke", () => ({ invoke }));
vi.mock("../platform", () => ({ isTauri: isTauriMock }));

import {
  loadTurnCheckpointSettings,
  resetTurnCheckpointStoreForTests,
  saveTurnCheckpointEnabled,
  turnCheckpointStore,
} from "./turnCheckpointStore";

describe("turnCheckpointStore", () => {
  beforeEach(() => {
    invoke.mockReset();
    isTauriMock.mockReturnValue(true);
    resetTurnCheckpointStoreForTests();
  });

  it("loads settings once from Tauri IPC and shares state across subscribers", async () => {
    invoke.mockResolvedValueOnce({ enabled: true });

    const seen: boolean[] = [];
    const unsubscribe = turnCheckpointStore.subscribe((state) => seen.push(state.enabled));

    const [first, second] = await Promise.all([
      loadTurnCheckpointSettings(),
      loadTurnCheckpointSettings(),
    ]);

    expect(first).toEqual({ enabled: true });
    expect(second).toEqual({ enabled: true });
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith("cmd_turn_checkpoint_settings");
    expect(get(turnCheckpointStore)).toEqual({ enabled: true, loaded: true, loading: false });
    expect(seen[0]).toBe(false);
    expect(seen.at(-1)).toBe(true);

    // Subsequent call without force uses cached value.
    await loadTurnCheckpointSettings();
    expect(invoke).toHaveBeenCalledTimes(1);

    unsubscribe();
  });

  it("persists toggles to tools.json and reflects immediately in all subscribers", async () => {
    invoke.mockResolvedValueOnce({ enabled: true });

    const saved = await saveTurnCheckpointEnabled(true);
    expect(saved).toEqual({ enabled: true });
    expect(invoke).toHaveBeenCalledWith("cmd_turn_checkpoint_settings_save", {
      settings: { enabled: true },
    });
    expect(get(turnCheckpointStore).enabled).toBe(true);

    invoke.mockResolvedValueOnce({ enabled: false });
    const disabled = await saveTurnCheckpointEnabled(false);
    expect(disabled).toEqual({ enabled: false });
    expect(get(turnCheckpointStore).enabled).toBe(false);
  });

  it("clears loading flag and rethrows when loading fails", async () => {
    invoke.mockRejectedValueOnce(new Error("read failed"));

    await expect(loadTurnCheckpointSettings()).rejects.toThrow("read failed");
    expect(get(turnCheckpointStore)).toEqual({ enabled: false, loaded: false, loading: false });
  });

  it("updates local store state cleanly outside Tauri", async () => {
    isTauriMock.mockReturnValue(false);

    expect(await loadTurnCheckpointSettings()).toEqual({ enabled: false });
    expect(await saveTurnCheckpointEnabled(true)).toEqual({ enabled: true });
    expect(invoke).not.toHaveBeenCalled();
    expect(get(turnCheckpointStore).enabled).toBe(true);
  });
});
