import { describe, expect, it } from "vitest";
import {
  isEditingElsewhere,
  isTerminalKeyTarget,
  resolveTerminalFocusEscapeAction,
  shellOwnsKey,
  terminalFocusShortcuts,
} from "./terminalFocus";

/** Just enough of an Element: `closest` answers for the selectors given. */
function element(matches: string[]): { closest(selector: string): object | null } {
  return { closest: (selector: string) => (matches.includes(selector) ? {} : null) };
}

const inTerminal = element(["[data-terminal-session] .xterm"]);
const elsewhere = element([]);

describe("keys typed into a terminal", () => {
  it("recognises a terminal's input and nothing else", () => {
    expect(isTerminalKeyTarget(inTerminal)).toBe(true);
    expect(isTerminalKeyTarget(elsewhere)).toBe(false);
    for (const odd of [null, undefined, 42, "x", {}, { closest: "not a function" }]) {
      expect(isTerminalKeyTarget(odd)).toBe(false);
    }
  });

  it("gives Ctrl+K and every other plain Control chord to the shell", () => {
    expect(shellOwnsKey({ target: inTerminal, ctrlKey: true, metaKey: false })).toBe(true);
    expect(shellOwnsKey({ target: inTerminal, ctrlKey: true, metaKey: false, altKey: true })).toBe(true);
  });

  it("leaves Command chords, unmodified keys, and keys outside a terminal to the app", () => {
    expect(shellOwnsKey({ target: inTerminal, ctrlKey: false, metaKey: true })).toBe(false);
    expect(shellOwnsKey({ target: inTerminal, ctrlKey: true, metaKey: true })).toBe(false);
    expect(shellOwnsKey({ target: inTerminal, ctrlKey: false, metaKey: false })).toBe(false);
    expect(shellOwnsKey({ target: elsewhere, ctrlKey: true, metaKey: false })).toBe(false);
    expect(shellOwnsKey({ ctrlKey: true, metaKey: false })).toBe(false);
  });
});

describe("a session that starts while the user types elsewhere", () => {
  const host = { contains: (node: unknown) => node === inside };
  const inside = { tagName: "TEXTAREA" };
  it("does not take focus from a field outside the terminal", () => {
    expect(isEditingElsewhere({ tagName: "INPUT" }, host)).toBe(true);
    expect(isEditingElsewhere({ tagName: "select" }, host)).toBe(true);
    expect(isEditingElsewhere({ tagName: "DIV", isContentEditable: true }, host)).toBe(true);
  });
  it("takes focus from the page, a button, or its own input", () => {
    expect(isEditingElsewhere(inside, host)).toBe(false);
    expect(isEditingElsewhere({ tagName: "BODY" }, host)).toBe(false);
    expect(isEditingElsewhere({ tagName: "BUTTON" }, host)).toBe(false);
    expect(isEditingElsewhere(null, host)).toBe(false);
    expect(isEditingElsewhere({ tagName: "INPUT" }, null)).toBe(true);
  });
});

describe("terminal focus escape mode (WCAG 2.1.2 / G21)", () => {
  const keyEvent = (
    key: string,
    overrides: Partial<{
      type: string;
      code: string;
      ctrlKey: boolean;
      metaKey: boolean;
      altKey: boolean;
      shiftKey: boolean;
      isComposing: boolean;
    }> = {},
  ) => ({
    type: "keydown",
    key,
    code: overrides.code ?? "",
    ctrlKey: false,
    metaKey: false,
    altKey: false,
    shiftKey: false,
    isComposing: false,
    ...overrides,
  });

  it("preserves unmodified Tab, Shift+Tab, Escape, and Ctrl+C for the PTY when Tab-moves-focus is off", () => {
    for (const os of ["macos", "linux", "windows"] as const) {
      expect(resolveTerminalFocusEscapeAction(keyEvent("Tab"), { tabMovesFocus: false, os })).toBeNull();
      expect(resolveTerminalFocusEscapeAction(keyEvent("Tab", { shiftKey: true }), { tabMovesFocus: false, os })).toBeNull();
      expect(resolveTerminalFocusEscapeAction(keyEvent("Escape"), { tabMovesFocus: false, os })).toBeNull();
      expect(resolveTerminalFocusEscapeAction(keyEvent("c", { ctrlKey: true, code: "KeyC" }), { tabMovesFocus: false, os })).toBeNull();
    }
  });

  it("toggles Tab-moves-focus mode on Ctrl+M across all platforms and respects rebinding", () => {
    for (const os of ["macos", "linux", "windows"] as const) {
      expect(
        resolveTerminalFocusEscapeAction(keyEvent("m", { ctrlKey: true, code: "KeyM" }), { tabMovesFocus: false, os }),
      ).toBe("toggle-tab-focus");
    }
    const overrides = { "terminal.toggleTabFocus": "Ctrl+Shift+M" };
    expect(
      resolveTerminalFocusEscapeAction(keyEvent("m", { ctrlKey: true, code: "KeyM" }), {
        tabMovesFocus: false,
        os: "linux",
        keymapOverrides: overrides,
      }),
    ).toBeNull();
    expect(
      resolveTerminalFocusEscapeAction(keyEvent("M", { ctrlKey: true, shiftKey: true, code: "KeyM" }), {
        tabMovesFocus: false,
        os: "linux",
        keymapOverrides: overrides,
      }),
    ).toBe("toggle-tab-focus");
  });

  it("passes Tab and Shift+Tab through to browser focus navigation when Tab-moves-focus mode is on", () => {
    expect(resolveTerminalFocusEscapeAction(keyEvent("Tab"), { tabMovesFocus: true, os: "linux" })).toBe("passthrough-tab");
    expect(
      resolveTerminalFocusEscapeAction(keyEvent("Tab", { shiftKey: true }), { tabMovesFocus: true, os: "macos" }),
    ).toBe("passthrough-tab");
    expect(
      resolveTerminalFocusEscapeAction(keyEvent("Tab", { ctrlKey: true }), { tabMovesFocus: true, os: "linux" }),
    ).toBeNull();
  });

  it("exits terminal focus on Shift+Escape without intercepting bare Escape", () => {
    for (const os of ["macos", "linux", "windows"] as const) {
      expect(
        resolveTerminalFocusEscapeAction(keyEvent("Escape", { shiftKey: true, code: "Escape" }), {
          tabMovesFocus: false,
          os,
        }),
      ).toBe("exit-focus");
      expect(
        resolveTerminalFocusEscapeAction(keyEvent("Escape", { code: "Escape" }), { tabMovesFocus: true, os }),
      ).toBeNull();
    }
  });

  it("formats platform-aware shortcut labels for hints and aria-describedby", () => {
    expect(terminalFocusShortcuts("linux")).toEqual({
      exitFocus: "Shift+Escape",
      toggleTabFocus: "Ctrl+M",
      toggleDock: "Ctrl+`",
    });
    expect(terminalFocusShortcuts("macos")).toEqual({
      exitFocus: "⇧Esc",
      toggleTabFocus: "⌃M",
      toggleDock: "⌃`",
    });
  });
});

