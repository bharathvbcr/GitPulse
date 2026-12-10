import { get } from "svelte/store";
import { beforeEach, describe, expect, it, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({
  invoke: vi.fn(),
}));

vi.mock("../ipc/invoke", () => ({ invoke }));

import {
  loadTurnCheckpointSettings,
  resetTurnCheckpointSettingsStore,
  setTurnCheckpointEnabled,
  turnCheckpointSettingsStore,
} from "./turnCheckpointSettingsStore";

describe("turnCheckpointSettingsStore", () => {
  beforeEach(() => {
    invoke.mockReset();
    resetTurnCheckpointSettingsStore();
  });

  it("loads the stored setting (off by default) via cmd_turn_checkpoint_settings", async () => {
    invoke.mockResolvedValueOnce({ enabled: false });
    const result = await loadTurnCheckpointSettings();
    expect(result).toEqual({ enabled: false });
    expect(invoke).toHaveBeenCalledWith("cmd_turn_checkpoint_settings");
    expect(get(turnCheckpointSettingsStore)).toEqual({
      enabled: false,
      loaded: true,
      loading: false,
      saving: false,
      error: null,
    });
  });

  it("persists toggles via cmd_turn_checkpoint_settings_save and updates state", async () => {
    invoke.mockResolvedValueOnce({ enabled: true });
    const saved = await setTurnCheckpointEnabled(true);
    expect(saved).toEqual({ enabled: true });
    expect(invoke).toHaveBeenCalledWith("cmd_turn_checkpoint_settings_save", {
      settings: { enabled: true },
    });
    expect(get(turnCheckpointSettingsStore)).toEqual({
      enabled: true,
      loaded: true,
      loading: false,
      saving: false,
      error: null,
    });
  });

  it("records errors without flipping enabled when save fails", async () => {
    invoke.mockRejectedValueOnce(new Error("permission denied"));
    await expect(setTurnCheckpointEnabled(true)).rejects.toThrow("permission denied");
    const state = get(turnCheckpointSettingsStore);
    expect(state.enabled).toBe(false);
    expect(state.saving).toBe(false);
    expect(state.error).toContain("permission denied");
  });
});
