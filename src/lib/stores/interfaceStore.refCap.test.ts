// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { afterEach, expect, it, vi } from "vitest";

afterEach(() => vi.unstubAllGlobals());

it.each([
  ["32", 32],
  [64, 64],
  ["unlimited", "unlimited"],
  ["7", "auto"],
])("a branch cap saved as %j is %j after a restart", async (saved, read) => {
  const storage = {
    getItem: (key: string) =>
      key === "gitpulse_interface_prefs" ? JSON.stringify({ graphRefCap: saved }) : null,
    setItem: () => undefined,
    removeItem: () => undefined,
  };
  vi.stubGlobal("window", { localStorage: storage, addEventListener: () => undefined });
  vi.resetModules();
  const { interfaceStore } = await import("./interfaceStore");
  expect(get(interfaceStore).graphRefCap).toBe(read);
});
