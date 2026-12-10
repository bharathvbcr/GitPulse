import { afterEach, describe, expect, it } from "vitest";
import {
  APP_OWNED_GLOBAL_ACTIONS,
  DEFAULT_KEYS,
  KEY_ACTION_CATALOG,
  KEYMAP_ACTION_EVENT,
  VIM_TRIAGE_KEYS,
  chordToKeyTokens,
  detectKeybindingConflicts,
  dispatchKeymapSurfaceAction,
  eventToConfigChord,
  isEscapeHatchEvent,
  keymapStore,
  normalizeChord,
  sanitizeUserKeysConfig,
  stepMaviThreadKey,
  stripAppOwnedGlobalKeys,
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
    keymapStore.unbindAction("global", "focus.toggle");
    expect(keymapStore.resolve(ev({ key: "z", metaKey: true, shiftKey: true }), "global", true)).toEqual({
      kind: "unbound",
    });
    keymapStore.unbindAction("diff", "diff.stage_line");
    expect(keymapStore.resolve(ev({ key: "s" }), "diff", true)).toEqual({
      kind: "unbound",
    });
  });

  it("keeps app-owned direct global actions out of DEFAULT_KEYS, VIM_TRIAGE_KEYS, and KEY_ACTION_CATALOG while preserving leader bindings", () => {
    for (const action of Object.values(DEFAULT_KEYS.global)) {
      expect(APP_OWNED_GLOBAL_ACTIONS.has(action)).toBe(false);
    }
    for (const action of Object.values(VIM_TRIAGE_KEYS.global)) {
      expect(APP_OWNED_GLOBAL_ACTIONS.has(action)).toBe(false);
    }
    for (const entry of KEY_ACTION_CATALOG) {
      if (entry.scope === "global") {
        expect(APP_OWNED_GLOBAL_ACTIONS.has(entry.id)).toBe(false);
      }
    }
    // Leader bindings for those actions remain intact.
    expect(DEFAULT_KEYS.leader.k).toBe("palette.open");
    expect(DEFAULT_KEYS.leader["?"]).toBe("shortcuts.open");
    expect(DEFAULT_KEYS.leader.t).toBe("terminal.dock");
    expect(DEFAULT_KEYS.leader.a).toBe("agents.open");
    expect(DEFAULT_KEYS.leader.f).toBe("fleet.open");
    expect(VIM_TRIAGE_KEYS.leader.f).toBe("fleet.open");
  });

  it("strips legacy app-owned global entries and stale unbinds when sanitizing persisted keys", () => {
    const legacy = {
      ...DEFAULT_KEYS,
      global: {
        ...DEFAULT_KEYS.global,
        "CmdOrCtrl+K": "palette.open",
        "CmdOrCtrl+Shift+F": "fleet.open",
        "CmdOrCtrl+,": "unbind",
        "CmdOrCtrl+=": "zoom.in",
      },
    };
    const stripped = stripAppOwnedGlobalKeys(legacy);
    expect(stripped.changed).toBe(true);
    expect(stripped.keys.global["CmdOrCtrl+K"]).toBeUndefined();
    expect(stripped.keys.global["CmdOrCtrl+Shift+F"]).toBeUndefined();
    expect(stripped.keys.global["CmdOrCtrl+,"]).toBeUndefined();
    expect(stripped.keys.global["CmdOrCtrl+="]).toBeUndefined();
    expect(stripped.keys.global["CmdOrCtrl+]"]).toBe("agent.next");

    const sanitized = sanitizeUserKeysConfig(legacy);
    expect(sanitized.global["CmdOrCtrl+K"]).toBeUndefined();
    expect(sanitized.global["CmdOrCtrl+]"]).toBe("agent.next");
    expect(sanitized.leader.k).toBe("palette.open");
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
});
