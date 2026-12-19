// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import {
  DEFAULT_KEYS,
  getActiveKeymapSnapshot,
  keymapStore,
  type UserConfigSnapshot,
  type UserKeysConfig,
} from "./keymapStore";

afterEach(() => {
  vi.useRealTimers();
  keymapStore.exitLeader();
  keymapStore.resetToDefaults();
  keymapStore.setLeaderKey("Ctrl+Space");
});

describe("leader mode", () => {
  it("ends on its own after the leader timeout", () => {
    vi.useFakeTimers();
    keymapStore.enterLeader();
    expect(get(keymapStore).leaderActive).toBe(true);
    vi.advanceTimersByTime(2_499);
    expect(get(keymapStore).leaderActive).toBe(true);
    vi.advanceTimersByTime(1);
    expect(get(keymapStore).leaderActive).toBe(false);
  });
});

describe("applying a config snapshot", () => {
  it("takes the snapshot's keys, leader key, errors and revision", () => {
    const keys: UserKeysConfig = structuredClone(DEFAULT_KEYS);
    keys.global["Mod+Shift+Y"] = "palette.open";
    const snapshot: UserConfigSnapshot = {
      config_dir: "/cfg",
      ui: { leader_key: "  Ctrl+B  " },
      keys,
      errors: [],
      migrated: false,
      revision: 41,
    };
    keymapStore.applySnapshot(snapshot);
    const state = get(keymapStore);
    expect(state.leaderKey).toBe("Ctrl+B");
    expect(state.revision).toBe(41);
    expect(state.keys.global["Mod+Shift+Y"]).toBe("palette.open");
    expect(getActiveKeymapSnapshot()).toBe(state.keys);
  });
});
