import { describe, expect, it } from "vitest";
import {
  applyTextEdits,
  findTagEnd,
  getAttr,
  getExactAttr,
  isAsciiSpace,
  isAttrNameStop,
  parseTagAttributes,
} from "./markupScanner";

describe("markupScanner", () => {
  it("classifies ASCII whitespace and attribute-name stop characters", () => {
    expect(isAsciiSpace(" ".charCodeAt(0))).toBe(true);
    expect(isAsciiSpace("\t".charCodeAt(0))).toBe(true);
    expect(isAsciiSpace("\n".charCodeAt(0))).toBe(true);
    expect(isAsciiSpace("\r".charCodeAt(0))).toBe(true);
    expect(isAsciiSpace("\f".charCodeAt(0))).toBe(true);
    expect(isAsciiSpace("a".charCodeAt(0))).toBe(false);

    expect(isAttrNameStop("=".charCodeAt(0))).toBe(true);
    expect(isAttrNameStop(">".charCodeAt(0))).toBe(true);
    expect(isAttrNameStop("/".charCodeAt(0))).toBe(true);
    expect(isAttrNameStop('"'.charCodeAt(0))).toBe(true);
    expect(isAttrNameStop("'".charCodeAt(0))).toBe(true);
    expect(isAttrNameStop("-".charCodeAt(0))).toBe(false);
    expect(isAttrNameStop(":".charCodeAt(0))).toBe(false);
  });

  it("finds closing tag > while ignoring quoted > characters", () => {
    const markup = '<img alt="a > b" title=\'c > d\' src="x.png">';
    const end = findTagEnd(markup, 4);
    expect(end).toBe(markup.length - 1);
    expect(findTagEnd('<img alt="unclosed>', 4)).toBe(-1);
  });

  it("parses quoted, unquoted, boolean, and self-closing attributes with custom entity decoding", () => {
    const tag = `<svg viewBox=" 0 0 24 24 " data-label='a &amp; b' disabled width=32/>`;
    const gt = findTagEnd(tag, 4);
    const decode = (s: string) => s.replace(/&amp;/g, "&");
    const attrs = parseTagAttributes(tag, 4, gt, decode);

    const viewBox = getExactAttr(attrs, "viewBox");
    expect(viewBox).toBeDefined();
    expect(viewBox?.name).toBe("viewbox");
    expect(viewBox?.rawName).toBe("viewBox");
    expect(viewBox?.value).toBe("0 0 24 24");
    expect(viewBox?.rawValue).toBe(" 0 0 24 24 ");
    expect(getExactAttr(attrs, "viewbox")).toBeUndefined();
    expect(getAttr(attrs, "viewbox")).toBe(viewBox);

    const label = getAttr(attrs, "data-label");
    expect(label?.value).toBe("a & b");

    const disabled = getAttr(attrs, "disabled");
    expect(disabled?.value).toBe("");
    expect(disabled?.valueStart).toBe(-1);

    const width = getAttr(attrs, "width");
    expect(width?.value).toBe("32");
    expect(tag.slice(width!.valueStart, width!.valueEnd)).toBe("32");
  });

  it("applies text edits in sorted order with deterministic tie-breaking and skips overlaps", () => {
    expect(applyTextEdits("hello", [])).toBe("hello");

    const source = "abcdef";
    const result = applyTextEdits(source, [
      { start: 4, end: 5, replacement: "E" },
      { start: 1, end: 3, replacement: "BC" },
      { start: 2, end: 4, replacement: "OVERLAP" },
    ]);
    expect(result).toBe("aBCdEf");

    // Insertion at the same start offset as a replacement sorts before the replacement
    const sameStart = applyTextEdits("xyz", [
      { start: 1, end: 2, replacement: "Y" },
      { start: 1, end: 1, replacement: "+" },
    ]);
    expect(sameStart).toBe("x+Yz");
  });
});
