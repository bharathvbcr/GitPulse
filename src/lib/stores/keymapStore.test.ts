import { afterEach, describe, expect, it } from "vitest";
import {
  DEFAULT_KEYS,
  chordToKeyTokens,
  detectKeybindingConflicts,
  eventToConfigChord,
  isEscapeHatchEvent,
  keymapStore,
  normalizeChord,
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
});
