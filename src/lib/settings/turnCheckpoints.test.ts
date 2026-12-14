import { beforeEach, describe, expect, it, vi } from "vitest";

const { invokeMock } = vi.hoisted(() => ({ invokeMock: vi.fn() }));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: invokeMock,
}));

import {
  getTurnCheckpointSettings,
  saveTurnCheckpointSettings,
} from "./turnCheckpoints";

describe("turnCheckpoints IPC client", () => {
  beforeEach(() => {
    invokeMock.mockReset();
  });

  it("reads and writes turn checkpoint settings via IPC", async () => {
    invokeMock.mockResolvedValueOnce({ enabled: true });
    const current = await getTurnCheckpointSettings();
    expect(current).toEqual({ enabled: true });
    expect(invokeMock).toHaveBeenCalledWith("cmd_turn_checkpoint_settings");

    invokeMock.mockResolvedValueOnce({ enabled: false });
    const updated = await saveTurnCheckpointSettings({ enabled: false });
    expect(updated).toEqual({ enabled: false });
    expect(invokeMock).toHaveBeenCalledWith("cmd_turn_checkpoint_settings_save", {
      settings: { enabled: false },
    });
  });
});
