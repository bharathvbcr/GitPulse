import { describe, expect, it } from "vitest";
import {
  applyTextEdits,
  escapeAttrValue,
  findTagEnd,
  isAsciiSpace,
  isAttrNameStop,
} from "./markupScan";

describe("markupScan", () => {
  it("classifies ASCII whitespace and attribute-name stop characters", () => {
    for (const ch of [" ", "\t", "\n", "\r", "\f"]) {
      expect(isAsciiSpace(ch.charCodeAt(0))).toBe(true);
      expect(isAttrNameStop(ch.charCodeAt(0))).toBe(true);
    }
    for (const ch of ["=", ">", "/", '"', "'"]) {
      expect(isAttrNameStop(ch.charCodeAt(0))).toBe(true);
    }
    expect(isAsciiSpace("a".charCodeAt(0))).toBe(false);
    expect(isAttrNameStop("-".charCodeAt(0))).toBe(false);
  });

  it("finds tag end while skipping quoted '>' characters", () => {
    const tag = `<img alt="a > b" title='c > d' src="x.png">`;
    expect(findTagEnd(tag, 4)).toBe(tag.length - 1);
    expect(findTagEnd(`<img alt="unterminated>`, 4)).toBe(-1);
  });

  it("escapes attribute values", () => {
    expect(escapeAttrValue(`a & "b" <c>`)).toBe("a &amp; &quot;b&quot; &lt;c&gt;");
  });

  it("applies text edits deterministically with (start, end) tie-breaking", () => {
    const out = applyTextEdits("abcdef", [
      { start: 2, end: 4, replacement: "XX" },
      { start: 2, end: 2, replacement: "!" },
    ]);
    expect(out).toBe("ab!XXef");
  });
});
