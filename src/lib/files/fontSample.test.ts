// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { fontSample } from "./fontSample";

/** A font holding `glyphs`, each 50 wide; the fallbacks are 60 and 45. */
const holding = (glyphs: RegExp) => (font: string, text: string) =>
  [...text].reduce(
    (width, c) => width + (glyphs.test(c) ? 50 : font.includes("monospace") ? 60 : 45),
    0,
  );

describe("fontSample", () => {
  it("shows every line for a font that has it all", () => {
    const { title, lines } = fontSample("full", holding(/./u));
    expect(title).toBe("The quick brown fox jumps over the lazy dog");
    expect(lines).toHaveLength(5);
  });

  it("shows a capitals-only font in capitals, with a missing space no obstacle", () => {
    const { title, lines } = fontSample("caps", holding(/[A-Z0-9]/));
    expect(title).toBe("THE QUICK BROWN FOX JUMPS OVER THE LAZY DOG");
    expect(lines).toEqual(["ABCDEFGHIJKLMNOPQRSTUVWXYZ", "0123456789"]);
  });

  it("shows nothing for an icon font", () => {
    expect(fontSample("icons", holding(/\u2022/))).toEqual({ title: null, lines: [] });
  });
});
