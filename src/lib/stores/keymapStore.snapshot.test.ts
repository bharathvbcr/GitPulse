// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import {
  DEFAULT_KEYS,
  getActiveKeymapSnapshot,
  keymapStore,
  GIT_KEYBOARD_KEYS,
  VIM_TRIAGE_KEYS,
  serializeKeymapStateToFile,
  type KeyEventLike,
  type UserConfigSnapshot,
  type UserKeysConfig,
} from "./keymapStore";

const ev = (over: Partial<KeyEventLike>): KeyEventLike => ({
  key: "",
  code: "",
  ctrlKey: false,
  altKey: false,
  metaKey: false,
  shiftKey: false,
  ...over,
});

const applyFile = (keys: UserKeysConfig) =>
  keymapStore.applySnapshot({ config_dir: "/cfg", ui: {}, keys, errors: [], migrated: false, revision: 43 });

/** What the write to keybindings.json answers with, and what the next start reads. */
const echoWrite = () => applyFile(structuredClone(serializeKeymapStateToFile(keymapStore.getState())));

/** `keys` as origin/main wrote them: without the diff rows this catalog added. */
function withoutNewDiffRows(keys: UserKeysConfig): UserKeysConfig {
  const saved = structuredClone(keys);
  delete saved.diff["Alt+PageDown"];
  delete saved.diff["Alt+PageUp"];
  return saved;
}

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
      if (/^(repo\.(tab_\d|open|close_tab)|git\.(undo|redo)_op)$/.test(action)) delete keys.global[chord];
    }
    keys.global["CmdOrCtrl+3"] = "unbind";
    keys.global["ctrl+4"] = "palette.open";
    keys.global["cmd+4"] = "palette.open";
    keymapStore.applySnapshot({ config_dir: "/cfg", ui: {}, keys, errors: [], migrated: false, revision: 42 });

    expect(keymapStore.chordForAction("repo.tab_2")).toBe("CmdOrCtrl+2");
    expect(keymapStore.isActionOverridden("repo.tab_2")).toBe(false);
    expect(keymapStore.chordForAction("repo.open")).not.toBeNull();
    expect(keymapStore.chordForAction("git.undo_op")).not.toBeNull();
    expect(keymapStore.chordForAction("git.redo_op")).not.toBeNull();
    // What the reader unbound, or gave to something else, stays that way.
    expect(keymapStore.getState().keys.global["CmdOrCtrl+3"]).toBe("unbind");
    expect(keymapStore.chordForAction("repo.tab_3")).toBeNull();
    expect(keymapStore.chordForAction("repo.tab_4")).toBeNull();
  });

  it("leaves off an action that a saved file has no row for and that is not new", () => {
    // How an earlier build saved Push after a rebind and then an unbind, and
    // what is left when the line is deleted by hand.
    const keys: UserKeysConfig = structuredClone(DEFAULT_KEYS);
    delete keys.global["CmdOrCtrl+Shift+G"];
    delete keys.diff["Shift+D"];
    keys.global["CmdOrCtrl+Alt+P"] = "unbind";
    applyFile(keys);
    expect(keymapStore.chordForAction("git.push")).toBeNull();
    expect(keymapStore.chordForAction("git.discard_changes")).toBeNull();
  });
});

describe("a shortcut turned off after it was moved", () => {
  it("stays off after the write comes back, in either scope", () => {
    for (const [scope, action, chord] of [
      ["global", "palette.open", "CmdOrCtrl+J"],
      ["global", "repo.clone", "CmdOrCtrl+Alt+C"],
      ["diff", "diff.find", "CmdOrCtrl+Alt+F"],
    ] as const) {
      const original = keymapStore.chordForAction(action);
      keymapStore.rebindAction(scope, action, chord);
      echoWrite();
      expect(keymapStore.chordForAction(action), action).toBe(chord);
      keymapStore.unbindAction(scope, action);
      echoWrite();
      expect(keymapStore.chordForAction(action), action).toBeNull();
      keymapStore.resetActionToDefault(action);
      echoWrite();
      expect(keymapStore.chordForAction(action), action).toBe(original);
    }
  });

  it("stays off when its chord is lent to another action that then moves on", () => {
    const original = keymapStore.chordForAction("repo.clone")!;
    keymapStore.unbindAction("global", "repo.clone");
    keymapStore.rebindAction("global", "palette.open", original);
    keymapStore.rebindAction("global", "palette.open", "CmdOrCtrl+J");
    expect(keymapStore.getState().keys.global[original]).toBe("unbind");
    echoWrite();
    expect(keymapStore.chordForAction("repo.clone")).toBeNull();
    // The chord palette.open left behind is only free: its own action has a row.
    expect(keymapStore.getState().keys.global["CmdOrCtrl+K"]).toBeUndefined();
  });

  it("does not turn off an action that took the default chord", () => {
    const original = keymapStore.chordForAction("repo.clone")!;
    keymapStore.rebindAction("global", "repo.clone", "CmdOrCtrl+Alt+C");
    keymapStore.rebindAction("global", "git.fetch", original);
    keymapStore.unbindAction("global", "repo.clone");
    expect(keymapStore.chordForAction("git.fetch")).toBe(original);
  });

  it("gives the default chord back however the new binding spells it", () => {
    // Off macOS the recorder writes CmdOrCtrl for the Control in the dock's own default.
    keymapStore.rebindAction("global", "terminal.dock", "CmdOrCtrl+Alt+9");
    keymapStore.unbindAction("global", "terminal.dock");
    expect(keymapStore.getState().keys.global["Ctrl+`"]).toBe("unbind");
    keymapStore.rebindAction("global", "terminal.dock", "Control+`");
    expect(keymapStore.resolve(ev({ key: "`", ctrlKey: true }), "global")).toEqual({
      kind: "action",
      action: "terminal.dock",
    });
  });
});

describe("the diff's Alt+PageDown and Alt+PageUp in a preset saved earlier", () => {
  const step = (key: "PageDown" | "PageUp") => keymapStore.resolve(ev({ key, code: key, altKey: true }), "diff");

  it("still step hunks beside j and k", () => {
    for (const preset of [
      VIM_TRIAGE_KEYS,
      { ...GIT_KEYBOARD_KEYS, preset: "git-keyboard" as const },
    ]) {
      applyFile(withoutNewDiffRows(preset));
      expect(step("PageDown"), preset.preset).toEqual({ kind: "action", action: "diff.next_hunk" });
      expect(step("PageUp"), preset.preset).toEqual({ kind: "action", action: "diff.prev_hunk" });
      expect(keymapStore.getState().keys.diff.j).toBe("diff.next_hunk");
    }
  });

  it("are not added over the person's own rebinding or a chord already spent", () => {
    const saved = withoutNewDiffRows(VIM_TRIAGE_KEYS);
    delete saved.diff.j;
    saved.diff.n = "diff.next_hunk";
    saved.diff["alt+pageup"] = "diff.stage_line";
    applyFile(saved);
    expect(step("PageDown")).toBeNull();
    expect(step("PageUp")).toEqual({ kind: "action", action: "diff.stage_line" });
  });

  it("stay off once the action is unbound, or moved back to j alone", () => {
    applyFile(VIM_TRIAGE_KEYS);
    keymapStore.unbindAction("diff", "diff.next_hunk");
    keymapStore.rebindAction("diff", "diff.prev_hunk", "k");
    echoWrite();
    expect(keymapStore.chordForAction("diff.next_hunk")).toBeNull();
    expect(step("PageUp")).toEqual({ kind: "unbound" });
    expect(keymapStore.chordForAction("diff.prev_hunk")).toBe("k");
  });

  it("come back from localStorage too", async () => {
    const stored = JSON.stringify({ preset: "vim-triage", keys: withoutNewDiffRows(VIM_TRIAGE_KEYS) });
    vi.stubGlobal("localStorage", { getItem: () => stored, setItem: () => {}, removeItem: () => {} });
    vi.resetModules();
    try {
      const fresh = await import("./keymapStore");
      expect(fresh.keymapStore.getState().keys.diff["Alt+PageDown"]).toBe("diff.next_hunk");
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
