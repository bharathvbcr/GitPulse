import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";

const invokeMock = vi.fn();

vi.mock("../../ipc/invoke", () => ({
  invoke: (...args: unknown[]) => invokeMock(...args),
}));

import {
  DEFAULT_HOST_LOAD_SETTINGS,
  hostLoadSettings,
  resetHostLoadForTests,
  updateHostLoadSettings,
  type HostLoadSettings,
} from "../hostLoadStore";

const savedWindow = globalThis.window;

beforeEach(() => {
  invokeMock.mockReset();
  resetHostLoadForTests();
  (globalThis as unknown as { window: Record<string, unknown> }).window = {
    __TAURI_INTERNALS__: {},
  };
});

afterEach(() => {
  invokeMock.mockReset();
  resetHostLoadForTests();
  if (savedWindow === undefined) {
    delete (globalThis as unknown as { window?: unknown }).window;
  } else {
    (globalThis as unknown as { window: unknown }).window = savedWindow;
  }
});

describe("updateHostLoadSettings when settingsStore is null", () => {
  it("loads persisted settings via cmd_host_load_settings before merging and saving", async () => {
    expect(get(hostLoadSettings)).toBeNull();

    const persisted: HostLoadSettings = {
      ...DEFAULT_HOST_LOAD_SETTINGS,
      enabled: false,
      profile: "compact",
      hook_mode: "advise",
    };

    invokeMock.mockImplementation(async (cmd: string, args?: { settings?: HostLoadSettings }) => {
      if (cmd === "cmd_host_load_settings") return persisted;
      if (cmd === "cmd_host_load_settings_save") return args?.settings;
      return null;
    });

    const result = await updateHostLoadSettings({ supervisor_terminate: true });

    expect(invokeMock).toHaveBeenNthCalledWith(1, "cmd_host_load_settings");
    expect(invokeMock).toHaveBeenNthCalledWith(2, "cmd_host_load_settings_save", {
      settings: {
        ...persisted,
        supervisor_terminate: true,
      },
    });
    expect(result.enabled).toBe(false);
    expect(result.profile).toBe("compact");
    expect(result.hook_mode).toBe("advise");
    expect(result.supervisor_terminate).toBe(true);
  });

  it("rejects without writing defaults when initial cmd_host_load_settings fails", async () => {
    expect(get(hostLoadSettings)).toBeNull();

    invokeMock.mockRejectedValueOnce(new Error("failed to read tools.json"));

    await expect(updateHostLoadSettings({ enabled: false })).rejects.toThrow(
      "failed to read tools.json",
    );

    const calledCommands = invokeMock.mock.calls.map((call) => call[0]);
    expect(calledCommands).toEqual(["cmd_host_load_settings"]);
    expect(calledCommands).not.toContain("cmd_host_load_settings_save");
    expect(get(hostLoadSettings)).toBeNull();
  });
});
