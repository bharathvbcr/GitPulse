// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { parseGraphFilterTokens, toggleFilterFlag } from "./graphFilterTokens";

describe("toggleFilterFlag with a wanted state", () => {
  const query = 'author:"Jane Doe" no-merges  oauth';

  it("does not add a flag that is already there, nor touch the rest", () => {
    expect(toggleFilterFlag(query, "no-merges", true)).toBe('author:"Jane Doe" no-merges oauth');
    expect(toggleFilterFlag(toggleFilterFlag("oauth", "no-merges", true), "no-merges", true)).toBe("oauth no-merges");
  });

  it("ends in the state that was asked for, from either side", () => {
    for (const from of [query, "oauth", ""]) {
      for (const wanted of [true, false]) {
        expect(parseGraphFilterTokens(toggleFilterFlag(from, "no-merges", wanted)).noMerges).toBe(wanted);
      }
    }
  });
});
