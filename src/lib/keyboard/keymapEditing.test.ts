import { describe, expect, it } from "vitest";
import { detectCombinedKeybindingConflicts } from "./keymapEditing";
import { DEFAULT_KEYS, VIM_TRIAGE_KEYS } from "../stores/keymapStore";

describe("detectCombinedKeybindingConflicts", () => {
  it("reports zero conflicts on default and vim-triage presets across hosts", () => {
    for (const os of ["macos", "windows", "linux"] as const) {
      expect(detectCombinedKeybindingConflicts({}, DEFAULT_KEYS, os)).toEqual([]);
      expect(detectCombinedKeybindingConflicts({}, VIM_TRIAGE_KEYS, os)).toEqual([]);
    }
  });

  it("flags cross-store conflicts when a keymapStore chord collides with an app-level chord", () => {
    const macConflicts = detectCombinedKeybindingConflicts(
      {},
      {
        ...DEFAULT_KEYS,
        global: {
          ...DEFAULT_KEYS.global,
          "CmdOrCtrl+Shift+F": "focus.toggle",
        },
      },
      "macos",
    );
    expect(macConflicts).toEqual([
      {
        scope: "app ↔ global",
        chord: "⌘⇧F",
        actions: ["surface.fleet", "focus.toggle"],
      },
    ]);

    const winConflicts = detectCombinedKeybindingConflicts(
      {},
      {
        ...DEFAULT_KEYS,
        diff: {
          ...DEFAULT_KEYS.diff,
          "Alt+Shift+Z": "diff.stage_line",
        },
      },
      "windows",
    );
    expect(winConflicts).toEqual([
      {
        scope: "app ↔ diff",
        chord: "Alt+Shift+Z",
        actions: ["zen.toggle", "diff.stage_line"],
      },
    ]);
  });

  it("flags cross-store conflicts when an app override collides with a keymapStore chord", () => {
    const conflicts = detectCombinedKeybindingConflicts(
      { "surface.fleet": "⌘]" },
      DEFAULT_KEYS,
      "macos",
    );
    expect(conflicts).toEqual([
      {
        scope: "app ↔ global",
        chord: "⌘]",
        actions: ["surface.fleet", "agent.next"],
      },
    ]);
  });
});
