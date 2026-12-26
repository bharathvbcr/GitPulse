// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it, vi } from "vitest";
import {
  carryCollapsed,
  collapseAll,
  initialCollapsed,
  jsonPath,
  jsonRowSummary,
  jsonValueText,
  MAX_JSON_DEPTH,
  MAX_JSON_PROBLEMS,
  parseJsonDocument,
  MAX_JSON_BAD_LINES,
  positionOf,
  visibleJsonNodes,
  type JsonDocument,
} from "./jsonTree";

/** Rebuilds the value from the flat list, to compare against JSON.parse. */
function rebuild(document: JsonDocument, index = 0): unknown {
  const node = document.nodes[index];
  const children: number[] = [];
  for (let i = index + 1; i < node.next; i = document.nodes[i].next) children.push(i);
  if (node.kind === "array") return children.map((i) => rebuild(document, i));
  if (node.kind === "object") {
    return Object.fromEntries(children.map((i) => [document.nodes[i].key, rebuild(document, i)]));
  }
  return JSON.parse(document.text.slice(node.start, node.end));
}

describe("parseJsonDocument", () => {
  it("looks for a comment's end on its own line only, in JSON Lines", () => {
    const text = `${"/*\n".repeat(200)}*/`;
    const searched: number[] = [];
    const real = String.prototype.indexOf;
    const spy = vi.spyOn(String.prototype, "indexOf").mockImplementation(function (this: string, needle: string, from?: number) {
      if (needle === "*/") searched.push(this.length - (from ?? 0));
      return real.call(this, needle, from);
    });
    try {
      expect(parseJsonDocument(text, { lines: true }).problemCount).toBe(201);
    } finally {
      spy.mockRestore();
    }
    expect(searched).toHaveLength(200);
    expect(Math.max(...searched)).toBe(0);
  });

  it("still reads a comment over several lines in ordinary JSON", () => {
    const document = parseJsonDocument('{\n  /* one\n     two */\n  "a": [1, /*\n*/ 2]\n}\n/* after\n */\n');
    expect(document).toMatchObject({ problemCount: 0, relaxed: true, truncated: false });
    expect(rebuild(document)).toEqual({ a: [1, 2] });
  });

  it("stops a JSON Lines read after a bounded number of bad lines, and says so", () => {
    const bad = parseJsonDocument("/*\n".repeat(MAX_JSON_BAD_LINES + 50), { lines: true });
    expect(bad).toMatchObject({ truncated: true, tooManyBadLines: true, problemCount: MAX_JSON_BAD_LINES });
    // Exactly the limit with nothing after it is a whole read.
    const all = parseJsonDocument("/*\n".repeat(MAX_JSON_BAD_LINES), { lines: true });
    expect(all).toMatchObject({ truncated: false, tooManyBadLines: false });
  });

  it("agrees with JSON.parse", () => {
    for (const text of [
      '{"a":[1,-2.5e3,{"b":null}],"c":{},"d":[],"e":"x\\n\\u00e9\\"","f":true}',
      " [ 1 , [ [ ] ] , false ] \n",
      '"text"',
      "0",
      "\ufeff{}".slice(1),
    ]) {
      const document = parseJsonDocument(text);
      expect(document.problems, text).toEqual([]);
      expect(document.relaxed, text).toBe(false);
      expect(rebuild(document), text).toEqual(JSON.parse(text));
    }
  });

  it("refuses what JSON.parse refuses, comments and trailing commas aside", () => {
    for (const text of ["", "{", "[1 2]", "[,]", "{a:1}", '{"a" 1}', "01", "1.", "-", "tru", "[1]]", '"a\nb"', '"\\x"', "{'a':1}", "[1,,2]"]) {
      expect(() => JSON.parse(text), text).toThrow();
      expect(parseJsonDocument(text).problemCount, text).toBe(1);
    }
  });

  it("names the line and column, and keeps what came before", () => {
    const document = parseJsonDocument('{\n  "a": 1,\n  "b": oops\n}');
    expect(document.problems).toEqual([{ message: 'Expected a value, found "oops"', line: 3, column: 8 }]);
    expect(rebuild(document)).toEqual({ a: 1 });
    expect(document.nodes[0].next).toBe(2);
  });

  it("points at the bracket that was never closed", () => {
    expect(parseJsonDocument('{\n "a": [1,\n 2').problems[0]).toMatchObject({ line: 2, column: 7 });
  });

  it("accepts comments and trailing commas, and says so", () => {
    const document = parseJsonDocument('{ // note\n "a": [1, /* two */ 2,],\n}');
    expect(document.problems).toEqual([]);
    expect(document.relaxed).toBe(true);
    expect(rebuild(document)).toEqual({ a: [1, 2] });
    expect(parseJsonDocument("1 /* open").problemCount).toBe(1);
    expect(parseJsonDocument('{"a":"// not a comment"}').relaxed).toBe(false);
  });

  it("keeps an integer JSON.parse would round", () => {
    expect(jsonValueText(parseJsonDocument("12345678901234567890"), 0)).toBe("12345678901234567890");
  });

  it("survives nesting that would overflow a recursive reader", () => {
    const document = parseJsonDocument("[".repeat(200_000));
    expect(document.problems[0].message).toContain(String(MAX_JSON_DEPTH));
    expect(document.nodes).toHaveLength(MAX_JSON_DEPTH);
  });

  it("stops at the value limit and says so, without calling it an error", () => {
    const document = parseJsonDocument(JSON.stringify([1, 2, 3, 4]), { maxNodes: 3 });
    expect(document).toMatchObject({ truncated: true, problemCount: 0 });
    expect(rebuild(document)).toEqual([1, 2]);
    expect(parseJsonDocument("[1,2]", { maxNodes: 3 }).truncated).toBe(false);
  });
});

describe("JSON Lines", () => {
  it("reads each line on its own, past a bad one, with file line numbers", () => {
    const document = parseJsonDocument('{"a":1}\r\n\nbad\n{"a":[2]}\n', { lines: true });
    expect(document.nodes[0]).toMatchObject({ kind: "lines", childCount: 2, next: document.nodes.length });
    expect(document.problems).toEqual([{ message: 'Expected a value, found "bad"', line: 3, column: 1 }]);
    const last = document.nodes.length - 1;
    expect(jsonPath(document, last)).toBe("$[2].a[0]");
  });
  it("does not let a value run on to the next line", () => {
    expect(parseJsonDocument("[1,\n2]", { lines: true }).problemCount).toBe(2);
  });
  it("lists a bounded number of problems but counts them all", () => {
    const document = parseJsonDocument("x\n".repeat(80), { lines: true });
    expect(document.problems).toHaveLength(MAX_JSON_PROBLEMS);
    expect(document.problemCount).toBe(80);
  });
});

describe("the tree", () => {
  const document = parseJsonDocument('{"a":{"x y":[10,"hi"]},"b":2}');
  it("skips everything under a collapsed node", () => {
    expect(visibleJsonNodes(document, new Set())).toEqual([0, 1, 2, 3, 4, 5]);
    expect(visibleJsonNodes(document, new Set([1]))).toEqual([0, 1, 5]);
    expect([...collapseAll(document)]).toEqual([1, 2]);
  });
  it("writes paths and values someone can paste", () => {
    expect(jsonPath(document, 0)).toBe("$");
    expect(jsonPath(document, 4)).toBe('$.a["x y"][1]');
    expect(jsonValueText(document, 4)).toBe("hi");
    expect(jsonValueText(document, 2)).toBe('[10,"hi"]');
  });
  it("summarizes rows and never hides that a value was cut", () => {
    expect(jsonRowSummary(document, 0)).toBe("{ 2 properties }");
    expect(jsonRowSummary(document, 1)).toBe("{ 1 property }");
    expect(jsonRowSummary(parseJsonDocument(JSON.stringify("x".repeat(500))), 0)).toContain("(502 characters)");
  });
  it("opens a large document on its first two levels", () => {
    expect(initialCollapsed(document).size).toBe(0);
    const large = parseJsonDocument(JSON.stringify({ rows: Array.from({ length: 200 }, (_, i) => ({ i })) }));
    expect(initialCollapsed(large).size).toBe(200);
  });
  it("carries folding by key when the text above it changes", () => {
    const after = parseJsonDocument('{"new":[0],"a":{"x y":[10,"hi"]}}');
    const carried = carryCollapsed(document, new Set([2]), after);
    expect([...carried].map((i) => jsonPath(after, i))).toEqual(['$.a["x y"]']);
  });
});

it("positionOf counts from one and clamps", () => {
  expect(positionOf("a\nbc", 3)).toEqual({ line: 2, column: 2 });
  expect(positionOf("a\nbc", 99)).toEqual({ line: 2, column: 3 });
  expect(positionOf("", 0)).toEqual({ line: 1, column: 1 });
});
