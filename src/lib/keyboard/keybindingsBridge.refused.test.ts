// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { get } from "svelte/store";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const invoke = vi.hoisted(() => vi.fn<(command: string, args?: Record<string, unknown>) => Promise<unknown>>());
vi.mock("../ipc/invoke", () => ({ invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("../platform", async (original) => ({
  ...(await original<typeof import("../platform")>()),
  isTauri: () => true,
}));

import { DEFAULT_KEYS, keymapStore, type UserKeysConfig } from "../stores/keymapStore";
import { initKeybindingsBridge } from "./keybindingsBridge";

const snapshot = (keys: UserKeysConfig, revision: number) => ({
  config_dir: "/config/waylode",
  file_exists: true,
  ui: {},
  keys,
  errors: [],
  migrated: false,
  revision,
});

beforeEach(() => {
  keymapStore.setPersistenceHandler(null);
  keymapStore.resetToDefaults({ force: true });
  invoke.mockReset();
});
afterEach(() => {
  keymapStore.setPersistenceHandler(null);
  keymapStore.resetToDefaults({ force: true });
});

describe("a keybindings file the backend refuses to write", () => {
  it("costs neither the rebinding nor the writes after it", async () => {
    let refused = false;
    invoke.mockImplementation(async (command, args) => {
      if (command === "cmd_keybindings_read") return snapshot(DEFAULT_KEYS, 1);
      if (!refused) {
        refused = true;
        throw new Error("keybindings.json is malformed");
      }
      return snapshot(args?.keys as UserKeysConfig, 2);
    });
    const writes = () => invoke.mock.calls.filter(([command]) => command === "cmd_keybindings_write");
    const bound = () => get(keymapStore).keys.global;

    const stop = initKeybindingsBridge();
    await vi.waitFor(() => expect(get(keymapStore).configDir).toBe("/config/waylode"));
    keymapStore.rebindAction("global", "git.fetch", "Alt+Shift+F");
    await vi.waitFor(() => expect(refused).toBe(true));
    expect(await keymapStore.saved()).toBe(false);
    expect(bound()["Alt+Shift+F"]).toBe("git.fetch");
    // What settings sync asks before it calls the shortcuts here saved.
    expect(await keymapStore.saved()).toBe(false);

    keymapStore.rebindAction("global", "git.pull", "Alt+Shift+L");
    await vi.waitFor(() => expect(writes()).toHaveLength(2));
    const sent = (writes()[1][1]?.keys as UserKeysConfig).global;
    expect(await keymapStore.saved()).toBe(true);
    expect(sent).toMatchObject({ "Alt+Shift+F": "git.fetch", "Alt+Shift+L": "git.pull" });
    expect(await keymapStore.saved()).toBe(true);
    stop();
  });
});
