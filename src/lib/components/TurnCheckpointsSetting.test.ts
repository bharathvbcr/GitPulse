import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "svelte/server";
import { get } from "svelte/store";
import { resetHostPlatformForTests } from "../stores/platformStore";
import {
  resetTurnCheckpointSettingsStoreForTests,
  setTurnCheckpointEnabled,
  turnCheckpointSettingsStore,
} from "../diff/turnCheckpoints";
import TurnCheckpointsSetting from "./TurnCheckpointsSetting.svelte";

const { invoke } = vi.hoisted(() => ({
  invoke: vi.fn(),
}));

vi.mock("../ipc/invoke", () => ({ invoke }));

const MAC = {
  os: "macos",
  dock_hiding: true,
  browser_sessions: true,
  native_material: true,
  liquid_glass: true,
  high_refresh: true,
} as const;

describe("TurnCheckpointsSetting", () => {
  afterEach(() => {
    invoke.mockReset();
    resetHostPlatformForTests();
    resetTurnCheckpointSettingsStoreForTests();
  });

  it("renders off by default on macOS with opt-in hashing description", () => {
    resetHostPlatformForTests({ ...MAC });
    resetTurnCheckpointSettingsStoreForTests({ loaded: true, enabled: false });
    const html = render(TurnCheckpointsSetting, { props: { active: true } }).body;
    expect(html).toContain('aria-label="Turn checkpoints"');
    expect(html).toContain('aria-checked="false"');
    expect(html).toContain("Off by default");
    expect(html).toContain("Snapshotting hashes worktree files");
    expect(html).not.toContain('data-testid="turn-checkpoints-active-note"');
  });

  it("confirms macOS turn capture is active when enabled", () => {
    resetHostPlatformForTests({ ...MAC });
    resetTurnCheckpointSettingsStoreForTests({ loaded: true, enabled: true });
    const html = render(TurnCheckpointsSetting, { props: { active: true } }).body;
    expect(html).toContain('aria-checked="true"');
    expect(html).toContain('data-testid="turn-checkpoints-active-note"');
    expect(html).toContain("macOS turn capture is active.");
  });

  it("shows a macOS-only availability note and disables the toggle on non-macOS hosts", () => {
    resetHostPlatformForTests({
      os: "linux",
      dock_hiding: false,
      browser_sessions: false,
      native_material: false,
      liquid_glass: false,
      high_refresh: false,
    });
    resetTurnCheckpointSettingsStoreForTests({ loaded: true, enabled: true });
    const html = render(TurnCheckpointsSetting, { props: { active: true } }).body;
    expect(html).toContain('data-testid="turn-checkpoints-macos-note"');
    expect(html).toContain("available on macOS only");
    expect(html).toContain('aria-checked="false"');
    expect(html).toContain("disabled");
    expect(html).not.toContain("macOS turn capture is active.");
  });

  it("persists enabled state via cmd_turn_checkpoint_settings_save", async () => {
    invoke.mockResolvedValueOnce({ enabled: true });
    const saved = await setTurnCheckpointEnabled(true);
    expect(saved).toEqual({ enabled: true });
    expect(invoke).toHaveBeenCalledWith("cmd_turn_checkpoint_settings_save", {
      settings: { enabled: true },
    });
    expect(get(turnCheckpointSettingsStore).enabled).toBe(true);
  });
});
