import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";

const { invoke, isTauri } = vi.hoisted(() => ({
  invoke: vi.fn(),
  isTauri: vi.fn(() => true),
}));

vi.mock("../ipc/invoke", () => ({ invoke }));
vi.mock("../platform", () => ({ isTauri }));

import {
  DEFAULT_AGENT_SAFETY_SETTINGS,
  adoptAgentSafetySettings,
  agentSafetySnapshot,
  agentSafetyStore,
  loadAgentSafetySettings,
  resetAgentSafetyForTests,
  saveAgentSafetySettings,
} from "./agentSafetyStore";

describe("agentSafetyStore", () => {
  beforeEach(() => {
    invoke.mockReset();
    isTauri.mockReturnValue(true);
    resetAgentSafetyForTests();
  });

  afterEach(() => {
    resetAgentSafetyForTests();
  });

  it("starts at safe defaults matching tool_config.rs", () => {
    expect(get(agentSafetyStore)).toEqual({
      turn_checkpoints_enabled: false,
      shared_checkout_guard: "ask",
      mcp_awake: false,
    });
    expect(agentSafetySnapshot()).toEqual(DEFAULT_AGENT_SAFETY_SETTINGS);
  });

  it("narrows malformed or unknown payloads back to safe defaults", () => {
    expect(
      adoptAgentSafetySettings({
        turn_checkpoints_enabled: "yes",
        shared_checkout_guard: "strict",
        mcp_awake: 1,
      }),
    ).toEqual(DEFAULT_AGENT_SAFETY_SETTINGS);

    expect(adoptAgentSafetySettings(null)).toEqual(DEFAULT_AGENT_SAFETY_SETTINGS);
    expect(
      adoptAgentSafetySettings({
        turn_checkpoints_enabled: true,
        shared_checkout_guard: "enforce",
        mcp_awake: true,
      }),
    ).toEqual({
      turn_checkpoints_enabled: true,
      shared_checkout_guard: "enforce",
      mcp_awake: true,
    });
  });

  it("loads once from cmd_agent_safety_settings, caches, and supports force reload", async () => {
    invoke.mockResolvedValueOnce({
      turn_checkpoints_enabled: true,
      shared_checkout_guard: "enforce",
      mcp_awake: false,
    });

    const [first, second] = await Promise.all([
      loadAgentSafetySettings(),
      loadAgentSafetySettings(),
    ]);
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith("cmd_agent_safety_settings");
    expect(first).toEqual({
      turn_checkpoints_enabled: true,
      shared_checkout_guard: "enforce",
      mcp_awake: false,
    });
    expect(second).toEqual(first);

    // Cached read does not re-invoke
    const cached = await loadAgentSafetySettings();
    expect(cached).toEqual(first);
    expect(invoke).toHaveBeenCalledTimes(1);

    // Force reload re-invokes
    invoke.mockResolvedValueOnce({
      turn_checkpoints_enabled: false,
      shared_checkout_guard: "off",
      mcp_awake: true,
    });
    const reloaded = await loadAgentSafetySettings(true);
    expect(invoke).toHaveBeenCalledTimes(2);
    expect(reloaded).toEqual({
      turn_checkpoints_enabled: false,
      shared_checkout_guard: "off",
      mcp_awake: true,
    });
  });

  it("keeps safe defaults if cmd_agent_safety_settings fails", async () => {
    invoke.mockRejectedValueOnce(new Error("disk unavailable"));
    const result = await loadAgentSafetySettings();
    expect(result).toEqual(DEFAULT_AGENT_SAFETY_SETTINGS);
  });

  it("saves patches atomically via cmd_agent_safety_settings_save and updates subscribers", async () => {
    invoke.mockResolvedValueOnce({
      turn_checkpoints_enabled: true,
      shared_checkout_guard: "ask",
      mcp_awake: false,
    });

    const saved = await saveAgentSafetySettings({ turn_checkpoints_enabled: true });
    expect(invoke).toHaveBeenCalledWith("cmd_agent_safety_settings_save", {
      settings: {
        turn_checkpoints_enabled: true,
        shared_checkout_guard: "ask",
        mcp_awake: false,
      },
    });
    expect(saved.turn_checkpoints_enabled).toBe(true);
    expect(get(agentSafetyStore).turn_checkpoints_enabled).toBe(true);
  });

  it("works in non-Tauri browser mode without invoking IPC", async () => {
    isTauri.mockReturnValue(false);

    const loaded = await loadAgentSafetySettings();
    expect(loaded).toEqual(DEFAULT_AGENT_SAFETY_SETTINGS);

    const saved = await saveAgentSafetySettings({
      turn_checkpoints_enabled: true,
      shared_checkout_guard: "enforce",
    });
    expect(saved).toEqual({
      turn_checkpoints_enabled: true,
      shared_checkout_guard: "enforce",
      mcp_awake: false,
    });
    expect(invoke).not.toHaveBeenCalled();
  });
});
