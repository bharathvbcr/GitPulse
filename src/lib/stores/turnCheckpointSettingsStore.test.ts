import { beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";

const { invoke } = vi.hoisted(() => ({
  invoke: vi.fn(),
}));

vi.mock("../ipc/invoke", () => ({ invoke }));

import {
  loadTurnCheckpointSettings,
  resetTurnCheckpointSettingsStore,
  setTurnCheckpointCaptureEnabled,
  turnCheckpointSettingsStore,
} from "./turnCheckpointSettingsStore";

describe("turnCheckpointSettingsStore", () => {
  beforeEach(() => {
    invoke.mockReset();
    resetTurnCheckpointSettingsStore();
  });

  it("loads settings once and exposes enabled and captureSupported flags", async () => {
    invoke.mockResolvedValueOnce({ enabled: false, capture_supported: true });

    const view = await loadTurnCheckpointSettings();
    expect(view).toEqual({ enabled: false, capture_supported: true });
    expect(get(turnCheckpointSettingsStore)).toEqual({
      loaded: true,
      loading: false,
      saving: false,
      enabled: false,
      captureSupported: true,
      error: null,
    });

    // Cached load does not re-invoke without force.
    await loadTurnCheckpointSettings();
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith("cmd_turn_checkpoint_settings");
  });

  it("persists toggle changes and keeps subscribers synchronized", async () => {
    invoke.mockResolvedValueOnce({ enabled: false, capture_supported: true });
    await loadTurnCheckpointSettings();

    invoke.mockResolvedValueOnce({ enabled: true, capture_supported: true });
    const saved = await setTurnCheckpointCaptureEnabled(true);
    expect(saved).toEqual({ enabled: true, capture_supported: true });
    expect(invoke).toHaveBeenLastCalledWith("cmd_turn_checkpoint_settings_save", {
      settings: { enabled: true },
    });
    expect(get(turnCheckpointSettingsStore).enabled).toBe(true);
    expect(get(turnCheckpointSettingsStore).saving).toBe(false);
  });

  it("records errors without flipping enabled when save fails", async () => {
    invoke.mockResolvedValueOnce({ enabled: false, capture_supported: true });
    await loadTurnCheckpointSettings();

    invoke.mockRejectedValueOnce(new Error("tools.json is read-only"));
    await expect(setTurnCheckpointCaptureEnabled(true)).rejects.toThrow("tools.json is read-only");
    const state = get(turnCheckpointSettingsStore);
    expect(state.enabled).toBe(false);
    expect(state.saving).toBe(false);
    expect(state.error).toContain("tools.json is read-only");
  });

  it("preserves non-macOS capture_supported=false from backend", async () => {
    invoke.mockResolvedValueOnce({ enabled: false, capture_supported: false });
    await loadTurnCheckpointSettings();
    const state = get(turnCheckpointSettingsStore);
    expect(state.loaded).toBe(true);
    expect(state.captureSupported).toBe(false);
    expect(state.enabled).toBe(false);
  });
});
