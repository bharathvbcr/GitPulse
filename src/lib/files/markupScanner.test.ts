import { describe, expect, it } from "vitest";
import {
  applyTextEdits,
  findTagEnd,
  getAttr,
  isAsciiSpace,
  isAttrNameStop,
  parseTagAttributes,
} from "./markupScanner";

describe("markupScanner", () => {
  it("identifies ASCII whitespace and attribute name stops", () => {
    for (const ch of [" ", "\t", "\n", "\r", "\f"]) {
      expect(isAsciiSpace(ch.charCodeAt(0))).toBe(true);
      expect(isAttrNameStop(ch.charCodeAt(0))).toBe(true);
    }
    expect(isAsciiSpace("a".charCodeAt(0))).toBe(false);
    for (const ch of ["=", ">", "/", '"', "'"]) {
      expect(isAttrNameStop(ch.charCodeAt(0))).toBe(true);
    }
    expect(isAttrNameStop("x".charCodeAt(0))).toBe(false);
  });

  it("finds tag end while ignoring > inside single- and double-quoted attribute values", () => {
    const tag = `<img alt="a > b" title='c > d' src="logo.png">`;
    expect(findTagEnd(tag, 4)).toBe(tag.length - 1);
    expect(findTagEnd(`<div title="unclosed`, 4)).toBe(-1);
  });

  it("parses quoted, unquoted, self-closing, and boolean attributes with exact offsets", () => {
    const src = `<img Data-Src="x.png" src= ./a.png/ disabled alt=' hi &amp; bye '/>`;
    const end = src.length - 2; // before `/>`
    const attrs = parseTagAttributes(src, 4, end, (text) => text.replace(/&amp;/g, "&"));

    expect(attrs.map((a) => a.name)).toEqual(["data-src", "src", "disabled", "alt"]);
    expect(attrs[0].rawName).toBe("Data-Src");
    expect(attrs[0].value).toBe("x.png");
    expect(src.slice(attrs[0].valueStart, attrs[0].valueEnd)).toBe('"x.png"');

    expect(getAttr(attrs, "src")?.value).toBe("./a.png/");
    expect(getAttr(attrs, "disabled")?.valueStart).toBe(-1);
    expect(getAttr(attrs, "disabled")?.value).toBe("");

    const alt = getAttr(attrs, "alt");
    expect(alt?.rawValue).toBe(" hi & bye ");
    expect(alt?.value).toBe("hi & bye");
  });

  it("strips trailing / from unquoted attribute at the end of a self-closing tag", () => {
    const src = `<img src=a.png/>`;
    const attrs = parseTagAttributes(src, 4, src.length - 1);
    expect(attrs).toHaveLength(1);
    expect(attrs[0].value).toBe("a.png");
    expect(src.slice(attrs[0].valueStart, attrs[0].valueEnd)).toBe("a.png");
  });

  it("applies unsorted and overlapping text edits deterministically", () => {
    const source = "0123456789";
    expect(applyTextEdits(source, [])).toBe(source);
    const result = applyTextEdits(source, [
      { start: 6, end: 8, replacement: "XX" },
      { start: 1, end: 4, replacement: "AAA" },
      // Overlapping with [1, 4) — must be skipped
      { start: 2, end: 5, replacement: "SKIP" },
    ]);
    expect(result).toBe("0AAA45XX89");
  });
});
