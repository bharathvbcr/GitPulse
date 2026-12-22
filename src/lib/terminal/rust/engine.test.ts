// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { columnsOf } from "./engine";

describe("columnsOf", () => {
  it("is null for a row of single cells", () => {
    expect(columnsOf("plain", new Uint8Array())).toEqual({ columns: null, widths: null });
  });

  it("gives each UTF-16 unit the cell its character starts at, and that character's width", () => {
    // a, a wide character, a base with a combining mark, an astral wide character, b
    const text = "a終e\u0301🚀b";
    const cells = Uint8Array.of(1, 2, 1, 0, 2, 1);
    expect(columnsOf(text, cells)).toEqual({
      columns: [1, 2, 4, 4, 5, 5, 7],
      widths: [1, 2, 1, 1, 2, 2, 1],
    });
  });

  it("survives a row that starts with a mark, or lists too few widths", () => {
    expect(columnsOf("\u0301a", Uint8Array.of(0, 1))).toEqual({ columns: [1, 1], widths: [1, 1] });
    expect(columnsOf("ab", Uint8Array.of(1))).toEqual({ columns: [1, 2], widths: [1, 1] });
  });
});
