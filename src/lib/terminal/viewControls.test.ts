import { describe, expect, it } from "vitest";
import {
  agentPromptKeymap,
  clampTerminalFontSize,
  clampTerminalLineHeight,
  clampTerminalMinimumContrastRatio,
  clampTerminalScrollback,
  commandJumpChord,
  hasRenderedBox,
  isTerminalAnsiPreset,
  isTerminalCursorStyle,
  macLineEditing,
  macOptionOptions,
  spawnGridSize,
  terminalScrollbackFor,
  terminalSearchSummary,
  terminalViewChord,
  TERMINAL_AGENT_SCROLLBACK_DEFAULT,
  TERMINAL_CONTRAST_DEFAULT,
  TERMINAL_LINE_HEIGHT_DEFAULT,
  TERMINAL_SCROLLBACK_DEFAULT,
} from "./viewControls";
import { initialState, openTab, terminalTabDestination } from "./tabs";

const key = (key: string, mods = {}) => ({ key, metaKey: false, ctrlKey: false, altKey: false, shiftKey: false, ...mods });

describe("terminal view controls", () => {
  it("keeps shell editing, IME and application chords intact", () => {
    for (const event of [key("f", { ctrlKey: true }), key("k", { metaKey: true }), key("c", { ctrlKey: true }), key("f", { metaKey: true, altKey: true }), key("f", { metaKey: true, isComposing: true }), key("f", { metaKey: true, keyCode: 229 }), key("f", { metaKey: true, ctrlKey: true }), key("f")]) {
      expect(terminalViewChord(event)).toBeNull();
    }
  });

  it("finds and zooms with Command or Control+Shift", () => {
    for (const mods of [{ metaKey: true }, { ctrlKey: true, shiftKey: true }]) {
      expect(terminalViewChord(key("F", mods))).toBe("find");
      for (const plus of ["=", "+"]) expect(terminalViewChord(key(plus, mods))).toBe("zoom-in");
      for (const minus of ["-", "_"]) expect(terminalViewChord(key(minus, mods))).toBe("zoom-out");
      for (const zero of ["0", ")"]) expect(terminalViewChord(key(zero, mods))).toBe("zoom-reset");
    }
  });

  it("leaves Control+Shift to the shell on macOS, where Ctrl+Shift+- is readline's undo", () => {
    for (const k of ["F", "=", "+", "-", "_", "0", ")"]) {
      expect(terminalViewChord(key(k, { ctrlKey: true, shiftKey: true }), "macos")).toBeNull();
    }
    expect(terminalViewChord(key("F", { metaKey: true }), "macos")).toBe("find");
    expect(terminalViewChord(key("-", { metaKey: true }), "macos")).toBe("zoom-out");
    for (const os of ["windows", "linux", "unknown"]) {
      expect(terminalViewChord(key("_", { ctrlKey: true, shiftKey: true }), os)).toBe("zoom-out");
    }
  });

  it("maps the Mac line-editing keys at a shell prompt", () => {
    const at = (k: string, mods = {}) => macLineEditing(key(k, mods), "macos", false);
    expect(at("ArrowLeft", { metaKey: true })).toBe("\x01");
    expect(at("ArrowRight", { metaKey: true })).toBe("\x05");
    expect(at("Backspace", { metaKey: true })).toBe("\x15");
    expect(at("ArrowLeft", { altKey: true })).toBe("\x1bb");
    expect(at("ArrowRight", { altKey: true })).toBe("\x1bf");
  });

  it("leaves every other key, platform, screen and composition alone", () => {
    const left = key("ArrowLeft", { metaKey: true });
    expect(macLineEditing(left, "windows", false)).toBeNull();
    expect(macLineEditing(left, "linux", false)).toBeNull();
    expect(macLineEditing(left, undefined, false)).toBeNull();
    expect(macLineEditing(left, "macos", true)).toBeNull();
    expect(macLineEditing({ ...left, isComposing: true }, "macos", false)).toBeNull();
    expect(macLineEditing({ ...left, keyCode: 229 }, "macos", false)).toBeNull();
    for (const mods of [{ metaKey: true, shiftKey: true }, { metaKey: true, ctrlKey: true }, { metaKey: true, altKey: true }, {}]) {
      expect(macLineEditing(key("ArrowLeft", mods), "macos", false)).toBeNull();
    }
    for (const k of ["ArrowUp", "ArrowDown", "a", "Delete", "Enter"]) {
      expect(macLineEditing(key(k, { metaKey: true }), "macos", false)).toBeNull();
    }
    expect(macLineEditing(key("Backspace", { altKey: true }), "macos", false)).toBeNull();
  });

  it("opens a PTY at a whole, finite size even when a hidden tab measures NaN", () => {
    expect(spawnGridSize(undefined)).toEqual({ rows: 24, cols: 80 });
    expect(spawnGridSize(null)).toEqual({ rows: 24, cols: 80 });
    expect(spawnGridSize({ rows: NaN, cols: NaN })).toEqual({ rows: 24, cols: 80 });
    expect(spawnGridSize({ rows: Infinity, cols: -Infinity })).toEqual({ rows: 24, cols: 80 });
    // The floors are xterm FitAddon's (MINIMUM_ROWS 1, MINIMUM_COLS 2): a 1-row box is a 1-row emulator, so the PTY starts at 1 row too.
    expect(spawnGridSize({ rows: 1, cols: 80 })).toEqual({ rows: 1, cols: 80 });
    expect(spawnGridSize({ rows: 0, cols: 1 })).toEqual({ rows: 1, cols: 2 });
    expect(spawnGridSize({ rows: 40.7, cols: 120.2 })).toEqual({ rows: 40, cols: 120 });
    expect(spawnGridSize({ rows: 1e9, cols: 5000 })).toEqual({ rows: 1000, cols: 1000 });
    expect(JSON.stringify(spawnGridSize({ rows: NaN, cols: 80 }))).toBe('{"rows":24,"cols":80}');
  });

  it("ignores a measurement taken while the terminal has no box", () => {
    // A task agent started with the dock closed measured 6 × 11 and laid its
    // first screen out 11 columns wide.
    expect(spawnGridSize({ rows: 6, cols: 11 }, false)).toEqual({ rows: 24, cols: 80 });
    expect(spawnGridSize({ rows: 50, cols: 200 }, false)).toEqual({ rows: 24, cols: 80 });
    expect(spawnGridSize({ rows: 6, cols: 11 }, true)).toEqual({ rows: 6, cols: 11 });
    const box = (rects: number, width: number, height: number) => ({ getClientRects: () => ({ length: rects }), clientWidth: width, clientHeight: height });
    expect(hasRenderedBox(box(1, 640, 300))).toBe(true);
    expect(hasRenderedBox(box(0, 0, 0))).toBe(false);
    expect(hasRenderedBox(box(1, 640, 0))).toBe(false);
    expect(hasRenderedBox(null)).toBe(false);
  });

  it("bounds text size, including malformed and fractional requests", () => {
    expect([NaN, Infinity, -Infinity].map(clampTerminalFontSize)).toEqual([12, 12, 12]);
    expect([-10, 10, 12.6, 24, 1000].map(clampTerminalFontSize)).toEqual([10, 10, 13, 24, 24]);
  });

  it("clamps line height to 1.0..2.0 and minimum contrast ratio to 1..21", () => {
    expect(clampTerminalLineHeight(0.5)).toBe(1);
    expect(clampTerminalLineHeight(1.346)).toBe(1.35);
    expect(clampTerminalLineHeight(3.5)).toBe(2);
    for (const bad of [Number.NaN, Number.POSITIVE_INFINITY, "1.5", null, undefined]) {
      expect(clampTerminalLineHeight(bad)).toBe(TERMINAL_LINE_HEIGHT_DEFAULT);
    }

    expect(clampTerminalMinimumContrastRatio(0)).toBe(1);
    expect(clampTerminalMinimumContrastRatio(4.54)).toBe(4.5);
    expect(clampTerminalMinimumContrastRatio(99)).toBe(21);
    for (const bad of [Number.NaN, Number.NEGATIVE_INFINITY, "4.5", null, undefined]) {
      expect(clampTerminalMinimumContrastRatio(bad)).toBe(TERMINAL_CONTRAST_DEFAULT);
    }

    expect(isTerminalCursorStyle("block")).toBe(true);
    expect(isTerminalCursorStyle("bar")).toBe(true);
    expect(isTerminalCursorStyle("underline")).toBe(true);
    expect(isTerminalCursorStyle("beam")).toBe(false);

    expect(isTerminalAnsiPreset("theme")).toBe(true);
    expect(isTerminalAnsiPreset("high-contrast")).toBe(true);
    expect(isTerminalAnsiPreset("classic")).toBe(true);
    expect(isTerminalAnsiPreset("solarized")).toBe(false);
  });

  it("keeps scrollback within bounds and falls back for anything unreadable", () => {
    expect([-5, 0, 99, 100, 2500.4, 50_000, 1e9].map((n) => clampTerminalScrollback(n, 5000))).toEqual([
      100, 100, 100, 100, 2500, 50_000, 50_000,
    ]);
    for (const bad of [Number.NaN, Number.POSITIVE_INFINITY, "5000", null, undefined, {}]) {
      expect(clampTerminalScrollback(bad, 1234)).toBe(1234);
    }
  });

  it("gives an agent or task-run session the smaller scrollback, a shell the larger", () => {
    const settings = { terminalScrollback: 8000, terminalAgentScrollback: 700 };
    expect(terminalScrollbackFor({ launcher: "shell" }, settings)).toBe(8000);
    expect(terminalScrollbackFor({ launcher: "claude" }, settings)).toBe(700);
    expect(terminalScrollbackFor({ launcher: "shell", taskRunId: "run-1" }, settings)).toBe(700);
    // A corrupt stored value degrades to the per-kind default, never to the other kind's.
    expect(terminalScrollbackFor({ launcher: "shell" }, { terminalScrollback: Number.NaN, terminalAgentScrollback: 1 })).toBe(
      TERMINAL_SCROLLBACK_DEFAULT,
    );
    expect(terminalScrollbackFor({ launcher: "codex" }, { terminalScrollback: 1, terminalAgentScrollback: Number.NaN })).toBe(
      TERMINAL_AGENT_SCROLLBACK_DEFAULT,
    );
    expect(TERMINAL_AGENT_SCROLLBACK_DEFAULT).toBeLessThan(TERMINAL_SCROLLBACK_DEFAULT);
  });

  it("treats Option as Meta on macOS only", () => {
    expect(macOptionOptions("macos")).toEqual({ macOptionIsMeta: true, macOptionClickForcesSelection: true });
    for (const os of ["linux", "windows", undefined]) {
      expect(macOptionOptions(os)).toEqual({ macOptionIsMeta: false, macOptionClickForcesSelection: false });
    }
  });

  it("leaves Option alone when the setting is off, on every host", () => {
    for (const os of ["macos", "linux", "windows", undefined]) {
      expect(macOptionOptions(os, false)).toEqual({ macOptionIsMeta: false, macOptionClickForcesSelection: false });
    }
    expect(macOptionOptions("macos", true)).toEqual({ macOptionIsMeta: true, macOptionClickForcesSelection: true });
    // Not on macOS, the setting being on changes nothing.
    expect(macOptionOptions("linux", true)).toEqual({ macOptionIsMeta: false, macOptionClickForcesSelection: false });
  });

  it("distinguishes no matches, selection, and capped results", () => {
    expect(terminalSearchSummary(-1, 0)).toBe("No matches");
    expect(terminalSearchSummary(2, 9)).toBe("3 of 9");
    expect(terminalSearchSummary(-1, 9)).toBe("9 matches");
    expect(terminalSearchSummary(-1, 1000)).toBe("1000+ matches");
  });

  it("navigates the strip at both edges without sending arrows to a shell", () => {
    const state = openTab(initialState(), "shell");
    expect(terminalTabDestination(state, "Home")).toBe(state.tabs[0].id);
    expect(terminalTabDestination(state, "End")).toBe(state.tabs[1].id);
    expect(terminalTabDestination(state, "ArrowRight")).toBe(state.tabs[0].id);
    expect(terminalTabDestination(state, "ArrowLeft")).toBe(state.tabs[0].id);
    expect(terminalTabDestination(state, "Enter")).toBeNull();
    expect(terminalTabDestination({ tabs: [], activeId: null }, "Home")).toBeNull();
  });

  it("maps Shift+Enter to ESC CR for multi-line agent prompts without touching plain Enter or vim", () => {
    expect(agentPromptKeymap(key("Enter", { shiftKey: true }), "claude", false)).toBe("\x1b\r");
    expect(agentPromptKeymap(key("Enter", { shiftKey: true }), "agy", true)).toBe("\x1b\r");
    expect(agentPromptKeymap(key("Enter", { shiftKey: true }), "shell", false)).toBe("\x1b\r");
    expect(agentPromptKeymap(key("Enter", { shiftKey: true }), "shell", true)).toBeNull();
    expect(agentPromptKeymap(key("Enter"), "claude", false)).toBeNull();
    expect(agentPromptKeymap(key("Enter", { shiftKey: true, metaKey: true }), "claude", false)).toBeNull();
    expect(agentPromptKeymap(key("Enter", { shiftKey: true, isComposing: true }), "claude", false)).toBeNull();
  });

  it("maps ⌘↑/⌘↓ on macOS and Ctrl+Shift+↑/↓ elsewhere to OSC 133 command jump on the normal buffer", () => {
    expect(commandJumpChord(key("ArrowUp", { metaKey: true }), "macos", false)).toBe("prev");
    expect(commandJumpChord(key("ArrowDown", { metaKey: true }), "macos", false)).toBe("next");
    expect(commandJumpChord(key("ArrowUp", { metaKey: true }), "macos", true)).toBeNull();
    expect(commandJumpChord(key("ArrowUp", { ctrlKey: true, shiftKey: true }), "macos", false)).toBeNull();
    expect(commandJumpChord(key("ArrowUp", { ctrlKey: true, shiftKey: true }), "linux", false)).toBe("prev");
    expect(commandJumpChord(key("ArrowDown", { ctrlKey: true, shiftKey: true }), "windows", false)).toBe("next");
  });

  it("maps copy chords while leaving plain Ctrl+C (SIGINT) untouched", () => {
    expect(terminalViewChord(key("c", { metaKey: true }), "macos")).toBe("copy-selection");
    expect(terminalViewChord(key("C", { metaKey: true, shiftKey: true }), "macos")).toBe("copy-last-output");
    expect(terminalViewChord(key("C", { ctrlKey: true, shiftKey: true }), "macos")).toBeNull();
    expect(terminalViewChord(key("c", { ctrlKey: true }), "macos")).toBeNull();

    for (const os of ["linux", "windows", undefined]) {
      expect(terminalViewChord(key("C", { ctrlKey: true, shiftKey: true }), os)).toBe("copy-selection");
      expect(terminalViewChord(key("c", { ctrlKey: true, altKey: true }), os)).toBe("copy-last-output");
      expect(terminalViewChord(key("c", { ctrlKey: true }), os)).toBeNull();
    }
  });

  it("maps Ctrl+Shift+V to paste on non-macOS hosts while leaving Cmd+V and plain Ctrl+V untouched", () => {
    for (const os of ["linux", "windows", undefined]) {
      expect(terminalViewChord(key("V", { ctrlKey: true, shiftKey: true }), os)).toBe("paste");
      expect(terminalViewChord(key("v", { ctrlKey: true, shiftKey: true }), os)).toBe("paste");
      expect(terminalViewChord(key("v", { ctrlKey: true }), os)).toBeNull();
      expect(terminalViewChord(key("v", { metaKey: true }), os)).toBeNull();
      expect(terminalViewChord(key("V", { metaKey: true, shiftKey: true }), os)).toBeNull();
      expect(terminalViewChord(key("v", { ctrlKey: true, altKey: true }), os)).toBeNull();
      expect(terminalViewChord(key("V", { ctrlKey: true, shiftKey: true, isComposing: true }), os)).toBeNull();
      expect(terminalViewChord(key("V", { ctrlKey: true, shiftKey: true, keyCode: 229 }), os)).toBeNull();
    }

    expect(terminalViewChord(key("V", { ctrlKey: true, shiftKey: true }), "macos")).toBeNull();
    expect(terminalViewChord(key("v", { metaKey: true }), "macos")).toBeNull();
    expect(terminalViewChord(key("V", { metaKey: true, shiftKey: true }), "macos")).toBeNull();
    expect(terminalViewChord(key("v", { ctrlKey: true }), "macos")).toBeNull();
  });
});
