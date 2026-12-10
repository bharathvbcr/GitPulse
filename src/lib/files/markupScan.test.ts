import { describe, expect, it } from "vitest";
import {
  applyTextEdits,
  escapeMarkupAttrValue,
  findTagEnd,
  isAsciiSpace,
  isAttrNameStop,
} from "./markupScan";

describe("markupScan", () => {
  it("escapes markup attribute special characters", () => {
    expect(escapeMarkupAttrValue(`a & "b" <c>`)).toBe("a &amp; &quot;b&quot; &lt;c&gt;");
  });

  it("classifies ASCII whitespace and attribute-name stop characters", () => {
    for (const ch of [" ", "\t", "\n", "\r", "\f"]) {
      expect(isAsciiSpace(ch.charCodeAt(0))).toBe(true);
      expect(isAttrNameStop(ch.charCodeAt(0))).toBe(true);
    }
    for (const ch of ["=", ">", "/", '"', "'"]) {
      expect(isAsciiSpace(ch.charCodeAt(0))).toBe(false);
      expect(isAttrNameStop(ch.charCodeAt(0))).toBe(true);
    }
    expect(isAttrNameStop("a".charCodeAt(0))).toBe(false);
  });

  it("finds tag end while ignoring '>' inside quoted attribute values", () => {
    const markup = `<img alt="a > b" title='c > d' src="x.png">`;
    expect(findTagEnd(markup, 1)).toBe(markup.length - 1);
    expect(findTagEnd(`<div title="unclosed>`, 1)).toBe(-1);
  });

  it("applies non-overlapping edits in ascending offset order with deterministic end tie-breaking", () => {
    const out = applyTextEdits("abcdef", [
      { start: 3, end: 5, replacement: "XY" },
      { start: 1, end: 2, replacement: "B" },
      { start: 1, end: 1, replacement: "[" },
      { start: 4, end: 6, replacement: "OVERLAP" },
    ]);
    expect(out).toBe("a[BcXYf");
  });
});
