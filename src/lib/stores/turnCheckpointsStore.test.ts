import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";

const invoke = vi.fn();
vi.mock("../ipc/invoke", () => ({ invoke: (...args: unknown[]) => invoke(...args) }));
vi.mock("../platform", () => ({ isTauri: () => true }));

const {
  loadTurnCheckpointSettings,
  resetTurnCheckpointsStoreForTests,
  setTurnCheckpointsEnabled,
  turnCheckpointsStore,
} = await import("./turnCheckpointsStore");

beforeEach(() => {
  invoke.mockReset();
  resetTurnCheckpointsStoreForTests();
});

describe("turnCheckpointsStore", () => {
  it("defaults to disabled before loading and adopts backend state on load", async () => {
    expect(get(turnCheckpointsStore)).toEqual({ enabled: false, loaded: false });

    invoke.mockResolvedValueOnce({ enabled: true });
    const state = await loadTurnCheckpointSettings();
    expect(state).toEqual({ enabled: true, loaded: true });
    expect(get(turnCheckpointsStore)).toEqual({ enabled: true, loaded: true });
    expect(invoke).toHaveBeenCalledWith("cmd_turn_checkpoint_settings");
  });

  it("persists toggles and notifies all subscribers immediately", async () => {
    const seenA: boolean[] = [];
    const seenB: boolean[] = [];
    const unsubA = turnCheckpointsStore.subscribe((v) => seenA.push(v.enabled));
    const unsubB = turnCheckpointsStore.subscribe((v) => seenB.push(v.enabled));

    invoke.mockResolvedValueOnce({ enabled: true });
    await setTurnCheckpointsEnabled(true);
    expect(invoke).toHaveBeenCalledWith("cmd_turn_checkpoint_settings_save", {
      settings: { enabled: true },
    });
    expect(seenA).toEqual([false, true]);
    expect(seenB).toEqual([false, true]);

    invoke.mockResolvedValueOnce({ enabled: false });
    await setTurnCheckpointsEnabled(false);
    expect(seenA).toEqual([false, true, false]);
    expect(seenB).toEqual([false, true, false]);

    unsubA();
    unsubB();
  });

  it("preserves prior state when saving fails", async () => {
    invoke.mockResolvedValueOnce({ enabled: false });
    await loadTurnCheckpointSettings();

    invoke.mockRejectedValueOnce(new Error("disk full"));
    await expect(setTurnCheckpointsEnabled(true)).rejects.toThrow("disk full");
    expect(get(turnCheckpointsStore)).toEqual({ enabled: false, loaded: true });
  });
});
