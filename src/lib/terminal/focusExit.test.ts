import { describe, expect, it } from "vitest";
import {
  DOUBLE_ESCAPE_WINDOW_MS,
  createTerminalFocusExitTracker,
  type FocusExitKeyEvent,
} from "./focusExit";

function keyEvent(overrides: Partial<FocusExitKeyEvent> & { key: string }): FocusExitKeyEvent {
  return {
    shiftKey: false,
    ctrlKey: false,
    metaKey: false,
    altKey: false,
    repeat: false,
    isComposing: false,
    ...overrides,
  };
}

describe("createTerminalFocusExitTracker", () => {
  it("exits immediately on unmodified Shift+Tab", () => {
    const tracker = createTerminalFocusExitTracker();
    expect(tracker.shouldExit(keyEvent({ key: "Tab", shiftKey: true }), 100)).toBe(true);
  });

  it("does not exit on unmodified Tab so shell completion still works", () => {
    const tracker = createTerminalFocusExitTracker();
    expect(tracker.shouldExit(keyEvent({ key: "Tab" }), 100)).toBe(false);
  });

  it("does not exit on modified Shift+Tab chords like Ctrl+Shift+Tab", () => {
    const tracker = createTerminalFocusExitTracker();
    expect(tracker.shouldExit(keyEvent({ key: "Tab", shiftKey: true, ctrlKey: true }), 100)).toBe(false);
    expect(tracker.shouldExit(keyEvent({ key: "Tab", shiftKey: true, metaKey: true }), 120)).toBe(false);
    expect(tracker.shouldExit(keyEvent({ key: "Tab", shiftKey: true, altKey: true }), 140)).toBe(false);
  });

  it("preserves a single Escape and exits on a second Escape within 400 ms", () => {
    const tracker = createTerminalFocusExitTracker();
    expect(tracker.shouldExit(keyEvent({ key: "Escape" }), 1000)).toBe(false);
    expect(tracker.shouldExit(keyEvent({ key: "Escape" }), 1000 + DOUBLE_ESCAPE_WINDOW_MS)).toBe(true);
    // A third Escape starts a fresh single-Escape sequence.
    expect(tracker.shouldExit(keyEvent({ key: "Escape" }), 1000 + DOUBLE_ESCAPE_WINDOW_MS + 50)).toBe(false);
  });

  it("does not exit when two Escapes are more than 400 ms apart", () => {
    const tracker = createTerminalFocusExitTracker();
    expect(tracker.shouldExit(keyEvent({ key: "Escape" }), 1000)).toBe(false);
    expect(tracker.shouldExit(keyEvent({ key: "Escape" }), 1000 + DOUBLE_ESCAPE_WINDOW_MS + 1)).toBe(false);
  });

  it("resets pending Escape when another key is pressed in between", () => {
    const tracker = createTerminalFocusExitTracker();
    expect(tracker.shouldExit(keyEvent({ key: "Escape" }), 1000)).toBe(false);
    expect(tracker.shouldExit(keyEvent({ key: "a" }), 1100)).toBe(false);
    expect(tracker.shouldExit(keyEvent({ key: "Escape" }), 1200)).toBe(false);
  });

  it("ignores repeated Escape keydowns and IME composition", () => {
    const tracker = createTerminalFocusExitTracker();
    expect(tracker.shouldExit(keyEvent({ key: "Escape" }), 1000)).toBe(false);
    expect(tracker.shouldExit(keyEvent({ key: "Escape", repeat: true }), 1050)).toBe(false);
    expect(tracker.shouldExit(keyEvent({ key: "Escape", isComposing: true }), 1100)).toBe(false);
    expect(tracker.shouldExit(keyEvent({ key: "Tab", shiftKey: true, isComposing: true }), 1150)).toBe(false);
  });

  it("clears pending Escape state on reset()", () => {
    const tracker = createTerminalFocusExitTracker();
    expect(tracker.shouldExit(keyEvent({ key: "Escape" }), 1000)).toBe(false);
    tracker.reset();
    expect(tracker.shouldExit(keyEvent({ key: "Escape" }), 1100)).toBe(false);
  });
});
