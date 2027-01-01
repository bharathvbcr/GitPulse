// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it, vi } from "vitest";
import { get } from "svelte/store";
import {
  DEFAULT_KEYS,
  KEYMAP_ACTION_EVENT,
  chordForAction,
  chordToKeyTokens,
  detectKeybindingConflicts,
  dispatchKeymapSurfaceAction,
  effectiveScopeMap,
  eventToConfigChord,
  isEscapeHatchEvent,
  keymapStore,
  migrateLegacyKeymapOverrides,
  sanitizeUserKeysConfig,
  normalizeChord,
  serializeKeymapStateToFile,
  stepMaviThreadKey,
  type KeyEventLike,
} from "./keymapStore";
import { validateScopedRebind } from "../keyboard/keymapEditing";

function ev(overrides: Partial<KeyEventLike> = {}): KeyEventLike {
  return {
    key: "",
    code: "",
    ctrlKey: false,
    altKey: false,
    metaKey: false,
    shiftKey: false,
    ...overrides,
  };
}

afterEach(() => {
  keymapStore.resetToDefaults();
  keymapStore.setLeaderKey("Ctrl+Space");
});

describe("keymapStore (Primary, decoupled)", () => {
  it("resolves Wave-1 triage chords and global shortcuts across platforms", () => {
    expect(keymapStore.resolve(ev({ key: "]", metaKey: true }), "global", true)).toEqual({
      kind: "action",
      action: "agent.next",
    });
    expect(keymapStore.resolve(ev({ key: "[", ctrlKey: true }), "global", false)).toEqual({
      kind: "action",
      action: "agent.prev",
    });
    expect(
      keymapStore.resolve(ev({ key: "J", metaKey: true, shiftKey: true }), "global", true),
    ).toEqual({
      kind: "action",
      action: "agent.next_urgent",
    });
    // ⌘⇧U is Push, in the native menu only: no webview action may answer it too.
    expect(keymapStore.resolve(ev({ key: "U", metaKey: true, shiftKey: true }), "global", true)).toBeNull();
    expect(keymapStore.resolve(ev({ key: "U", ctrlKey: true, shiftKey: true }), "global", false)).toBeNull();
    expect(keymapStore.resolve(ev({ key: "Enter", metaKey: true }), "global", true)).toEqual({
      kind: "action",
      action: "mavi.approve",
    });
    expect(keymapStore.resolve(ev({ key: "Backspace", metaKey: true }), "global", true)).toEqual({
      kind: "action",
      action: "mavi.deny",
    });
    expect(keymapStore.resolve(ev({ key: "s" }), "diff", true)).toEqual({
      kind: "action",
      action: "diff.stage_line",
    });
    expect(keymapStore.resolve(ev({ key: "u" }), "diff", true)).toEqual({
      kind: "action",
      action: "diff.unstage_line",
    });
  });

  it("supports scoped overrides, rebinding, unbinding, and vim-triage preset", () => {
    keymapStore.applyPreset("vim-triage");
    expect(keymapStore.getState().preset).toBe("vim-triage");
    expect(keymapStore.resolve(ev({ key: "j" }), "diff", true)).toEqual({
      kind: "action",
      action: "diff.next_hunk",
    });

    keymapStore.rebindAction("global", "focus.toggle", "Alt+Shift+Z");
    expect(
      keymapStore.resolve(ev({ key: "z", code: "KeyZ", altKey: true, shiftKey: true }), "global", true),
    ).toEqual({
      kind: "action",
      action: "focus.toggle",
    });

    keymapStore.unbindAction("global", "palette.open");
    expect(keymapStore.chordTokensForAction("palette.open", "macos")).toBeNull();
  });

  it("detects chord conflicts within a scope", () => {
    const conflicts = detectKeybindingConflicts(
      {
        ...DEFAULT_KEYS,
        global: {
          "CmdOrCtrl+K": "palette.open",
          "Meta+k": "settings.open",
        },
      },
      true,
    );
    expect(conflicts).toEqual([
      {
        scope: "global",
        chord: "cmd+k",
        actions: ["palette.open", "settings.open"],
      },
    ]);
  });

  it("never allows keys to override the ctrl-alt-shift-escape reset hatch", () => {
    keymapStore.applyKeys({
      ...DEFAULT_KEYS,
      global: {
        ...DEFAULT_KEYS.global,
        "ctrl-alt-shift-escape": "palette.open",
      },
      terminal: {
        "ctrl-alt-shift-escape": "terminal",
      },
    });

    const hatch = ev({ key: "Escape", code: "Escape", ctrlKey: true, altKey: true, shiftKey: true });
    expect(isEscapeHatchEvent(hatch)).toBe(true);
    expect(keymapStore.resolve(hatch, "global", true)).toBeNull();
    expect(keymapStore.isTerminalPassthrough(hatch, true)).toBe(false);
  });

  it("drives leader mode and formats portable config chords", () => {
    keymapStore.setLeaderKey("ctrl+b");
    expect(keymapStore.isLeaderTrigger(ev({ key: "b", ctrlKey: true }), true)).toBe(true);
    keymapStore.enterLeader();
    expect(keymapStore.getState().leaderActive).toBe(true);
    expect(keymapStore.resolveLeaderStroke(ev({ key: "z" }))).toBe("focus.toggle");
    expect(keymapStore.getState().leaderActive).toBe(false);

    expect(normalizeChord("ctrl-alt-shift-escape", true)).toBe("alt+ctrl+shift+escape");
    expect(chordToKeyTokens("CmdOrCtrl+Shift+U", "macos")).toEqual(["⇧", "⌘", "U"]);
    expect(eventToConfigChord(ev({ key: "k", metaKey: true, shiftKey: true }), true)).toBe(
      "CmdOrCtrl+Shift+K",
    );
  });

  it("resolves two-key sequences, Vim Triage j/k diff hunks, and unbound chords", () => {
    // 2-key sequences in global, diff, and view:code scopes
    expect(keymapStore.hasSequencePrefix("]", "global")).toBe(true);
    expect(keymapStore.resolveSequence("]", ev({ key: "l" }), "global")).toEqual({
      kind: "action",
      action: "worktree.next_review",
    });
    expect(keymapStore.resolveSequence("[", ev({ key: "f" }), "diff")).toEqual({
      kind: "action",
      action: "diff.prev_file",
    });
    expect(keymapStore.resolveSequence("g", ev({ key: "d" }), "view:code")).toEqual({
      kind: "action",
      action: "code.goto_definition",
    });

    // Vim Triage preset enables j/k hunk stepping in diff scope
    keymapStore.applyPreset("vim-triage");
    expect(keymapStore.resolve(ev({ key: "j" }), "diff", true)).toEqual({
      kind: "action",
      action: "diff.next_hunk",
    });
    expect(keymapStore.resolve(ev({ key: "k" }), "diff", true)).toEqual({
      kind: "action",
      action: "diff.prev_hunk",
    });

    // Unbinding returns explicit { kind: "unbound" } so callers skip fallbacks
    keymapStore.unbindAction("global", "palette.open");
    expect(keymapStore.resolve(ev({ key: "k", metaKey: true }), "global", true)).toEqual({
      kind: "unbound",
    });
    keymapStore.unbindAction("diff", "diff.stage_line");
    expect(keymapStore.resolve(ev({ key: "s" }), "diff", true)).toEqual({
      kind: "unbound",
    });
  });

  it("cycles agent threads via stepMaviThreadKey and dispatches cancelable surface actions", () => {
    const records = [{ key: "t1" }, { key: "t2" }, { key: "t3" }];
    expect(stepMaviThreadKey([], null, 1)).toBeNull();
    expect(stepMaviThreadKey(records, null, 1)).toBe("t1");
    expect(stepMaviThreadKey(records, null, -1)).toBe("t3");
    expect(stepMaviThreadKey(records, "t2", 1)).toBe("t3");
    expect(stepMaviThreadKey(records, "t3", 1)).toBe("t1");
    expect(stepMaviThreadKey(records, "t1", -1)).toBe("t3");

    const consumed = dispatchKeymapSurfaceAction("diff.next_hunk", {
      dispatchEvent: (event: Event) => {
        expect(event.type).toBe(KEYMAP_ACTION_EVENT);
        expect((event as CustomEvent<{ action: string }>).detail.action).toBe("diff.next_hunk");
        event.preventDefault();
        return false;
      },
    });
    expect(consumed).toBe(true);
  });

  it("rebinds all 9 previously ignored global app actions and stops matching their old defaults", () => {
    const cases: Array<{
      action: string;
      newChord: string;
      newEvent: Partial<KeyEventLike>;
      oldEvent: Partial<KeyEventLike>;
    }> = [
      { action: "palette.open", newChord: "CmdOrCtrl+J", newEvent: { key: "j", metaKey: true }, oldEvent: { key: "k", metaKey: true } },
      { action: "shortcuts.open", newChord: "CmdOrCtrl+Shift+/", newEvent: { key: "/", metaKey: true, shiftKey: true }, oldEvent: { key: "/", metaKey: true } },
      { action: "settings.open", newChord: "CmdOrCtrl+;", newEvent: { key: ";", metaKey: true }, oldEvent: { key: ",", metaKey: true } },
      { action: "terminal.dock", newChord: "Ctrl+Shift+J", newEvent: { key: "J", ctrlKey: true, shiftKey: true }, oldEvent: { key: "`", ctrlKey: true } },
      { action: "zoom.in", newChord: "CmdOrCtrl+Alt+=", newEvent: { key: "=", metaKey: true, altKey: true }, oldEvent: { key: "=", metaKey: true } },
      { action: "zoom.out", newChord: "CmdOrCtrl+Alt+-", newEvent: { key: "-", metaKey: true, altKey: true }, oldEvent: { key: "-", metaKey: true } },
      { action: "zoom.reset", newChord: "CmdOrCtrl+Alt+0", newEvent: { key: "0", metaKey: true, altKey: true }, oldEvent: { key: "0", metaKey: true } },
      { action: "fleet.open", newChord: "CmdOrCtrl+Shift+O", newEvent: { key: "O", metaKey: true, shiftKey: true }, oldEvent: { key: "F", metaKey: true, shiftKey: true } },
      { action: "agents.open", newChord: "CmdOrCtrl+Shift+E", newEvent: { key: "E", metaKey: true, shiftKey: true }, oldEvent: { key: "A", metaKey: true, shiftKey: true } },
    ];

    for (const c of cases) {
      keymapStore.resetToDefaults();
      keymapStore.rebindAction("global", c.action, c.newChord);
      expect(
        keymapStore.resolveGlobal(ev(c.newEvent), { isInput: false, mac: true }),
        `${c.action} new chord`,
      ).toEqual({ kind: "action", action: c.action });
      expect(
        keymapStore.resolveGlobal(ev(c.oldEvent), { isInput: false, mac: true }),
        `${c.action} old default must not fire`,
      ).toBeNull();
    }
  });

  it("includes all 15 Git workflow actions and supports the Git Keyboard preset", () => {
    const expectedGitActions = [
      "git.stage_file",
      "git.unstage_file",
      "git.stage_hunk",
      "git.unstage_hunk",
      "git.quick_commit",
      "git.amend_commit",
      "git.discard_changes",
      "git.fetch",
      "git.pull",
      "git.push",
      "git.stash_save",
      "git.stash_pop",
      "git.create_branch",
      "git.checkout_branch",
      "git.graph_next",
      "git.graph_prev",
    ];
    for (const actionId of expectedGitActions) {
      expect(keymapStore.chordForAction(actionId), actionId).not.toBeNull();
    }

    // Global Git shortcuts resolve by default
    expect(
      keymapStore.resolveGlobal(ev({ key: "Enter", metaKey: true, shiftKey: true }), { isInput: false, mac: true }),
    ).toEqual({ kind: "action", action: "git.quick_commit" });
    expect(
      keymapStore.resolveGlobal(ev({ key: "G", metaKey: true, shiftKey: true }), { isInput: false, mac: true }),
    ).toEqual({ kind: "action", action: "git.push" });
    expect(keymapStore.resolveSequence("]", ev({ key: "c" }), "global")).toEqual({
      kind: "action",
      action: "git.graph_next",
    });

    // Diff-scoped Git staging/discard shortcuts resolve in diff scope
    expect(keymapStore.resolve(ev({ key: "S", shiftKey: true }), "diff", true)).toEqual({
      kind: "action",
      action: "git.stage_file",
    });
    expect(keymapStore.resolve(ev({ key: "a" }), "diff", true)).toEqual({
      kind: "action",
      action: "git.stage_hunk",
    });
    expect(keymapStore.resolve(ev({ key: "D", shiftKey: true }), "diff", true)).toEqual({
      kind: "action",
      action: "git.discard_changes",
    });

    // Git Keyboard preset adds history j/k navigation and Git leader bindings
    keymapStore.applyPreset("git-keyboard");
    expect(keymapStore.getState().preset).toBe("git-keyboard");
    expect(keymapStore.resolve(ev({ key: "j" }), "view:history", true)).toEqual({
      kind: "action",
      action: "git.graph_next",
    });
    expect(keymapStore.resolve(ev({ key: "k" }), "view:history", true)).toEqual({
      kind: "action",
      action: "git.graph_prev",
    });
    keymapStore.enterLeader();
    expect(keymapStore.resolveLeaderStroke(ev({ key: "c" }))).toBe("git.quick_commit");
  });

  it("migrates legacy keymapOverrides aliases into canonical keymapStore bindings", () => {
    const migrated = keymapStore.migrateLegacyOverrides(
      {
        "palette.open": "⌘J",
        "dock.toggle": "⌃⇧`",
        "surface.fleet": "⌘⇧L",
        "surface.agents": "⌘⇧E",
        "zen.toggle": "A", // invalid bare letter -> ignored
      },
      "macos",
      { force: true },
    );
    expect(migrated).toBe(4);
    expect(keymapStore.chordForAction("palette.open")).toBe("CmdOrCtrl+J");
    expect(keymapStore.chordForAction("terminal.dock")).toBe("Ctrl+Shift+`");
    expect(keymapStore.chordForAction("fleet.open")).toBe("CmdOrCtrl+Shift+L");
    expect(keymapStore.chordForAction("agents.open")).toBe("CmdOrCtrl+Shift+E");
  });

  it("resolves per-platform view switch overrides for macOS vs Windows/Linux", () => {
    const macGlobal = effectiveScopeMap(DEFAULT_KEYS, "global", "macos");
    const winGlobal = effectiveScopeMap(DEFAULT_KEYS, "global", "windows");
    expect(macGlobal["Alt+Cmd+1"]).toBe("view.code");
    expect(winGlobal["Ctrl+Shift+1"]).toBe("view.code");
  });

  it("freezes active bindings on ConfigFileError until fixed or explicitly force-reset", () => {
    const persistSpy = vi.fn();
    keymapStore.setPersistenceHandler(persistSpy);
    keymapStore.rebindAction("global", "git.fetch", "Alt+Shift+F");
    expect(persistSpy).toHaveBeenCalledTimes(1);

    persistSpy.mockClear();
    keymapStore.applySnapshot({
      config_dir: "/tmp/waylode",
      file_exists: true,
      ui: {},
      keys: DEFAULT_KEYS,
      errors: [{ file: "keybindings.json", message: "syntax error at line 2", sidecar_path: "" }],
      migrated: false,
      revision: 99,
    });
    expect(keymapStore.getState().errors).toHaveLength(1);
    // Active binding remains frozen
    expect(keymapStore.chordForAction("git.fetch")).toBe("Alt+Shift+F");
    // Regular mutations do not overwrite the broken file
    keymapStore.setLeaderKey("Alt+Space");
    expect(persistSpy).not.toHaveBeenCalled();

    // Explicit force reset clears errors and writes clean defaults
    keymapStore.resetToDefaults({ force: true });
    expect(keymapStore.getState().errors).toEqual([]);
    expect(persistSpy).toHaveBeenCalledTimes(1);
    keymapStore.setPersistenceHandler(null);
  });

  it("moves a stored old Next urgent agent default off Push's chord, and nothing else", () => {
    const stored = (global: Record<string, string>) => ({ ...DEFAULT_KEYS, global });
    const old = { "CmdOrCtrl+Shift+U": "agent.next_urgent", "Alt+P": "palette.open" };
    expect(sanitizeUserKeysConfig(stored(old)).global).toEqual({
      "CmdOrCtrl+Shift+J": "agent.next_urgent",
      "Alt+P": "palette.open",
    });
    // A keybindings.json snapshot takes the same path.
    keymapStore.applySnapshot({ config_dir: "", ui: {}, keys: stored(old), errors: [], migrated: false, revision: 9 });
    expect(keymapStore.resolve(ev({ key: "U", metaKey: true, shiftKey: true }), "global", true)).toBeNull();
    expect(keymapStore.resolve(ev({ key: "J", metaKey: true, shiftKey: true }), "global", true)).toEqual({
      kind: "action",
      action: "agent.next_urgent",
    });
    // A chosen chord stays, and a chord someone else holds is not taken.
    expect(sanitizeUserKeysConfig(stored({ "Alt+U": "agent.next_urgent" })).global).toEqual({ "Alt+U": "agent.next_urgent" });
    expect(
      sanitizeUserKeysConfig(stored({ "CmdOrCtrl+Shift+U": "agent.next_urgent", "CmdOrCtrl+Shift+J": "palette.open" })).global,
    ).toEqual({ "CmdOrCtrl+Shift+J": "palette.open" });
  });

  it("refuses to rebind any action onto Push's chord", () => {
    for (const os of ["macos", "linux"] as const) {
      const verdict = validateScopedRebind("global", "agent.next_urgent", "CmdOrCtrl+Shift+U", {}, os);
      expect(verdict.ok, os).toBe(false);
      expect(validateScopedRebind("global", "agent.next_urgent", "CmdOrCtrl+Alt+U", {}, os).ok, os).toBe(true);
    }
  });

  it("serializes to canonical keybindings.json and migrates legacy localStorage overrides", () => {
    const serialized = serializeKeymapStateToFile(keymapStore.getState());
    expect(serialized.version).toBe(DEFAULT_KEYS.version);
    expect(serialized.preset).toBe("default");
    expect(serialized.leader_key).toBe("Ctrl+Space");
    expect(serialized.global).toBeDefined();

    const migrated = migrateLegacyKeymapOverrides(
      { "palette.open": "⌘J", "view.code": "Ctrl+Shift+9" },
      DEFAULT_KEYS,
    );
    expect(migrated.migratedCount).toBe(2);
    expect(migrated.keys.global["⌘J"]).toBe("palette.open");
    expect(migrated.keys.global["Ctrl+Shift+9"]).toBe("view.code");
  });
});

describe("action chords", () => {
  const read = () => get(keymapStore);

  it("resets one rebound action to its catalog chord and leaves others alone", () => {
    const original = chordForAction(read(), "global", "agent.next_urgent", "macos");
    expect(original).not.toBeNull();
    keymapStore.rebindAction("global", "agent.next_urgent", "CmdOrCtrl+Alt+9");
    const other = Object.values(read().keys.global).find((action) => action !== "agent.next_urgent")!;
    keymapStore.rebindAction("global", other, "CmdOrCtrl+Alt+8");
    expect(chordForAction(read(), "global", "agent.next_urgent", "macos")).toBe("CmdOrCtrl+Alt+9");
    keymapStore.resetActionToDefault("no.such.action");
    expect(chordForAction(read(), "global", "agent.next_urgent", "macos")).toBe("CmdOrCtrl+Alt+9");
    keymapStore.resetActionToDefault("agent.next_urgent");
    expect(chordForAction(read(), "global", "agent.next_urgent", "macos")).toBe(original);
    expect(chordForAction(read(), "global", other, "macos")).toBe("CmdOrCtrl+Alt+8");
    keymapStore.resetActionToDefault(other);
  });

  it("answers null for an action no scope binds", () => {
    expect(chordForAction(read(), "diff", "no.such.action", "linux")).toBeNull();
  });

  it("adds new catalog defaults to a stored keymap without overriding the user's chord", async () => {
    const stored = JSON.stringify({ preset: "default", keys: { global: { "CmdOrCtrl+Alt+9": "agent.next_urgent" }, diff: {} } });
    vi.stubGlobal("localStorage", { getItem: (key: string) => (key === "waylode.keymap.v1" ? stored : null), setItem: () => {}, removeItem: () => {} });
    vi.resetModules();
    const fresh = await import("./keymapStore");
    const keys = get(fresh.keymapStore).keys.global;
    expect(keys["CmdOrCtrl+Alt+9"]).toBe("agent.next_urgent");
    expect(Object.values(keys).filter((action) => action === "agent.next_urgent")).toHaveLength(1);
    expect(Object.keys(keys).length).toBeGreaterThan(1);
    vi.unstubAllGlobals();
  });

  it("returns deep-cloned prior snapshots from resetToDefaults and applyPreset that restore via applyKeys", () => {
    keymapStore.applyPreset("vim-triage");
    keymapStore.setLeaderKey("Alt+Space");
    keymapStore.rebindAction("global", "palette.open", "CmdOrCtrl+Shift+X");

    const presetSnap = keymapStore.applyPreset("git-keyboard");
    expect(presetSnap.preset).toBe("vim-triage");
    expect(presetSnap.leaderKey).toBe("Alt+Space");
    expect(presetSnap.keys.preset).toBe("vim-triage");
    expect(presetSnap.keys.leader_key).toBe("Alt+Space");
    expect(presetSnap.keys.global["CmdOrCtrl+Shift+X"]).toBe("palette.open");

    // Subsequent rebinds must not mutate the captured snapshot.
    keymapStore.rebindAction("global", "palette.open", "CmdOrCtrl+Shift+Y");
    expect(presetSnap.keys.global["CmdOrCtrl+Shift+X"]).toBe("palette.open");

    keymapStore.applyKeys(presetSnap.keys);
    expect(keymapStore.getState().preset).toBe("vim-triage");
    expect(keymapStore.getState().leaderKey).toBe("Alt+Space");
    expect(keymapStore.chordForAction("palette.open", "global")).toBe("CmdOrCtrl+Shift+X");

    const resetSnap = keymapStore.resetToDefaults();
    expect(resetSnap.preset).toBe("vim-triage");
    expect(resetSnap.leaderKey).toBe("Alt+Space");
    expect(keymapStore.getState().preset).toBe("default");
    expect(keymapStore.getState().leaderKey).toBe("Ctrl+Space");

    keymapStore.applyKeys(resetSnap.keys);
    expect(keymapStore.getState().preset).toBe("vim-triage");
    expect(keymapStore.getState().leaderKey).toBe("Alt+Space");
    expect(keymapStore.chordForAction("palette.open", "global")).toBe("CmdOrCtrl+Shift+X");
  });
});
