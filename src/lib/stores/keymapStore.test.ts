import { afterEach, describe, expect, it } from "vitest";
import {
  DEFAULT_KEYS,
  KEY_ACTION_CATALOG,
  KEYMAP_ACTION_EVENT,
  chordToKeyTokens,
  detectKeybindingConflicts,
  dispatchKeymapSurfaceAction,
  eventToConfigChord,
  isEscapeHatchEvent,
  keymapStore,
  normalizeChord,
  stepMaviThreadKey,
  type KeyEventLike,
} from "./keymapStore";
import { canDispatchGitUndo } from "../ui/shortcutGuards";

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

  it("binds CmdOrCtrl+Z to git.undo while preserving CmdOrCtrl+Shift+Z for focus.toggle", () => {
    expect(KEY_ACTION_CATALOG.some((item) => item.id === "git.undo" && item.scope === "global")).toBe(true);
    expect(DEFAULT_KEYS.global["CmdOrCtrl+Z"]).toBe("git.undo");
    expect(DEFAULT_KEYS.global["CmdOrCtrl+Shift+Z"]).toBe("focus.toggle");

    expect(keymapStore.resolve(ev({ key: "z", code: "KeyZ", metaKey: true }), "global", true)).toEqual({
      kind: "action",
      action: "git.undo",
    });
    expect(keymapStore.resolve(ev({ key: "z", code: "KeyZ", ctrlKey: true }), "global", false)).toEqual({
      kind: "action",
      action: "git.undo",
    });
    expect(
      keymapStore.resolve(ev({ key: "Z", code: "KeyZ", metaKey: true, shiftKey: true }), "global", true),
    ).toEqual({
      kind: "action",
      action: "focus.toggle",
    });
  });

  it("guards git.undo against non-repository surfaces, defaultPrevented, inputs, dialogs, terminals, and ConflictEditor", () => {
    const cleanDoc = { querySelector: () => null };
    const modalDoc = { querySelector: () => ({}) };
    const plainTarget = { tagName: "DIV", closest: () => null };

    expect(
      canDispatchGitUndo({
        globalSurface: "repository",
        hasRepo: true,
        defaultPrevented: false,
        target: plainTarget,
        doc: cleanDoc,
      }),
    ).toBe(true);

    // Non-repository surfaces (e.g. Tasks with TaskBoard local Cmd+Z) are blocked.
    expect(
      canDispatchGitUndo({
        globalSurface: "tasks",
        hasRepo: true,
        defaultPrevented: false,
        target: plainTarget,
        doc: cleanDoc,
      }),
    ).toBe(false);

    // Already handled events (e.g. local undo) are blocked.
    expect(
      canDispatchGitUndo({
        globalSurface: "repository",
        hasRepo: true,
        defaultPrevented: true,
        target: plainTarget,
        doc: cleanDoc,
      }),
    ).toBe(false);

    // Text inputs, contentEditable, modal dialogs, terminals, and ConflictEditor are blocked.
    expect(
      canDispatchGitUndo({
        globalSurface: "repository",
        hasRepo: true,
        defaultPrevented: false,
        target: { tagName: "TEXTAREA", closest: () => null },
        doc: cleanDoc,
      }),
    ).toBe(false);
    expect(
      canDispatchGitUndo({
        globalSurface: "repository",
        hasRepo: true,
        defaultPrevented: false,
        target: { tagName: "DIV", isContentEditable: true, closest: () => null },
        doc: cleanDoc,
      }),
    ).toBe(false);
    expect(
      canDispatchGitUndo({
        globalSurface: "repository",
        hasRepo: true,
        defaultPrevented: false,
        target: plainTarget,
        doc: modalDoc,
      }),
    ).toBe(false);
    expect(
      canDispatchGitUndo({
        globalSurface: "repository",
        hasRepo: true,
        defaultPrevented: false,
        target: { tagName: "DIV", closest: (s: string) => (s.includes("[data-terminal-dock]") ? {} : null) },
        doc: cleanDoc,
      }),
    ).toBe(false);
    expect(
      canDispatchGitUndo({
        globalSurface: "repository",
        hasRepo: true,
        defaultPrevented: false,
        target: { tagName: "DIV", closest: (s: string) => (s.includes(".resolve-page") ? {} : null) },
        doc: cleanDoc,
      }),
    ).toBe(false);
  });
});
