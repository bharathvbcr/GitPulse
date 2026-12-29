// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import table from "../../../scripts/fixtures/unseen-cases.json";
import { unseenCharacters, unseenNotice, withUnseenWrittenOut, writtenOut } from "./unseenCharacters";

describe("characters nobody can see", () => {
  it.each(table.cases)("judges $name", ({ line, first }) => {
    expect(unseenCharacters([line])[0] ?? null).toBe(first === null ? null : `U+${first}`);
  });

  it("names each one once, over all the lines", () => {
    expect(unseenCharacters(["a\u202Eb", "c", "\u200B\u202E"])).toEqual(["U+202E", "U+200B"]);
  });

  it("writes them out over several lines and keeps the line breaks and tabs", () => {
    expect(writtenOut("a\u202e\n\tb\u200b\n")).toBe("a\\u{202e}\n\tb\\u{200b}\n");
    expect(writtenOut("a\r\nb")).toBe("a\\u{d}\nb");
    // The rule for one line holds in each: these words need their joiner, and still get it written out.
    expect(writtenOut("\u0645\u06cc\u200c\u062e\u0648\u0627\u0647\u0645")).toContain("\\u{200c}");
    for (const plain of ["", "\u05e9\u05dc\u05d5\u05dd", "\u{1f469}\u200d\u{1f467}", "a\n\n\tb"]) expect(writtenOut(plain)).toBe(plain);
  });

  it("names them in one line, a few at most", () => {
    expect(unseenNotice(["a\n\tb", ""])).toBeNull();
    expect(unseenNotice(["a\u202e\nb\u200b"])).toContain("(U+202E, U+200B)");
    expect(unseenNotice(["\u200b\u200c\u202d\u202e\u2066"])).toContain("(U+200B, U+200C, U+202D and 2 more)");
  });

  it("writes them out in place and leaves the rest as it is", () => {
    expect(withUnseenWrittenOut("\ta\u202Eb\u{E0041}")).toEqual([
      { text: "\ta", unseen: false },
      { text: "\\u{202e}", unseen: true },
      { text: "b", unseen: false },
      { text: "\\u{e0041}", unseen: true },
    ]);
    const family = "\u{1F469}\u200D\u{1F467}";
    expect(withUnseenWrittenOut(family)).toEqual([{ text: family, unseen: false }]);
    expect(withUnseenWrittenOut("")).toEqual([]);
  });
});
