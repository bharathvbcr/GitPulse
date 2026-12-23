// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/plugin-autostart", () => ({
  isEnabled: vi.fn(async () => true),
  enable: vi.fn(),
  disable: vi.fn(),
}));

import { readLaunchAtLogin } from "./launchAtLogin";

describe("readLaunchAtLogin with the real plugin loader", () => {
  it("reports what the autostart plugin says", async () => {
    await expect(readLaunchAtLogin()).resolves.toEqual({ state: "on" });
  });
});
