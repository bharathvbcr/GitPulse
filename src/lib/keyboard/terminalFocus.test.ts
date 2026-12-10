import { describe, expect, it } from "vitest";
import {
  createTerminalFocusBridge,
  isEditingElsewhere,
  isTerminalKeyTarget,
  shellOwnsKey,
  type FocusEventTargetLike,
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

function fakeTarget(): FocusEventTargetLike & { emit(type: string, event?: unknown): void; listenerCount(type: string): number } {
  const listeners = new Map<string, Set<(event: unknown) => void>>();
  return {
    addEventListener(type, listener) {
      const set = listeners.get(type) ?? new Set();
      set.add(listener);
      listeners.set(type, set);
    },
    removeEventListener(type, listener) {
      listeners.get(type)?.delete(listener);
    },
    emit(type, event) {
      for (const listener of listeners.get(type) ?? []) listener(event);
    },
    listenerCount(type) {
      return listeners.get(type)?.size ?? 0;
    },
  };
}

describe("createTerminalFocusBridge", () => {
  it("suspends on terminal focusin, stays suspended across intra-terminal moves, and resumes on blur/focusout", () => {
    const doc = fakeTarget();
    const win = fakeTarget();
    const events: boolean[] = [];
    const bridge = createTerminalFocusBridge({
      doc,
      win,
      initialDockOpen: true,
      onChange: (focused) => events.push(focused),
    });

    // Focusing outside the terminal emits nothing (already false).
    doc.emit("focusin", { target: elsewhere });
    expect(events).toEqual([]);

    // Focusing into xterm suspends once; repeated focusin inside xterm is deduplicated.
    doc.emit("focusin", { target: inTerminal });
    doc.emit("focusin", { target: inTerminal });
    expect(events).toEqual([true]);

    // Moving focus between elements inside xterm does not flicker.
    doc.emit("focusout", { target: inTerminal, relatedTarget: inTerminal });
    expect(events).toEqual([true]);

    // Moving focus out of xterm resumes accelerators.
    doc.emit("focusout", { target: inTerminal, relatedTarget: elsewhere });
    expect(events).toEqual([true, false]);

    // Window OS blur while focused in xterm resumes accelerators.
    doc.emit("focusin", { target: inTerminal });
    win.emit("blur");
    expect(events).toEqual([true, false, true, false]);

    bridge.dispose();
    expect(doc.listenerCount("focusin")).toBe(0);
    expect(doc.listenerCount("focusout")).toBe(0);
    expect(win.listenerCount("blur")).toBe(0);
  });

  it("resets suspension when the terminal dock closes and ignores focusin while closed", () => {
    const doc = fakeTarget();
    const win = fakeTarget();
    const events: boolean[] = [];
    const bridge = createTerminalFocusBridge({
      doc,
      win,
      initialDockOpen: false,
      onChange: (focused) => events.push(focused),
    });

    doc.emit("focusin", { target: inTerminal });
    expect(events).toEqual([]);

    bridge.setDockOpen(true);
    doc.emit("focusin", { target: inTerminal });
    expect(events).toEqual([true]);

    bridge.setDockOpen(false);
    expect(events).toEqual([true, false]);

    bridge.dispose();
  });

  it("resumes on dispose if still suspended", () => {
    const doc = fakeTarget();
    const win = fakeTarget();
    const events: boolean[] = [];
    const bridge = createTerminalFocusBridge({
      doc,
      win,
      onChange: (focused) => events.push(focused),
    });

    doc.emit("focusin", { target: inTerminal });
    bridge.dispose();
    expect(events).toEqual([true, false]);
  });
});

