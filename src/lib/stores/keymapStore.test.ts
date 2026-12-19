import { afterEach, describe, expect, it, vi } from "vitest";
import {
  DEFAULT_KEYS,
  KEY_ACTION_CATALOG,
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
  normalizeChord,
  serializeKeymapStateToFile,
  stepMaviThreadKey,
  type KeyEventLike,
} from "./keymapStore";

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
      keymapStore.resolve(ev({ key: "U", metaKey: true, shiftKey: true }), "global", true),
    ).toEqual({
      kind: "action",
      action: "agent.next_urgent",
    });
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

  it("covers all Git workflow actions in KEY_ACTION_CATALOG with zero default conflicts on every OS", () => {
    const ids = new Set(KEY_ACTION_CATALOG.map((e) => e.id));
    for (const expected of [
      "git.refresh",
      "git.stage_all",
      "git.unstage_all",
      "git.commit",
      "git.amend",
      "git.discard",
      "git.fetch",
      "git.pull",
      "git.push",
      "git.stash_save",
      "git.stash_pop",
      "git.branch_create",
      "git.branch_checkout",
      "git.graph_next",
      "git.graph_prev",
    ]) {
      expect(ids.has(expected), `missing ${expected}`).toBe(true);
      expect(chordForAction(keymapStore.getState(), "global", expected, "macos")).not.toBeNull();
    }

    expect(detectKeybindingConflicts(DEFAULT_KEYS, true, "macos")).toEqual([]);
    expect(detectKeybindingConflicts(DEFAULT_KEYS, false, "windows")).toEqual([]);
    expect(detectKeybindingConflicts(DEFAULT_KEYS, false, "linux")).toEqual([]);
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
    expect(keymapStore.chordForAction("git.fetch", "macos")).toBe("Alt+Shift+F");
    // Regular mutations do not overwrite the broken file
    keymapStore.setLeaderKey("Alt+Space");
    expect(persistSpy).not.toHaveBeenCalled();

    // Explicit force reset clears errors and writes clean defaults
    keymapStore.resetToDefaults({ force: true });
    expect(keymapStore.getState().errors).toEqual([]);
    expect(persistSpy).toHaveBeenCalledTimes(1);
    keymapStore.setPersistenceHandler(null);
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
