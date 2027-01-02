// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { Terminal as XTerm } from "@xterm/xterm";
import { createEraseGuard } from "./eraseGuard";
import {
  encodeKittyOrModifyOtherKeys,
  installXtermKeyboardProtocols,
} from "./kittyKeyboard";
import { agentPromptKeymap } from "./viewControls";

function makeKeyEvent(
  overrides: Partial<KeyboardEvent> & { key: string; code?: string; type?: "keydown" | "keyup" },
): KeyboardEvent {
  return {
    type: overrides.type ?? "keydown",
    key: overrides.key,
    code: overrides.code ?? (overrides.key.length === 1 ? `Key${overrides.key.toUpperCase()}` : overrides.key),
    keyCode: overrides.keyCode ?? 0,
    shiftKey: false,
    altKey: false,
    ctrlKey: false,
    metaKey: false,
    repeat: false,
    isComposing: false,
    getModifierState: () => false,
    preventDefault: () => {},
    stopPropagation: () => {},
    ...overrides,
  } as unknown as KeyboardEvent;
}

function writeAsync(term: XTerm, data: string): Promise<void> {
  return new Promise((resolve) => term.write(data, resolve));
}

describe("xterm.js Kitty keyboard protocol and modifyOtherKeys fallback", () => {
  it("answers CSI ? u, tracks per-buffer Kitty stacks, and resets on DECSTR/RIS", async () => {
    const term = new XTerm({ cols: 80, rows: 24, allowProposedApi: true });
    const sent: string[] = [];
    term.onData((data) => sent.push(data));
    const proto = installXtermKeyboardProtocols(term);

    await writeAsync(term, "\x1b[?u");
    expect(sent.join("")).toBe("\x1b[?0u");
    sent.length = 0;

    await writeAsync(term, "\x1b[>1u\x1b[?u");
    expect(sent.join("")).toBe("\x1b[?1u");
    expect(proto.getKittyFlags()).toBe(1);
    sent.length = 0;

    await writeAsync(term, "\x1b[>31u\x1b[?u");
    expect(sent.join("")).toBe("\x1b[?31u");
    expect(proto.getKittyFlags()).toBe(31);
    sent.length = 0;

    // Alternate screen has its own stack.
    await writeAsync(term, "\x1b[?1049h\x1b[?u");
    expect(sent.join("")).toBe("\x1b[?0u");
    expect(proto.getKittyFlags()).toBe(0);
    sent.length = 0;

    await writeAsync(term, "\x1b[>5u\x1b[?u");
    expect(sent.join("")).toBe("\x1b[?5u");
    sent.length = 0;

    await writeAsync(term, "\x1b[?1049l\x1b[?u");
    expect(sent.join("")).toBe("\x1b[?31u");
    sent.length = 0;

    // Pop and set modes.
    await writeAsync(term, "\x1b[<1u\x1b[=4;2u\x1b[?u");
    expect(sent.join("")).toBe("\x1b[?5u");
    sent.length = 0;

    // DECSTR resets Kitty stack and modifyOtherKeys.
    await writeAsync(term, "\x1b[>4;2m\x1b[!p\x1b[?u\x1b[?4m");
    expect(sent.join("")).toBe("\x1b[?0u\x1b[>4;0m");
    expect(proto.isEnhancedActive()).toBe(false);

    proto.dispose();
    term.dispose();
  });

  it("encodes all 5 Kitty progressive flags and modifyOtherKeys modes 0/1/2 identically to waylode-term", () => {
    // Flag 1: Disambiguate
    expect(
      encodeKittyOrModifyOtherKeys(makeKeyEvent({ key: "Escape", code: "Escape" }), {
        kittyFlags: 1,
        modifyOtherKeys: 0,
        appCursor: false,
        metaIsAlt: true,
        mac: true,
      }),
    ).toBe("\x1b[27u");

    expect(
      encodeKittyOrModifyOtherKeys(makeKeyEvent({ key: "Enter", code: "Enter", shiftKey: true }), {
        kittyFlags: 1,
        modifyOtherKeys: 0,
        appCursor: false,
        metaIsAlt: true,
        mac: true,
      }),
    ).toBe("\x1b[13;2u");

    expect(
      encodeKittyOrModifyOtherKeys(makeKeyEvent({ key: "i", code: "KeyI", ctrlKey: true }), {
        kittyFlags: 1,
        modifyOtherKeys: 0,
        appCursor: false,
        metaIsAlt: true,
        mac: true,
      }),
    ).toBe("\x1b[105;5u");

    // Flags 1|2|4|8|16 (31): repeat, release, shifted, base layout, text, modifiers.
    expect(
      encodeKittyOrModifyOtherKeys(makeKeyEvent({ key: "A", code: "KeyA", shiftKey: true }), {
        kittyFlags: 31,
        modifyOtherKeys: 0,
        appCursor: false,
        metaIsAlt: true,
        mac: true,
      }),
    ).toBe("\x1b[97:65;2;65u");

    expect(
      encodeKittyOrModifyOtherKeys(makeKeyEvent({ key: "a", code: "KeyA", repeat: true }), {
        kittyFlags: 31,
        modifyOtherKeys: 0,
        appCursor: false,
        metaIsAlt: true,
        mac: true,
      }),
    ).toBe("\x1b[97;1:2;97u");

    expect(
      encodeKittyOrModifyOtherKeys(makeKeyEvent({ type: "keyup", key: "a", code: "KeyA" }), {
        kittyFlags: 31,
        modifyOtherKeys: 0,
        appCursor: false,
        metaIsAlt: true,
        mac: true,
      }),
    ).toBe("\x1b[97;1:3u");

    expect(
      encodeKittyOrModifyOtherKeys(makeKeyEvent({ key: "Shift", code: "ShiftLeft", shiftKey: true }), {
        kittyFlags: 8,
        modifyOtherKeys: 0,
        appCursor: false,
        metaIsAlt: true,
        mac: true,
      }),
    ).toBe("\x1b[57441;2u");

    // modifyOtherKeys mode 2
    expect(
      encodeKittyOrModifyOtherKeys(makeKeyEvent({ key: "Enter", code: "Enter", shiftKey: true }), {
        kittyFlags: 0,
        modifyOtherKeys: 2,
        appCursor: false,
        metaIsAlt: true,
        mac: true,
      }),
    ).toBe("\x1b[27;2;13~");

    expect(
      encodeKittyOrModifyOtherKeys(makeKeyEvent({ key: "i", code: "KeyI", ctrlKey: true }), {
        kittyFlags: 0,
        modifyOtherKeys: 2,
        appCursor: false,
        metaIsAlt: true,
        mac: true,
      }),
    ).toBe("\x1b[27;5;105~");
  });

  it("yields agentPromptKeymap when either Kitty or modifyOtherKeys is active", () => {
    const shiftEnter = makeKeyEvent({ key: "Enter", code: "Enter", shiftKey: true });
    expect(agentPromptKeymap(shiftEnter, "claude", false, false)).toBe("\x1b\r");
    expect(agentPromptKeymap(shiftEnter, "claude", false, true)).toBeNull();
    expect(agentPromptKeymap(shiftEnter, "shell", false, true)).toBeNull();
  });

  it("produces no duplicate writes in eraseGuard when flag 8 or flag 2 is enabled", () => {
    const guard = createEraseGuard();
    // Backspace under enhanced keyboard protocol must let the terminal encode it instead of emitting legacy DEL.
    const bsDown = guard.decide({
      type: "keydown",
      key: "Backspace",
      code: "Backspace",
      keyCode: 8,
      ctrlKey: true,
      enhancedKeyboard: true,
    });
    expect(bsDown.suppress).toBe(false);
    expect(bsDown.send).toBeNull();

    // Subsequent WKWebView tail insert must still be suppressed.
    const tailInsert = guard.decide({
      type: "input",
      inputType: "insertText",
      data: "x",
      enhancedKeyboard: true,
    });
    expect(tailInsert.suppress).toBe(true);
    expect(tailInsert.send).toBeNull();

    // Keyup under flag 2 must not be suppressed so release events reach the terminal.
    const bsUp = guard.decide({
      type: "keyup",
      key: "Backspace",
      code: "Backspace",
      keyCode: 8,
      ctrlKey: true,
      enhancedKeyboard: true,
    });
    expect(bsUp.suppress).toBe(false);
    expect(bsUp.releaseAfterTail).toBe(true);
  });

  it("suppresses duplicate keypress after handling keydown in xterm fallback and skips keyup when flag 2 is off", async () => {
    const term = new XTerm({ cols: 80, rows: 24, allowProposedApi: true });
    const sent: string[] = [];
    term.onData((data) => sent.push(data));
    const proto = installXtermKeyboardProtocols(term);

    await writeAsync(term, "\x1b[>8u");
    const aDown = makeKeyEvent({ key: "a", code: "KeyA", keyCode: 65 });
    const aPress = makeKeyEvent({ key: "a", code: "KeyA", keyCode: 97, type: "keypress" as "keydown" });
    const aUp = makeKeyEvent({ key: "a", code: "KeyA", keyCode: 65, type: "keyup" });

    expect(proto.handleKeyEvent(aDown, true, true)).toBe(true);
    // Subsequent keypress must be consumed without emitting a second write.
    expect(proto.handleKeyEvent(aPress, true, true)).toBe(true);
    // Keyup when flag 2 is off must not emit anything.
    expect(proto.handleKeyEvent(aUp, true, true)).toBe(false);
    expect(sent.join("")).toBe("\x1b[97u");

    // IME composition and dead keys must not be intercepted under flag 8.
    expect(proto.handleKeyEvent(makeKeyEvent({ key: "a", code: "KeyA", isComposing: true }), true, true)).toBe(false);
    expect(proto.handleKeyEvent(makeKeyEvent({ key: "a", code: "KeyA", keyCode: 229 }), true, true)).toBe(false);
    expect(proto.handleKeyEvent(makeKeyEvent({ key: "Dead", code: "KeyE" }), true, true)).toBe(false);

    proto.dispose();
    term.dispose();
  });
});
