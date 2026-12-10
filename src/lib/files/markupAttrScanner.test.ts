import { describe, expect, it } from "vitest";
import {
  findTagEnd,
  getAttr,
  isAsciiSpace,
  isAttrNameStop,
  parseTagAttributes,
} from "./markupAttrScanner";

describe("markupAttrScanner", () => {
  it("classifies ASCII whitespace and attribute-name stop characters", () => {
    for (const ch of [" ", "\t", "\n", "\r", "\f"]) {
      expect(isAsciiSpace(ch.charCodeAt(0))).toBe(true);
      expect(isAttrNameStop(ch.charCodeAt(0))).toBe(true);
    }
    expect(isAsciiSpace("a".charCodeAt(0))).toBe(false);

    for (const ch of ["=", ">", "/", '"', "'"]) {
      expect(isAttrNameStop(ch.charCodeAt(0))).toBe(true);
    }
    for (const ch of ["a", "Z", "0", "-", ":", "_"]) {
      expect(isAttrNameStop(ch.charCodeAt(0))).toBe(false);
    }
  });

  it("finds tag end while ignoring '>' inside single- or double-quoted values", () => {
    const doubleQuoted = `<img alt="a > b" data-x='c " > d' src="logo.png">`;
    expect(findTagEnd(doubleQuoted, 4)).toBe(doubleQuoted.length - 1);

    const singleQuoted = `<svg data-expr='1 > 0 && "x"'>`;
    expect(findTagEnd(singleQuoted, 4)).toBe(singleQuoted.length - 1);

    const unclosed = `<img alt="a > b" src="logo.png"`;
    expect(findTagEnd(unclosed, 4)).toBe(-1);

    const unclosedQuote = `<img alt="unterminated >`;
    expect(findTagEnd(unclosedQuote, 4)).toBe(-1);
  });

  it("parses quoted, unquoted, trailing-slash, and boolean attributes with offsets", () => {
    const tag = `<img disabled DATA-Src=' ./img.png ' width=100 src=a.png/>`;
    const end = findTagEnd(tag, 4);
    const attrs = parseTagAttributes(tag, 4, end);

    expect(attrs).toHaveLength(4);

    // Boolean attribute
    expect(attrs[0]).toMatchObject({
      name: "disabled",
      rawName: "disabled",
      value: "",
      rawValue: "",
      valueStart: -1,
    });
    expect(tag.slice(attrs[0].nameStart, attrs[0].valueEnd)).toBe("disabled");

    // Single-quoted attribute with preserved rawName and untrimmed rawValue
    expect(attrs[1]).toMatchObject({
      name: "data-src",
      rawName: "DATA-Src",
      value: "./img.png",
      rawValue: " ./img.png ",
    });
    expect(tag.slice(attrs[1].valueStart, attrs[1].valueEnd)).toBe("' ./img.png '");

    // Unquoted attribute
    expect(attrs[2]).toMatchObject({
      name: "width",
      rawName: "width",
      value: "100",
      rawValue: "100",
    });
    expect(tag.slice(attrs[2].valueStart, attrs[2].valueEnd)).toBe("100");

    // Unquoted attribute immediately preceding `/>` strips the trailing `/`
    expect(attrs[3]).toMatchObject({
      name: "src",
      rawName: "src",
      value: "a.png",
      rawValue: "a.png",
    });
    expect(tag.slice(attrs[3].valueStart, attrs[3].valueEnd)).toBe("a.png");

    // getAttr looks up by lowercased name
    expect(getAttr(attrs, "data-src")).toBe(attrs[1]);
    expect(getAttr(attrs, "DATA-Src")).toBeUndefined();
    expect(getAttr(attrs, "missing")).toBeUndefined();
  });

  it("preserves interior slashes in unquoted attributes that are not at tag end", () => {
    const tag = `<img src=assets/logo.png alt=ok>`;
    const attrs = parseTagAttributes(tag, 4, tag.length - 1);
    expect(getAttr(attrs, "src")?.value).toBe("assets/logo.png");
    expect(getAttr(attrs, "alt")?.value).toBe("ok");
  });

  it("applies custom decodeEntities callbacks and retains untrimmed rawValue", () => {
    const decoder = (raw: string) => raw.replace(/&amp;/g, "&").replace(/&#x20;/g, " ");
    const tag = `<svg viewBox="&#x20;0 0 10 10&#x20;" xmlns="http://www.w3.org/2000/svg&amp;v=1">`;
    const attrs = parseTagAttributes(tag, 4, tag.length - 1, decoder);

    const viewBox = getAttr(attrs, "viewbox");
    expect(viewBox?.rawName).toBe("viewBox");
    expect(viewBox?.rawValue).toBe(" 0 0 10 10 ");
    expect(viewBox?.value).toBe("0 0 10 10");

    const xmlns = getAttr(attrs, "xmlns");
    expect(xmlns?.rawValue).toBe("http://www.w3.org/2000/svg&v=1");
    expect(xmlns?.value).toBe("http://www.w3.org/2000/svg&v=1");
  });
});
