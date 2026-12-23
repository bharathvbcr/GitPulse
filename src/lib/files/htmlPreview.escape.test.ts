// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

import { describe, expect, it } from "vitest";
import { prepareHtmlPreviewDocument } from "./htmlPreview";

describe("an inlined picture address inside CSS", () => {
  it("cannot end the string it is put into", () => {
    const hostile = 'data:image/png;base64,AA"); } body { background: url("https://example.com/x\\';
    const { srcdoc, inlinedImageCount } = prepareHtmlPreviewDocument(
      "<html><head><style>.a { background: url(./a.png); }</style></head><body></body></html>",
      { inlinedImages: { "./a.png": hostile } },
    );
    expect(inlinedImageCount).toBe(1);
    const css = /<style>([\s\S]*?)<\/style>/.exec(srcdoc)![1];
    // One string from its first quote to the only quote that is not escaped.
    const [string] = /"(?:[^"\\]|\\[\s\S])*"/.exec(css)!;
    expect(css).toBe(`.a { background: url(${string}); }`);
    expect(string.slice(1, -1).replace(/\\([\s\S])/g, "$1")).toBe(hostile);
  });
});
