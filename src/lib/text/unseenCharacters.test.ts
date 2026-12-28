// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import table from "../../../scripts/fixtures/unseen-cases.json";
import { unseenCharacters, withUnseenWrittenOut } from "./unseenCharacters";

describe("characters nobody can see", () => {
  it.each(table.cases)("judges $name", ({ line, first }) => {
    expect(unseenCharacters([line])[0] ?? null).toBe(first === null ? null : `U+${first}`);
  });

  it("names each one once, over all the lines", () => {
    expect(unseenCharacters(["a\u202Eb", "c", "\u200B\u202E"])).toEqual(["U+202E", "U+200B"]);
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
