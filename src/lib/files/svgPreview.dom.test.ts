// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { afterEach, describe, expect, it, vi } from "vitest";
import { validateSvgXmlInDom } from "./svgPreview";

const SVG_NS = "http://www.w3.org/2000/svg";

/** A browser's parser, which answers with a document either way. */
function parserAnswering(answer: { error?: string; root?: { localName: string; namespaceURI: string } } | Error) {
  vi.stubGlobal(
    "DOMParser",
    class {
      parseFromString() {
        if (answer instanceof Error) throw answer;
        const found = answer.error === undefined ? null : { textContent: answer.error };
        return {
          querySelector: () => found,
          getElementsByTagName: () => [],
          documentElement: answer.root ?? null,
        };
      }
    },
  );
}

afterEach(() => vi.unstubAllGlobals());

describe("validateSvgXmlInDom", () => {
  it("shows the fault itself, without the browser's boilerplate around it", () => {
    parserAnswering({
      error:
        "This page contains the following errors:\n\n  error on line 3 at column 9: Unescaped '<'\n" +
        "Below is a rendering of the page up to the first error.",
    });
    expect(validateSvgXmlInDom("<svg><")).toBe("error on line 3 at column 9: Unescaped '<'");
  });

  it("still calls it malformed when the browser gives no reason, and keeps a long one short", () => {
    parserAnswering({ error: " \n " });
    expect(validateSvgXmlInDom("<svg><")).toBe("Invalid SVG XML syntax.");
    parserAnswering({ error: "x".repeat(1000) });
    expect(validateSvgXmlInDom("<svg><")).toHaveLength(240);
  });

  it("accepts an SVG root only", () => {
    parserAnswering({ root: { localName: "svg", namespaceURI: SVG_NS } });
    expect(validateSvgXmlInDom("<svg/>")).toBeNull();
    parserAnswering({ root: { localName: "html", namespaceURI: SVG_NS } });
    expect(validateSvgXmlInDom("<html/>")).toContain("must be <svg>");
    parserAnswering({ root: { localName: "svg", namespaceURI: "" } });
    expect(validateSvgXmlInDom("<svg/>")).toContain("must be <svg>");
  });

  it("reports a parser that throws, and says nothing where there is none", () => {
    parserAnswering(new Error("out of memory"));
    expect(validateSvgXmlInDom("<svg/>")).toBe("out of memory");
    vi.stubGlobal("DOMParser", undefined);
    expect(validateSvgXmlInDom("<svg><")).toBeNull();
  });
});
