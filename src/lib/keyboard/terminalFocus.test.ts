import { describe, expect, it } from "vitest";
import {
  isEditingElsewhere,
  isTerminalKeyTarget,
  shellOwnsKey,
  shouldPreserveFocusOnPanePointerDown,
  shouldPreserveFocusOnReveal,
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

describe("reveal focus guard", () => {
  const composerTextarea = { tagName: "TEXTAREA", closest: () => null };
  const composerSendButton = { tagName: "BUTTON", closest: () => null };
  const findInput = { tagName: "INPUT", closest: () => null };
  const roleButton = {
    tagName: "SPAN",
    closest: (selector: string) => (selector.includes('[role="button"]') ? {} : null),
  };
  const ownXtermTextarea = {
    tagName: "TEXTAREA",
    closest: (selector: string) => (selector === "[data-terminal-session] .xterm" ? {} : null),
  };
  const emptyPaneDiv = { tagName: "DIV", closest: () => null };
  const insideNodes = new Set<unknown>([
    composerTextarea,
    composerSendButton,
    findInput,
    roleButton,
    ownXtermTextarea,
    emptyPaneDiv,
  ]);
  const sessionRoot = { contains: (node: unknown) => insideNodes.has(node) };

  const otherPaneXtermTextarea = {
    tagName: "TEXTAREA",
    closest: (selector: string) => (selector === "[data-terminal-session] .xterm" ? {} : null),
  };
  const externalSearchInput = { tagName: "INPUT", closest: () => null };
  const externalContentEditable = { tagName: "DIV", isContentEditable: true, closest: () => null };
  const externalTabButton = { tagName: "BUTTON", closest: () => null };
  const body = { tagName: "BODY", closest: () => null };

  it("preserves focus on interactive controls already inside the session root", () => {
    expect(shouldPreserveFocusOnReveal(composerTextarea, sessionRoot)).toBe(true);
    expect(shouldPreserveFocusOnReveal(composerSendButton, sessionRoot)).toBe(true);
    expect(shouldPreserveFocusOnReveal(findInput, sessionRoot)).toBe(true);
    expect(shouldPreserveFocusOnReveal(roleButton, sessionRoot)).toBe(true);
    expect(shouldPreserveFocusOnReveal(ownXtermTextarea, sessionRoot)).toBe(true);
  });

  it("preserves focus on external editable fields outside .xterm (e.g. repo switch while typing)", () => {
    expect(shouldPreserveFocusOnReveal(externalSearchInput, sessionRoot)).toBe(true);
    expect(shouldPreserveFocusOnReveal(externalContentEditable, sessionRoot)).toBe(true);
    expect(shouldPreserveFocusOnReveal(externalSearchInput, null)).toBe(true);
  });

  it("allows focus to move when switching from another pane's .xterm, a tab button, or empty pane space", () => {
    expect(shouldPreserveFocusOnReveal(otherPaneXtermTextarea, sessionRoot)).toBe(false);
    expect(shouldPreserveFocusOnReveal(externalTabButton, sessionRoot)).toBe(false);
    expect(shouldPreserveFocusOnReveal(emptyPaneDiv, sessionRoot)).toBe(false);
    expect(shouldPreserveFocusOnReveal(body, sessionRoot)).toBe(false);
    expect(shouldPreserveFocusOnReveal(null, sessionRoot)).toBe(false);
  });

  it("preserves pointerdown focus on interactive controls and .xterm canvas, but not empty pane space", () => {
    expect(shouldPreserveFocusOnPanePointerDown(composerTextarea)).toBe(true);
    expect(shouldPreserveFocusOnPanePointerDown(composerSendButton)).toBe(true);
    expect(shouldPreserveFocusOnPanePointerDown(roleButton)).toBe(true);
    expect(shouldPreserveFocusOnPanePointerDown(inTerminal)).toBe(true);
    expect(shouldPreserveFocusOnPanePointerDown(emptyPaneDiv)).toBe(false);
    expect(shouldPreserveFocusOnPanePointerDown(elsewhere)).toBe(false);
    expect(shouldPreserveFocusOnPanePointerDown(null)).toBe(false);
  });
});
