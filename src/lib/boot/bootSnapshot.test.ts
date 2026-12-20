// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it, vi } from "vitest";

vi.mock("../ipc/invoke", () => ({
  invoke: vi.fn(),
}));

import { invoke } from "../ipc/invoke";
import { fetchBootSnapshot, type BootSnapshot } from "./bootSnapshot";

describe("fetchBootSnapshot", () => {
  afterEach(() => {
    vi.mocked(invoke).mockReset();
  });

  it("invokes cmd_boot_snapshot and returns the snapshot payload", async () => {
    const snapshot: BootSnapshot = {
      safeMode: { ok: true, data: null, error: null },
      pendingOpen: { ok: true, data: null, error: null },
      toolConfig: { ok: true, data: null, error: null },
      features: { ok: true, data: null, error: null },
      windowState: { ok: true, data: null, error: null },
      userConfig: { ok: true, data: null, error: null },
    };
    vi.mocked(invoke).mockResolvedValueOnce(snapshot);

    const result = await fetchBootSnapshot();
    expect(invoke).toHaveBeenCalledWith("cmd_boot_snapshot");
    expect(result).toEqual(snapshot);
  });
});
