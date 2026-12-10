import { describe, expect, it } from "vitest";
import {
  applyTextEdits,
  escapeAttrValue,
  findTagEnd,
  getAttr,
  isAsciiSpace,
  isAttrNameStop,
  parseTagAttributes,
  type TextEdit,
} from "./previewMarkup";

describe("isAsciiSpace and isAttrNameStop", () => {
  it("recognizes ASCII whitespace characters only", () => {
    for (const ch of [" ", "\t", "\n", "\r", "\f"]) {
      expect(isAsciiSpace(ch.charCodeAt(0))).toBe(true);
    }
    for (const ch of ["a", "0", "=", "\u00a0"]) {
      expect(isAsciiSpace(ch.charCodeAt(0))).toBe(false);
    }
  });

  it("stops attribute names on whitespace, separators, and quotes", () => {
    for (const ch of [" ", "\t", "\n", "=", ">", "/", '"', "'"]) {
      expect(isAttrNameStop(ch.charCodeAt(0))).toBe(true);
    }
    for (const ch of ["a", "Z", "0", "-", ":", "_", "."]) {
      expect(isAttrNameStop(ch.charCodeAt(0))).toBe(false);
    }
  });
});

describe("escapeAttrValue", () => {
  it("escapes ampersands, double quotes, and angle brackets", () => {
    expect(escapeAttrValue(`a & "b" <c> 'd'`)).toBe(`a &amp; &quot;b&quot; &lt;c&gt; 'd'`);
  });

  it("returns safe strings unchanged", () => {
    expect(escapeAttrValue("data:image/png;base64,abc+/=")).toBe("data:image/png;base64,abc+/=");
    expect(escapeAttrValue("")).toBe("");
  });
});

describe("findTagEnd", () => {
  it("finds the closing bracket while ignoring > inside double and single quotes", () => {
    const html = `<img alt="a > b" title='c > "d" > e' src="pic.png">`;
    expect(findTagEnd(html, 4)).toBe(html.length - 1);
  });

  it("ignores opposite quotes nested inside quoted attribute values", () => {
    const html = `<div data-x="it's > fine" data-y='say "hi >"'>text</div>`;
    expect(findTagEnd(html, 4)).toBe(html.indexOf(">text"));
  });

  it("returns -1 when the tag or a quoted attribute value is unclosed", () => {
    expect(findTagEnd(`<div class="unterminated>`, 4)).toBe(-1);
    expect(findTagEnd(`<div class='unterminated>`, 4)).toBe(-1);
    expect(findTagEnd(`<div class="ok"`, 4)).toBe(-1);
  });
});

describe("parseTagAttributes", () => {
  const identity = (text: string) => text;

  it("parses quoted, single-quoted, unquoted, and boolean attributes with exact spans", () => {
    const tag = `<svg viewBox=" 0 0 24 24 " data-x='a&amp;b' width=100 disabled>`;
    const attrs = parseTagAttributes(tag, 4, tag.length - 1, identity);
    expect(attrs).toHaveLength(4);

    expect(attrs[0]).toEqual({
      name: "viewbox",
      rawName: "viewBox",
      value: "0 0 24 24",
      rawValue: " 0 0 24 24 ",
      nameStart: tag.indexOf("viewBox"),
      valueStart: tag.indexOf('" 0 0 24 24 "'),
      valueEnd: tag.indexOf('" 0 0 24 24 "') + '" 0 0 24 24 "'.length,
    });

    expect(attrs[1]).toMatchObject({
      name: "data-x",
      rawName: "data-x",
      value: "a&amp;b",
      rawValue: "a&amp;b",
    });

    expect(attrs[2]).toMatchObject({
      name: "width",
      rawName: "width",
      value: "100",
      rawValue: "100",
    });

    expect(attrs[3]).toEqual({
      name: "disabled",
      rawName: "disabled",
      value: "",
      rawValue: "",
      nameStart: tag.indexOf("disabled"),
      valueStart: -1,
      valueEnd: tag.indexOf("disabled") + "disabled".length,
    });

    expect(getAttr(attrs, "viewbox")).toBe(attrs[0]);
    expect(getAttr(attrs, "viewBox")).toBeUndefined();
  });

  it("invokes the provided custom entity decoder for quoted and unquoted values", () => {
    const customDecode = (text: string) =>
      text.replace(/&#x3a;|&amp;|&lt;/gi, (entity) => {
        switch (entity.toLowerCase()) {
          case "&#x3a;":
            return ":";
          case "&amp;":
            return "&";
          case "&lt;":
            return "<";
          default:
            return entity;
        }
      });

    const tag = `<a href="java&#x3a;script&amp;1" title=a&lt;b data-escaped="&amp;lt;">`;
    const attrs = parseTagAttributes(tag, 2, tag.length - 1, customDecode);

    expect(getAttr(attrs, "href")?.value).toBe("java:script&1");
    expect(getAttr(attrs, "title")?.value).toBe("a<b");
    expect(getAttr(attrs, "data-escaped")?.value).toBe("&lt;");
  });

  it("strips a trailing / from an unquoted self-closing attribute", () => {
    const tag = `<img src=logo.png/>`;
    const attrs = parseTagAttributes(tag, 4, tag.length - 1, identity);
    expect(attrs).toHaveLength(1);
    expect(attrs[0].value).toBe("logo.png");
    expect(tag.slice(attrs[0].valueStart, attrs[0].valueEnd)).toBe("logo.png");
  });
});

describe("applyTextEdits", () => {
  it("returns the original string when edits is empty", () => {
    expect(applyTextEdits("hello", [])).toBe("hello");
  });

  it("applies unsorted non-overlapping edits in ascending offset order", () => {
    const edits: TextEdit[] = [
      { start: 6, end: 11, replacement: "world" },
      { start: 0, end: 5, replacement: "hi" },
    ];
    expect(applyTextEdits("hello there!", edits)).toBe("hi world!");
  });

  it("breaks ties on shared start offsets by end offset so insertions precede replacements", () => {
    const insertEdit: TextEdit = { start: 4, end: 4, replacement: "[ins]" };
    const replaceEdit: TextEdit = { start: 4, end: 7, replacement: "[rep]" };

    // Regardless of input order, the zero-width insertion at 4 must run before [4, 7).
    expect(applyTextEdits("0123456789", [replaceEdit, insertEdit])).toBe("0123[ins][rep]789");
    expect(applyTextEdits("0123456789", [insertEdit, replaceEdit])).toBe("0123[ins][rep]789");
  });

  it("skips edits whose start overlaps an already-applied edit", () => {
    const edits: TextEdit[] = [
      { start: 2, end: 6, replacement: "XXXX" },
      { start: 4, end: 8, replacement: "YYYY" },
    ];
    expect(applyTextEdits("0123456789", edits)).toBe("01XXXX6789");
  });
});
