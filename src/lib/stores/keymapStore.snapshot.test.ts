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

  it("gives a keybindings.json from an earlier build the shortcuts added since", () => {
    const keys: UserKeysConfig = structuredClone(DEFAULT_KEYS);
    // An earlier build had none of these in its table.
    for (const [chord, action] of Object.entries(keys.global)) {
      if (/^repo\.(tab_\d|open|close_tab)$/.test(action)) delete keys.global[chord];
    }
    keys.global["CmdOrCtrl+3"] = "unbind";
    keys.global["ctrl+4"] = "palette.open";
    keys.global["cmd+4"] = "palette.open";
    keymapStore.applySnapshot({ config_dir: "/cfg", ui: {}, keys, errors: [], migrated: false, revision: 42 });

    expect(keymapStore.chordForAction("repo.tab_2")).toBe("CmdOrCtrl+2");
    expect(keymapStore.isActionOverridden("repo.tab_2")).toBe(false);
    expect(keymapStore.chordForAction("repo.open")).not.toBeNull();
    // What the reader unbound, or gave to something else, stays that way.
    expect(keymapStore.getState().keys.global["CmdOrCtrl+3"]).toBe("unbind");
    expect(keymapStore.chordForAction("repo.tab_3")).toBeNull();
    expect(keymapStore.chordForAction("repo.tab_4")).toBeNull();
  });
});
