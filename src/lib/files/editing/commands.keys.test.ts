// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { UNIFIED_ACTION_CATALOG } from "../../keyboard/keymap";
import { commandForKey, EDITOR_COMMANDS } from "./commands";

const press = (key: string, code: string, mods = "") => ({
  key,
  code,
  metaKey: mods.includes("m"),
  ctrlKey: mods.includes("c"),
  altKey: mods.includes("a"),
  shiftKey: mods.includes("s"),
});

describe("commandForKey", () => {
  it("reads each host's own modifier", () => {
    expect(commandForKey(press("/", "Slash", "m"), true)).toBe("line-comment");
    expect(commandForKey(press("/", "Slash", "c"), true)).toBeNull();
    expect(commandForKey(press("/", "Slash", "c"), false)).toBe("line-comment");
    // A layout where the slash is a shifted 7.
    expect(commandForKey(press("/", "Digit7", "cs"), false)).toBe("line-comment");
  });

  it("matches Option letters by key position, since a Mac types a character there", () => {
    expect(commandForKey(press("Å", "KeyA", "as"), true)).toBe("block-comment");
    expect(commandForKey(press("Ò", "KeyL", "as"), true)).toBe("select-line");
  });

  it("moves and copies lines", () => {
    expect(commandForKey(press("ArrowUp", "ArrowUp", "a"), true)).toBe("move-up");
    expect(commandForKey(press("ArrowDown", "ArrowDown", "as"), false)).toBe("copy-down");
    expect(commandForKey(press("ArrowDown", "ArrowDown"), false)).toBeNull();
  });

  it("does not take AltGr, which types a bracket on many layouts", () => {
    expect(commandForKey(press("]", "Digit9", "ca"), false)).toBeNull();
  });

  it("leaves the app's own send, save, find and fetch chords alone", () => {
    for (const [key, code, mods] of [["l", "KeyL", ""], ["l", "KeyL", "s"], ["l", "KeyL", "a"], ["s", "KeyS", ""], ["f", "KeyF", ""], ["g", "KeyG", ""], ["k", "KeyK", "s"]]) {
      expect(commandForKey(press(key, code, `m${mods}`), true), `${mods}+${key}`).toBeNull();
      expect(commandForKey(press(key, code, `c${mods}`), false), `${mods}+${key}`).toBeNull();
    }
  });

  it("never uses a chord the native menu owns: the menu would act before the editor", () => {
    const native = UNIFIED_ACTION_CATALOG.filter((spec) => spec.nativeMenuId).map((spec) => spec.defaultMac);
    expect(native.length).toBeGreaterThan(0);
    for (const command of EDITOR_COMMANDS) expect(native).not.toContain(command.keys);
  });
});
