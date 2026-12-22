// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { isThirdLevelShift, terminalTakesKeydown } from "./textInput";

const CODES: Record<string, number> = { Enter: 13, Tab: 9, Escape: 27, Backspace: 8, ArrowUp: 38, F5: 116 };
function down(key: string, held: Partial<Record<"ctrlKey" | "altKey" | "metaKey" | "shiftKey", boolean>> = {}, code = key.length === 1 ? `Key${key.toUpperCase()}` : key) {
  return {
    type: "keydown", key, code, keyCode: CODES[key] ?? key.toUpperCase().charCodeAt(0),
    ctrlKey: false, altKey: false, metaKey: false, shiftKey: false, isComposing: false, getModifierState: () => false, ...held,
  } as unknown as KeyboardEvent;
}
const takes = (event: KeyboardEvent, mac = true, metaIsAlt = false) => terminalTakesKeydown(event, mac, metaIsAlt);

describe("which keydowns the terminal encodes itself", () => {
  it("takes named keys and Ctrl with a letter", () => {
    for (const key of ["Enter", "Tab", "Escape", "Backspace", "ArrowUp", "F5"]) expect(takes(down(key)), key).toBe(true);
    expect(takes(down("c", { ctrlKey: true }))).toBe(true);
  });

  it("leaves capitals and modifiers to the keypress, which knows the layout", () => {
    expect(takes(down("A", { shiftKey: true }))).toBe(false);
    expect(takes(down("Shift", { shiftKey: true }))).toBe(false);
  });

  it("leaves Command shortcuts to the app, but takes Command with an arrow", () => {
    expect(takes(down("c", { metaKey: true }))).toBe(false);
    expect(takes(down("Enter", { metaKey: true }))).toBe(false);
    expect(takes(down("ArrowUp", { metaKey: true }))).toBe(true);
  });

  it("lets Option type its character on a Mac unless Option is Meta", () => {
    const optionL = down("@", { altKey: true }, "KeyL");
    expect(isThirdLevelShift(optionL, true, false)).toBe(true);
    expect(takes(optionL)).toBe(false);
    expect(takes(optionL, true, true)).toBe(true);
    expect(takes(down("Enter", { altKey: true }))).toBe(true);
  });

  it("lets AltGr type its character off the Mac, and takes Alt as Meta", () => {
    expect(takes(down("@", { altKey: true, ctrlKey: true }, "KeyQ"), false)).toBe(false);
    expect(takes(down("f", { altKey: true }), false)).toBe(true);
  });
});
