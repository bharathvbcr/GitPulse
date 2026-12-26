// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { createCarryIndex, tokenizeLineWithCarry } from "../syntaxHighlight";
import { AGENT_MESSAGE_MAX_BYTES } from "../../workbench/sendToAgent";
import { composeEditRequest } from "./agentEdit";
import { foldRanges, foldsHiding, rowOfLine, visibleLines } from "./folding";
import { createIncrementalCarry } from "./incrementalCarry";
import { matchScore, suggestions, WORD_SCAN_CHARS, wordBefore } from "./suggest";

const snippet = (name: string, ...prefixes: string[]) => ({ name, prefixes, body: "", description: "", languages: [] });

describe("suggestions", () => {
  it("offers matching snippets ahead of words, best match first", () => {
    const text = "function forward() {}\nfo";
    const { items, total } = suggestions(text, text.length, [snippet("For Loop", "for"), snippet("If", "if")]);
    expect(items.map((item) => [item.kind, item.label])).toEqual([["snippet", "for"], ["word", "forward"], ["word", "function"]]);
    expect(items[0].from).toBe(text.length - 2);
    expect(total).toBe(3);
  });

  it("never offers the word being typed, but does offer one that differs in case", () => {
    expect(suggestions("alpha alp", 9, []).items.map((i) => i.label)).toEqual(["alpha"]);
    expect(suggestions("alpha", 5, []).items).toEqual([]);
    expect(suggestions("Alpha alpha", 11, []).items.map((i) => i.label)).toEqual(["Alpha"]);
    // The caret is inside this one.
    expect(suggestions("alphabet", 3, []).items).toEqual([]);
  });

  it("matches a prefix that is not a word on everything typed", () => {
    const { items } = suggestions("x !do", 5, [snippet("Doctype", "!doctype")]);
    expect(items[0]).toMatchObject({ label: "!doctype", from: 2 });
  });

  it("counts what it does not show and says when the file was only partly read", () => {
    const text = `${Array.from({ length: 80 }, (_, i) => `item${i}x`).join(" ")} it`;
    expect(suggestions(text, text.length, [])).toMatchObject({ total: 80, partial: false });
    expect(suggestions(text, text.length, []).items).toHaveLength(50);
    expect(suggestions("word ".repeat(WORD_SCAN_CHARS / 4), 0, []).partial).toBe(true);
  });

  it("scores an exact case above any case above letters in order", () => {
    expect(["for", "FOR", "fxoxr", "xfor"].map((c) => matchScore(c, "for"))).toEqual([4, 3, 2, 0]);
    expect(wordBefore("a.größe", 7)).toBe("größe");
  });
});

describe("folding", () => {
  const lines = ["a {", "  b {", "    c", "", "  }", "}", "", "d"];
  const ranges = foldRanges(lines);

  it("folds what sits deeper and leaves the closing bracket and trailing blanks", () => {
    expect([...ranges.values()].sort((a, b) => a.start - b.start)).toEqual([{ start: 0, end: 4 }, { start: 1, end: 2 }]);
  });

  it("maps lines to rows and back", () => {
    expect(visibleLines(lines.length, ranges, new Set())).toBeNull();
    const visible = visibleLines(lines.length, ranges, new Set([0]))!;
    expect(visible).toEqual([0, 5, 6, 7]);
    expect(rowOfLine(visible, 7)).toBe(3);
    expect(rowOfLine(visible, 2)).toBe(0);
    expect(rowOfLine(null, 6)).toBe(6);
  });

  it("names the folds a hidden line is under, so a hit can be shown", () => {
    expect(foldsHiding(2, ranges, new Set([0, 1]))).toEqual([0, 1]);
    expect(foldsHiding(1, ranges, new Set([0, 1]))).toEqual([0]);
    expect(foldsHiding(0, ranges, new Set([0]))).toEqual([]);
  });

  it("ignores a fold whose lines are gone", () => {
    expect(visibleLines(2, foldRanges(["a", "b"]), new Set([0, 9]))).toBeNull();
  });
});

describe("createIncrementalCarry", () => {
  it("answers like a fresh index and tokenizes only from the first changed line", () => {
    let calls = 0;
    const carry = createIncrementalCarry((...args) => {
      calls += 1;
      return tokenizeLineWithCarry(...args);
    });
    const lines: string[] = Array.from({ length: 1_000 }, (_, i) => (i === 10 ? "/* open" : i === 900 ? "close */" : "code"));
    carry.update(lines, "typescript")(1_000);
    expect(calls).toBe(1_000);
    const edited = [...lines];
    edited[950] = "changed /* again";
    calls = 0;
    const at = carry.update(edited, "typescript");
    const fresh = createCarryIndex(edited, "typescript");
    for (const line of [5, 11, 900, 901, 950, 951, 1_000]) expect(at(line), String(line)).toEqual(fresh(line));
    expect(calls).toBeLessThanOrEqual(51);
  });

  it("starts over for another language and when a line above opens a comment", () => {
    const carry = createIncrementalCarry();
    expect(carry.update(["a", "b"], "typescript")(1)).toBeNull();
    expect(carry.update(["/*", "b"], "typescript")(1)).toMatchObject({ close: "*/" });
    expect(carry.update(["/*", "b"], "python")(1)).toBeNull();
  });
});

describe("composeEditRequest", () => {
  const input = { path: "src/a.ts", checkoutName: "GitPulse", startLine: 3, lines: ["one", "two"] };

  it("gives the lines, where they are, and a request left open to finish", () => {
    const { text, omittedLines } = composeEditRequest(input);
    expect(text).toContain("File: src/a.ts, lines 3-4, checkout GitPulse\n```typescript\none\ntwo\n```");
    expect(text).toContain("Edit lines 3-4 of this file");
    // Nothing submits it: it must not end in a line break.
    expect(text.endsWith("The change I want: ")).toBe(true);
    expect(omittedLines).toBe(0);
    expect(composeEditRequest({ ...input, unsaved: true }).text).toContain("unsaved buffer");
  });

  it("fits the message bound with the request included, and states every line left out", () => {
    for (const lines of [Array.from({ length: 500 }, (_, i) => `line ${i} ${"é".repeat(20)}`), ["x".repeat(20_000)], ["y", "x".repeat(20_000)]]) {
      const { text, omittedLines } = composeEditRequest({ ...input, lines });
      expect(new TextEncoder().encode(text).length).toBeLessThanOrEqual(AGENT_MESSAGE_MAX_BYTES);
      expect(omittedLines).toBeGreaterThan(0);
      expect(text).toContain(`${omittedLines} of the ${lines.length} selected lines are not included`);
      expect(text.endsWith("The change I want: ")).toBe(true);
    }
  });

  it("has nothing to say about no lines", () => {
    expect(composeEditRequest({ ...input, lines: [] }).text).toBe("");
  });
});
