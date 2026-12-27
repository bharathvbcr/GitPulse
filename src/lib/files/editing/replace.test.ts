// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { findMatches } from "../../text/lineSearch";
import { applyEdit } from "./textEdit";
import { MAX_REPLACEMENTS, replaceAll, replaceMatch } from "./replace";

const all = (text: string, query: string, template: string, options = {}) => {
  const state = { text, selectionStart: 0, selectionEnd: 0 };
  const result = replaceAll(state, query, template, options);
  return { ...result, text: result.edit ? applyEdit(state, result.edit).text : text };
};

describe("replaceAll", () => {
  it("replaces what the find bar counts, literally unless asked", () => {
    expect(all("a.b a.b\naxb", "a.b", "$1")).toMatchObject({ text: "$1 $1\naxb", count: 2, truncated: false });
    expect(all("Foo foo", "foo", "x", { caseSensitive: true }).text).toBe("Foo x");
  });

  it("fills in groups, names, the whole match and escapes", () => {
    const options = { regex: true };
    expect(all("ab-cd", "(\\w+)-(\\w+)", "$2-$1", options).text).toBe("cd-ab");
    expect(all("ab", "(?<x>a)b", "[$<x>|$&|$$1|$9]", options).text).toBe("[a|ab|$1|$9]");
    expect(all("ab", "(a)b", "$10\\n\\t\\\\n", options).text).toBe("a0\n\t\\n");
    expect(all("ac", "(a)(b)?c", "$1$2.", options).text).toBe("a.");
  });

  it("sees the whole line, so a lookbehind still holds", () => {
    expect(all("ab cb", "(?<=a)(b)", "<$1>", { regex: true }).text).toBe("a<b> cb");
  });

  it("does nothing for a pattern the search refuses, and does not loop on an empty match", () => {
    expect(all("aaaa", "(a+)+", "x", { regex: true })).toMatchObject({ edit: null, count: 0 });
    expect(all("abc", "x*", "-", { regex: true })).toMatchObject({ count: 0 });
  });

  it("says when a bound stopped it", () => {
    const result = all("aaaaa", "a", "b", { maxMatches: 3 });
    expect(result).toMatchObject({ text: "bbbaa", count: 3, truncated: true });
    expect(MAX_REPLACEMENTS).toBe(100_000);
  });
});

describe("replaceMatch", () => {
  it("replaces one match and leaves the caret after it", () => {
    const text = "x\nfoo foo";
    const lines = text.split("\n");
    const match = findMatches(lines, "f(oo)", { regex: true }).matches[1];
    const edit = replaceMatch(text, lines, match, "f(oo)", "b$1!", { regex: true })!;
    expect(applyEdit({ text, selectionStart: 0, selectionEnd: 0 }, edit)).toEqual({
      text: "x\nfoo boo!",
      selectionStart: 10,
      selectionEnd: 10,
    });
  });

  it("refuses a match the text no longer has", () => {
    expect(replaceMatch("bar", ["foo"], { lineIndex: 0, colStart: 0, length: 3 }, "foo", "x", {})).toBeNull();
  });
});
